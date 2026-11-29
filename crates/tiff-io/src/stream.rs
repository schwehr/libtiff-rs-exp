/*
 * Copyright (c) 1988-1997 Sam Leffler
 * Copyright (c) 1991-1997 Silicon Graphics, Inc.
 *
 * Permission to use, copy, modify, distribute, and sell this software and
 * its documentation for any purpose is hereby granted without fee, provided
 * that (i) the above copyright notices and this permission notice appear in
 * all copies of the software and related documentation, and (ii) the names of
 * Sam Leffler and Silicon Graphics may not be used in any advertising or
 * publicity relating to the software without the specific, prior written
 * permission of Sam Leffler and Silicon Graphics.
 *
 * THE SOFTWARE IS PROVIDED "AS-IS" AND WITHOUT WARRANTY OF ANY KIND,
 * EXPRESS, IMPLIED OR OTHERWISE, INCLUDING WITHOUT LIMITATION, ANY
 * WARRANTY OF MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.
 *
 * IN NO EVENT SHALL SAM LEFFLER OR SILICON GRAPHICS BE LIABLE FOR ANY
 * SPECIAL, INCIDENTAL, INDIRECT OR CONSEQUENTIAL DAMAGES OF ANY KIND,
 * OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
 * WHETHER OR NOT ADVISED OF THE POSSIBILITY OF DAMAGE, AND ON ANY THEORY OF
 * LIABILITY, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
 * OF THIS SOFTWARE.
 */

//! Stream I/O abstractions, open-mode parsing, safe backends, and diagnostic handlers.

use std::fmt;
use std::fs::{File, OpenOptions as FsOpenOptions};
use std::io::{self, Seek, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard};

use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{FILLORDER_LSB2MSB, FILLORDER_MSB2LSB};

#[cfg(test)]
#[path = "stream_tests.rs"]
mod stream_tests;

const IO_MODULE: &str = "TiffIo";

/// Access intent when opening a TIFF stream, matching LibTIFF `_TIFFgetMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenAccess {
    /// Read-only access (`"r"`).
    Read,
    /// Read-write access to an existing stream without truncation (`"r+"`).
    ReadWrite,
    /// Write access creating a new stream or truncating an existing stream (`"w"` / `"w+"`).
    WriteTruncate,
    /// Read-write append access creating a stream if missing without truncation (`"a"` / `"a+"`).
    Append,
}

impl OpenAccess {
    /// Returns `true` if write operations are permitted on the opened stream.
    pub const fn allows_write(self) -> bool {
        !matches!(self, Self::Read)
    }

    /// Returns `true` if the stream was opened strictly read-only (`"r"`).
    pub const fn is_read_only(self) -> bool {
        matches!(self, Self::Read)
    }

    /// Returns `true` if opening creates the underlying file when missing (`"w"` or `"a"`).
    pub const fn is_create(self) -> bool {
        matches!(self, Self::WriteTruncate | Self::Append)
    }

    /// Returns `true` if opening truncates an existing file to zero length (`"w"`).
    pub const fn is_truncate(self) -> bool {
        matches!(self, Self::WriteTruncate)
    }

    /// Returns the POSIX `O_*` access flag returned by LibTIFF `TIFFGetMode` (`0` = `O_RDONLY`, `2` = `O_RDWR`).
    pub const fn posix_open_mode(self) -> i32 {
        match self {
            Self::Read => 0,
            Self::ReadWrite | Self::WriteTruncate | Self::Append => 2,
        }
    }

    const fn base_flag_str(self) -> &'static str {
        match self {
            Self::Read => "r",
            Self::ReadWrite => "r+",
            Self::WriteTruncate => "w",
            Self::Append => "a",
        }
    }
}

/// Byte-order override requested via open-mode flags `'l'` or `'b'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModeEndianOverride {
    /// Force little-endian byte order (`'l'`).
    Little,
    /// Force big-endian byte order (`'b'`).
    Big,
}

/// Container format override requested via open-mode flags `'4'` or `'8'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModeFormatOverride {
    /// Classic 32-bit offset TIFF (`'4'`).
    Classic,
    /// BigTIFF 64-bit offset TIFF (`'8'`).
    BigTiff,
}

/// Bit fill-order requested via open-mode flags `'H'`, `'B'`, or `'L'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ModeFillOrder {
    /// Most-significant bit first (`FILLORDER_MSB2LSB`, `'B'` / deprecated `'H'`, default).
    #[default]
    Msb2Lsb,
    /// Least-significant bit first (`FILLORDER_LSB2MSB`, `'L'`).
    Lsb2Msb,
}

impl ModeFillOrder {
    /// Returns the LibTIFF `FILLORDER_*` tag constant.
    pub const fn as_tag_value(self) -> u16 {
        match self {
            Self::Msb2Lsb => FILLORDER_MSB2LSB,
            Self::Lsb2Msb => FILLORDER_LSB2MSB,
        }
    }
}

/// Parsed LibTIFF open-mode flags (`TIFFOpen` / `TIFFClientOpen`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMode {
    /// Primary access intent (`r`, `r+`, `w`, `w+`, `a`, `a+`).
    pub access: OpenAccess,
    /// Explicit byte-order override (`'l'` or `'b'`).
    pub endian_override: Option<ModeEndianOverride>,
    /// Explicit Classic (`'4'`) or BigTIFF (`'8'`) format override.
    pub format_override: Option<ModeFormatOverride>,
    /// Bit fill-order setting (`'B'`/`'H'` vs `'L'`).
    pub fill_order: ModeFillOrder,
    /// `true` when deprecated `'H'` host-fill-order flag was specified.
    pub deprecated_host_fill_order: bool,
    /// Whether read-only memory mapping would be permitted in upstream (`'M'` vs `'m'`).
    pub allow_mmap: bool,
    /// Whether single-strip uncompressed strip chopping is enabled (`'C'` vs `'c'`).
    pub strip_chop: bool,
    /// Skip reading initial directory at open (`'h'`).
    pub header_only: bool,
    /// Defer loading full strile offset/bytecount arrays until accessed (`'D'` or `'O'`).
    pub defer_strile_load: bool,
    /// Read-only lazy on-demand strile lookup without upfront directory allocation (`'O'`).
    pub lazy_strile_load: bool,
}

fn bad_mode(mode: &str) -> TiffError {
    TiffError::Diagnostic(Diagnostic::error(
        "TIFFOpen",
        "\"%s\": Bad mode",
        vec![DiagArg::Str(mode.to_owned())],
    ))
}

impl OpenMode {
    /// Parses a LibTIFF mode string (`r`, `w`, `a`, `+`, `l`, `b`, `4`, `8`, `m`, `M`, `c`, `C`,
    /// `h`, `O`, `H`, `B`, `L`, `D`, plus stdio/harmless letters ignored by upstream `switch`)
    /// matching LibTIFF 4.7.2 `TIFFOpen` / `TIFFClientOpen` semantics.
    pub fn parse(mode: &str) -> TiffResult<Self> {
        let bytes = mode.as_bytes();
        let Some(&first) = bytes.first() else {
            return Err(bad_mode(mode));
        };

        let has_plus = bytes.get(1) == Some(&b'+');
        let idx = if has_plus { 2 } else { 1 };

        let access = match (first, has_plus) {
            (b'r', false) => OpenAccess::Read,
            (b'r', true) => OpenAccess::ReadWrite,
            (b'w', _) => OpenAccess::WriteTruncate,
            (b'a', _) => OpenAccess::Append,
            _ => return Err(bad_mode(mode)),
        };

        let mut endian_override: Option<ModeEndianOverride> = None;
        let mut format_override: Option<ModeFormatOverride> = None;
        let mut fill_order_set: Option<ModeFillOrder> = None;
        let mut deprecated_host_fill_order = false;
        let mut mmap_override: Option<bool> = None;
        let mut strip_chop_override: Option<bool> = None;
        let mut header_only = false;
        let mut defer_strile_load = false;
        let mut lazy_strile_load = false;

        for &ch in &bytes[idx..] {
            match ch {
                b'l' => {
                    #[cfg(target_endian = "big")]
                    {
                        endian_override = Some(ModeEndianOverride::Little);
                    }
                    #[cfg(not(target_endian = "big"))]
                    if endian_override.is_none() {
                        endian_override = Some(ModeEndianOverride::Little);
                    }
                }
                b'b' => {
                    #[cfg(not(target_endian = "big"))]
                    {
                        endian_override = Some(ModeEndianOverride::Big);
                    }
                    #[cfg(target_endian = "big")]
                    if endian_override.is_none() {
                        endian_override = Some(ModeEndianOverride::Big);
                    }
                }
                b'4' => {
                    if format_override.is_none() {
                        format_override = Some(ModeFormatOverride::Classic);
                    }
                }
                b'8' => format_override = Some(ModeFormatOverride::BigTiff),
                b'm' => {
                    if access.is_read_only() {
                        mmap_override = Some(false);
                    }
                }
                b'M' => {
                    if access.is_read_only() {
                        mmap_override = Some(true);
                    }
                }
                b'c' => {
                    if access.is_read_only() {
                        strip_chop_override = Some(false);
                    }
                }
                b'C' => {
                    if access.is_read_only() {
                        strip_chop_override = Some(true);
                    }
                }
                b'h' => header_only = true,
                b'D' => defer_strile_load = true,
                b'O' => {
                    if access.is_read_only() {
                        defer_strile_load = true;
                        lazy_strile_load = true;
                    }
                }
                b'H' => {
                    fill_order_set = Some(ModeFillOrder::Msb2Lsb);
                    deprecated_host_fill_order = true;
                }
                b'B' => fill_order_set = Some(ModeFillOrder::Msb2Lsb),
                b'L' => fill_order_set = Some(ModeFillOrder::Lsb2Msb),
                _ => {}
            }
        }

        // Upstream TIFFClientOpen enables TIFF_MAPPED and honors m/M/c/C only when O_RDONLY,
        // and sets TIFF_STRIPCHOP by default only on O_RDONLY and O_RDWR (r / r+), not w / a.
        let allow_mmap = if access.is_read_only() {
            mmap_override.unwrap_or(true)
        } else {
            false
        };
        let strip_chop = match access {
            OpenAccess::Read => strip_chop_override.unwrap_or(true),
            OpenAccess::ReadWrite => true,
            OpenAccess::WriteTruncate | OpenAccess::Append => false,
        };

        Ok(Self {
            access,
            endian_override,
            format_override,
            fill_order: fill_order_set.unwrap_or(ModeFillOrder::Msb2Lsb),
            deprecated_host_fill_order,
            allow_mmap,
            strip_chop,
            header_only,
            defer_strile_load,
            lazy_strile_load,
        })
    }

    /// Returns `true` when deprecated `'H'` host-fill-order mode was specified.
    pub const fn fill_order_h_deprecated(&self) -> bool {
        self.deprecated_host_fill_order
    }

    /// Emits upstream warning diagnostics triggered by open-mode flags (e.g., deprecated `'H'`).
    pub fn emit_mode_warnings(&self, path: &str, diag: &dyn DiagnosticHandler) {
        if self.deprecated_host_fill_order {
            diag.emit(&Diagnostic::warning(
                path.to_owned(),
                "H(ost) mode is deprecated. Since libtiff 4.5.1, it is an alias of 'B' / FILLORDER_MSB2LSB.",
                Vec::new(),
            ));
        }
    }

    /// Formats the normalized canonical LibTIFF mode string representing these effective flags.
    pub fn as_canonical_mode_flags(&self) -> String {
        let mut out = String::with_capacity(10);
        out.push_str(self.access.base_flag_str());
        if let Some(endian) = self.endian_override {
            out.push(match endian {
                ModeEndianOverride::Little => 'l',
                ModeEndianOverride::Big => 'b',
            });
        }
        if let Some(format) = self.format_override {
            out.push(match format {
                ModeFormatOverride::Classic => '4',
                ModeFormatOverride::BigTiff => '8',
            });
        }
        if self.access.is_read_only() && !self.allow_mmap {
            out.push('m');
        }
        if self.access.is_read_only() && !self.strip_chop {
            out.push('c');
        }
        if self.header_only {
            out.push('h');
        }
        if self.fill_order == ModeFillOrder::Lsb2Msb {
            out.push('L');
        }
        if self.lazy_strile_load {
            out.push('O');
        } else if self.defer_strile_load {
            out.push('D');
        }
        out
    }

    /// Returns `true` if creation should emit a BigTIFF header (`'8'` on `'w'`/`'a'`).
    pub const fn creates_big_tiff(&self) -> bool {
        self.access.is_create() && matches!(self.format_override, Some(ModeFormatOverride::BigTiff))
    }
}

impl FromStr for OpenMode {
    type Err = TiffError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for OpenMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_canonical_mode_flags())
    }
}

/// Safe positional I/O interface used by all TIFF file, descriptor, memory, and callback streams.
pub trait TiffIo: Send {
    /// Reads up to `buf.len()` bytes starting at byte `offset`, returning the byte count read.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize>;

    /// Writes up to `buf.len()` bytes starting at byte `offset`, returning the byte count written.
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize>;

    /// Returns the total byte length of the stream.
    fn size(&mut self) -> TiffResult<u64>;

    /// Flushes any buffered writes to the underlying backing store.
    fn flush(&mut self) -> TiffResult<()>;

    /// Seeks to the logical end of the stream and returns the resulting byte offset.
    fn seek_end(&mut self) -> TiffResult<u64> {
        self.size()
    }

    /// Reads the exact number of bytes required to fill `buf` starting at `offset`.
    fn read_exact_at(&mut self, mut offset: u64, mut buf: &mut [u8]) -> TiffResult<()> {
        while !buf.is_empty() {
            let n = self.read_at(offset, buf)?;
            if n == 0 {
                return Err(TiffError::Io {
                    kind: io::ErrorKind::UnexpectedEof,
                    message: format!("unexpected EOF reading at offset {offset}"),
                });
            }
            if n > buf.len() {
                return Err(TiffError::Io {
                    kind: io::ErrorKind::InvalidData,
                    message: format!(
                        "read_at returned {n} bytes exceeding buffer length {}",
                        buf.len()
                    ),
                });
            }
            let Some(next) = offset.checked_add(n as u64) else {
                return Err(TiffError::integer_overflow(IO_MODULE));
            };
            offset = next;
            buf = &mut buf[n..];
        }
        Ok(())
    }

    /// Writes the entire `buf` starting at `offset`.
    fn write_all_at(&mut self, mut offset: u64, mut buf: &[u8]) -> TiffResult<()> {
        while !buf.is_empty() {
            let n = self.write_at(offset, buf)?;
            if n == 0 {
                return Err(TiffError::Io {
                    kind: io::ErrorKind::WriteZero,
                    message: format!("failed to write whole buffer at offset {offset}"),
                });
            }
            if n > buf.len() {
                return Err(TiffError::Io {
                    kind: io::ErrorKind::InvalidData,
                    message: format!(
                        "write_at returned {n} bytes exceeding buffer length {}",
                        buf.len()
                    ),
                });
            }
            let Some(next) = offset.checked_add(n as u64) else {
                return Err(TiffError::integer_overflow(IO_MODULE));
            };
            offset = next;
            buf = &buf[n..];
        }
        Ok(())
    }
}

/// Positional I/O stream wrapping a safe owned [`std::fs::File`] using `pread`/`pwrite` semantics.
#[derive(Debug)]
pub struct FdIo {
    file: File,
    name: String,
    access: OpenAccess,
}

impl FdIo {
    /// Wraps an already-opened [`File`] with read-write capability and a display name.
    pub fn from_file(file: File, name: impl Into<String>) -> Self {
        Self::from_file_with_access(file, name, OpenAccess::ReadWrite)
    }

    /// Wraps an already-opened [`File`] enforcing the specified [`OpenAccess`].
    pub fn from_file_with_access(
        file: File,
        name: impl Into<String>,
        access: OpenAccess,
    ) -> Self {
        Self {
            file,
            name: name.into(),
            access,
        }
    }

    /// Duplicates the underlying file handle via [`File::try_clone`].
    pub fn try_clone_file(&self) -> TiffResult<File> {
        self.file.try_clone().map_err(Into::into)
    }

    /// Returns the stream name (typically the file path or `"fd"`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Updates the tracked stream name (`TIFFSetFileName`).
    pub fn set_name(&mut self, name: impl Into<String>) {
        self.name = name.into();
    }

    /// Returns the configured [`OpenAccess`].
    pub const fn access(&self) -> OpenAccess {
        self.access
    }

    /// Returns a shared reference to the underlying [`File`].
    pub const fn file(&self) -> &File {
        &self.file
    }

    /// Unwraps and returns the underlying [`File`].
    pub fn into_file(self) -> File {
        self.file
    }
}

impl TiffIo for FdIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        self.file.read_at(buf, offset).map_err(Into::into)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        if !self.access.allows_write() {
            return Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: format!("cannot write to read-only TIFF stream '{}'", self.name),
            });
        }
        self.file.write_at(buf, offset).map_err(Into::into)
    }

    fn size(&mut self) -> TiffResult<u64> {
        Ok(self.file.metadata()?.len())
    }

    fn flush(&mut self) -> TiffResult<()> {
        if self.access.allows_write() {
            self.file.flush()?;
        }
        Ok(())
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        self.file.seek(io::SeekFrom::End(0)).map_err(Into::into)
    }
}

/// Safe filesystem-backed positional I/O stream (`FileExt::read_at` / `write_at`).
#[derive(Debug)]
pub struct FileIo {
    inner: FdIo,
}

impl FileIo {
    /// Opens `path` using POSIX flags matching `access`.
    ///
    /// Note: [`OpenAccess::Append`] opens with `.read(true).write(true).create(true)` without
    /// `O_APPEND` so positional `write_at` can patch prior IFD `next_ifd` offsets.
    pub fn open(path: impl AsRef<Path>, access: OpenAccess) -> TiffResult<Self> {
        let path_ref = path.as_ref();
        let mut opts = FsOpenOptions::new();
        opts.read(true);
        match access {
            OpenAccess::Read => {}
            OpenAccess::ReadWrite => {
                opts.write(true);
            }
            OpenAccess::WriteTruncate => {
                opts.write(true).create(true).truncate(true);
            }
            OpenAccess::Append => {
                opts.write(true).create(true);
            }
        }
        let file = opts.open(path_ref)?;
        let display_name = path_ref.to_string_lossy().into_owned();
        Ok(Self {
            inner: FdIo::from_file_with_access(file, display_name, access),
        })
    }

    /// Opens `path` using the access mode from an already-parsed [`OpenMode`].
    pub fn open_with_mode(path: impl AsRef<Path>, mode: &OpenMode) -> TiffResult<Self> {
        Self::open(path, mode.access)
    }

    /// Parses `mode` and opens `path` cleanly.
    pub fn open_str(path: impl AsRef<Path>, mode: &str) -> TiffResult<Self> {
        let parsed = OpenMode::parse(mode)?;
        Self::open_with_mode(path, &parsed)
    }

    /// Returns the file name.
    pub fn name(&self) -> &str {
        self.inner.name()
    }

    /// Returns the [`OpenAccess`] used to open this file.
    pub const fn access(&self) -> OpenAccess {
        self.inner.access()
    }

    /// Duplicates the underlying [`File`] handle safely.
    pub fn try_clone_file(&self) -> TiffResult<File> {
        self.inner.try_clone_file()
    }

    /// Converts this [`FileIo`] into its underlying [`FdIo`].
    pub fn into_fd_io(self) -> FdIo {
        self.inner
    }
}

impl TiffIo for FileIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        self.inner.write_at(offset, buf)
    }

    fn size(&mut self) -> TiffResult<u64> {
        self.inner.size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.inner.flush()
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        self.inner.seek_end()
    }
}

/// In-memory `Vec<u8>` positional I/O stream supporting read, write, append, truncate, and growth.
#[derive(Debug, Clone)]
pub struct MemoryIo {
    data: Vec<u8>,
    name: String,
    access: OpenAccess,
}

impl MemoryIo {
    /// Creates an empty writable [`MemoryIo`].
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            data: Vec::new(),
            name: name.into(),
            access: OpenAccess::ReadWrite,
        }
    }

    /// Wraps an existing byte vector as a writable [`MemoryIo`].
    pub fn from_vec(data: Vec<u8>, name: impl Into<String>) -> Self {
        Self {
            data,
            name: name.into(),
            access: OpenAccess::ReadWrite,
        }
    }

    /// Wraps an existing byte vector as a read-only [`MemoryIo`].
    pub fn read_only(data: Vec<u8>, name: impl Into<String>) -> Self {
        Self {
            data,
            name: name.into(),
            access: OpenAccess::Read,
        }
    }

    /// Creates a [`MemoryIo`] honoring [`OpenAccess`] (clearing `data` on [`OpenAccess::WriteTruncate`]).
    pub fn with_access(mut data: Vec<u8>, name: impl Into<String>, access: OpenAccess) -> Self {
        if access.is_truncate() {
            data.clear();
        }
        Self {
            data,
            name: name.into(),
            access,
        }
    }

    /// Returns a slice of the in-memory bytes.
    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    /// Consumes the stream and returns the backing `Vec<u8>`.
    pub fn into_vec(self) -> Vec<u8> {
        self.data
    }

    /// Returns the stream name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the configured [`OpenAccess`].
    pub const fn access(&self) -> OpenAccess {
        self.access
    }

    fn ensure_len(&mut self, target: usize) -> TiffResult<()> {
        if target > self.data.len() {
            let add = target - self.data.len();
            self.data
                .try_reserve_exact(add)
                .map_err(|_| TiffError::out_of_memory(IO_MODULE, target))?;
            self.data.resize(target, 0);
        }
        Ok(())
    }

    fn try_reserve_for_write(&mut self, additional: usize, target_end: usize) -> TiffResult<()> {
        self.data
            .try_reserve(additional)
            .map_err(|_| TiffError::out_of_memory(IO_MODULE, target_end))
    }

    /// Resizes the in-memory stream to `len` bytes (zero-filling if grown).
    pub fn truncate(&mut self, len: u64) -> TiffResult<()> {
        if !self.access.allows_write() {
            return Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: format!("cannot truncate read-only MemoryIo '{}'", self.name),
            });
        }
        let Ok(target) = isize::try_from(len) else {
            return Err(TiffError::integer_overflow(IO_MODULE));
        };
        let target = target as usize;
        if target > self.data.len() {
            self.ensure_len(target)?;
        } else {
            self.data.truncate(target);
        }
        Ok(())
    }

    /// Appends `bytes` to the end of the buffer, returning the starting write offset.
    pub fn append(&mut self, bytes: &[u8]) -> TiffResult<u64> {
        let off = self.data.len() as u64;
        self.write_all_at(off, bytes)?;
        Ok(off)
    }
}

impl TiffIo for MemoryIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        if buf.is_empty() || offset >= self.data.len() as u64 {
            return Ok(0);
        }
        let start = offset as usize;
        let avail = self.data.len() - start;
        let n = avail.min(buf.len());
        buf[..n].copy_from_slice(&self.data[start..start + n]);
        Ok(n)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        if !self.access.allows_write() {
            return Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: format!("cannot write to read-only MemoryIo '{}'", self.name),
            });
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let Some(end_u64) = offset.checked_add(buf.len() as u64) else {
            return Err(TiffError::integer_overflow(IO_MODULE));
        };
        let Ok(end_isize) = isize::try_from(end_u64) else {
            return Err(TiffError::integer_overflow(IO_MODULE));
        };
        let end = end_isize as usize;
        let start = offset as usize;
        let cur_len = self.data.len();

        if start == cur_len {
            // Fast path: append directly at EOF with geometric growth and no zero-fill.
            self.try_reserve_for_write(buf.len(), end)?;
            self.data.extend_from_slice(buf);
        } else if start > cur_len {
            // Sparse write past EOF: reserve gap + payload geometrically, zero-fill gap only.
            self.try_reserve_for_write(end - cur_len, end)?;
            self.data.resize(start, 0);
            self.data.extend_from_slice(buf);
        } else {
            let overlap = cur_len - start;
            if buf.len() <= overlap {
                self.data[start..end].copy_from_slice(buf);
            } else {
                self.try_reserve_for_write(buf.len() - overlap, end)?;
                self.data[start..cur_len].copy_from_slice(&buf[..overlap]);
                self.data.extend_from_slice(&buf[overlap..]);
            }
        }
        Ok(buf.len())
    }

    fn size(&mut self) -> TiffResult<u64> {
        Ok(self.data.len() as u64)
    }

    fn flush(&mut self) -> TiffResult<()> {
        Ok(())
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        Ok(self.data.len() as u64)
    }
}

/// Seek origin matching POSIX `SEEK_SET`, `SEEK_CUR`, and `SEEK_END`.
#[repr(i32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SeekOrigin {
    /// Seek relative to byte 0 (`SEEK_SET`).
    Start = 0,
    /// Seek relative to the current position (`SEEK_CUR`).
    Current = 1,
    /// Seek relative to the end of stream (`SEEK_END`).
    End = 2,
}

/// Safe callback operations backing [`ClientCallbackIo`] without raw pointers.
pub trait ClientIoOps: Send {
    /// Reads from the current stream position into `buf`.
    fn read(&mut self, buf: &mut [u8]) -> TiffResult<usize>;
    /// Writes `buf` at the current stream position.
    fn write(&mut self, buf: &[u8]) -> TiffResult<usize>;
    /// Seeks relative to `origin`, returning the resulting absolute byte offset.
    fn seek(&mut self, offset: u64, origin: SeekOrigin) -> TiffResult<u64>;
    /// Closes the underlying client handle.
    fn close(&mut self) -> TiffResult<()>;
    /// Returns the total byte size of the client stream.
    fn size(&mut self) -> TiffResult<u64>;
}

/// Closure-backed adapter implementing [`ClientIoOps`].
pub struct ClosureClientIo<R, W, S, C, Z> {
    read_fn: R,
    write_fn: W,
    seek_fn: S,
    close_fn: C,
    size_fn: Z,
}

impl<R, W, S, C, Z> ClosureClientIo<R, W, S, C, Z>
where
    R: FnMut(&mut [u8]) -> TiffResult<usize> + Send,
    W: FnMut(&[u8]) -> TiffResult<usize> + Send,
    S: FnMut(u64, SeekOrigin) -> TiffResult<u64> + Send,
    C: FnMut() -> TiffResult<()> + Send,
    Z: FnMut() -> TiffResult<u64> + Send,
{
    /// Creates a [`ClosureClientIo`] from safe Rust closures.
    pub fn new(read_fn: R, write_fn: W, seek_fn: S, close_fn: C, size_fn: Z) -> Self {
        Self {
            read_fn,
            write_fn,
            seek_fn,
            close_fn,
            size_fn,
        }
    }
}

impl<R, W, S, C, Z> ClientIoOps for ClosureClientIo<R, W, S, C, Z>
where
    R: FnMut(&mut [u8]) -> TiffResult<usize> + Send,
    W: FnMut(&[u8]) -> TiffResult<usize> + Send,
    S: FnMut(u64, SeekOrigin) -> TiffResult<u64> + Send,
    C: FnMut() -> TiffResult<()> + Send,
    Z: FnMut() -> TiffResult<u64> + Send,
{
    fn read(&mut self, buf: &mut [u8]) -> TiffResult<usize> {
        (self.read_fn)(buf)
    }

    fn write(&mut self, buf: &[u8]) -> TiffResult<usize> {
        (self.write_fn)(buf)
    }

    fn seek(&mut self, offset: u64, origin: SeekOrigin) -> TiffResult<u64> {
        (self.seek_fn)(offset, origin)
    }

    fn close(&mut self) -> TiffResult<()> {
        (self.close_fn)()
    }

    fn size(&mut self) -> TiffResult<u64> {
        (self.size_fn)()
    }
}

/// Safe callback-based positional I/O stream tracking logical seek position across calls.
pub struct ClientCallbackIo {
    ops: Box<dyn ClientIoOps>,
    name: String,
    pos: u64,
    pos_known: bool,
    closed: bool,
    close_armed: bool,
}

impl fmt::Debug for ClientCallbackIo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientCallbackIo")
            .field("name", &self.name)
            .field("pos", &self.pos)
            .field("pos_known", &self.pos_known)
            .field("closed", &self.closed)
            .field("close_armed", &self.close_armed)
            .finish()
    }
}

impl ClientCallbackIo {
    /// Creates a [`ClientCallbackIo`] wrapping `ops`.
    pub fn new(ops: Box<dyn ClientIoOps>, name: impl Into<String>) -> Self {
        Self {
            ops,
            name: name.into(),
            pos: 0,
            pos_known: false,
            closed: false,
            close_armed: true,
        }
    }

    /// Creates a [`ClientCallbackIo`] directly from safe closures.
    pub fn from_closures<R, W, S, C, Z>(
        name: impl Into<String>,
        read_fn: R,
        write_fn: W,
        seek_fn: S,
        close_fn: C,
        size_fn: Z,
    ) -> Self
    where
        R: FnMut(&mut [u8]) -> TiffResult<usize> + Send + 'static,
        W: FnMut(&[u8]) -> TiffResult<usize> + Send + 'static,
        S: FnMut(u64, SeekOrigin) -> TiffResult<u64> + Send + 'static,
        C: FnMut() -> TiffResult<()> + Send + 'static,
        Z: FnMut() -> TiffResult<u64> + Send + 'static,
    {
        Self::new(
            Box::new(ClosureClientIo::new(
                read_fn, write_fn, seek_fn, close_fn, size_fn,
            )),
            name,
        )
    }

    /// Returns the stream name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the currently tracked absolute seek offset if known.
    pub const fn current_pos(&self) -> Option<u64> {
        if self.pos_known {
            Some(self.pos)
        } else {
            None
        }
    }

    /// Returns `true` after [`Self::close`] has been called.
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Returns `true` while [`Drop`] is armed to invoke the underlying close callback.
    pub const fn is_close_armed(&self) -> bool {
        self.close_armed
    }

    /// Disarms the automatic close-callback invocation on [`Drop`] (used by `TIFFCleanup`).
    pub fn disarm_close(&mut self) {
        self.close_armed = false;
    }

    /// Closes the underlying client stream (idempotent if already closed).
    pub fn close(&mut self) -> TiffResult<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.close_armed = false;
        self.pos_known = false;
        self.ops.close()
    }

    fn ensure_open(&self) -> TiffResult<()> {
        if self.closed {
            return Err(TiffError::Io {
                kind: io::ErrorKind::BrokenPipe,
                message: format!("TIFF callback stream '{}' is already closed", self.name),
            });
        }
        Ok(())
    }

    fn seek_to(&mut self, offset: u64) -> TiffResult<()> {
        self.pos_known = false;
        let actual = self.ops.seek(offset, SeekOrigin::Start)?;
        if actual != offset {
            return Err(TiffError::Io {
                kind: io::ErrorKind::InvalidInput,
                message: format!(
                    "seek to offset {offset} on '{}' landed at {actual}",
                    self.name
                ),
            });
        }
        Ok(())
    }

    fn finish_client_io(
        &mut self,
        start_offset: u64,
        res: TiffResult<usize>,
        limit: usize,
        op: &str,
    ) -> TiffResult<usize> {
        match res {
            Ok(n) if n <= limit => {
                let Some(next) = start_offset.checked_add(n as u64) else {
                    return Err(TiffError::integer_overflow(IO_MODULE));
                };
                self.pos = next;
                self.pos_known = true;
                Ok(n)
            }
            Ok(n) => Err(TiffError::Io {
                kind: io::ErrorKind::InvalidData,
                message: format!(
                    "client {op} returned {n} bytes exceeding buffer length {limit}"
                ),
            }),
            Err(e) => Err(e),
        }
    }
}

impl Drop for ClientCallbackIo {
    fn drop(&mut self) {
        if !self.closed && self.close_armed {
            self.closed = true;
            self.close_armed = false;
            self.pos_known = false;
            let _ = self.ops.close();
        }
    }
}

impl TiffIo for ClientCallbackIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        self.ensure_open()?;
        if buf.is_empty() {
            return Ok(0);
        }
        self.seek_to(offset)?;
        self.pos_known = false;
        let res = self.ops.read(buf);
        self.finish_client_io(offset, res, buf.len(), "read")
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        self.ensure_open()?;
        if buf.is_empty() {
            return Ok(0);
        }
        self.seek_to(offset)?;
        self.pos_known = false;
        let res = self.ops.write(buf);
        self.finish_client_io(offset, res, buf.len(), "write")
    }

    fn size(&mut self) -> TiffResult<u64> {
        self.ensure_open()?;
        self.pos_known = false;
        self.ops.size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.ensure_open()?;
        Ok(())
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        self.ensure_open()?;
        self.pos_known = false;
        let end = self.ops.seek(0, SeekOrigin::End)?;
        self.pos = end;
        self.pos_known = true;
        Ok(end)
    }
}

/// Sink for structured LibTIFF error and warning diagnostics (`Rev-ABI BUG-023`).
pub trait DiagnosticHandler: Send + Sync {
    /// Emits a structured warning or error diagnostic.
    fn emit(&self, diag: &Diagnostic);
}

impl<T: DiagnosticHandler + ?Sized> DiagnosticHandler for Arc<T> {
    fn emit(&self, diag: &Diagnostic) {
        (**self).emit(diag);
    }
}

/// Diagnostic sink that silently discards all diagnostics.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoopDiagnosticHandler;

impl DiagnosticHandler for NoopDiagnosticHandler {
    fn emit(&self, _diag: &Diagnostic) {}
}

/// Closure-backed [`DiagnosticHandler`].
pub struct FnDiagnosticHandler<F>(pub F);

impl<F> FnDiagnosticHandler<F>
where
    F: Fn(&Diagnostic) + Send + Sync,
{
    /// Wraps a `Fn(&Diagnostic)` callback as a [`DiagnosticHandler`].
    pub fn new(f: F) -> Self {
        Self(f)
    }
}

impl<F> DiagnosticHandler for FnDiagnosticHandler<F>
where
    F: Fn(&Diagnostic) + Send + Sync,
{
    fn emit(&self, diag: &Diagnostic) {
        (self.0)(diag);
    }
}

/// Thread-safe diagnostic collector backed by a [`Mutex`].
#[derive(Debug, Default)]
pub struct VecDiagnosticHandler {
    diagnostics: Mutex<Vec<Diagnostic>>,
}

impl VecDiagnosticHandler {
    /// Creates an empty [`VecDiagnosticHandler`].
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_diagnostics(&self) -> MutexGuard<'_, Vec<Diagnostic>> {
        self.diagnostics
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Returns a cloned snapshot of all captured diagnostics.
    pub fn snapshot(&self) -> Vec<Diagnostic> {
        self.lock_diagnostics().clone()
    }

    /// Drains and returns all captured diagnostics.
    pub fn take_all(&self) -> Vec<Diagnostic> {
        std::mem::take(&mut *self.lock_diagnostics())
    }

    /// Clears all captured diagnostics.
    pub fn clear(&self) {
        self.lock_diagnostics().clear();
    }

    /// Returns the number of captured diagnostics.
    pub fn len(&self) -> usize {
        self.lock_diagnostics().len()
    }

    /// Returns `true` if no diagnostics have been captured.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns all captured error diagnostics (`!is_warning`).
    pub fn errors(&self) -> Vec<Diagnostic> {
        self.snapshot()
            .into_iter()
            .filter(|d| !d.is_warning)
            .collect()
    }

    /// Returns all captured warning diagnostics (`is_warning`).
    pub fn warnings(&self) -> Vec<Diagnostic> {
        self.snapshot()
            .into_iter()
            .filter(|d| d.is_warning)
            .collect()
    }
}

impl DiagnosticHandler for VecDiagnosticHandler {
    fn emit(&self, diag: &Diagnostic) {
        self.lock_diagnostics().push(diag.clone());
    }
}

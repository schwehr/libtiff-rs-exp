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

//! Classic and BigTIFF Image File Directory (IFD) parsing, serialization, lazy strile
//! access (`'D'` / `'O'`), cycle tracking, and in-place patching.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult, FMT_IFD_LOOP, FMT_UNKNOWN_FIELD};
use tiff_core::math::{add_64, cast_u64_to_ssize, multiply_64};
use tiff_core::tags::{
    TiffDataType, TIFFTAG_EXIFIFD, TIFFTAG_GPSIFD, TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS,
    TIFFTAG_SUBIFD, TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEOFFSETS,
};

use crate::field::FieldRegistry;
use crate::header::{Endian, TiffHeader};
use crate::stream::{DiagnosticHandler, OpenMode, TiffIo};
use crate::tag_value::TagValue;

#[cfg(test)]
#[path = "ifd_tests.rs"]
mod ifd_tests;

/// Maximum number of directories allowed in a single TIFF file chain (`TIFF_MAX_DIR_COUNT`).
pub const TIFF_MAX_DIR_COUNT: usize = 1_048_576;
/// Classic 32-bit TIFF maximum representable file offset (`u32::MAX`).
pub const CLASSIC_MAX_OFFSET: u64 = u32::MAX as u64;

const IFD_READ_MODULE: &str = "TIFFFetchDirectory";
const IFD_WRITE_MODULE: &str = "TIFFWriteDirectory";
const STRILE_MODULE: &str = "_TIFFFetchStrileValue";

/// Returns `true` if `tag` is a strip/tile offset or byte-count tag.
#[inline]
pub const fn is_strile_tag(tag: u16) -> bool {
    matches!(
        tag as u32,
        TIFFTAG_STRIPOFFSETS | TIFFTAG_STRIPBYTECOUNTS | TIFFTAG_TILEOFFSETS | TIFFTAG_TILEBYTECOUNTS
    )
}

/// Returns `true` if `tag` is a strip/tile offset tag (`StripOffsets` or `TileOffsets`).
#[inline]
pub const fn is_strile_offset_tag(tag: u16) -> bool {
    matches!(tag as u32, TIFFTAG_STRIPOFFSETS | TIFFTAG_TILEOFFSETS)
}

/// Returns `true` if `tag` is a strip/tile byte-count tag (`StripByteCounts` or `TileByteCounts`).
#[inline]
pub const fn is_strile_bytecount_tag(tag: u16) -> bool {
    matches!(tag as u32, TIFFTAG_STRIPBYTECOUNTS | TIFFTAG_TILEBYTECOUNTS)
}

#[inline]
fn ifd_geometry_sizes(is_big_tiff: bool) -> (u64, u64, u64, usize) {
    if is_big_tiff {
        (8, 20, 8, 8)
    } else {
        (2, 12, 4, 4)
    }
}

#[inline]
fn decode_u16_slice(endian: Endian, slice: &[u8]) -> u16 {
    endian.decode_u16([slice[0], slice[1]])
}

#[inline]
fn decode_u32_slice(endian: Endian, slice: &[u8]) -> u32 {
    endian.decode_u32([slice[0], slice[1], slice[2], slice[3]])
}

#[inline]
fn decode_u64_slice(endian: Endian, slice: &[u8]) -> u64 {
    endian.decode_u64([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ])
}

/// Aligns `offset` upward to a 2-byte word boundary and enforces the Classic 4 GiB cap.
pub fn align_even(offset: u64, is_big_tiff: bool, module: &'static str) -> TiffResult<u64> {
    let aligned = if offset & 1 == 0 {
        offset
    } else {
        add_64(offset, 1, module)?
    };
    if !is_big_tiff && aligned > CLASSIC_MAX_OFFSET {
        return Err(TiffError::MaxFileSizeExceeded {
            module: Cow::Borrowed(module),
        });
    }
    Ok(aligned)
}

#[inline]
fn check_classic_end(end: u64, is_big_tiff: bool, module: &'static str) -> TiffResult<()> {
    if !is_big_tiff && end > CLASSIC_MAX_OFFSET {
        return Err(TiffError::MaxFileSizeExceeded {
            module: Cow::Borrowed(module),
        });
    }
    Ok(())
}

#[inline]
pub(crate) fn encode_offset(
    offset: u64,
    is_big_tiff: bool,
    endian: Endian,
    module: &'static str,
) -> TiffResult<[u8; 8]> {
    let mut out = [0_u8; 8];
    if is_big_tiff {
        out.copy_from_slice(&endian.encode_u64(offset));
    } else {
        let off32 = u32::try_from(offset).map_err(|_| TiffError::MaxFileSizeExceeded {
            module: Cow::Borrowed(module),
        })?;
        out[..4].copy_from_slice(&endian.encode_u32(off32));
    }
    Ok(out)
}

/// On-disk location metadata for a strip/tile offset or byte-count array, supporting lazy `'D'`
/// loading and O(1) `'O'` single-element lookups across `SHORT`, `LONG`, and `LONG8`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrileArrayLocation {
    /// Tag code (`StripOffsets`, `StripByteCounts`, `TileOffsets`, or `TileByteCounts`).
    pub tag: u16,
    /// On-disk element type (`Short`, `Long`, or `Long8`).
    pub data_type: TiffDataType,
    /// Number of elements in the array.
    pub count: u64,
    /// Raw integer value decoded from the IFD entry's value/offset slot.
    pub inline_or_offset: u64,
    /// `true` when the entire array fits inline within the IFD entry slot (`<= 4` or `<= 8` bytes).
    pub is_inline: bool,
    /// Raw bytes copied from the IFD entry's value/offset slot (padded with trailing zeros).
    pub inline_bytes: [u8; 8],
    /// Out-of-line file byte offset (`0` when `is_inline` is `true`).
    pub data_offset: u64,
}

#[derive(Clone, Copy)]
enum StrileWidth {
    Short = 2,
    Long = 4,
    Long8 = 8,
}

impl StrileWidth {
    #[inline]
    fn decode(self, raw: &[u8], endian: Endian) -> u64 {
        match self {
            Self::Short => u64::from(decode_u16_slice(endian, raw)),
            Self::Long => u64::from(decode_u32_slice(endian, raw)),
            Self::Long8 => decode_u64_slice(endian, raw),
        }
    }
}

impl StrileArrayLocation {
    fn strile_width(&self) -> TiffResult<StrileWidth> {
        match self.data_type {
            TiffDataType::Short => Ok(StrileWidth::Short),
            TiffDataType::Long => Ok(StrileWidth::Long),
            TiffDataType::Long8 => Ok(StrileWidth::Long8),
            _ => Err(TiffError::InvalidTagValue {
                tag: u32::from(self.tag),
                message: format!(
                    "Invalid data type {:?} for strile tag {}",
                    self.data_type, self.tag
                ),
            }),
        }
    }

    /// Returns the element byte width (`2`, `4`, or `8`) for valid strile types (`Short`, `Long`,
    /// `Long8`), or an error for unsupported types.
    pub fn elem_width(&self) -> TiffResult<u64> {
        self.strile_width().map(|w| w as u64)
    }

    /// Reads a single strile element at `index` in O(1) (`'O'` mode) via `read_exact_at`, without
    /// allocating or loading the entire array.
    pub fn read_element_at(
        &self,
        index: u64,
        io: &mut dyn TiffIo,
        endian: Endian,
    ) -> TiffResult<u64> {
        if index >= self.count {
            return Err(TiffError::InvalidIfd(format!(
                "Strile index {index} out of range (count {}) for tag {}",
                self.count, self.tag
            )));
        }
        let sw = self.strile_width()?;
        let width = sw as usize;
        if self.is_inline {
            let start = (index as usize) * width;
            let end = start + width;
            if end > self.inline_bytes.len() {
                return Err(TiffError::InvalidIfd(
                    "Inline strile entry out of bounds".into(),
                ));
            }
            return Ok(sw.decode(&self.inline_bytes[start..end], endian));
        }

        let delta = multiply_64(index, width as u64, STRILE_MODULE)?;
        let byte_off = add_64(self.data_offset, delta, STRILE_MODULE)?;
        let mut buf = [0_u8; 8];
        io.read_exact_at(byte_off, &mut buf[..width])?;
        Ok(sw.decode(&buf[..width], endian))
    }

    /// Loads the full strile array into a `Vec<u64>` (`'D'` deferred-load materialization),
    /// validating bounds against file size and [`AllocTracker`] limits before reserving memory.
    pub fn load_all(
        &self,
        io: &mut dyn TiffIo,
        endian: Endian,
        tracker: &mut AllocTracker,
    ) -> TiffResult<Vec<u64>> {
        let sw = self.strile_width()?;
        let width = sw as u64;
        if self.count == 0 {
            return Ok(Vec::new());
        }
        let count_usize = cast_u64_to_ssize(self.count, STRILE_MODULE)? as usize;
        let byte_len = multiply_64(self.count, width, STRILE_MODULE)?;
        let width_usize = width as usize;

        if self.is_inline {
            let byte_len_usize = byte_len as usize;
            if byte_len_usize > self.inline_bytes.len() {
                return Err(TiffError::InvalidIfd(
                    "Inline strile byte length exceeds slot capacity".into(),
                ));
            }
            let mut out = Vec::new();
            tracker.try_reserve_vec(&mut out, count_usize, STRILE_MODULE)?;
            for chunk in self.inline_bytes[..byte_len_usize].chunks_exact(width_usize) {
                out.push(sw.decode(chunk, endian));
            }
            return Ok(out);
        }

        let end_off = add_64(self.data_offset, byte_len, STRILE_MODULE)?;
        let file_size = io.size()?;
        if end_off > file_size {
            return Err(TiffError::InvalidIfd(format!(
                "Strile array byte range [{}, {end_off}) exceeds file size {file_size}",
                self.data_offset
            )));
        }

        let mut out = Vec::new();
        tracker.try_reserve_vec(&mut out, count_usize, STRILE_MODULE)?;

        // Read via a stack buffer (8192 is divisible by 2, 4, and 8) to avoid doubling peak heap.
        let mut buf = [0_u8; 8192];
        let mut remaining = byte_len;
        let mut cursor = self.data_offset;
        while remaining > 0 {
            let step = (remaining.min(buf.len() as u64)) as usize;
            io.read_exact_at(cursor, &mut buf[..step])?;
            for chunk in buf[..step].chunks_exact(width_usize) {
                out.push(sw.decode(chunk, endian));
            }
            cursor += step as u64;
            remaining -= step as u64;
        }
        Ok(out)
    }

    /// Resolves strile element `index` from `self` using `'O'` on-demand single-element reads
    /// (`on_demand == true`) or `'D'` load-and-cache (`on_demand == false`).
    pub fn lookup_with_err(
        &self,
        index: u32,
        cache: &mut Option<Vec<u64>>,
        on_demand: bool,
        io: &mut dyn TiffIo,
        endian: Endian,
        tracker: &mut AllocTracker,
    ) -> TiffResult<u64> {
        if on_demand {
            return self.read_element_at(u64::from(index), io, endian);
        }
        let loaded = self.load_all(io, endian, tracker)?;
        let val = loaded.get(index as usize).copied();
        *cache = Some(loaded);
        val.ok_or_else(|| {
            TiffError::InvalidIfd(format!(
                "Strile index {index} out of range (count {})",
                self.count
            ))
        })
    }
}

/// Raw parsed IFD directory entry preserving original field type, count, payload bytes, and slot offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawIfdEntry {
    /// 16-bit TIFF tag identifier.
    pub tag: u16,
    /// On-disk TIFF data type.
    pub field_type: TiffDataType,
    /// Number of elements recorded in the directory entry.
    pub count: u64,
    /// Raw payload bytes (inline slot bytes when deferred/inline, or full out-of-line bytes).
    pub raw_value_bytes: Vec<u8>,
    /// File byte offset of this entry's 4-byte or 8-byte inline/offset slot.
    pub inline_slot_offset: u64,
}

/// Decoded IFD directory table with entry offsets, typed tag map, and lazy strile descriptors.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedIfd {
    /// Raw directory entries read from disk (excluding ignored invalid/duplicate entries).
    pub entries: Vec<RawIfdEntry>,
    /// Decoded tag values keyed by 16-bit tag code.
    pub values: BTreeMap<u16, TagValue>,
    /// File byte offset of the next IFD (`0` if last).
    pub next_ifd_offset: u64,
    /// File byte offset where the IFD entry count begins.
    pub entry_count_offset: u64,
    /// File byte offset of the trailing `next_ifd` pointer field.
    pub next_ifd_ptr_offset: u64,
    /// Location descriptor for `StripOffsets` or `TileOffsets`, if present.
    pub strile_offsets_loc: Option<StrileArrayLocation>,
    /// Location descriptor for `StripByteCounts` or `TileByteCounts`, if present.
    pub strile_bytecounts_loc: Option<StrileArrayLocation>,
    /// Cached strip/tile offsets when eagerly loaded or materialized under `'D'` mode.
    pub cached_strile_offsets: Option<Vec<u64>>,
    /// Cached strip/tile byte counts when eagerly loaded or materialized under `'D'` mode.
    pub cached_strile_bytecounts: Option<Vec<u64>>,
    /// When `true` (`'O'` mode), strile lookups use single-element O(1) `read_exact_at` without caching.
    pub on_demand_strile: bool,
}

impl ParsedIfd {
    /// Looks up strile offset `index`, supporting cached vectors, `'D'` deferred load-and-cache,
    /// and `'O'` on-demand single-element reads.
    pub fn get_strile_offset_with_err(
        &mut self,
        index: u32,
        io: &mut dyn TiffIo,
        endian: Endian,
        tracker: &mut AllocTracker,
    ) -> TiffResult<u64> {
        lookup_strile_slot(
            index,
            &mut self.cached_strile_offsets,
            self.strile_offsets_loc.as_ref(),
            self.on_demand_strile,
            io,
            endian,
            tracker,
            "StripOffsets/TileOffsets",
        )
    }

    /// Looks up strile byte count `index`, supporting cached vectors, `'D'` deferred
    /// load-and-cache, and `'O'` on-demand single-element reads.
    pub fn get_strile_byte_count_with_err(
        &mut self,
        index: u32,
        io: &mut dyn TiffIo,
        endian: Endian,
        tracker: &mut AllocTracker,
    ) -> TiffResult<u64> {
        lookup_strile_slot(
            index,
            &mut self.cached_strile_bytecounts,
            self.strile_bytecounts_loc.as_ref(),
            self.on_demand_strile,
            io,
            endian,
            tracker,
            "StripByteCounts/TileByteCounts",
        )
    }
}

/// Shared lookup helper supporting cached vectors, `'D'` deferred materialization, and `'O'` O(1) reads.
#[allow(clippy::too_many_arguments)]
pub(crate) fn lookup_strile_slot(
    index: u32,
    cache: &mut Option<Vec<u64>>,
    loc: Option<&StrileArrayLocation>,
    on_demand: bool,
    io: &mut dyn TiffIo,
    endian: Endian,
    tracker: &mut AllocTracker,
    label: &str,
) -> TiffResult<u64> {
    if let Some(vec) = cache.as_ref() {
        return vec.get(index as usize).copied().ok_or_else(|| {
            TiffError::InvalidIfd(format!(
                "{label} index {index} out of range (count {})",
                vec.len()
            ))
        });
    }
    let Some(loc) = loc else {
        return Err(TiffError::InvalidIfd(format!(
            "Missing {label} array in directory"
        )));
    };
    loc.lookup_with_err(index, cache, on_demand, io, endian, tracker)
}

/// Extracts `Vec<u64>` from an integer/IFD [`TagValue`] (`Short`, `Long`, `Ifd`, `Long8`, `Ifd8`).
pub(crate) fn tag_value_to_u64_vec(val: &TagValue) -> Option<Vec<u64>> {
    match val {
        TagValue::Short(v) => Some(v.iter().map(|&x| u64::from(x)).collect()),
        TagValue::Long(v) | TagValue::Ifd(v) => Some(v.iter().map(|&x| u64::from(x)).collect()),
        TagValue::Long8(v) | TagValue::Ifd8(v) => Some(v.clone()),
        _ => None,
    }
}

/// Metadata recorded when writing placeholder strile entries under `defer_strile_array_writing`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredStrilePatch {
    /// Strile tag (`StripOffsets`, `StripByteCounts`, `TileOffsets`, or `TileByteCounts`).
    pub tag: u16,
    /// Byte offset of the 12-byte (Classic) or 20-byte (BigTIFF) IFD entry on disk.
    pub entry_offset: u64,
    /// Default target data type (`Long` for Classic, `Long8` for BigTIFF).
    pub data_type: TiffDataType,
    /// Initial element count recorded when the placeholder entry was written.
    pub count: u64,
}

/// Summary of an IFD serialization emitted by [`write_ifd`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenIfd {
    /// File byte offset where the IFD begins.
    pub ifd_offset: u64,
    /// File byte offset of the trailing `next_ifd` pointer field.
    pub next_ifd_ptr_offset: u64,
    /// 2-byte aligned offset immediately following the IFD and all its out-of-line payloads.
    pub end_offset: u64,
    /// File byte offsets of each written IFD entry table row keyed by tag.
    pub entry_offsets: BTreeMap<u16, u64>,
    /// Byte offset of the `SubIFD` offset slot/array (inline if count == 1, out-of-line otherwise).
    pub subifd_array_offset: Option<u64>,
    /// Deferred strile patch records if `defer_strile_array_writing` was enabled.
    pub deferred_strile_patches: Vec<DeferredStrilePatch>,
}

/// Detects cyclic IFD offset chains and enforces a configurable maximum directory count cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CycleTracker {
    visited: HashSet<u64>,
    dir_indices: HashMap<u64, u32>,
    max_dir_count: usize,
}

impl Default for CycleTracker {
    fn default() -> Self {
        Self::new(TIFF_MAX_DIR_COUNT)
    }
}

impl CycleTracker {
    /// Creates a [`CycleTracker`] enforcing at most `max_dir_count` directories.
    pub fn new(max_dir_count: usize) -> Self {
        Self {
            visited: HashSet::new(),
            dir_indices: HashMap::new(),
            max_dir_count,
        }
    }

    /// Returns the configured maximum directory count cap.
    pub const fn max_dir_count(&self) -> usize {
        self.max_dir_count
    }

    /// Updates the maximum directory count cap.
    pub fn set_max_dir_count(&mut self, max_dir_count: usize) {
        self.max_dir_count = max_dir_count;
    }

    /// Returns the number of unique visited directory offsets.
    pub fn len(&self) -> usize {
        self.visited.len()
    }

    /// Returns `true` if no directory offsets have been recorded yet.
    pub fn is_empty(&self) -> bool {
        self.visited.is_empty()
    }

    /// Clears all recorded directory offsets.
    pub fn clear(&mut self) {
        self.visited.clear();
        self.dir_indices.clear();
    }

    /// Removes `offset` from tracked visited sets (used when unlinking or relocating an IFD).
    pub fn remove(&mut self, offset: u64) {
        self.visited.remove(&offset);
        self.dir_indices.remove(&offset);
    }

    /// Returns `true` if `offset` has already been visited.
    pub fn contains(&self, offset: u64) -> bool {
        self.visited.contains(&offset)
    }

    /// Records a visit to `offset` at `dir_index`, rejecting loops (`FMT_IFD_LOOP` warning +
    /// [`TiffError::IfdLoop`]) and exceeding `max_dir_count`.
    pub fn record_visit(
        &mut self,
        dir_index: u32,
        offset: u64,
        diag: &dyn DiagnosticHandler,
    ) -> TiffResult<()> {
        if self.visited.contains(&offset) {
            let existing = self.dir_indices.get(&offset).copied().unwrap_or(dir_index);
            diag.emit(&Diagnostic::warning(
                "_TIFFCheckDirNumberAndOffset",
                FMT_IFD_LOOP,
                vec![
                    DiagArg::I32(dir_index as i32),
                    DiagArg::U32(existing),
                    DiagArg::U64(offset),
                    DiagArg::U64(offset),
                ],
            ));
            return Err(TiffError::IfdLoop {
                dir_index: existing,
                offset,
            });
        }
        if self.visited.len() >= self.max_dir_count {
            return Err(TiffError::InvalidIfd(format!(
                "TIFF directory count exceeds maximum limit {}",
                self.max_dir_count
            )));
        }
        self.visited.insert(offset);
        self.dir_indices.insert(offset, dir_index);
        Ok(())
    }
}

/// Validates IFD header bounds and reads `(entry_count, entries_start, next_ifd_ptr_offset, next_ifd_offset)`.
pub(crate) fn peek_ifd_header_with_size(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
) -> TiffResult<(u64, u64, u64, u64, u64)> {
    if ifd_offset == 0 {
        return Err(TiffError::InvalidIfd("Cannot read IFD at offset 0".into()));
    }
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    check_classic_end(ifd_offset, is_big, IFD_READ_MODULE)?;

    let file_size = io.size()?;
    let (count_size, entry_size, next_ptr_size, _) = ifd_geometry_sizes(is_big);
    let entries_start = add_64(ifd_offset, count_size, IFD_READ_MODULE)?;
    if entries_start > file_size {
        return Err(TiffError::InvalidIfd(format!(
            "IFD offset {ifd_offset} exceeds file size {file_size}"
        )));
    }

    let entry_count = if is_big {
        let mut buf = [0_u8; 8];
        io.read_exact_at(ifd_offset, &mut buf)?;
        endian.decode_u64(buf)
    } else {
        let mut buf = [0_u8; 2];
        io.read_exact_at(ifd_offset, &mut buf)?;
        u64::from(endian.decode_u16(buf))
    };

    if entry_count == 0 {
        return Err(TiffError::InvalidIfd(
            "Sanity check on directory count failed, zero tag directories not supported".into(),
        ));
    }

    let entries_bytes = multiply_64(entry_count, entry_size, IFD_READ_MODULE)?;
    let next_ifd_ptr_offset = add_64(entries_start, entries_bytes, IFD_READ_MODULE)?;
    let ifd_end = add_64(next_ifd_ptr_offset, next_ptr_size, IFD_READ_MODULE)?;
    check_classic_end(ifd_end, is_big, IFD_READ_MODULE)?;
    if ifd_end > file_size {
        return Err(TiffError::InvalidIfd(format!(
            "TIFF directory end {ifd_end} exceeds file size {file_size}"
        )));
    }

    let next_ifd_offset = if is_big {
        let mut buf = [0_u8; 8];
        io.read_exact_at(next_ifd_ptr_offset, &mut buf)?;
        endian.decode_u64(buf)
    } else {
        let mut buf = [0_u8; 4];
        io.read_exact_at(next_ifd_ptr_offset, &mut buf)?;
        u64::from(endian.decode_u32(buf))
    };

    Ok((
        entry_count,
        entries_start,
        next_ifd_ptr_offset,
        next_ifd_offset,
        file_size,
    ))
}

pub(crate) fn peek_ifd_header(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
) -> TiffResult<(u64, u64, u64, u64)> {
    let (entry_count, entries_start, next_ifd_ptr_offset, next_ifd_offset, _) =
        peek_ifd_header_with_size(io, header, ifd_offset)?;
    Ok((entry_count, entries_start, next_ifd_ptr_offset, next_ifd_offset))
}

/// Reads and parses a Classic or BigTIFF IFD at `ifd_offset` with strict bounds, duplicate tag,
/// unknown tag, and lazy strile handling.
#[allow(clippy::too_many_arguments)]
pub fn read_ifd(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
    options: &OpenOptions,
    mode: &OpenMode,
    registry: &mut FieldRegistry,
    tracker: &mut AllocTracker,
    diag: &dyn DiagnosticHandler,
) -> TiffResult<ParsedIfd> {
    let (entry_count, entries_start, next_ifd_ptr_offset, next_ifd_offset, file_size) =
        peek_ifd_header_with_size(io, header, ifd_offset)?;
    let is_big = header.is_big_tiff();
    let (_, entry_size, _, inline_limit) = ifd_geometry_sizes(is_big);
    let count_usize = cast_u64_to_ssize(entry_count, IFD_READ_MODULE)? as usize;
    let entries_bytes = entry_count * entry_size;
    let table_bytes_isize = cast_u64_to_ssize(entries_bytes, IFD_READ_MODULE)?;

    let mut raw_table = tracker.alloc_bytes(table_bytes_isize, IFD_READ_MODULE)?;
    if let Err(e) = io.read_exact_at(entries_start, &mut raw_table) {
        tracker.free_vec_bytes(raw_table);
        return Err(e);
    }

    let mut entries = Vec::new();
    if let Err(e) = tracker.try_reserve_vec(&mut entries, count_usize, IFD_READ_MODULE) {
        tracker.free_vec_bytes(raw_table);
        return Err(e);
    }

    let parse_result = parse_ifd_entries(
        io,
        header,
        &raw_table,
        entries_start,
        entry_size,
        inline_limit,
        file_size,
        options,
        mode,
        registry,
        tracker,
        diag,
        &mut entries,
    );
    tracker.free_vec_bytes(raw_table);
    let (values, strile_offsets_loc, strile_bytecounts_loc, cached_offs, cached_cnts) =
        parse_result?;

    Ok(ParsedIfd {
        entries,
        values,
        next_ifd_offset,
        entry_count_offset: ifd_offset,
        next_ifd_ptr_offset,
        strile_offsets_loc,
        strile_bytecounts_loc,
        cached_strile_offsets: cached_offs,
        cached_strile_bytecounts: cached_cnts,
        on_demand_strile: mode.lazy_strile_load,
    })
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn parse_ifd_entries(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    raw_table: &[u8],
    entries_start: u64,
    entry_size: u64,
    inline_limit: usize,
    file_size: u64,
    options: &OpenOptions,
    mode: &OpenMode,
    registry: &mut FieldRegistry,
    tracker: &mut AllocTracker,
    diag: &dyn DiagnosticHandler,
    entries: &mut Vec<RawIfdEntry>,
) -> TiffResult<(
    BTreeMap<u16, TagValue>,
    Option<StrileArrayLocation>,
    Option<StrileArrayLocation>,
    Option<Vec<u64>>,
    Option<Vec<u64>>,
)> {
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    let entry_size_usize = entry_size as usize;

    let mut values: BTreeMap<u16, TagValue> = BTreeMap::new();
    let mut seen_tags: HashSet<u16> = HashSet::new();
    let mut prev_tag: Option<u16> = None;
    let mut order_warned = false;
    let mut strile_offsets_loc: Option<StrileArrayLocation> = None;
    let mut strile_bytecounts_loc: Option<StrileArrayLocation> = None;
    let mut cached_offs: Option<Vec<u64>> = None;
    let mut cached_cnts: Option<Vec<u64>> = None;

    for (idx, chunk) in raw_table.chunks_exact(entry_size_usize).enumerate() {
        let tag = decode_u16_slice(endian, &chunk[0..2]);
        let raw_type = decode_u16_slice(endian, &chunk[2..4]);
        let count = if is_big {
            decode_u64_slice(endian, &chunk[4..12])
        } else {
            u64::from(decode_u32_slice(endian, &chunk[4..8]))
        };
        let val_slot = if is_big { &chunk[12..20] } else { &chunk[8..12] };
        let inline_slot_offset =
            entries_start + (idx as u64) * entry_size + if is_big { 12 } else { 8 };

        if let Some(pt) = prev_tag {
            if tag < pt && !order_warned {
                order_warned = true;
                diag.emit(&Diagnostic::warning(
                    "TIFFReadDirectory",
                    "Invalid TIFF directory; tags are not sorted in ascending order",
                    Vec::new(),
                ));
            }
        }
        prev_tag = Some(tag);

        if !seen_tags.insert(tag) {
            diag.emit(&Diagnostic::warning(
                "TIFFReadDirectory",
                "Duplicate TIFF directory entry for tag %u (0x%x); ignoring",
                vec![DiagArg::U32(u32::from(tag)), DiagArg::U32(u32::from(tag))],
            ));
            continue;
        }

        let Some(field_type) = TiffDataType::from_u16(raw_type) else {
            diag.emit(&Diagnostic::warning(
                "TIFFReadDirectory",
                "Wrong data type %u for tag %u; tag ignored",
                vec![DiagArg::U32(u32::from(raw_type)), DiagArg::U32(u32::from(tag))],
            ));
            continue;
        };
        if field_type == TiffDataType::Notype {
            diag.emit(&Diagnostic::warning(
                "TIFFReadDirectory",
                "Invalid data type 0 for tag %u; tag ignored",
                vec![DiagArg::U32(u32::from(tag))],
            ));
            continue;
        }

        if let Some(desc) = registry.field_with_tag(u32::from(tag)) {
            if !desc.check_type(field_type) {
                let name = desc.name.as_ref().to_owned();
                diag.emit(&Diagnostic::warning(
                    "TIFFReadDirectory",
                    "Incompatible type for \"%s\"; tag ignored",
                    vec![DiagArg::Str(name)],
                ));
                continue;
            }
        } else {
            if options.warn_about_unknown_tags {
                diag.emit(&Diagnostic::warning(
                    "TIFFReadDirectory",
                    FMT_UNKNOWN_FIELD,
                    vec![DiagArg::U32(u32::from(tag)), DiagArg::U32(u32::from(tag))],
                ));
            }
            registry.register_anonymous(u32::from(tag), field_type);
        }

        let elem_width = u64::from(field_type.data_width());
        let byte_len = multiply_64(count, elem_width, IFD_READ_MODULE)?;
        let is_inline = byte_len <= inline_limit as u64;

        let mut inline_bytes = [0_u8; 8];
        inline_bytes[..val_slot.len()].copy_from_slice(val_slot);
        let inline_or_offset = if is_big {
            decode_u64_slice(endian, val_slot)
        } else {
            u64::from(decode_u32_slice(endian, val_slot))
        };

        if is_strile_tag(tag) {
            let loc = StrileArrayLocation {
                tag,
                data_type: field_type,
                count,
                inline_or_offset,
                is_inline,
                inline_bytes,
                data_offset: if is_inline { 0 } else { inline_or_offset },
            };
            loc.elem_width()?;
            if is_strile_offset_tag(tag) {
                strile_offsets_loc = Some(loc);
            } else {
                strile_bytecounts_loc = Some(loc);
            }

            if mode.defer_strile_load || mode.lazy_strile_load {
                entries.push(RawIfdEntry {
                    tag,
                    field_type,
                    count,
                    raw_value_bytes: val_slot.to_vec(),
                    inline_slot_offset,
                });
                continue;
            }
        }

        let raw_value_bytes = if byte_len == 0 {
            Vec::new()
        } else if is_inline {
            val_slot[..byte_len as usize].to_vec()
        } else {
            let end_off = add_64(inline_or_offset, byte_len, IFD_READ_MODULE)?;
            check_classic_end(end_off, is_big, IFD_READ_MODULE)?;
            if end_off > file_size {
                return Err(TiffError::InvalidIfd(format!(
                    "Tag {tag} payload [{inline_or_offset}, {end_off}) exceeds file size {file_size}"
                )));
            }
            let byte_len_usize = cast_u64_to_ssize(byte_len, IFD_READ_MODULE)? as usize;
            let mut raw = Vec::new();
            tracker.try_reserve_vec(&mut raw, byte_len_usize, IFD_READ_MODULE)?;
            raw.resize(byte_len_usize, 0);
            io.read_exact_at(inline_or_offset, &mut raw)?;
            raw
        };

        let val = TagValue::decode_bytes(field_type, &raw_value_bytes, endian.is_big_endian(), tracker)?;
        if is_strile_offset_tag(tag) {
            cached_offs = tag_value_to_u64_vec(&val);
        } else if is_strile_bytecount_tag(tag) {
            cached_cnts = tag_value_to_u64_vec(&val);
        }

        values.insert(tag, val);
        entries.push(RawIfdEntry {
            tag,
            field_type,
            count,
            raw_value_bytes,
            inline_slot_offset,
        });
    }

    Ok((
        values,
        strile_offsets_loc,
        strile_bytecounts_loc,
        cached_offs,
        cached_cnts,
    ))
}

fn downcast_u64_to_u32_vec(vals: &[u64]) -> TiffResult<Vec<u32>> {
    let mut out = Vec::with_capacity(vals.len());
    for &v in vals {
        let v32 = u32::try_from(v).map_err(|_| TiffError::MaxFileSizeExceeded {
            module: Cow::Borrowed(IFD_WRITE_MODULE),
        })?;
        out.push(v32);
    }
    Ok(out)
}

pub(crate) fn normalize_value_for_disk<'a>(
    tag: u16,
    val: &'a TagValue,
    is_big_tiff: bool,
) -> TiffResult<Cow<'a, TagValue>> {
    let is_subifd = tag as u32 == TIFFTAG_SUBIFD;
    let is_ifd_ptr = matches!(tag as u32, TIFFTAG_EXIFIFD | TIFFTAG_GPSIFD);

    if is_big_tiff {
        if let Some(v) = (is_subifd || is_ifd_ptr)
            .then(|| tag_value_to_u64_vec(val))
            .flatten()
        {
            return Ok(Cow::Owned(if is_subifd {
                TagValue::Ifd8(v)
            } else {
                TagValue::Long8(v)
            }));
        }
        return Ok(Cow::Borrowed(val));
    }

    match val {
        TagValue::Ifd8(v) => Ok(Cow::Owned(TagValue::Ifd(downcast_u64_to_u32_vec(v)?))),
        TagValue::Long8(v) => {
            if is_subifd {
                Ok(Cow::Owned(TagValue::Ifd(downcast_u64_to_u32_vec(v)?)))
            } else {
                Ok(Cow::Owned(TagValue::Long(downcast_u64_to_u32_vec(v)?)))
            }
        }
        TagValue::SLong8(v) => {
            let mut out = Vec::with_capacity(v.len());
            for &x in v {
                let x32 = i32::try_from(x).map_err(|_| TiffError::InvalidTagValue {
                    tag: u32::from(tag),
                    message: format!("SLONG8 value {x} exceeds Classic TIFF 32-bit range"),
                })?;
                out.push(x32);
            }
            Ok(Cow::Owned(TagValue::SLong(out)))
        }
        TagValue::Long(v) if is_subifd => Ok(Cow::Owned(TagValue::Ifd(v.clone()))),
        _ => Ok(Cow::Borrowed(val)),
    }
}

fn encode_ifd_entry(
    dst: &mut [u8],
    is_big_tiff: bool,
    endian: Endian,
    tag: u16,
    data_type: TiffDataType,
    count: u64,
    slot_bytes: &[u8],
) {
    dst[0..2].copy_from_slice(&endian.encode_u16(tag));
    dst[2..4].copy_from_slice(&endian.encode_u16(data_type.as_u16()));
    if is_big_tiff {
        dst[4..12].copy_from_slice(&endian.encode_u64(count));
        dst[12..20].fill(0);
        dst[12..12 + slot_bytes.len()].copy_from_slice(slot_bytes);
    } else {
        dst[4..8].copy_from_slice(&endian.encode_u32(count as u32));
        dst[8..12].fill(0);
        dst[8..8 + slot_bytes.len()].copy_from_slice(slot_bytes);
    }
}

/// Serializes `tags` in ascending tag order starting at `align_even(write_offset)`, writing
/// 2-byte aligned out-of-line payloads and optional deferred strile placeholders.
pub fn write_ifd(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    write_offset: u64,
    tags: &BTreeMap<u16, TagValue>,
    next_ifd_offset: u64,
    defer_strile_array_writing: bool,
    tracker: &mut AllocTracker,
) -> TiffResult<WrittenIfd> {
    let is_big = header.is_big_tiff();
    let ifd_offset = align_even(write_offset, is_big, IFD_WRITE_MODULE)?;
    let (count_size, entry_size, next_ptr_size, inline_limit) = ifd_geometry_sizes(is_big);

    let num_entries = tags.len() as u64;
    if !is_big && num_entries > u64::from(u16::MAX) {
        return Err(TiffError::InvalidIfd(format!(
            "Classic TIFF IFD entry count {num_entries} exceeds u16::MAX"
        )));
    }

    let entries_bytes = num_entries * entry_size;
    let next_ifd_ptr_offset = add_64(ifd_offset, count_size + entries_bytes, IFD_WRITE_MODULE)?;
    let table_end = add_64(next_ifd_ptr_offset, next_ptr_size, IFD_WRITE_MODULE)?;
    check_classic_end(table_end, is_big, IFD_WRITE_MODULE)?;
    check_classic_end(next_ifd_offset, is_big, IFD_WRITE_MODULE)?;

    let table_size = (table_end - ifd_offset) as usize;
    let mut table_buf = tracker.alloc_bytes(table_size as isize, IFD_WRITE_MODULE)?;
    let write_res = serialize_ifd_body(
        io,
        header,
        ifd_offset,
        table_end,
        &mut table_buf,
        tags,
        next_ifd_offset,
        defer_strile_array_writing,
        tracker,
        count_size,
        entry_size,
        inline_limit,
    );
    if write_res.is_ok() {
        let io_res = io.write_all_at(ifd_offset, &table_buf);
        tracker.free_vec_bytes(table_buf);
        io_res?;
    } else {
        tracker.free_vec_bytes(table_buf);
    }
    write_res
}

#[allow(clippy::too_many_arguments)]
fn serialize_ifd_body(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
    table_end: u64,
    table_buf: &mut [u8],
    tags: &BTreeMap<u16, TagValue>,
    next_ifd_offset: u64,
    defer_strile_array_writing: bool,
    tracker: &mut AllocTracker,
    count_size: u64,
    entry_size: u64,
    inline_limit: usize,
) -> TiffResult<WrittenIfd> {
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    let count_size_usize = count_size as usize;
    let entry_size_usize = entry_size as usize;

    if is_big {
        table_buf[..8].copy_from_slice(&endian.encode_u64(tags.len() as u64));
    } else {
        table_buf[..2].copy_from_slice(&endian.encode_u16(tags.len() as u16));
    }

    let mut payload_cursor = table_end;
    let mut entry_offsets = BTreeMap::new();
    let mut subifd_array_offset = None;
    let mut deferred_strile_patches = Vec::new();

    for (idx, (&tag, raw_val)) in tags.iter().enumerate() {
        let rel_entry = count_size_usize + idx * entry_size_usize;
        let entry_offset = ifd_offset + (rel_entry as u64);
        entry_offsets.insert(tag, entry_offset);
        let entry_dst = &mut table_buf[rel_entry..rel_entry + entry_size_usize];

        if defer_strile_array_writing && is_strile_tag(tag) {
            let dt = if is_big {
                TiffDataType::Long8
            } else {
                TiffDataType::Long
            };
            encode_ifd_entry(entry_dst, is_big, endian, tag, dt, 0, &[]);
            deferred_strile_patches.push(DeferredStrilePatch {
                tag,
                entry_offset,
                data_type: dt,
                count: raw_val.len() as u64,
            });
            continue;
        }

        let disk_val = normalize_value_for_disk(tag, raw_val, is_big)?;
        let encoded = disk_val.encode_bytes(endian.is_big_endian(), tracker)?;
        let encoded_len = encoded.len();
        let count = disk_val.len() as u64;
        let dt = disk_val.data_type();

        if encoded_len <= inline_limit {
            encode_ifd_entry(entry_dst, is_big, endian, tag, dt, count, &encoded);
            tracker.free_vec_bytes(encoded);
            if tag as u32 == TIFFTAG_SUBIFD && count == 1 {
                subifd_array_offset = Some(entry_offset + if is_big { 12 } else { 8 });
            }
        } else {
            let data_off = align_even(payload_cursor, is_big, IFD_WRITE_MODULE)?;
            let data_end = add_64(data_off, encoded_len as u64, IFD_WRITE_MODULE)?;
            let padded_end = align_even(data_end, is_big, IFD_WRITE_MODULE)?;
            let write_io_res = io.write_all_at(data_off, &encoded);
            tracker.free_vec_bytes(encoded);
            write_io_res?;
            if padded_end > data_end {
                io.write_all_at(data_end, &[0_u8])?;
            }
            payload_cursor = padded_end;

            let off_bytes = encode_offset(data_off, is_big, endian, IFD_WRITE_MODULE)?;
            encode_ifd_entry(
                entry_dst,
                is_big,
                endian,
                tag,
                dt,
                count,
                &off_bytes[..inline_limit],
            );
            if tag as u32 == TIFFTAG_SUBIFD {
                subifd_array_offset = Some(data_off);
            }
        }
    }

    let next_ptr_rel = count_size_usize + tags.len() * entry_size_usize;
    let next_bytes = encode_offset(next_ifd_offset, is_big, endian, IFD_WRITE_MODULE)?;
    table_buf[next_ptr_rel..next_ptr_rel + inline_limit]
        .copy_from_slice(&next_bytes[..inline_limit]);

    Ok(WrittenIfd {
        ifd_offset,
        next_ifd_ptr_offset: ifd_offset + (next_ptr_rel as u64),
        end_offset: payload_cursor,
        entry_offsets,
        subifd_array_offset,
        deferred_strile_patches,
    })
}

/// Patches a Classic 4-byte or BigTIFF 8-byte IFD link pointer in place at `ptr_offset`.
pub fn patch_next_ifd_pointer(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ptr_offset: u64,
    next_ifd_offset: u64,
) -> TiffResult<()> {
    let is_big = header.is_big_tiff();
    let len = if is_big { 8 } else { 4 };
    let ptr_end = add_64(ptr_offset, len as u64, IFD_WRITE_MODULE)?;
    check_classic_end(ptr_end, is_big, IFD_WRITE_MODULE)?;
    let bytes = encode_offset(next_ifd_offset, is_big, header.endian, IFD_WRITE_MODULE)?;
    io.write_all_at(ptr_offset, &bytes[..len])
}

/// Patches an existing IFD entry's `(data_type, count, inline_or_offset_bytes)` in place at
/// `entry_offset` (preserving the leading 2-byte tag identifier).
pub fn patch_ifd_entry_in_place(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    entry_offset: u64,
    data_type: TiffDataType,
    count: u64,
    inline_or_offset_bytes: &[u8],
) -> TiffResult<()> {
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    let (_, entry_size, _, inline_limit) = ifd_geometry_sizes(is_big);
    if inline_or_offset_bytes.len() > inline_limit {
        return Err(TiffError::InvalidIfd(format!(
            "Inline/offset payload {} bytes exceeds slot limit {}",
            inline_or_offset_bytes.len(),
            inline_limit
        )));
    }
    let entry_end = add_64(entry_offset, entry_size, IFD_WRITE_MODULE)?;
    check_classic_end(entry_end, is_big, IFD_WRITE_MODULE)?;

    let mut patch_buf = [0_u8; 18];
    let patch_len = (entry_size as usize) - 2;
    patch_buf[0..2].copy_from_slice(&endian.encode_u16(data_type.as_u16()));
    if is_big {
        patch_buf[2..10].copy_from_slice(&endian.encode_u64(count));
        patch_buf[10..10 + inline_or_offset_bytes.len()].copy_from_slice(inline_or_offset_bytes);
    } else {
        let count32 = u32::try_from(count).map_err(|_| TiffError::MaxFileSizeExceeded {
            module: Cow::Borrowed(IFD_WRITE_MODULE),
        })?;
        patch_buf[2..6].copy_from_slice(&endian.encode_u32(count32));
        patch_buf[6..6 + inline_or_offset_bytes.len()].copy_from_slice(inline_or_offset_bytes);
    }
    io.write_all_at(entry_offset + 2, &patch_buf[..patch_len])
}

/// Writes `values` for a deferred strile array tag (inline when fitting the entry slot, or
/// 2-byte aligned at `append_offset` otherwise) and patches the IFD entry in place, returning
/// the new aligned `append_offset`.
pub fn patch_strile_array(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    patch: &DeferredStrilePatch,
    values: &[u64],
    append_offset: u64,
    tracker: &mut AllocTracker,
) -> TiffResult<u64> {
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    let inline_limit = if is_big { 8 } else { 4 };

    let disk_val = if is_strile_bytecount_tag(patch.tag)
        && !values.is_empty()
        && values.iter().all(|&v| v <= u64::from(u16::MAX))
    {
        TagValue::Short(values.iter().map(|&v| v as u16).collect())
    } else if !is_big {
        TagValue::Long(downcast_u64_to_u32_vec(values)?)
    } else if !values.is_empty() && values.iter().all(|&v| v <= u64::from(u32::MAX)) {
        TagValue::Long(values.iter().map(|&v| v as u32).collect())
    } else {
        TagValue::Long8(values.to_vec())
    };

    let dt = disk_val.data_type();
    let count = disk_val.len() as u64;
    let encoded = disk_val.encode_bytes(endian.is_big_endian(), tracker)?;
    let encoded_len = encoded.len();

    if encoded_len <= inline_limit {
        let res = patch_ifd_entry_in_place(io, header, patch.entry_offset, dt, count, &encoded);
        tracker.free_vec_bytes(encoded);
        res?;
        return Ok(append_offset);
    }

    let data_off = align_even(append_offset, is_big, IFD_WRITE_MODULE)?;
    let data_end = add_64(data_off, encoded_len as u64, IFD_WRITE_MODULE)?;
    check_classic_end(data_end, is_big, IFD_WRITE_MODULE)?;
    let io_res = io.write_all_at(data_off, &encoded);
    tracker.free_vec_bytes(encoded);
    io_res?;

    let off_bytes = encode_offset(data_off, is_big, endian, IFD_WRITE_MODULE)?;
    patch_ifd_entry_in_place(
        io,
        header,
        patch.entry_offset,
        dt,
        count,
        &off_bytes[..inline_limit],
    )?;
    Ok(data_end)
}

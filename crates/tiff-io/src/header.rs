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

//! TIFF/BigTIFF/MDI header parsing, serialization, and safe endian numeric codecs.

use std::io;

use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    MDI_BIGENDIAN, MDI_LITTLEENDIAN, TIFF_BIGENDIAN, TIFF_LITTLEENDIAN, TIFF_VERSION_BIG,
    TIFF_VERSION_CLASSIC,
};

use crate::stream::TiffIo;

#[cfg(test)]
#[path = "header_tests.rs"]
mod header_tests;

const HEADER_MODULE: &str = "TiffHeader";

/// Byte ordering of a TIFF stream (`'II'` little-endian vs `'MM'` big-endian).
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Endian {
    /// Intel little-endian (`0x4949`, `'II'`).
    Little = TIFF_LITTLEENDIAN,
    /// Motorola big-endian (`0x4D4D`, `'MM'`).
    Big = TIFF_BIGENDIAN,
}

impl Endian {
    /// Returns the native byte order of the host platform.
    pub const fn host() -> Self {
        #[cfg(target_endian = "big")]
        {
            Self::Big
        }
        #[cfg(not(target_endian = "big"))]
        {
            Self::Little
        }
    }

    /// Parses a 16-bit TIFF magic number (`0x4949` or `0x4D4D`) into [`Endian`].
    pub const fn from_magic(magic: u16) -> Option<Self> {
        match magic {
            TIFF_LITTLEENDIAN => Some(Self::Little),
            TIFF_BIGENDIAN => Some(Self::Big),
            _ => None,
        }
    }

    /// Returns the 16-bit TIFF magic constant (`0x4949` or `0x4D4D`).
    pub const fn magic(self) -> u16 {
        self as u16
    }

    /// Returns the 2-byte header magic (`*b"II"` or `*b"MM"`).
    pub const fn magic_bytes(self) -> [u8; 2] {
        match self {
            Self::Little => *b"II",
            Self::Big => *b"MM",
        }
    }

    /// Returns `true` if the byte order is big-endian (`'MM'`).
    pub const fn is_big_endian(self) -> bool {
        matches!(self, Self::Big)
    }

    /// Returns `true` if the byte order is little-endian (`'II'`).
    pub const fn is_little_endian(self) -> bool {
        matches!(self, Self::Little)
    }

    /// Returns `true` when stream byte order differs from host byte order (`TIFFIsByteSwapped`).
    pub const fn is_byte_swapped(self) -> bool {
        self.magic() != Self::host().magic()
    }
}

fn reserve_byte_vec(needed: usize) -> TiffResult<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(needed)
        .map_err(|_| TiffError::out_of_memory(HEADER_MODULE, needed))?;
    Ok(out)
}

fn read_single<T, const N: usize>(
    bytes: &[u8],
    ty_name: &str,
    decode: impl Fn([u8; N]) -> T,
) -> TiffResult<T> {
    let chunk = bytes.get(..N).ok_or_else(|| {
        TiffError::InvalidIfd(format!("need {N} bytes to read {ty_name}, got {}", bytes.len()))
    })?;
    let mut arr = [0_u8; N];
    arr.copy_from_slice(chunk);
    Ok(decode(arr))
}

fn write_single<const N: usize>(
    encoded: [u8; N],
    out: &mut [u8],
    ty_name: &str,
) -> TiffResult<()> {
    let out_len = out.len();
    let dst = out.get_mut(..N).ok_or_else(|| {
        TiffError::InvalidIfd(format!("need {N} bytes to write {ty_name}, got {out_len}"))
    })?;
    dst.copy_from_slice(&encoded);
    Ok(())
}

#[allow(clippy::manual_is_multiple_of)]
fn read_slice_bytes<T, const N: usize>(
    bytes: &[u8],
    ty_name: &str,
    decode: impl Fn([u8; N]) -> T,
) -> TiffResult<Vec<T>> {
    if bytes.len() % N != 0 {
        return Err(TiffError::InvalidIfd(format!(
            "byte length {} is not a multiple of {N} for {ty_name}",
            bytes.len()
        )));
    }
    let mut out = Vec::with_capacity(bytes.len() / N);
    for chunk in bytes.chunks_exact(N) {
        let mut arr = [0_u8; N];
        arr.copy_from_slice(chunk);
        out.push(decode(arr));
    }
    Ok(out)
}

fn write_slice_bytes<T: Copy, const N: usize>(
    values: &[T],
    out: &mut [u8],
    ty_name: &str,
    encode: impl Fn(T) -> [u8; N],
) -> TiffResult<()> {
    let needed = values.len() * N;
    if out.len() != needed {
        return Err(TiffError::InvalidIfd(format!(
            "destination length {} does not match required {needed} bytes for {ty_name}",
            out.len()
        )));
    }
    for (&val, dst) in values.iter().zip(out.chunks_exact_mut(N)) {
        dst.copy_from_slice(&encode(val));
    }
    Ok(())
}

fn encode_slice_bytes<T: Copy, const N: usize>(
    values: &[T],
    encode: impl Fn(T) -> [u8; N],
) -> TiffResult<Vec<u8>> {
    let needed = values.len() * N;
    reserve_byte_vec(needed).map(|mut out| {
        for &val in values {
            out.extend_from_slice(&encode(val));
        }
        out
    })
}

macro_rules! impl_endian_numeric {
    ($ty:ty, $n:expr, $decode_fn:ident, $read_fn:ident, $write_fn:ident, $encode_fn:ident, $read_slice_fn:ident, $write_slice_fn:ident, $encode_slice_fn:ident) => {
        /// Decodes a single value from a fixed-size byte array in `self` byte order.
        pub const fn $decode_fn(self, arr: [u8; $n]) -> $ty {
            match self {
                Self::Little => <$ty>::from_le_bytes(arr),
                Self::Big => <$ty>::from_be_bytes(arr),
            }
        }

        /// Reads a single value from the leading bytes of `bytes` in `self` byte order.
        pub fn $read_fn(self, bytes: &[u8]) -> TiffResult<$ty> {
            read_single::<$ty, $n>(bytes, stringify!($ty), |arr| self.$decode_fn(arr))
        }

        /// Encodes `value` into a fixed-size byte array in `self` byte order.
        pub const fn $encode_fn(self, value: $ty) -> [u8; $n] {
            match self {
                Self::Little => value.to_le_bytes(),
                Self::Big => value.to_be_bytes(),
            }
        }

        /// Writes `value` into the leading bytes of `out` in `self` byte order.
        pub fn $write_fn(self, value: $ty, out: &mut [u8]) -> TiffResult<()> {
            write_single::<$n>(self.$encode_fn(value), out, stringify!($ty))
        }

        /// Decodes an aligned slice of bytes into a `Vec` of values in `self` byte order.
        pub fn $read_slice_fn(self, bytes: &[u8]) -> TiffResult<Vec<$ty>> {
            read_slice_bytes::<$ty, $n>(bytes, stringify!($ty), |arr| self.$decode_fn(arr))
        }

        /// Encodes `values` into an exact-length destination byte slice `out`.
        pub fn $write_slice_fn(self, values: &[$ty], out: &mut [u8]) -> TiffResult<()> {
            write_slice_bytes::<$ty, $n>(values, out, stringify!($ty), |v| self.$encode_fn(v))
        }

        /// Encodes `values` into a newly allocated byte vector in `self` byte order.
        pub fn $encode_slice_fn(self, values: &[$ty]) -> TiffResult<Vec<u8>> {
            encode_slice_bytes::<$ty, $n>(values, |v| self.$encode_fn(v))
        }
    };
}

impl Endian {
    impl_endian_numeric!(
        u16,
        2,
        decode_u16,
        read_u16,
        write_u16,
        encode_u16,
        read_u16_slice,
        write_u16_slice,
        encode_u16_slice
    );
    impl_endian_numeric!(
        i16,
        2,
        decode_i16,
        read_i16,
        write_i16,
        encode_i16,
        read_i16_slice,
        write_i16_slice,
        encode_i16_slice
    );
    impl_endian_numeric!(
        u32,
        4,
        decode_u32,
        read_u32,
        write_u32,
        encode_u32,
        read_u32_slice,
        write_u32_slice,
        encode_u32_slice
    );
    impl_endian_numeric!(
        i32,
        4,
        decode_i32,
        read_i32,
        write_i32,
        encode_i32,
        read_i32_slice,
        write_i32_slice,
        encode_i32_slice
    );
    impl_endian_numeric!(
        u64,
        8,
        decode_u64,
        read_u64,
        write_u64,
        encode_u64,
        read_u64_slice,
        write_u64_slice,
        encode_u64_slice
    );
    impl_endian_numeric!(
        i64,
        8,
        decode_i64,
        read_i64,
        write_i64,
        encode_i64,
        read_i64_slice,
        write_i64_slice,
        encode_i64_slice
    );
    impl_endian_numeric!(
        f32,
        4,
        decode_f32,
        read_f32,
        write_f32,
        encode_f32,
        read_f32_slice,
        write_f32_slice,
        encode_f32_slice
    );
    impl_endian_numeric!(
        f64,
        8,
        decode_f64,
        read_f64,
        write_f64,
        encode_f64,
        read_f64_slice,
        write_f64_slice,
        encode_f64_slice
    );
}

/// Container format variant identified by TIFF version/magic numbers.
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TiffFormat {
    /// Classic 32-bit offset TIFF (version `42`).
    Classic = TIFF_VERSION_CLASSIC,
    /// BigTIFF 64-bit offset TIFF (version `43`).
    BigTiff = TIFF_VERSION_BIG,
    /// Microsoft Document Imaging little-endian magic (`0x5045`).
    MdiLittle = MDI_LITTLEENDIAN,
    /// Microsoft Document Imaging big-endian magic (`0x4550`).
    MdiBig = MDI_BIGENDIAN,
}

impl TiffFormat {
    /// Returns `true` if this format represents a Microsoft MDI variant.
    pub const fn is_mdi(self) -> bool {
        matches!(self, Self::MdiLittle | Self::MdiBig)
    }

    /// Returns the raw numeric code associated with this format variant.
    pub const fn code(self) -> u16 {
        self as u16
    }
}

/// Parsed Classic TIFF, BigTIFF, or MDI file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TiffHeader {
    /// Stream byte ordering.
    pub endian: Endian,
    /// Detected container format (`Classic`, `BigTiff`, `MdiLittle`, or `MdiBig`).
    pub format: TiffFormat,
    /// Size in bytes of IFD offsets (`4` for Classic, `8` for BigTIFF).
    pub offset_byte_size: u16,
    /// Byte offset of the first IFD (`0` if empty).
    pub first_dir_offset: u64,
}

fn read_header_bytes(io: &mut dyn TiffIo, offset: u64, buf: &mut [u8], msg: &str) -> TiffResult<()> {
    match io.read_exact_at(offset, buf) {
        Ok(()) => Ok(()),
        Err(TiffError::Io {
            kind: io::ErrorKind::UnexpectedEof,
            ..
        }) => Err(TiffError::InvalidHeader(msg.to_owned())),
        Err(e) => Err(e),
    }
}

impl TiffHeader {
    /// Constructs a Classic 32-bit offset header (`offset_byte_size = 4`).
    pub const fn classic(endian: Endian, first_dir_offset: u32) -> Self {
        Self {
            endian,
            format: TiffFormat::Classic,
            offset_byte_size: 4,
            first_dir_offset: first_dir_offset as u64,
        }
    }

    /// Constructs a BigTIFF 64-bit offset header (`offset_byte_size = 8`).
    pub const fn big_tiff(endian: Endian, first_dir_offset: u64) -> Self {
        Self {
            endian,
            format: TiffFormat::BigTiff,
            offset_byte_size: 8,
            first_dir_offset,
        }
    }

    /// Returns `true` if the stream uses 64-bit BigTIFF IFDs and offsets (`offset_byte_size == 8`).
    pub const fn is_big_tiff(self) -> bool {
        self.offset_byte_size == 8
    }

    /// Returns `true` if the stream uses Microsoft MDI magic.
    pub const fn is_mdi(self) -> bool {
        self.format.is_mdi()
    }

    /// Returns the total byte length of the serialized header (`8` or `16` bytes).
    pub const fn header_byte_size(self) -> u64 {
        if self.is_big_tiff() {
            16
        } else {
            8
        }
    }

    /// Reads and validates a Classic, BigTIFF, or MDI header starting at byte offset `0`.
    pub fn read_from(io: &mut dyn TiffIo) -> TiffResult<Self> {
        let mut head = [0_u8; 8];
        read_header_bytes(io, 0, &mut head, "Cannot read TIFF header")?;

        let magic_pair = [head[0], head[1]];
        let native_magic = u16::from_ne_bytes(magic_pair);

        // Upstream tif_open.c validates II, MM, and host-endian MDI magic (0x5045 LE / 0x4550 BE).
        let (endian, mdi_format) = match magic_pair {
            [b'I', b'I'] => (Endian::Little, None),
            [b'M', b'M'] => (Endian::Big, None),
            #[cfg(not(target_endian = "big"))]
            _ if native_magic == MDI_LITTLEENDIAN => {
                (Endian::Little, Some(TiffFormat::MdiLittle))
            }
            #[cfg(target_endian = "big")]
            _ if native_magic == MDI_BIGENDIAN => (Endian::Big, Some(TiffFormat::MdiBig)),
            _ => {
                return Err(TiffError::InvalidHeader(format!(
                    "Not a TIFF or MDI file, bad magic number {native_magic} (0x{native_magic:x})"
                )));
            }
        };

        let version = endian.decode_u16([head[2], head[3]]);
        match version {
            TIFF_VERSION_CLASSIC => {
                let first_dir_offset =
                    u64::from(endian.decode_u32([head[4], head[5], head[6], head[7]]));
                Ok(Self {
                    endian,
                    format: mdi_format.unwrap_or(TiffFormat::Classic),
                    offset_byte_size: 4,
                    first_dir_offset,
                })
            }
            TIFF_VERSION_BIG => {
                let mut tail = [0_u8; 8];
                read_header_bytes(io, 8, &mut tail, "Cannot read TIFF header")?;
                let offset_byte_size = endian.decode_u16([head[4], head[5]]);
                if offset_byte_size != 8 {
                    return Err(TiffError::InvalidHeader(format!(
                        "Not a TIFF file, bad BigTIFF offsetsize {offset_byte_size} (0x{offset_byte_size:x})"
                    )));
                }
                let reserved = endian.decode_u16([head[6], head[7]]);
                if reserved != 0 {
                    return Err(TiffError::InvalidHeader(format!(
                        "Not a TIFF file, bad BigTIFF unused {reserved} (0x{reserved:x})"
                    )));
                }
                let first_dir_offset = endian.decode_u64(tail);
                Ok(Self {
                    endian,
                    format: mdi_format.unwrap_or(TiffFormat::BigTiff),
                    offset_byte_size,
                    first_dir_offset,
                })
            }
            _ => Err(TiffError::InvalidHeader(format!(
                "Not a TIFF file, bad version number {version} (0x{version:x})"
            ))),
        }
    }

    /// Validates header invariants before serialization.
    pub fn validate(&self) -> TiffResult<()> {
        match self.format {
            TiffFormat::Classic => {
                if self.offset_byte_size != 4 {
                    return Err(TiffError::InvalidHeader(format!(
                        "Classic TIFF requires offset_byte_size == 4, got {}",
                        self.offset_byte_size
                    )));
                }
            }
            TiffFormat::BigTiff => {
                if self.offset_byte_size != 8 {
                    return Err(TiffError::InvalidHeader(format!(
                        "BigTIFF requires offset_byte_size == 8, got {}",
                        self.offset_byte_size
                    )));
                }
            }
            TiffFormat::MdiLittle | TiffFormat::MdiBig => {
                if self.offset_byte_size != 4 && self.offset_byte_size != 8 {
                    return Err(TiffError::InvalidHeader(format!(
                        "MDI requires offset_byte_size 4 or 8, got {}",
                        self.offset_byte_size
                    )));
                }
            }
        }
        if self.offset_byte_size == 4 && self.first_dir_offset > u64::from(u32::MAX) {
            return Err(TiffError::MaxFileSizeExceeded {
                module: HEADER_MODULE.into(),
            });
        }
        Ok(())
    }

    /// Serializes and writes this header at byte offset `0` of `io`.
    pub fn write_to(&self, io: &mut dyn TiffIo) -> TiffResult<()> {
        self.validate()?;
        let magic = match self.format {
            TiffFormat::Classic | TiffFormat::BigTiff => self.endian.magic_bytes(),
            TiffFormat::MdiLittle => MDI_LITTLEENDIAN.to_le_bytes(),
            TiffFormat::MdiBig => MDI_BIGENDIAN.to_be_bytes(),
        };

        if self.offset_byte_size == 8 {
            let mut buf = [0_u8; 16];
            buf[0..2].copy_from_slice(&magic);
            buf[2..4].copy_from_slice(&self.endian.encode_u16(TIFF_VERSION_BIG));
            buf[4..6].copy_from_slice(&self.endian.encode_u16(8));
            buf[6..8].copy_from_slice(&self.endian.encode_u16(0));
            buf[8..16].copy_from_slice(&self.endian.encode_u64(self.first_dir_offset));
            io.write_all_at(0, &buf)
        } else {
            let mut buf = [0_u8; 8];
            buf[0..2].copy_from_slice(&magic);
            buf[2..4].copy_from_slice(&self.endian.encode_u16(TIFF_VERSION_CLASSIC));
            buf[4..8].copy_from_slice(&self.endian.encode_u32(self.first_dir_offset as u32));
            io.write_all_at(0, &buf)
        }
    }
}

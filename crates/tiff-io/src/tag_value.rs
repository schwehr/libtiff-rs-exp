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

//! Typed representation, endian-aware serialization, and safe extraction for all 16 TIFF/BigTIFF
//! tag data types.

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::TiffDataType;

use crate::stream::DiagnosticHandler;

#[cfg(test)]
#[path = "tag_value_tests.rs"]
mod tag_value_tests;

const FMT_ASCII_NO_NUL: &str =
    "ASCII value for tag \"%s\" does not end in null byte. Forcing it to be null";
const FMT_ASCII_EMBEDDED_NUL: &str =
    "ASCII value for tag \"%s\" contains null byte in value; value incorrectly truncated during reading due to implementation limitations";

/// Typed payload of a TIFF/BigTIFF directory entry across all 16 concrete [`TiffDataType`] kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum TagValue {
    /// 8-bit unsigned integers (`TIFF_BYTE`, type 1).
    Byte(Vec<u8>),
    /// NUL-terminated ASCII bytes, preserving internal NULs for multi-string tags (`TIFF_ASCII`, type 2).
    Ascii(Vec<u8>),
    /// 16-bit unsigned integers (`TIFF_SHORT`, type 3).
    Short(Vec<u16>),
    /// 32-bit unsigned integers (`TIFF_LONG`, type 4).
    Long(Vec<u32>),
    /// 64-bit unsigned rational fractions `(numerator, denominator)` (`TIFF_RATIONAL`, type 5).
    Rational(Vec<(u32, u32)>),
    /// 8-bit signed integers (`TIFF_SBYTE`, type 6).
    SByte(Vec<i8>),
    /// 8-bit untyped binary data (`TIFF_UNDEFINED`, type 7).
    Undefined(Vec<u8>),
    /// 16-bit signed integers (`TIFF_SSHORT`, type 8).
    SShort(Vec<i16>),
    /// 32-bit signed integers (`TIFF_SLONG`, type 9).
    SLong(Vec<i32>),
    /// 64-bit signed rational fractions `(numerator, denominator)` (`TIFF_SRATIONAL`, type 10).
    SRational(Vec<(i32, i32)>),
    /// 32-bit IEEE-754 floating-point values (`TIFF_FLOAT`, type 11).
    Float(Vec<f32>),
    /// 64-bit IEEE-754 floating-point values (`TIFF_DOUBLE`, type 12).
    Double(Vec<f64>),
    /// 32-bit IFD byte offsets (`TIFF_IFD`, type 13).
    Ifd(Vec<u32>),
    /// BigTIFF 64-bit unsigned integers (`TIFF_LONG8`, type 16).
    Long8(Vec<u64>),
    /// BigTIFF 64-bit signed integers (`TIFF_SLONG8`, type 17).
    SLong8(Vec<i64>),
    /// BigTIFF 64-bit IFD byte offsets (`TIFF_IFD8`, type 18).
    Ifd8(Vec<u64>),
}

impl TagValue {
    /// Constructs [`TagValue::Ascii`] from a single string, ensuring trailing NUL termination.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        let raw = s.as_bytes();
        let mut out = Vec::with_capacity(raw.len() + usize::from(!raw.ends_with(&[0])));
        out.extend_from_slice(raw);
        if !out.ends_with(&[0]) {
            out.push(0);
        }
        Self::Ascii(out)
    }

    /// Constructs [`TagValue::Ascii`] from an iterator of strings, NUL-terminating each item.
    pub fn from_str_list<I, S>(items: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut out = Vec::new();
        for item in items {
            push_ascii_item(&mut out, item.as_ref());
        }
        Self::Ascii(out)
    }

    /// Extracts the first NUL-terminated UTF-8 string if `self` is [`TagValue::Ascii`].
    pub fn as_str(&self) -> Option<&str> {
        let Self::Ascii(bytes) = self else {
            return None;
        };
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        std::str::from_utf8(&bytes[..end]).ok()
    }

    /// Extracts all NUL-delimited UTF-8 segments if `self` is [`TagValue::Ascii`].
    pub fn as_str_list(&self) -> Option<Vec<&str>> {
        let Self::Ascii(bytes) = self else {
            return None;
        };
        if bytes.is_empty() {
            return Some(Vec::new());
        }
        let trimmed = bytes.strip_suffix(&[0]).unwrap_or(bytes);
        trimmed
            .split(|&b| b == 0)
            .map(|seg| std::str::from_utf8(seg).ok())
            .collect()
    }

    /// Returns the [`TiffDataType`] corresponding to this variant.
    pub const fn data_type(&self) -> TiffDataType {
        match self {
            Self::Byte(_) => TiffDataType::Byte,
            Self::Ascii(_) => TiffDataType::Ascii,
            Self::Short(_) => TiffDataType::Short,
            Self::Long(_) => TiffDataType::Long,
            Self::Rational(_) => TiffDataType::Rational,
            Self::SByte(_) => TiffDataType::Sbyte,
            Self::Undefined(_) => TiffDataType::Undefined,
            Self::SShort(_) => TiffDataType::Sshort,
            Self::SLong(_) => TiffDataType::Slong,
            Self::SRational(_) => TiffDataType::Srational,
            Self::Float(_) => TiffDataType::Float,
            Self::Double(_) => TiffDataType::Double,
            Self::Ifd(_) => TiffDataType::Ifd,
            Self::Long8(_) => TiffDataType::Long8,
            Self::SLong8(_) => TiffDataType::Slong8,
            Self::Ifd8(_) => TiffDataType::Ifd8,
        }
    }

    /// Returns the number of typed elements held by this tag value.
    pub fn len(&self) -> usize {
        match self {
            Self::Byte(v) | Self::Ascii(v) | Self::Undefined(v) => v.len(),
            Self::Short(v) => v.len(),
            Self::Long(v) | Self::Ifd(v) => v.len(),
            Self::Rational(v) => v.len(),
            Self::SByte(v) => v.len(),
            Self::SShort(v) => v.len(),
            Self::SLong(v) => v.len(),
            Self::SRational(v) => v.len(),
            Self::Float(v) => v.len(),
            Self::Double(v) => v.len(),
            Self::Long8(v) | Self::Ifd8(v) => v.len(),
            Self::SLong8(v) => v.len(),
        }
    }

    /// Returns `true` if this tag value contains zero elements.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the exact encoded byte length (`len() * element_width`), or `None` on overflow.
    pub fn encoded_byte_len(&self) -> Option<usize> {
        self.len().checked_mul(self.data_type().data_width() as usize)
    }

    fn as_scalar_i128(&self) -> Option<i128> {
        if self.len() != 1 {
            return None;
        }
        match self {
            Self::Byte(v) => Some(i128::from(v[0])),
            Self::SByte(v) => Some(i128::from(v[0])),
            Self::Short(v) => Some(i128::from(v[0])),
            Self::SShort(v) => Some(i128::from(v[0])),
            Self::Long(v) | Self::Ifd(v) => Some(i128::from(v[0])),
            Self::SLong(v) => Some(i128::from(v[0])),
            Self::Long8(v) | Self::Ifd8(v) => Some(i128::from(v[0])),
            Self::SLong8(v) => Some(i128::from(v[0])),
            Self::Ascii(_)
            | Self::Undefined(_)
            | Self::Rational(_)
            | Self::SRational(_)
            | Self::Float(_)
            | Self::Double(_) => None,
        }
    }

    /// Extracts a single integer element fitting in `u16`.
    pub fn as_u16(&self) -> Option<u16> {
        self.as_scalar_i128().and_then(|v| u16::try_from(v).ok())
    }

    /// Extracts a single integer element fitting in `u32`.
    pub fn as_u32(&self) -> Option<u32> {
        self.as_scalar_i128().and_then(|v| u32::try_from(v).ok())
    }

    /// Extracts a single integer element fitting in `u64`.
    pub fn as_u64(&self) -> Option<u64> {
        self.as_scalar_i128().and_then(|v| u64::try_from(v).ok())
    }

    /// Extracts a single integer element fitting in `i32`.
    pub fn as_i32(&self) -> Option<i32> {
        self.as_scalar_i128().and_then(|v| i32::try_from(v).ok())
    }

    /// Extracts a single integer element fitting in `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        self.as_scalar_i128().and_then(|v| i64::try_from(v).ok())
    }

    /// Extracts a single numeric/rational value as `f32` (returning `None` for zero denominator).
    pub fn as_f32(&self) -> Option<f32> {
        if let Self::Float(v) = self {
            return if v.len() == 1 { Some(v[0]) } else { None };
        }
        self.as_f64().map(|v| v as f32)
    }

    /// Extracts a single numeric/rational value as `f64` (returning `None` for zero denominator).
    pub fn as_f64(&self) -> Option<f64> {
        if self.len() != 1 {
            return None;
        }
        match self {
            Self::Float(v) => Some(f64::from(v[0])),
            Self::Double(v) => Some(v[0]),
            Self::Rational(v) => (v[0].1 != 0).then(|| f64::from(v[0].0) / f64::from(v[0].1)),
            Self::SRational(v) => (v[0].1 != 0).then(|| f64::from(v[0].0) / f64::from(v[0].1)),
            Self::Ifd(_) | Self::Ifd8(_) => None,
            _ => self.as_scalar_i128().map(|v| v as f64),
        }
    }

    /// Returns the underlying `&[u16]` slice when `self` is [`TagValue::Short`].
    pub fn as_u16_slice(&self) -> Option<&[u16]> {
        match self {
            Self::Short(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the underlying `&[u32]` slice when `self` is [`TagValue::Long`] or [`TagValue::Ifd`].
    pub fn as_u32_slice(&self) -> Option<&[u32]> {
        match self {
            Self::Long(v) | Self::Ifd(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the underlying `&[u64]` slice when `self` is [`TagValue::Long8`] or [`TagValue::Ifd8`].
    pub fn as_u64_slice(&self) -> Option<&[u64]> {
        match self {
            Self::Long8(v) | Self::Ifd8(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the underlying `&[f32]` slice when `self` is [`TagValue::Float`].
    pub fn as_f32_slice(&self) -> Option<&[f32]> {
        match self {
            Self::Float(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns the underlying `&[f64]` slice when `self` is [`TagValue::Double`].
    pub fn as_f64_slice(&self) -> Option<&[f64]> {
        match self {
            Self::Double(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Returns raw byte slices for [`TagValue::Byte`], [`TagValue::Ascii`], or [`TagValue::Undefined`].
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Byte(v) | Self::Ascii(v) | Self::Undefined(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// Encodes this [`TagValue`] into raw TIFF bytes in the requested byte order, checking
    /// [`AllocTracker`] limits before reserving memory.
    pub fn encode_bytes(
        &self,
        is_big_endian: bool,
        tracker: &mut AllocTracker,
    ) -> TiffResult<Vec<u8>> {
        let byte_len = self.encoded_byte_len().unwrap_or(usize::MAX);
        let mut out = Vec::new();
        tracker.try_reserve_vec(&mut out, byte_len, "TagValue::encode_bytes")?;

        match self {
            Self::Byte(v) | Self::Ascii(v) | Self::Undefined(v) => out.extend_from_slice(v),
            Self::SByte(v) => {
                for &x in v {
                    out.push(x as u8);
                }
            }
            Self::Short(v) => encode_16(&mut out, v.iter().copied(), is_big_endian),
            Self::SShort(v) => encode_16(&mut out, v.iter().map(|&x| x as u16), is_big_endian),
            Self::Long(v) | Self::Ifd(v) => encode_32(&mut out, v.iter().copied(), is_big_endian),
            Self::SLong(v) => encode_32(&mut out, v.iter().map(|&x| x as u32), is_big_endian),
            Self::Float(v) => {
                encode_32(&mut out, v.iter().map(|x| x.to_bits()), is_big_endian);
            }
            Self::Rational(v) => {
                for &(n, d) in v {
                    push_u32(&mut out, n, is_big_endian);
                    push_u32(&mut out, d, is_big_endian);
                }
            }
            Self::SRational(v) => {
                for &(n, d) in v {
                    push_u32(&mut out, n as u32, is_big_endian);
                    push_u32(&mut out, d as u32, is_big_endian);
                }
            }
            Self::Long8(v) | Self::Ifd8(v) => {
                encode_64(&mut out, v.iter().copied(), is_big_endian);
            }
            Self::SLong8(v) => encode_64(&mut out, v.iter().map(|&x| x as u64), is_big_endian),
            Self::Double(v) => {
                encode_64(&mut out, v.iter().map(|x| x.to_bits()), is_big_endian);
            }
        }
        Ok(out)
    }

    /// Decodes raw TIFF bytes for `data_type` in the specified byte order, enforcing
    /// element-width alignment, trailing-NUL normalization for non-empty ASCII, and [`AllocTracker`]
    /// limits.
    pub fn decode_bytes(
        data_type: TiffDataType,
        raw: &[u8],
        is_big_endian: bool,
        tracker: &mut AllocTracker,
    ) -> TiffResult<Self> {
        Self::decode_bytes_with_diag(data_type, raw, is_big_endian, tracker, "", false, None)
    }

    /// Decodes raw TIFF bytes for `data_type` in the specified byte order, emitting upstream
    /// LibTIFF 4.7.2 ASCII NUL diagnostics via `diag` when present.
    ///
    /// When `data_type` is [`TiffDataType::Ascii`]:
    /// - Non-empty payloads lacking a trailing `0` emit `"TIFFReadDirectory"` warning
    ///   `"ASCII value for tag \"%s\" does not end in null byte. Forcing it to be null"` and
    ///   append a trailing NUL.
    /// - When `!multi_string_ascii`, payloads containing an internal NUL before the last byte
    ///   emit `"TIFFReadDirectory"` warning
    ///   `"ASCII value for tag \"%s\" contains null byte in value; value incorrectly truncated during reading due to implementation limitations"`.
    pub fn decode_bytes_with_diag(
        data_type: TiffDataType,
        raw: &[u8],
        is_big_endian: bool,
        tracker: &mut AllocTracker,
        tag_name: &str,
        multi_string_ascii: bool,
        diag: Option<&dyn DiagnosticHandler>,
    ) -> TiffResult<Self> {
        let width = data_type.data_width() as usize;
        #[allow(clippy::manual_is_multiple_of)]
        if raw.len() % width != 0 {
            return Err(TiffError::InvalidTagValue {
                tag: 0,
                message: format!(
                    "Raw tag byte length {} is not a multiple of element width {}",
                    raw.len(),
                    width
                ),
            });
        }

        match data_type {
            TiffDataType::Notype => Err(TiffError::InvalidTagValue {
                tag: 0,
                message: "Cannot decode TIFF_NOTYPE tag value".to_owned(),
            }),
            TiffDataType::Byte => Ok(Self::Byte(copy_bytes(raw, false, tracker)?)),
            TiffDataType::Undefined => Ok(Self::Undefined(copy_bytes(raw, false, tracker)?)),
            TiffDataType::Ascii => {
                let append_nul = !raw.is_empty() && !raw.ends_with(&[0]);
                if let Some(handler) = diag {
                    if !raw.is_empty() {
                        if append_nul {
                            handler.emit(&Diagnostic::warning(
                                "TIFFReadDirectory",
                                FMT_ASCII_NO_NUL,
                                vec![DiagArg::Str(tag_name.to_owned())],
                            ));
                        }
                        if !multi_string_ascii && raw.len() > 1 && raw[..raw.len() - 1].contains(&0)
                        {
                            handler.emit(&Diagnostic::warning(
                                "TIFFReadDirectory",
                                FMT_ASCII_EMBEDDED_NUL,
                                vec![DiagArg::Str(tag_name.to_owned())],
                            ));
                        }
                    }
                }
                Ok(Self::Ascii(copy_bytes(raw, append_nul, tracker)?))
            }
            TiffDataType::Sbyte => {
                let mut out = Vec::new();
                tracker.try_reserve_vec(&mut out, raw.len(), "TagValue::decode_bytes")?;
                out.extend(raw.iter().map(|&b| b as i8));
                Ok(Self::SByte(out))
            }
            TiffDataType::Short => Ok(Self::Short(decode_chunks::<2, _>(raw, tracker, |c| {
                read_u16(c, is_big_endian)
            })?)),
            TiffDataType::Sshort => Ok(Self::SShort(decode_chunks::<2, _>(raw, tracker, |c| {
                read_u16(c, is_big_endian) as i16
            })?)),
            TiffDataType::Long => Ok(Self::Long(decode_chunks::<4, _>(raw, tracker, |c| {
                read_u32(c, is_big_endian)
            })?)),
            TiffDataType::Ifd => Ok(Self::Ifd(decode_chunks::<4, _>(raw, tracker, |c| {
                read_u32(c, is_big_endian)
            })?)),
            TiffDataType::Slong => Ok(Self::SLong(decode_chunks::<4, _>(raw, tracker, |c| {
                read_u32(c, is_big_endian) as i32
            })?)),
            TiffDataType::Float => Ok(Self::Float(decode_chunks::<4, _>(raw, tracker, |c| {
                f32::from_bits(read_u32(c, is_big_endian))
            })?)),
            TiffDataType::Rational => {
                Ok(Self::Rational(decode_chunks::<8, _>(raw, tracker, |c| {
                    (read_u32(&c[..4], is_big_endian), read_u32(&c[4..], is_big_endian))
                })?))
            }
            TiffDataType::Srational => {
                Ok(Self::SRational(decode_chunks::<8, _>(raw, tracker, |c| {
                    (
                        read_u32(&c[..4], is_big_endian) as i32,
                        read_u32(&c[4..], is_big_endian) as i32,
                    )
                })?))
            }
            TiffDataType::Long8 => Ok(Self::Long8(decode_chunks::<8, _>(raw, tracker, |c| {
                read_u64(c, is_big_endian)
            })?)),
            TiffDataType::Ifd8 => Ok(Self::Ifd8(decode_chunks::<8, _>(raw, tracker, |c| {
                read_u64(c, is_big_endian)
            })?)),
            TiffDataType::Slong8 => Ok(Self::SLong8(decode_chunks::<8, _>(raw, tracker, |c| {
                read_u64(c, is_big_endian) as i64
            })?)),
            TiffDataType::Double => Ok(Self::Double(decode_chunks::<8, _>(raw, tracker, |c| {
                f64::from_bits(read_u64(c, is_big_endian))
            })?)),
        }
    }
}

fn push_ascii_item(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

fn copy_bytes(raw: &[u8], append_nul: bool, tracker: &mut AllocTracker) -> TiffResult<Vec<u8>> {
    let needed = raw.len() + usize::from(append_nul);
    let mut out = Vec::new();
    tracker.try_reserve_vec(&mut out, needed, "TagValue::decode_bytes")?;
    out.extend_from_slice(raw);
    if append_nul {
        out.push(0);
    }
    Ok(out)
}

fn decode_chunks<const N: usize, T>(
    raw: &[u8],
    tracker: &mut AllocTracker,
    parse: impl Fn(&[u8]) -> T,
) -> TiffResult<Vec<T>> {
    let count = raw.len() / N;
    let mut out = Vec::new();
    tracker.try_reserve_vec(&mut out, count, "TagValue::decode_bytes")?;
    for chunk in raw.chunks_exact(N) {
        out.push(parse(chunk));
    }
    Ok(out)
}

#[inline]
fn read_u16(b: &[u8], is_big_endian: bool) -> u16 {
    let arr = [b[0], b[1]];
    if is_big_endian {
        u16::from_be_bytes(arr)
    } else {
        u16::from_le_bytes(arr)
    }
}

#[inline]
fn read_u32(b: &[u8], is_big_endian: bool) -> u32 {
    let arr = [b[0], b[1], b[2], b[3]];
    if is_big_endian {
        u32::from_be_bytes(arr)
    } else {
        u32::from_le_bytes(arr)
    }
}

#[inline]
fn read_u64(b: &[u8], is_big_endian: bool) -> u64 {
    let arr = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
    if is_big_endian {
        u64::from_be_bytes(arr)
    } else {
        u64::from_le_bytes(arr)
    }
}

#[inline]
fn push_u32(out: &mut Vec<u8>, v: u32, is_big_endian: bool) {
    let bytes = if is_big_endian {
        v.to_be_bytes()
    } else {
        v.to_le_bytes()
    };
    out.extend_from_slice(&bytes);
}

fn encode_16(out: &mut Vec<u8>, iter: impl Iterator<Item = u16>, is_big_endian: bool) {
    for v in iter {
        let bytes = if is_big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        };
        out.extend_from_slice(&bytes);
    }
}

fn encode_32(out: &mut Vec<u8>, iter: impl Iterator<Item = u32>, is_big_endian: bool) {
    for v in iter {
        push_u32(out, v, is_big_endian);
    }
}

fn encode_64(out: &mut Vec<u8>, iter: impl Iterator<Item = u64>, is_big_endian: bool) {
    for v in iter {
        let bytes = if is_big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        };
        out.extend_from_slice(&bytes);
    }
}

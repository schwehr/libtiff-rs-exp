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
    TiffDataType, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_EXIFIFD, TIFFTAG_GPSIFD,
    TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS, TIFFTAG_SUBIFD,
    TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEOFFSETS,
};

use crate::field::{codec_fields_for_scheme, FieldCount, FieldRegistry, SetGetFieldType};
use crate::header::{Endian, TiffHeader};
use crate::stream::{DiagnosticHandler, OpenMode, TiffIo};
use crate::tag_value::TagValue;

#[cfg(test)]
#[path = "ifd_tests.rs"]
mod ifd_tests;

/// Maximum number of directories allowed in a single TIFF file chain (`TIFF_MAX_DIR_COUNT`).
pub const TIFF_MAX_DIR_COUNT: usize = 1_048_576;
/// Sanity limit on entries in a single IFD matching LibTIFF `TIFFFetchDirectory` (`> 4096`).
pub const TIFF_MAX_IFD_ENTRIES: u64 = 4096;
/// Classic 32-bit TIFF maximum representable file offset (`u32::MAX`).
pub const CLASSIC_MAX_OFFSET: u64 = u32::MAX as u64;
/// Classic 32-bit TIFF maximum byte end boundary (`2^32 = 0x1_0000_0000`).
pub const CLASSIC_MAX_END: u64 = 1_u64 << 32;

const IFD_READ_MODULE: &str = "TIFFFetchDirectory";
const IFD_WRITE_MODULE: &str = "TIFFWriteDirectory";
const STRILE_MODULE: &str = "_TIFFFetchStrileValue";

const COALESCE_MAX_GAP: u64 = 4096;
const COALESCE_MAX_SPAN: u64 = 65_536;
const LARGE_READ_PROBE_BYTES: u64 = 65_536;
const STACK_SCRATCH_LEN: usize = 4096;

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
pub(crate) fn ifd_geometry_sizes(is_big_tiff: bool) -> (u64, u64, u64, usize) {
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

/// Aligns `offset` upward to a 2-byte word boundary and enforces the Classic 32-bit offset cap.
pub fn align_even(offset: u64, is_big_tiff: bool, module: &'static str) -> TiffResult<u64> {
    let aligned = if offset & 1 == 0 {
        offset
    } else {
        add_64(offset, 1, module)?
    };
    check_classic_offset(aligned, is_big_tiff, module)?;
    Ok(aligned)
}

#[inline]
pub(crate) fn check_classic_offset(
    offset: u64,
    is_big_tiff: bool,
    module: &'static str,
) -> TiffResult<()> {
    if !is_big_tiff && offset > CLASSIC_MAX_OFFSET {
        return Err(TiffError::MaxFileSizeExceeded {
            module: Cow::Borrowed(module),
        });
    }
    Ok(())
}

#[inline]
pub(crate) fn check_classic_end(end: u64, is_big_tiff: bool, module: &'static str) -> TiffResult<()> {
    if !is_big_tiff && end > CLASSIC_MAX_END {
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

/// Metadata parsed from an IFD table header without reading out-of-line tag payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IfdHeaderInfo {
    pub entry_count: u64,
    pub entries_start: u64,
    pub next_ifd_ptr_offset: u64,
    pub next_ifd_offset: u64,
}

/// On-disk payload slot recorded for an existing IFD entry so in-place rewrites can reuse slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OnDiskSlot {
    /// File byte offset of this entry's 12-byte (Classic) or 20-byte (BigTIFF) table row.
    pub entry_offset: u64,
    /// Out-of-line file byte offset (`0` when inline).
    pub data_offset: u64,
    /// Existing encoded payload byte length.
    pub byte_len: u64,
    /// On-disk TIFF data type.
    pub data_type: TiffDataType,
    /// `true` when the value was stored inline within the IFD entry slot.
    pub is_inline: bool,
}

/// On-disk location metadata for a strip/tile offset or byte-count array, supporting lazy `'D'`
/// loading and O(1) `'O'` single-element lookups across `SHORT`, `LONG`, and `LONG8`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrileArrayLocation {
    /// Tag code (`StripOffsets`, `StripByteCounts`, `TileOffsets`, or `TileByteCounts`).
    pub tag: u16,
    /// On-disk element type (`Short`, `Long`, `Long8`, or `Notype` for deferred placeholders).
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
    /// `true` if the backing stream is BigTIFF (controlling Classic 4 GiB bounds checks).
    pub is_big_tiff: bool,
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

fn probe_large_read_end(
    io: &mut dyn TiffIo,
    offset: u64,
    byte_len: u64,
    module: &'static str,
) -> TiffResult<()> {
    if byte_len > LARGE_READ_PROBE_BYTES {
        let end_off = add_64(offset, byte_len, module)?;
        let mut probe = [0_u8; 1];
        io.read_exact_at(end_off - 1, &mut probe)?;
    }
    Ok(())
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
        let width_u64 = sw as u64;
        let width = sw as usize;
        let delta = multiply_64(index, width_u64, STRILE_MODULE)?;
        if self.is_inline {
            let end_u64 = add_64(delta, width_u64, STRILE_MODULE)?;
            if end_u64 > self.inline_bytes.len() as u64 {
                return Err(TiffError::InvalidIfd(
                    "Inline strile entry out of bounds".into(),
                ));
            }
            let start = delta as usize;
            let end = end_u64 as usize;
            return Ok(sw.decode(&self.inline_bytes[start..end], endian));
        }

        check_classic_offset(self.data_offset, self.is_big_tiff, STRILE_MODULE)?;
        let byte_off = add_64(self.data_offset, delta, STRILE_MODULE)?;
        let elem_end = add_64(byte_off, width_u64, STRILE_MODULE)?;
        check_classic_end(elem_end, self.is_big_tiff, STRILE_MODULE)?;
        let mut buf = [0_u8; 8];
        io.read_exact_at(byte_off, &mut buf[..width])?;
        Ok(sw.decode(&buf[..width], endian))
    }

    /// Loads the full strile array into a `Vec<u64>` (`'D'` deferred-load materialization),
    /// validating Classic 4 GiB bounds, probing large ranges, and checking [`AllocTracker`].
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
            if byte_len > self.inline_bytes.len() as u64 {
                return Err(TiffError::InvalidIfd(
                    "Inline strile byte length exceeds slot capacity".into(),
                ));
            }
            let byte_len_usize = byte_len as usize;
            let mut out = Vec::new();
            tracker.try_reserve_vec(&mut out, count_usize, STRILE_MODULE)?;
            for chunk in self.inline_bytes[..byte_len_usize].chunks_exact(width_usize) {
                out.push(sw.decode(chunk, endian));
            }
            return Ok(out);
        }

        check_classic_offset(self.data_offset, self.is_big_tiff, STRILE_MODULE)?;
        let end_off = add_64(self.data_offset, byte_len, STRILE_MODULE)?;
        check_classic_end(end_off, self.is_big_tiff, STRILE_MODULE)?;
        probe_large_read_end(io, self.data_offset, byte_len, STRILE_MODULE)?;

        let mut out = Vec::new();
        let tracked = tracker.try_reserve_vec(&mut out, count_usize, STRILE_MODULE)?;

        let mut buf = [0_u8; 8192];
        let mut remaining = byte_len;
        let mut cursor = self.data_offset;
        while remaining > 0 {
            let step = (remaining.min(buf.len() as u64)) as usize;
            if let Err(e) = io.read_exact_at(cursor, &mut buf[..step]) {
                tracker.record_free(tracked);
                return Err(e);
            }
            for chunk in buf[..step].chunks_exact(width_usize) {
                out.push(sw.decode(chunk, endian));
            }
            cursor += step as u64;
            remaining -= step as u64;
        }
        Ok(out)
    }

    pub(crate) fn decode_raw_slice(
        &self,
        raw: &[u8],
        endian: Endian,
        tracker: &mut AllocTracker,
    ) -> TiffResult<Vec<u64>> {
        let sw = self.strile_width()?;
        let width_usize = sw as usize;
        if self.count == 0 {
            return Ok(Vec::new());
        }
        let count_usize = cast_u64_to_ssize(self.count, STRILE_MODULE)? as usize;
        let mut out = Vec::new();
        tracker.try_reserve_vec(&mut out, count_usize, STRILE_MODULE)?;
        for chunk in raw.chunks_exact(width_usize) {
            out.push(sw.decode(chunk, endian));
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
        if u64::from(index) >= self.count {
            return Err(TiffError::InvalidIfd(format!(
                "Strile index {index} out of range (count {})",
                self.count
            )));
        }
        if on_demand {
            return self.read_element_at(u64::from(index), io, endian);
        }
        let loaded = self.load_all(io, endian, tracker)?;
        let val = loaded[index as usize];
        *cache = Some(loaded);
        Ok(val)
    }
}

/// Raw parsed IFD directory entry metadata (retaining zero out-of-line payload byte buffers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawIfdEntry {
    /// 16-bit TIFF tag identifier.
    pub tag: u16,
    /// On-disk TIFF data type.
    pub field_type: TiffDataType,
    /// Number of elements recorded in the directory entry.
    pub count: u64,
    /// File byte offset of this entry's 4-byte or 8-byte inline/offset slot.
    pub inline_slot_offset: u64,
    /// Out-of-line file byte offset (`0` when `is_inline` is `true` or `byte_len == 0`).
    pub data_offset: u64,
    /// Exact encoded payload byte length on disk.
    pub byte_len: u64,
    /// `true` when the payload fits inline inside the IFD entry slot.
    pub is_inline: bool,
}

/// Decoded IFD directory table with entry offsets, typed tag map, and lazy strile descriptors.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedIfd {
    /// Raw directory entries read from disk (excluding ignored invalid/duplicate entries).
    pub entries: Vec<RawIfdEntry>,
    /// Decoded non-strile tag values keyed by 16-bit tag code.
    pub values: BTreeMap<u16, TagValue>,
    /// File byte offset of the next IFD (`0` if last).
    pub next_ifd_offset: u64,
    /// File byte offset where the IFD entry count begins.
    pub entry_count_offset: u64,
    /// File byte offset of the trailing `next_ifd` pointer field.
    pub next_ifd_ptr_offset: u64,
    /// Total number of entries recorded on disk in this IFD table.
    pub entry_count_capacity: u64,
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
    pub(crate) entries_tracked_bytes: usize,
    pub(crate) values_tracked_bytes: usize,
}

impl ParsedIfd {
    /// Returns total bytes currently tracked in [`AllocTracker`] for this parsed IFD.
    pub const fn tracked_bytes(&self) -> usize {
        self.entries_tracked_bytes + self.values_tracked_bytes
    }

    /// Releases all tracked bytes accounted to this [`ParsedIfd`] back into `tracker`.
    pub fn release_tracked(&mut self, tracker: &mut AllocTracker) {
        let total = self.tracked_bytes();
        if total > 0 {
            tracker.record_free(total);
            self.entries_tracked_bytes = 0;
            self.values_tracked_bytes = 0;
        }
    }

    /// Looks up strile offset `index`, supporting cached vectors, `'D'` deferred load-and-cache,
    /// and `'O'` on-demand single-element reads.
    pub fn get_strile_offset_with_err(
        &mut self,
        index: u32,
        io: &mut dyn TiffIo,
        endian: Endian,
        tracker: &mut AllocTracker,
    ) -> TiffResult<u64> {
        let before = tracker.current_cumulated();
        let res = lookup_strile_slot(
            index,
            &mut self.cached_strile_offsets,
            self.strile_offsets_loc.as_ref(),
            self.on_demand_strile,
            io,
            endian,
            tracker,
            "StripOffsets/TileOffsets",
        );
        self.values_tracked_bytes += tracker.current_cumulated().saturating_sub(before);
        res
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
        let before = tracker.current_cumulated();
        let res = lookup_strile_slot(
            index,
            &mut self.cached_strile_bytecounts,
            self.strile_bytecounts_loc.as_ref(),
            self.on_demand_strile,
            io,
            endian,
            tracker,
            "StripByteCounts/TileByteCounts",
        );
        self.values_tracked_bytes += tracker.current_cumulated().saturating_sub(before);
        res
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

/// Converts an integer/IFD [`TagValue`] (`Short`, `Long`, `Ifd`, `Long8`, `Ifd8`) into a tracked
/// `Vec<u64>` bounded by [`AllocTracker`] and `cast_u64_to_ssize`.
pub(crate) fn try_tag_value_to_u64_vec(
    val: &TagValue,
    tracker: &mut AllocTracker,
    module: &str,
) -> TiffResult<Option<(Vec<u64>, usize)>> {
    let len = val.len();
    cast_u64_to_ssize(len as u64, module)?;
    let mut out = Vec::new();
    match val {
        TagValue::Short(v) => {
            let delta = tracker.try_reserve_vec(&mut out, len, module)?;
            out.extend(v.iter().map(|&x| u64::from(x)));
            Ok(Some((out, delta)))
        }
        TagValue::Long(v) | TagValue::Ifd(v) => {
            let delta = tracker.try_reserve_vec(&mut out, len, module)?;
            out.extend(v.iter().map(|&x| u64::from(x)));
            Ok(Some((out, delta)))
        }
        TagValue::Long8(v) | TagValue::Ifd8(v) => {
            let delta = tracker.try_reserve_vec(&mut out, len, module)?;
            out.extend_from_slice(v);
            Ok(Some((out, delta)))
        }
        _ => Ok(None),
    }
}

/// Extracts `Vec<u64>` from a small integer/IFD [`TagValue`] (`SubIFD` / non-strile helpers).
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
    /// Target real data type (`Long` for Classic or standard BigTIFF byte counts; `Long8` for BigTIFF offsets).
    pub data_type: TiffDataType,
    /// Initial element count recorded when the placeholder entry was written.
    pub count: u64,
}

/// Tracks an allocated out-of-line strile payload slot for repeated in-place `force_strile_array_writing`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StrileDiskSlot {
    pub data_offset: Option<u64>,
    pub byte_len: u64,
    pub data_type: TiffDataType,
    pub is_placeholder: bool,
}

/// Summary of an IFD serialization emitted by [`write_ifd`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenIfd {
    /// File byte offset where the IFD begins.
    pub ifd_offset: u64,
    /// File byte offset of the trailing `next_ifd` pointer field.
    pub next_ifd_ptr_offset: u64,
    /// 2-byte aligned offset immediately following the IFD and any appended payloads.
    pub end_offset: u64,
    /// File byte offsets of each written IFD entry table row keyed by tag.
    pub entry_offsets: BTreeMap<u16, u64>,
    /// Byte offset of the `SubIFD` offset slot/array (inline if count == 1, out-of-line otherwise).
    pub subifd_array_offset: Option<u64>,
    /// Deferred strile patch records if `defer_strile_array_writing` was enabled.
    pub deferred_strile_patches: Vec<DeferredStrilePatch>,
    /// On-disk slot metadata keyed by tag for future in-place IFD/field rewrites.
    pub(crate) entry_slots: BTreeMap<u16, OnDiskSlot>,
    /// Total entries written in this IFD table.
    pub(crate) entry_count: u64,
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

    /// Returns the recorded directory index for `offset`, if present.
    pub fn dir_index_of(&self, offset: u64) -> Option<u32> {
        self.dir_indices.get(&offset).copied()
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
            let current_dir_arg = dir_index.saturating_sub(1) as i32;
            diag.emit(&Diagnostic::warning(
                "_TIFFCheckDirNumberAndOffset",
                FMT_IFD_LOOP,
                vec![
                    DiagArg::I32(current_dir_arg),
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
            return Err(TiffError::Diagnostic(Diagnostic::error(
                "TIFFReadDirectory",
                "Cannot handle more than %u TIFF directories",
                vec![DiagArg::U32(
                    u32::try_from(self.max_dir_count).unwrap_or(u32::MAX),
                )],
            )));
        }
        self.visited.insert(offset);
        self.dir_indices.insert(offset, dir_index);
        Ok(())
    }
}

fn read_ifd_entry_count(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
) -> TiffResult<(u64, u64)> {
    if ifd_offset == 0 {
        return Err(TiffError::InvalidIfd("Cannot read IFD at offset 0".into()));
    }
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    check_classic_offset(ifd_offset, is_big, IFD_READ_MODULE)?;

    let (count_size, entry_size, next_ptr_size, _) = ifd_geometry_sizes(is_big);
    let entries_start = add_64(ifd_offset, count_size, IFD_READ_MODULE)?;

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
    if entry_count > TIFF_MAX_IFD_ENTRIES {
        return Err(TiffError::InvalidIfd(
            "Sanity check on directory count failed, this is probably not a valid IFD offset".into(),
        ));
    }

    let entries_bytes = multiply_64(entry_count, entry_size, IFD_READ_MODULE)?;
    let next_ifd_ptr_offset = add_64(entries_start, entries_bytes, IFD_READ_MODULE)?;
    let ifd_end = add_64(next_ifd_ptr_offset, next_ptr_size, IFD_READ_MODULE)?;
    check_classic_end(ifd_end, is_big, IFD_READ_MODULE)?;

    Ok((entry_count, entries_start))
}

/// Validates IFD header bounds and reads entry count, entry table start, next-IFD pointer
/// slot offset, and next-IFD target offset without consulting `io.size()` as a hard gate.
pub(crate) fn peek_ifd_header(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
) -> TiffResult<IfdHeaderInfo> {
    let (entry_count, entries_start) = read_ifd_entry_count(io, header, ifd_offset)?;
    let is_big = header.is_big_tiff();
    let (_, entry_size, _, _) = ifd_geometry_sizes(is_big);
    let next_ifd_ptr_offset = entries_start + entry_count * entry_size;

    let next_ifd_offset = if is_big {
        let mut buf = [0_u8; 8];
        io.read_exact_at(next_ifd_ptr_offset, &mut buf)?;
        header.endian.decode_u64(buf)
    } else {
        let mut buf = [0_u8; 4];
        io.read_exact_at(next_ifd_ptr_offset, &mut buf)?;
        u64::from(header.endian.decode_u32(buf))
    };

    Ok(IfdHeaderInfo {
        entry_count,
        entries_start,
        next_ifd_ptr_offset,
        next_ifd_offset,
    })
}

#[allow(clippy::large_enum_variant)]
enum TableScratch {
    Stack([u8; STACK_SCRATCH_LEN], usize),
    Heap(Vec<u8>),
}

impl TableScratch {
    fn read_span(
        io: &mut dyn TiffIo,
        start: u64,
        len: usize,
        tracker: &mut AllocTracker,
    ) -> TiffResult<Self> {
        if len <= STACK_SCRATCH_LEN {
            tracker.record_alloc(len as isize, IFD_READ_MODULE)?;
            let mut buf = [0_u8; STACK_SCRATCH_LEN];
            if let Err(e) = io.read_exact_at(start, &mut buf[..len]) {
                tracker.record_free(len);
                return Err(e);
            }
            Ok(Self::Stack(buf, len))
        } else {
            let mut buf = tracker.alloc_bytes(len as isize, IFD_READ_MODULE)?;
            if let Err(e) = io.read_exact_at(start, &mut buf) {
                tracker.free_vec_bytes(buf);
                return Err(e);
            }
            Ok(Self::Heap(buf))
        }
    }

    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Stack(buf, len) => &buf[..*len],
            Self::Heap(buf) => buf.as_slice(),
        }
    }

    fn free(self, tracker: &mut AllocTracker) {
        match self {
            Self::Stack(_, len) => tracker.record_free(len),
            Self::Heap(buf) => tracker.free_vec_bytes(buf),
        }
    }
}

/// Scans ONLY the raw IFD entry table on disk for `tag16` without decoding out-of-line payloads,
/// emitting warnings, or mutating `FieldRegistry` (`_TIFFRewriteField` helper).
pub(crate) fn find_raw_ifd_entry(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
    tag16: u16,
    tracker: &mut AllocTracker,
) -> TiffResult<Option<RawIfdEntry>> {
    let (entry_count, entries_start) = read_ifd_entry_count(io, header, ifd_offset)?;
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    let (_, entry_size, _, inline_limit) = ifd_geometry_sizes(is_big);
    let table_len = (entry_count * entry_size) as usize;

    let scratch = TableScratch::read_span(io, entries_start, table_len, tracker)?;
    let entry_size_usize = entry_size as usize;
    let mut found = None;
    for (idx, chunk) in scratch.as_slice().chunks_exact(entry_size_usize).enumerate() {
        let tag = decode_u16_slice(endian, &chunk[0..2]);
        if tag != tag16 {
            continue;
        }
        let raw_type = decode_u16_slice(endian, &chunk[2..4]);
        let field_type = TiffDataType::from_u16(raw_type).unwrap_or(TiffDataType::Notype);
        let count = if is_big {
            decode_u64_slice(endian, &chunk[4..12])
        } else {
            u64::from(decode_u32_slice(endian, &chunk[4..8]))
        };
        let val_slot = if is_big { &chunk[12..20] } else { &chunk[8..12] };
        let inline_slot_offset =
            entries_start + (idx as u64) * entry_size + if is_big { 12 } else { 8 };
        let byte_len = count.saturating_mul(u64::from(field_type.data_width()));
        let is_inline = byte_len <= inline_limit as u64;
        let data_offset = if is_inline || byte_len == 0 {
            0
        } else if is_big {
            decode_u64_slice(endian, val_slot)
        } else {
            u64::from(decode_u32_slice(endian, val_slot))
        };
        found = Some(RawIfdEntry {
            tag,
            field_type,
            count,
            inline_slot_offset,
            data_offset,
            byte_len,
            is_inline,
        });
        break;
    }

    scratch.free(tracker);
    Ok(found)
}

/// Reads and parses a Classic or BigTIFF IFD at `ifd_offset` using coalesced entry-table and
/// out-of-line I/O, strict bounds checks, `FIELD_IGNORE` honoring, and leak-free `AllocTracker`
/// accounting.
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
    let start_cumulated = tracker.current_cumulated();
    let res = read_ifd_inner(
        io,
        header,
        ifd_offset,
        options,
        mode,
        registry,
        tracker,
        diag,
        start_cumulated,
    );
    if res.is_err() {
        let leaked = tracker.current_cumulated().saturating_sub(start_cumulated);
        tracker.record_free(leaked);
    }
    res
}

struct PendingOutOfLine {
    tag: u16,
    field_type: TiffDataType,
    offset: u64,
    byte_len: u64,
    tag_name: String,
    multi_string_ascii: bool,
    strile_loc: Option<StrileArrayLocation>,
}

struct IfdParseContext<'a> {
    io: &'a mut dyn TiffIo,
    header: &'a TiffHeader,
    entries_start: u64,
    entry_size: u64,
    inline_limit: usize,
    options: &'a OpenOptions,
    mode: &'a OpenMode,
    registry: &'a mut FieldRegistry,
    tracker: &'a mut AllocTracker,
    diag: &'a dyn DiagnosticHandler,
}

#[derive(Default)]
struct IfdParseState {
    values: BTreeMap<u16, TagValue>,
    strile_offsets_loc: Option<StrileArrayLocation>,
    strile_bytecounts_loc: Option<StrileArrayLocation>,
    cached_offs: Option<Vec<u64>>,
    cached_cnts: Option<Vec<u64>>,
}

#[allow(clippy::too_many_arguments)]
fn read_ifd_inner(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
    options: &OpenOptions,
    mode: &OpenMode,
    registry: &mut FieldRegistry,
    tracker: &mut AllocTracker,
    diag: &dyn DiagnosticHandler,
    start_cumulated: usize,
) -> TiffResult<ParsedIfd> {
    let (entry_count, entries_start) = read_ifd_entry_count(io, header, ifd_offset)?;
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    let (_, entry_size, next_ptr_size, inline_limit) = ifd_geometry_sizes(is_big);
    let count_usize = cast_u64_to_ssize(entry_count, IFD_READ_MODULE)? as usize;
    let entries_bytes = entry_count * entry_size;
    let next_ifd_ptr_offset = entries_start + entries_bytes;
    let table_and_next_bytes = entries_bytes + next_ptr_size;
    let table_and_next_usize = cast_u64_to_ssize(table_and_next_bytes, IFD_READ_MODULE)? as usize;

    // Coalesce IFD entry table + trailing next_ifd pointer into one read.
    let scratch = TableScratch::read_span(io, entries_start, table_and_next_usize, tracker)?;
    let entries_len_usize = entries_bytes as usize;
    let next_bytes = &scratch.as_slice()[entries_len_usize..];
    let next_ifd_offset = if is_big {
        decode_u64_slice(endian, next_bytes)
    } else {
        u64::from(decode_u32_slice(endian, next_bytes))
    };

    let mut entries = Vec::new();
    let pre_cap = count_usize.min(65_536);
    let entries_tracked = match tracker.try_reserve_vec(&mut entries, pre_cap, IFD_READ_MODULE) {
        Ok(d) => d,
        Err(e) => {
            scratch.free(tracker);
            return Err(e);
        }
    };

    let mut ctx = IfdParseContext {
        io,
        header,
        entries_start,
        entry_size,
        inline_limit,
        options,
        mode,
        registry,
        tracker,
        diag,
    };
    let mut state = IfdParseState::default();
    let raw_table = &scratch.as_slice()[..entries_len_usize];
    let pending_res = parse_ifd_pass1(&mut ctx, raw_table, &mut entries, &mut state);
    scratch.free(ctx.tracker);
    let pending = pending_res?;

    fetch_out_of_line_entries(&mut ctx, pending, &mut state)?;

    let total_tracked = ctx.tracker.current_cumulated().saturating_sub(start_cumulated);
    let values_tracked_bytes = total_tracked.saturating_sub(entries_tracked);

    Ok(ParsedIfd {
        entries,
        values: state.values,
        next_ifd_offset,
        entry_count_offset: ifd_offset,
        next_ifd_ptr_offset,
        entry_count_capacity: entry_count,
        strile_offsets_loc: state.strile_offsets_loc,
        strile_bytecounts_loc: state.strile_bytecounts_loc,
        cached_strile_offsets: state.cached_offs,
        cached_strile_bytecounts: state.cached_cnts,
        on_demand_strile: mode.lazy_strile_load,
        entries_tracked_bytes: entries_tracked,
        values_tracked_bytes,
    })
}

fn peek_compression_and_spp(raw_table: &[u8], is_big: bool, endian: Endian) -> (Option<u16>, u16) {
    let entry_size = if is_big { 20 } else { 12 };
    let mut compression = None;
    let mut spp = 1_u16;
    for chunk in raw_table.chunks_exact(entry_size) {
        let tag = decode_u16_slice(endian, &chunk[0..2]);
        let raw_type = decode_u16_slice(endian, &chunk[2..4]);
        let count = if is_big {
            decode_u64_slice(endian, &chunk[4..12])
        } else {
            u64::from(decode_u32_slice(endian, &chunk[4..8]))
        };
        let slot = if is_big { &chunk[12..20] } else { &chunk[8..12] };
        if u32::from(tag) == TIFFTAG_COMPRESSION
            && raw_type == TiffDataType::Short.as_u16()
            && count == 1
        {
            compression = Some(decode_u16_slice(endian, slot));
        } else if u32::from(tag) == TIFFTAG_SAMPLESPERPIXEL
            && raw_type == TiffDataType::Short.as_u16()
            && count == 1
        {
            spp = decode_u16_slice(endian, slot).max(1);
        }
    }
    (compression, spp)
}

fn emit_io_ignore_warning(diag: &dyn DiagnosticHandler, tag_name: &str) {
    diag.emit(&Diagnostic::warning(
        "TIFFFetchNormalTag",
        "IO error during reading of \"%s\"; tag ignored",
        vec![DiagArg::Str(tag_name.to_owned())],
    ));
}

fn is_valid_entry_count(tag: u16, read_count: FieldCount, count: u64, spp: u16) -> bool {
    if is_strile_tag(tag) {
        return true;
    }
    match read_count {
        FieldCount::Fixed(n) if n > 0 => {
            if u32::from(tag) == TIFFTAG_BITSPERSAMPLE {
                count == 1 || count == u64::from(spp.max(1))
            } else {
                count == u64::from(n)
            }
        }
        FieldCount::Spp => count == 1 || count == u64::from(spp.max(1)),
        _ => true,
    }
}

fn parse_ifd_pass1(
    ctx: &mut IfdParseContext<'_>,
    raw_table: &[u8],
    entries: &mut Vec<RawIfdEntry>,
    state: &mut IfdParseState,
) -> TiffResult<Vec<PendingOutOfLine>> {
    let is_big = ctx.header.is_big_tiff();
    let endian = ctx.header.endian;
    let entry_size_usize = ctx.entry_size as usize;

    let is_custom = ctx.registry.field_with_tag(TIFFTAG_COMPRESSION).is_none();
    let (comp_opt, spp) = peek_compression_and_spp(raw_table, is_big, endian);
    if let Some(scheme) = comp_opt {
        ctx.registry
            .merge_descriptors(codec_fields_for_scheme(scheme));
    }

    let mut seen_tags: HashSet<u16> = HashSet::new();
    let mut prev_tag: Option<u16> = None;
    let mut order_warned = false;
    let mut pending = Vec::new();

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
            ctx.entries_start + (idx as u64) * ctx.entry_size + if is_big { 12 } else { 8 };

        if let Some(pt) = prev_tag {
            if tag <= pt && !order_warned {
                order_warned = true;
                ctx.diag.emit(&Diagnostic::warning(
                    "TIFFReadDirectoryCheckOrder",
                    "Invalid TIFF directory; tags are not sorted in ascending order",
                    Vec::new(),
                ));
            }
        }
        prev_tag = Some(tag);

        if !seen_tags.insert(tag) {
            ctx.diag.emit(&Diagnostic::warning(
                "TIFFReadDirectory",
                "Duplicate TIFF directory entry for tag %u (0x%x); ignoring",
                vec![DiagArg::U32(u32::from(tag)), DiagArg::U32(u32::from(tag))],
            ));
            continue;
        }

        let Some(field_type) = TiffDataType::from_u16(raw_type) else {
            ctx.diag.emit(&Diagnostic::warning(
                "TIFFReadDirectory",
                "Wrong data type %u for tag %u; tag ignored",
                vec![
                    DiagArg::U32(u32::from(raw_type)),
                    DiagArg::U32(u32::from(tag)),
                ],
            ));
            continue;
        };

        if field_type == TiffDataType::Notype {
            if is_strile_tag(tag) && count == 0 {
                let tag_name = if let Some(d) = ctx.registry.field_with_tag(u32::from(tag)) {
                    d.name.as_ref().to_owned()
                } else {
                    format!("Tag {tag}")
                };
                if ctx.mode.access.is_read_only() {
                    ctx.diag.emit(&Diagnostic::warning(
                        "TIFFReadDirectory",
                        "Invalid data type for tag %s",
                        vec![DiagArg::Str(tag_name.clone())],
                    ));
                    return Err(TiffError::Diagnostic(Diagnostic::error(
                        "TIFFFetchStripThing",
                        "Incompatible type for \"%s\"",
                        vec![DiagArg::Str(tag_name)],
                    )));
                }
                let loc = StrileArrayLocation {
                    tag,
                    data_type: TiffDataType::Notype,
                    count: 0,
                    inline_or_offset: 0,
                    is_inline: true,
                    inline_bytes: [0_u8; 8],
                    data_offset: 0,
                    is_big_tiff: is_big,
                };
                if is_strile_offset_tag(tag) {
                    state.strile_offsets_loc = Some(loc);
                } else {
                    state.strile_bytecounts_loc = Some(loc);
                }
                entries.push(RawIfdEntry {
                    tag,
                    field_type: TiffDataType::Notype,
                    count: 0,
                    inline_slot_offset,
                    data_offset: 0,
                    byte_len: 0,
                    is_inline: true,
                });
                continue;
            }
            ctx.diag.emit(&Diagnostic::warning(
                "TIFFReadDirectory",
                "Invalid data type 0 for tag %u; tag ignored",
                vec![DiagArg::U32(u32::from(tag))],
            ));
            continue;
        }

        let desc = if let Some(existing) = ctx.registry.field_with_tag(u32::from(tag)) {
            existing
        } else if !is_custom && crate::field::is_known_disk_codec_tag(u32::from(tag)) {
            continue;
        } else {
            if ctx.options.warn_about_unknown_tags {
                ctx.diag.emit(&Diagnostic::warning(
                    "TIFFReadDirectory",
                    FMT_UNKNOWN_FIELD,
                    vec![DiagArg::U32(u32::from(tag)), DiagArg::U32(u32::from(tag))],
                ));
            }
            ctx.registry.register_anonymous(u32::from(tag), field_type)
        };

        if desc.is_ignored() {
            continue;
        }
        if !desc.check_type(field_type) {
            let name = desc.name.as_ref().to_owned();
            ctx.diag.emit(&Diagnostic::warning(
                "TIFFReadDirectory",
                "Incompatible type for \"%s\"; tag ignored",
                vec![DiagArg::Str(name)],
            ));
            continue;
        }
        if field_type != TiffDataType::Ascii
            && desc.field_type != TiffDataType::Ascii
            && !is_valid_entry_count(tag, desc.read_count, count, spp)
        {
            let name = desc.name.as_ref().to_owned();
            ctx.diag.emit(&Diagnostic::warning(
                "TIFFReadDirectory",
                "Incorrect count for \"%s\"; tag ignored",
                vec![DiagArg::Str(name)],
            ));
            continue;
        }

        let tag_name = desc.name.as_ref().to_owned();
        let multi_string_ascii = matches!(
            desc.set_get_type,
            SetGetFieldType::C0Ascii | SetGetFieldType::C16Ascii | SetGetFieldType::C32Ascii
        ) || desc.is_anonymous;

        let elem_width = u64::from(field_type.data_width());
        let byte_len = multiply_64(count, elem_width, IFD_READ_MODULE)?;
        let is_inline = byte_len <= ctx.inline_limit as u64;

        let mut inline_bytes = [0_u8; 8];
        inline_bytes[..val_slot.len()].copy_from_slice(val_slot);
        let inline_or_offset = if is_big {
            decode_u64_slice(endian, val_slot)
        } else {
            u64::from(decode_u32_slice(endian, val_slot))
        };
        let data_offset = if is_inline || byte_len == 0 {
            0
        } else {
            inline_or_offset
        };

        entries.push(RawIfdEntry {
            tag,
            field_type,
            count,
            inline_slot_offset,
            data_offset,
            byte_len,
            is_inline,
        });

        let mut strile_loc_opt = None;
        if is_strile_tag(tag) {
            let loc = StrileArrayLocation {
                tag,
                data_type: field_type,
                count,
                inline_or_offset,
                is_inline,
                inline_bytes,
                data_offset,
                is_big_tiff: is_big,
            };
            loc.elem_width()?;
            if is_strile_offset_tag(tag) {
                state.strile_offsets_loc = Some(loc.clone());
            } else {
                state.strile_bytecounts_loc = Some(loc.clone());
            }
            if ctx.mode.defer_strile_load || ctx.mode.lazy_strile_load {
                continue;
            }
            strile_loc_opt = Some(loc);
        }

        if byte_len == 0 || is_inline {
            let slice = if byte_len == 0 {
                &[][..]
            } else {
                &val_slot[..byte_len as usize]
            };
            if let Some(loc) = strile_loc_opt {
                let vec = loc.decode_raw_slice(slice, endian, ctx.tracker)?;
                if is_strile_offset_tag(tag) {
                    state.cached_offs = Some(vec);
                } else {
                    state.cached_cnts = Some(vec);
                }
            } else {
                let val = TagValue::decode_bytes_with_diag(
                    field_type,
                    slice,
                    endian.is_big_endian(),
                    ctx.tracker,
                    &tag_name,
                    multi_string_ascii,
                    Some(ctx.diag),
                )?;
                state.values.insert(tag, val);
            }
        } else {
            let bounds_res = add_64(data_offset, byte_len, IFD_READ_MODULE)
                .and_then(|end_off| check_classic_end(end_off, is_big, IFD_READ_MODULE));
            if let Err(e) = bounds_res {
                if is_strile_tag(tag) {
                    return Err(e);
                }
                emit_io_ignore_warning(ctx.diag, &tag_name);
                continue;
            }
            pending.push(PendingOutOfLine {
                tag,
                field_type,
                offset: data_offset,
                byte_len,
                tag_name,
                multi_string_ascii,
                strile_loc: strile_loc_opt,
            });
        }
    }

    Ok(pending)
}

fn decode_non_strile_slice(
    ctx: &mut IfdParseContext<'_>,
    entry: &PendingOutOfLine,
    raw: &[u8],
    state: &mut IfdParseState,
) -> TiffResult<()> {
    let val = TagValue::decode_bytes_with_diag(
        entry.field_type,
        raw,
        ctx.header.endian.is_big_endian(),
        ctx.tracker,
        &entry.tag_name,
        entry.multi_string_ascii,
        Some(ctx.diag),
    )?;
    state.values.insert(entry.tag, val);
    Ok(())
}

fn map_non_strile_io_err(
    err: TiffError,
    diag: &dyn DiagnosticHandler,
    tag_name: &str,
) -> TiffResult<()> {
    if matches!(err, TiffError::Io { .. }) {
        emit_io_ignore_warning(diag, tag_name);
        return Ok(());
    }
    Err(err)
}

fn fetch_single_out_of_line(
    ctx: &mut IfdParseContext<'_>,
    entry: PendingOutOfLine,
    state: &mut IfdParseState,
) -> TiffResult<()> {
    if let Some(loc) = entry.strile_loc {
        let vec = loc.load_all(ctx.io, ctx.header.endian, ctx.tracker)?;
        if is_strile_offset_tag(entry.tag) {
            state.cached_offs = Some(vec);
        } else {
            state.cached_cnts = Some(vec);
        }
        return Ok(());
    }

    let byte_len_usize = cast_u64_to_ssize(entry.byte_len, IFD_READ_MODULE)? as usize;
    if let Err(e) = probe_large_read_end(ctx.io, entry.offset, entry.byte_len, IFD_READ_MODULE) {
        return map_non_strile_io_err(e, ctx.diag, &entry.tag_name);
    }

    // Move Vec<u8> directly for Byte/Undefined/Ascii to avoid retaining or copying buffers twice.
    if matches!(
        entry.field_type,
        TiffDataType::Byte | TiffDataType::Undefined | TiffDataType::Ascii
    ) {
        let mut raw = Vec::new();
        let tracked_raw = ctx
            .tracker
            .try_reserve_vec(&mut raw, byte_len_usize, IFD_READ_MODULE)?;
        raw.resize(byte_len_usize, 0);
        if let Err(e) = ctx.io.read_exact_at(entry.offset, &mut raw) {
            ctx.tracker.record_free(tracked_raw);
            return map_non_strile_io_err(e, ctx.diag, &entry.tag_name);
        }
        let val = if entry.field_type == TiffDataType::Byte {
            TagValue::Byte(raw)
        } else if entry.field_type == TiffDataType::Undefined {
            TagValue::Undefined(raw)
        } else {
            if !raw.is_empty() {
                if !raw.ends_with(&[0]) {
                    ctx.diag.emit(&Diagnostic::warning(
                        "TIFFReadDirectory",
                        "ASCII value for tag \"%s\" does not end in null byte. Forcing it to be null",
                        vec![DiagArg::Str(entry.tag_name.clone())],
                    ));
                    ctx.tracker.try_reserve_vec(&mut raw, 1, IFD_READ_MODULE)?;
                    raw.push(0);
                }
                if !entry.multi_string_ascii
                    && raw.len() > 1
                    && raw[..raw.len() - 1].contains(&0)
                {
                    ctx.diag.emit(&Diagnostic::warning(
                        "TIFFReadDirectory",
                        "ASCII value for tag \"%s\" contains null byte in value; value incorrectly truncated during reading due to implementation limitations",
                        vec![DiagArg::Str(entry.tag_name.clone())],
                    ));
                }
            }
            TagValue::Ascii(raw)
        };
        state.values.insert(entry.tag, val);
        return Ok(());
    }

    let mut raw = ctx
        .tracker
        .alloc_bytes(byte_len_usize as isize, IFD_READ_MODULE)?;
    let io_res = ctx.io.read_exact_at(entry.offset, &mut raw);
    if let Err(e) = io_res {
        ctx.tracker.free_vec_bytes(raw);
        return map_non_strile_io_err(e, ctx.diag, &entry.tag_name);
    }
    let dec_res = decode_non_strile_slice(ctx, &entry, &raw, state);
    ctx.tracker.free_vec_bytes(raw);
    dec_res
}

fn fetch_out_of_line_entries(
    ctx: &mut IfdParseContext<'_>,
    pending: Vec<PendingOutOfLine>,
    state: &mut IfdParseState,
) -> TiffResult<()> {
    if pending.is_empty() {
        return Ok(());
    }

    let mut coalescable = Vec::new();
    let mut singles = Vec::new();
    for entry in pending {
        if entry.strile_loc.is_some() || entry.byte_len > COALESCE_MAX_SPAN {
            singles.push(entry);
        } else {
            coalescable.push(entry);
        }
    }

    coalescable.sort_by_key(|e| e.offset);

    let mut idx = 0;
    while idx < coalescable.len() {
        let group_start_off = coalescable[idx].offset;
        let mut group_end_off = group_start_off + coalescable[idx].byte_len;
        let mut end_idx = idx + 1;
        while end_idx < coalescable.len() {
            let next_off = coalescable[end_idx].offset;
            let next_end = next_off + coalescable[end_idx].byte_len;
            let candidate_end = group_end_off.max(next_end);
            if next_off <= group_end_off + COALESCE_MAX_GAP
                && candidate_end - group_start_off <= COALESCE_MAX_SPAN
            {
                group_end_off = candidate_end;
                end_idx += 1;
            } else {
                break;
            }
        }

        if end_idx - idx == 1 {
            // Drain single item via `fetch_single_out_of_line` (moves Vec<u8> for Byte/Undefined/Ascii!).
            let item = PendingOutOfLine {
                tag: coalescable[idx].tag,
                field_type: coalescable[idx].field_type,
                offset: coalescable[idx].offset,
                byte_len: coalescable[idx].byte_len,
                tag_name: std::mem::take(&mut coalescable[idx].tag_name),
                multi_string_ascii: coalescable[idx].multi_string_ascii,
                strile_loc: None,
            };
            fetch_single_out_of_line(ctx, item, state)?;
            idx = end_idx;
            continue;
        }

        let span = (group_end_off - group_start_off) as usize;
        let scratch_res = TableScratch::read_span(ctx.io, group_start_off, span, ctx.tracker);
        match scratch_res {
            Ok(scratch) => {
                let buf = scratch.as_slice();
                let mut dec_err = None;
                for item in &coalescable[idx..end_idx] {
                    let rel = (item.offset - group_start_off) as usize;
                    let len = item.byte_len as usize;
                    if let Err(e) = decode_non_strile_slice(ctx, item, &buf[rel..rel + len], state)
                    {
                        dec_err = Some(e);
                        break;
                    }
                }
                scratch.free(ctx.tracker);
                if let Some(e) = dec_err {
                    return Err(e);
                }
            }
            Err(TiffError::Io { .. }) => {
                for item in &mut coalescable[idx..end_idx] {
                    let moved = PendingOutOfLine {
                        tag: item.tag,
                        field_type: item.field_type,
                        offset: item.offset,
                        byte_len: item.byte_len,
                        tag_name: std::mem::take(&mut item.tag_name),
                        multi_string_ascii: item.multi_string_ascii,
                        strile_loc: None,
                    };
                    fetch_single_out_of_line(ctx, moved, state)?;
                }
            }
            Err(e) => return Err(e),
        }
        idx = end_idx;
    }

    for entry in singles {
        fetch_single_out_of_line(ctx, entry, state)?;
    }

    Ok(())
}

fn reserve_exact_or_oom<T>(len: usize) -> TiffResult<Vec<T>> {
    let mut out = Vec::new();
    if out.try_reserve_exact(len).is_err() {
        return Err(TiffError::out_of_memory(
            IFD_WRITE_MODULE,
            len * std::mem::size_of::<T>(),
        ));
    }
    Ok(out)
}

fn downcast_u64_to_u32_vec(vals: &[u64]) -> TiffResult<Vec<u32>> {
    let mut out = reserve_exact_or_oom::<u32>(vals.len())?;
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
            let mut out = reserve_exact_or_oom::<i32>(v.len())?;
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

fn push_ifd_entry(
    out: &mut Vec<u8>,
    is_big_tiff: bool,
    endian: Endian,
    tag: u16,
    data_type: TiffDataType,
    count: u64,
    slot_bytes: &[u8],
) {
    out.extend_from_slice(&endian.encode_u16(tag));
    out.extend_from_slice(&endian.encode_u16(data_type.as_u16()));
    if is_big_tiff {
        out.extend_from_slice(&endian.encode_u64(count));
        out.extend_from_slice(slot_bytes);
        for _ in slot_bytes.len()..8 {
            out.push(0);
        }
    } else {
        out.extend_from_slice(&endian.encode_u32(count as u32));
        out.extend_from_slice(slot_bytes);
        for _ in slot_bytes.len()..4 {
            out.push(0);
        }
    }
}

/// Writes `encoded` padded to 2-byte even alignment in ONE I/O call (no separate 1-byte pad syscall),
/// freeing `encoded` cleanly from `tracker` on both success and error.
pub(crate) fn write_even_padded_payload(
    io: &mut dyn TiffIo,
    offset: u64,
    mut encoded: Vec<u8>,
    tracker: &mut AllocTracker,
    module: &'static str,
) -> TiffResult<u64> {
    let encoded_len = encoded.len();
    let pad = encoded_len & 1;
    let total_len = encoded_len + pad;
    let data_end = add_64(offset, total_len as u64, module)?;
    if pad == 1 {
        if let Err(e) = tracker.try_reserve_vec(&mut encoded, 1, module) {
            tracker.free_vec_bytes(encoded);
            return Err(e);
        }
        encoded.push(0);
    }
    let io_res = io.write_all_at(offset, &encoded);
    tracker.free_vec_bytes(encoded);
    io_res?;
    Ok(data_end)
}

fn write_out_of_line_payload(
    io: &mut dyn TiffIo,
    existing_off: Option<u64>,
    append_cursor: u64,
    encoded: Vec<u8>,
    is_big: bool,
    tracker: &mut AllocTracker,
    module: &'static str,
) -> TiffResult<(u64, u64)> {
    let encoded_len = encoded.len() as u64;
    if let Some(off) = existing_off {
        let end_res = add_64(off, encoded_len, module)
            .and_then(|end| check_classic_end(end, is_big, module));
        if let Err(e) = end_res {
            tracker.free_vec_bytes(encoded);
            return Err(e);
        }
        let io_res = io.write_all_at(off, &encoded);
        tracker.free_vec_bytes(encoded);
        io_res?;
        return Ok((off, append_cursor));
    }

    let off_res = (|| -> TiffResult<u64> {
        let off = align_even(append_cursor, is_big, module)?;
        let raw_end = add_64(off, encoded_len, module)?;
        check_classic_end(raw_end, is_big, module)?;
        let aligned_end = add_64(raw_end, encoded_len & 1, module)?;
        check_classic_end(aligned_end, is_big, module)?;
        Ok(off)
    })();
    let data_off = match off_res {
        Ok(off) => off,
        Err(e) => {
            tracker.free_vec_bytes(encoded);
            return Err(e);
        }
    };
    let padded_end = write_even_padded_payload(io, data_off, encoded, tracker, module)?;
    Ok((data_off, padded_end))
}

pub(crate) struct InPlaceWriteOpts<'a> {
    pub ifd_offset: u64,
    pub existing_capacity: u64,
    pub existing_slots: &'a BTreeMap<u16, OnDiskSlot>,
    pub eof_append_offset: u64,
}

/// Representation of a single tag to serialize in [`write_ifd_with_options`]: either an owned
/// [`TagValue`] or an unchanged on-disk [`StrileArrayLocation`] re-emitted in O(1).
pub(crate) enum DiskTagInput<'a> {
    Value(&'a TagValue),
    PreservedStrile(&'a StrileArrayLocation),
}

/// Serializes `tags` in ascending tag order starting at `align_even(write_offset)`, writing
/// 2-byte aligned out-of-line payloads and optional deferred `(TIFF_NOTYPE=0, count=0, offset=0)`
/// strile placeholders.
pub fn write_ifd(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    write_offset: u64,
    tags: &BTreeMap<u16, TagValue>,
    next_ifd_offset: u64,
    defer_strile_array_writing: bool,
    tracker: &mut AllocTracker,
) -> TiffResult<WrittenIfd> {
    let inputs: BTreeMap<u16, DiskTagInput<'_>> = tags
        .iter()
        .map(|(&k, v)| (k, DiskTagInput::Value(v)))
        .collect();
    write_ifd_with_options(
        io,
        header,
        write_offset,
        &inputs,
        next_ifd_offset,
        defer_strile_array_writing,
        None,
        tracker,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_ifd_with_options(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    write_offset: u64,
    tags: &BTreeMap<u16, DiskTagInput<'_>>,
    next_ifd_offset: u64,
    defer_strile_array_writing: bool,
    in_place: Option<InPlaceWriteOpts<'_>>,
    tracker: &mut AllocTracker,
) -> TiffResult<WrittenIfd> {
    let is_big = header.is_big_tiff();
    let num_entries = tags.len() as u64;
    if !is_big && num_entries > u64::from(u16::MAX) {
        return Err(TiffError::InvalidIfd(format!(
            "Classic TIFF IFD entry count {num_entries} exceeds u16::MAX"
        )));
    }

    let (ifd_offset, use_in_place, existing_slots, initial_payload_cursor) = match in_place {
        Some(opts) if num_entries <= opts.existing_capacity => {
            (opts.ifd_offset, true, Some(opts.existing_slots), opts.eof_append_offset)
        }
        _ => {
            let off = align_even(write_offset, is_big, IFD_WRITE_MODULE)?;
            (off, false, None, 0)
        }
    };

    let (count_size, entry_size, next_ptr_size, inline_limit) = ifd_geometry_sizes(is_big);
    let entries_bytes = num_entries * entry_size;
    let next_ifd_ptr_offset = add_64(ifd_offset, count_size + entries_bytes, IFD_WRITE_MODULE)?;
    let table_end = add_64(next_ifd_ptr_offset, next_ptr_size, IFD_WRITE_MODULE)?;
    check_classic_end(table_end, is_big, IFD_WRITE_MODULE)?;
    check_classic_end(next_ifd_offset, is_big, IFD_WRITE_MODULE)?;

    let payload_start = if use_in_place {
        initial_payload_cursor
    } else {
        table_end
    };

    let table_size = (table_end - ifd_offset) as usize;
    let tracked_buf = tracker.alloc_tracked_capacity(table_size as isize, IFD_WRITE_MODULE)?;
    let (mut table_vec, tracked_cap) = tracked_buf.into_raw_parts();

    let body_res = serialize_ifd_body(
        io,
        header,
        ifd_offset,
        payload_start,
        &mut table_vec,
        tags,
        next_ifd_offset,
        defer_strile_array_writing,
        existing_slots,
        tracker,
        entry_size,
        inline_limit,
    );
    match body_res {
        Ok(written) => {
            let io_res = io.write_all_at(ifd_offset, &table_vec);
            drop(table_vec);
            tracker.record_free(tracked_cap);
            io_res?;
            Ok(written)
        }
        Err(e) => {
            drop(table_vec);
            tracker.record_free(tracked_cap);
            Err(e)
        }
    }
}

fn default_deferred_strile_type(tag: u16, is_big_tiff: bool, val: Option<&TagValue>) -> TiffDataType {
    if is_strile_offset_tag(tag) {
        if is_big_tiff {
            TiffDataType::Long8
        } else {
            TiffDataType::Long
        }
    } else if is_big_tiff
        && val
            .and_then(tag_value_to_u64_vec)
            .is_some_and(|v| v.iter().any(|&x| x > u64::from(u32::MAX)))
    {
        TiffDataType::Long8
    } else {
        TiffDataType::Long
    }
}

#[allow(clippy::too_many_arguments)]
fn serialize_ifd_body(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    ifd_offset: u64,
    payload_start: u64,
    table_buf: &mut Vec<u8>,
    tags: &BTreeMap<u16, DiskTagInput<'_>>,
    next_ifd_offset: u64,
    defer_strile_array_writing: bool,
    existing_slots: Option<&BTreeMap<u16, OnDiskSlot>>,
    tracker: &mut AllocTracker,
    entry_size: u64,
    inline_limit: usize,
) -> TiffResult<WrittenIfd> {
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    let count_size_usize = if is_big { 8 } else { 2 };
    let entry_size_usize = entry_size as usize;

    if is_big {
        table_buf.extend_from_slice(&endian.encode_u64(tags.len() as u64));
    } else {
        table_buf.extend_from_slice(&endian.encode_u16(tags.len() as u16));
    }

    let mut payload_cursor = payload_start;
    let mut entry_offsets = BTreeMap::new();
    let mut entry_slots = BTreeMap::new();
    let mut subifd_array_offset = None;
    let mut deferred_strile_patches = Vec::new();

    for (idx, (&tag, input)) in tags.iter().enumerate() {
        let entry_offset = ifd_offset + (count_size_usize + idx * entry_size_usize) as u64;
        entry_offsets.insert(tag, entry_offset);

        if defer_strile_array_writing && is_strile_tag(tag) {
            let val_opt = match input {
                DiskTagInput::Value(v) => Some(*v),
                DiskTagInput::PreservedStrile(_) => None,
            };
            let target_dt = default_deferred_strile_type(tag, is_big, val_opt);
            let count = match input {
                DiskTagInput::Value(v) => v.len() as u64,
                DiskTagInput::PreservedStrile(loc) => loc.count,
            };
            // LibTIFF writes deferred strile placeholders as (TIFF_NOTYPE = 0, count = 0, offset = 0).
            push_ifd_entry(
                table_buf,
                is_big,
                endian,
                tag,
                TiffDataType::Notype,
                0,
                &[],
            );
            entry_slots.insert(
                tag,
                OnDiskSlot {
                    entry_offset,
                    data_offset: 0,
                    byte_len: 0,
                    data_type: TiffDataType::Notype,
                    is_inline: true,
                },
            );
            deferred_strile_patches.push(DeferredStrilePatch {
                tag,
                entry_offset,
                data_type: target_dt,
                count,
            });
            continue;
        }

        let raw_val = match input {
            DiskTagInput::PreservedStrile(loc) => {
                if loc.is_inline {
                    let byte_len = loc.count.saturating_mul(u64::from(loc.data_type.data_width()));
                    let len = (byte_len as usize).min(inline_limit);
                    push_ifd_entry(
                        table_buf,
                        is_big,
                        endian,
                        tag,
                        loc.data_type,
                        loc.count,
                        &loc.inline_bytes[..len],
                    );
                    entry_slots.insert(
                        tag,
                        OnDiskSlot {
                            entry_offset,
                            data_offset: 0,
                            byte_len,
                            data_type: loc.data_type,
                            is_inline: true,
                        },
                    );
                } else {
                    let off_bytes = encode_offset(loc.data_offset, is_big, endian, IFD_WRITE_MODULE)?;
                    push_ifd_entry(
                        table_buf,
                        is_big,
                        endian,
                        tag,
                        loc.data_type,
                        loc.count,
                        &off_bytes[..inline_limit],
                    );
                    let byte_len = loc.count.saturating_mul(u64::from(loc.data_type.data_width()));
                    entry_slots.insert(
                        tag,
                        OnDiskSlot {
                            entry_offset,
                            data_offset: loc.data_offset,
                            byte_len,
                            data_type: loc.data_type,
                            is_inline: false,
                        },
                    );
                }
                continue;
            }
            DiskTagInput::Value(v) => *v,
        };

        let disk_val = normalize_value_for_disk(tag, raw_val, is_big)?;
        let encoded = disk_val.encode_bytes(endian.is_big_endian(), tracker)?;
        let encoded_len = encoded.len();
        let count = disk_val.len() as u64;
        let dt = disk_val.data_type();

        if encoded_len <= inline_limit {
            push_ifd_entry(table_buf, is_big, endian, tag, dt, count, &encoded);
            tracker.free_vec_bytes(encoded);
            entry_slots.insert(
                tag,
                OnDiskSlot {
                    entry_offset,
                    data_offset: 0,
                    byte_len: encoded_len as u64,
                    data_type: dt,
                    is_inline: true,
                },
            );
            if tag as u32 == TIFFTAG_SUBIFD && count == 1 {
                subifd_array_offset = Some(entry_offset + if is_big { 12 } else { 8 });
            }
        } else {
            let reuse_off = existing_slots
                .and_then(|m| m.get(&tag))
                .filter(|s| !s.is_inline && (encoded_len as u64) <= s.byte_len)
                .map(|s| s.data_offset);

            let (data_off, next_cursor) = write_out_of_line_payload(
                io,
                reuse_off,
                payload_cursor,
                encoded,
                is_big,
                tracker,
                IFD_WRITE_MODULE,
            )?;
            payload_cursor = next_cursor;

            let off_bytes = encode_offset(data_off, is_big, endian, IFD_WRITE_MODULE)?;
            push_ifd_entry(
                table_buf,
                is_big,
                endian,
                tag,
                dt,
                count,
                &off_bytes[..inline_limit],
            );
            entry_slots.insert(
                tag,
                OnDiskSlot {
                    entry_offset,
                    data_offset: data_off,
                    byte_len: encoded_len as u64,
                    data_type: dt,
                    is_inline: false,
                },
            );
            if tag as u32 == TIFFTAG_SUBIFD {
                subifd_array_offset = Some(data_off);
            }
        }
    }

    let next_ptr_offset = ifd_offset + (table_buf.len() as u64);
    let next_bytes = encode_offset(next_ifd_offset, is_big, endian, IFD_WRITE_MODULE)?;
    table_buf.extend_from_slice(&next_bytes[..inline_limit]);

    Ok(WrittenIfd {
        ifd_offset,
        next_ifd_ptr_offset: next_ptr_offset,
        end_offset: payload_cursor,
        entry_offsets,
        subifd_array_offset,
        deferred_strile_patches,
        entry_slots,
        entry_count: tags.len() as u64,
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
    check_classic_offset(ptr_offset, is_big, IFD_WRITE_MODULE)?;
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
    check_classic_offset(entry_offset, is_big, IFD_WRITE_MODULE)?;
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

/// Writes `values` for a deferred strile array tag using Classic (`LONG`) or BigTIFF (`LONG8`
/// offsets / `LONG` or `LONG8` byte counts, never shrinking to `SHORT`) and patches the IFD entry
/// in place.
pub fn patch_strile_array(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    patch: &DeferredStrilePatch,
    values: &[u64],
    append_offset: u64,
    tracker: &mut AllocTracker,
) -> TiffResult<u64> {
    patch_strile_array_with_slot(io, header, patch, values, append_offset, None, tracker)
}

pub(crate) fn patch_strile_array_with_slot(
    io: &mut dyn TiffIo,
    header: &TiffHeader,
    patch: &DeferredStrilePatch,
    values: &[u64],
    append_offset: u64,
    existing_slot: Option<&mut StrileDiskSlot>,
    tracker: &mut AllocTracker,
) -> TiffResult<u64> {
    let is_big = header.is_big_tiff();
    let endian = header.endian;
    let inline_limit = if is_big { 8 } else { 4 };

    let use_long8 = if !is_big {
        false
    } else if is_strile_offset_tag(patch.tag) || patch.data_type == TiffDataType::Long8 {
        true
    } else {
        values.iter().any(|&v| v > u64::from(u32::MAX))
    };

    let disk_val = if use_long8 {
        TagValue::Long8(values.to_vec())
    } else {
        TagValue::Long(downcast_u64_to_u32_vec(values)?)
    };

    let dt = disk_val.data_type();
    let count = disk_val.len() as u64;
    let encoded = disk_val.encode_bytes(endian.is_big_endian(), tracker)?;
    let encoded_len = encoded.len();

    if encoded_len <= inline_limit {
        let res = patch_ifd_entry_in_place(io, header, patch.entry_offset, dt, count, &encoded);
        tracker.free_vec_bytes(encoded);
        res?;
        if let Some(slot) = existing_slot {
            slot.data_offset = None;
            slot.byte_len = encoded_len as u64;
            slot.data_type = dt;
            slot.is_placeholder = false;
        }
        return Ok(append_offset);
    }

    let mut reuse_existing: Option<u64> = None;
    if let Some(slot) = existing_slot.as_ref() {
        if let Some(existing_off) = slot.data_offset {
            if slot.data_type == dt && (encoded_len as u64) <= slot.byte_len {
                reuse_existing = Some(existing_off);
            }
        }
    }

    let (data_off, new_end) = write_out_of_line_payload(
        io,
        reuse_existing,
        append_offset,
        encoded,
        is_big,
        tracker,
        IFD_WRITE_MODULE,
    )?;

    let off_bytes = encode_offset(data_off, is_big, endian, IFD_WRITE_MODULE)?;
    patch_ifd_entry_in_place(
        io,
        header,
        patch.entry_offset,
        dt,
        count,
        &off_bytes[..inline_limit],
    )?;
    if let Some(slot) = existing_slot {
        slot.data_offset = Some(data_off);
        slot.byte_len = encoded_len as u64;
        slot.data_type = dt;
        slot.is_placeholder = false;
    }
    Ok(new_end)
}

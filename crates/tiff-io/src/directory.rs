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

//! High-level TIFF directory state, defaults, multi-directory navigation, SubIFD/EXIF/GPS/custom
//! directory isolation, deferred/forced COG strile array management, and in-place rewrites.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult, FMT_IFD_LOOP, FMT_MISSING_TAG};
use tiff_core::math::{add_64, cast_u64_to_ssize};
use tiff_core::tags::{
    max_color_channels, TiffDataType, COMPRESSION_NONE, COMPRESSION_OJPEG, EXTRASAMPLE_UNSPECIFIED,
    FILLORDER_LSB2MSB, FILLORDER_MSB2LSB, INKSET_CMYK, ORIENTATION_TOPLEFT, PHOTOMETRIC_MINISBLACK,
    PHOTOMETRIC_PALETTE, PHOTOMETRIC_RGB, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG,
    PLANARCONFIG_SEPARATE, PREDICTOR_NONE, RESUNIT_INCH, SAMPLEFORMAT_UINT, THRESHHOLD_BILEVEL,
    TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_DOTRANGE, TIFFTAG_EXTRASAMPLES,
    TIFFTAG_FILLORDER, TIFFTAG_IMAGEDEPTH, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_INKSET,
    TIFFTAG_JPEGIFBYTECOUNT, TIFFTAG_JPEGIFOFFSET, TIFFTAG_JPEGTABLES, TIFFTAG_MATTEING,
    TIFFTAG_MAXSAMPLEVALUE, TIFFTAG_MINSAMPLEVALUE, TIFFTAG_NUMBEROFINKS, TIFFTAG_ORIENTATION,
    TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR, TIFFTAG_REFERENCEBLACKWHITE,
    TIFFTAG_RESOLUTIONUNIT, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL,
    TIFFTAG_SMAXSAMPLEVALUE, TIFFTAG_SMINSAMPLEVALUE, TIFFTAG_STRIPBYTECOUNTS,
    TIFFTAG_STRIPOFFSETS, TIFFTAG_SUBFILETYPE, TIFFTAG_SUBIFD, TIFFTAG_THRESHHOLDING,
    TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEDEPTH, TIFFTAG_TILELENGTH, TIFFTAG_TILEOFFSETS,
    TIFFTAG_TILEWIDTH, TIFFTAG_TRANSFERFUNCTION, TIFFTAG_WHITEPOINT, TIFFTAG_YCBCRCOEFFICIENTS,
    TIFFTAG_YCBCRPOSITIONING, TIFFTAG_YCBCRSUBSAMPLING, YCBCRPOSITION_CENTERED,
};

use crate::codec_hooks::{
    CodecDirSnapshot, CodecFactory, CodecFieldVal, CodecHooks, CodecIoContext, NoopCodecHooks,
    NotConfiguredCodecHooks,
};
use crate::field::{
    self, codec_fields_for_scheme, FieldCount, FieldDescriptor, FieldInfo, FieldRegistry,
    SetGetFieldType, FIELD_CUSTOM,
};
use crate::geometry::{ChoppedStripLayout, ImageGeometry, BIGTIFF_CHOP_THRESHOLD};
use crate::header::{Endian, TiffHeader};
use crate::ifd::{
    self, is_strile_offset_tag, is_strile_tag, tag_value_to_u64_vec, try_tag_value_to_u64_vec,
    CycleTracker, DeferredStrilePatch, DiskTagInput, OnDiskSlot, ParsedIfd, StrileArrayLocation,
    StrileDiskSlot, WrittenIfd, CLASSIC_MAX_OFFSET, TIFF_MAX_DIR_COUNT,
};
use crate::stream::{
    ClientCallbackIo, DiagnosticHandler, ModeEndianOverride, NoopDiagnosticHandler, OpenAccess,
    OpenMode, TiffIo,
};
use crate::tag_value::TagValue;

#[cfg(test)]
#[path = "directory_tests.rs"]
mod directory_tests;

/// Sentinel directory index indicating no directory is currently active (`(tdir_t)-1`).
pub const TIFF_NON_EXISTENT_DIR_NUMBER: u32 = u32::MAX;

const DIR_MODULE: &str = "TiffDirectory";

/// Classification of the currently active IFD in [`TiffDocument`], isolating SubIFD and custom
/// directory chains from the main IFD chain (`BUG-025`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DirKind {
    /// Directory belongs to the main linear IFD chain (zero-based index, or
    /// [`TIFF_NON_EXISTENT_DIR_NUMBER`] when no directory has been read/written yet).
    Main(u32),
    /// Directory is a child SubIFD (or sibling in a SubIFD chain) navigated via `set_sub_directory`.
    SubIfd,
    /// Directory is an EXIF, GPS, or user custom private directory.
    Custom,
}

/// Immutable document identity exposed safely to diagnostics and per-directory tag extenders
/// without aliasing mutable [`TiffDocument`] state (`TIFFFileName`, `TIFFGetMode`, `TIFFClientdata`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocIdentity {
    /// File or stream display name (`TIFFFileName`).
    pub name: String,
    /// Parsed open-mode flags.
    pub mode: OpenMode,
    /// Opaque C-ABI / caller clientdata token (`TIFFClientdata`, `0` when unused).
    pub clientdata_token: usize,
}

impl DocIdentity {
    fn diagnostic_name(&self) -> &str {
        if self.name.is_empty() {
            "TIFFClientOpen"
        } else {
            &self.name
        }
    }
}

/// Per-document tag extender invoked inside `default_directory()` with a mutable field registry
/// and immutable [`DocIdentity`] (`TIFFExtendProc(TIFF*)` safe bridge).
pub type DocTagExtender =
    Arc<dyn Fn(&mut FieldRegistry, &DocIdentity) -> TiffResult<()> + Send + Sync>;

/// Active state for patching a parent IFD's `SubIFD` offset array across child writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubIfdWriteState {
    /// Total number of child SubIFDs declared in the parent `TIFFTAG_SUBIFD` tag.
    pub total_count: u16,
    /// Zero-based index of the next child SubIFD slot to patch.
    pub next_index: u16,
    /// File byte offset where the parent's `SubIFD` offset slot/array starts.
    pub array_file_offset: u64,
    /// Parent IFD's trailing `next_ifd` pointer offset to restore once all SubIFDs are written.
    pub parent_next_ptr_offset: u64,
}

struct DisarmableClientIo {
    inner: ClientCallbackIo,
    disarm: Arc<AtomicBool>,
}

impl Drop for DisarmableClientIo {
    fn drop(&mut self) {
        if self.disarm.load(Ordering::Acquire) {
            self.inner.disarm_close();
        }
    }
}

impl TiffIo for DisarmableClientIo {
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

fn unknown_tag_error(file_name: &str, tag: u32) -> TiffError {
    let kind = if tag > u32::from(u16::MAX) {
        "pseudo-"
    } else {
        ""
    };
    TiffError::Diagnostic(Diagnostic::error(
        "TIFFSetField",
        "%s: Unknown %stag %u",
        vec![
            DiagArg::Str(file_name.to_owned()),
            DiagArg::Str(kind.to_owned()),
            DiagArg::U32(tag),
        ],
    ))
}

fn missing_required_error(tag_name: &str) -> TiffError {
    TiffError::Diagnostic(Diagnostic::error(
        "MissingRequired",
        FMT_MISSING_TAG,
        vec![DiagArg::Str(tag_name.to_owned())],
    ))
}

fn strile_vec_to_tag_value(vals: &[u64], is_big_tiff: bool, dt_hint: Option<TiffDataType>) -> TagValue {
    let prefer_long8 = match dt_hint {
        Some(TiffDataType::Long8) => true,
        _ => is_big_tiff || vals.iter().any(|&v| v > CLASSIC_MAX_OFFSET),
    };
    if prefer_long8 {
        TagValue::Long8(vals.to_vec())
    } else {
        TagValue::Long(vals.iter().map(|&v| v as u32).collect())
    }
}

/// Aligns in-memory `Ifd8`/`Long8` variants with the registered field descriptor before
/// disk normalization so `TiffDataType::Long8` custom tags downcast to `Long` in ClassicTIFF.
fn coerce_tag_for_registry(reg: &FieldRegistry, tag: u32, val: TagValue) -> TagValue {
    if tag == TIFFTAG_SUBIFD {
        return val;
    }
    let Some(desc) = reg.field_with_tag(tag) else {
        return val;
    };
    match (desc.field_type, val) {
        (TiffDataType::Long8, TagValue::Ifd8(v)) => TagValue::Long8(v),
        (TiffDataType::Ifd8, TagValue::Long8(v)) => TagValue::Ifd8(v),
        (_, other) => other,
    }
}

fn is_per_sample_tag(tag: u32) -> bool {
    matches!(
        tag,
        TIFFTAG_BITSPERSAMPLE
            | TIFFTAG_SAMPLEFORMAT
            | TIFFTAG_MINSAMPLEVALUE
            | TIFFTAG_MAXSAMPLEVALUE
            | TIFFTAG_SMINSAMPLEVALUE
            | TIFFTAG_SMAXSAMPLEVALUE
    )
}

fn collapse_uniform_vec<T>(v: &mut Vec<T>, eq: impl Fn(&T, &T) -> bool) {
    if v.len() > 1 && v[1..].iter().all(|x| eq(&v[0], x)) {
        v.truncate(1);
    }
}

fn collapse_uniform_per_sample(val: &mut TagValue) {
    match val {
        TagValue::Short(v) => collapse_uniform_vec(v, PartialEq::eq),
        TagValue::Double(v) => collapse_uniform_vec(v, |a, b| a.to_bits() == b.to_bits()),
        TagValue::Float(v) => collapse_uniform_vec(v, |a, b| a.to_bits() == b.to_bits()),
        TagValue::Byte(v) => collapse_uniform_vec(v, PartialEq::eq),
        TagValue::SByte(v) => collapse_uniform_vec(v, PartialEq::eq),
        TagValue::SShort(v) => collapse_uniform_vec(v, PartialEq::eq),
        TagValue::Long(v) => collapse_uniform_vec(v, PartialEq::eq),
        TagValue::SLong(v) => collapse_uniform_vec(v, PartialEq::eq),
        _ => {}
    }
}

fn replicate_scalar_tag_value(val: &TagValue, count: usize) -> Option<TagValue> {
    if val.len() != 1 || count <= 1 {
        return None;
    }
    Some(match val {
        TagValue::Short(v) => TagValue::Short(vec![v[0]; count]),
        TagValue::Double(v) => TagValue::Double(vec![v[0]; count]),
        TagValue::Float(v) => TagValue::Float(vec![v[0]; count]),
        TagValue::Byte(v) => TagValue::Byte(vec![v[0]; count]),
        TagValue::SByte(v) => TagValue::SByte(vec![v[0]; count]),
        TagValue::SShort(v) => TagValue::SShort(vec![v[0]; count]),
        TagValue::Long(v) => TagValue::Long(vec![v[0]; count]),
        TagValue::SLong(v) => TagValue::SLong(vec![v[0]; count]),
        _ => return None,
    })
}

fn geometry_n_striles(dir: &TiffDirectory) -> u32 {
    dir.geometry()
        .ok()
        .and_then(|g| {
            if dir.is_tiled {
                g.number_of_tiles().ok()
            } else {
                g.number_of_strips().ok()
            }
        })
        .unwrap_or(0)
}

/// In-memory representation of a single TIFF/EXIF/GPS/custom IFD and its decoded tag state.
#[derive(Debug, Clone, PartialEq)]
pub struct TiffDirectory {
    tags: BTreeMap<u32, TagValue>,
    custom_tags: Vec<u32>,
    dirty: bool,
    non_strile_dirty: bool,
    strile_dirty: bool,
    default_fill_order: u16,
    subifd_remaining: u16,
    strip_offsets: Option<Vec<u64>>,
    strip_byte_counts: Option<Vec<u64>>,
    strip_offsets_tracked: usize,
    strip_byte_counts_tracked: usize,
    inferred_extra_samples: Option<Vec<u16>>,
    inferred_extra_samples_tracked: usize,
    strile_offsets_loc: Option<StrileArrayLocation>,
    strile_bytecounts_loc: Option<StrileArrayLocation>,
    is_strip_chopped: bool,
    is_tiled: bool,
    is_big_tiff: bool,
    is_custom_directory: bool,
    defer_strile_writing: bool,
    on_disk_entry_capacity: Option<u64>,
    on_disk_slots: BTreeMap<u16, OnDiskSlot>,
    tracked_bytes: usize,
}

impl Default for TiffDirectory {
    fn default() -> Self {
        Self::new()
    }
}

impl TiffDirectory {
    /// Creates a new default image directory (`Compression = None`, `FillOrder = MSB2LSB`).
    pub fn new() -> Self {
        Self::new_with_fill_order(FILLORDER_MSB2LSB, false)
    }

    /// Creates a new default image directory with explicit `fill_order` and `is_big_tiff` flags.
    pub fn new_with_fill_order(fill_order: u16, is_big_tiff: bool) -> Self {
        Self::new_inner(fill_order, is_big_tiff, false)
    }

    /// Creates an empty custom (EXIF, GPS, or user-defined) directory without image defaults.
    pub fn new_custom(is_big_tiff: bool) -> Self {
        Self::new_inner(FILLORDER_MSB2LSB, is_big_tiff, true)
    }

    fn new_inner(fill_order: u16, is_big_tiff: bool, is_custom_directory: bool) -> Self {
        let mut tags = BTreeMap::new();
        if !is_custom_directory {
            tags.insert(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]));
        }
        Self {
            tags,
            custom_tags: Vec::new(),
            dirty: false,
            non_strile_dirty: false,
            strile_dirty: false,
            default_fill_order: fill_order,
            subifd_remaining: 0,
            strip_offsets: None,
            strip_byte_counts: None,
            strip_offsets_tracked: 0,
            strip_byte_counts_tracked: 0,
            inferred_extra_samples: None,
            inferred_extra_samples_tracked: 0,
            strile_offsets_loc: None,
            strile_bytecounts_loc: None,
            is_strip_chopped: false,
            is_tiled: false,
            is_big_tiff,
            is_custom_directory,
            defer_strile_writing: false,
            on_disk_entry_capacity: None,
            on_disk_slots: BTreeMap::new(),
            tracked_bytes: 0,
        }
    }

    /// Constructs a [`TiffDirectory`] from a [`ParsedIfd`], releasing `ParsedIfd.entries` tracked
    /// memory while transferring ownership of decoded payload tracking.
    pub(crate) fn from_parsed_tracked(
        parsed: ParsedIfd,
        registry: &FieldRegistry,
        fill_order: u16,
        is_big_tiff: bool,
        is_custom_directory: bool,
        tracker: &mut AllocTracker,
    ) -> Self {
        tracker.record_free(parsed.entries_tracked_bytes);
        let slot_rel = if is_big_tiff { 12 } else { 8 };
        let mut on_disk_slots = BTreeMap::new();
        for entry in &parsed.entries {
            on_disk_slots.insert(
                entry.tag,
                OnDiskSlot {
                    entry_offset: entry.inline_slot_offset.saturating_sub(slot_rel),
                    data_offset: entry.data_offset,
                    byte_len: entry.byte_len,
                    data_type: entry.field_type,
                    is_inline: entry.is_inline,
                },
            );
        }

        let mut tags = BTreeMap::new();
        let mut custom_tags = Vec::new();
        for (tag16, mut val) in parsed.values {
            let tag = u32::from(tag16);
            if !is_custom_directory && is_per_sample_tag(tag) {
                collapse_uniform_per_sample(&mut val);
            }
            if registry
                .field_with_tag(tag)
                .is_none_or(|d| d.field_bit == FIELD_CUSTOM)
            {
                custom_tags.push(tag);
            }
            tags.insert(tag, val);
        }

        let is_tiled =
            tags.contains_key(&TIFFTAG_TILEWIDTH) || tags.contains_key(&TIFFTAG_TILELENGTH);
        let subifd_remaining = tags
            .get(&TIFFTAG_SUBIFD)
            .and_then(tag_value_to_u64_vec)
            .and_then(|v| u16::try_from(v.len()).ok())
            .unwrap_or(0);

        let offs_tracked = parsed
            .cached_strile_offsets
            .as_ref()
            .map_or(0, |v| v.capacity() * std::mem::size_of::<u64>());
        let cnts_tracked = parsed
            .cached_strile_bytecounts
            .as_ref()
            .map_or(0, |v| v.capacity() * std::mem::size_of::<u64>());
        let values_only_tracked = parsed
            .values_tracked_bytes
            .saturating_sub(offs_tracked + cnts_tracked);

        Self {
            tags,
            custom_tags,
            dirty: false,
            non_strile_dirty: false,
            strile_dirty: false,
            default_fill_order: fill_order,
            subifd_remaining,
            strip_offsets: parsed.cached_strile_offsets,
            strip_byte_counts: parsed.cached_strile_bytecounts,
            strip_offsets_tracked: offs_tracked,
            strip_byte_counts_tracked: cnts_tracked,
            inferred_extra_samples: None,
            inferred_extra_samples_tracked: 0,
            strile_offsets_loc: parsed.strile_offsets_loc,
            strile_bytecounts_loc: parsed.strile_bytecounts_loc,
            is_strip_chopped: false,
            is_tiled,
            is_big_tiff,
            is_custom_directory,
            defer_strile_writing: false,
            on_disk_entry_capacity: Some(parsed.entry_count_capacity),
            on_disk_slots,
            tracked_bytes: values_only_tracked,
        }
    }

    /// Constructs a [`TiffDirectory`] from a [`ParsedIfd`] using an unmanaged tracker (helper for
    /// unit tests without an active [`TiffDocument`]).
    pub fn from_parsed(
        parsed: ParsedIfd,
        registry: &FieldRegistry,
        fill_order: u16,
        is_big_tiff: bool,
        is_custom_directory: bool,
    ) -> Self {
        let mut scratch = AllocTracker::default();
        Self::from_parsed_tracked(
            parsed,
            registry,
            fill_order,
            is_big_tiff,
            is_custom_directory,
            &mut scratch,
        )
    }

    pub(crate) fn release_tracked(&mut self, tracker: &mut AllocTracker) {
        let total = self.tracked_bytes
            + self.strip_offsets_tracked
            + self.strip_byte_counts_tracked
            + self.inferred_extra_samples_tracked;
        if total > 0 {
            tracker.record_free(total);
            self.tracked_bytes = 0;
            self.strip_offsets_tracked = 0;
            self.strip_byte_counts_tracked = 0;
            self.inferred_extra_samples_tracked = 0;
        }
    }

    pub(crate) fn clear_tracked(&mut self, tracker: &mut AllocTracker) {
        self.release_tracked(tracker);
        self.tags.clear();
        self.custom_tags.clear();
        self.dirty = false;
        self.non_strile_dirty = false;
        self.strile_dirty = false;
        self.subifd_remaining = 0;
        self.strip_offsets = None;
        self.strip_byte_counts = None;
        self.inferred_extra_samples = None;
        self.strile_offsets_loc = None;
        self.strile_bytecounts_loc = None;
        self.is_strip_chopped = false;
        self.is_tiled = false;
        self.defer_strile_writing = false;
        self.on_disk_entry_capacity = None;
        self.on_disk_slots.clear();
    }

    /// Returns a shared map of all non-strile tags stored in this directory.
    pub fn tags(&self) -> &BTreeMap<u32, TagValue> {
        &self.tags
    }

    #[cfg(test)]
    pub(crate) fn insert_raw_tag_for_test(&mut self, tag: u32, val: TagValue) {
        self.tags.insert(tag, val);
    }

    /// Returns the ordered list of `FIELD_CUSTOM` / anonymous tags (`TIFFGetTagListCount`).
    pub fn custom_tags(&self) -> &[u32] {
        &self.custom_tags
    }

    /// Returns `true` if any field in this directory has been modified relative to disk.
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Returns `true` if a non-strile tag has been modified relative to disk.
    pub const fn is_non_strile_dirty(&self) -> bool {
        self.non_strile_dirty
    }

    /// Returns `true` if a strile offset or byte-count tag was modified relative to disk.
    pub const fn is_strile_dirty(&self) -> bool {
        self.strile_dirty
    }

    /// Returns the default bit fill order inherited from open mode (`'B'` vs `'L'`).
    pub const fn default_fill_order(&self) -> u16 {
        self.default_fill_order
    }

    /// Returns the number of child SubIFD slots declared by `TIFFTAG_SUBIFD`.
    pub const fn subifd_remaining(&self) -> u16 {
        self.subifd_remaining
    }

    /// Returns cached strip/tile offsets if loaded or explicitly set.
    pub fn strip_offsets(&self) -> Option<&[u64]> {
        self.strip_offsets.as_deref()
    }

    /// Returns cached strip/tile byte counts if loaded or explicitly set.
    pub fn strip_byte_counts(&self) -> Option<&[u64]> {
        self.strip_byte_counts.as_deref()
    }

    /// Returns the on-disk `StripOffsets`/`TileOffsets` location descriptor, if present.
    pub fn strile_offsets_loc(&self) -> Option<&StrileArrayLocation> {
        self.strile_offsets_loc.as_ref()
    }

    /// Returns the on-disk `StripByteCounts`/`TileByteCounts` location descriptor, if present.
    pub fn strile_bytecounts_loc(&self) -> Option<&StrileArrayLocation> {
        self.strile_bytecounts_loc.as_ref()
    }

    /// Returns `true` when single/huge uncompressed strips were virtually chopped on read.
    pub const fn is_strip_chopped(&self) -> bool {
        self.is_strip_chopped
    }

    /// Returns `true` if tile dimensions (`TileWidth` or `TileLength`) are configured.
    pub const fn is_tiled(&self) -> bool {
        self.is_tiled
    }

    /// Returns `true` if the backing stream uses BigTIFF 64-bit offsets.
    pub const fn is_big_tiff(&self) -> bool {
        self.is_big_tiff
    }

    /// Returns `true` if this directory represents an EXIF, GPS, or user custom directory.
    pub const fn is_custom_directory(&self) -> bool {
        self.is_custom_directory
    }

    /// Returns `true` if deferred strile placeholder writing is active for this directory.
    pub const fn defer_strile_writing(&self) -> bool {
        self.defer_strile_writing
    }

    /// Retrieves an explicitly set tag value (`TIFFGetField`).
    pub fn get_field(&self, tag: u32) -> Option<&TagValue> {
        self.tags.get(&tag)
    }

    /// Retrieves an explicitly set tag value or falls back to its TIFF specification default
    /// (`TIFFGetFieldDefaulted`).
    pub fn get_field_defaulted(
        &self,
        tag: u32,
        registry: &FieldRegistry,
    ) -> Option<Cow<'_, TagValue>> {
        if let Some(v) = self.tags.get(&tag) {
            return Some(Cow::Borrowed(v));
        }
        self.default_tag_value(tag, registry).map(Cow::Owned)
    }

    fn first_u16(&self, tag: u32, default: u16) -> u16 {
        self.tags
            .get(&tag)
            .and_then(|v| v.as_u16().or_else(|| v.as_u16_slice()?.first().copied()))
            .unwrap_or(default)
    }

    fn max_sample_value(&self) -> u16 {
        let bps = self.first_u16(TIFFTAG_BITSPERSAMPLE, 1);
        if bps >= 16 {
            u16::MAX
        } else {
            ((1_u32 << bps) - 1) as u16
        }
    }

    fn default_tag_value(&self, tag: u32, registry: &FieldRegistry) -> Option<TagValue> {
        match tag {
            TIFFTAG_SUBFILETYPE => Some(TagValue::Long(vec![0])),
            TIFFTAG_BITSPERSAMPLE => Some(TagValue::Short(vec![1])),
            TIFFTAG_COMPRESSION => Some(TagValue::Short(vec![COMPRESSION_NONE])),
            TIFFTAG_THRESHHOLDING => Some(TagValue::Short(vec![THRESHHOLD_BILEVEL])),
            TIFFTAG_FILLORDER => Some(TagValue::Short(vec![self.default_fill_order])),
            TIFFTAG_ORIENTATION => Some(TagValue::Short(vec![ORIENTATION_TOPLEFT])),
            TIFFTAG_SAMPLESPERPIXEL => Some(TagValue::Short(vec![1])),
            TIFFTAG_ROWSPERSTRIP => Some(TagValue::Long(vec![u32::MAX])),
            TIFFTAG_MINSAMPLEVALUE => Some(TagValue::Short(vec![0])),
            TIFFTAG_MAXSAMPLEVALUE => Some(TagValue::Short(vec![self.max_sample_value()])),
            TIFFTAG_PLANARCONFIG => Some(TagValue::Short(vec![PLANARCONFIG_CONTIG])),
            TIFFTAG_RESOLUTIONUNIT => Some(TagValue::Short(vec![RESUNIT_INCH])),
            TIFFTAG_PREDICTOR => registry
                .field_with_tag(TIFFTAG_PREDICTOR)
                .map(|_| TagValue::Short(vec![PREDICTOR_NONE])),
            TIFFTAG_INKSET => Some(TagValue::Short(vec![INKSET_CMYK])),
            TIFFTAG_NUMBEROFINKS => Some(TagValue::Short(vec![4])),
            TIFFTAG_DOTRANGE => Some(TagValue::Short(vec![0, self.max_sample_value()])),
            TIFFTAG_SAMPLEFORMAT => Some(TagValue::Short(vec![SAMPLEFORMAT_UINT])),
            TIFFTAG_EXTRASAMPLES => Some(TagValue::Short(
                self.inferred_extra_samples.clone().unwrap_or_default(),
            )),
            TIFFTAG_MATTEING => Some(TagValue::Short(vec![0])),
            TIFFTAG_WHITEPOINT => Some(TagValue::Rational(vec![
                (345_741_928, 1_000_000_000),
                (358_560_443, 1_000_000_000),
            ])),
            TIFFTAG_TRANSFERFUNCTION => {
                let bps = self.first_u16(TIFFTAG_BITSPERSAMPLE, 1);
                if bps == 0 || bps > 16 {
                    return None;
                }
                let n = 1_usize << bps;
                let denom = (n - 1) as f64;
                let mut table = Vec::with_capacity(n);
                for i in 0..n {
                    let v = (((i as f64) / denom).powf(2.2) * 65535.0 + 0.5)
                        .floor()
                        .min(65535.0) as u16;
                    table.push(v);
                }
                let spp = self.first_u16(TIFFTAG_SAMPLESPERPIXEL, 1);
                let extra = self.tags.get(&TIFFTAG_EXTRASAMPLES).map_or_else(
                    || self.inferred_extra_samples.as_deref().map_or(0, <[u16]>::len),
                    TagValue::len,
                );
                let photo = self.first_u16(TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK);
                let copies = if usize::from(spp).saturating_sub(extra) > 1
                    && photo != PHOTOMETRIC_PALETTE
                {
                    3
                } else {
                    1
                };
                if copies == 1 {
                    Some(TagValue::Short(table))
                } else {
                    let mut all = Vec::with_capacity(n * 3);
                    for _ in 0..3 {
                        all.extend_from_slice(&table);
                    }
                    Some(TagValue::Short(all))
                }
            }
            TIFFTAG_YCBCRCOEFFICIENTS => Some(TagValue::Rational(vec![
                (299, 1000),
                (587, 1000),
                (114, 1000),
            ])),
            TIFFTAG_YCBCRSUBSAMPLING => Some(TagValue::Short(vec![2, 2])),
            TIFFTAG_YCBCRPOSITIONING => Some(TagValue::Short(vec![YCBCRPOSITION_CENTERED])),
            TIFFTAG_REFERENCEBLACKWHITE => {
                let top = u32::from(self.max_sample_value());
                let mid = if self.first_u16(TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK)
                    == PHOTOMETRIC_YCBCR
                {
                    128
                } else {
                    0
                };
                Some(TagValue::Rational(vec![
                    (0, 1),
                    (top, 1),
                    (mid, 1),
                    (top, 1),
                    (mid, 1),
                    (top, 1),
                ]))
            }
            TIFFTAG_IMAGEDEPTH | TIFFTAG_TILEDEPTH => Some(TagValue::Long(vec![1])),
            _ => None,
        }
    }

    fn validate_field_candidate(
        &self,
        tag: u32,
        val: &TagValue,
        desc: &FieldDescriptor,
    ) -> TiffResult<()> {
        if desc.field_type != TiffDataType::Notype && !desc.check_type(val.data_type()) {
            return Err(TiffError::InvalidTagValue {
                tag,
                message: format!(
                    "Incompatible data type {:?} for tag \"{}\"",
                    val.data_type(),
                    desc.name
                ),
            });
        }
        let is_strile = u16::try_from(tag).is_ok_and(is_strile_tag);
        let is_ascii =
            val.data_type() == TiffDataType::Ascii || desc.field_type == TiffDataType::Ascii;
        if !is_strile && !is_ascii {
            let spp = self.first_u16(TIFFTAG_SAMPLESPERPIXEL, 1).max(1);
            let ok = if is_per_sample_tag(tag) {
                val.len() == 1 || val.len() == usize::from(spp)
            } else {
                match desc.write_count {
                    FieldCount::Fixed(n) if n > 0 => val.len() == usize::from(n),
                    FieldCount::Spp => val.len() == 1 || val.len() == usize::from(spp),
                    FieldCount::Variable16
                        if !matches!(tag, TIFFTAG_TRANSFERFUNCTION | tiff_core::tags::TIFFTAG_COLORMAP) =>
                    {
                        val.len() <= usize::from(u16::MAX)
                    }
                    FieldCount::Variable32 => u32::try_from(val.len()).is_ok(),
                    _ => true,
                }
            };
            if !ok {
                return Err(TiffError::InvalidTagValue {
                    tag,
                    message: format!(
                        "Invalid element count {} for tag \"{}\"",
                        val.len(),
                        desc.name
                    ),
                });
            }
        }
        if tag == TIFFTAG_SUBIFD && tag_value_to_u64_vec(val).is_none() {
            return Err(TiffError::InvalidTagValue {
                tag,
                message: "SubIFD tag requires integer/IFD offsets".into(),
            });
        }
        Ok(())
    }

    /// Sets `tag` to `val` after validating against `registry` (`TIFFSetField`).
    pub fn set_field(
        &mut self,
        tag: u32,
        val: TagValue,
        registry: &FieldRegistry,
    ) -> TiffResult<()> {
        let mut scratch = AllocTracker::default();
        self.set_field_tracked(tag, val, registry, &mut scratch, DIR_MODULE)
    }

    pub(crate) fn set_field_tracked(
        &mut self,
        tag: u32,
        val: TagValue,
        registry: &FieldRegistry,
        tracker: &mut AllocTracker,
        file_name: &str,
    ) -> TiffResult<()> {
        let Some(desc) = registry.field_with_tag(tag) else {
            return Err(unknown_tag_error(file_name, tag));
        };
        self.validate_field_candidate(tag, &val, desc)?;
        self.commit_validated_field(tag, val, desc.field_bit == FIELD_CUSTOM, tracker)
    }

    pub(crate) fn commit_validated_field(
        &mut self,
        tag: u32,
        val: TagValue,
        is_custom_bit: bool,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let is_off = matches!(tag, TIFFTAG_STRIPOFFSETS | TIFFTAG_TILEOFFSETS);
        let is_cnt = matches!(tag, TIFFTAG_STRIPBYTECOUNTS | TIFFTAG_TILEBYTECOUNTS);
        if is_off || is_cnt {
            let Some((vec_vals, delta)) = try_tag_value_to_u64_vec(&val, tracker, DIR_MODULE)?
            else {
                return Err(TiffError::InvalidTagValue {
                    tag,
                    message: "Strile array requires integer elements".into(),
                });
            };
            if is_off {
                tracker.record_free(self.strip_offsets_tracked);
                self.strip_offsets = Some(vec_vals);
                self.strip_offsets_tracked = delta;
                self.strile_offsets_loc = None;
                self.is_strip_chopped = false;
            } else {
                tracker.record_free(self.strip_byte_counts_tracked);
                self.strip_byte_counts = Some(vec_vals);
                self.strip_byte_counts_tracked = delta;
                self.strile_bytecounts_loc = None;
            }
            self.dirty = true;
            self.strile_dirty = true;
            return Ok(());
        }

        if tag == TIFFTAG_SUBIFD {
            self.subifd_remaining = val.len() as u16;
        } else if tag == TIFFTAG_EXTRASAMPLES {
            self.inferred_extra_samples = None;
            tracker.record_free(self.inferred_extra_samples_tracked);
            self.inferred_extra_samples_tracked = 0;
        } else if matches!(tag, TIFFTAG_TILEWIDTH | TIFFTAG_TILELENGTH)
            && val.as_u32().unwrap_or(0) > 0
        {
            self.is_tiled = true;
        }

        if is_custom_bit && !self.custom_tags.contains(&tag) {
            self.custom_tags.push(tag);
        }
        self.tags.insert(tag, val);
        self.dirty = true;
        self.non_strile_dirty = true;
        Ok(())
    }

    /// Removes `tag` from the directory (`TIFFUnsetField`), returning `true` if it was present.
    pub fn unset_field(&mut self, tag: u32) -> bool {
        let mut scratch = AllocTracker::default();
        self.unset_field_tracked(tag, &mut scratch)
    }

    pub(crate) fn unset_field_tracked(&mut self, tag: u32, tracker: &mut AllocTracker) -> bool {
        let mut removed = self.tags.remove(&tag).is_some();
        self.custom_tags.retain(|&t| t != tag);
        match tag {
            TIFFTAG_SUBIFD => {
                self.subifd_remaining = 0;
            }
            TIFFTAG_EXTRASAMPLES => {
                self.inferred_extra_samples = None;
                tracker.record_free(self.inferred_extra_samples_tracked);
                self.inferred_extra_samples_tracked = 0;
            }
            TIFFTAG_STRIPOFFSETS | TIFFTAG_TILEOFFSETS => {
                if self.strip_offsets.take().is_some() | self.strile_offsets_loc.take().is_some() {
                    removed = true;
                }
                tracker.record_free(self.strip_offsets_tracked);
                self.strip_offsets_tracked = 0;
                self.is_strip_chopped = false;
            }
            TIFFTAG_STRIPBYTECOUNTS | TIFFTAG_TILEBYTECOUNTS => {
                if self.strip_byte_counts.take().is_some()
                    | self.strile_bytecounts_loc.take().is_some()
                {
                    removed = true;
                }
                tracker.record_free(self.strip_byte_counts_tracked);
                self.strip_byte_counts_tracked = 0;
            }
            TIFFTAG_TILEWIDTH | TIFFTAG_TILELENGTH => {
                self.is_tiled = self.tags.contains_key(&TIFFTAG_TILEWIDTH)
                    || self.tags.contains_key(&TIFFTAG_TILELENGTH);
            }
            _ => {}
        }
        if removed {
            self.dirty = true;
            if u16::try_from(tag).is_ok_and(is_strile_tag) {
                self.strile_dirty = true;
            } else {
                self.non_strile_dirty = true;
            }
        }
        removed
    }

    /// Returns the number of `FIELD_CUSTOM` / anonymous tags (`TIFFGetTagListCount`).
    pub fn tag_list_count(&self) -> usize {
        self.custom_tags.len()
    }

    /// Returns the `FIELD_CUSTOM` tag code at `index` (`TIFFGetTagListEntry`).
    pub fn tag_list_entry(&self, index: usize) -> Option<u32> {
        self.custom_tags.get(index).copied()
    }

    /// Computes an [`ImageGeometry`] populated from this directory's tags and TIFF defaults.
    pub fn geometry(&self) -> TiffResult<ImageGeometry> {
        let ycbcr_subsampling = match self.tags.get(&TIFFTAG_YCBCRSUBSAMPLING) {
            Some(v) => {
                let s = v.as_u16_slice().ok_or_else(|| TiffError::InvalidTagValue {
                    tag: TIFFTAG_YCBCRSUBSAMPLING,
                    message: "YCbCrSubsampling must be SHORT[2]".into(),
                })?;
                if s.len() < 2 {
                    return Err(TiffError::InvalidTagValue {
                        tag: TIFFTAG_YCBCRSUBSAMPLING,
                        message: "YCbCrSubsampling requires 2 elements".into(),
                    });
                }
                [s[0], s[1]]
            }
            None => [2, 2],
        };

        Ok(ImageGeometry {
            width: self
                .tags
                .get(&TIFFTAG_IMAGEWIDTH)
                .and_then(TagValue::as_u32)
                .unwrap_or(0),
            length: self
                .tags
                .get(&TIFFTAG_IMAGELENGTH)
                .and_then(TagValue::as_u32)
                .unwrap_or(0),
            image_depth: self
                .tags
                .get(&TIFFTAG_IMAGEDEPTH)
                .and_then(TagValue::as_u32)
                .unwrap_or(1),
            bits_per_sample: self.first_u16(TIFFTAG_BITSPERSAMPLE, 1),
            samples_per_pixel: self.first_u16(TIFFTAG_SAMPLESPERPIXEL, 1),
            planar_config: self.first_u16(TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG),
            tile_width: self
                .tags
                .get(&TIFFTAG_TILEWIDTH)
                .and_then(TagValue::as_u32)
                .unwrap_or(0),
            tile_length: self
                .tags
                .get(&TIFFTAG_TILELENGTH)
                .and_then(TagValue::as_u32)
                .unwrap_or(0),
            tile_depth: self
                .tags
                .get(&TIFFTAG_TILEDEPTH)
                .and_then(TagValue::as_u32)
                .unwrap_or(1),
            rows_per_strip: self
                .tags
                .get(&TIFFTAG_ROWSPERSTRIP)
                .and_then(TagValue::as_u32)
                .unwrap_or(u32::MAX),
            photometric: self.first_u16(TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK),
            ycbcr_subsampling,
            sample_format: self.first_u16(TIFFTAG_SAMPLEFORMAT, SAMPLEFORMAT_UINT),
            compression: self.first_u16(TIFFTAG_COMPRESSION, COMPRESSION_NONE),
        })
    }

    /// Produces a [`CodecDirSnapshot`] for codec setup, fixup, and encoding/decoding.
    pub fn codec_snapshot(&self, is_big_endian: bool, is_read_only: bool) -> CodecDirSnapshot {
        self.codec_snapshot_with_upsampled(is_big_endian, is_read_only, false)
    }

    fn effective_extra_samples(&self) -> &[u16] {
        if let Some(v) = self
            .tags
            .get(&TIFFTAG_EXTRASAMPLES)
            .and_then(TagValue::as_u16_slice)
        {
            return v;
        }
        self.inferred_extra_samples.as_deref().unwrap_or(&[])
    }

    fn codec_snapshot_with_upsampled(
        &self,
        is_big_endian: bool,
        is_read_only: bool,
        is_upsampled: bool,
    ) -> CodecDirSnapshot {
        let geom = self.geometry().unwrap_or_default();
        let mut snap = CodecDirSnapshot::from_geometry(&geom);
        snap.fill_order = self.first_u16(TIFFTAG_FILLORDER, self.default_fill_order);
        snap.predictor = self.first_u16(TIFFTAG_PREDICTOR, PREDICTOR_NONE);
        snap.jpeg_tables = self
            .tags
            .get(&TIFFTAG_JPEGTABLES)
            .and_then(|v| v.as_bytes().map(ToOwned::to_owned));
        snap.extra_samples = self.effective_extra_samples().to_vec();
        snap.is_big_endian = is_big_endian;
        snap.is_big_tiff = self.is_big_tiff;
        snap.read_mode = is_read_only;
        snap.is_upsampled = is_upsampled;
        snap.scanline_size = geom.scanline_size64_upsampled(is_upsampled).unwrap_or(0);
        if geom.is_tiled() {
            snap.tile_size = geom.tile_size64_upsampled(is_upsampled).unwrap_or(0);
        } else {
            snap.strip_size = geom.strip_size64_upsampled(is_upsampled).unwrap_or(0);
        }
        snap
    }

    fn apply_chopped_layout(&mut self, chopped: ChoppedStripLayout, tracker: &mut AllocTracker) {
        self.tags.insert(
            TIFFTAG_ROWSPERSTRIP,
            TagValue::Long(vec![chopped.rows_per_strip]),
        );
        let new_offs_tracked = chopped.offsets.capacity() * std::mem::size_of::<u64>();
        let new_cnts_tracked = chopped.byte_counts.capacity() * std::mem::size_of::<u64>();
        tracker.record_free(self.strip_offsets_tracked + self.strip_byte_counts_tracked);
        self.strip_offsets = Some(chopped.offsets);
        self.strip_byte_counts = Some(chopped.byte_counts);
        self.strip_offsets_tracked = new_offs_tracked;
        self.strip_byte_counts_tracked = new_cnts_tracked;
        self.strile_offsets_loc = None;
        self.strile_bytecounts_loc = None;
        self.is_strip_chopped = true;
    }

    fn apply_snapshot_fixups(
        &mut self,
        before: &CodecDirSnapshot,
        after: &CodecDirSnapshot,
        tracker: &mut AllocTracker,
    ) {
        let tags = &mut self.tags;
        let mut insert_u32 = |tag: u32, old: u32, new: u32| {
            if new != old {
                tags.insert(tag, TagValue::Long(vec![new]));
            }
        };
        insert_u32(TIFFTAG_IMAGEWIDTH, before.width, after.width);
        insert_u32(TIFFTAG_IMAGELENGTH, before.length, after.length);
        insert_u32(TIFFTAG_IMAGEDEPTH, before.image_depth, after.image_depth);
        insert_u32(TIFFTAG_TILEWIDTH, before.tile_width, after.tile_width);
        insert_u32(TIFFTAG_TILELENGTH, before.tile_length, after.tile_length);
        insert_u32(TIFFTAG_TILEDEPTH, before.tile_depth, after.tile_depth);
        insert_u32(TIFFTAG_ROWSPERSTRIP, before.rows_per_strip, after.rows_per_strip);

        let mut insert_u16 = |tag: u32, old: u16, new: u16| {
            if new != old {
                tags.insert(tag, TagValue::Short(vec![new]));
            }
        };
        insert_u16(
            TIFFTAG_BITSPERSAMPLE,
            before.bits_per_sample,
            after.bits_per_sample,
        );
        insert_u16(
            TIFFTAG_SAMPLESPERPIXEL,
            before.samples_per_pixel,
            after.samples_per_pixel,
        );
        insert_u16(TIFFTAG_PLANARCONFIG, before.planar_config, after.planar_config);
        insert_u16(TIFFTAG_PHOTOMETRIC, before.photometric, after.photometric);
        insert_u16(TIFFTAG_COMPRESSION, before.compression, after.compression);
        insert_u16(TIFFTAG_FILLORDER, before.fill_order, after.fill_order);
        insert_u16(TIFFTAG_SAMPLEFORMAT, before.sample_format, after.sample_format);
        insert_u16(TIFFTAG_PREDICTOR, before.predictor, after.predictor);

        if after.ycbcr_subsampling != before.ycbcr_subsampling {
            self.tags.insert(
                TIFFTAG_YCBCRSUBSAMPLING,
                TagValue::Short(after.ycbcr_subsampling.to_vec()),
            );
        }
        if after.jpeg_tables != before.jpeg_tables {
            if let Some(tbl) = &after.jpeg_tables {
                self.tags
                    .insert(TIFFTAG_JPEGTABLES, TagValue::Undefined(tbl.clone()));
            } else {
                self.tags.remove(&TIFFTAG_JPEGTABLES);
            }
        }
        if after.extra_samples != before.extra_samples {
            self.inferred_extra_samples = None;
            tracker.record_free(self.inferred_extra_samples_tracked);
            self.inferred_extra_samples_tracked = 0;
            if after.extra_samples.is_empty() {
                self.tags.remove(&TIFFTAG_EXTRASAMPLES);
            } else {
                self.tags.insert(
                    TIFFTAG_EXTRASAMPLES,
                    TagValue::Short(after.extra_samples.clone()),
                );
            }
        }
        self.is_tiled = after.is_tiled || after.tile_width > 0 || after.tile_length > 0;
    }
}

fn make_codec_hooks(
    factory: Option<&Arc<dyn CodecFactory>>,
    scheme: u16,
    options: &OpenOptions,
) -> Box<dyn CodecHooks> {
    if let Some(fac) = factory {
        if let Some(hooks) = fac.create_hooks_with_options(scheme, options) {
            return hooks;
        }
        if let Some(info) = fac.find_codec(scheme) {
            return Box::new(NotConfiguredCodecHooks::new(scheme, info.name));
        }
    }
    if scheme == COMPRESSION_NONE {
        Box::new(NoopCodecHooks::default())
    } else {
        Box::new(NotConfiguredCodecHooks::new(
            scheme,
            format!("Compression {scheme}"),
        ))
    }
}

struct DirCodecIoContext<'a> {
    io: &'a mut dyn TiffIo,
    dir: &'a mut TiffDirectory,
    endian: Endian,
    on_demand: bool,
    diag: &'a dyn DiagnosticHandler,
    tracker: &'a mut AllocTracker,
}

impl CodecIoContext for DirCodecIoContext<'_> {
    fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        self.io.read_at(offset, buf)
    }

    fn strile_count(&self) -> u64 {
        let offs_count = self
            .dir
            .strip_offsets
            .as_deref()
            .map(|v| v.len() as u64)
            .or_else(|| self.dir.strile_offsets_loc.as_ref().map(|l| l.count));
        let cnts_count = self
            .dir
            .strip_byte_counts
            .as_deref()
            .map(|v| v.len() as u64)
            .or_else(|| self.dir.strile_bytecounts_loc.as_ref().map(|l| l.count));
        match (offs_count, cnts_count) {
            (Some(o), Some(c)) => o.min(c),
            (Some(o), None) => o,
            (None, Some(c)) => c,
            (None, None) => 0,
        }
    }

    fn strile_offset(&mut self, index: u64) -> TiffResult<u64> {
        let idx = u32::try_from(index).map_err(|_| TiffError::integer_overflow(DIR_MODULE))?;
        let before = self.tracker.current_cumulated();
        let res = ifd::lookup_strile_slot(
            idx,
            &mut self.dir.strip_offsets,
            self.dir.strile_offsets_loc.as_ref(),
            self.on_demand,
            self.io,
            self.endian,
            self.tracker,
            "StripOffsets/TileOffsets",
        );
        self.dir.strip_offsets_tracked += self.tracker.current_cumulated().saturating_sub(before);
        res
    }

    fn strile_byte_count(&mut self, index: u64) -> TiffResult<u64> {
        let idx = u32::try_from(index).map_err(|_| TiffError::integer_overflow(DIR_MODULE))?;
        let before = self.tracker.current_cumulated();
        let res = ifd::lookup_strile_slot(
            idx,
            &mut self.dir.strip_byte_counts,
            self.dir.strile_bytecounts_loc.as_ref(),
            self.on_demand,
            self.io,
            self.endian,
            self.tracker,
            "StripByteCounts/TileByteCounts",
        );
        self.dir.strip_byte_counts_tracked +=
            self.tracker.current_cumulated().saturating_sub(before);
        res
    }

    fn emit_diagnostic(&self, diag: &Diagnostic) {
        self.diag.emit(diag);
    }

    fn tracker(&mut self) -> &mut AllocTracker {
        self.tracker
    }
}

/// Complete open TIFF/BigTIFF document managing I/O, IFD navigation, SubIFDs, custom
/// directories, deferred/forced COG strile operations, and in-place rewrites.
pub struct TiffDocument {
    io: Box<dyn TiffIo>,
    client_disarm: Option<Arc<AtomicBool>>,
    identity: DocIdentity,
    header: TiffHeader,
    options: OpenOptions,
    tracker: AllocTracker,
    diag: Arc<dyn DiagnosticHandler>,
    base_registry: FieldRegistry,
    registry: FieldRegistry,
    active_custom_registry: Option<FieldRegistry>,
    doc_tag_extender: Option<DocTagExtender>,
    codec_factory: Option<Arc<dyn CodecFactory>>,
    codec_hooks: Box<dyn CodecHooks>,
    current_dir: TiffDirectory,
    dir_kind: DirKind,
    sub_dir_num: u32,
    current_dir_offset: u64,
    current_next_dir_offset: u64,
    dir_offsets: Vec<u64>,
    cycle_tracker: CycleTracker,
    sub_cycle_tracker: CycleTracker,
    force_absolute_dir_lookup: bool,
    deferred_strile_patches: Vec<DeferredStrilePatch>,
    deferred_patches_by_dir: BTreeMap<u64, Vec<DeferredStrilePatch>>,
    forced_strile_slots: BTreeMap<u64, BTreeMap<u16, StrileDiskSlot>>,
    write_offset: u64,
    subifd_parent_patch: Option<SubIfdWriteState>,
    encode_dirty: bool,
    max_dir_count: usize,
}

impl fmt::Debug for TiffDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TiffDocument")
            .field("name", &self.identity.name)
            .field("header", &self.header)
            .field("mode", &self.identity.mode)
            .field("dir_kind", &self.dir_kind)
            .field("current_dir_offset", &self.current_dir_offset)
            .field("dir_count_known", &self.dir_offsets.len())
            .field("write_offset", &self.write_offset)
            .field("defer_strile_writing", &self.current_dir.defer_strile_writing)
            .finish()
    }
}

impl TiffDocument {
    /// Opens a TIFF document using default [`OpenOptions`], [`NoopDiagnosticHandler`], core TIFF
    /// field table (`FieldRegistry::core_tiff`), and no codec factory.
    pub fn open(io: Box<dyn TiffIo>, mode_str: &str) -> TiffResult<Self> {
        Self::open_with_options(
            io,
            mode_str,
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            None,
        )
    }

    /// Opens a TIFF document from `io` using LibTIFF mode flags, [`OpenOptions`], diagnostics,
    /// core TIFF field table (`FieldRegistry::core_tiff`), and an optional [`CodecFactory`].
    pub fn open_with_options(
        io: Box<dyn TiffIo>,
        mode_str: &str,
        options: OpenOptions,
        diag: Arc<dyn DiagnosticHandler>,
        codec_factory: Option<Arc<dyn CodecFactory>>,
    ) -> TiffResult<Self> {
        Self::open_internal(
            io,
            None,
            String::new(),
            0,
            mode_str,
            options,
            diag,
            codec_factory,
            FieldRegistry::core_tiff(),
            None,
        )
    }

    /// Opens a TIFF document pre-populated with extended GeoTIFF/GDAL/DNG/codec field definitions
    /// (`FieldRegistry::with_extensions`), useful for pure-Rust `tiff-rust` callers.
    pub fn open_with_extensions(
        io: Box<dyn TiffIo>,
        mode_str: &str,
        options: OpenOptions,
        diag: Arc<dyn DiagnosticHandler>,
        codec_factory: Option<Arc<dyn CodecFactory>>,
    ) -> TiffResult<Self> {
        Self::open_internal(
            io,
            None,
            String::new(),
            0,
            mode_str,
            options,
            diag,
            codec_factory,
            FieldRegistry::with_extensions(),
            None,
        )
    }

    /// Opens a [`ClientCallbackIo`]-backed document supporting [`Self::cleanup_disarm`] (`TIFFCleanup`).
    pub fn open_client(
        client_io: ClientCallbackIo,
        mode_str: &str,
        options: OpenOptions,
        diag: Arc<dyn DiagnosticHandler>,
        codec_factory: Option<Arc<dyn CodecFactory>>,
        clientdata_token: usize,
        doc_extender: Option<DocTagExtender>,
    ) -> TiffResult<Self> {
        let name = client_io.name().to_owned();
        let disarm = Arc::new(AtomicBool::new(false));
        let wrapped = DisarmableClientIo {
            inner: client_io,
            disarm: Arc::clone(&disarm),
        };
        Self::open_internal(
            Box::new(wrapped),
            Some(disarm),
            name,
            clientdata_token,
            mode_str,
            options,
            diag,
            codec_factory,
            FieldRegistry::core_tiff(),
            doc_extender,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_internal(
        mut io: Box<dyn TiffIo>,
        client_disarm: Option<Arc<AtomicBool>>,
        name: String,
        clientdata_token: usize,
        mode_str: &str,
        options: OpenOptions,
        diag: Arc<dyn DiagnosticHandler>,
        codec_factory: Option<Arc<dyn CodecFactory>>,
        base_registry: FieldRegistry,
        doc_tag_extender: Option<DocTagExtender>,
    ) -> TiffResult<Self> {
        let mode = OpenMode::parse(mode_str)?;
        let identity = DocIdentity {
            name,
            mode: mode.clone(),
            clientdata_token,
        };
        mode.emit_mode_warnings(identity.diagnostic_name(), &*diag);

        let tracker = AllocTracker::new(&options);
        let mut write_offset = 0_u64;

        // Use true stream end (`seek_end`) rather than advisory `io.size()` when checking if
        // an `'a'` append file needs a fresh TIFF header.
        let header = if mode.access.is_truncate()
            || (mode.access == OpenAccess::Append && io.seek_end()? == 0)
        {
            let endian = match mode.endian_override {
                Some(ModeEndianOverride::Little) => Endian::Little,
                Some(ModeEndianOverride::Big) => Endian::Big,
                None => Endian::host(),
            };
            let hdr = if mode.creates_big_tiff() {
                TiffHeader::big_tiff(endian, 0)
            } else {
                TiffHeader::classic(endian, 0)
            };
            hdr.write_to(&mut *io)?;
            write_offset = hdr.header_byte_size();
            hdr
        } else {
            let hdr = TiffHeader::read_from(&mut *io)?;
            if mode.access.allows_write() {
                write_offset = io.seek_end()?.max(hdr.header_byte_size());
            }
            hdr
        };

        let fill_order = mode.fill_order.as_tag_value();
        let codec_hooks = make_codec_hooks(codec_factory.as_ref(), COMPRESSION_NONE, &options);
        let current_dir = TiffDirectory::new_with_fill_order(fill_order, header.is_big_tiff());

        let mut doc = Self {
            io,
            client_disarm,
            identity,
            header,
            options,
            tracker,
            diag,
            registry: base_registry.clone(),
            base_registry,
            active_custom_registry: None,
            doc_tag_extender,
            codec_factory,
            codec_hooks,
            current_dir,
            dir_kind: DirKind::Main(TIFF_NON_EXISTENT_DIR_NUMBER),
            sub_dir_num: 0,
            current_dir_offset: 0,
            current_next_dir_offset: 0,
            dir_offsets: Vec::new(),
            cycle_tracker: CycleTracker::new(TIFF_MAX_DIR_COUNT),
            sub_cycle_tracker: CycleTracker::new(TIFF_MAX_DIR_COUNT),
            force_absolute_dir_lookup: false,
            deferred_strile_patches: Vec::new(),
            deferred_patches_by_dir: BTreeMap::new(),
            forced_strile_slots: BTreeMap::new(),
            write_offset,
            subifd_parent_patch: None,
            encode_dirty: false,
            max_dir_count: TIFF_MAX_DIR_COUNT,
        };

        if !doc.identity.mode.header_only {
            doc.default_directory()?;
        }

        if matches!(doc.identity.mode.access, OpenAccess::Read | OpenAccess::ReadWrite)
            && !doc.identity.mode.header_only
        {
            if doc.header.first_dir_offset == 0 {
                return Err(TiffError::InvalidIfd(
                    "TIFF stream has no initial directory (first_dir_offset == 0)".into(),
                ));
            }
            doc.read_directory()?;
        }

        Ok(doc)
    }

    /// Returns the immutable document identity (`name`, `mode`, `clientdata_token`).
    pub const fn identity(&self) -> &DocIdentity {
        &self.identity
    }

    /// Returns the display file/stream name (`TIFFFileName`).
    pub fn file_name(&self) -> &str {
        &self.identity.name
    }

    /// Updates the display file/stream name (`TIFFSetFileName`).
    pub fn set_file_name(&mut self, name: impl Into<String>) {
        self.identity.name = name.into();
    }

    /// Returns the parsed [`OpenMode`] flags.
    pub const fn mode(&self) -> &OpenMode {
        &self.identity.mode
    }

    /// Returns the opaque caller/C-ABI `clientdata` token (`TIFFClientdata`).
    pub const fn clientdata_token(&self) -> usize {
        self.identity.clientdata_token
    }

    /// Updates the opaque `clientdata` token (`TIFFSetClientdata`).
    pub fn set_clientdata_token(&mut self, token: usize) {
        self.identity.clientdata_token = token;
    }

    /// Installs or replaces the per-document [`DocTagExtender`] invoked in `default_directory()`.
    pub fn set_doc_tag_extender(&mut self, extender: Option<DocTagExtender>) {
        self.doc_tag_extender = extender;
    }

    /// Returns the parsed/created [`TiffHeader`].
    pub const fn header(&self) -> &TiffHeader {
        &self.header
    }

    /// Returns the configured [`OpenOptions`].
    pub const fn options(&self) -> &OpenOptions {
        &self.options
    }

    /// Returns a shared reference to the live [`AllocTracker`].
    pub const fn tracker(&self) -> &AllocTracker {
        &self.tracker
    }

    /// Returns a mutable reference to the live [`AllocTracker`].
    pub fn tracker_mut(&mut self) -> &mut AllocTracker {
        &mut self.tracker
    }

    /// Returns the diagnostic sink attached to this document.
    pub fn diag(&self) -> &Arc<dyn DiagnosticHandler> {
        &self.diag
    }

    /// Returns a trait-object view of the diagnostic sink attached to this document.
    pub fn diagnostic_handler(&self) -> &dyn DiagnosticHandler {
        &*self.diag
    }

    /// Returns the active [`FieldRegistry`].
    pub fn registry(&self) -> &FieldRegistry {
        self.active_registry()
    }

    /// Returns a shared reference to the active [`CodecHooks`].
    pub fn codec_hooks(&self) -> &dyn CodecHooks {
        &*self.codec_hooks
    }

    /// Returns a mutable reference to the active [`CodecHooks`].
    pub fn codec_hooks_mut(&mut self) -> &mut dyn CodecHooks {
        &mut *self.codec_hooks
    }

    /// Invokes `f` with simultaneous mutable access to the active [`CodecHooks`] and a
    /// [`CodecIoContext`] backed by disjoint fields of this document.
    pub fn with_codec_hooks_and_io<R>(
        &mut self,
        f: impl FnOnce(&mut dyn CodecHooks, &mut dyn CodecIoContext) -> R,
    ) -> R {
        let mut io_ctx = DirCodecIoContext {
            io: &mut *self.io,
            dir: &mut self.current_dir,
            endian: self.header.endian,
            on_demand: self.identity.mode.lazy_strile_load,
            diag: &*self.diag,
            tracker: &mut self.tracker,
        };
        f(&mut *self.codec_hooks, &mut io_ctx)
    }

    /// Returns a shared reference to the currently loaded or staged [`TiffDirectory`].
    pub const fn current_dir(&self) -> &TiffDirectory {
        &self.current_dir
    }

    /// Returns the classification of the currently active IFD ([`DirKind`]).
    pub const fn dir_kind(&self) -> DirKind {
        self.dir_kind
    }

    /// Returns discovered main-chain IFD byte offsets indexed by zero-based directory number.
    pub fn dir_offsets(&self) -> &[u64] {
        &self.dir_offsets
    }

    /// Returns flat list of pending deferred strile patches across written directories.
    pub fn deferred_strile_patches(&self) -> &[DeferredStrilePatch] {
        &self.deferred_strile_patches
    }

    /// Returns `true` when deferred strile array writing is active for the current directory.
    pub const fn defer_strile_writing(&self) -> bool {
        self.current_dir.defer_strile_writing
    }

    /// Returns the strile/data write cursor offset.
    pub const fn write_offset(&self) -> u64 {
        self.write_offset
    }

    /// Returns active SubIFD parent patching state, if writing child SubIFDs.
    pub fn subifd_parent_patch(&self) -> Option<&SubIfdWriteState> {
        self.subifd_parent_patch.as_ref()
    }

    /// Returns `true` when encoding hooks need `post_encode` / pre-write fixups on directory write.
    pub const fn encode_dirty(&self) -> bool {
        self.encode_dirty
    }

    /// Marks the active directory as having encoded pixel data requiring `post_encode()`.
    pub fn mark_encode_dirty(&mut self) {
        self.encode_dirty = true;
    }

    /// Sets whether the active directory has encoded pixel data requiring pre-write fixups and
    /// `post_encode()`.
    pub fn set_encode_dirty(&mut self, dirty: bool) {
        self.encode_dirty = dirty;
    }

    /// Sets the current directory's dirty flag (and clears `non_strile_dirty` / `strile_dirty`
    /// when `dirty` is `false`) so temporary format toggles can restore a clean directory state
    /// on `"r+"` handles.
    pub fn set_dir_dirty(&mut self, dirty: bool) {
        self.current_dir.dirty = dirty;
        if !dirty {
            self.current_dir.non_strile_dirty = false;
            self.current_dir.strile_dirty = false;
        }
    }

    /// Returns `true` when `set_directory` must resolve from header `first_dir_offset` / main chain.
    pub const fn force_absolute_dir_lookup(&self) -> bool {
        self.force_absolute_dir_lookup
    }

    /// Releases tracked directory buffers, invokes `codec_hooks.cleanup()`, and disarms
    /// close-on-drop for [`ClientCallbackIo`] handles opened via [`Self::open_client`]
    /// (`TIFFCleanup`).
    pub fn cleanup_disarm(&mut self) {
        if let Some(flag) = &self.client_disarm {
            flag.store(true, Ordering::Release);
        }
        self.codec_hooks.cleanup();
        self.current_dir.release_tracked(&mut self.tracker);
    }

    #[inline]
    fn header_first_dir_ptr_offset(&self) -> u64 {
        if self.header.is_big_tiff() { 8 } else { 4 }
    }

    #[inline]
    fn active_registry(&self) -> &FieldRegistry {
        self.active_custom_registry.as_ref().unwrap_or(&self.registry)
    }

    fn prepare_main_registry(&self) -> TiffResult<FieldRegistry> {
        let mut reg = self.base_registry.clone();
        reg.clear_anonymous_fields();
        field::invoke_tag_extender(&mut reg);
        if let Some(ext) = &self.doc_tag_extender {
            ext(&mut reg, &self.identity)?;
        }
        Ok(reg)
    }

    /// Resets per-directory field registry (clearing anonymous/codec tags and invoking extenders),
    /// codec state, and per-directory `defer_strile_writing` (`TIFFDefaultDirectory`).
    pub fn default_directory(&mut self) -> TiffResult<()> {
        let staged_reg = self.prepare_main_registry()?;
        let staged_hooks =
            make_codec_hooks(self.codec_factory.as_ref(), COMPRESSION_NONE, &self.options);
        self.codec_hooks.cleanup();
        self.codec_hooks = staged_hooks;
        self.active_custom_registry = None;
        self.registry = staged_reg;
        self.current_dir.release_tracked(&mut self.tracker);
        self.current_dir = TiffDirectory::new_with_fill_order(
            self.identity.mode.fill_order.as_tag_value(),
            self.header.is_big_tiff(),
        );
        self.current_dir_offset = 0;
        self.current_next_dir_offset = 0;
        self.encode_dirty = false;
        Ok(())
    }

    /// Returns the configured maximum directory chain limit.
    pub const fn max_dir_count(&self) -> usize {
        self.max_dir_count
    }

    /// Overrides the maximum directory chain limit (primarily for testing).
    pub fn set_max_dir_count(&mut self, max_dir_count: usize) {
        self.max_dir_count = max_dir_count;
        self.cycle_tracker.set_max_dir_count(max_dir_count);
        self.sub_cycle_tracker.set_max_dir_count(max_dir_count);
    }

    /// Merges custom field descriptors into the active registry (`TIFFMergeFieldInfo`).
    pub fn merge_field_info(&mut self, infos: &[FieldInfo]) -> TiffResult<usize> {
        if let Some(custom_reg) = self.active_custom_registry.as_mut() {
            custom_reg.merge_field_info(infos)
        } else {
            // Keep caller-merged fields in `base_registry` too so switching compression or
            // calling `default_directory()` retains them (matching LibTIFF `TIFFMergeFieldInfo`).
            let _ = self.base_registry.merge_field_info(infos)?;
            self.registry.merge_field_info(infos)
        }
    }

    /// Looks up a field descriptor matching `tag` and `data_type` (`TIFFFindField`).
    pub fn find_field(&self, tag: u32, data_type: TiffDataType) -> Option<&FieldDescriptor> {
        self.active_registry().find_field(tag, data_type)
    }

    /// Looks up a field descriptor by numeric tag (`TIFFFieldWithTag`).
    pub fn field_with_tag(&self, tag: u32) -> Option<&FieldDescriptor> {
        self.active_registry().field_with_tag(tag)
    }

    /// Looks up a field descriptor by name (`TIFFFieldWithName`).
    pub fn field_with_name(&self, name: &str) -> Option<&FieldDescriptor> {
        self.active_registry().field_with_name(name)
    }

    /// Returns `true` if the current directory uses tiled layout (`TIFFIsTiled`).
    pub const fn is_tiled(&self) -> bool {
        self.current_dir.is_tiled
    }

    /// Returns `true` if the stream uses BigTIFF 64-bit offsets (`TIFFIsBigTIFF`).
    pub const fn is_big_tiff(&self) -> bool {
        self.header.is_big_tiff()
    }

    /// Returns `true` if the stream byte order is big-endian (`TIFFIsBigEndian`).
    pub const fn is_big_endian(&self) -> bool {
        self.header.endian.is_big_endian()
    }

    /// Returns `true` if the stream byte order differs from host order (`TIFFIsByteSwapped`).
    pub const fn is_byte_swapped(&self) -> bool {
        self.header.endian.is_byte_swapped()
    }

    /// Returns `true` if the effective bit fill order is MSB-to-LSB (`TIFFIsMSB2LSB`).
    pub fn is_msb2lsb(&self) -> bool {
        self.current_dir
            .first_u16(TIFFTAG_FILLORDER, self.current_dir.default_fill_order)
            != FILLORDER_LSB2MSB
    }

    /// Returns `true` if active codec hooks upsample subsampled data (`TIFFIsUpSampled`).
    pub fn is_upsampled(&self) -> bool {
        self.codec_hooks.is_upsampled()
    }

    /// Computes [`ImageGeometry`] for the current directory.
    pub fn geometry(&self) -> TiffResult<ImageGeometry> {
        self.current_dir.geometry()
    }

    /// Computes scanline byte size accounting for codec upsampling (`TIFFScanlineSize64`).
    pub fn scanline_size64(&self) -> TiffResult<u64> {
        self.geometry()?
            .scanline_size64_upsampled(self.is_upsampled())
    }

    /// Computes nominal strip byte size accounting for codec upsampling (`TIFFStripSize64`).
    pub fn strip_size64(&self) -> TiffResult<u64> {
        self.geometry()?
            .strip_size64_upsampled(self.is_upsampled())
    }

    /// Computes full tile byte size accounting for codec upsampling (`TIFFTileSize64`).
    pub fn tile_size64(&self) -> TiffResult<u64> {
        self.geometry()?
            .tile_size64_upsampled(self.is_upsampled())
    }

    /// Computes default `RowsPerStrip`, passing geometry estimate into `codec_hooks.default_strip_size`.
    pub fn default_strip_size(&self, request: u32) -> TiffResult<u32> {
        let base = self.geometry()?.default_strip_size(request)?;
        Ok(self.codec_hooks.default_strip_size(base))
    }

    /// Computes default tile dimensions, passing geometry alignment into `codec_hooks.default_tile_size`.
    pub fn default_tile_size(&self, width: u32, length: u32) -> TiffResult<(u32, u32)> {
        let (w, l) = self.geometry()?.default_tile_size(width, length);
        Ok(self.codec_hooks.default_tile_size(w, l))
    }

    /// Captures a [`CodecDirSnapshot`] for the current directory including `is_upsampled`.
    pub fn codec_snapshot(&self) -> CodecDirSnapshot {
        self.current_dir.codec_snapshot_with_upsampled(
            self.header.endian.is_big_endian(),
            self.identity.mode.access.is_read_only(),
            self.codec_hooks.is_upsampled(),
        )
    }

    /// Returns the zero-based current directory index (`TIFFCurrentDirectory`), or
    /// [`TIFF_NON_EXISTENT_DIR_NUMBER`] (`u32::MAX`) if none is active or in a custom directory.
    pub const fn current_directory(&self) -> u32 {
        match self.dir_kind {
            DirKind::Main(n) => n,
            DirKind::SubIfd => self.sub_dir_num,
            DirKind::Custom => TIFF_NON_EXISTENT_DIR_NUMBER,
        }
    }

    /// Returns the file byte offset of the current directory (`TIFFCurrentDirOffset`).
    pub const fn current_dir_offset(&self) -> u64 {
        self.current_dir_offset
    }

    /// Returns `true` if the current directory has no subsequent sibling IFD (`TIFFLastDirectory`).
    pub const fn last_directory(&self) -> bool {
        self.current_next_dir_offset == 0
    }

    /// Retrieves a tag value from the current directory or active codec hooks (`TIFFGetField`).
    pub fn get_field(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        if let Some(codec_val) = self.codec_hooks.vget_field(tag) {
            return Some(Cow::Owned(codec_val.into_tag_value()));
        }
        if matches!(tag, TIFFTAG_STRIPOFFSETS | TIFFTAG_TILEOFFSETS) {
            if let Some(offs) = self.current_dir.strip_offsets.as_deref() {
                let dt_hint = self
                    .current_dir
                    .strile_offsets_loc
                    .as_ref()
                    .map(|l| l.data_type);
                return Some(Cow::Owned(strile_vec_to_tag_value(
                    offs,
                    self.header.is_big_tiff(),
                    dt_hint,
                )));
            }
        } else if matches!(tag, TIFFTAG_STRIPBYTECOUNTS | TIFFTAG_TILEBYTECOUNTS) {
            if let Some(cnts) = self.current_dir.strip_byte_counts.as_deref() {
                let dt_hint = self
                    .current_dir
                    .strile_bytecounts_loc
                    .as_ref()
                    .map(|l| l.data_type);
                return Some(Cow::Owned(strile_vec_to_tag_value(
                    cnts,
                    self.header.is_big_tiff(),
                    dt_hint,
                )));
            }
        }
        self.current_dir.get_field(tag).map(Cow::Borrowed)
    }

    /// Retrieves a tag value or its TIFF specification default (`TIFFGetFieldDefaulted`).
    pub fn get_field_defaulted(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        if let Some(v) = self.get_field(tag) {
            return Some(v);
        }
        self.current_dir
            .default_tag_value(tag, self.active_registry())
            .map(Cow::Owned)
    }

    fn apply_codec_dir_fields(&mut self, fields: Vec<(u32, TagValue)>) -> TiffResult<()> {
        for (dir_tag, val) in fields {
            if let Some(desc) = self.active_registry().field_with_tag(dir_tag).cloned() {
                let is_pseudo = desc.is_ignored() && desc.field_type == TiffDataType::Notype;
                if is_pseudo || dir_tag > u32::from(u16::MAX) {
                    self.current_dir.tags.insert(dir_tag, val);
                } else {
                    self.current_dir
                        .validate_field_candidate(dir_tag, &val, &desc)?;
                    self.current_dir.commit_validated_field(
                        dir_tag,
                        val,
                        desc.field_bit == FIELD_CUSTOM,
                        &mut self.tracker,
                    )?;
                }
            } else {
                self.current_dir.tags.insert(dir_tag, val);
                if dir_tag <= u32::from(u16::MAX) {
                    self.current_dir.dirty = true;
                }
            }
        }
        Ok(())
    }

    fn apply_linked_codec_fields(&mut self, tag: u32) -> TiffResult<()> {
        let snap = self.codec_snapshot();
        let linked = self.codec_hooks.linked_dir_fields(tag, &snap);
        self.apply_codec_dir_fields(linked)
    }

    /// Sets `tag` to `val` on the current directory (`TIFFSetField`), validating type, count,
    /// and codec/pseudo-tag ownership BEFORE switching `CodecHooks` or mutating directory state.
    pub fn set_field(&mut self, tag: u32, val: TagValue) -> TiffResult<()> {
        if tag == TIFFTAG_SUBIFD && self.subifd_parent_patch.is_some() {
            return Err(TiffError::Unsupported(
                "TIFFSetField: Sorry, cannot nest SubIFDs".into(),
            ));
        }

        if tag == TIFFTAG_COMPRESSION {
            let Some(desc) = self.active_registry().field_with_tag(tag) else {
                return Err(unknown_tag_error(self.identity.diagnostic_name(), tag));
            };
            self.current_dir.validate_field_candidate(tag, &val, desc)?;
            let Some(scheme) = val.as_u16() else {
                return Err(TiffError::InvalidTagValue {
                    tag,
                    message: "Compression tag requires a single u16 scheme".into(),
                });
            };
            if scheme != self.codec_hooks.scheme() {
                let new_hooks = make_codec_hooks(self.codec_factory.as_ref(), scheme, &self.options);
                let old_scheme = self.codec_hooks.scheme();
                let old_hook_fields = self.codec_hooks.codec_fields();
                let core_reg = FieldRegistry::core_tiff();
                if self.active_custom_registry.is_none() {
                    let mut next_reg = self.prepare_main_registry()?;
                    next_reg.merge_descriptors(codec_fields_for_scheme(scheme));
                    next_reg.merge_descriptors(new_hooks.codec_fields());
                    self.registry = next_reg;
                }
                let old_scheme_fields = codec_fields_for_scheme(old_scheme);
                self.current_dir.tags.retain(|&t, _| {
                    if t > u32::from(u16::MAX) {
                        return false;
                    }
                    if core_reg.field_with_tag(t).is_some() {
                        return true;
                    }
                    let is_old_codec_field = old_scheme_fields.iter().any(|d| d.tag == t)
                        || old_hook_fields.iter().any(|d| d.tag == t);
                    !is_old_codec_field
                });
                let retained = &self.current_dir.tags;
                self.current_dir
                    .custom_tags
                    .retain(|t| retained.contains_key(t));
                self.codec_hooks.cleanup();
                self.codec_hooks = new_hooks;
            }
            let mut comp_accepted = false;
            let sg_hint = self.active_registry().field_with_tag(tag).map(|d| d.set_get_type);
            if let Some(cval) = CodecFieldVal::from_tag_value(&val, sg_hint) {
                comp_accepted = self.codec_hooks.vset_field(tag, cval)?;
            }
            let is_custom_bit = self
                .active_registry()
                .field_with_tag(tag)
                .is_some_and(|d| d.field_bit == FIELD_CUSTOM);
            self.current_dir
                .commit_validated_field(tag, val, is_custom_bit, &mut self.tracker)?;
            if comp_accepted {
                self.apply_linked_codec_fields(tag)?;
            }
            return Ok(());
        }

        let reg_entry = self.active_registry().field_with_tag(tag).cloned();
        if let Some(desc) = reg_entry {
            let is_pseudo = desc.is_ignored() && desc.field_type == TiffDataType::Notype;
            if is_pseudo || tag > u32::from(u16::MAX) {
                let Some(cval) = CodecFieldVal::from_tag_value(&val, Some(desc.set_get_type))
                else {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!("Unsupported value for pseudo-tag {}", desc.name),
                    });
                };
                if self.codec_hooks.vset_field(tag, cval)? {
                    self.current_dir.tags.insert(tag, val);
                    self.apply_linked_codec_fields(tag)?;
                    return Ok(());
                }
                return Err(unknown_tag_error(self.identity.diagnostic_name(), tag));
            }

            self.current_dir.validate_field_candidate(tag, &val, &desc)?;
            let mut codec_accepted = false;
            if let Some(cval) = CodecFieldVal::from_tag_value(&val, Some(desc.set_get_type)) {
                codec_accepted = self.codec_hooks.vset_field(tag, cval)?;
            }
            self.current_dir.commit_validated_field(
                tag,
                val,
                desc.field_bit == FIELD_CUSTOM,
                &mut self.tracker,
            )?;
            if codec_accepted {
                self.apply_linked_codec_fields(tag)?;
            }
            return Ok(());
        }

        if let Some(cval) = CodecFieldVal::from_tag_value(&val, None) {
            if self.codec_hooks.vset_field(tag, cval)? {
                self.current_dir.tags.insert(tag, val);
                if tag <= u32::from(u16::MAX) {
                    self.current_dir.dirty = true;
                }
                self.apply_linked_codec_fields(tag)?;
                return Ok(());
            }
        }

        Err(unknown_tag_error(self.identity.diagnostic_name(), tag))
    }

    /// Removes `tag` from the current directory (`TIFFUnsetField`), returning `true` if present.
    pub fn unset_field(&mut self, tag: u32) -> bool {
        if tag == TIFFTAG_COMPRESSION && self.codec_hooks.scheme() != COMPRESSION_NONE {
            self.codec_hooks.cleanup();
            self.codec_hooks = make_codec_hooks(
                self.codec_factory.as_ref(),
                COMPRESSION_NONE,
                &self.options,
            );
            if self.active_custom_registry.is_none() {
                if let Ok(next_reg) = self.prepare_main_registry() {
                    self.registry = next_reg;
                }
            }
        }
        self.current_dir
            .unset_field_tracked(tag, &mut self.tracker)
    }

    /// Returns the number of `FIELD_CUSTOM` / anonymous tags in the current directory.
    pub fn tag_list_count(&self) -> usize {
        self.current_dir.tag_list_count()
    }

    /// Returns the `FIELD_CUSTOM` tag code at `index` in the current directory.
    pub fn tag_list_entry(&self, index: usize) -> Option<u32> {
        self.current_dir.tag_list_entry(index)
    }

    /// Formats the current directory into `out` (`TIFFPrintDirectory`), combining
    /// [`field::format_directory_fields`] with `codec_hooks.print_dir`.
    pub fn print_directory(&self, out: &mut dyn fmt::Write, flags: u32) -> fmt::Result {
        writeln!(
            out,
            "TIFF Directory at offset 0x{:x} ({})",
            self.current_dir_offset, self.current_dir_offset
        )?;
        let reg = self.active_registry();
        let mut owned_fallback: Vec<(FieldDescriptor, Cow<'_, TagValue>)> = Vec::new();
        let mut pairs: Vec<(&FieldDescriptor, &TagValue)> = Vec::new();

        for (&tag, val) in &self.current_dir.tags {
            if tag > u32::from(u16::MAX) {
                continue;
            }
            if let Some(desc) = reg.field_with_tag(tag) {
                pairs.push((desc, val));
            } else {
                owned_fallback.push((
                    FieldDescriptor {
                        tag,
                        read_count: FieldCount::Variable32,
                        write_count: FieldCount::Variable32,
                        field_type: val.data_type(),
                        field_bit: FIELD_CUSTOM,
                        ok_to_change: true,
                        pass_count: true,
                        name: Cow::Owned(format!("Tag {tag}")),
                        is_anonymous: true,
                        set_get_type: SetGetFieldType::Undefined,
                        sub_fields: None,
                    },
                    Cow::Borrowed(val),
                ));
            }
        }

        // Include non-tag-map strile arrays when present in memory.
        for (tag, opt_vec, loc) in [
            (
                if self.current_dir.is_tiled {
                    TIFFTAG_TILEOFFSETS
                } else {
                    TIFFTAG_STRIPOFFSETS
                },
                self.current_dir.strip_offsets.as_deref(),
                self.current_dir.strile_offsets_loc.as_ref(),
            ),
            (
                if self.current_dir.is_tiled {
                    TIFFTAG_TILEBYTECOUNTS
                } else {
                    TIFFTAG_STRIPBYTECOUNTS
                },
                self.current_dir.strip_byte_counts.as_deref(),
                self.current_dir.strile_bytecounts_loc.as_ref(),
            ),
        ] {
            if !self.current_dir.tags.contains_key(&tag) {
                if let Some(vals) = opt_vec {
                    if let Some(desc) = reg.field_with_tag(tag) {
                        let tv = strile_vec_to_tag_value(
                            vals,
                            self.header.is_big_tiff(),
                            loc.map(|l| l.data_type),
                        );
                        owned_fallback.push((desc.clone(), Cow::Owned(tv)));
                    }
                }
            }
        }

        for (desc, val) in &owned_fallback {
            pairs.push((desc, val.as_ref()));
        }

        field::format_directory_fields(out, pairs, flags)?;
        self.codec_hooks.print_dir(out, flags)
    }

    fn set_single_strile_vec(
        tracker: &mut AllocTracker,
        slot: &mut Option<Vec<u64>>,
        tracked: &mut usize,
        value: u64,
    ) -> TiffResult<()> {
        let mut v = Vec::new();
        let delta = tracker.try_reserve_vec(&mut v, 1, "TIFFReadDirectory")?;
        v.push(value);
        *slot = Some(v);
        *tracked = delta;
        Ok(())
    }

    fn apply_ojpeg_read_fixups(&self, dir: &mut TiffDirectory, length: u32) {
        if dir.first_u16(TIFFTAG_SAMPLESPERPIXEL, 1) == 3 {
            match dir.tags.get(&TIFFTAG_PHOTOMETRIC).and_then(TagValue::as_u16) {
                None => {
                    self.diag.emit(&Diagnostic::warning(
                        "TIFFReadDirectory",
                        "Photometric tag is missing, assuming data is YCbCr",
                        Vec::new(),
                    ));
                    dir.tags
                        .insert(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR]));
                }
                Some(PHOTOMETRIC_RGB) => {
                    self.diag.emit(&Diagnostic::warning(
                        "TIFFReadDirectory",
                        "Photometric tag value assumed incorrect, assuming data is YCbCr instead of RGB",
                        Vec::new(),
                    ));
                    dir.tags
                        .insert(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_YCBCR]));
                }
                Some(_) => {}
            }
        }
        if !dir.is_tiled
            && dir.first_u16(TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG) == PLANARCONFIG_SEPARATE
        {
            let rps = dir
                .tags
                .get(&TIFFTAG_ROWSPERSTRIP)
                .and_then(TagValue::as_u32)
                .unwrap_or(u32::MAX);
            if rps >= length {
                self.diag.emit(&Diagnostic::warning(
                    "TIFFReadDirectory",
                    "Planarconfig tag value assumed incorrect, assuming data is contig instead of chunky",
                    Vec::new(),
                ));
                dir.tags
                    .insert(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG]));
            }
        }
    }

    fn normalize_post_read_extra_samples(&mut self, dir: &mut TiffDirectory) -> TiffResult<()> {
        let photometric = dir.first_u16(
            TIFFTAG_PHOTOMETRIC,
            tiff_core::tags::PHOTOMETRIC_MINISWHITE,
        );
        let color_channels = usize::from(max_color_channels(photometric));
        if color_channels == 0 {
            return Ok(());
        }
        let spp = usize::from(dir.first_u16(TIFFTAG_SAMPLESPERPIXEL, 1));
        let existing_len = match dir.tags.get(&TIFFTAG_EXTRASAMPLES) {
            Some(TagValue::Short(v)) => v.len(),
            _ => 0,
        };
        if spp.saturating_sub(existing_len) <= color_channels {
            return Ok(());
        }
        self.diag.emit(&Diagnostic::warning(
            "TIFFReadDirectory",
            "Sum of Photometric type-related color channels and ExtraSamples doesn't match SamplesPerPixel. Defining non-color channels as ExtraSamples.",
            Vec::new(),
        ));
        let new_extra_len = spp - color_channels;
        let mut new_vals = Vec::new();
        let new_tracked =
            self.tracker
                .try_reserve_vec(&mut new_vals, new_extra_len, "TIFFReadDirectory")?;
        if let Some(TagValue::Short(old_vec)) = dir.tags.get(&TIFFTAG_EXTRASAMPLES) {
            new_vals.extend_from_slice(&old_vec[..old_vec.len().min(new_extra_len)]);
            new_vals.resize(new_extra_len, EXTRASAMPLE_UNSPECIFIED);
            if let Some(TagValue::Short(old)) =
                dir.tags.insert(TIFFTAG_EXTRASAMPLES, TagValue::Short(new_vals))
            {
                let freed = (old.capacity() * std::mem::size_of::<u16>()).min(dir.tracked_bytes);
                dir.tracked_bytes -= freed;
                self.tracker.record_free(freed);
            }
            dir.tracked_bytes += new_tracked;
        } else {
            new_vals.resize(new_extra_len, EXTRASAMPLE_UNSPECIFIED);
            self.tracker.record_free(dir.inferred_extra_samples_tracked);
            dir.inferred_extra_samples = Some(new_vals);
            dir.inferred_extra_samples_tracked = new_tracked;
        }
        Ok(())
    }

    fn validate_post_read_image_dir(&mut self, dir: &mut TiffDirectory) -> TiffResult<()> {
        let is_deferred_placeholder = dir
            .strile_offsets_loc
            .as_ref()
            .is_some_and(|l| l.data_type == TiffDataType::Notype && l.count == 0);

        let comp = dir.first_u16(TIFFTAG_COMPRESSION, COMPRESSION_NONE);
        let ojpeg_if = if comp == COMPRESSION_OJPEG && !dir.is_tiled {
            match (
                dir.tags.get(&TIFFTAG_JPEGIFOFFSET).and_then(TagValue::as_u64),
                dir.tags
                    .get(&TIFFTAG_JPEGIFBYTECOUNT)
                    .and_then(TagValue::as_u64),
            ) {
                (Some(off), Some(cnt)) => Some((off, cnt)),
                _ => None,
            }
        } else {
            None
        };

        let length_opt = dir.tags.get(&TIFFTAG_IMAGELENGTH).and_then(TagValue::as_u32);
        let has_offsets = dir.strile_offsets_loc.is_some() || dir.strip_offsets.is_some();

        if !has_offsets {
            if let Some((off, _)) = ojpeg_if {
                Self::set_single_strile_vec(
                    &mut self.tracker,
                    &mut dir.strip_offsets,
                    &mut dir.strip_offsets_tracked,
                    off,
                )?;
            } else {
                let req_name = if dir.is_tiled {
                    "TileOffsets"
                } else {
                    "StripOffsets"
                };
                return Err(missing_required_error(req_name));
            }
        }

        match length_opt {
            None => {
                return Err(missing_required_error("ImageLength"));
            }
            Some(0) => {
                let kind = if dir.is_tiled { "tiles" } else { "strips" };
                return Err(TiffError::Diagnostic(Diagnostic::error(
                    "TIFFReadDirectory",
                    "Cannot handle zero number of %s",
                    vec![DiagArg::Str(kind.to_owned())],
                )));
            }
            Some(length) => {
                if comp == COMPRESSION_OJPEG {
                    self.apply_ojpeg_read_fixups(dir, length);
                }
            }
        }

        if is_deferred_placeholder {
            return Ok(());
        }

        let has_bytecounts =
            dir.strile_bytecounts_loc.is_some() || dir.strip_byte_counts.is_some();
        if !has_bytecounts {
            if let Some((_, cnt)) = ojpeg_if {
                Self::set_single_strile_vec(
                    &mut self.tracker,
                    &mut dir.strip_byte_counts,
                    &mut dir.strip_byte_counts_tracked,
                    cnt,
                )?;
                return Ok(());
            }
            let geom = dir.geometry()?;
            let nstrips = if dir.is_tiled {
                0
            } else {
                geom.number_of_strips().unwrap_or(0)
            };
            if !dir.is_tiled && nstrips == 1 && comp == COMPRESSION_NONE {
                if let Ok(est) = geom.strip_size64() {
                    if est > 0 {
                        self.diag.emit(&Diagnostic::warning(
                            "TIFFReadDirectory",
                            "TIFF directory is missing required \"StripByteCounts\" field, calculating from imagelength",
                            Vec::new(),
                        ));
                        Self::set_single_strile_vec(
                            &mut self.tracker,
                            &mut dir.strip_byte_counts,
                            &mut dir.strip_byte_counts_tracked,
                            est,
                        )?;
                        return Ok(());
                    }
                }
            }
            let req_name = if dir.is_tiled {
                "TileByteCounts"
            } else {
                "StripByteCounts"
            };
            return Err(missing_required_error(req_name));
        }

        Ok(())
    }

    fn maybe_chop_strips_on_read(&mut self, dir: &mut TiffDirectory) {
        if !self.identity.mode.strip_chop || dir.is_tiled {
            return;
        }
        let Ok(geom) = dir.geometry() else {
            return;
        };
        if geom.compression != COMPRESSION_NONE {
            return;
        }
        let is_big = self.header.is_big_tiff();
        let Ok(file_size) = self.io.size() else {
            return;
        };
        let is_read_only = self.identity.mode.access == OpenAccess::Read;

        let plan_chop = |offs: &[u64],
                         cnts: &[u64],
                         tracker: &mut AllocTracker|
         -> Option<ChoppedStripLayout> {
            if cnts.len() == 1 && cnts[0] == 0 && !is_read_only {
                return None;
            }
            geom.chopped_strip_layout(offs, cnts, is_big, true, Some(file_size), tracker)
                .ok()
                .flatten()
        };

        let chopped = if let (Some(offs), Some(cnts)) = (
            dir.strip_offsets.as_deref(),
            dir.strip_byte_counts.as_deref(),
        ) {
            plan_chop(offs, cnts, &mut self.tracker)
        } else if let (Some(off_loc), Some(cnt_loc)) = (
            dir.strile_offsets_loc.clone(),
            dir.strile_bytecounts_loc.clone(),
        ) {
            if off_loc.data_type == TiffDataType::Notype
                || cnt_loc.data_type == TiffDataType::Notype
            {
                return;
            }
            if off_loc.count == 1 && cnt_loc.count == 1 {
                let Ok(o0) = off_loc.read_element_at(0, &mut *self.io, self.header.endian) else {
                    return;
                };
                let Ok(c0) = cnt_loc.read_element_at(0, &mut *self.io, self.header.endian) else {
                    return;
                };
                plan_chop(&[o0], &[c0], &mut self.tracker)
            } else if off_loc.count > 1
                && geom
                    .strip_size64()
                    .is_ok_and(|sz| sz > BIGTIFF_CHOP_THRESHOLD)
            {
                let Ok(offs) =
                    off_loc.load_all(&mut *self.io, self.header.endian, &mut self.tracker)
                else {
                    return;
                };
                let offs_tracked = offs.capacity() * std::mem::size_of::<u64>();
                let Ok(cnts) =
                    cnt_loc.load_all(&mut *self.io, self.header.endian, &mut self.tracker)
                else {
                    self.tracker.record_free(offs_tracked);
                    return;
                };
                let cnts_tracked = cnts.capacity() * std::mem::size_of::<u64>();
                let res = plan_chop(&offs, &cnts, &mut self.tracker);
                self.tracker.record_free(offs_tracked + cnts_tracked);
                res
            } else {
                None
            }
        } else {
            None
        };
        if let Some(layout) = chopped {
            dir.apply_chopped_layout(layout, &mut self.tracker);
        }
    }

    fn load_directory_at(
        &mut self,
        offset: u64,
        custom_registry: Option<FieldRegistry>,
    ) -> TiffResult<u64> {
        let is_custom = custom_registry.is_some();
        let mut staged_reg = match custom_registry {
            Some(r) => r,
            None => self.prepare_main_registry()?,
        };

        let parsed = ifd::read_ifd(
            &mut *self.io,
            &self.header,
            offset,
            &self.options,
            &self.identity.mode,
            &mut staged_reg,
            &mut self.tracker,
            &*self.diag,
        )?;
        let next_ifd_offset = parsed.next_ifd_offset;
        let fill_order = self.identity.mode.fill_order.as_tag_value();
        let is_big = self.header.is_big_tiff();

        let mut dir = TiffDirectory::from_parsed_tracked(
            parsed,
            &staged_reg,
            fill_order,
            is_big,
            is_custom,
            &mut self.tracker,
        );
        if !is_custom && !dir.tags.contains_key(&TIFFTAG_PLANARCONFIG) {
            dir.tags.insert(
                TIFFTAG_PLANARCONFIG,
                TagValue::Short(vec![PLANARCONFIG_CONTIG]),
            );
        }

        let scheme = dir.first_u16(TIFFTAG_COMPRESSION, COMPRESSION_NONE);
        let mut new_hooks = make_codec_hooks(self.codec_factory.as_ref(), scheme, &self.options);
        if !is_custom {
            staged_reg.merge_descriptors(codec_fields_for_scheme(scheme));
            staged_reg.merge_descriptors(new_hooks.codec_fields());
        }

        let init_res: TiffResult<()> = (|| {
            if !is_custom {
                self.validate_post_read_image_dir(&mut dir)?;
                self.normalize_post_read_extra_samples(&mut dir)?;
                if new_hooks.can_decode() {
                    let snap_before = dir.codec_snapshot_with_upsampled(
                        self.header.endian.is_big_endian(),
                        true,
                        new_hooks.is_upsampled(),
                    );
                    let mut snap_after = snap_before.clone();
                    let mut io_ctx = DirCodecIoContext {
                        io: &mut *self.io,
                        dir: &mut dir,
                        endian: self.header.endian,
                        on_demand: self.identity.mode.lazy_strile_load,
                        diag: &*self.diag,
                        tracker: &mut self.tracker,
                    };
                    new_hooks.fixup_tags_with_io(&mut snap_after, &mut io_ctx)?;
                    dir.apply_snapshot_fixups(&snap_before, &snap_after, &mut self.tracker);
                }
                self.maybe_chop_strips_on_read(&mut dir);
            }
            Ok(())
        })();

        if let Err(e) = init_res {
            new_hooks.cleanup();
            dir.release_tracked(&mut self.tracker);
            return Err(e);
        }

        // Re-populate deferred strile patches if reopening a deferred placeholder file in write mode.
        if !is_custom && self.identity.mode.access.allows_write() {
            let off_placeholder = dir
                .strile_offsets_loc
                .as_ref()
                .filter(|l| l.data_type == TiffDataType::Notype && l.count == 0);
            let cnt_placeholder = dir
                .strile_bytecounts_loc
                .as_ref()
                .filter(|l| l.data_type == TiffDataType::Notype && l.count == 0);
            if let (Some(ol), Some(cl)) = (off_placeholder, cnt_placeholder) {
                if let (Some(os), Some(cs)) =
                    (dir.on_disk_slots.get(&ol.tag), dir.on_disk_slots.get(&cl.tag))
                {
                    let n_striles = geometry_n_striles(&dir);
                    let patches = vec![
                        DeferredStrilePatch {
                            tag: ol.tag,
                            entry_offset: os.entry_offset,
                            data_type: if is_big {
                                TiffDataType::Long8
                            } else {
                                TiffDataType::Long
                            },
                            count: u64::from(n_striles),
                        },
                        DeferredStrilePatch {
                            tag: cl.tag,
                            entry_offset: cs.entry_offset,
                            data_type: TiffDataType::Long,
                            count: u64::from(n_striles),
                        },
                    ];
                    self.record_deferred_patches(offset, None, &patches);
                }
            }
        }

        // Commit staged transitions atomically.
        self.codec_hooks.cleanup();
        self.codec_hooks = new_hooks;
        if is_custom {
            self.active_custom_registry = Some(staged_reg);
            self.dir_kind = DirKind::Custom;
        } else {
            self.active_custom_registry = None;
            self.registry = staged_reg;
        }
        self.current_dir.release_tracked(&mut self.tracker);
        self.current_dir = dir;
        self.current_dir_offset = offset;
        self.current_next_dir_offset = next_ifd_offset;
        self.encode_dirty = false;
        Ok(next_ifd_offset)
    }

    fn record_discovered_offset(&mut self, dir_idx: u32, offset: u64) -> TiffResult<()> {
        self.cycle_tracker
            .record_visit(dir_idx, offset, &*self.diag)?;
        if (dir_idx as usize) == self.dir_offsets.len() {
            self.dir_offsets.push(offset);
        }
        Ok(())
    }

    fn walk_to_dir_index(
        &mut self,
        target_idx: Option<u32>,
        stop_on_corrupt_or_loop: bool,
    ) -> TiffResult<()> {
        let mut cur_idx = self.dir_offsets.len() as u32;
        let mut next_off = match self.dir_offsets.last() {
            Some(&last_off) => match ifd::peek_ifd_header(&mut *self.io, &self.header, last_off) {
                Ok(info) => info.next_ifd_offset,
                Err(_) if stop_on_corrupt_or_loop => return Ok(()),
                Err(e) => return Err(e),
            },
            None => self.header.first_dir_offset,
        };

        while next_off != 0 {
            if self.cycle_tracker.contains(next_off) {
                let existing = self.cycle_tracker.dir_index_of(next_off).unwrap_or(cur_idx);
                self.diag.emit(&Diagnostic::warning(
                    "_TIFFCheckDirNumberAndOffset",
                    FMT_IFD_LOOP,
                    vec![
                        DiagArg::I32(cur_idx.saturating_sub(1) as i32),
                        DiagArg::U32(existing),
                        DiagArg::U64(next_off),
                        DiagArg::U64(next_off),
                    ],
                ));
                if stop_on_corrupt_or_loop {
                    self.diag.emit(&Diagnostic::warning(
                        "TIFFAdvanceDirectory",
                        "the next directory %u at offset 0x%lx (%lu) might be an IFD loop. Treating directory %d as last directory",
                        vec![
                            DiagArg::U32(cur_idx),
                            DiagArg::U64(next_off),
                            DiagArg::U64(next_off),
                            DiagArg::I32(cur_idx.saturating_sub(1) as i32),
                        ],
                    ));
                    break;
                }
                return Err(TiffError::IfdLoop {
                    dir_index: existing,
                    offset: next_off,
                });
            }
            if self.cycle_tracker.len() >= self.max_dir_count {
                return Err(TiffError::Diagnostic(Diagnostic::error(
                    "TIFFReadDirectory",
                    "Cannot handle more than %u TIFF directories",
                    vec![DiagArg::U32(
                        u32::try_from(self.max_dir_count).unwrap_or(u32::MAX),
                    )],
                )));
            }

            let info = match ifd::peek_ifd_header(&mut *self.io, &self.header, next_off) {
                Ok(info) => info,
                Err(_) if stop_on_corrupt_or_loop => break,
                Err(e) => return Err(e),
            };
            self.record_discovered_offset(cur_idx, next_off)?;
            if target_idx == Some(cur_idx) {
                break;
            }
            next_off = info.next_ifd_offset;
            cur_idx += 1;
        }
        Ok(())
    }

    fn read_next_subifd(&mut self) -> TiffResult<bool> {
        let next_off = self.current_next_dir_offset;
        if next_off == 0 {
            return Ok(false);
        }
        let Some(next_sub_idx) = self.sub_dir_num.checked_add(1) else {
            return Err(TiffError::integer_overflow("TIFFReadDirectory"));
        };
        if let Some(main_idx) = self.cycle_tracker.dir_index_of(next_off) {
            self.diag.emit(&Diagnostic::warning(
                "_TIFFCheckDirNumberAndOffset",
                FMT_IFD_LOOP,
                vec![
                    DiagArg::I32(self.sub_dir_num as i32),
                    DiagArg::U32(main_idx),
                    DiagArg::U64(next_off),
                    DiagArg::U64(next_off),
                ],
            ));
            return Err(TiffError::IfdLoop {
                dir_index: main_idx,
                offset: next_off,
            });
        }
        let mut staged_sub_tracker = self.sub_cycle_tracker.clone();
        staged_sub_tracker.record_visit(next_sub_idx, next_off, &*self.diag)?;
        self.load_directory_at(next_off, None)?;
        self.sub_cycle_tracker = staged_sub_tracker;
        self.sub_dir_num = next_sub_idx;
        self.dir_kind = DirKind::SubIfd;
        Ok(true)
    }

    /// Reads the next sequential IFD in the active chain (`TIFFReadDirectory`), advancing either
    /// the main IFD chain or an active SubIFD sibling chain without polluting `dir_offsets`.
    pub fn read_directory(&mut self) -> TiffResult<bool> {
        let current_main_idx = match self.dir_kind {
            DirKind::SubIfd => return self.read_next_subifd(),
            DirKind::Main(n) => n,
            DirKind::Custom => TIFF_NON_EXISTENT_DIR_NUMBER,
        };

        let (target_idx, target_off) = if current_main_idx == TIFF_NON_EXISTENT_DIR_NUMBER {
            if self.header.first_dir_offset == 0 {
                return Ok(false);
            }
            (0_u32, self.header.first_dir_offset)
        } else {
            let next_off = self.current_next_dir_offset;
            if next_off == 0 {
                return Ok(false);
            }
            let Some(next_idx) = current_main_idx.checked_add(1) else {
                return Err(TiffError::integer_overflow("TIFFReadDirectory"));
            };
            (next_idx, next_off)
        };

        let mut staged_cycle = self.cycle_tracker.clone();
        let mut push_offset = false;
        if (target_idx as usize) >= self.dir_offsets.len() {
            staged_cycle.record_visit(target_idx, target_off, &*self.diag)?;
            push_offset = true;
        }
        self.load_directory_at(target_off, None)?;
        self.cycle_tracker = staged_cycle;
        if push_offset && (target_idx as usize) == self.dir_offsets.len() {
            self.dir_offsets.push(target_off);
        }
        self.dir_kind = DirKind::Main(target_idx);
        self.force_absolute_dir_lookup = false;
        Ok(true)
    }

    /// Navigates to zero-based main-chain directory `dirnum` (`TIFFSetDirectory`).
    pub fn set_directory(&mut self, dirnum: u32) -> TiffResult<bool> {
        if (dirnum as usize) >= self.dir_offsets.len() {
            self.walk_to_dir_index(Some(dirnum), false)?;
        }
        let Some(&offset) = self.dir_offsets.get(dirnum as usize) else {
            return Ok(false);
        };
        self.load_directory_at(offset, None)?;
        self.dir_kind = DirKind::Main(dirnum);
        self.force_absolute_dir_lookup = false;
        Ok(true)
    }

    /// Loads an arbitrary IFD at byte `offset` (`TIFFSetSubDirectory`).
    ///
    /// If `offset` matches a main-chain IFD, restores `DirKind::Main(idx)`; otherwise switches to
    /// isolated `DirKind::SubIfd` navigation with its own `sub_cycle_tracker` and sets
    /// `force_absolute_dir_lookup = true`.
    pub fn set_sub_directory(&mut self, offset: u64) -> TiffResult<()> {
        if let Some(main_idx) = self.dir_offsets.iter().position(|&o| o == offset) {
            self.load_directory_at(offset, None)?;
            self.dir_kind = DirKind::Main(main_idx as u32);
            self.force_absolute_dir_lookup = false;
            return Ok(());
        }

        // Check undiscovered main-chain IFDs safely without failing on a corrupt trailing link.
        let _ = self.walk_to_dir_index(None, true);
        if let Some(main_idx) = self.dir_offsets.iter().position(|&o| o == offset) {
            self.load_directory_at(offset, None)?;
            self.dir_kind = DirKind::Main(main_idx as u32);
            self.force_absolute_dir_lookup = false;
            return Ok(());
        }

        let mut sub_tracker = CycleTracker::new(self.max_dir_count);
        sub_tracker.record_visit(0, offset, &*self.diag)?;
        self.load_directory_at(offset, None)?;
        self.sub_cycle_tracker = sub_tracker;
        self.sub_dir_num = 0;
        self.dir_kind = DirKind::SubIfd;
        self.force_absolute_dir_lookup = true;
        Ok(())
    }

    /// Counts total directories in the main IFD chain (`TIFFNumberOfDirectories`), stopping safely
    /// on loops or corrupt trailing `next_ifd` pointers while enforcing [`Self::max_dir_count`].
    pub fn number_of_directories(&mut self) -> TiffResult<u32> {
        self.walk_to_dir_index(None, true)?;
        let Ok(cnt) = u32::try_from(self.dir_offsets.len()) else {
            return Err(TiffError::integer_overflow("TIFFNumberOfDirectories"));
        };
        Ok(cnt)
    }

    /// Resets the in-memory working directory to a fresh blank directory (`TIFFCreateDirectory`).
    pub fn create_directory(&mut self) -> TiffResult<()> {
        self.default_directory()?;
        if !matches!(self.dir_kind, DirKind::Main(_)) {
            self.dir_kind = DirKind::Main(TIFF_NON_EXISTENT_DIR_NUMBER);
        }
        Ok(())
    }

    /// Reads an EXIF private directory at `offset` using the 81-tag EXIF schema (`TIFFReadEXIFDirectory`).
    pub fn read_exif_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.read_custom_directory(offset, &FieldRegistry::exif())
    }

    /// Reads a GPS private directory at `offset` using the 32-tag GPS schema (`TIFFReadGPSDirectory`).
    pub fn read_gps_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.read_custom_directory(offset, &FieldRegistry::gps())
    }

    /// Reads a custom private directory at `offset` using `custom_registry` (`TIFFReadCustomDirectory`),
    /// preserving existing state untouched on error.
    pub fn read_custom_directory(
        &mut self,
        offset: u64,
        custom_registry: &FieldRegistry,
    ) -> TiffResult<()> {
        self.load_directory_at(offset, Some(custom_registry.clone()))?;
        Ok(())
    }

    /// Initializes a blank EXIF private directory for writing (`TIFFCreateEXIFDirectory`).
    pub fn create_exif_directory(&mut self) -> TiffResult<()> {
        self.create_custom_directory(&FieldRegistry::exif())
    }

    /// Initializes a blank GPS private directory for writing (`TIFFCreateGPSDirectory`).
    pub fn create_gps_directory(&mut self) -> TiffResult<()> {
        self.create_custom_directory(&FieldRegistry::gps())
    }

    /// Initializes a blank custom directory backed by `custom_registry` (`TIFFCreateCustomDirectory`).
    pub fn create_custom_directory(&mut self, custom_registry: &FieldRegistry) -> TiffResult<()> {
        let new_hooks =
            make_codec_hooks(self.codec_factory.as_ref(), COMPRESSION_NONE, &self.options);
        self.codec_hooks.cleanup();
        self.codec_hooks = new_hooks;
        self.active_custom_registry = Some(custom_registry.clone());
        self.current_dir.release_tracked(&mut self.tracker);
        self.current_dir = TiffDirectory::new_custom(self.header.is_big_tiff());
        self.dir_kind = DirKind::Custom;
        self.current_dir_offset = 0;
        self.current_next_dir_offset = 0;
        self.encode_dirty = false;
        Ok(())
    }

    /// Serializes the active custom/EXIF/GPS directory at true EOF without linking it into the
    /// main IFD chain (`TIFFWriteCustomDirectory`), returning its file offset.
    pub fn write_custom_directory(&mut self) -> TiffResult<u64> {
        self.require_writable()?;
        if !self.current_dir.is_custom_directory {
            return Err(TiffError::InvalidIfd(
                "write_custom_directory called on a non-custom directory".into(),
            ));
        }
        let reg = self.active_registry();
        let disk_tags: BTreeMap<u16, TagValue> = self
            .current_dir
            .tags
            .iter()
            .filter_map(|(&t, v)| {
                u16::try_from(t)
                    .ok()
                    .map(|t16| (t16, coerce_tag_for_registry(reg, t, v.clone())))
            })
            .collect();
        let target_off = self.ifd_eof_offset()?;
        let written = ifd::write_ifd(
            &mut *self.io,
            &self.header,
            target_off,
            &disk_tags,
            0,
            false,
            &mut self.tracker,
        )?;
        self.write_offset = self.write_offset.max(written.end_offset);
        self.current_dir_offset = written.ifd_offset;
        self.current_dir.on_disk_entry_capacity = Some(written.entry_count);
        self.current_dir.on_disk_slots = written.entry_slots;
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        self.current_dir.strile_dirty = false;
        let _ = self.io.seek_end()?;
        Ok(written.ifd_offset)
    }

    fn require_writable(&self) -> TiffResult<()> {
        if !self.identity.mode.access.allows_write() {
            return Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: "Cannot write to a read-only TIFF document".into(),
            });
        }
        Ok(())
    }

    fn ifd_eof_offset(&mut self) -> TiffResult<u64> {
        let eof = self.io.seek_end()?.max(self.header.header_byte_size());
        ifd::align_even(eof, self.header.is_big_tiff(), "TIFFWriteDirectory")
    }

    #[inline]
    fn strile_tag_pair(&self) -> (u16, u16) {
        if self.current_dir.is_tiled {
            (TIFFTAG_TILEOFFSETS as u16, TIFFTAG_TILEBYTECOUNTS as u16)
        } else {
            (TIFFTAG_STRIPOFFSETS as u16, TIFFTAG_STRIPBYTECOUNTS as u16)
        }
    }

    fn prepare_disk_tags_for_write(&mut self) -> TiffResult<(BTreeMap<u16, TagValue>, Vec<StrileArrayLocation>)> {
        let reg = self.active_registry();
        let mut owned: BTreeMap<u16, TagValue> = BTreeMap::new();
        for (&tag, val) in &self.current_dir.tags {
            if let Ok(tag16) = u16::try_from(tag) {
                owned.insert(tag16, coerce_tag_for_registry(reg, tag, val.clone()));
            }
        }
        if !self.current_dir.is_custom_directory {
            let spp = usize::from(self.current_dir.first_u16(TIFFTAG_SAMPLESPERPIXEL, 1).max(1));
            if spp > 1 {
                for tag in [
                    TIFFTAG_BITSPERSAMPLE,
                    TIFFTAG_SAMPLEFORMAT,
                    TIFFTAG_MINSAMPLEVALUE,
                    TIFFTAG_MAXSAMPLEVALUE,
                    TIFFTAG_SMINSAMPLEVALUE,
                    TIFFTAG_SMAXSAMPLEVALUE,
                ] {
                    if let Some(val) = owned.get_mut(&(tag as u16)) {
                        if let Some(replicated) = replicate_scalar_tag_value(val, spp) {
                            *val = replicated;
                        }
                    }
                }
            }
        }
        let mut preserved = Vec::new();
        let is_big = self.header.is_big_tiff();

        let (off_tag, cnt_tag) = self.strile_tag_pair();

        if let Some(offs) = self.current_dir.strip_offsets.as_deref() {
            let dt_hint = self
                .current_dir
                .strile_offsets_loc
                .as_ref()
                .map(|l| l.data_type);
            owned.insert(off_tag, strile_vec_to_tag_value(offs, is_big, dt_hint));
        } else if let Some(loc) = self.current_dir.strile_offsets_loc.clone() {
            preserved.push(loc);
        }

        if let Some(cnts) = self.current_dir.strip_byte_counts.as_deref() {
            let dt_hint = self
                .current_dir
                .strile_bytecounts_loc
                .as_ref()
                .map(|l| l.data_type);
            owned.insert(cnt_tag, strile_vec_to_tag_value(cnts, is_big, dt_hint));
        } else if let Some(loc) = self.current_dir.strile_bytecounts_loc.clone() {
            preserved.push(loc);
        }

        let defer_now = self.current_dir.defer_strile_writing && !self.current_dir.strile_dirty;
        if defer_now {
            let n_striles = geometry_n_striles(&self.current_dir) as usize;
            for tag in [off_tag, cnt_tag] {
                if !owned.contains_key(&tag) && !preserved.iter().any(|l| l.tag == tag) {
                    let mut v = Vec::new();
                    if n_striles > 0 {
                        self.tracker
                            .try_reserve_vec(&mut v, n_striles, DIR_MODULE)?;
                        v.resize(n_striles, 0);
                    }
                    owned.insert(tag, TagValue::Long8(v));
                    self.tracker
                        .record_free(n_striles * std::mem::size_of::<u64>());
                }
            }
        }

        Ok((owned, preserved))
    }

    fn record_deferred_patches(
        &mut self,
        dir_offset: u64,
        old_offset: Option<u64>,
        patches: &[DeferredStrilePatch],
    ) {
        if let Some(old) = old_offset {
            self.deferred_patches_by_dir.remove(&old);
        }
        if !patches.is_empty() {
            self.deferred_patches_by_dir
                .insert(dir_offset, patches.to_vec());
        } else {
            self.deferred_patches_by_dir.remove(&dir_offset);
        }
        self.rebuild_flat_deferred_patches();
    }

    fn rebuild_flat_deferred_patches(&mut self) {
        self.deferred_strile_patches.clear();
        for patches in self.deferred_patches_by_dir.values() {
            self.deferred_strile_patches.extend(patches.iter().cloned());
        }
    }

    fn find_incoming_ptr_for_offset(&mut self, dir_offset: u64) -> TiffResult<(usize, u64)> {
        let Some(pos) = self.dir_offsets.iter().position(|&o| o == dir_offset) else {
            return Err(TiffError::InvalidIfd("Error fetching directory link".into()));
        };
        if pos == 0 {
            return Ok((0, self.header_first_dir_ptr_offset()));
        }
        let Some(&prev_off) = self.dir_offsets.get(pos - 1) else {
            return Err(TiffError::InvalidIfd("Error fetching directory link".into()));
        };
        let info = ifd::peek_ifd_header(&mut *self.io, &self.header, prev_off)?;
        Ok((pos, info.next_ifd_ptr_offset))
    }

    fn build_disk_inputs<'a>(
        owned: &'a BTreeMap<u16, TagValue>,
        preserved: &'a [StrileArrayLocation],
    ) -> BTreeMap<u16, DiskTagInput<'a>> {
        let mut inputs: BTreeMap<u16, DiskTagInput<'a>> = owned
            .iter()
            .map(|(&k, v)| (k, DiskTagInput::Value(v)))
            .collect();
        for loc in preserved {
            inputs.insert(loc.tag, DiskTagInput::PreservedStrile(loc));
        }
        inputs
    }

    fn ensure_tail_link_ptr(&mut self) -> TiffResult<u64> {
        self.walk_to_dir_index(None, false)?;
        match self.dir_offsets.last().copied() {
            Some(last_off) => {
                let info = ifd::peek_ifd_header(&mut *self.io, &self.header, last_off)?;
                Ok(info.next_ifd_ptr_offset)
            }
            None => Ok(self.header_first_dir_ptr_offset()),
        }
    }

    fn write_new_main_dir(&mut self) -> TiffResult<WrittenIfd> {
        let link_ptr = self.ensure_tail_link_ptr()?;
        if self.dir_offsets.len() >= self.max_dir_count {
            return Err(TiffError::Diagnostic(Diagnostic::error(
                "TIFFWriteDirectory",
                "Cannot handle more than %u TIFF directories",
                vec![DiagArg::U32(
                    u32::try_from(self.max_dir_count).unwrap_or(u32::MAX),
                )],
            )));
        }
        let Ok(new_idx) = u32::try_from(self.dir_offsets.len()) else {
            return Err(TiffError::integer_overflow(DIR_MODULE));
        };

        let (owned, preserved) = self.prepare_disk_tags_for_write()?;
        let inputs = Self::build_disk_inputs(&owned, &preserved);

        let target_off = self.ifd_eof_offset()?;
        let written = ifd::write_ifd_with_options(
            &mut *self.io,
            &self.header,
            target_off,
            &inputs,
            0,
            self.current_dir.defer_strile_writing,
            None,
            &mut self.tracker,
        )?;
        ifd::patch_next_ifd_pointer(&mut *self.io, &self.header, link_ptr, written.ifd_offset)?;
        if link_ptr == self.header_first_dir_ptr_offset() {
            self.header.first_dir_offset = written.ifd_offset;
        }
        self.record_discovered_offset(new_idx, written.ifd_offset)?;
        self.dir_kind = DirKind::Main(new_idx);
        self.current_dir_offset = written.ifd_offset;
        self.current_next_dir_offset = 0;
        self.write_offset = self.write_offset.max(written.end_offset);
        self.current_dir.on_disk_entry_capacity = Some(written.entry_count);
        self.current_dir.on_disk_slots = written.entry_slots.clone();
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        self.current_dir.strile_dirty = false;
        self.current_dir.defer_strile_writing = false;
        self.record_deferred_patches(written.ifd_offset, None, &written.deferred_strile_patches);
        let _ = self.io.seek_end()?;
        Ok(written)
    }

    fn rewrite_existing_dir(&mut self) -> TiffResult<WrittenIfd> {
        if !matches!(self.dir_kind, DirKind::Main(_)) {
            return Err(TiffError::InvalidIfd("Error fetching directory link".into()));
        }
        let old_off = self.current_dir_offset;
        let (pos, incoming_ptr) = self.find_incoming_ptr_for_offset(old_off)?;
        // Peek the live on-disk next-IFD link so sibling handles appending overviews
        // in `r+` update mode are never severed by stale cached metadata.
        let on_disk_next =
            ifd::peek_ifd_header(&mut *self.io, &self.header, old_off)?.next_ifd_offset;

        let (owned, preserved) = self.prepare_disk_tags_for_write()?;
        let inputs = Self::build_disk_inputs(&owned, &preserved);

        let eof_off = self.ifd_eof_offset()?;
        let in_place_opts = self
            .current_dir
            .on_disk_entry_capacity
            .map(|cap| ifd::InPlaceWriteOpts {
                ifd_offset: old_off,
                existing_capacity: cap,
                existing_slots: &self.current_dir.on_disk_slots,
                eof_append_offset: eof_off,
            });

        let defer_now = self.current_dir.defer_strile_writing && !self.current_dir.strile_dirty;
        let written = ifd::write_ifd_with_options(
            &mut *self.io,
            &self.header,
            eof_off,
            &inputs,
            on_disk_next,
            defer_now,
            in_place_opts,
            &mut self.tracker,
        )?;

        if written.ifd_offset != old_off {
            ifd::patch_next_ifd_pointer(
                &mut *self.io,
                &self.header,
                incoming_ptr,
                written.ifd_offset,
            )?;
            if incoming_ptr == self.header_first_dir_ptr_offset() {
                self.header.first_dir_offset = written.ifd_offset;
            }
            self.cycle_tracker.remove(old_off);
            self.cycle_tracker
                .record_visit(pos as u32, written.ifd_offset, &*self.diag)?;
            if let Some(slot) = self.dir_offsets.get_mut(pos) {
                *slot = written.ifd_offset;
            }
            if let Some(forced) = self.forced_strile_slots.remove(&old_off) {
                self.forced_strile_slots.insert(written.ifd_offset, forced);
            }
        }

        self.current_dir_offset = written.ifd_offset;
        self.current_next_dir_offset = on_disk_next;
        self.write_offset = self.write_offset.max(written.end_offset);
        self.current_dir.on_disk_entry_capacity = Some(written.entry_count);
        self.current_dir.on_disk_slots = written.entry_slots.clone();
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        self.current_dir.strile_dirty = false;
        self.current_dir.defer_strile_writing = false;
        self.record_deferred_patches(
            written.ifd_offset,
            Some(old_off),
            &written.deferred_strile_patches,
        );
        let _ = self.io.seek_end()?;
        Ok(written)
    }

    fn write_or_rewrite_subifd_child(&mut self, state: &SubIfdWriteState) -> TiffResult<WrittenIfd> {
        let old_off = self.current_dir_offset;
        let (owned, preserved) = self.prepare_disk_tags_for_write()?;
        let inputs = Self::build_disk_inputs(&owned, &preserved);
        let eof_off = self.ifd_eof_offset()?;
        let in_place_opts = if old_off != 0 {
            self.current_dir.on_disk_entry_capacity.map(|cap| ifd::InPlaceWriteOpts {
                ifd_offset: old_off,
                existing_capacity: cap,
                existing_slots: &self.current_dir.on_disk_slots,
                eof_append_offset: eof_off,
            })
        } else {
            None
        };
        let defer_now = if old_off == 0 {
            self.current_dir.defer_strile_writing
        } else {
            self.current_dir.defer_strile_writing && !self.current_dir.strile_dirty
        };
        let next_ifd = if old_off != 0 {
            self.current_next_dir_offset
        } else {
            0
        };
        let written = ifd::write_ifd_with_options(
            &mut *self.io,
            &self.header,
            eof_off,
            &inputs,
            next_ifd,
            defer_now,
            in_place_opts,
            &mut self.tracker,
        )?;
        if old_off == 0 || written.ifd_offset != old_off {
            let elem_size = if self.header.is_big_tiff() { 8_u64 } else { 4_u64 };
            let slot_off = add_64(
                state.array_file_offset,
                u64::from(state.next_index) * elem_size,
                DIR_MODULE,
            )?;
            ifd::patch_next_ifd_pointer(&mut *self.io, &self.header, slot_off, written.ifd_offset)?;
        }
        if old_off != 0 && written.ifd_offset != old_off {
            if let Some(forced) = self.forced_strile_slots.remove(&old_off) {
                self.forced_strile_slots.insert(written.ifd_offset, forced);
            }
        }
        self.current_dir_offset = written.ifd_offset;
        self.current_next_dir_offset = next_ifd;
        self.dir_kind = DirKind::SubIfd;
        self.write_offset = self.write_offset.max(written.end_offset);
        self.current_dir.on_disk_entry_capacity = Some(written.entry_count);
        self.current_dir.on_disk_slots = written.entry_slots.clone();
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        self.current_dir.strile_dirty = false;
        self.current_dir.defer_strile_writing = false;
        self.record_deferred_patches(
            written.ifd_offset,
            (old_off != 0).then_some(old_off),
            &written.deferred_strile_patches,
        );
        let _ = self.io.seek_end()?;
        Ok(written)
    }

    fn run_pre_write_codec_hooks(&mut self) -> TiffResult<()> {
        if (self.encode_dirty || self.current_dir.dirty) && self.codec_hooks.can_encode() {
            let snap_before = self.codec_snapshot();
            let pre_write = self.codec_hooks.pre_write_dir_fields(&snap_before);
            self.apply_codec_dir_fields(pre_write)?;
        }
        if !self.encode_dirty {
            return Ok(());
        }
        if self.codec_hooks.can_encode() {
            let snap_before = self.codec_snapshot();
            let mut snap_after = snap_before.clone();
            self.with_codec_hooks_and_io(|hooks, io_ctx| {
                hooks.fixup_tags_with_io(&mut snap_after, io_ctx)
            })?;
            self.current_dir
                .apply_snapshot_fixups(&snap_before, &snap_after, &mut self.tracker);
        }
        self.codec_hooks.post_encode()?;
        self.encode_dirty = false;
        Ok(())
    }

    fn setup_subifd_state_if_needed(&mut self, written: &WrittenIfd, subifd_count: u16) {
        if let Some(arr_off) = written.subifd_array_offset.filter(|_| subifd_count > 0) {
            self.subifd_parent_patch = Some(SubIfdWriteState {
                total_count: subifd_count,
                next_index: 0,
                array_file_offset: arr_off,
                parent_next_ptr_offset: written.next_ifd_ptr_offset,
            });
        }
    }

    fn is_subifd_child_context(&self) -> bool {
        self.subifd_parent_patch.is_some()
            && (self.current_dir_offset == 0 || self.dir_kind == DirKind::SubIfd)
    }

    /// Writes the active directory to disk (`TIFFWriteDirectory`) and resets the working
    /// directory for the next IFD (or patches parent `SubIFD` slots while in SubIFD mode).
    pub fn write_directory(&mut self) -> TiffResult<()> {
        self.require_writable()?;
        if self.current_dir.is_custom_directory {
            return Err(TiffError::InvalidIfd(
                "Use write_custom_directory() for EXIF/GPS/custom directories".into(),
            ));
        }
        self.run_pre_write_codec_hooks()?;

        if self.is_subifd_child_context() {
            if let Some(mut sub_state) = self.subifd_parent_patch.take() {
                let need_write = self.current_dir_offset == 0
                    || self.current_dir.dirty
                    || self.current_dir.strile_dirty
                    || self.current_dir.non_strile_dirty;
                if need_write {
                    if let Err(e) = self.write_or_rewrite_subifd_child(&sub_state) {
                        self.subifd_parent_patch = Some(sub_state);
                        return Err(e);
                    }
                }
                sub_state.next_index += 1;
                if sub_state.next_index < sub_state.total_count {
                    self.subifd_parent_patch = Some(sub_state);
                }
                return self.create_directory();
            }
        }

        if self.current_dir_offset != 0 {
            if self.current_dir.dirty
                || self.current_dir.strile_dirty
                || self.current_dir.non_strile_dirty
            {
                let subifd_count = self.current_dir.subifd_remaining;
                let written = self.rewrite_existing_dir()?;
                self.setup_subifd_state_if_needed(&written, subifd_count);
            }
            return self.create_directory();
        }

        let subifd_count = self.current_dir.subifd_remaining;
        let written = self.write_new_main_dir()?;
        self.setup_subifd_state_if_needed(&written, subifd_count);
        self.create_directory()
    }

    /// Writes or updates the active directory on disk without clearing or advancing away from it
    /// (`TIFFCheckpointDirectory`).
    pub fn checkpoint_directory(&mut self) -> TiffResult<()> {
        self.require_writable()?;
        if self.current_dir.is_custom_directory {
            return Err(TiffError::InvalidIfd(
                "Cannot checkpoint a custom directory; use write_custom_directory()".into(),
            ));
        }
        self.run_pre_write_codec_hooks()?;
        if self.is_subifd_child_context() {
            if let Some(sub_state) = self.subifd_parent_patch.clone() {
                self.write_or_rewrite_subifd_child(&sub_state)?;
                return Ok(());
            }
        }
        let subifd_count = self.current_dir.subifd_remaining;
        let written = if self.current_dir_offset == 0 {
            self.write_new_main_dir()?
        } else {
            self.rewrite_existing_dir()?
        };
        self.setup_subifd_state_if_needed(&written, subifd_count);
        Ok(())
    }

    /// Rewrites the currently active main-chain directory (`TIFFRewriteDirectory`), overwriting in
    /// place when entry capacity fits or relocating to true EOF when growing, and rejecting
    /// `DirKind::Custom` / `DirKind::SubIfd` cleanly.
    pub fn rewrite_directory(&mut self) -> TiffResult<()> {
        self.require_writable()?;
        if !matches!(self.dir_kind, DirKind::Main(_)) {
            return Err(TiffError::InvalidIfd("Error fetching directory link".into()));
        }
        if self.current_dir_offset == 0 {
            return self.write_directory();
        }
        self.run_pre_write_codec_hooks()?;
        self.rewrite_existing_dir()?;
        Ok(())
    }

    /// Rewrites a single existing tag on disk (`_TIFFRewriteField`):
    /// validates `val` before modifying disk, scans ONLY the raw IFD entry table, preserves
    /// existing strile types when values fit, and overwrites out-of-line payloads in place when
    /// byte length `<=` existing payload length and type matches (otherwise appending at true EOF).
    pub fn rewrite_field(&mut self, tag: u32, val: TagValue) -> TiffResult<()> {
        self.require_writable()?;
        if self.current_dir_offset == 0 {
            return Err(TiffError::InvalidIfd(
                "Attempt to reset field on directory not already on disk".into(),
            ));
        }
        let tag16 = u16::try_from(tag).map_err(|_| TiffError::InvalidTagValue {
            tag,
            message: "Cannot rewrite pseudo-tag on disk".into(),
        })?;
        if tag == TIFFTAG_SUBIFD && self.subifd_parent_patch.is_some() {
            return Err(TiffError::Unsupported(
                "TIFFSetField: Sorry, cannot nest SubIFDs".into(),
            ));
        }

        // Validate against active registry BEFORE touching disk!
        let desc = self
            .active_registry()
            .field_with_tag(tag)
            .cloned()
            .ok_or_else(|| unknown_tag_error(self.identity.diagnostic_name(), tag))?;
        self.current_dir.validate_field_candidate(tag, &val, &desc)?;

        let Some(raw_entry) = ifd::find_raw_ifd_entry(
            &mut *self.io,
            &self.header,
            self.current_dir_offset,
            tag16,
            &mut self.tracker,
        )?
        else {
            return Err(TiffError::InvalidIfd(format!(
                "Could not find tag {tag} in IFD"
            )));
        };

        let is_big = self.header.is_big_tiff();
        let entry_offset = raw_entry.inline_slot_offset - if is_big { 12 } else { 8 };
        let inline_limit = if is_big { 8 } else { 4 };

        let val_for_disk = coerce_tag_for_registry(self.active_registry(), tag, val.clone());

        // Preserve existing strile type when values fit in the existing element width.
        let disk_val = match (
            is_strile_tag(tag16),
            raw_entry.field_type,
            tag_value_to_u64_vec(&val_for_disk),
        ) {
            (true, TiffDataType::Short, Some(vals))
                if vals.iter().all(|&v| v <= u64::from(u16::MAX)) =>
            {
                Cow::Owned(TagValue::Short(vals.into_iter().map(|v| v as u16).collect()))
            }
            (true, TiffDataType::Long, Some(vals))
                if vals.iter().all(|&v| v <= u64::from(u32::MAX)) =>
            {
                Cow::Owned(TagValue::Long(vals.into_iter().map(|v| v as u32).collect()))
            }
            (true, TiffDataType::Long8, Some(vals)) if is_big => {
                Cow::Owned(TagValue::Long8(vals))
            }
            _ => ifd::normalize_value_for_disk(tag16, &val_for_disk, is_big)?,
        };

        let encoded =
            disk_val.encode_bytes(self.header.endian.is_big_endian(), &mut self.tracker)?;
        let encoded_len = encoded.len();
        let dt = disk_val.data_type();
        let count = disk_val.len() as u64;

        let new_slot = if encoded_len <= inline_limit {
            let res = ifd::patch_ifd_entry_in_place(
                &mut *self.io,
                &self.header,
                entry_offset,
                dt,
                count,
                &encoded,
            );
            self.tracker.free_vec_bytes(encoded);
            res?;
            OnDiskSlot {
                entry_offset,
                data_offset: 0,
                byte_len: encoded_len as u64,
                data_type: dt,
                is_inline: true,
            }
        } else if !raw_entry.is_inline
            && dt == raw_entry.field_type
            && (encoded_len as u64) <= raw_entry.byte_len
        {
            let io_res = (|| -> TiffResult<()> {
                let data_end = add_64(
                    raw_entry.data_offset,
                    encoded_len as u64,
                    "_TIFFRewriteField",
                )?;
                ifd::check_classic_end(data_end, is_big, "_TIFFRewriteField")?;
                self.io.write_all_at(raw_entry.data_offset, &encoded)
            })();
            self.tracker.free_vec_bytes(encoded);
            io_res?;

            let off_buf = ifd::encode_offset(
                raw_entry.data_offset,
                is_big,
                self.header.endian,
                "_TIFFRewriteField",
            )?;
            ifd::patch_ifd_entry_in_place(
                &mut *self.io,
                &self.header,
                entry_offset,
                dt,
                count,
                &off_buf[..inline_limit],
            )?;
            OnDiskSlot {
                entry_offset,
                data_offset: raw_entry.data_offset,
                byte_len: encoded_len as u64,
                data_type: dt,
                is_inline: false,
            }
        } else {
            let off_res = (|| -> TiffResult<(u64, u64)> {
                let data_off = self.ifd_eof_offset()?;
                let raw_end = add_64(data_off, encoded_len as u64, "_TIFFRewriteField")?;
                ifd::check_classic_end(raw_end, is_big, "_TIFFRewriteField")?;
                Ok((data_off, raw_end))
            })();
            let (data_off, _) = match off_res {
                Ok(v) => v,
                Err(e) => {
                    self.tracker.free_vec_bytes(encoded);
                    return Err(e);
                }
            };
            let padded_end = ifd::write_even_padded_payload(
                &mut *self.io,
                data_off,
                encoded,
                &mut self.tracker,
                "_TIFFRewriteField",
            )?;
            ifd::check_classic_end(padded_end, is_big, "_TIFFRewriteField")?;
            self.write_offset = self.write_offset.max(padded_end);

            let off_buf =
                ifd::encode_offset(data_off, is_big, self.header.endian, "_TIFFRewriteField")?;
            ifd::patch_ifd_entry_in_place(
                &mut *self.io,
                &self.header,
                entry_offset,
                dt,
                count,
                &off_buf[..inline_limit],
            )?;
            OnDiskSlot {
                entry_offset,
                data_offset: data_off,
                byte_len: encoded_len as u64,
                data_type: dt,
                is_inline: false,
            }
        };

        self.current_dir.on_disk_slots.insert(tag16, new_slot);
        self.current_dir.commit_validated_field(
            tag,
            val,
            desc.field_bit == FIELD_CUSTOM,
            &mut self.tracker,
        )?;
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        self.current_dir.strile_dirty = false;
        let _ = self.io.seek_end()?;
        Ok(())
    }

    /// Unlinks the 1-based directory `dirnum` from the main IFD chain (`TIFFUnlinkDirectory`),
    /// returning an error for `0` or out-of-range indices.
    pub fn unlink_directory(&mut self, dirnum: u32) -> TiffResult<()> {
        self.require_writable()?;
        if dirnum == 0 {
            return Err(TiffError::invalid_argument(
                "TIFFUnlinkDirectory",
                "For TIFFUnlinkDirectory() first directory starts with number 1 and not 0",
            ));
        }

        let target_idx = dirnum - 1;
        self.walk_to_dir_index(Some(target_idx), false)?;
        let Some(&target_off) = self.dir_offsets.get(target_idx as usize) else {
            return Err(TiffError::InvalidIfd(format!(
                "TIFFUnlinkDirectory: directory {dirnum} does not exist"
            )));
        };

        let info = ifd::peek_ifd_header(&mut *self.io, &self.header, target_off)?;
        let (_, prev_ptr) = self.find_incoming_ptr_for_offset(target_off)?;
        ifd::patch_next_ifd_pointer(&mut *self.io, &self.header, prev_ptr, info.next_ifd_offset)?;
        if target_idx == 0 {
            self.header.first_dir_offset = info.next_ifd_offset;
        }
        let _ = self.io.seek_end()?;

        self.deferred_patches_by_dir.remove(&target_off);
        self.forced_strile_slots.remove(&target_off);
        self.rebuild_flat_deferred_patches();
        self.dir_offsets.clear();
        self.cycle_tracker.clear();
        self.sub_cycle_tracker.clear();
        self.dir_kind = DirKind::Main(TIFF_NON_EXISTENT_DIR_NUMBER);
        self.force_absolute_dir_lookup = false;
        self.create_directory()?;
        Ok(())
    }

    /// Overrides the next strile/data write cursor offset (`TIFFSetWriteOffset`).
    pub fn set_write_offset(&mut self, offset: u64) {
        self.write_offset = offset;
    }

    /// Flushes any dirty directory metadata and underlying I/O buffers (`TIFFFlush`), returning
    /// `true` when directory metadata or strile arrays were written or forced onto disk.
    pub fn flush_with_status(&mut self) -> TiffResult<bool> {
        if !self.identity.mode.access.allows_write() {
            return Ok(false);
        }
        let mut wrote_or_forced = false;
        if !self.current_dir.is_custom_directory {
            let (off_tag, cnt_tag) = self.strile_tag_pair();
            if self.current_dir_offset != 0
                && matches!(self.dir_kind, DirKind::Main(_))
                && self.current_dir.strile_dirty
                && !self.current_dir.non_strile_dirty
                && (self.deferred_patches_by_dir.contains_key(&self.current_dir_offset)
                    || self.forced_strile_slots.contains_key(&self.current_dir_offset)
                    || (self.current_dir.on_disk_slots.contains_key(&off_tag)
                        && self.current_dir.on_disk_slots.contains_key(&cnt_tag)))
            {
                self.force_strile_array_writing()?;
                wrote_or_forced = true;
            } else if self.current_dir.dirty
                || self.current_dir.strile_dirty
                || self.current_dir.non_strile_dirty
            {
                self.write_directory()?;
                wrote_or_forced = true;
            }
        }
        self.io.flush()?;
        let _ = self.io.seek_end()?;
        Ok(wrote_or_forced)
    }

    /// Flushes any dirty directory metadata and underlying I/O buffers (`TIFFFlush`).
    pub fn flush(&mut self) -> TiffResult<()> {
        self.flush_with_status().map(|_| ())
    }

    fn load_all_striles(&mut self) -> TiffResult<()> {
        load_lazy_strile_if_needed(
            &mut self.current_dir.strip_offsets,
            &mut self.current_dir.strip_offsets_tracked,
            &self.current_dir.strile_offsets_loc,
            &mut *self.io,
            self.header.endian,
            &mut self.tracker,
        )?;
        load_lazy_strile_if_needed(
            &mut self.current_dir.strip_byte_counts,
            &mut self.current_dir.strip_byte_counts_tracked,
            &self.current_dir.strile_bytecounts_loc,
            &mut *self.io,
            self.header.endian,
            &mut self.tracker,
        )
    }

    fn rewrite_dirty_strile_fields(&mut self) -> TiffResult<()> {
        self.load_all_striles()?;
        let (off_tag16, cnt_tag16) = self.strile_tag_pair();
        let (off_tag, cnt_tag) = (u32::from(off_tag16), u32::from(cnt_tag16));
        let Some(off_val) = self.get_field(off_tag).map(Cow::into_owned) else {
            return Err(TiffError::InvalidIfd(
                "Could not locate strile offsets field for flush".into(),
            ));
        };
        let Some(cnt_val) = self.get_field(cnt_tag).map(Cow::into_owned) else {
            return Err(TiffError::InvalidIfd(
                "Could not locate strile byte counts field for flush".into(),
            ));
        };
        self.rewrite_field(off_tag, off_val)?;
        if let Err(err) = self.rewrite_field(cnt_tag, cnt_val) {
            self.current_dir.dirty = true;
            self.current_dir.strile_dirty = true;
            return Err(err);
        }
        Ok(())
    }

    /// Enables deferred strile array placeholder writing for the current directory
    /// (`TIFFDeferStrileArrayWriting`).
    pub fn defer_strile_array_writing(&mut self) -> TiffResult<()> {
        self.require_writable()?;
        if self.current_dir_offset != 0 {
            return Err(TiffError::Diagnostic(Diagnostic::error(
                "TIFFDeferStrileArrayWriting",
                "Directory has already been written",
                Vec::new(),
            )));
        }
        self.current_dir.defer_strile_writing = true;
        Ok(())
    }

    /// Writes and patches deferred strile arrays for the current directory
    /// (`TIFFForceStrileArrayWriting`), sizing zero-placeholders from image geometry when striles
    /// were not explicitly set, supporting repeated in-place updates after writing data, and
    /// clearing `defer_strile_writing`.
    pub fn force_strile_array_writing(&mut self) -> TiffResult<()> {
        self.require_writable()?;
        if self.current_dir_offset == 0 {
            return Err(TiffError::InvalidIfd(
                "Directory has not yet been written".into(),
            ));
        }
        if self.current_dir.non_strile_dirty {
            return Err(TiffError::InvalidIfd(
                "Directory has changes other than the strile arrays. TIFFRewriteDirectory() should be called instead".into(),
            ));
        }

        let (patches, has_pending_defer) =
            if let Some(pending) = self.deferred_patches_by_dir.get(&self.current_dir_offset) {
                (pending.clone(), true)
            } else if let Some(slot_map) = self
                .forced_strile_slots
                .get(&self.current_dir_offset)
                .filter(|_| self.current_dir.strile_dirty)
            {
                let (off_tag, cnt_tag) = self.strile_tag_pair();
                let mut out = Vec::new();
                for tag in [off_tag, cnt_tag] {
                    if let Some(slot) = slot_map.get(&tag) {
                        let Some(entry) = ifd::find_raw_ifd_entry(
                            &mut *self.io,
                            &self.header,
                            self.current_dir_offset,
                            tag,
                            &mut self.tracker,
                        )?
                        else {
                            return Err(TiffError::InvalidIfd(
                                "Could not locate strile IFD entry".into(),
                            ));
                        };
                        let is_big = self.header.is_big_tiff();
                        let entry_offset = entry.inline_slot_offset - if is_big { 12 } else { 8 };
                        out.push(DeferredStrilePatch {
                            tag,
                            entry_offset,
                            data_type: slot.data_type,
                            count: entry.count,
                        });
                    }
                }
                (out, false)
            } else if self.current_dir.strile_dirty {
                return self.rewrite_dirty_strile_fields();
            } else {
                return Err(TiffError::InvalidIfd(
                    "Function not called together with TIFFDeferStrileArrayWriting()".into(),
                ));
            };

        let geometry_nstriles = geometry_n_striles(&self.current_dir);

        let dir_off = self.current_dir_offset;
        let mut slots = self
            .forced_strile_slots
            .remove(&dir_off)
            .unwrap_or_default();

        for patch in &patches {
            let append_at = self.ifd_eof_offset()?;
            let is_offset = is_strile_offset_tag(patch.tag);
            let existing = if is_offset {
                self.current_dir.strip_offsets.as_deref()
            } else {
                self.current_dir.strip_byte_counts.as_deref()
            };
            let mut fallback_buf: Option<(Vec<u64>, usize)> = None;
            let vals: &[u64] = match existing {
                Some(v) => v,
                None => {
                    let target_count = if patch.count > 0 {
                        patch.count
                    } else {
                        u64::from(geometry_nstriles)
                    };
                    let n_usize = cast_u64_to_ssize(target_count, DIR_MODULE)? as usize;
                    let mut v = Vec::new();
                    let tracked =
                        self.tracker
                            .try_reserve_vec(&mut v, n_usize, DIR_MODULE)?;
                    v.resize(n_usize, 0);
                    fallback_buf.insert((v, tracked)).0.as_slice()
                }
            };

            let slot = slots.entry(patch.tag).or_insert(StrileDiskSlot {
                data_offset: None,
                byte_len: 0,
                data_type: patch.data_type,
                is_placeholder: true,
            });
            let patch_res = ifd::patch_strile_array_with_slot(
                &mut *self.io,
                &self.header,
                patch,
                vals,
                append_at,
                Some(slot),
                &mut self.tracker,
            );
            let new_end = match patch_res {
                Ok(e) => e,
                Err(e) => {
                    if let Some((_, tracked)) = fallback_buf {
                        self.tracker.record_free(tracked);
                    }
                    self.forced_strile_slots.insert(dir_off, slots);
                    return Err(e);
                }
            };
            if let Some((fb_vec, fb_tracked)) = fallback_buf {
                if is_offset {
                    self.tracker
                        .record_free(self.current_dir.strip_offsets_tracked);
                    self.current_dir.strip_offsets = Some(fb_vec);
                    self.current_dir.strip_offsets_tracked = fb_tracked;
                } else {
                    self.tracker
                        .record_free(self.current_dir.strip_byte_counts_tracked);
                    self.current_dir.strip_byte_counts = Some(fb_vec);
                    self.current_dir.strip_byte_counts_tracked = fb_tracked;
                }
            }
            self.write_offset = self.write_offset.max(new_end);
        }

        if has_pending_defer {
            // Keep slots for a potential second in-place force after writing tile/strip data.
            self.forced_strile_slots.insert(dir_off, slots);
            self.deferred_patches_by_dir.remove(&dir_off);
            self.rebuild_flat_deferred_patches();
        } else {
            // Second force completed after strile updates; clear forced slots so a third force
            // without further defer/updates matches upstream LibTIFF.
            self.forced_strile_slots.remove(&dir_off);
        }

        self.current_dir.defer_strile_writing = false;
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        self.current_dir.strile_dirty = false;
        let _ = self.io.seek_end()?;
        Ok(())
    }

    fn lookup_strile_value_with_err(&mut self, strile: u32, is_offset: bool) -> TiffResult<u64> {
        let is_deferred_placeholder = if is_offset {
            self.current_dir.strip_offsets.is_none()
                && self
                    .current_dir
                    .strile_offsets_loc
                    .as_ref()
                    .is_some_and(|l| l.data_type == TiffDataType::Notype && l.count == 0)
        } else {
            self.current_dir.strip_byte_counts.is_none()
                && self
                    .current_dir
                    .strile_bytecounts_loc
                    .as_ref()
                    .is_some_and(|l| l.data_type == TiffDataType::Notype && l.count == 0)
        };
        if is_deferred_placeholder && strile < geometry_n_striles(&self.current_dir) {
            return Ok(0);
        }
        let (cache, tracked_ref, loc, label) = if is_offset {
            (
                &mut self.current_dir.strip_offsets,
                &mut self.current_dir.strip_offsets_tracked,
                self.current_dir.strile_offsets_loc.as_ref(),
                "StripOffsets/TileOffsets",
            )
        } else {
            (
                &mut self.current_dir.strip_byte_counts,
                &mut self.current_dir.strip_byte_counts_tracked,
                self.current_dir.strile_bytecounts_loc.as_ref(),
                "StripByteCounts/TileByteCounts",
            )
        };
        let before = self.tracker.current_cumulated();
        let res = ifd::lookup_strile_slot(
            strile,
            cache,
            loc,
            self.identity.mode.lazy_strile_load,
            &mut *self.io,
            self.header.endian,
            &mut self.tracker,
            label,
        );
        *tracked_ref += self.tracker.current_cumulated().saturating_sub(before);
        res
    }

    /// Looks up strile offset `strile` (`TIFFGetStrileOffset`), returning `0` on error.
    pub fn get_strile_offset(&mut self, strile: u32) -> u64 {
        self.get_strile_offset_with_err(strile).unwrap_or(0)
    }

    /// Looks up strile offset `strile` (`TIFFGetStrileOffsetWithErr`), supporting cached vectors,
    /// `'D'` deferred loading, and `'O'` O(1) single-element reads.
    pub fn get_strile_offset_with_err(&mut self, strile: u32) -> TiffResult<u64> {
        self.lookup_strile_value_with_err(strile, true)
    }

    /// Looks up strile byte count `strile` (`TIFFGetStrileByteCount`), returning `0` on error.
    pub fn get_strile_byte_count(&mut self, strile: u32) -> u64 {
        self.get_strile_byte_count_with_err(strile).unwrap_or(0)
    }

    /// Looks up strile byte count `strile` (`TIFFGetStrileByteCountWithErr`), supporting cached
    /// vectors, `'D'` deferred loading, and `'O'` O(1) single-element reads.
    pub fn get_strile_byte_count_with_err(&mut self, strile: u32) -> TiffResult<u64> {
        self.lookup_strile_value_with_err(strile, false)
    }

    /// Reads exact raw bytes starting at `offset` into `buf` (hook for `tiff-codecs`).
    pub fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<()> {
        self.io.read_exact_at(offset, buf)
    }

    /// Writes `data` at `offset` (enforcing write permission and Classic 4 GiB cap).
    pub fn write_raw_at(&mut self, offset: u64, data: &[u8]) -> TiffResult<()> {
        self.require_writable()?;
        let is_big = self.header.is_big_tiff();
        ifd::check_classic_offset(offset, is_big, DIR_MODULE)?;
        let end = add_64(offset, data.len() as u64, DIR_MODULE)?;
        ifd::check_classic_end(end, is_big, DIR_MODULE)?;
        self.io.write_all_at(offset, data)?;
        self.write_offset = self.write_offset.max(end);
        Ok(())
    }

    /// Appends strile/pixel `data` at the end of the file (respecting explicit `write_offset`
    /// set via `set_write_offset`), returning the starting write byte offset.
    pub fn append_data(&mut self, data: &[u8]) -> TiffResult<u64> {
        self.require_writable()?;
        let eof = self.io.seek_end()?;
        let offset = eof
            .max(self.write_offset)
            .max(self.header.header_byte_size());
        self.write_raw_at(offset, data)?;
        Ok(offset)
    }

    fn load_and_grow_striles(&mut self, target_len: usize) -> TiffResult<(bool, bool)> {
        self.load_all_striles()?;

        let offs_grown = self
            .current_dir
            .strip_offsets
            .as_ref()
            .is_none_or(|v| v.len() < target_len);
        let cnts_grown = self
            .current_dir
            .strip_byte_counts
            .as_ref()
            .is_none_or(|v| v.len() < target_len);

        let _ = ensure_strile_capacity(
            &mut self.current_dir.strip_offsets,
            &mut self.current_dir.strip_offsets_tracked,
            &mut self.current_dir.strile_offsets_loc,
            target_len,
            &mut self.tracker,
        )?;
        let _ = ensure_strile_capacity(
            &mut self.current_dir.strip_byte_counts,
            &mut self.current_dir.strip_byte_counts_tracked,
            &mut self.current_dir.strile_bytecounts_loc,
            target_len,
            &mut self.tracker,
        )?;
        Ok((offs_grown, cnts_grown))
    }

    /// Ensures strip or tile offset and byte-count arrays are loaded and at least `n_striles`
    /// entries long, zero-extending and marking strile arrays dirty if grown.
    pub fn ensure_strile_count(&mut self, n_striles: usize) -> TiffResult<()> {
        self.require_writable()?;
        let (offs_grown, cnts_grown) = self.load_and_grow_striles(n_striles)?;
        if offs_grown || cnts_grown {
            self.current_dir.is_strip_chopped = false;
            self.current_dir.dirty = true;
            self.current_dir.strile_dirty = true;
        }
        Ok(())
    }

    /// Updates strip or tile `index` `(offset, byte_count)` in O(1), loading any existing lazy
    /// strile arrays first (propagating load errors rather than zeroing) or initializing/growing
    /// tracked vectors to `n_striles.max(index + 1)` via [`AllocTracker::try_reserve_vec`].
    pub fn set_strile(
        &mut self,
        index: usize,
        offset: u64,
        byte_count: u64,
        n_striles: usize,
    ) -> TiffResult<()> {
        let Some(min_len) = index.checked_add(1) else {
            return Err(TiffError::integer_overflow(DIR_MODULE));
        };
        let target_len = n_striles.max(min_len);
        self.load_and_grow_striles(target_len)?;

        if let Some(offs) = self.current_dir.strip_offsets.as_mut() {
            offs[index] = offset;
        }
        if let Some(cnts) = self.current_dir.strip_byte_counts.as_mut() {
            cnts[index] = byte_count;
        }
        self.current_dir.is_strip_chopped = false;
        self.current_dir.dirty = true;
        self.current_dir.strile_dirty = true;
        Ok(())
    }

    /// Writes strile payload `data` (`TIFFAppendToStrip`), overwriting in place at `prev_offset`
    /// when `prev_offset != 0 && (data.len() as u64) <= prev_byte_count` or appending at EOF
    /// otherwise, enforcing write access and Classic 4 GiB offset bounds.
    pub fn write_strile_data(
        &mut self,
        prev_offset: u64,
        prev_byte_count: u64,
        data: &[u8],
    ) -> TiffResult<u64> {
        self.require_writable()?;
        if prev_offset != 0 && (data.len() as u64) <= prev_byte_count {
            self.write_raw_at(prev_offset, data)?;
            return Ok(prev_offset);
        }
        self.append_data(data)
    }

    /// Releases tracked tag/strile allocations and all cached fields in the current directory
    /// (`TIFFFreeDirectory`), leaving codec state and registered field descriptors intact.
    pub fn free_directory(&mut self) {
        self.current_dir.clear_tracked(&mut self.tracker);
        self.encode_dirty = false;
    }

    /// Initializes zeroed strip/tile offset and byte-count arrays from current directory geometry
    /// when unset (`TIFFSetupStrips`).
    pub fn setup_strips(&mut self) -> TiffResult<()> {
        let geom = self.geometry()?;
        let is_tiled = self.is_tiled();
        let is_unspecified = geom.length == 0
            && is_tiled
            && (self.current_dir.tags.contains_key(&TIFFTAG_TILEWIDTH)
                || self.current_dir.tags.contains_key(&TIFFTAG_TILELENGTH));
        let n_striles_u32 = if is_unspecified {
            u32::from(geom.samples_per_pixel)
        } else if is_tiled {
            geom.number_of_tiles()?
        } else {
            geom.number_of_strips()?
        };

        let elem_bytes = if self.header.is_big_tiff() { 8_u32 } else { 4_u32 };
        if n_striles_u32 >= 0x8000_0000_u32 / elem_bytes {
            return Err(TiffError::InvalidArgument {
                module: Cow::Borrowed("TIFFSetupStrips"),
                fmt: "Too large Strip/Tile Offsets/ByteCounts arrays",
            });
        }
        // Bounded below 0x2000_0000 so it always fits `usize`.
        let n_striles = n_striles_u32 as usize;

        self.load_all_striles()?;

        let mut initialized = false;
        if self.current_dir.strip_offsets.is_none() {
            let _ = ensure_strile_capacity(
                &mut self.current_dir.strip_offsets,
                &mut self.current_dir.strip_offsets_tracked,
                &mut self.current_dir.strile_offsets_loc,
                n_striles,
                &mut self.tracker,
            )?;
            initialized = true;
        }
        if self.current_dir.strip_byte_counts.is_none() {
            let _ = ensure_strile_capacity(
                &mut self.current_dir.strip_byte_counts,
                &mut self.current_dir.strip_byte_counts_tracked,
                &mut self.current_dir.strile_bytecounts_loc,
                n_striles,
                &mut self.tracker,
            )?;
            initialized = true;
        }
        if initialized {
            self.current_dir.dirty = true;
            self.current_dir.strile_dirty = true;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn current_dir_mut_for_test(&mut self) -> &mut TiffDirectory {
        &mut self.current_dir
    }

    /// Returns the total byte length of the backing stream.
    pub fn io_size(&mut self) -> TiffResult<u64> {
        self.io.size()
    }
}

fn load_lazy_strile_if_needed(
    cache: &mut Option<Vec<u64>>,
    tracked: &mut usize,
    loc: &Option<StrileArrayLocation>,
    io: &mut dyn TiffIo,
    endian: Endian,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    if cache.is_none() {
        if let Some(array_loc) = loc.as_ref() {
            let is_deferred_placeholder =
                array_loc.data_type == TiffDataType::Notype && array_loc.count == 0;
            if !is_deferred_placeholder {
                let before = tracker.current_cumulated();
                let loaded = array_loc.load_all(io, endian, tracker)?;
                *tracked += tracker.current_cumulated().saturating_sub(before);
                *cache = Some(loaded);
            }
        }
    }
    Ok(())
}

fn ensure_strile_capacity<'a>(
    cache: &'a mut Option<Vec<u64>>,
    tracked: &mut usize,
    loc: &mut Option<StrileArrayLocation>,
    target_len: usize,
    tracker: &mut AllocTracker,
) -> TiffResult<&'a mut Vec<u64>> {
    let vec = cache.get_or_insert_with(Vec::new);
    if vec.len() < target_len {
        let additional = target_len - vec.len();
        let delta = tracker.try_reserve_vec(vec, additional, DIR_MODULE)?;
        *tracked += delta;
        vec.resize(target_len, 0);
    }
    *loc = None;
    Ok(vec)
}

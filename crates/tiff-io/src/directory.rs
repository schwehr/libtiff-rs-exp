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
//! directory support, and deferred/forced COG strile array management.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io;
use std::sync::Arc;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::math::add_64;
use tiff_core::tags::{
    TiffDataType, COMPRESSION_NONE, FILLORDER_MSB2LSB, INKSET_CMYK, ORIENTATION_TOPLEFT,
    PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG, PREDICTOR_NONE, RESUNIT_INCH,
    SAMPLEFORMAT_UINT, THRESHHOLD_BILEVEL, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION,
    TIFFTAG_DOTRANGE, TIFFTAG_EXTRASAMPLES, TIFFTAG_FILLORDER, TIFFTAG_IMAGEDEPTH,
    TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH, TIFFTAG_INKSET, TIFFTAG_JPEGTABLES,
    TIFFTAG_MAXSAMPLEVALUE, TIFFTAG_MINSAMPLEVALUE, TIFFTAG_NUMBEROFINKS, TIFFTAG_ORIENTATION,
    TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR, TIFFTAG_REFERENCEBLACKWHITE,
    TIFFTAG_RESOLUTIONUNIT, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL,
    TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS, TIFFTAG_SUBFILETYPE, TIFFTAG_SUBIFD,
    TIFFTAG_THRESHHOLDING, TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEDEPTH, TIFFTAG_TILELENGTH,
    TIFFTAG_TILEOFFSETS, TIFFTAG_TILEWIDTH, TIFFTAG_YCBCRCOEFFICIENTS, TIFFTAG_YCBCRPOSITIONING,
    TIFFTAG_YCBCRSUBSAMPLING, YCBCRPOSITION_CENTERED,
};

use crate::codec_hooks::{
    CodecDirSnapshot, CodecFactory, CodecFieldVal, CodecHooks, NoopCodecHooks,
};
use crate::field::{
    self, FieldCount, FieldDescriptor, FieldInfo, FieldRegistry, SetGetFieldType, FIELD_CUSTOM,
};
use crate::geometry::{ChoppedStripLayout, ImageGeometry};
use crate::header::{Endian, TiffHeader};
use crate::ifd::{
    self, is_strile_offset_tag, is_strile_tag, tag_value_to_u64_vec, CycleTracker,
    DeferredStrilePatch, ParsedIfd, StrileArrayLocation, WrittenIfd, CLASSIC_MAX_OFFSET,
    TIFF_MAX_DIR_COUNT,
};
use crate::stream::{DiagnosticHandler, NoopDiagnosticHandler, OpenMode, TiffIo};
use crate::tag_value::TagValue;

#[cfg(test)]
#[path = "directory_tests.rs"]
mod directory_tests;

/// Sentinel directory index indicating no directory is currently active (`(tdir_t)-1`).
pub const TIFF_NON_EXISTENT_DIR_NUMBER: u32 = u32::MAX;

const DIR_MODULE: &str = "TiffDirectory";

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
    /// Child SubIFD offsets recorded so far.
    pub offsets: Vec<u64>,
}

/// In-memory representation of a single TIFF/EXIF/GPS/custom IFD and its decoded tag state.
#[derive(Debug, Clone, PartialEq)]
pub struct TiffDirectory {
    /// Standard (`<= 65535`) and pseudo (`>= 65536`) tag values currently held in this directory.
    pub tags: BTreeMap<u32, TagValue>,
    /// Ordered list of `FIELD_CUSTOM` tags present (`TIFFGetTagListCount` / `TIFFGetTagListEntry`).
    pub custom_tags: Vec<u32>,
    /// `true` if any tag has been modified relative to disk.
    pub dirty: bool,
    /// `true` if a non-strile tag has been modified after the directory was written or loaded.
    pub non_strile_dirty: bool,
    /// Default `FillOrder` inherited from open mode (`'B'` vs `'L'`).
    pub default_fill_order: u16,
    /// Number of SubIFD slots declared via `TIFFTAG_SUBIFD` on this directory.
    pub subifd_remaining: u16,
    /// Child SubIFD offsets written for this directory.
    pub subifd_offsets_written: Vec<u64>,
    /// Cached strip/tile byte offsets (when eagerly loaded, set, or `'D'`-materialized).
    pub strip_offsets: Option<Vec<u64>>,
    /// Cached strip/tile byte counts (when eagerly loaded, set, or `'D'`-materialized).
    pub strip_byte_counts: Option<Vec<u64>>,
    /// On-disk location descriptor for `StripOffsets`/`TileOffsets`.
    pub strile_offsets_loc: Option<StrileArrayLocation>,
    /// On-disk location descriptor for `StripByteCounts`/`TileByteCounts`.
    pub strile_bytecounts_loc: Option<StrileArrayLocation>,
    /// `true` when single/huge uncompressed strips were virtually chopped on read.
    pub is_strip_chopped: bool,
    /// `true` if tile dimensions (`TileWidth` or `TileLength`) are configured.
    pub is_tiled: bool,
    /// `true` if the backing stream uses BigTIFF 64-bit offsets.
    pub is_big_tiff: bool,
    /// `true` if this directory represents an EXIF, GPS, or user custom directory.
    pub is_custom_directory: bool,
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
        let mut tags = BTreeMap::new();
        tags.insert(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE]));
        Self {
            tags,
            custom_tags: Vec::new(),
            dirty: false,
            non_strile_dirty: false,
            default_fill_order: fill_order,
            subifd_remaining: 0,
            subifd_offsets_written: Vec::new(),
            strip_offsets: None,
            strip_byte_counts: None,
            strile_offsets_loc: None,
            strile_bytecounts_loc: None,
            is_strip_chopped: false,
            is_tiled: false,
            is_big_tiff,
            is_custom_directory: false,
        }
    }

    /// Creates an empty custom (EXIF, GPS, or user-defined) directory without image defaults.
    pub fn new_custom(is_big_tiff: bool) -> Self {
        Self {
            tags: BTreeMap::new(),
            custom_tags: Vec::new(),
            dirty: false,
            non_strile_dirty: false,
            default_fill_order: FILLORDER_MSB2LSB,
            subifd_remaining: 0,
            subifd_offsets_written: Vec::new(),
            strip_offsets: None,
            strip_byte_counts: None,
            strile_offsets_loc: None,
            strile_bytecounts_loc: None,
            is_strip_chopped: false,
            is_tiled: false,
            is_big_tiff,
            is_custom_directory: true,
        }
    }

    /// Constructs a [`TiffDirectory`] from a [`ParsedIfd`] and [`FieldRegistry`].
    pub fn from_parsed(
        parsed: ParsedIfd,
        registry: &FieldRegistry,
        fill_order: u16,
        is_big_tiff: bool,
        is_custom_directory: bool,
    ) -> Self {
        let mut tags = BTreeMap::new();
        let mut custom_tags = Vec::new();
        for (tag16, val) in parsed.values {
            let tag = u32::from(tag16);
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
        Self {
            tags,
            custom_tags,
            dirty: false,
            non_strile_dirty: false,
            default_fill_order: fill_order,
            subifd_remaining: 0,
            subifd_offsets_written: Vec::new(),
            strip_offsets: parsed.cached_strile_offsets,
            strip_byte_counts: parsed.cached_strile_bytecounts,
            strile_offsets_loc: parsed.strile_offsets_loc,
            strile_bytecounts_loc: parsed.strile_bytecounts_loc,
            is_strip_chopped: false,
            is_tiled,
            is_big_tiff,
            is_custom_directory,
        }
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
        _registry: &FieldRegistry,
    ) -> Option<Cow<'_, TagValue>> {
        if let Some(v) = self.tags.get(&tag) {
            return Some(Cow::Borrowed(v));
        }
        self.default_tag_value(tag).map(Cow::Owned)
    }

    fn first_u16(&self, tag: u32, default: u16) -> u16 {
        self.tags
            .get(&tag)
            .and_then(|v| v.as_u16().or_else(|| v.as_u16_slice()?.first().copied()))
            .unwrap_or(default)
    }

    fn default_tag_value(&self, tag: u32) -> Option<TagValue> {
        let bps = self.first_u16(TIFFTAG_BITSPERSAMPLE, 1);
        let max_sample = if bps >= 16 {
            u16::MAX
        } else {
            ((1_u32 << bps) - 1) as u16
        };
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
            TIFFTAG_MAXSAMPLEVALUE => Some(TagValue::Short(vec![max_sample])),
            TIFFTAG_PLANARCONFIG => Some(TagValue::Short(vec![PLANARCONFIG_CONTIG])),
            TIFFTAG_RESOLUTIONUNIT => Some(TagValue::Short(vec![RESUNIT_INCH])),
            TIFFTAG_PREDICTOR => Some(TagValue::Short(vec![PREDICTOR_NONE])),
            TIFFTAG_INKSET => Some(TagValue::Short(vec![INKSET_CMYK])),
            TIFFTAG_NUMBEROFINKS => Some(TagValue::Short(vec![4])),
            TIFFTAG_DOTRANGE => Some(TagValue::Short(vec![0, max_sample])),
            TIFFTAG_SAMPLEFORMAT => Some(TagValue::Short(vec![SAMPLEFORMAT_UINT])),
            TIFFTAG_YCBCRCOEFFICIENTS => Some(TagValue::Rational(vec![
                (299, 1000),
                (587, 1000),
                (114, 1000),
            ])),
            TIFFTAG_YCBCRSUBSAMPLING => Some(TagValue::Short(vec![2, 2])),
            TIFFTAG_YCBCRPOSITIONING => Some(TagValue::Short(vec![YCBCRPOSITION_CENTERED])),
            TIFFTAG_REFERENCEBLACKWHITE => {
                let top = u32::from(max_sample);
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

    /// Sets `tag` to `val` after validating against `registry` (`TIFFSetField`).
    pub fn set_field(
        &mut self,
        tag: u32,
        val: TagValue,
        registry: &FieldRegistry,
    ) -> TiffResult<()> {
        let Some(desc) = registry.field_with_tag(tag) else {
            return Err(TiffError::UnknownTag {
                module: Cow::Borrowed("TIFFSetField"),
                tag,
            });
        };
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
        if tag == TIFFTAG_SUBIFD {
            let offs = tag_value_to_u64_vec(&val).ok_or_else(|| TiffError::InvalidTagValue {
                tag,
                message: "SubIFD tag requires integer/IFD offsets".into(),
            })?;
            let count16 = u16::try_from(offs.len()).map_err(|_| TiffError::InvalidTagValue {
                tag,
                message: "SubIFD count exceeds u16::MAX".into(),
            })?;
            self.subifd_remaining = count16;
            self.subifd_offsets_written.clear();
        } else if matches!(tag, TIFFTAG_STRIPOFFSETS | TIFFTAG_TILEOFFSETS) {
            let offs = tag_value_to_u64_vec(&val).ok_or_else(|| TiffError::InvalidTagValue {
                tag,
                message: "Strile offsets require integer array".into(),
            })?;
            self.strip_offsets = Some(offs);
            self.strile_offsets_loc = None;
            self.is_strip_chopped = false;
        } else if matches!(tag, TIFFTAG_STRIPBYTECOUNTS | TIFFTAG_TILEBYTECOUNTS) {
            let cnts = tag_value_to_u64_vec(&val).ok_or_else(|| TiffError::InvalidTagValue {
                tag,
                message: "Strile byte counts require integer array".into(),
            })?;
            self.strip_byte_counts = Some(cnts);
            self.strile_bytecounts_loc = None;
        } else if matches!(tag, TIFFTAG_TILEWIDTH | TIFFTAG_TILELENGTH)
            && val.as_u32().unwrap_or(0) > 0
        {
            self.is_tiled = true;
        }

        if desc.field_bit == FIELD_CUSTOM && !self.custom_tags.contains(&tag) {
            self.custom_tags.push(tag);
        }
        self.tags.insert(tag, val);
        self.dirty = true;
        if !is_strile {
            self.non_strile_dirty = true;
        }
        Ok(())
    }

    /// Removes `tag` from the directory (`TIFFUnsetField`), returning `true` if it was present.
    pub fn unset_field(&mut self, tag: u32) -> bool {
        let removed = self.tags.remove(&tag).is_some();
        self.custom_tags.retain(|&t| t != tag);
        match tag {
            TIFFTAG_SUBIFD => {
                self.subifd_remaining = 0;
                self.subifd_offsets_written.clear();
            }
            TIFFTAG_STRIPOFFSETS | TIFFTAG_TILEOFFSETS => {
                self.strip_offsets = None;
                self.strile_offsets_loc = None;
                self.is_strip_chopped = false;
            }
            TIFFTAG_STRIPBYTECOUNTS | TIFFTAG_TILEBYTECOUNTS => {
                self.strip_byte_counts = None;
                self.strile_bytecounts_loc = None;
            }
            TIFFTAG_TILEWIDTH | TIFFTAG_TILELENGTH => {
                self.is_tiled = self.tags.contains_key(&TIFFTAG_TILEWIDTH)
                    || self.tags.contains_key(&TIFFTAG_TILELENGTH);
            }
            _ => {}
        }
        if removed {
            self.dirty = true;
            if !u16::try_from(tag).is_ok_and(is_strile_tag) {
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
            width: self.tags.get(&TIFFTAG_IMAGEWIDTH).and_then(|v| v.as_u32()).unwrap_or(0),
            length: self.tags.get(&TIFFTAG_IMAGELENGTH).and_then(|v| v.as_u32()).unwrap_or(0),
            image_depth: self.tags.get(&TIFFTAG_IMAGEDEPTH).and_then(|v| v.as_u32()).unwrap_or(1),
            bits_per_sample: self.first_u16(TIFFTAG_BITSPERSAMPLE, 1),
            samples_per_pixel: self.first_u16(TIFFTAG_SAMPLESPERPIXEL, 1),
            planar_config: self.first_u16(TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG),
            tile_width: self.tags.get(&TIFFTAG_TILEWIDTH).and_then(|v| v.as_u32()).unwrap_or(0),
            tile_length: self.tags.get(&TIFFTAG_TILELENGTH).and_then(|v| v.as_u32()).unwrap_or(0),
            tile_depth: self.tags.get(&TIFFTAG_TILEDEPTH).and_then(|v| v.as_u32()).unwrap_or(1),
            rows_per_strip: self
                .tags
                .get(&TIFFTAG_ROWSPERSTRIP)
                .and_then(|v| v.as_u32())
                .unwrap_or(u32::MAX),
            photometric: self.first_u16(TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK),
            ycbcr_subsampling,
            sample_format: self.first_u16(TIFFTAG_SAMPLEFORMAT, SAMPLEFORMAT_UINT),
            compression: self.first_u16(TIFFTAG_COMPRESSION, COMPRESSION_NONE),
        })
    }

    /// Produces a [`CodecDirSnapshot`] for codec setup, fixup, and encoding/decoding.
    pub fn codec_snapshot(&self, is_big_endian: bool, is_read_only: bool) -> CodecDirSnapshot {
        let geom = self.geometry().unwrap_or_default();
        let mut snap = CodecDirSnapshot::from_geometry(&geom);
        snap.fill_order = self.first_u16(TIFFTAG_FILLORDER, self.default_fill_order);
        snap.predictor = self.first_u16(TIFFTAG_PREDICTOR, PREDICTOR_NONE);
        snap.jpeg_tables = self
            .tags
            .get(&TIFFTAG_JPEGTABLES)
            .and_then(|v| v.as_bytes().map(ToOwned::to_owned));
        snap.extra_samples = self
            .tags
            .get(&TIFFTAG_EXTRASAMPLES)
            .and_then(|v| v.as_u16_slice().map(ToOwned::to_owned))
            .unwrap_or_default();
        snap.is_big_endian = is_big_endian;
        snap.is_big_tiff = self.is_big_tiff;
        snap.read_mode = is_read_only;
        snap.scanline_size = geom.scanline_size64().unwrap_or(0);
        if geom.is_tiled() {
            snap.tile_size = geom.tile_size64().unwrap_or(0);
        } else {
            snap.strip_size = geom.strip_size64().unwrap_or(0);
        }
        snap
    }

    fn apply_chopped_layout(&mut self, chopped: ChoppedStripLayout) {
        self.tags.insert(
            TIFFTAG_ROWSPERSTRIP,
            TagValue::Long(vec![chopped.rows_per_strip]),
        );
        self.tags.insert(
            TIFFTAG_STRIPOFFSETS,
            if self.is_big_tiff || chopped.offsets.iter().any(|&v| v > CLASSIC_MAX_OFFSET) {
                TagValue::Long8(chopped.offsets.clone())
            } else {
                TagValue::Long(chopped.offsets.iter().map(|&v| v as u32).collect())
            },
        );
        self.tags.insert(
            TIFFTAG_STRIPBYTECOUNTS,
            if self.is_big_tiff || chopped.byte_counts.iter().any(|&v| v > CLASSIC_MAX_OFFSET) {
                TagValue::Long8(chopped.byte_counts.clone())
            } else {
                TagValue::Long(chopped.byte_counts.iter().map(|&v| v as u32).collect())
            },
        );
        self.strip_offsets = Some(chopped.offsets);
        self.strip_byte_counts = Some(chopped.byte_counts);
        self.is_strip_chopped = true;
    }

    fn disk_tags(&self) -> BTreeMap<u16, TagValue> {
        let mut out = BTreeMap::new();
        for (&tag, val) in &self.tags {
            if let Ok(tag16) = u16::try_from(tag) {
                out.insert(tag16, val.clone());
            }
        }
        out
    }

    fn apply_snapshot_fixups(
        &mut self,
        before: &CodecDirSnapshot,
        after: &CodecDirSnapshot,
    ) {
        if after.bits_per_sample != before.bits_per_sample {
            self.tags.insert(
                TIFFTAG_BITSPERSAMPLE,
                TagValue::Short(vec![after.bits_per_sample]),
            );
        }
        if after.samples_per_pixel != before.samples_per_pixel {
            self.tags.insert(
                TIFFTAG_SAMPLESPERPIXEL,
                TagValue::Short(vec![after.samples_per_pixel]),
            );
        }
        if after.planar_config != before.planar_config {
            self.tags.insert(
                TIFFTAG_PLANARCONFIG,
                TagValue::Short(vec![after.planar_config]),
            );
        }
        if after.photometric != before.photometric {
            self.tags.insert(
                TIFFTAG_PHOTOMETRIC,
                TagValue::Short(vec![after.photometric]),
            );
        }
        if after.sample_format != before.sample_format {
            self.tags.insert(
                TIFFTAG_SAMPLEFORMAT,
                TagValue::Short(vec![after.sample_format]),
            );
        }
        if after.ycbcr_subsampling != before.ycbcr_subsampling {
            self.tags.insert(
                TIFFTAG_YCBCRSUBSAMPLING,
                TagValue::Short(after.ycbcr_subsampling.to_vec()),
            );
        }
        if after.rows_per_strip != before.rows_per_strip {
            self.tags.insert(
                TIFFTAG_ROWSPERSTRIP,
                TagValue::Long(vec![after.rows_per_strip]),
            );
        }
    }
}

fn tag_value_to_codec_val(val: &TagValue, sg_hint: Option<SetGetFieldType>) -> Option<CodecFieldVal> {
    if let Some(sg) = sg_hint {
        match sg {
            SetGetFieldType::Int => {
                if let Some(v) = val.as_i32() {
                    return Some(CodecFieldVal::I32(v));
                }
            }
            SetGetFieldType::Uint16 => {
                if let Some(v) = val.as_u16() {
                    return Some(CodecFieldVal::U16(v));
                }
            }
            SetGetFieldType::Uint32 => {
                if let Some(v) = val.as_u32() {
                    return Some(CodecFieldVal::U32(v));
                }
            }
            SetGetFieldType::Double => {
                if let Some(v) = val.as_f64() {
                    return Some(CodecFieldVal::F64(v));
                }
            }
            _ => {}
        }
    }
    match val {
        TagValue::Short(v) if v.len() == 1 => Some(CodecFieldVal::U16(v[0])),
        TagValue::Short(v) => Some(CodecFieldVal::U16Slice(v.clone())),
        TagValue::Long(v) | TagValue::Ifd(v) if v.len() == 1 => Some(CodecFieldVal::U32(v[0])),
        TagValue::Long(v) | TagValue::Ifd(v) => Some(CodecFieldVal::U32Slice(v.clone())),
        TagValue::SLong(v) if v.len() == 1 => Some(CodecFieldVal::I32(v[0])),
        TagValue::Long8(v) | TagValue::Ifd8(v) if v.len() == 1 => Some(CodecFieldVal::U64(v[0])),
        TagValue::Double(v) if v.len() == 1 => Some(CodecFieldVal::F64(v[0])),
        TagValue::Double(v) => Some(CodecFieldVal::F64Slice(v.clone())),
        TagValue::Float(v) if v.len() == 1 => Some(CodecFieldVal::F64(f64::from(v[0]))),
        TagValue::Float(v) => Some(CodecFieldVal::F32Slice(v.clone())),
        TagValue::Ascii(v) => Some(CodecFieldVal::Ascii(v.clone())),
        TagValue::Byte(v) | TagValue::Undefined(v) => Some(CodecFieldVal::Bytes(v.clone())),
        _ => None,
    }
}

fn codec_val_to_tag_value(val: CodecFieldVal) -> TagValue {
    match val {
        CodecFieldVal::U16(v) => TagValue::Short(vec![v]),
        CodecFieldVal::U32(v) => TagValue::Long(vec![v]),
        CodecFieldVal::I32(v) => TagValue::SLong(vec![v]),
        CodecFieldVal::U64(v) => TagValue::Long8(vec![v]),
        CodecFieldVal::F64(v) => TagValue::Double(vec![v]),
        CodecFieldVal::U16Slice(v) => TagValue::Short(v),
        CodecFieldVal::U32Slice(v) => TagValue::Long(v),
        CodecFieldVal::F32Slice(v) => TagValue::Float(v),
        CodecFieldVal::F64Slice(v) => TagValue::Double(v),
        CodecFieldVal::Ascii(v) => TagValue::Ascii(v),
        CodecFieldVal::Bytes(v) => TagValue::Undefined(v),
    }
}

fn make_codec_hooks(factory: Option<&Arc<dyn CodecFactory>>, scheme: u16) -> Box<dyn CodecHooks> {
    if let Some(fac) = factory {
        if let Some(hooks) = fac.create_hooks(scheme) {
            return hooks;
        }
        if let Some(info) = fac.find_codec(scheme) {
            return Box::new(NoopCodecHooks::new(scheme, info.name));
        }
    }
    if scheme == COMPRESSION_NONE {
        Box::new(NoopCodecHooks::default())
    } else {
        Box::new(NoopCodecHooks::new(scheme, format!("Compression {scheme}")))
    }
}

/// Complete open TIFF/BigTIFF document managing I/O, IFD navigation, writing, SubIFDs, custom
/// directories, and lazy/deferred COG strile operations.
pub struct TiffDocument {
    /// Backing safe positional I/O stream.
    pub io: Box<dyn TiffIo>,
    /// Parsed or constructed TIFF/BigTIFF/MDI header.
    pub header: TiffHeader,
    /// Parsed open-mode flags (`r`, `w`, `a`, `+`, `D`, `O`, `h`, `c`, `L`, ...).
    pub mode: OpenMode,
    /// Open-time memory limits and unknown-tag warning policy.
    pub options: OpenOptions,
    /// Live memory allocation limit enforcer.
    pub tracker: AllocTracker,
    /// Diagnostic warning/error handler.
    pub diag: Arc<dyn DiagnosticHandler>,
    /// Extensible tag descriptor registry for main IFDs.
    pub registry: FieldRegistry,
    /// Optional codec hook factory (avoiding `tiff-io` <-> `tiff-codecs` cycle).
    pub codec_factory: Option<Arc<dyn CodecFactory>>,
    /// Active directory's codec lifecycle/pseudo-tag hooks.
    pub codec_hooks: Box<dyn CodecHooks>,
    /// Currently loaded or staged directory.
    pub current_dir: TiffDirectory,
    /// Zero-based index of the current directory (`TIFF_NON_EXISTENT_DIR_NUMBER` if none).
    pub dir_num: u32,
    /// File byte offset of the active directory (`0` if not yet written).
    pub current_dir_offset: u64,
    /// File byte offset of the previous IFD's `next_ifd` slot (or header `first_dir_offset`).
    pub prev_next_ptr_offset: u64,
    /// Discovered main-chain IFD offsets indexed by zero-based directory number.
    pub dir_offsets: Vec<u64>,
    /// Set of visited IFD offsets used for cycle detection.
    pub visited_offsets: HashSet<u64>,
    /// Flat list of pending deferred strile patches across written directories.
    pub deferred_strile_patches: Vec<DeferredStrilePatch>,
    /// `true` when `defer_strile_array_writing` is active.
    pub defer_strile_writing: bool,
    /// Current cursor for appending IFDs, payloads, and forced strile arrays.
    pub write_offset: u64,
    /// Active SubIFD child write state (`Some` while writing `N` child SubIFDs).
    pub subifd_parent_patch: Option<SubIfdWriteState>,
    /// Overridable directory-chain count limit (defaults to [`TIFF_MAX_DIR_COUNT`]).
    pub max_dir_count: usize,

    current_next_dir_offset: u64,
    cycle_tracker: CycleTracker,
    deferred_patches_by_dir: BTreeMap<u64, Vec<DeferredStrilePatch>>,
    active_custom_registry: Option<FieldRegistry>,
}

impl fmt::Debug for TiffDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TiffDocument")
            .field("header", &self.header)
            .field("mode", &self.mode)
            .field("dir_num", &self.dir_num)
            .field("current_dir_offset", &self.current_dir_offset)
            .field("dir_count_known", &self.dir_offsets.len())
            .field("write_offset", &self.write_offset)
            .field("defer_strile_writing", &self.defer_strile_writing)
            .finish()
    }
}

impl TiffDocument {
    /// Opens a TIFF document using default [`OpenOptions`], [`NoopDiagnosticHandler`], and no codec factory.
    pub fn open(io: Box<dyn TiffIo>, mode_str: &str) -> TiffResult<Self> {
        Self::open_with_options(
            io,
            mode_str,
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            None,
        )
    }

    /// Opens a TIFF document from `io` using LibTIFF mode flags, [`OpenOptions`], diagnostics, and
    /// an optional [`CodecFactory`].
    pub fn open_with_options(
        mut io: Box<dyn TiffIo>,
        mode_str: &str,
        options: OpenOptions,
        diag: Arc<dyn DiagnosticHandler>,
        codec_factory: Option<Arc<dyn CodecFactory>>,
    ) -> TiffResult<Self> {
        let mode = OpenMode::parse(mode_str)?;
        let tracker = AllocTracker::new(&options);
        let mut registry = FieldRegistry::standard();
        let mut write_offset = 0_u64;

        let header = if mode.access.is_truncate()
            || (mode.access == crate::stream::OpenAccess::Append && io.size()? == 0)
        {
            let endian = match mode.endian_override {
                Some(crate::stream::ModeEndianOverride::Little) => Endian::Little,
                Some(crate::stream::ModeEndianOverride::Big) => Endian::Big,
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
                write_offset = io.size()?.max(hdr.header_byte_size());
            }
            hdr
        };

        if !mode.header_only {
            field::invoke_tag_extender(&mut registry);
        }

        let prev_next_ptr_offset = if header.is_big_tiff() { 8 } else { 4 };
        let fill_order = mode.fill_order.as_tag_value();
        let codec_hooks = make_codec_hooks(codec_factory.as_ref(), COMPRESSION_NONE);
        let current_dir = TiffDirectory::new_with_fill_order(fill_order, header.is_big_tiff());

        let mut doc = Self {
            io,
            header,
            mode,
            options,
            tracker,
            diag,
            registry,
            codec_factory,
            codec_hooks,
            current_dir,
            dir_num: TIFF_NON_EXISTENT_DIR_NUMBER,
            current_dir_offset: 0,
            prev_next_ptr_offset,
            dir_offsets: Vec::new(),
            visited_offsets: HashSet::new(),
            deferred_strile_patches: Vec::new(),
            defer_strile_writing: false,
            write_offset,
            subifd_parent_patch: None,
            max_dir_count: TIFF_MAX_DIR_COUNT,
            current_next_dir_offset: 0,
            cycle_tracker: CycleTracker::new(TIFF_MAX_DIR_COUNT),
            deferred_patches_by_dir: BTreeMap::new(),
            active_custom_registry: None,
        };

        if matches!(
            doc.mode.access,
            crate::stream::OpenAccess::Read | crate::stream::OpenAccess::ReadWrite
        ) && !doc.mode.header_only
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

    #[inline]
    fn header_first_dir_ptr_offset(&self) -> u64 {
        if self.header.is_big_tiff() { 8 } else { 4 }
    }

    #[inline]
    fn active_registry(&self) -> &FieldRegistry {
        self.active_custom_registry.as_ref().unwrap_or(&self.registry)
    }

    #[inline]
    fn active_registry_mut(&mut self) -> &mut FieldRegistry {
        self.active_custom_registry
            .as_mut()
            .unwrap_or(&mut self.registry)
    }

    /// Returns the configured maximum directory chain limit.
    pub const fn max_dir_count(&self) -> usize {
        self.max_dir_count
    }

    /// Overrides the maximum directory chain limit (primarily for testing).
    pub fn set_max_dir_count(&mut self, max_dir_count: usize) {
        self.max_dir_count = max_dir_count;
        self.cycle_tracker.set_max_dir_count(max_dir_count);
    }

    /// Merges custom field descriptors into the active registry (`TIFFMergeFieldInfo`).
    pub fn merge_field_info(&mut self, infos: &[FieldInfo]) -> TiffResult<usize> {
        self.active_registry_mut().merge_field_info(infos)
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
            != tiff_core::tags::FILLORDER_LSB2MSB
    }

    /// Returns `true` if active codec hooks upsample subsampled data (`TIFFIsUpSampled`).
    pub fn is_upsampled(&self) -> bool {
        self.codec_hooks.is_upsampled()
    }

    /// Computes [`ImageGeometry`] for the current directory.
    pub fn geometry(&self) -> TiffResult<ImageGeometry> {
        self.current_dir.geometry()
    }

    /// Captures a [`CodecDirSnapshot`] for the current directory.
    pub fn codec_snapshot(&self) -> CodecDirSnapshot {
        self.current_dir
            .codec_snapshot(self.header.endian.is_big_endian(), self.mode.access.is_read_only())
    }

    /// Returns the zero-based current directory index (`TIFFCurrentDirectory`), or
    /// [`TIFF_NON_EXISTENT_DIR_NUMBER`] (`u32::MAX`) if none is active.
    pub const fn current_directory(&self) -> u32 {
        self.dir_num
    }

    /// Returns the file byte offset of the current directory (`TIFFCurrentDirOffset`).
    pub const fn current_dir_offset(&self) -> u64 {
        self.current_dir_offset
    }

    /// Returns `true` if the current directory is the last directory in the main chain (`TIFFLastDirectory`).
    pub const fn last_directory(&self) -> bool {
        self.current_next_dir_offset == 0
    }

    /// Retrieves a tag value from the current directory or active codec hooks (`TIFFGetField`).
    pub fn get_field(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        if let Some(codec_val) = self.codec_hooks.vget_field(tag) {
            return Some(Cow::Owned(codec_val_to_tag_value(codec_val)));
        }
        self.current_dir.get_field(tag).map(Cow::Borrowed)
    }

    /// Retrieves a tag value or its TIFF specification default (`TIFFGetFieldDefaulted`).
    pub fn get_field_defaulted(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        if let Some(codec_val) = self.codec_hooks.vget_field(tag) {
            Some(Cow::Owned(codec_val_to_tag_value(codec_val)))
        } else {
            self.current_dir
                .get_field_defaulted(tag, self.active_registry())
        }
    }

    /// Sets `tag` to `val` on the current directory, syncing `CodecHooks` on `Compression`
    /// changes and forwarding codec/pseudo tags through `codec_hooks.vset_field` (`TIFFSetField`).
    pub fn set_field(&mut self, tag: u32, val: TagValue) -> TiffResult<()> {
        if tag == TIFFTAG_SUBIFD && self.subifd_parent_patch.is_some() {
            return Err(TiffError::Unsupported(
                "TIFFSetField: Sorry, cannot nest SubIFDs".into(),
            ));
        }

        if tag == TIFFTAG_COMPRESSION {
            let scheme = val.as_u16().ok_or_else(|| TiffError::InvalidTagValue {
                tag,
                message: "Compression tag requires a single u16 scheme".into(),
            })?;
            self.switch_codec_hooks(scheme);
        }

        let sg_hint = self.active_registry().field_with_tag(tag).map(|d| d.set_get_type);
        let handled_by_codec = match tag_value_to_codec_val(&val, sg_hint) {
            Some(codec_val) => self.codec_hooks.vset_field(tag, codec_val)?,
            None => false,
        };

        if self.active_registry().field_with_tag(tag).is_some() {
            let reg_clone_needed = self.active_custom_registry.is_some();
            if reg_clone_needed {
                let reg = self.active_custom_registry.as_ref().expect("checked");
                self.current_dir.set_field(tag, val, reg)?;
            } else {
                self.current_dir.set_field(tag, val, &self.registry)?;
            }
            return Ok(());
        }

        if handled_by_codec {
            self.current_dir.tags.insert(tag, val);
            self.current_dir.dirty = true;
            return Ok(());
        }

        Err(TiffError::UnknownTag {
            module: Cow::Borrowed("TIFFSetField"),
            tag,
        })
    }

    fn switch_codec_hooks(&mut self, scheme: u16) {
        if scheme != self.codec_hooks.scheme() {
            self.codec_hooks.cleanup();
            self.codec_hooks = make_codec_hooks(self.codec_factory.as_ref(), scheme);
        }
    }

    /// Removes `tag` from the current directory (`TIFFUnsetField`), returning `true` if present.
    pub fn unset_field(&mut self, tag: u32) -> bool {
        if tag == TIFFTAG_COMPRESSION {
            self.switch_codec_hooks(COMPRESSION_NONE);
        }
        self.current_dir.unset_field(tag)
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
        let mut owned_fallback: Vec<(FieldDescriptor, &TagValue)> = Vec::new();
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
                        name: std::borrow::Cow::Owned(format!("Tag {tag}")),
                        is_anonymous: true,
                        set_get_type: SetGetFieldType::Undefined,
                        sub_fields: None,
                    },
                    val,
                ));
            }
        }
        for (desc, val) in &owned_fallback {
            pairs.push((desc, *val));
        }

        field::format_directory_fields(out, pairs, flags)?;
        self.codec_hooks.print_dir(out, flags)
    }

    fn read_ifd_for_active_registry(&mut self, offset: u64) -> TiffResult<ParsedIfd> {
        if let Some(mut custom_reg) = self.active_custom_registry.take() {
            let res = ifd::read_ifd(
                &mut *self.io,
                &self.header,
                offset,
                &self.options,
                &self.mode,
                &mut custom_reg,
                &mut self.tracker,
                &*self.diag,
            );
            self.active_custom_registry = Some(custom_reg);
            res
        } else {
            ifd::read_ifd(
                &mut *self.io,
                &self.header,
                offset,
                &self.options,
                &self.mode,
                &mut self.registry,
                &mut self.tracker,
                &*self.diag,
            )
        }
    }

    fn load_directory_at(&mut self, offset: u64, is_custom: bool) -> TiffResult<u64> {
        let mut parsed = self.read_ifd_for_active_registry(offset)?;
        let next_ifd_offset = parsed.next_ifd_offset;
        let fill_order = self.mode.fill_order.as_tag_value();
        let is_big = self.header.is_big_tiff();

        let mut dir = {
            let reg = self.active_registry();
            TiffDirectory::from_parsed(
                std::mem::replace(
                    &mut parsed,
                    ParsedIfd {
                        entries: Vec::new(),
                        values: BTreeMap::new(),
                        next_ifd_offset: 0,
                        entry_count_offset: 0,
                        next_ifd_ptr_offset: 0,
                        strile_offsets_loc: None,
                        strile_bytecounts_loc: None,
                        cached_strile_offsets: None,
                        cached_strile_bytecounts: None,
                        on_demand_strile: false,
                    },
                ),
                reg,
                fill_order,
                is_big,
                is_custom,
            )
        };

        let scheme = dir.first_u16(TIFFTAG_COMPRESSION, COMPRESSION_NONE);
        self.codec_hooks.cleanup();
        self.codec_hooks = make_codec_hooks(self.codec_factory.as_ref(), scheme);

        if !is_custom {
            let snap_before =
                dir.codec_snapshot(self.header.endian.is_big_endian(), self.mode.access.is_read_only());
            let mut snap_after = snap_before.clone();
            self.codec_hooks.fixup_tags(&mut snap_after)?;
            dir.apply_snapshot_fixups(&snap_before, &snap_after);

            if self.mode.strip_chop && !dir.is_tiled && !self.mode.defer_strile_load {
                if let (Some(offs), Some(cnts)) =
                    (dir.strip_offsets.as_deref(), dir.strip_byte_counts.as_deref())
                {
                    if let Ok(geom) = dir.geometry() {
                        let file_size = self.io.size().ok();
                        if let Ok(Some(chopped)) = geom.chopped_strip_layout(
                            offs,
                            cnts,
                            is_big,
                            true,
                            file_size,
                            &mut self.tracker,
                        ) {
                            dir.apply_chopped_layout(chopped);
                        }
                    }
                }
            }
        }

        self.current_dir = dir;
        self.current_dir_offset = offset;
        self.current_next_dir_offset = next_ifd_offset;
        Ok(next_ifd_offset)
    }

    fn record_discovered_offset(&mut self, dir_idx: u32, offset: u64) -> TiffResult<()> {
        self.cycle_tracker.record_visit(dir_idx, offset, &*self.diag)?;
        self.visited_offsets.insert(offset);
        if (dir_idx as usize) == self.dir_offsets.len() {
            self.dir_offsets.push(offset);
        }
        Ok(())
    }

    fn walk_to_dir_index(&mut self, target_idx: Option<u32>, stop_on_loop_warn: bool) -> TiffResult<()> {
        let mut cur_idx = self.dir_offsets.len() as u32;
        let mut next_off = if self.dir_offsets.is_empty() {
            self.header.first_dir_offset
        } else {
            let last_off = *self.dir_offsets.last().expect("non-empty");
            let (_, _, _, next) = ifd::peek_ifd_header(&mut *self.io, &self.header, last_off)?;
            next
        };

        while next_off != 0 {
            match self.record_discovered_offset(cur_idx, next_off) {
                Ok(()) => {}
                Err(TiffError::IfdLoop { .. }) if stop_on_loop_warn => {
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
                Err(e) => return Err(e),
            }
            if target_idx == Some(cur_idx) {
                break;
            }
            let (_, _, _, following) = ifd::peek_ifd_header(&mut *self.io, &self.header, next_off)?;
            next_off = following;
            cur_idx += 1;
        }
        Ok(())
    }

    /// Reads the next sequential IFD in the main chain (`TIFFReadDirectory`), returning `Ok(false)`
    /// when at the end of the chain.
    pub fn read_directory(&mut self) -> TiffResult<bool> {
        self.active_custom_registry = None;
        let (target_idx, target_off) = if self.dir_num == TIFF_NON_EXISTENT_DIR_NUMBER {
            if self.header.first_dir_offset == 0 {
                return Ok(false);
            }
            (0_u32, self.header.first_dir_offset)
        } else {
            let next_off = self.current_next_dir_offset;
            if next_off == 0 {
                return Ok(false);
            }
            let next_idx = self
                .dir_num
                .checked_add(1)
                .ok_or_else(|| TiffError::integer_overflow("TIFFReadDirectory"))?;
            (next_idx, next_off)
        };

        if (target_idx as usize) >= self.dir_offsets.len() {
            self.record_discovered_offset(target_idx, target_off)?;
        }
        self.load_directory_at(target_off, false)?;
        self.dir_num = target_idx;
        Ok(true)
    }

    /// Navigates to zero-based main-chain directory `dirnum` (`TIFFSetDirectory`).
    pub fn set_directory(&mut self, dirnum: u32) -> TiffResult<bool> {
        self.active_custom_registry = None;
        if (dirnum as usize) >= self.dir_offsets.len() {
            self.walk_to_dir_index(Some(dirnum), false)?;
        }
        let Some(&offset) = self.dir_offsets.get(dirnum as usize) else {
            return Ok(false);
        };
        self.load_directory_at(offset, false)?;
        self.dir_num = dirnum;
        Ok(true)
    }

    /// Loads an arbitrary IFD at byte `offset` (`TIFFSetSubDirectory`), typically a child `SubIFD`.
    pub fn set_sub_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.active_custom_registry = None;
        self.load_directory_at(offset, false)?;
        self.dir_num = 0;
        Ok(())
    }

    /// Counts total directories in the main IFD chain (`TIFFNumberOfDirectories`), stopping safely
    /// on loops and enforcing [`Self::max_dir_count`].
    pub fn number_of_directories(&mut self) -> TiffResult<u32> {
        self.walk_to_dir_index(None, true)?;
        u32::try_from(self.dir_offsets.len())
            .map_err(|_| TiffError::integer_overflow("TIFFNumberOfDirectories"))
    }

    /// Resets the in-memory working directory to a fresh blank directory (`TIFFCreateDirectory`).
    pub fn create_directory(&mut self) -> TiffResult<()> {
        self.active_custom_registry = None;
        self.codec_hooks.cleanup();
        self.codec_hooks = make_codec_hooks(self.codec_factory.as_ref(), COMPRESSION_NONE);
        self.current_dir = TiffDirectory::new_with_fill_order(
            self.mode.fill_order.as_tag_value(),
            self.header.is_big_tiff(),
        );
        self.current_dir_offset = 0;
        self.current_next_dir_offset = 0;
        Ok(())
    }

    /// Reads an EXIF private directory at `offset` using the 81-tag EXIF schema (`TIFFReadEXIFDirectory`).
    pub fn read_exif_directory(&mut self, offset: u64) -> TiffResult<()> {
        let exif_reg = FieldRegistry::exif();
        self.read_custom_directory(offset, &exif_reg)
    }

    /// Reads a GPS private directory at `offset` using the 32-tag GPS schema (`TIFFReadGPSDirectory`).
    pub fn read_gps_directory(&mut self, offset: u64) -> TiffResult<()> {
        let gps_reg = FieldRegistry::gps();
        self.read_custom_directory(offset, &gps_reg)
    }

    /// Reads a custom private directory at `offset` using `custom_registry` (`TIFFReadCustomDirectory`).
    pub fn read_custom_directory(
        &mut self,
        offset: u64,
        custom_registry: &FieldRegistry,
    ) -> TiffResult<()> {
        self.active_custom_registry = Some(custom_registry.clone());
        if let Err(e) = self.load_directory_at(offset, true) {
            self.active_custom_registry = None;
            return Err(e);
        }
        Ok(())
    }

    /// Initializes a blank EXIF private directory for writing (`TIFFCreateEXIFDirectory`).
    pub fn create_exif_directory(&mut self) -> TiffResult<()> {
        let exif_reg = FieldRegistry::exif();
        self.create_custom_directory(&exif_reg)
    }

    /// Initializes a blank GPS private directory for writing (`TIFFCreateGPSDirectory`).
    pub fn create_gps_directory(&mut self) -> TiffResult<()> {
        let gps_reg = FieldRegistry::gps();
        self.create_custom_directory(&gps_reg)
    }

    /// Initializes a blank custom directory backed by `custom_registry` (`TIFFCreateCustomDirectory`).
    pub fn create_custom_directory(&mut self, custom_registry: &FieldRegistry) -> TiffResult<()> {
        self.codec_hooks.cleanup();
        self.codec_hooks = make_codec_hooks(self.codec_factory.as_ref(), COMPRESSION_NONE);
        self.active_custom_registry = Some(custom_registry.clone());
        self.current_dir = TiffDirectory::new_custom(self.header.is_big_tiff());
        self.current_dir_offset = 0;
        self.current_next_dir_offset = 0;
        Ok(())
    }

    /// Serializes the active custom/EXIF/GPS directory at the current write offset without linking
    /// it into the main IFD chain (`TIFFWriteCustomDirectory`), returning its file offset.
    pub fn write_custom_directory(&mut self) -> TiffResult<u64> {
        self.require_writable()?;
        if !self.current_dir.is_custom_directory {
            return Err(TiffError::InvalidIfd(
                "write_custom_directory called on a non-custom directory".into(),
            ));
        }
        let disk_tags = self.current_dir.disk_tags();
        let target_off = self.effective_write_offset();
        let written = ifd::write_ifd(
            &mut *self.io,
            &self.header,
            target_off,
            &disk_tags,
            0,
            false,
            &mut self.tracker,
        )?;
        self.write_offset = written.end_offset;
        self.current_dir_offset = written.ifd_offset;
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        Ok(written.ifd_offset)
    }

    fn require_writable(&self) -> TiffResult<()> {
        if !self.mode.access.allows_write() {
            return Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: "Cannot write to a read-only TIFF document".into(),
            });
        }
        Ok(())
    }

    fn effective_write_offset(&mut self) -> u64 {
        let min_off = self.header.header_byte_size();
        if self.write_offset < min_off {
            self.io.size().unwrap_or(min_off).max(min_off)
        } else {
            self.write_offset
        }
    }

    fn prepare_disk_tags_for_write(&self) -> BTreeMap<u16, TagValue> {
        let mut tags = self.current_dir.disk_tags();
        if self.defer_strile_writing {
            let (off_tag, cnt_tag) = if self.current_dir.is_tiled {
                (TIFFTAG_TILEOFFSETS as u16, TIFFTAG_TILEBYTECOUNTS as u16)
            } else {
                (TIFFTAG_STRIPOFFSETS as u16, TIFFTAG_STRIPBYTECOUNTS as u16)
            };
            tags.entry(off_tag).or_insert_with(|| TagValue::Long8(Vec::new()));
            tags.entry(cnt_tag).or_insert_with(|| TagValue::Long8(Vec::new()));
        }
        tags
    }

    fn record_deferred_patches(&mut self, dir_offset: u64, old_offset: Option<u64>, patches: &[DeferredStrilePatch]) {
        if let Some(old) = old_offset {
            self.deferred_patches_by_dir.remove(&old);
        }
        if !patches.is_empty() {
            self.deferred_patches_by_dir.insert(dir_offset, patches.to_vec());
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

    fn find_incoming_ptr_for_dir(&mut self, dir_idx: u32) -> TiffResult<u64> {
        if dir_idx == 0 {
            return Ok(self.header_first_dir_ptr_offset());
        }
        self.walk_to_dir_index(Some(dir_idx), false)?;
        let prev_off = self.dir_offsets[(dir_idx - 1) as usize];
        let (_, _, ptr_off, _) = ifd::peek_ifd_header(&mut *self.io, &self.header, prev_off)?;
        Ok(ptr_off)
    }

    fn ensure_tail_link_ptr(&mut self) -> TiffResult<u64> {
        if self.header.first_dir_offset == 0 && self.dir_offsets.is_empty() {
            return Ok(self.header_first_dir_ptr_offset());
        }
        self.walk_to_dir_index(None, false)?;
        let last_off = *self.dir_offsets.last().expect("non-empty chain");
        let (_, _, ptr_off, _) = ifd::peek_ifd_header(&mut *self.io, &self.header, last_off)?;
        Ok(ptr_off)
    }

    fn write_new_main_dir(&mut self) -> TiffResult<WrittenIfd> {
        let link_ptr = self.ensure_tail_link_ptr()?;
        let disk_tags = self.prepare_disk_tags_for_write();
        let target_off = self.effective_write_offset();
        let written = ifd::write_ifd(
            &mut *self.io,
            &self.header,
            target_off,
            &disk_tags,
            0,
            self.defer_strile_writing,
            &mut self.tracker,
        )?;
        ifd::patch_next_ifd_pointer(&mut *self.io, &self.header, link_ptr, written.ifd_offset)?;
        if link_ptr == self.header_first_dir_ptr_offset() {
            self.header.first_dir_offset = written.ifd_offset;
        }
        let new_idx = u32::try_from(self.dir_offsets.len())
            .map_err(|_| TiffError::integer_overflow(DIR_MODULE))?;
        self.record_discovered_offset(new_idx, written.ifd_offset)?;
        self.dir_num = new_idx;
        self.current_dir_offset = written.ifd_offset;
        self.current_next_dir_offset = 0;
        self.prev_next_ptr_offset = written.next_ifd_ptr_offset;
        self.write_offset = written.end_offset;
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        self.record_deferred_patches(written.ifd_offset, None, &written.deferred_strile_patches);
        Ok(written)
    }

    fn rewrite_existing_dir(&mut self) -> TiffResult<WrittenIfd> {
        let old_off = self.current_dir_offset;
        let incoming_ptr = self.find_incoming_ptr_for_dir(self.dir_num)?;
        let disk_tags = self.prepare_disk_tags_for_write();
        let target_off = self.effective_write_offset();
        let written = ifd::write_ifd(
            &mut *self.io,
            &self.header,
            target_off,
            &disk_tags,
            self.current_next_dir_offset,
            self.defer_strile_writing,
            &mut self.tracker,
        )?;
        ifd::patch_next_ifd_pointer(&mut *self.io, &self.header, incoming_ptr, written.ifd_offset)?;
        if incoming_ptr == self.header_first_dir_ptr_offset() {
            self.header.first_dir_offset = written.ifd_offset;
        }
        self.cycle_tracker.remove(old_off);
        self.visited_offsets.remove(&old_off);
        self.cycle_tracker
            .record_visit(self.dir_num, written.ifd_offset, &*self.diag)?;
        self.visited_offsets.insert(written.ifd_offset);
        self.dir_offsets[self.dir_num as usize] = written.ifd_offset;
        if self.current_next_dir_offset == 0 {
            self.prev_next_ptr_offset = written.next_ifd_ptr_offset;
        }
        self.current_dir_offset = written.ifd_offset;
        self.write_offset = written.end_offset;
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        self.record_deferred_patches(
            written.ifd_offset,
            Some(old_off),
            &written.deferred_strile_patches,
        );
        Ok(written)
    }

    fn write_subifd_child(&mut self) -> TiffResult<()> {
        let mut state = self.subifd_parent_patch.take().expect("checked");
        let disk_tags = self.prepare_disk_tags_for_write();
        let target_off = self.effective_write_offset();
        let written_res = ifd::write_ifd(
            &mut *self.io,
            &self.header,
            target_off,
            &disk_tags,
            0,
            self.defer_strile_writing,
            &mut self.tracker,
        );
        let written = match written_res {
            Ok(w) => w,
            Err(e) => {
                self.subifd_parent_patch = Some(state);
                return Err(e);
            }
        };

        let elem_size = if self.header.is_big_tiff() { 8_u64 } else { 4_u64 };
        let slot_off = state.array_file_offset + u64::from(state.next_index) * elem_size;
        if let Err(e) =
            ifd::patch_next_ifd_pointer(&mut *self.io, &self.header, slot_off, written.ifd_offset)
        {
            self.subifd_parent_patch = Some(state);
            return Err(e);
        }

        state.offsets[state.next_index as usize] = written.ifd_offset;
        state.next_index += 1;
        self.write_offset = written.end_offset;
        self.record_deferred_patches(written.ifd_offset, None, &written.deferred_strile_patches);

        if state.next_index < state.total_count {
            self.subifd_parent_patch = Some(state);
        } else {
            self.prev_next_ptr_offset = state.parent_next_ptr_offset;
        }
        self.create_directory()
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
        self.codec_hooks.post_encode()?;

        if self.subifd_parent_patch.is_some() {
            return self.write_subifd_child();
        }

        if self.current_dir_offset != 0 {
            if self.current_dir.dirty {
                self.rewrite_existing_dir()?;
            }
            return self.create_directory();
        }

        let subifd_count = self.current_dir.subifd_remaining;
        let written = self.write_new_main_dir()?;
        if let Some(arr_off) = written.subifd_array_offset.filter(|_| subifd_count > 0) {
            self.subifd_parent_patch = Some(SubIfdWriteState {
                total_count: subifd_count,
                next_index: 0,
                array_file_offset: arr_off,
                parent_next_ptr_offset: written.next_ifd_ptr_offset,
                offsets: vec![0; usize::from(subifd_count)],
            });
        }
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
        if self.current_dir_offset == 0 {
            self.write_new_main_dir()?;
        } else {
            self.rewrite_existing_dir()?;
        }
        Ok(())
    }

    /// Rewrites the currently active directory at the write offset while preserving its chain links
    /// (`TIFFRewriteDirectory`).
    pub fn rewrite_directory(&mut self) -> TiffResult<()> {
        self.require_writable()?;
        if self.current_dir_offset == 0 {
            return self.write_directory();
        }
        self.rewrite_existing_dir()?;
        Ok(())
    }

    /// Rewrites a single existing tag in place within the active on-disk IFD (`_TIFFRewriteField`).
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

        let parsed = self.read_ifd_for_active_registry(self.current_dir_offset)?;

        let entry = parsed
            .entries
            .iter()
            .find(|e| e.tag == tag16)
            .ok_or_else(|| TiffError::InvalidIfd(format!("Could not find tag {tag} in IFD")))?;
        let is_big = self.header.is_big_tiff();
        let entry_offset = entry.inline_slot_offset - if is_big { 12 } else { 8 };

        let disk_val = ifd::normalize_value_for_disk(tag16, &val, is_big)?;
        let encoded = disk_val.encode_bytes(self.header.endian.is_big_endian(), &mut self.tracker)?;
        let encoded_len = encoded.len();
        let dt = disk_val.data_type();
        let count = disk_val.len() as u64;
        let inline_limit = if is_big { 8 } else { 4 };

        if encoded_len <= inline_limit {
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
        } else {
            let data_off =
                ifd::align_even(self.effective_write_offset(), is_big, "_TIFFRewriteField")?;
            let data_end = add_64(data_off, encoded_len as u64, "_TIFFRewriteField")?;
            let padded_end = ifd::align_even(data_end, is_big, "_TIFFRewriteField")?;
            let io_res = self.io.write_all_at(data_off, &encoded);
            self.tracker.free_vec_bytes(encoded);
            io_res?;
            if padded_end > data_end {
                self.io.write_all_at(data_end, &[0_u8])?;
            }
            self.write_offset = padded_end;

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
        }

        self.set_field(tag, val)?;
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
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

        let (_, _, _, target_next) =
            ifd::peek_ifd_header(&mut *self.io, &self.header, target_off)?;
        let prev_ptr = self.find_incoming_ptr_for_dir(target_idx)?;
        ifd::patch_next_ifd_pointer(&mut *self.io, &self.header, prev_ptr, target_next)?;
        if target_idx == 0 {
            self.header.first_dir_offset = target_next;
        }

        self.deferred_patches_by_dir.remove(&target_off);
        self.rebuild_flat_deferred_patches();
        self.dir_offsets.clear();
        self.cycle_tracker.clear();
        self.visited_offsets.clear();
        self.dir_num = TIFF_NON_EXISTENT_DIR_NUMBER;
        self.create_directory()?;
        Ok(())
    }

    /// Overrides the next write cursor offset (`TIFFSetWriteOffset`).
    pub fn set_write_offset(&mut self, offset: u64) {
        self.write_offset = offset;
    }

    /// Flushes any dirty directory metadata and underlying I/O buffers (`TIFFFlush`).
    pub fn flush(&mut self) -> TiffResult<()> {
        if !self.mode.access.allows_write() {
            return Ok(());
        }
        if self.current_dir.dirty && !self.current_dir.is_custom_directory {
            self.write_directory()?;
        }
        self.io.flush()
    }

    /// Enables deferred strile array placeholder writing (`TIFFDeferStrileArrayWriting`).
    pub fn defer_strile_array_writing(&mut self) -> TiffResult<()> {
        self.require_writable()?;
        self.defer_strile_writing = true;
        Ok(())
    }

    /// Writes and patches deferred strile arrays in place for the current directory
    /// (`TIFFForceStrileArrayWriting`).
    pub fn force_strile_array_writing(&mut self) -> TiffResult<()> {
        self.require_writable()?;
        if self.current_dir_offset == 0 {
            return Err(TiffError::InvalidIfd("Directory has not yet been written".into()));
        }
        let Some(patches) = self
            .deferred_patches_by_dir
            .get(&self.current_dir_offset)
            .cloned()
        else {
            return Err(TiffError::InvalidIfd(
                "Function not called together with TIFFDeferStrileArrayWriting()".into(),
            ));
        };
        if self.current_dir.non_strile_dirty {
            return Err(TiffError::InvalidIfd(
                "Directory has changes other than the strile arrays. TIFFRewriteDirectory() should be called instead".into(),
            ));
        }

        for patch in &patches {
            let append_at = self.effective_write_offset();
            let fallback;
            let vals: &[u64] = if is_strile_offset_tag(patch.tag) {
                match self.current_dir.strip_offsets.as_deref() {
                    Some(v) => v,
                    None => {
                        fallback = vec![0; patch.count as usize];
                        &fallback
                    }
                }
            } else {
                match self.current_dir.strip_byte_counts.as_deref() {
                    Some(v) => v,
                    None => {
                        fallback = vec![0; patch.count as usize];
                        &fallback
                    }
                }
            };
            let new_end = ifd::patch_strile_array(
                &mut *self.io,
                &self.header,
                patch,
                vals,
                append_at,
                &mut self.tracker,
            )?;
            self.write_offset = self.write_offset.max(new_end);
        }

        self.deferred_patches_by_dir.remove(&self.current_dir_offset);
        self.rebuild_flat_deferred_patches();
        self.current_dir.dirty = false;
        self.current_dir.non_strile_dirty = false;
        Ok(())
    }

    fn lookup_strile_value_with_err(
        &mut self,
        strile: u32,
        is_offset: bool,
    ) -> TiffResult<u64> {
        let (cache, loc, label, tag) = if is_offset {
            (
                &mut self.current_dir.strip_offsets,
                self.current_dir.strile_offsets_loc.as_ref(),
                "StripOffsets/TileOffsets",
                if self.current_dir.is_tiled {
                    TIFFTAG_TILEOFFSETS
                } else {
                    TIFFTAG_STRIPOFFSETS
                },
            )
        } else {
            (
                &mut self.current_dir.strip_byte_counts,
                self.current_dir.strile_bytecounts_loc.as_ref(),
                "StripByteCounts/TileByteCounts",
                if self.current_dir.is_tiled {
                    TIFFTAG_TILEBYTECOUNTS
                } else {
                    TIFFTAG_STRIPBYTECOUNTS
                },
            )
        };
        let was_uncached = cache.is_none();
        let val = ifd::lookup_strile_slot(
            strile,
            cache,
            loc,
            self.mode.lazy_strile_load,
            &mut *self.io,
            self.header.endian,
            &mut self.tracker,
            label,
        )?;
        if was_uncached {
            if let Some(loaded) = cache.as_ref() {
                self.current_dir
                    .tags
                    .insert(tag, TagValue::Long8(loaded.clone()));
            }
        }
        Ok(val)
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
        let end = add_64(offset, data.len() as u64, DIR_MODULE)?;
        if !self.header.is_big_tiff() && end > CLASSIC_MAX_OFFSET {
            return Err(TiffError::MaxFileSizeExceeded {
                module: Cow::Borrowed(DIR_MODULE),
            });
        }
        self.io.write_all_at(offset, data)?;
        self.write_offset = self.write_offset.max(end);
        Ok(())
    }

    /// Appends `data` at the end of the file (respecting reserved `write_offset`), returning the
    /// starting write byte offset.
    pub fn append_data(&mut self, data: &[u8]) -> TiffResult<u64> {
        self.require_writable()?;
        let offset = self.io.size()?.max(self.effective_write_offset());
        self.write_raw_at(offset, data)?;
        Ok(offset)
    }

    /// Returns the total byte length of the backing stream.
    pub fn io_size(&mut self) -> TiffResult<u64> {
        self.io.size()
    }
}

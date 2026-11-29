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

//! End-to-end TIFF strip, tile, and scanline I/O pipeline combining [`TiffDocument`],
//! [`CodecRegistry`], predictors, byte-swapping, `FillOrder`, and [`CompressionBombGuard`].

#![deny(unsafe_code)]

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::math::TIFF_TMSIZE_T_MAX;
use tiff_core::swab::{
    reverse_bits, swab_16bit_data, swab_32bit_data, swab_64bit_data, swab_array_of_triples,
};
use tiff_core::tags::{
    FILLORDER_LSB2MSB, FILLORDER_MSB2LSB, PLANARCONFIG_SEPARATE, PREDICTOR_NONE,
    TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_IMAGELENGTH, TIFFTAG_PHOTOMETRIC,
    TIFFTAG_PLANARCONFIG, TIFFTAG_PREDICTOR, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_STRIPBYTECOUNTS,
    TIFFTAG_STRIPOFFSETS, TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEOFFSETS, TIFFTAG_YCBCRSUBSAMPLING,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFactory, CodecFieldVal, CodecIoContext};
use tiff_io::directory::TiffDocument;
use tiff_io::field::FieldDescriptor;
use tiff_io::geometry::ImageGeometry;
use tiff_io::stream::{DiagnosticHandler, NoopDiagnosticHandler, TiffIo};
use tiff_io::tag_value::TagValue;

use crate::codec::{
    host_is_big_endian, ChunkInfo, CodecHooksAdapter, CompressionBombGuard, CompressionCodec,
    UserChunkLayout,
};
use crate::predictor::PredictorContext;
use crate::registry::CodecRegistry;

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod pipeline_tests;

const PIPELINE_MODULE: &str = "TiffPipeline";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodecSetupState {
    Unset,
    Decode,
    Encode,
}

#[derive(Debug, Clone, Copy)]
struct CodecCaps {
    handles_fill_order: bool,
    native_endian_user_buf: bool,
    applies_generic_predictor: bool,
    supports_partial_decode: bool,
    supports_direct_raw_io: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodePlan {
    Direct(usize),
    ScratchFull(usize),
}

enum DecodeSource<'a> {
    Strile,
    UserBuffer(&'a mut [u8]),
}

#[derive(Debug)]
struct ScanlineBuffer {
    strip: u32,
    plane: u16,
    is_write: bool,
    is_separate: bool,
    row_bytes: usize,
    strip_start_row: u32,
    trunc: Option<(u32, TiffError)>,
    dirty: bool,
    buf: Vec<u8>,
    tracked_bytes: usize,
}

impl ScanlineBuffer {
    fn row_range(&self, row: u32, module: &'static str) -> TiffResult<(usize, usize)> {
        let rel_row = row
            .checked_sub(self.strip_start_row)
            .ok_or_else(|| TiffError::InvalidArgument {
                module: module.into(),
                fmt: "Row out of range in %s",
            })?;
        if !self.is_write {
            if let Some((valid_rows, err)) = &self.trunc {
                if rel_row >= *valid_rows {
                    return Err(err.clone());
                }
            }
        }
        let start = (rel_row as usize).saturating_mul(self.row_bytes);
        let end = start.saturating_add(self.row_bytes);
        if end > self.buf.len() {
            return Err(TiffError::InvalidArgument {
                module: module.into(),
                fmt: "Scanline cache bounds mismatch in %s",
            });
        }
        Ok((start, end))
    }
}

fn swab_samples_in_place(buf: &mut [u8], bits_per_sample: u16) {
    match bits_per_sample {
        16 => swab_16bit_data(buf),
        24 => swab_array_of_triples(buf),
        32 => swab_32bit_data(buf),
        64 | 128 => swab_64bit_data(buf),
        _ => {}
    }
}

fn checked_mul_u32(a: u32, b: u32, module: &str) -> TiffResult<u32> {
    match a.checked_mul(b) {
        Some(v) => Ok(v),
        None => Err(TiffError::integer_overflow(module.to_owned())),
    }
}

fn checked_add_u64(a: u64, b: u64, module: &str) -> TiffResult<u64> {
    match a.checked_add(b) {
        Some(v) => Ok(v),
        None => Err(TiffError::integer_overflow(module.to_owned())),
    }
}

fn checked_usize_from_u64(val: u64, module: &str) -> TiffResult<usize> {
    if val > TIFF_TMSIZE_T_MAX as u64 {
        return Err(TiffError::integer_overflow(module.to_owned()));
    }
    Ok(val as usize)
}

fn temp_tracked_delta(tracker: &AllocTracker, before: usize) -> usize {
    tracker.current_cumulated().saturating_sub(before)
}

fn initial_max_decoded_bytes(opts: &OpenOptions) -> usize {
    match (opts.max_single_mem_alloc, opts.max_cumulated_mem_alloc) {
        (0, 0) => 0,
        (a, 0) => a,
        (0, b) => b,
        (a, b) => a.min(b),
    }
}

fn cap_buffer_for_reuse(buf: &mut Vec<u8>, tracker: &AllocTracker, min_keep_hint: usize) {
    buf.clear();
    let cap = buf.capacity();
    let max_keep = (4 << 20).max(min_keep_hint);
    let max_single = tracker.max_single();
    let max_cum = tracker.max_cumulated();
    if (max_single > 0 && cap > max_single)
        || (max_cum > 0 && cap > max_cum)
        || cap > max_keep
    {
        *buf = Vec::new();
    }
}

fn predictor_chunk(chunk: &ChunkInfo, native_endian_user_buf: bool) -> ChunkInfo {
    let mut pred_chunk = chunk.clone();
    if native_endian_user_buf {
        pred_chunk.is_big_endian = host_is_big_endian();
    }
    pred_chunk
}

fn is_core_codec_sync_tag(tag: u32) -> bool {
    matches!(
        tag,
        TIFFTAG_IMAGELENGTH
            | TIFFTAG_BITSPERSAMPLE
            | TIFFTAG_PHOTOMETRIC
            | TIFFTAG_SAMPLESPERPIXEL
            | TIFFTAG_PLANARCONFIG
            | TIFFTAG_PREDICTOR
            | TIFFTAG_YCBCRSUBSAMPLING
    )
}

fn should_sync_codec_tag(tag: u32, codec_fields: &[FieldDescriptor]) -> bool {
    is_core_codec_sync_tag(tag) || codec_fields.iter().any(|d| d.tag == tag)
}

fn codec_caps_from(codec: &dyn CompressionCodec) -> CodecCaps {
    CodecCaps {
        handles_fill_order: codec.handles_fill_order(),
        native_endian_user_buf: codec.native_endian_user_buf(),
        applies_generic_predictor: codec.applies_generic_predictor(),
        supports_partial_decode: codec.supports_partial_decode(),
        supports_direct_raw_io: codec.supports_direct_raw_io(),
    }
}

fn invoke_codec_decode(
    codec: &mut dyn CompressionCodec,
    compressed: &[u8],
    out: &mut [u8],
    sample: u16,
    snap: &CodecDirSnapshot,
    chunk: &ChunkInfo,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    codec.pre_decode(sample, snap)?;
    let mut chunk_with_raw = chunk.clone();
    chunk_with_raw.expected_raw_bytes = compressed.len();
    codec.decode_chunk(compressed, out, &chunk_with_raw, tracker)
}

#[allow(clippy::too_many_arguments)]
fn invoke_codec_encode(
    codec: &mut dyn CompressionCodec,
    sample: u16,
    snap: &CodecDirSnapshot,
    chunk: &ChunkInfo,
    data: &[u8],
    is_byte_swapped: bool,
    scratch: &mut Vec<u8>,
    compressed: &mut Vec<u8>,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    codec.pre_encode(sample, snap)?;
    let src_slice: &[u8] = if codec.applies_generic_predictor() && snap.predictor != PREDICTOR_NONE
    {
        let pred_chunk = predictor_chunk(chunk, codec.native_endian_user_buf());
        let pred = PredictorContext::from_chunk(snap.predictor, &pred_chunk)?;
        pred.encode_chunk_into(data, scratch, tracker)?;
        scratch.as_slice()
    } else if is_byte_swapped
        && !codec.native_endian_user_buf()
        && matches!(chunk.bits_per_sample, 16 | 24 | 32 | 64 | 128)
    {
        tracker.try_reserve_vec(scratch, data.len(), PIPELINE_MODULE)?;
        scratch.extend_from_slice(data);
        swab_samples_in_place(scratch, chunk.bits_per_sample);
        scratch.as_slice()
    } else {
        data
    };
    codec.encode_chunk(src_slice, compressed, chunk, tracker)
}

/// High-level strip, tile, and scanline TIFF I/O orchestrator wrapping [`TiffDocument`] and
/// [`CodecRegistry`].
pub struct TiffPipeline {
    doc: TiffDocument,
    registry: CodecRegistry,
    guard: CompressionBombGuard,
    max_ratio_override: Option<u64>,
    setup_state: CodecSetupState,
    scanline_buf: Option<ScanlineBuffer>,
    flushed_scanline_strips: BTreeSet<u32>,
    scratch_buf: Vec<u8>,
    compressed_buf: Vec<u8>,
}

impl TiffPipeline {
    /// Opens an existing TIFF stream using the default global [`CodecRegistry`].
    pub fn open(io: Box<dyn TiffIo>, mode: &str) -> TiffResult<Self> {
        Self::open_with_options(
            io,
            mode,
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            CodecRegistry::default_registry().clone(),
        )
    }

    /// Opens or creates a TIFF stream with explicit [`OpenOptions`], [`DiagnosticHandler`], and
    /// [`CodecRegistry`].
    pub fn open_with_options(
        io: Box<dyn TiffIo>,
        mode: &str,
        options: OpenOptions,
        diag: Arc<dyn DiagnosticHandler>,
        registry: CodecRegistry,
    ) -> TiffResult<Self> {
        let factory = registry.as_factory();
        let doc = TiffDocument::open_with_options(io, mode, options, diag, Some(factory))?;
        Ok(Self::from_document(doc, registry))
    }

    /// Creates a new writable TIFF stream using the default global [`CodecRegistry`].
    pub fn create(io: Box<dyn TiffIo>, mode: &str) -> TiffResult<Self> {
        Self::open(io, mode)
    }

    /// Creates a new writable TIFF stream backed by a custom [`CodecRegistry`].
    pub fn create_with_registry(
        io: Box<dyn TiffIo>,
        mode: &str,
        registry: CodecRegistry,
    ) -> TiffResult<Self> {
        Self::open_with_options(
            io,
            mode,
            OpenOptions::default(),
            Arc::new(NoopDiagnosticHandler),
            registry,
        )
    }

    /// Wraps an already-opened [`TiffDocument`] and matching [`CodecRegistry`].
    pub fn from_document(doc: TiffDocument, registry: CodecRegistry) -> Self {
        let max_decoded_bytes = initial_max_decoded_bytes(doc.options());
        let mut pipe = Self {
            doc,
            registry,
            guard: CompressionBombGuard::new(0, max_decoded_bytes),
            max_ratio_override: None,
            setup_state: CodecSetupState::Unset,
            scanline_buf: None,
            flushed_scanline_strips: BTreeSet::new(),
            scratch_buf: Vec::new(),
            compressed_buf: Vec::new(),
        };
        pipe.sync_adapter_settings_and_tags();
        pipe
    }

    /// Flushes any buffered scanline writes and `post_encode()`, releases scratch buffers, and
    /// unwraps the inner [`TiffDocument`] while preserving active codec state for subsequent
    /// `write_directory()` / `checkpoint_directory()` calls, propagating any flush or codec error.
    pub fn into_document(mut self) -> TiffResult<TiffDocument> {
        self.flush_data()?;
        self.reset_pipeline_cache();
        Ok(self.doc)
    }

    /// Returns a shared reference to the underlying [`TiffDocument`].
    pub const fn doc(&self) -> &TiffDocument {
        &self.doc
    }

    /// Flushes any buffered scanline writes and returns a mutable reference to the underlying
    /// [`TiffDocument`], resetting cached codec/scratch state so subsequent pipeline I/O re-syncs
    /// cleanly.
    pub fn doc_mut(&mut self) -> TiffResult<&mut TiffDocument> {
        self.flush_data()?;
        self.reset_pipeline_cache();
        Ok(&mut self.doc)
    }

    /// Returns a shared reference to the active [`CodecRegistry`].
    pub const fn registry(&self) -> &CodecRegistry {
        &self.registry
    }

    /// Returns a shared reference to the live cumulative [`AllocTracker`].
    pub const fn tracker(&self) -> &AllocTracker {
        self.doc.tracker()
    }

    /// Returns a mutable reference to the live cumulative [`AllocTracker`].
    pub fn tracker_mut(&mut self) -> &mut AllocTracker {
        self.doc.tracker_mut()
    }

    /// Returns the active [`CompressionBombGuard`].
    pub const fn bomb_guard(&self) -> CompressionBombGuard {
        self.guard
    }

    /// Replaces the active [`CompressionBombGuard`] and propagates `max_ratio` to the codec.
    pub fn set_bomb_guard(&mut self, guard: CompressionBombGuard) {
        self.guard = guard;
        self.max_ratio_override = Some(guard.max_ratio);
        self.sync_adapter_settings();
    }

    /// Builder setter for [`Self::bomb_guard`].
    pub fn with_bomb_guard(mut self, guard: CompressionBombGuard) -> Self {
        self.set_bomb_guard(guard);
        self
    }

    /// Retrieves a tag value from the active codec or underlying directory.
    pub fn get_field(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        self.doc
            .codec_hooks()
            .vget_field(tag)
            .map(|cv| Cow::Owned(cv.into_tag_value()))
            .or_else(|| self.doc.get_field(tag))
    }

    /// Retrieves a tag value or its TIFF default from the active codec / underlying directory.
    pub fn get_field_defaulted(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        self.doc
            .codec_hooks()
            .vget_field(tag)
            .map(|cv| Cow::Owned(cv.into_tag_value()))
            .or_else(|| self.doc.get_field_defaulted(tag))
    }

    /// Sets `tag` on the underlying directory and flushes/invalidates stale scanline or codec state.
    pub fn set_field(&mut self, tag: u32, val: TagValue) -> TiffResult<()> {
        if matches!(
            tag,
            TIFFTAG_STRIPOFFSETS
                | TIFFTAG_STRIPBYTECOUNTS
                | TIFFTAG_TILEOFFSETS
                | TIFFTAG_TILEBYTECOUNTS
        ) {
            return self.doc.set_field(tag, val);
        }

        self.flush_dirty_write_scanline()?;
        self.doc.set_field(tag, val)?;

        if tag == TIFFTAG_COMPRESSION {
            self.reset_pipeline_cache();
            self.sync_adapter_settings_and_tags();
            return Ok(());
        }

        self.setup_state = CodecSetupState::Unset;
        Ok(())
    }

    /// Removes `tag` from the current directory, flushing/releasing scanline buffers and resetting
    /// codec setup state.
    pub fn unset_field(&mut self, tag: u32) -> bool {
        let _ = self.flush_dirty_write_scanline();
        if tag == TIFFTAG_COMPRESSION {
            self.reset_pipeline_cache();
            let removed = self.doc.unset_field(tag);
            self.sync_adapter_settings_and_tags();
            return removed;
        }

        let is_codec_tag = should_sync_codec_tag(tag, self.doc.codec_hooks().codec_fields());
        let removed = self.doc.unset_field(tag);
        self.setup_state = CodecSetupState::Unset;
        if removed && is_codec_tag {
            self.doc.codec_hooks_mut().cleanup();
            self.sync_adapter_settings_and_tags();
        }
        removed
    }

    /// Advances to the next main-chain directory (`TIFFReadDirectory`), flushing pending write
    /// data first if necessary.
    pub fn read_directory(&mut self) -> TiffResult<bool> {
        self.prepare_dir_switch()?;
        let ok = self.doc.read_directory()?;
        self.sync_adapter_settings_and_tags();
        Ok(ok)
    }

    /// Jumps to zero-based main-chain directory `dirnum` (`TIFFSetDirectory`).
    pub fn set_directory(&mut self, dirnum: u32) -> TiffResult<bool> {
        self.prepare_dir_switch()?;
        let ok = self.doc.set_directory(dirnum)?;
        self.sync_adapter_settings_and_tags();
        Ok(ok)
    }

    /// Loads an arbitrary IFD or SubIFD at byte `offset` (`TIFFSetSubDirectory`).
    pub fn set_sub_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.prepare_dir_switch()?;
        self.doc.set_sub_directory(offset)?;
        self.sync_adapter_settings_and_tags();
        Ok(())
    }

    /// Flushes buffered encoded data and writes the active IFD (`TIFFWriteDirectory`).
    pub fn write_directory(&mut self) -> TiffResult<()> {
        self.flush_dirty_write_scanline()?;
        self.doc.write_directory()?;
        self.reset_pipeline_cache();
        self.sync_adapter_settings_and_tags();
        Ok(())
    }

    /// Flushes buffered data and checkpoints the active IFD in place (`TIFFCheckpointDirectory`).
    pub fn checkpoint_directory(&mut self) -> TiffResult<()> {
        self.flush_dirty_write_scanline()?;
        self.doc.checkpoint_directory()
    }

    /// Releases cached decode/encode buffers, codec state, tracked directory memory, and
    /// current directory fields without resetting base registry defaults (`TIFFFreeDirectory`).
    pub fn free_directory(&mut self) {
        if let Some(sb) = self.scanline_buf.take() {
            self.doc.tracker_mut().record_free(sb.tracked_bytes);
        }
        self.reset_pipeline_cache();
        self.doc.free_directory();
    }

    /// Flushes buffered data and rewrites the active IFD (`TIFFRewriteDirectory`).
    pub fn rewrite_directory(&mut self) -> TiffResult<()> {
        self.flush_dirty_write_scanline()?;
        self.doc.rewrite_directory()?;
        self.reset_pipeline_cache();
        self.sync_adapter_settings_and_tags();
        Ok(())
    }

    /// Enables deferred strile placeholder writing on the current directory.
    pub fn defer_strile_array_writing(&mut self) -> TiffResult<()> {
        self.doc.defer_strile_array_writing()
    }

    /// Flushes buffered data and forces deferred strile arrays onto disk.
    pub fn force_strile_array_writing(&mut self) -> TiffResult<()> {
        self.flush_data()?;
        self.doc.force_strile_array_writing()
    }

    /// Flushes any dirty scanline write buffer and calls `post_encode()` on the active codec
    /// (`TIFFFlushData`).
    pub fn flush_data(&mut self) -> TiffResult<()> {
        self.flush_dirty_write_scanline()?;
        if self.doc.encode_dirty() {
            self.doc
                .with_codec_hooks_and_io(|hooks, _| hooks.post_encode())?;
        }
        Ok(())
    }

    /// Flushes all buffered pixel data, `post_encode()` hooks, dirty directory metadata, and backing
    /// I/O (`TIFFFlush`), returning `Ok(true)` if the backing stream is writable and was flushed or
    /// `Ok(false)` on a read-only handle.
    pub fn flush_with_status(&mut self) -> TiffResult<bool> {
        self.flush_data()?;
        let res = self.doc.flush_with_status();
        self.release_scratch_buffers();
        res
    }

    /// Flushes all buffered pixel data, `post_encode()` hooks, dirty directory metadata, and backing
    /// I/O (`TIFFFlush`).
    pub fn flush(&mut self) -> TiffResult<()> {
        self.flush_with_status().map(|_| ())
    }

    /// Returns user-space scanline byte size accounting for codec formats (`PixarLog` / `SGILog`).
    pub fn scanline_size64(&self) -> TiffResult<u64> {
        let geom = self.doc.geometry()?;
        let snap = self.doc.codec_snapshot();
        let layout = self.compute_chunk_layout(&geom, &snap, geom.width, 1, false, !snap.read_mode)?;
        Ok(layout.row_bytes)
    }

    /// Returns user-space nominal strip byte size accounting for codec formats.
    pub fn strip_size64(&self) -> TiffResult<u64> {
        let geom = self.doc.geometry()?;
        if geom.length == 0 {
            return Ok(0);
        }
        let rps = if geom.rows_per_strip == 0 || geom.rows_per_strip == u32::MAX {
            geom.length
        } else {
            geom.rows_per_strip.min(geom.length)
        };
        let snap = self.doc.codec_snapshot();
        let layout = self.compute_chunk_layout(&geom, &snap, geom.width, rps, false, !snap.read_mode)?;
        Ok(layout.expected_decoded_bytes as u64)
    }

    /// Returns user-space tile byte size accounting for codec formats.
    pub fn tile_size64(&self) -> TiffResult<u64> {
        let geom = self.doc.geometry()?;
        let (tw, rows, _) = Self::tile_chunk_params(&geom, 0)?;
        let snap = self.doc.codec_snapshot();
        let layout = self.compute_chunk_layout(&geom, &snap, tw, rows, true, !snap.read_mode)?;
        Ok(layout.expected_decoded_bytes as u64)
    }

    /// Computes total strip count for the current directory (`TIFFNumberOfStrips`).
    pub fn number_of_strips(&self) -> TiffResult<u32> {
        self.doc.geometry()?.number_of_strips()
    }

    /// Computes total tile count for the current directory (`TIFFNumberOfTiles`).
    pub fn number_of_tiles(&self) -> TiffResult<u32> {
        self.doc.geometry()?.number_of_tiles()
    }

    /// Returns codec-adjusted default `RowsPerStrip` (`TIFFDefaultStripSize`).
    pub fn default_strip_size(&self, request: u32) -> TiffResult<u32> {
        self.doc.default_strip_size(request)
    }

    /// Returns codec-adjusted default tile extents `(width, length)` (`TIFFDefaultTileSize`).
    pub fn default_tile_size(&self, width: u32, length: u32) -> TiffResult<(u32, u32)> {
        self.doc.default_tile_size(width, length)
    }

    // =========================================================================
    // Raw Strile I/O
    // =========================================================================

    /// Reads raw compressed bytes of `strip` into `out`, returning bytes read (`0` on sparse/empty).
    pub fn read_raw_strip(&mut self, strip: u32, out: &mut [u8]) -> TiffResult<usize> {
        let _ = self.prepare_strile_io(false, strip, false)?;
        self.read_raw_strile_into(strip, out)
    }

    /// Writes raw pre-compressed `data` for `strip` and updates `StripOffsets`/`StripByteCounts`.
    pub fn write_raw_strip(&mut self, strip: u32, data: &[u8]) -> TiffResult<()> {
        self.require_writable()?;
        if self.doc.is_tiled() {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_STRIPOFFSETS,
                message: "Cannot write strips to a tiled image".into(),
            });
        }
        let geom = self.doc.geometry()?;
        let n_strips = geom.number_of_strips()?;
        let target_strips = if strip >= n_strips {
            if geom.planar_config == PLANARCONFIG_SEPARATE || strip >= 0x1000_0000 {
                return Err(TiffError::InvalidArgument {
                    module: PIPELINE_MODULE.into(),
                    fmt: "Strip index out of range in %s",
                });
            }
            strip + 1
        } else {
            n_strips
        };
        self.flush_dirty_write_scanline()?;
        self.write_raw_strile_slot(target_strips, strip, data)
    }

    /// Reads raw compressed bytes of `tile` into `out`, returning bytes read (`0` on sparse/empty).
    pub fn read_raw_tile(&mut self, tile: u32, out: &mut [u8]) -> TiffResult<usize> {
        let _ = self.prepare_strile_io(true, tile, false)?;
        self.read_raw_strile_into(tile, out)
    }

    /// Writes raw pre-compressed `data` for `tile` and updates `TileOffsets`/`TileByteCounts`.
    pub fn write_raw_tile(&mut self, tile: u32, data: &[u8]) -> TiffResult<()> {
        let (_, n_tiles) = self.prepare_strile_io(true, tile, true)?;
        self.write_raw_strile_slot(n_tiles, tile, data)
    }

    // =========================================================================
    // Encoded Strile I/O
    // =========================================================================

    /// Reads and decodes `strip` (applying codec, `FillOrder`, `Predictor`, and byte-swapping) into
    /// `out`, clamping smaller caller buffers when supported by the codec, and returning decoded
    /// bytes written.
    pub fn read_encoded_strip(&mut self, strip: u32, out: &mut [u8]) -> TiffResult<usize> {
        let (geom, _) = self.prepare_strile_io(false, strip, false)?;
        self.read_encoded_strip_internal(&geom, strip, out)
    }

    fn read_encoded_strip_internal(
        &mut self,
        geom: &ImageGeometry,
        strip: u32,
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let (rows, sample) = Self::strip_rows_and_sample(geom, strip);
        let (snap, layout, caps) = self.prepare_chunk_io(geom, geom.width, rows, false, false)?;
        self.decode_chunk_with_partial_fallback(
            (strip, sample),
            (geom.width, rows),
            (&snap, &layout, caps),
            "Strip decode",
            DecodeSource::Strile,
            out,
        )
    }

    /// Encodes `data` (applying byte-swapping, `Predictor`, codec compression, and `FillOrder`),
    /// writes it to the stream, and updates `StripOffsets` / `StripByteCounts`.
    pub fn write_encoded_strip(&mut self, strip: u32, data: &[u8]) -> TiffResult<()> {
        let (geom, n_strips) = self.prepare_strile_io(false, strip, true)?;
        self.write_encoded_strip_internal(&geom, n_strips, strip, data)
    }

    fn write_encoded_strip_internal(
        &mut self,
        geom: &ImageGeometry,
        n_strips: u32,
        strip: u32,
        data: &[u8],
    ) -> TiffResult<()> {
        let (nominal_rows, sample) = Self::strip_rows_and_sample(geom, strip);
        let (snap, layout, caps) = self.prepare_chunk_io(geom, geom.width, nominal_rows, false, true)?;
        self.write_encoded_chunk_padded(
            (n_strips, strip, sample),
            (geom.width, nominal_rows),
            (&snap, &layout, caps),
            "Strip",
            data,
        )
    }

    /// Reads and decodes `tile` into `out`, clamping smaller caller buffers (via codec partial
    /// decode or tracked scratch fallback) and returning decoded bytes written.
    pub fn read_encoded_tile(&mut self, tile: u32, out: &mut [u8]) -> TiffResult<usize> {
        let (geom, _) = self.prepare_strile_io(true, tile, false)?;
        let (tw, rows, sample) = Self::tile_chunk_params(&geom, tile)?;
        let (snap, layout, caps) = self.prepare_chunk_io(&geom, tw, rows, true, false)?;
        self.decode_chunk_with_partial_fallback(
            (tile, sample),
            (tw, rows),
            (&snap, &layout, caps),
            "Tile decode",
            DecodeSource::Strile,
            out,
        )
    }

    /// Decodes caller-supplied raw compressed bytes in `inbuf` for `strile` into `outbuf`
    /// without consulting strile offset/byte-count arrays (`TIFFReadFromUserBuffer`).
    ///
    /// If the active codec does not handle `FillOrder` natively and `FillOrder = LSB2MSB`, bits in
    /// `inbuf` are reversed before decoding and restored afterward on both success and error.
    /// `outbuf` is zero-filled whenever an error occurs.
    pub fn read_from_user_buffer(
        &mut self,
        strile: u32,
        inbuf: &mut [u8],
        outbuf: &mut [u8],
    ) -> TiffResult<usize> {
        let res = (|| -> TiffResult<usize> {
            let is_tiled = self.doc.is_tiled();
            let (geom, _) = self.prepare_strile_io(is_tiled, strile, false)?;
            let (chunk_width, rows, sample) = if is_tiled {
                Self::tile_chunk_params(&geom, strile)?
            } else {
                let (rows, sample) = Self::strip_rows_and_sample(&geom, strile);
                (geom.width, rows, sample)
            };
            let (snap, layout, caps) =
                self.prepare_chunk_io(&geom, chunk_width, rows, is_tiled, false)?;
            let label = if is_tiled { "Tile decode" } else { "Strip decode" };
            self.decode_chunk_with_partial_fallback(
                (strile, sample),
                (chunk_width, rows),
                (&snap, &layout, caps),
                label,
                DecodeSource::UserBuffer(inbuf),
                outbuf,
            )
        })();
        if res.is_err() {
            outbuf.fill(0);
        }
        res
    }

    fn write_encoded_chunk_padded(
        &mut self,
        target: (u32, u32, u16),
        dims: (u32, u32),
        ctx: (&CodecDirSnapshot, &UserChunkLayout, CodecCaps),
        label: &str,
        data: &[u8],
    ) -> TiffResult<()> {
        let (n_striles, strile, sample) = target;
        let (chunk_width, rows) = dims;
        let (snap, layout, caps) = ctx;
        if data.is_empty() {
            return Err(TiffError::Codec {
                scheme: snap.compression,
                message: format!(
                    "{label} encode input is empty (expected {} bytes)",
                    layout.expected_decoded_bytes
                ),
            });
        }
        let expected = layout.expected_decoded_bytes;
        let chunk = ChunkInfo::from_snapshot(
            u64::from(strile),
            snap,
            chunk_width,
            rows,
            layout.row_bytes,
            expected,
            0,
        );
        if data.len() >= expected {
            return self.write_encoded_chunk(
                n_striles,
                strile,
                sample,
                snap,
                &chunk,
                caps,
                &data[..expected],
            );
        }
        let mut padded = self
            .doc
            .tracker_mut()
            .alloc_bytes(expected as isize, PIPELINE_MODULE)?;
        padded[..data.len()].copy_from_slice(data);
        let res = self.write_encoded_chunk(n_striles, strile, sample, snap, &chunk, caps, &padded);
        self.doc.tracker_mut().free_vec_bytes(padded);
        res
    }

    /// Encodes `data` for `tile`, writes it to the stream, and updates `TileOffsets`/`TileByteCounts`.
    pub fn write_encoded_tile(&mut self, tile: u32, data: &[u8]) -> TiffResult<()> {
        let (geom, n_tiles) = self.prepare_strile_io(true, tile, true)?;
        let (tw, rows, sample) = Self::tile_chunk_params(&geom, tile)?;
        let (snap, layout, caps) = self.prepare_chunk_io(&geom, tw, rows, true, true)?;
        self.write_encoded_chunk_padded(
            (n_tiles, tile, sample),
            (tw, rows),
            (&snap, &layout, caps),
            "Tile",
            data,
        )
    }

    // =========================================================================
    // Stateful Scanline & Spatial Tile APIs
    // =========================================================================

    /// Reads one scanline `(row, sample)` into `out`, caching the decoded parent strip across
    /// consecutive scanline reads (`TIFFReadScanline`) and delivering valid leading rows on
    /// partially truncated strips.
    pub fn read_scanline(&mut self, row: u32, sample: u16, out: &mut [u8]) -> TiffResult<usize> {
        let (geom, plane, strip) = self.prepare_scanline_target(row, sample, None)?;
        let compression = self.doc.codec_snapshot().compression;
        let sb = self.ensure_scanline_cache(&geom, row, strip, plane, false)?;
        Self::check_decode_out_len(compression, "Scanline output", out.len(), sb.row_bytes)?;
        let (start, end) = sb.row_range(row, "TIFFReadScanline")?;
        out[..sb.row_bytes].copy_from_slice(&sb.buf[start..end]);
        Ok(sb.row_bytes)
    }

    /// Writes one scanline `(row, sample)` from `buf`, buffering per strip and automatically
    /// flushing on strip transitions or [`Self::flush_data`] (`TIFFWriteScanline`).
    pub fn write_scanline(&mut self, row: u32, sample: u16, buf: &[u8]) -> TiffResult<()> {
        let (geom, plane, strip) = self.prepare_scanline_target(row, sample, Some(buf.len()))?;
        let compression = self.doc.codec_snapshot().compression;
        let sb = self.ensure_scanline_cache(&geom, row, strip, plane, true)?;
        Self::check_decode_out_len(compression, "Scanline input", buf.len(), sb.row_bytes)?;
        let (start, end) = sb.row_range(row, "TIFFWriteScanline")?;
        sb.buf[start..end].copy_from_slice(&buf[..sb.row_bytes]);
        sb.dirty = true;
        self.doc.mark_encode_dirty();
        Ok(())
    }

    /// Reads and decodes the tile covering spatial pixel coordinate `(x, y, z, sample)`
    /// (`TIFFReadTile`).
    pub fn read_tile(
        &mut self,
        x: u32,
        y: u32,
        z: u32,
        sample: u16,
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let tile = self.resolve_spatial_tile(x, y, z, sample, false)?;
        self.read_encoded_tile(tile, out)
    }

    /// Encodes and writes a tile covering spatial pixel coordinate `(x, y, z, sample)`
    /// (`TIFFWriteTile`).
    pub fn write_tile(
        &mut self,
        x: u32,
        y: u32,
        z: u32,
        sample: u16,
        buf: &[u8],
    ) -> TiffResult<()> {
        let tile = self.resolve_spatial_tile(x, y, z, sample, true)?;
        self.write_encoded_tile(tile, buf)
    }

    // =========================================================================
    // Internal Codec Adapter Access
    // =========================================================================

    fn unconfigured_codec_error(&self, scheme: u16) -> TiffError {
        let name = match self.registry.find_codec(scheme) {
            Some(info) => info.name.into_owned(),
            None => format!("scheme {scheme}"),
        };
        TiffError::Unsupported(format!("{name} compression support is not configured"))
    }

    fn sync_adapter_settings(&mut self) {
        let tracker_template = AllocTracker::new(self.doc.options());
        let max_ratio_override = self.max_ratio_override;
        let hooks = self.doc.codec_hooks_mut();
        if let Some(adapter) = hooks
            .as_any_mut()
            .and_then(|a| a.downcast_mut::<CodecHooksAdapter>())
        {
            adapter.set_tracker(tracker_template);
            if let Some(max_ratio) = max_ratio_override {
                adapter.inner_mut().set_max_ratio(max_ratio);
            }
        }
    }

    fn sync_adapter_settings_and_tags(&mut self) {
        self.sync_adapter_settings();
        let mut replay: Vec<(u32, CodecFieldVal)> = {
            let codec_fields = self.doc.codec_hooks().codec_fields();
            let reg = self.doc.registry();
            self.doc
                .current_dir()
                .tags()
                .iter()
                .filter(|(&t, _)| should_sync_codec_tag(t, codec_fields))
                .filter_map(|(&t, val)| {
                    if t == TIFFTAG_BITSPERSAMPLE {
                        return val
                            .as_u16()
                            .or_else(|| val.as_u16_slice().and_then(|s| s.first().copied()))
                            .map(|b| (t, CodecFieldVal::U16(b)));
                    }
                    let hint = codec_fields
                        .iter()
                        .find(|d| d.tag == t)
                        .or_else(|| reg.field_with_tag(t))
                        .map(|d| d.set_get_type);
                    CodecFieldVal::from_tag_value(val, hint).map(|cv| (t, cv))
                })
                .collect()
        };
        // Replay pseudo-tags (`> u16::MAX`) before persistent real tags (`<= u16::MAX`) so
        // authoritative directory tags (such as `LercParameters`) take precedence over stale
        // pseudo-tags.
        replay.sort_by_key(|(t, _)| (*t <= u32::from(u16::MAX), *t));
        let mut warnings = Vec::new();
        {
            let hooks = self.doc.codec_hooks_mut();
            for (tag, cv) in replay {
                if let Err(err) = hooks.vset_field(tag, cv) {
                    warnings.push(Diagnostic::warning(
                        PIPELINE_MODULE,
                        "Ignoring invalid codec tag %u during directory sync: %s",
                        vec![DiagArg::U32(tag), DiagArg::Str(err.to_string())],
                    ));
                }
            }
        }
        if !warnings.is_empty() {
            let handler = self.doc.diagnostic_handler();
            for diag in &warnings {
                handler.emit(diag);
            }
        }
    }

    fn query_codec_caps(&self) -> TiffResult<CodecCaps> {
        let hooks = self.doc.codec_hooks();
        if let Some(adapter) = hooks
            .as_any()
            .and_then(|a| a.downcast_ref::<CodecHooksAdapter>())
        {
            Ok(codec_caps_from(adapter.inner()))
        } else {
            Err(self.unconfigured_codec_error(hooks.scheme()))
        }
    }

    fn query_user_layout(
        &self,
        snap: &CodecDirSnapshot,
        width: u32,
        rows: u32,
        is_encode: bool,
    ) -> TiffResult<Option<UserChunkLayout>> {
        let hooks = self.doc.codec_hooks();
        if let Some(adapter) = hooks
            .as_any()
            .and_then(|a| a.downcast_ref::<CodecHooksAdapter>())
        {
            adapter.inner().user_layout(snap, width, rows, is_encode)
        } else {
            Ok(None)
        }
    }

    fn with_adapter_mut(
        &mut self,
        scheme: u16,
        f: &mut dyn FnMut(&mut CodecHooksAdapter, &mut dyn CodecIoContext) -> TiffResult<usize>,
    ) -> TiffResult<usize> {
        let scheme_err = self.unconfigured_codec_error(scheme);
        self.doc.with_codec_hooks_and_io(|hooks, io_ctx| {
            let Some(adapter) = hooks
                .as_any_mut()
                .and_then(|a| a.downcast_mut::<CodecHooksAdapter>())
            else {
                return Err(scheme_err);
            };
            f(adapter, io_ctx)
        })
    }

    fn is_direct_fast(&self, caps: CodecCaps, snap: &CodecDirSnapshot, chunk: &ChunkInfo) -> bool {
        caps.supports_direct_raw_io
            && !(self.doc.is_byte_swapped() && chunk.bits_per_sample > 8)
            && snap.fill_order == FILLORDER_MSB2LSB
            && !caps.applies_generic_predictor
    }

    fn ensure_decode_ready(&mut self) -> TiffResult<CodecCaps> {
        if self.setup_state == CodecSetupState::Decode {
            return self.query_codec_caps();
        }
        self.setup_state = CodecSetupState::Unset;
        let snap = self.doc.codec_snapshot();
        let max_ratio_override = self.max_ratio_override;
        self.with_adapter_mut(snap.compression, &mut |adapter, io_ctx| {
            if let Some(max_ratio) = max_ratio_override {
                adapter.inner_mut().set_max_ratio(max_ratio);
            }
            adapter.inner_mut().setup_decode(&snap, io_ctx)?;
            Ok(0)
        })?;
        let caps = self.query_codec_caps()?;
        self.setup_state = CodecSetupState::Decode;
        Ok(caps)
    }

    fn ensure_encode_ready(&mut self) -> TiffResult<CodecCaps> {
        if self.setup_state == CodecSetupState::Encode {
            return self.query_codec_caps();
        }
        self.setup_state = CodecSetupState::Unset;
        let snap = self.doc.codec_snapshot();
        self.with_adapter_mut(snap.compression, &mut |adapter, _io_ctx| {
            adapter.inner_mut().setup_encode(&snap)?;
            Ok(0)
        })?;
        let caps = self.query_codec_caps()?;
        self.setup_state = CodecSetupState::Encode;
        Ok(caps)
    }

    // =========================================================================
    // Internal Helpers
    // =========================================================================

    fn prepare_strile_io(
        &mut self,
        is_tiled_api: bool,
        strile: u32,
        is_write: bool,
    ) -> TiffResult<(ImageGeometry, u32)> {
        if is_write {
            self.require_writable()?;
        }
        if self.doc.is_tiled() != is_tiled_api {
            let (tag, msg) = if is_tiled_api {
                (
                    TIFFTAG_TILEOFFSETS,
                    if is_write {
                        "Cannot write tiles to a stripped image"
                    } else {
                        "Cannot read tiles from a stripped image"
                    },
                )
            } else {
                (
                    TIFFTAG_STRIPOFFSETS,
                    if is_write {
                        "Cannot write strips to a tiled image"
                    } else {
                        "Cannot read strips from a tiled image"
                    },
                )
            };
            return Err(TiffError::InvalidTagValue {
                tag,
                message: msg.into(),
            });
        }
        let geom = self.doc.geometry()?;
        let (n_striles, oob_fmt) = if is_tiled_api {
            (geom.number_of_tiles()?, "Tile index out of range in %s")
        } else {
            (geom.number_of_strips()?, "Strip index out of range in %s")
        };
        if strile >= n_striles {
            return Err(TiffError::InvalidArgument {
                module: PIPELINE_MODULE.into(),
                fmt: oob_fmt,
            });
        }
        self.flush_dirty_write_scanline()?;
        Ok((geom, n_striles))
    }

    fn prepare_chunk_io(
        &mut self,
        geom: &ImageGeometry,
        chunk_width: u32,
        rows: u32,
        is_tiled: bool,
        is_encode: bool,
    ) -> TiffResult<(CodecDirSnapshot, UserChunkLayout, CodecCaps)> {
        let caps = if is_encode {
            self.ensure_encode_ready()?
        } else {
            self.ensure_decode_ready()?
        };
        let mut snap = self.doc.codec_snapshot();
        let layout =
            self.compute_chunk_layout(geom, &snap, chunk_width, rows, is_tiled, is_encode)?;
        snap.bits_per_sample = layout.bits_per_sample;
        snap.sample_format = layout.sample_format;
        Ok((snap, layout, caps))
    }

    fn resolve_decode_plan(
        &self,
        snap: &CodecDirSnapshot,
        layout: &UserChunkLayout,
        caps: CodecCaps,
        label: &str,
        out_len: usize,
    ) -> TiffResult<DecodePlan> {
        let expected = layout.expected_decoded_bytes;
        if expected > 0 && out_len == 0 {
            return Err(Self::decode_too_small_err(
                snap.compression,
                label,
                0,
                expected,
            ));
        }
        if out_len >= expected {
            return Ok(DecodePlan::Direct(expected));
        }
        let row_bytes = checked_usize_from_u64(layout.row_bytes, PIPELINE_MODULE)?;
        #[allow(clippy::manual_is_multiple_of)]
        let predictor_unaligned = caps.applies_generic_predictor
            && snap.predictor != PREDICTOR_NONE
            && row_bytes > 0
            && out_len % row_bytes != 0;
        #[allow(clippy::manual_is_multiple_of)]
        let swab_unaligned = self.doc.is_byte_swapped()
            && !caps.native_endian_user_buf
            && matches!(snap.bits_per_sample, 16 | 24 | 32 | 64 | 128)
            && out_len % usize::from(snap.bits_per_sample / 8) != 0;
        if caps.supports_partial_decode && !predictor_unaligned && !swab_unaligned {
            Ok(DecodePlan::Direct(out_len))
        } else {
            Ok(DecodePlan::ScratchFull(expected))
        }
    }

    fn decode_user_buffer_slice(
        &mut self,
        target: (u32, u16),
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        caps: CodecCaps,
        inbuf: &mut [u8],
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let (strile, sample) = target;
        let reverse_fill = !caps.handles_fill_order && snap.fill_order == FILLORDER_LSB2MSB;
        if reverse_fill {
            reverse_bits(inbuf);
        }
        let decode_res =
            self.decode_compressed_slice(strile, sample, snap, chunk, caps, inbuf, out);
        if reverse_fill {
            reverse_bits(inbuf);
        }
        decode_res
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_decode_target(
        &mut self,
        target: (u32, u16),
        dims: (u32, u32),
        snap: &CodecDirSnapshot,
        row_bytes: u64,
        target_len: usize,
        caps: CodecCaps,
        raw_loc: Option<(u64, usize)>,
        source: DecodeSource<'_>,
        dst: &mut [u8],
    ) -> TiffResult<usize> {
        let (strile, sample) = target;
        let (chunk_width, rows) = dims;
        let chunk = ChunkInfo::from_snapshot(
            u64::from(strile),
            snap,
            chunk_width,
            rows,
            row_bytes,
            target_len,
            0,
        );
        match source {
            DecodeSource::Strile => self.read_encoded_chunk_validated(
                strile,
                sample,
                snap,
                &chunk,
                caps,
                raw_loc.expect("validated strile location"),
                dst,
            ),
            DecodeSource::UserBuffer(inbuf) => {
                self.decode_user_buffer_slice(target, snap, &chunk, caps, inbuf, dst)
            }
        }
    }

    fn decode_chunk_with_partial_fallback(
        &mut self,
        target: (u32, u16),
        dims: (u32, u32),
        ctx: (&CodecDirSnapshot, &UserChunkLayout, CodecCaps),
        label: &str,
        source: DecodeSource<'_>,
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let (strile, _) = target;
        let (snap, layout, caps) = ctx;
        let expected = layout.expected_decoded_bytes;
        let plan = self.resolve_decode_plan(snap, layout, caps, label, out.len())?;

        // Check bomb guard and strile bounds against the full `expected` chunk size before
        // decoding or allocating scratch so compression bombs cannot bypass via small `out`.
        let raw_loc = match &source {
            DecodeSource::Strile => Some(self.validate_read_strile(strile, snap.is_tiled, expected)?),
            DecodeSource::UserBuffer(inbuf) => {
                self.guard.check_output(inbuf.len(), expected as u64)?;
                None
            }
        };

        match plan {
            DecodePlan::Direct(target_len) => self.execute_decode_target(
                target,
                dims,
                snap,
                layout.row_bytes,
                target_len,
                caps,
                raw_loc,
                source,
                out,
            ),
            DecodePlan::ScratchFull(full_len) => {
                let mut full = self
                    .doc
                    .tracker_mut()
                    .alloc_bytes(full_len as isize, PIPELINE_MODULE)?;
                let res = self.execute_decode_target(
                    target,
                    dims,
                    snap,
                    layout.row_bytes,
                    full_len,
                    caps,
                    raw_loc,
                    source,
                    &mut full[..full_len],
                );
                match res {
                    Ok(decoded) => {
                        let copy_len = out.len().min(decoded);
                        out[..copy_len].copy_from_slice(&full[..copy_len]);
                        self.doc.tracker_mut().free_vec_bytes(full);
                        Ok(copy_len)
                    }
                    Err(err) => {
                        self.doc.tracker_mut().free_vec_bytes(full);
                        out.fill(0);
                        Err(err)
                    }
                }
            }
        }
    }

    fn decode_too_small_err(scheme: u16, label: &str, got: usize, need: usize) -> TiffError {
        TiffError::Codec {
            scheme,
            message: format!("{label} buffer too small: need {need} bytes, got {got}"),
        }
    }

    fn check_decode_out_len(
        scheme: u16,
        label: &str,
        got: usize,
        need: usize,
    ) -> TiffResult<()> {
        if got < need {
            return Err(Self::decode_too_small_err(scheme, label, got, need));
        }
        Ok(())
    }

    fn tile_chunk_params(geom: &ImageGeometry, tile: u32) -> TiffResult<(u32, u32, u16)> {
        let (tw, tl, td) = Self::tile_extents(geom)?;
        let rows = checked_mul_u32(tl, td, PIPELINE_MODULE)?;
        let sample = Self::tile_sample(geom, tile, tw, tl, td);
        Ok((tw, rows, sample))
    }

    fn prepare_scanline_target(
        &mut self,
        row: u32,
        sample: u16,
        write_buf_len: Option<usize>,
    ) -> TiffResult<(ImageGeometry, u16, u32)> {
        let is_write = write_buf_len.is_some();
        let module = if is_write {
            self.require_writable()?;
            "TIFFWriteScanline"
        } else {
            "TIFFReadScanline"
        };
        if self.doc.is_tiled() {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_STRIPOFFSETS,
                message: if is_write {
                    "Cannot write scanlines to a tiled image"
                } else {
                    "Cannot read scanlines from a tiled image"
                }
                .into(),
            });
        }
        let mut geom = self.doc.geometry()?;
        let plane = Self::normalize_plane(&geom, sample, module)?;
        if row >= geom.length {
            let Some(buf_len) = write_buf_len.filter(|_| geom.planar_config != PLANARCONFIG_SEPARATE)
            else {
                return Err(TiffError::InvalidArgument {
                    module: module.into(),
                    fmt: "Row out of range in %s",
                });
            };
            let snap = self.doc.codec_snapshot();
            let layout = self.compute_chunk_layout(&geom, &snap, geom.width, 1, false, true)?;
            let row_bytes = checked_usize_from_u64(layout.row_bytes, module)?;
            Self::check_decode_out_len(snap.compression, "Scanline input", buf_len, row_bytes)?;
            let new_length = row.checked_add(1).ok_or_else(|| TiffError::InvalidArgument {
                module: module.into(),
                fmt: "Row out of range in %s",
            })?;
            geom.length = new_length;
            let n_strips = geom.number_of_strips()?;
            self.doc
                .set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![new_length]))?;
            self.doc.ensure_strile_count(n_strips as usize)?;
        }
        let strip = geom.compute_strip(row, plane)?;
        Ok((geom, plane, strip))
    }

    fn ensure_scanline_cache(
        &mut self,
        geom: &ImageGeometry,
        row: u32,
        strip: u32,
        plane: u16,
        is_write: bool,
    ) -> TiffResult<&mut ScanlineBuffer> {
        let cached_matches = self
            .scanline_buf
            .as_ref()
            .is_some_and(|sb| sb.is_write == is_write && sb.strip == strip && sb.plane == plane);
        if cached_matches {
            if is_write {
                let (rows_in_strip, _) = Self::strip_rows_and_sample(geom, strip);
                let (_, layout, _) =
                    self.prepare_chunk_io(geom, geom.width, rows_in_strip, false, true)?;
                let target_len = layout.expected_decoded_bytes;
                let mut sb = self.scanline_buf.take().expect("scanline cache matches");
                if sb.buf.len() < target_len {
                    let res = self.doc.tracker_mut().realloc_bytes(
                        &mut sb.buf,
                        sb.tracked_bytes,
                        target_len as isize,
                        "TIFFWriteScanline",
                    );
                    if let Ok(new_tracked) = res {
                        sb.tracked_bytes = new_tracked;
                    }
                    self.scanline_buf = Some(sb);
                    let _ = res?;
                } else {
                    self.scanline_buf = Some(sb);
                }
            }
            return Ok(self.scanline_buf.as_mut().expect("scanline cache matches"));
        }

        let module = if is_write {
            "TIFFWriteScanline"
        } else {
            "TIFFReadScanline"
        };
        self.flush_dirty_write_scanline()?;

        let is_separate = geom.planar_config == PLANARCONFIG_SEPARATE;
        if is_write && is_separate && self.flushed_scanline_strips.contains(&strip) {
            return Err(TiffError::Codec {
                scheme: self.doc.codec_hooks().scheme(),
                message: "Compression algorithm does not support random access".into(),
            });
        }

        let (rows_in_strip, _) = Self::strip_rows_and_sample(geom, strip);
        let rps = Self::effective_rps(geom);
        let strip_start_row = (row / rps) * rps;

        let (_, layout, caps) =
            self.prepare_chunk_io(geom, geom.width, rows_in_strip, false, is_write)?;
        let row_bytes = checked_usize_from_u64(layout.row_bytes, module)?;

        if !is_write {
            self.validate_read_strile(strip, false, layout.expected_decoded_bytes)?;
        }

        let before = self.doc.tracker().current_cumulated();
        let mut strip_buf = self
            .doc
            .tracker_mut()
            .alloc_bytes(layout.expected_decoded_bytes as isize, module)?;
        let tracked = temp_tracked_delta(self.doc.tracker(), before);

        let mut trunc = None;
        if !is_write {
            if let Err(err) = self.read_encoded_strip_internal(geom, strip, &mut strip_buf) {
                let recovered = self.try_recover_truncated_scanlines(
                    geom,
                    strip,
                    rows_in_strip,
                    row_bytes,
                    caps,
                    &mut strip_buf,
                );
                if recovered > 0 {
                    let good_bytes = (recovered as usize).saturating_mul(row_bytes);
                    if good_bytes < strip_buf.len() {
                        strip_buf[good_bytes..].fill(0);
                    }
                    trunc = Some((recovered, err));
                } else {
                    self.doc.tracker_mut().record_free(tracked);
                    return Err(err);
                }
            }
        }
        Ok(self.scanline_buf.insert(ScanlineBuffer {
            strip,
            plane,
            is_write,
            is_separate,
            row_bytes,
            strip_start_row,
            trunc,
            dirty: false,
            buf: strip_buf,
            tracked_bytes: tracked,
        }))
    }

    fn try_recover_truncated_scanlines(
        &mut self,
        geom: &ImageGeometry,
        strip: u32,
        rows_in_strip: u32,
        row_bytes: usize,
        caps: CodecCaps,
        strip_buf: &mut [u8],
    ) -> u32 {
        if !caps.supports_partial_decode || rows_in_strip <= 1 || row_bytes == 0 {
            return 0;
        }
        let mut lo = 0_u32;
        let mut hi = rows_in_strip - 1;
        let mut last_probe_ok = false;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            let want = (mid as usize).saturating_mul(row_bytes);
            if want <= strip_buf.len()
                && self
                    .read_encoded_strip_internal(geom, strip, &mut strip_buf[..want])
                    .is_ok()
            {
                lo = mid;
                last_probe_ok = true;
            } else {
                hi = mid - 1;
                last_probe_ok = false;
            }
        }
        // A failing higher probe zeros `strip_buf[..want]`; re-decode `lo` rows when needed.
        if lo > 0 && !last_probe_ok {
            let want = (lo as usize).saturating_mul(row_bytes);
            let _ = self.read_encoded_strip_internal(geom, strip, &mut strip_buf[..want]);
        }
        lo
    }

    fn resolve_spatial_tile(
        &self,
        x: u32,
        y: u32,
        z: u32,
        sample: u16,
        is_write: bool,
    ) -> TiffResult<u32> {
        if is_write {
            self.require_writable()?;
        }
        if !self.doc.is_tiled() {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_TILEOFFSETS,
                message: if is_write {
                    "Cannot write tiles to a stripped image"
                } else {
                    "Cannot read tiles from a stripped image"
                }
                .into(),
            });
        }
        let geom = self.doc.geometry()?;
        geom.check_tile(x, y, z, sample)?;
        geom.compute_tile(x, y, z, sample)
    }

    fn require_writable(&self) -> TiffResult<()> {
        if !self.doc.mode().access.allows_write() {
            return Err(TiffError::Io {
                kind: std::io::ErrorKind::PermissionDenied,
                message: "Cannot write to a read-only TIFF document".into(),
            });
        }
        Ok(())
    }

    fn normalize_plane(geom: &ImageGeometry, sample: u16, module: &'static str) -> TiffResult<u16> {
        if geom.planar_config == PLANARCONFIG_SEPARATE {
            if sample >= geom.samples_per_pixel {
                return Err(TiffError::InvalidArgument {
                    module: module.into(),
                    fmt: "Sample index out of range in %s",
                });
            }
            Ok(sample)
        } else {
            Ok(0)
        }
    }

    fn effective_rps(geom: &ImageGeometry) -> u32 {
        if geom.rows_per_strip == 0 || geom.rows_per_strip == u32::MAX {
            geom.length.max(1)
        } else {
            geom.rows_per_strip
        }
    }

    fn strip_rows_and_sample(geom: &ImageGeometry, strip: u32) -> (u32, u16) {
        let rps = Self::effective_rps(geom);
        let strips_per_plane = geom.length.div_ceil(rps).max(1);
        let strip_in_plane = strip % strips_per_plane;
        let sample = if geom.planar_config == PLANARCONFIG_SEPARATE {
            (strip / strips_per_plane) as u16
        } else {
            0
        };
        let start_row = strip_in_plane.saturating_mul(rps);
        let rows = geom.length.saturating_sub(start_row).min(rps);
        (rows, sample)
    }

    fn tile_extents(geom: &ImageGeometry) -> TiffResult<(u32, u32, u32)> {
        let (tw, tl, td) = if geom.tile_width == 0 && geom.tile_length == 0 {
            let eff_tl = if geom.rows_per_strip == 0 {
                0
            } else {
                geom.rows_per_strip.min(geom.length)
            };
            (geom.width, eff_tl, geom.tile_depth)
        } else {
            (geom.tile_width, geom.tile_length, geom.tile_depth)
        };
        if tw == 0 || tl == 0 || td == 0 {
            return Err(TiffError::InvalidArgument {
                module: PIPELINE_MODULE.into(),
                fmt: "Non-zero tile dimensions required in %s",
            });
        }
        Ok((tw, tl, td))
    }

    fn tile_sample(geom: &ImageGeometry, tile: u32, tw: u32, tl: u32, td: u32) -> u16 {
        if geom.planar_config != PLANARCONFIG_SEPARATE {
            return 0;
        }
        let dz = geom.image_depth.max(1);
        let tiles_across = geom.width.div_ceil(tw);
        let tiles_down = geom.length.div_ceil(tl);
        let tiles_deep = dz.div_ceil(td);
        let tiles_per_plane = tiles_across
            .saturating_mul(tiles_down)
            .saturating_mul(tiles_deep)
            .max(1);
        (tile / tiles_per_plane) as u16
    }

    fn release_scratch_buffers(&mut self) {
        self.scratch_buf = Vec::new();
        self.compressed_buf = Vec::new();
    }

    fn reset_pipeline_cache(&mut self) {
        self.setup_state = CodecSetupState::Unset;
        self.flushed_scanline_strips.clear();
        self.release_scratch_buffers();
    }

    fn flush_dirty_write_scanline(&mut self) -> TiffResult<()> {
        let Some(sb) = self.scanline_buf.take() else {
            return Ok(());
        };
        if !sb.is_write || !sb.dirty {
            self.doc.tracker_mut().record_free(sb.tracked_bytes);
            return Ok(());
        }
        let res = (|| -> TiffResult<()> {
            let geom = self.doc.geometry()?;
            let n_strips = geom.number_of_strips()?;
            self.write_encoded_strip_internal(&geom, n_strips, sb.strip, &sb.buf)?;
            if sb.is_separate {
                self.flushed_scanline_strips.insert(sb.strip);
            }
            Ok(())
        })();
        self.doc.tracker_mut().record_free(sb.tracked_bytes);
        drop(sb);
        res
    }

    fn prepare_dir_switch(&mut self) -> TiffResult<()> {
        self.flush_data()?;
        self.reset_pipeline_cache();
        Ok(())
    }

    fn compute_chunk_layout(
        &self,
        geom: &ImageGeometry,
        snap: &CodecDirSnapshot,
        chunk_width: u32,
        rows: u32,
        is_tiled_chunk: bool,
        is_encode: bool,
    ) -> TiffResult<UserChunkLayout> {
        if let Some(custom) = self.query_user_layout(snap, chunk_width, rows, is_encode)? {
            let _ = checked_usize_from_u64(custom.row_bytes, PIPELINE_MODULE)?;
            if custom.expected_decoded_bytes > TIFF_TMSIZE_T_MAX {
                return Err(TiffError::integer_overflow(PIPELINE_MODULE.to_owned()));
            }
            return Ok(custom);
        }

        let (row_bytes, total) = if is_tiled_chunk {
            (
                geom.tile_row_size64()?,
                geom.vtile_size64_upsampled(rows, snap.is_upsampled)?,
            )
        } else {
            (
                geom.scanline_size64_upsampled(snap.is_upsampled)?,
                geom.vstrip_size64_upsampled(rows, snap.is_upsampled)?,
            )
        };
        let expected = checked_usize_from_u64(total, PIPELINE_MODULE)?;
        Ok(UserChunkLayout {
            row_bytes,
            expected_decoded_bytes: expected,
            bits_per_sample: snap.bits_per_sample,
            sample_format: snap.sample_format,
        })
    }

    fn read_raw_strile_into(&mut self, strile: u32, out: &mut [u8]) -> TiffResult<usize> {
        let offset = self.doc.get_strile_offset_with_err(strile)?;
        let byte_count = self.doc.get_strile_byte_count_with_err(strile)?;
        if byte_count == 0 || offset == 0 {
            return Ok(0);
        }
        let needed = checked_usize_from_u64(byte_count, PIPELINE_MODULE)?;
        if out.len() < needed {
            return Err(TiffError::Codec {
                scheme: self.doc.codec_hooks().scheme(),
                message: format!(
                    "Raw strile buffer too small: need {needed} bytes, got {}",
                    out.len()
                ),
            });
        }
        let io_size = self.doc.io_size()?;
        let end = checked_add_u64(offset, byte_count, PIPELINE_MODULE)?;
        if end > io_size {
            return Err(TiffError::Io {
                kind: std::io::ErrorKind::UnexpectedEof,
                message: format!(
                    "Truncated strile {strile}: range {offset}..{end} exceeds stream length {io_size}"
                ),
            });
        }
        self.doc.read_raw_at(offset, &mut out[..needed])?;
        Ok(needed)
    }

    fn validate_read_strile(
        &mut self,
        strile: u32,
        is_tiled: bool,
        target_len: usize,
    ) -> TiffResult<(u64, usize)> {
        let offset = self.doc.get_strile_offset_with_err(strile)?;
        let byte_count = self.doc.get_strile_byte_count_with_err(strile)?;
        if byte_count == 0 || offset == 0 {
            let msg = if is_tiled {
                format!("TIFFFillTile: Invalid tile byte count {byte_count}, tile {strile}")
            } else {
                format!("TIFFFillStrip: Invalid strip byte count {byte_count}, strip {strile}")
            };
            return Err(TiffError::Codec {
                scheme: self.doc.codec_hooks().scheme(),
                message: msg,
            });
        }
        let compressed_len = checked_usize_from_u64(byte_count, PIPELINE_MODULE)?;
        self.guard
            .check_output(compressed_len, target_len as u64)?;

        let io_size = self.doc.io_size()?;
        let end = checked_add_u64(offset, byte_count, PIPELINE_MODULE)?;
        if end > io_size {
            return Err(TiffError::Io {
                kind: std::io::ErrorKind::UnexpectedEof,
                message: format!(
                    "Truncated strile {strile}: range {offset}..{end} exceeds stream length {io_size}"
                ),
            });
        }
        Ok((offset, compressed_len))
    }

    #[allow(clippy::too_many_arguments)]
    fn decode_compressed_slice(
        &mut self,
        strile: u32,
        sample: u16,
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        caps: CodecCaps,
        compressed: &[u8],
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let target_len = chunk.expected_decoded_bytes;
        let max_ratio_override = self.max_ratio_override;
        let decode_res = (|| -> TiffResult<usize> {
            let decoded = self.with_adapter_mut(snap.compression, &mut |adapter, io_ctx| {
                if let Some(max_ratio) = max_ratio_override {
                    adapter.inner_mut().set_max_ratio(max_ratio);
                }
                invoke_codec_decode(
                    adapter.inner_mut(),
                    compressed,
                    &mut out[..target_len],
                    sample,
                    snap,
                    chunk,
                    io_ctx.tracker(),
                )
            })?;

            if decoded > target_len {
                return Err(TiffError::Codec {
                    scheme: snap.compression,
                    message: format!(
                        "Decoded byte count {decoded} exceeds target buffer length {target_len} for strile {strile}"
                    ),
                });
            }
            if target_len > 0 && decoded < target_len {
                out[decoded..target_len].fill(0);
                return Err(TiffError::Codec {
                    scheme: snap.compression,
                    message: format!(
                        "Short decoded strile {strile}: got {decoded} of {target_len} bytes"
                    ),
                });
            }

            if caps.applies_generic_predictor && snap.predictor != PREDICTOR_NONE {
                let pred_chunk = predictor_chunk(chunk, caps.native_endian_user_buf);
                let pred = PredictorContext::from_chunk(snap.predictor, &pred_chunk)?;
                pred.decode_chunk(&mut out[..decoded], self.doc.tracker_mut())?;
            } else if self.doc.is_byte_swapped() && !caps.native_endian_user_buf {
                swab_samples_in_place(&mut out[..decoded], chunk.bits_per_sample);
            }
            Ok(decoded)
        })();

        if decode_res.is_err() {
            out[..target_len].fill(0);
        }
        decode_res
    }

    fn read_encoded_chunk_inner(
        &mut self,
        target: (u32, u16),
        raw_loc: (u64, usize),
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        caps: CodecCaps,
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let (strile, sample) = target;
        let (offset, compressed_len) = raw_loc;
        let target_len = chunk.expected_decoded_bytes;
        let mut compressed = std::mem::take(&mut self.compressed_buf);
        compressed.clear();
        let alloc_res = (|| -> TiffResult<()> {
            self.doc.tracker().check_limit(compressed_len, PIPELINE_MODULE)?;
            compressed
                .try_reserve_exact(compressed_len)
                .map_err(|_| TiffError::out_of_memory(PIPELINE_MODULE, compressed_len))?;
            self.doc
                .tracker_mut()
                .record_alloc(compressed_len as isize, PIPELINE_MODULE)?;
            compressed.resize(compressed_len, 0);
            Ok(())
        })();
        if let Err(err) = alloc_res {
            cap_buffer_for_reuse(&mut compressed, self.doc.tracker(), 0);
            self.compressed_buf = compressed;
            return Err(err);
        }

        let decode_res = (|| -> TiffResult<usize> {
            self.doc.read_raw_at(offset, &mut compressed[..compressed_len])?;
            if !caps.handles_fill_order && snap.fill_order == FILLORDER_LSB2MSB {
                reverse_bits(&mut compressed[..compressed_len]);
            }
            self.decode_compressed_slice(
                strile,
                sample,
                snap,
                chunk,
                caps,
                &compressed[..compressed_len],
                out,
            )
        })();

        self.doc.tracker_mut().record_free(compressed_len);
        cap_buffer_for_reuse(&mut compressed, self.doc.tracker(), compressed_len);
        self.compressed_buf = compressed;

        if decode_res.is_err() {
            out[..target_len].fill(0);
        }
        decode_res
    }

    #[allow(clippy::too_many_arguments)]
    fn read_encoded_chunk_validated(
        &mut self,
        strile: u32,
        sample: u16,
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        caps: CodecCaps,
        raw_loc: (u64, usize),
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let target_len = chunk.expected_decoded_bytes;
        let (offset, compressed_len) = raw_loc;

        if self.is_direct_fast(caps, snap, chunk) {
            self.with_adapter_mut(snap.compression, &mut |adapter, _io_ctx| {
                adapter.inner_mut().pre_decode(sample, snap)?;
                Ok(0)
            })?;
            let to_read = compressed_len.min(target_len);
            if let Err(err) = self.doc.read_raw_at(offset, &mut out[..to_read]) {
                out[..target_len].fill(0);
                return Err(err);
            }
            if to_read < target_len {
                out[to_read..target_len].fill(0);
                return Err(TiffError::Codec {
                    scheme: snap.compression,
                    message: format!(
                        "DumpModeDecode: Not enough data for strile {strile}: got {to_read} of {target_len} bytes"
                    ),
                });
            }
            return Ok(target_len);
        }

        self.read_encoded_chunk_inner(
            (strile, sample),
            (offset, compressed_len),
            snap,
            chunk,
            caps,
            out,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn write_encoded_chunk(
        &mut self,
        n_striles: u32,
        strile: u32,
        sample: u16,
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        caps: CodecCaps,
        data: &[u8],
    ) -> TiffResult<()> {
        if self.is_direct_fast(caps, snap, chunk) {
            self.with_adapter_mut(snap.compression, &mut |adapter, _io_ctx| {
                adapter.inner_mut().pre_encode(sample, snap)?;
                Ok(0)
            })?;
            self.commit_strile_bytes(n_striles, strile, data)?;
            self.doc.mark_encode_dirty();
            return Ok(());
        }

        let before_temp = self.doc.tracker().current_cumulated();
        let mut scratch = std::mem::take(&mut self.scratch_buf);
        let mut compressed = std::mem::take(&mut self.compressed_buf);
        scratch.clear();
        compressed.clear();

        let is_byte_swapped = self.doc.is_byte_swapped();
        let encode_res = self.with_adapter_mut(snap.compression, &mut |adapter, io_ctx| {
            invoke_codec_encode(
                adapter.inner_mut(),
                sample,
                snap,
                chunk,
                data,
                is_byte_swapped,
                &mut scratch,
                &mut compressed,
                io_ctx.tracker(),
            )?;
            Ok(0)
        });

        cap_buffer_for_reuse(&mut scratch, self.doc.tracker(), data.len());
        self.scratch_buf = scratch;

        if let Err(err) = encode_res {
            cap_buffer_for_reuse(&mut compressed, self.doc.tracker(), 0);
            self.compressed_buf = compressed;
            let temp_delta = temp_tracked_delta(self.doc.tracker(), before_temp);
            self.doc.tracker_mut().record_free(temp_delta);
            return Err(err);
        }

        if !caps.handles_fill_order && snap.fill_order == FILLORDER_LSB2MSB {
            reverse_bits(&mut compressed);
        }

        let write_res = self.commit_strile_bytes(n_striles, strile, &compressed);
        let comp_len = compressed.len();

        cap_buffer_for_reuse(&mut compressed, self.doc.tracker(), comp_len);
        self.compressed_buf = compressed;
        let temp_delta = temp_tracked_delta(self.doc.tracker(), before_temp);
        self.doc.tracker_mut().record_free(temp_delta);

        write_res?;
        self.doc.mark_encode_dirty();
        Ok(())
    }

    fn lookup_prev_strile_slot(&mut self, strile: u32) -> TiffResult<(u64, u64)> {
        let dir = self.doc.current_dir();
        let idx = strile as usize;
        let has_off = dir.strip_offsets().is_some_and(|v| idx < v.len())
            || dir
                .strile_offsets_loc()
                .is_some_and(|l| u64::from(strile) < l.count);
        let has_cnt = dir.strip_byte_counts().is_some_and(|v| idx < v.len())
            || dir
                .strile_bytecounts_loc()
                .is_some_and(|l| u64::from(strile) < l.count);
        let prev_offset = if has_off {
            self.doc.get_strile_offset_with_err(strile)?
        } else {
            0
        };
        let prev_byte_count = if has_cnt {
            self.doc.get_strile_byte_count_with_err(strile)?
        } else {
            0
        };
        Ok((prev_offset, prev_byte_count))
    }

    fn commit_strile_bytes(
        &mut self,
        n_striles: u32,
        strile: u32,
        data: &[u8],
    ) -> TiffResult<()> {
        let byte_count = data.len() as u64;
        let (prev_offset, prev_byte_count) = self.lookup_prev_strile_slot(strile)?;
        let offset = if byte_count == 0 {
            0
        } else {
            self.doc
                .write_strile_data(prev_offset, prev_byte_count, data)?
        };
        self.doc
            .set_strile(strile as usize, offset, byte_count, n_striles as usize)
    }

    fn write_raw_strile_slot(
        &mut self,
        n_striles: u32,
        strile: u32,
        data: &[u8],
    ) -> TiffResult<()> {
        self.commit_strile_bytes(n_striles, strile, data)
    }
}

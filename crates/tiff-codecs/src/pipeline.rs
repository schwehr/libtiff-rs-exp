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
use std::sync::Arc;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{Diagnostic, TiffError, TiffResult};
use tiff_core::math::TIFF_TMSIZE_T_MAX;
use tiff_core::swab::{
    reverse_bits, swab_16bit_data, swab_32bit_data, swab_64bit_data, swab_array_of_triples,
};
use tiff_core::tags::{
    COMPRESSION_CCITTFAX3, COMPRESSION_CCITTFAX4, COMPRESSION_CCITTRLE, COMPRESSION_CCITTRLEW,
    COMPRESSION_NONE, COMPRESSION_PIXARLOG, COMPRESSION_SGILOG, COMPRESSION_SGILOG24,
    FILLORDER_LSB2MSB, PLANARCONFIG_SEPARATE, PREDICTOR_NONE, SAMPLEFORMAT_IEEEFP,
    SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION,
    TIFFTAG_PIXARLOGDATAFMT, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SGILOGDATAFMT, TIFFTAG_STRIPBYTECOUNTS,
    TIFFTAG_STRIPOFFSETS, TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEOFFSETS,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFactory, CodecFieldVal, CodecIoContext};
use tiff_io::directory::TiffDocument;
use tiff_io::field::SetGetFieldType;
use tiff_io::geometry::ImageGeometry;
use tiff_io::stream::{DiagnosticHandler, NoopDiagnosticHandler, TiffIo};
use tiff_io::tag_value::TagValue;

use crate::codec::{ChunkInfo, CompressionBombGuard, CompressionCodec};
use crate::logluv::{SgiLogConfig, SgiLogDataFmt};
use crate::pixarlog::PixarLogDataFmt;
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

#[derive(Debug)]
struct ScanlineBuffer {
    strip: u32,
    plane: u16,
    is_write: bool,
    row_bytes: usize,
    strip_start_row: u32,
    dirty: bool,
    buf: Vec<u8>,
    tracked_bytes: usize,
}

#[derive(Debug, Clone, Copy)]
struct UserChunkLayout {
    row_bytes: u64,
    expected_decoded_bytes: usize,
    bits_per_sample: u16,
    sample_format: u16,
}

struct PipelineCodecIo<'a> {
    doc: &'a mut TiffDocument,
}

impl CodecIoContext for PipelineCodecIo<'_> {
    fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        let size = self.doc.io_size()?;
        if offset >= size || buf.is_empty() {
            return Ok(0);
        }
        let avail = usize::try_from(size - offset)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        self.doc.read_raw_at(offset, &mut buf[..avail])?;
        Ok(avail)
    }

    fn strile_offset(&mut self, index: u64) -> TiffResult<u64> {
        let idx = checked_u32_from_u64(index, "PipelineCodecIo::strile_offset")?;
        self.doc.get_strile_offset_with_err(idx)
    }

    fn strile_byte_count(&mut self, index: u64) -> TiffResult<u64> {
        let idx = checked_u32_from_u64(index, "PipelineCodecIo::strile_byte_count")?;
        self.doc.get_strile_byte_count_with_err(idx)
    }

    fn emit_diagnostic(&self, diag: &Diagnostic) {
        self.doc.diag().emit(diag);
    }

    fn tracker(&mut self) -> &mut AllocTracker {
        self.doc.tracker_mut()
    }
}

fn tag_value_to_codec_field_val(
    val: &TagValue,
    sg_hint: Option<SetGetFieldType>,
) -> Option<CodecFieldVal> {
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

const fn codec_handles_fill_order_internally(scheme: u16) -> bool {
    matches!(
        scheme,
        COMPRESSION_NONE
            | COMPRESSION_CCITTRLE
            | COMPRESSION_CCITTFAX3
            | COMPRESSION_CCITTFAX4
            | COMPRESSION_CCITTRLEW
    )
}

const fn codec_uses_native_endian_user_buf(scheme: u16) -> bool {
    matches!(
        scheme,
        COMPRESSION_SGILOG | COMPRESSION_SGILOG24 | COMPRESSION_PIXARLOG
    )
}

fn swab_samples_in_place(buf: &mut [u8], bits_per_sample: u16) {
    match bits_per_sample {
        16 => swab_16bit_data(buf),
        24 => swab_array_of_triples(buf),
        32 => swab_32bit_data(buf),
        64 => swab_64bit_data(buf),
        _ => {}
    }
}

fn checked_u32_from_u64(val: u64, module: &str) -> TiffResult<u32> {
    match u32::try_from(val) {
        Ok(v) => Ok(v),
        Err(_) => Err(TiffError::integer_overflow(module.to_owned())),
    }
}

fn checked_u32_from_usize(val: usize, module: &str) -> TiffResult<u32> {
    match u32::try_from(val) {
        Ok(v) => Ok(v),
        Err(_) => Err(TiffError::integer_overflow(module.to_owned())),
    }
}

fn checked_mul_u32(a: u32, b: u32, module: &str) -> TiffResult<u32> {
    match a.checked_mul(b) {
        Some(v) => Ok(v),
        None => Err(TiffError::integer_overflow(module.to_owned())),
    }
}

fn checked_mul_u64(a: u64, b: u64, module: &str) -> TiffResult<u64> {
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

fn codec_user_format_pair(tag: u32, raw: i32) -> Option<(u16, u16)> {
    match tag {
        TIFFTAG_PIXARLOGDATAFMT => match PixarLogDataFmt::from_i32(raw).ok()? {
            PixarLogDataFmt::Bit8 | PixarLogDataFmt::Bit8Abgr => Some((8, SAMPLEFORMAT_UINT)),
            PixarLogDataFmt::Bit11Log
            | PixarLogDataFmt::Bit12Picio
            | PixarLogDataFmt::Bit16 => Some((16, SAMPLEFORMAT_UINT)),
            PixarLogDataFmt::Float => Some((32, SAMPLEFORMAT_IEEEFP)),
        },
        TIFFTAG_SGILOGDATAFMT => match SgiLogDataFmt::from_i32(raw, COMPRESSION_SGILOG).ok()? {
            SgiLogDataFmt::Float => Some((32, SAMPLEFORMAT_IEEEFP)),
            SgiLogDataFmt::Bit16 => Some((16, SAMPLEFORMAT_INT)),
            SgiLogDataFmt::Bit8 => Some((8, SAMPLEFORMAT_UINT)),
            SgiLogDataFmt::Raw => Some((32, SAMPLEFORMAT_UINT)),
        },
        _ => None,
    }
}

fn temp_tracked_delta(tracker: &AllocTracker, before: usize) -> usize {
    tracker.current_cumulated().saturating_sub(before)
}

fn invoke_codec_decode(
    codec: &mut dyn CompressionCodec,
    compressed: &[u8],
    out: &mut [u8],
    sample: u16,
    snap: &CodecDirSnapshot,
    chunk: &ChunkInfo,
    tracker: &mut AllocTracker,
) -> TiffResult<(usize, bool)> {
    codec.pre_decode(sample, snap)?;
    let mut chunk_with_raw = chunk.clone();
    chunk_with_raw.expected_raw_bytes = compressed.len();
    let n = codec.decode_chunk(compressed, out, &chunk_with_raw, tracker)?;
    Ok((n, codec.supports_predictor()))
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
    let src_slice: &[u8] = if codec.supports_predictor() && snap.predictor != PREDICTOR_NONE {
        let pred = PredictorContext::from_chunk(snap.predictor, chunk)?;
        pred.encode_chunk_into(data, scratch, tracker)?;
        scratch.as_slice()
    } else if is_byte_swapped
        && !codec_uses_native_endian_user_buf(snap.compression)
        && matches!(chunk.bits_per_sample, 16 | 24 | 32 | 64)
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
    active_codec: Option<Box<dyn CompressionCodec>>,
    setup_state: CodecSetupState,
    scanline_buf: Option<ScanlineBuffer>,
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
        let max_decoded_bytes = doc.options().max_single_mem_alloc;
        Self {
            doc,
            registry,
            guard: CompressionBombGuard::new(0, max_decoded_bytes),
            active_codec: None,
            setup_state: CodecSetupState::Unset,
            scanline_buf: None,
        }
    }

    /// Flushes any buffered scanline writes best-effort, releases scratch codec state, and unwraps
    /// the inner [`TiffDocument`].
    pub fn into_document(mut self) -> TiffDocument {
        let _ = self.flush_data();
        self.release_scanline_buf();
        self.cleanup_codec();
        self.doc
    }

    /// Returns a shared reference to the underlying [`TiffDocument`].
    pub const fn doc(&self) -> &TiffDocument {
        &self.doc
    }

    /// Returns a mutable reference to the underlying [`TiffDocument`], resetting cached codec state
    /// so subsequent pipeline I/O re-syncs cleanly.
    pub fn doc_mut(&mut self) -> &mut TiffDocument {
        self.cleanup_codec();
        &mut self.doc
    }

    /// Returns a shared reference to the active [`CodecRegistry`].
    pub const fn registry(&self) -> &CodecRegistry {
        &self.registry
    }

    /// Returns the active [`CompressionBombGuard`].
    pub const fn bomb_guard(&self) -> CompressionBombGuard {
        self.guard
    }

    /// Replaces the active [`CompressionBombGuard`].
    pub fn set_bomb_guard(&mut self, guard: CompressionBombGuard) {
        self.guard = guard;
    }

    /// Builder setter for [`Self::bomb_guard`].
    pub const fn with_bomb_guard(mut self, guard: CompressionBombGuard) -> Self {
        self.guard = guard;
        self
    }

    /// Retrieves a tag value from the active codec or underlying directory.
    pub fn get_field(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        self.get_field_from_active_codec(tag)
            .or_else(|| self.doc.get_field(tag))
    }

    /// Retrieves a tag value or its TIFF default from the active codec / underlying directory.
    pub fn get_field_defaulted(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        self.get_field_from_active_codec(tag)
            .or_else(|| self.doc.get_field_defaulted(tag))
    }

    fn get_field_from_active_codec(&self, tag: u32) -> Option<Cow<'_, TagValue>> {
        let cv = self.active_codec.as_deref()?.vget_field(tag)?;
        let tv = match cv {
            CodecFieldVal::U16(v) => TagValue::Short(vec![v]),
            CodecFieldVal::U32(v) => TagValue::Long(vec![v]),
            CodecFieldVal::I32(v) => TagValue::SLong(vec![v]),
            CodecFieldVal::U64(v) => TagValue::Long8(vec![v]),
            CodecFieldVal::F64(v) => TagValue::Double(vec![v]),
            CodecFieldVal::Ascii(v) => TagValue::Ascii(v),
            CodecFieldVal::U16Slice(v) => TagValue::Short(v),
            CodecFieldVal::U32Slice(v) => TagValue::Long(v),
            CodecFieldVal::F32Slice(v) => TagValue::Float(v),
            CodecFieldVal::F64Slice(v) => TagValue::Double(v),
            CodecFieldVal::Bytes(v) => TagValue::Undefined(v),
        };
        Some(Cow::Owned(tv))
    }

    /// Sets `tag` on the underlying directory and updates/invalidates cached codec state.
    pub fn set_field(&mut self, tag: u32, val: TagValue) -> TiffResult<()> {
        if matches!(
            tag,
            TIFFTAG_STRIPOFFSETS
                | TIFFTAG_STRIPBYTECOUNTS
                | TIFFTAG_TILEOFFSETS
                | TIFFTAG_TILEBYTECOUNTS
        ) {
            self.doc.set_field(tag, val)?;
            return Ok(());
        }

        self.doc.set_field(tag, val.clone())?;
        if tag == TIFFTAG_COMPRESSION {
            self.cleanup_codec();
            self.release_scanline_buf();
            return Ok(());
        }

        let sg_hint = self
            .doc
            .registry()
            .field_with_tag(tag)
            .map(|d| d.set_get_type);
        if let Some(codec) = self.active_codec.as_deref_mut() {
            if let Some(cval) = tag_value_to_codec_field_val(&val, sg_hint) {
                let _ = codec.vset_field(tag, cval);
            }
        }
        self.setup_state = CodecSetupState::Unset;

        if !self.doc.codec_snapshot().read_mode {
            if let Some(raw) = val.as_i32() {
                if let Some((bps, sf)) = codec_user_format_pair(tag, raw) {
                    let _ = self
                        .doc
                        .set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![bps]));
                    let _ = self
                        .doc
                        .set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![sf]));
                }
            }
        }
        Ok(())
    }

    /// Removes `tag` from the current directory and invalidates cached codec state.
    pub fn unset_field(&mut self, tag: u32) -> bool {
        if tag == TIFFTAG_COMPRESSION {
            self.cleanup_codec();
            self.release_scanline_buf();
        } else {
            self.setup_state = CodecSetupState::Unset;
        }
        self.doc.unset_field(tag)
    }

    /// Advances to the next main-chain directory (`TIFFReadDirectory`), flushing pending write
    /// data first if necessary.
    pub fn read_directory(&mut self) -> TiffResult<bool> {
        self.prepare_dir_switch()?;
        self.doc.read_directory()
    }

    /// Jumps to zero-based main-chain directory `dirnum` (`TIFFSetDirectory`).
    pub fn set_directory(&mut self, dirnum: u32) -> TiffResult<bool> {
        self.prepare_dir_switch()?;
        self.doc.set_directory(dirnum)
    }

    /// Loads an arbitrary IFD or SubIFD at byte `offset` (`TIFFSetSubDirectory`).
    pub fn set_sub_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.prepare_dir_switch()?;
        self.doc.set_sub_directory(offset)
    }

    /// Flushes buffered encoded data and writes the active IFD (`TIFFWriteDirectory`).
    pub fn write_directory(&mut self) -> TiffResult<()> {
        self.flush_data()?;
        self.cleanup_codec();
        self.doc.write_directory()
    }

    /// Flushes buffered data and checkpoints the active IFD in place (`TIFFCheckpointDirectory`).
    pub fn checkpoint_directory(&mut self) -> TiffResult<()> {
        self.flush_data()?;
        self.doc.checkpoint_directory()
    }

    /// Flushes buffered data and rewrites the active IFD (`TIFFRewriteDirectory`).
    pub fn rewrite_directory(&mut self) -> TiffResult<()> {
        self.flush_data()?;
        self.cleanup_codec();
        self.doc.rewrite_directory()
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
        if let Some(sb) = self.scanline_buf.take() {
            if sb.is_write && sb.dirty {
                let res = self.write_encoded_strip(sb.strip, &sb.buf);
                self.doc.tracker_mut().record_free(sb.tracked_bytes);
                drop(sb);
                res?;
            } else {
                self.doc.tracker_mut().record_free(sb.tracked_bytes);
            }
        }
        if self.doc.encode_dirty() {
            if let Some(codec) = self.active_codec.as_deref_mut() {
                codec.post_encode()?;
            }
        }
        Ok(())
    }

    /// Flushes all buffered pixel data, dirty directory metadata, and backing I/O (`TIFFFlush`).
    pub fn flush(&mut self) -> TiffResult<()> {
        self.flush_data()?;
        self.doc.flush()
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
        Ok(layout.row_bytes.saturating_mul(u64::from(rps)))
    }

    /// Returns user-space tile byte size accounting for codec formats.
    pub fn tile_size64(&self) -> TiffResult<u64> {
        let geom = self.doc.geometry()?;
        let (tw, rows, _) = Self::tile_chunk_params(&geom, 0)?;
        let snap = self.doc.codec_snapshot();
        let layout = self.compute_chunk_layout(&geom, &snap, tw, rows, true, !snap.read_mode)?;
        Ok(layout.row_bytes.saturating_mul(u64::from(rows)))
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
        let _ = self.prepare_strile_io(false, strip, false, false)?;
        self.read_raw_strile_into(strip, out)
    }

    /// Appends raw pre-compressed `data` for `strip` and updates `StripOffsets`/`StripByteCounts`.
    pub fn write_raw_strip(&mut self, strip: u32, data: &[u8]) -> TiffResult<()> {
        let (_, n_strips) = self.prepare_strile_io(false, strip, true, true)?;
        self.write_raw_strile_slot(false, n_strips, strip, data)
    }

    /// Reads raw compressed bytes of `tile` into `out`, returning bytes read (`0` on sparse/empty).
    pub fn read_raw_tile(&mut self, tile: u32, out: &mut [u8]) -> TiffResult<usize> {
        let _ = self.prepare_strile_io(true, tile, false, false)?;
        self.read_raw_strile_into(tile, out)
    }

    /// Appends raw pre-compressed `data` for `tile` and updates `TileOffsets`/`TileByteCounts`.
    pub fn write_raw_tile(&mut self, tile: u32, data: &[u8]) -> TiffResult<()> {
        let (_, n_tiles) = self.prepare_strile_io(true, tile, true, true)?;
        self.write_raw_strile_slot(true, n_tiles, tile, data)
    }

    // =========================================================================
    // Encoded Strile I/O
    // =========================================================================

    /// Reads and decodes `strip` (applying codec, `FillOrder`, `Predictor`, and byte-swapping) into
    /// `out`, returning the number of decoded bytes written.
    pub fn read_encoded_strip(&mut self, strip: u32, out: &mut [u8]) -> TiffResult<usize> {
        let (geom, _) = self.prepare_strile_io(false, strip, false, false)?;
        let (rows, sample) = Self::strip_rows_and_sample(&geom, strip);
        let (snap, layout) = self.prepare_chunk_io(&geom, geom.width, rows, false, false)?;
        Self::check_decode_out_len(
            snap.compression,
            "Strip decode",
            out.len(),
            layout.expected_decoded_bytes,
        )?;
        let chunk = ChunkInfo::from_snapshot(
            u64::from(strip),
            &snap,
            geom.width,
            rows,
            layout.row_bytes,
            layout.expected_decoded_bytes,
            0,
        );
        self.read_encoded_chunk(strip, sample, &snap, &chunk, out)
    }

    /// Encodes `data` (applying byte-swapping, `Predictor`, codec compression, and `FillOrder`),
    /// appends it to the stream, and updates `StripOffsets` / `StripByteCounts`.
    pub fn write_encoded_strip(&mut self, strip: u32, data: &[u8]) -> TiffResult<()> {
        let (geom, n_strips) = self.prepare_strile_io(false, strip, true, false)?;
        let (nominal_rows, sample) = Self::strip_rows_and_sample(&geom, strip);
        let (snap, layout) =
            self.prepare_chunk_io(&geom, geom.width, nominal_rows, false, true)?;

        let row_bytes_usize = checked_usize_from_u64(layout.row_bytes, PIPELINE_MODULE)?;
        #[allow(clippy::manual_is_multiple_of)]
        let actual_rows = if data.len() == layout.expected_decoded_bytes {
            nominal_rows
        } else if row_bytes_usize > 0
            && !data.is_empty()
            && data.len() < layout.expected_decoded_bytes
            && data.len() % row_bytes_usize == 0
        {
            checked_u32_from_usize(data.len() / row_bytes_usize, PIPELINE_MODULE)?
        } else {
            return Err(TiffError::Codec {
                scheme: snap.compression,
                message: format!(
                    "Strip encode input length {} invalid (expected {} or positive multiple of row bytes {})",
                    data.len(),
                    layout.expected_decoded_bytes,
                    row_bytes_usize
                ),
            });
        };

        let chunk = ChunkInfo::from_snapshot(
            u64::from(strip),
            &snap,
            geom.width,
            actual_rows,
            layout.row_bytes,
            data.len(),
            0,
        );
        self.write_encoded_chunk(false, n_strips, strip, sample, &snap, &chunk, data)
    }

    /// Reads and decodes `tile` into `out`, returning the number of decoded bytes written.
    pub fn read_encoded_tile(&mut self, tile: u32, out: &mut [u8]) -> TiffResult<usize> {
        let (geom, _) = self.prepare_strile_io(true, tile, false, false)?;
        let (tw, rows, sample) = Self::tile_chunk_params(&geom, tile)?;
        let (snap, layout) = self.prepare_chunk_io(&geom, tw, rows, true, false)?;
        Self::check_decode_out_len(
            snap.compression,
            "Tile decode",
            out.len(),
            layout.expected_decoded_bytes,
        )?;
        let chunk = ChunkInfo::from_snapshot(
            u64::from(tile),
            &snap,
            tw,
            rows,
            layout.row_bytes,
            layout.expected_decoded_bytes,
            0,
        );
        self.read_encoded_chunk(tile, sample, &snap, &chunk, out)
    }

    /// Encodes `data` for `tile`, appends it to the stream, and updates `TileOffsets`/`TileByteCounts`.
    pub fn write_encoded_tile(&mut self, tile: u32, data: &[u8]) -> TiffResult<()> {
        let (geom, n_tiles) = self.prepare_strile_io(true, tile, true, false)?;
        let (tw, rows, sample) = Self::tile_chunk_params(&geom, tile)?;
        let (snap, layout) = self.prepare_chunk_io(&geom, tw, rows, true, true)?;

        if data.len() != layout.expected_decoded_bytes {
            return Err(TiffError::Codec {
                scheme: snap.compression,
                message: format!(
                    "Tile encode input length {} does not match expected {} bytes",
                    data.len(),
                    layout.expected_decoded_bytes
                ),
            });
        }

        let chunk = ChunkInfo::from_snapshot(
            u64::from(tile),
            &snap,
            tw,
            rows,
            layout.row_bytes,
            layout.expected_decoded_bytes,
            0,
        );
        self.write_encoded_chunk(true, n_tiles, tile, sample, &snap, &chunk, data)
    }

    // =========================================================================
    // Stateful Scanline & Spatial Tile APIs
    // =========================================================================

    /// Reads one scanline `(row, sample)` into `out`, caching the decoded parent strip across
    /// consecutive scanline reads (`TIFFReadScanline`).
    pub fn read_scanline(&mut self, row: u32, sample: u16, out: &mut [u8]) -> TiffResult<usize> {
        let (geom, plane, strip) = self.prepare_scanline_target(row, sample, false)?;
        let compression = self.doc.codec_snapshot().compression;
        let sb = self.ensure_scanline_cache(&geom, row, strip, plane, false)?;
        Self::check_decode_out_len(compression, "Scanline output", out.len(), sb.row_bytes)?;
        let rel_row = (row - sb.strip_start_row) as usize;
        let start = rel_row * sb.row_bytes;
        out[..sb.row_bytes].copy_from_slice(&sb.buf[start..start + sb.row_bytes]);
        Ok(sb.row_bytes)
    }

    /// Writes one scanline `(row, sample)` from `buf`, buffering per strip and automatically
    /// flushing on strip transitions or [`Self::flush_data`] (`TIFFWriteScanline`).
    pub fn write_scanline(&mut self, row: u32, sample: u16, buf: &[u8]) -> TiffResult<()> {
        let (geom, plane, strip) = self.prepare_scanline_target(row, sample, true)?;
        let compression = self.doc.codec_snapshot().compression;
        let sb = self.ensure_scanline_cache(&geom, row, strip, plane, true)?;
        Self::check_decode_out_len(compression, "Scanline input", buf.len(), sb.row_bytes)?;
        let rel_row = row - sb.strip_start_row;
        let start = (rel_row as usize) * sb.row_bytes;
        sb.buf[start..start + sb.row_bytes].copy_from_slice(&buf[..sb.row_bytes]);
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
    // Internal Helpers
    // =========================================================================

    fn prepare_strile_io(
        &mut self,
        is_tiled_api: bool,
        strile: u32,
        is_write: bool,
        release_cache_on_write: bool,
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
        if is_write {
            if release_cache_on_write {
                self.release_scanline_buf();
            }
        } else {
            self.flush_dirty_write_scanline()?;
        }
        Ok((geom, n_striles))
    }

    fn prepare_chunk_io(
        &mut self,
        geom: &ImageGeometry,
        chunk_width: u32,
        rows: u32,
        is_tiled: bool,
        is_encode: bool,
    ) -> TiffResult<(CodecDirSnapshot, UserChunkLayout)> {
        if is_encode {
            self.ensure_encode_ready()?;
        } else {
            self.ensure_decode_ready()?;
        }
        let mut snap = self.doc.codec_snapshot();
        let layout =
            self.compute_chunk_layout(geom, &snap, chunk_width, rows, is_tiled, is_encode)?;
        snap.bits_per_sample = layout.bits_per_sample;
        snap.sample_format = layout.sample_format;
        Ok((snap, layout))
    }

    fn check_decode_out_len(
        scheme: u16,
        label: &str,
        got: usize,
        need: usize,
    ) -> TiffResult<()> {
        if got < need {
            return Err(TiffError::Codec {
                scheme,
                message: format!("{label} buffer too small: need {need} bytes, got {got}"),
            });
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
        &self,
        row: u32,
        sample: u16,
        is_write: bool,
    ) -> TiffResult<(ImageGeometry, u16, u32)> {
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
        let geom = self.doc.geometry()?;
        if row >= geom.length {
            return Err(TiffError::InvalidArgument {
                module: module.into(),
                fmt: "Row out of range in %s",
            });
        }
        let plane = Self::normalize_plane(&geom, sample, module)?;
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
            return Ok(self.scanline_buf.as_mut().expect("scanline cache matches"));
        }

        let module = if is_write {
            "TIFFWriteScanline"
        } else {
            "TIFFReadScanline"
        };
        self.flush_dirty_write_scanline()?;
        self.release_scanline_buf();

        let (rows_in_strip, _) = Self::strip_rows_and_sample(geom, strip);
        let rps = Self::effective_rps(geom);
        let strip_start_row = (row / rps) * rps;

        let (_, layout) =
            self.prepare_chunk_io(geom, geom.width, rows_in_strip, false, is_write)?;
        let row_bytes = checked_usize_from_u64(layout.row_bytes, module)?;

        let before = self.doc.tracker().current_cumulated();
        let mut strip_buf = self
            .doc
            .tracker_mut()
            .alloc_bytes(layout.expected_decoded_bytes as isize, module)?;
        let tracked = temp_tracked_delta(self.doc.tracker(), before);

        if !is_write {
            if let Err(err) = self.read_encoded_strip(strip, &mut strip_buf) {
                self.doc.tracker_mut().record_free(tracked);
                return Err(err);
            }
        }
        Ok(self.scanline_buf.insert(ScanlineBuffer {
            strip,
            plane,
            is_write,
            row_bytes,
            strip_start_row,
            dirty: false,
            buf: strip_buf,
            tracked_bytes: tracked,
        }))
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
        let tw = geom.tile_width;
        let tl = geom.tile_length;
        let td = geom.tile_depth;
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

    fn cleanup_codec(&mut self) {
        if let Some(mut codec) = self.active_codec.take() {
            codec.cleanup();
        }
        self.setup_state = CodecSetupState::Unset;
    }

    fn release_scanline_buf(&mut self) {
        if let Some(sb) = self.scanline_buf.take() {
            self.doc.tracker_mut().record_free(sb.tracked_bytes);
        }
    }

    fn flush_dirty_write_scanline(&mut self) -> TiffResult<()> {
        let should_flush = self
            .scanline_buf
            .as_ref()
            .is_some_and(|sb| sb.is_write && sb.dirty);
        if should_flush {
            self.flush_data()?;
        }
        Ok(())
    }

    fn prepare_dir_switch(&mut self) -> TiffResult<()> {
        self.flush_dirty_write_scanline()?;
        self.release_scanline_buf();
        self.cleanup_codec();
        Ok(())
    }

    fn take_active_codec(&mut self) -> TiffResult<Box<dyn CompressionCodec>> {
        match self.active_codec.take() {
            Some(codec) => Ok(codec),
            None => Err(TiffError::InvalidIfd("Missing active codec".into())),
        }
    }

    fn ensure_codec(&mut self) -> TiffResult<()> {
        let scheme = self.doc.codec_hooks().scheme();
        if self
            .active_codec
            .as_ref()
            .is_some_and(|c| c.scheme() == scheme)
        {
            return Ok(());
        }
        let Some(mut codec) = self.registry.create_codec(scheme) else {
            let name = match self.registry.find_codec(scheme) {
                Some(info) => info.name.into_owned(),
                None => format!("scheme {scheme}"),
            };
            return Err(TiffError::Unsupported(format!(
                "{name} compression support is not configured"
            )));
        };

        // Replay directory tags and active codec pseudo-tags onto the pipeline codec.
        for (&tag, val) in self.doc.current_dir().tags() {
            let sg_hint = self
                .doc
                .registry()
                .field_with_tag(tag)
                .map(|d| d.set_get_type);
            if let Some(cval) = tag_value_to_codec_field_val(val, sg_hint) {
                let _ = codec.vset_field(tag, cval);
            }
        }
        for desc in codec.codec_fields() {
            if let Some(cval) = self.doc.codec_hooks().vget_field(desc.tag) {
                let _ = codec.vset_field(desc.tag, cval);
            }
        }
        self.active_codec = Some(codec);
        self.setup_state = CodecSetupState::Unset;
        Ok(())
    }

    fn ensure_decode_ready(&mut self) -> TiffResult<()> {
        self.ensure_codec()?;
        if self.setup_state == CodecSetupState::Decode {
            return Ok(());
        }
        let snap = self.doc.codec_snapshot();
        let mut codec = self.take_active_codec()?;
        let res = {
            let mut io_ctx = PipelineCodecIo { doc: &mut self.doc };
            codec.setup_decode(&snap, &mut io_ctx)
        };
        self.active_codec = Some(codec);
        res?;
        self.setup_state = CodecSetupState::Decode;
        Ok(())
    }

    fn ensure_encode_ready(&mut self) -> TiffResult<()> {
        self.ensure_codec()?;
        if self.setup_state == CodecSetupState::Encode {
            return Ok(());
        }
        let snap = self.doc.codec_snapshot();
        let mut codec = self.take_active_codec()?;
        let res = codec.setup_encode(&snap);
        self.active_codec = Some(codec);
        res?;
        self.setup_state = CodecSetupState::Encode;
        Ok(())
    }

    fn lookup_codec_tag_i32(&self, tag: u32) -> Option<i32> {
        let from_codec = match self.active_codec.as_deref() {
            Some(codec) => match codec.vget_field(tag) {
                Some(CodecFieldVal::I32(raw)) => Some(raw),
                _ => None,
            },
            None => None,
        };
        match from_codec {
            Some(raw) => Some(raw),
            None => self
                .doc
                .current_dir()
                .tags()
                .get(&tag)
                .and_then(TagValue::as_i32),
        }
    }

    fn resolve_sgilog_fmt(&self, snap: &CodecDirSnapshot) -> SgiLogDataFmt {
        let explicit = match self.lookup_codec_tag_i32(TIFFTAG_SGILOGDATAFMT) {
            Some(raw) => SgiLogDataFmt::from_i32(raw, snap.compression).ok(),
            None => None,
        };
        if let Some(fmt) = explicit {
            fmt
        } else if snap.sample_format == SAMPLEFORMAT_IEEEFP {
            SgiLogDataFmt::Float
        } else if snap.bits_per_sample == 32 && snap.sample_format == SAMPLEFORMAT_UINT {
            SgiLogDataFmt::Raw
        } else if snap.bits_per_sample == 32 {
            SgiLogDataFmt::Float
        } else if snap.bits_per_sample == 8 {
            SgiLogDataFmt::Bit8
        } else {
            SgiLogDataFmt::Bit16
        }
    }

    fn resolve_pixarlog_fmt(&self, snap: &CodecDirSnapshot) -> PixarLogDataFmt {
        let explicit = match self.lookup_codec_tag_i32(TIFFTAG_PIXARLOGDATAFMT) {
            Some(raw) => PixarLogDataFmt::from_i32(raw).ok(),
            None => None,
        };
        if let Some(fmt) = explicit {
            fmt
        } else if snap.sample_format == SAMPLEFORMAT_IEEEFP || snap.bits_per_sample == 32 {
            PixarLogDataFmt::Float
        } else if snap.bits_per_sample == 16 {
            PixarLogDataFmt::Bit16
        } else {
            PixarLogDataFmt::Bit8
        }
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
        let scheme = snap.compression;
        if matches!(scheme, COMPRESSION_SGILOG | COMPRESSION_SGILOG24) {
            let photometric = snap.photometric;
            let data_fmt = self.resolve_sgilog_fmt(snap);
            let cfg = SgiLogConfig::new(scheme, photometric).with_data_fmt(data_fmt);
            let bpp = cfg.user_bytes_per_pixel(is_encode)?;
            let row_bytes = checked_mul_u64(u64::from(chunk_width), bpp as u64, PIPELINE_MODULE)?;
            let total = checked_mul_u64(row_bytes, u64::from(rows), PIPELINE_MODULE)?;
            let expected = checked_usize_from_u64(total, PIPELINE_MODULE)?;
            let (bps, sf) = match data_fmt {
                SgiLogDataFmt::Float => (32, SAMPLEFORMAT_IEEEFP),
                SgiLogDataFmt::Bit16 => (16, SAMPLEFORMAT_INT),
                SgiLogDataFmt::Raw => (32, SAMPLEFORMAT_UINT),
                SgiLogDataFmt::Bit8 => (8, SAMPLEFORMAT_UINT),
            };
            return Ok(UserChunkLayout {
                row_bytes,
                expected_decoded_bytes: expected,
                bits_per_sample: bps,
                sample_format: sf,
            });
        }

        if scheme == COMPRESSION_PIXARLOG {
            let fmt = self.resolve_pixarlog_fmt(snap);
            let spp_in_plane = if snap.planar_config == PLANARCONFIG_SEPARATE {
                1_u64
            } else {
                u64::from(snap.samples_per_pixel.max(1))
            };
            let bps_bytes = fmt.bytes_per_sample() as u64;
            let width_spp = checked_mul_u64(u64::from(chunk_width), spp_in_plane, PIPELINE_MODULE)?;
            let row_bytes = checked_mul_u64(width_spp, bps_bytes, PIPELINE_MODULE)?;
            let total = checked_mul_u64(row_bytes, u64::from(rows), PIPELINE_MODULE)?;
            let expected = checked_usize_from_u64(total, PIPELINE_MODULE)?;
            let bps = (bps_bytes * 8) as u16;
            let sf = if fmt == PixarLogDataFmt::Float {
                SAMPLEFORMAT_IEEEFP
            } else {
                SAMPLEFORMAT_UINT
            };
            return Ok(UserChunkLayout {
                row_bytes,
                expected_decoded_bytes: expected,
                bits_per_sample: bps,
                sample_format: sf,
            });
        }

        let row_bytes = if is_tiled_chunk {
            geom.tile_row_size64()?
        } else {
            geom.scanline_size64_upsampled(snap.is_upsampled)?
        };
        let total = checked_mul_u64(row_bytes, u64::from(rows), PIPELINE_MODULE)?;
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

    #[allow(clippy::too_many_arguments)]
    fn read_encoded_chunk_inner(
        &mut self,
        strile: u32,
        sample: u16,
        offset: u64,
        compressed: &mut [u8],
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let target_len = chunk.expected_decoded_bytes;
        self.doc.read_raw_at(offset, compressed)?;
        if !codec_handles_fill_order_internally(snap.compression)
            && snap.fill_order == FILLORDER_LSB2MSB
        {
            reverse_bits(compressed);
        }

        let mut codec = self.take_active_codec()?;
        let codec_res = invoke_codec_decode(
            codec.as_mut(),
            compressed,
            &mut out[..target_len],
            sample,
            snap,
            chunk,
            self.doc.tracker_mut(),
        );
        self.active_codec = Some(codec);
        let (decoded, supports_pred) = codec_res?;

        if target_len > 0 && decoded < target_len {
            return Err(TiffError::Codec {
                scheme: snap.compression,
                message: format!(
                    "Short decoded strile {strile}: got {decoded} of {target_len} bytes"
                ),
            });
        }

        if supports_pred && snap.predictor != PREDICTOR_NONE {
            let pred = PredictorContext::from_chunk(snap.predictor, chunk)?;
            pred.decode_chunk(&mut out[..decoded], self.doc.tracker_mut())?;
        } else if self.doc.is_byte_swapped()
            && !codec_uses_native_endian_user_buf(snap.compression)
        {
            swab_samples_in_place(&mut out[..decoded], chunk.bits_per_sample);
        }
        Ok(decoded)
    }

    fn read_encoded_chunk(
        &mut self,
        strile: u32,
        sample: u16,
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        out: &mut [u8],
    ) -> TiffResult<usize> {
        let offset = self.doc.get_strile_offset_with_err(strile)?;
        let byte_count = self.doc.get_strile_byte_count_with_err(strile)?;
        let target_len = chunk.expected_decoded_bytes;
        if byte_count == 0 || offset == 0 {
            out[..target_len].fill(0);
            return Ok(target_len);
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

        let before_temp = self.doc.tracker().current_cumulated();
        let mut compressed = self
            .doc
            .tracker_mut()
            .alloc_bytes(compressed_len as isize, PIPELINE_MODULE)?;

        let decode_res = self.read_encoded_chunk_inner(
            strile,
            sample,
            offset,
            &mut compressed,
            snap,
            chunk,
            out,
        );
        drop(compressed);
        let temp_delta = temp_tracked_delta(self.doc.tracker(), before_temp);
        self.doc.tracker_mut().record_free(temp_delta);
        decode_res
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_encoded_chunk_inner(
        &mut self,
        sample: u16,
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        data: &[u8],
        scratch: &mut Vec<u8>,
        compressed: &mut Vec<u8>,
    ) -> TiffResult<()> {
        let is_byte_swapped = self.doc.is_byte_swapped();
        let mut codec = self.take_active_codec()?;
        let codec_res = invoke_codec_encode(
            codec.as_mut(),
            sample,
            snap,
            chunk,
            data,
            is_byte_swapped,
            scratch,
            compressed,
            self.doc.tracker_mut(),
        );
        self.active_codec = Some(codec);
        codec_res?;

        if !codec_handles_fill_order_internally(snap.compression)
            && snap.fill_order == FILLORDER_LSB2MSB
        {
            reverse_bits(compressed);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn write_encoded_chunk(
        &mut self,
        is_tiled: bool,
        n_striles: u32,
        strile: u32,
        sample: u16,
        snap: &CodecDirSnapshot,
        chunk: &ChunkInfo,
        data: &[u8],
    ) -> TiffResult<()> {
        let before_temp = self.doc.tracker().current_cumulated();
        let mut scratch: Vec<u8> = Vec::new();
        let mut compressed: Vec<u8> = Vec::new();

        let encode_res = self.encode_encoded_chunk_inner(
            sample,
            snap,
            chunk,
            data,
            &mut scratch,
            &mut compressed,
        );
        drop(scratch);
        let byte_count = compressed.len() as u64;
        let write_res = match encode_res {
            Ok(()) => {
                if byte_count == 0 {
                    Ok(0_u64)
                } else {
                    self.doc.append_data(&compressed)
                }
            }
            Err(e) => Err(e),
        };
        drop(compressed);
        let temp_delta = temp_tracked_delta(self.doc.tracker(), before_temp);
        self.doc.tracker_mut().record_free(temp_delta);

        let offset = write_res?;
        self.update_strile_slot(is_tiled, n_striles, strile, offset, byte_count)?;
        self.doc.mark_encode_dirty();
        Ok(())
    }

    fn write_raw_strile_slot(
        &mut self,
        is_tiled: bool,
        n_striles: u32,
        strile: u32,
        data: &[u8],
    ) -> TiffResult<()> {
        let (offset, byte_count) = if data.is_empty() {
            (0_u64, 0_u64)
        } else {
            let off = self.doc.append_data(data)?;
            (off, data.len() as u64)
        };
        self.update_strile_slot(is_tiled, n_striles, strile, offset, byte_count)
    }

    fn update_strile_slot(
        &mut self,
        is_tiled: bool,
        n_striles: u32,
        strile: u32,
        offset: u64,
        byte_count: u64,
    ) -> TiffResult<()> {
        let (off_tag, cnt_tag) = if is_tiled {
            (TIFFTAG_TILEOFFSETS, TIFFTAG_TILEBYTECOUNTS)
        } else {
            (TIFFTAG_STRIPOFFSETS, TIFFTAG_STRIPBYTECOUNTS)
        };
        let n = n_striles as usize;
        let idx = strile as usize;

        let mut offsets = self.load_or_init_strile_vec(true, n)?;
        let mut counts = self.load_or_init_strile_vec(false, n)?;
        offsets[idx] = offset;
        counts[idx] = byte_count;

        self.doc.set_field(off_tag, TagValue::Long8(offsets))?;
        self.doc.set_field(cnt_tag, TagValue::Long8(counts))?;
        Ok(())
    }

    fn load_or_init_strile_vec(&mut self, is_offset: bool, len: usize) -> TiffResult<Vec<u64>> {
        let cached = if is_offset {
            self.doc.current_dir().strip_offsets().map(<[u64]>::to_vec)
        } else {
            self.doc
                .current_dir()
                .strip_byte_counts()
                .map(<[u64]>::to_vec)
        };
        if let Some(mut v) = cached {
            if v.len() < len {
                v.resize(len, 0);
            }
            return Ok(v);
        }

        let has_lazy_loc = if is_offset {
            self.doc.current_dir().strile_offsets_loc().is_some()
        } else {
            self.doc.current_dir().strile_bytecounts_loc().is_some()
        };
        let mut out = vec![0_u64; len];
        if has_lazy_loc {
            for (i, slot) in out.iter_mut().enumerate() {
                let idx = i as u32;
                let res = if is_offset {
                    self.doc.get_strile_offset_with_err(idx)
                } else {
                    self.doc.get_strile_byte_count_with_err(idx)
                };
                if let Ok(v) = res {
                    *slot = v;
                }
            }
        }
        Ok(out)
    }
}

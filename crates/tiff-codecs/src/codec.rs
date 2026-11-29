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

//! Core compression codec trait, strip/tile chunk metadata, decompression-bomb guard,
//! and [`CodecHooks`] adapter bridging `tiff-codecs` with `tiff-io`.

#![deny(unsafe_code)]

use std::any::Any;
use std::fmt;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    FILLORDER_MSB2LSB, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE,
    SAMPLEFORMAT_UINT,
};
use tiff_io::codec_hooks::{
    CodecDirSnapshot, CodecFieldVal, CodecHooks, CodecIoContext, NoopCodecIoContext,
};
use tiff_io::field::FieldDescriptor;
use tiff_io::tag_value::TagValue;

#[cfg(test)]
#[path = "codec_tests.rs"]
mod codec_tests;

/// Metadata describing a single strip or tile passed to [`CompressionCodec::decode_chunk`] and
/// [`CompressionCodec::encode_chunk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkInfo {
    /// Zero-based strip or tile index.
    pub index: u64,
    /// Chunk width in pixels (image width for strips; tile width for tiles).
    pub width: u32,
    /// Number of scanlines in this chunk (may be shorter on a trailing strip).
    pub rows: u32,
    /// Byte width of one uncompressed scanline row within this chunk.
    pub row_bytes: u64,
    /// Expected uncompressed byte length for this chunk.
    pub expected_decoded_bytes: usize,
    /// Expected or observed compressed byte length on disk (`0` when unknown on encode).
    pub expected_raw_bytes: usize,
    /// Bits per sample (`BitsPerSample`, tag 258).
    pub bits_per_sample: u16,
    /// Samples per pixel (`SamplesPerPixel`, tag 277).
    pub samples_per_pixel: u16,
    /// Planar configuration (`PlanarConfig`, tag 284).
    pub planar_config: u16,
    /// Photometric interpretation (`PhotometricInterpretation`, tag 262).
    pub photometric: u16,
    /// Bit fill order (`FillOrder`, tag 266).
    pub fill_order: u16,
    /// Sample numeric format (`SampleFormat`, tag 339).
    pub sample_format: u16,
    /// `true` if this chunk is a tile; `false` if it is a strip.
    pub is_tiled: bool,
    /// `true` if the backing TIFF file uses big-endian byte order (`'MM'`).
    pub is_big_endian: bool,
}

impl Default for ChunkInfo {
    fn default() -> Self {
        Self {
            index: 0,
            width: 0,
            rows: 0,
            row_bytes: 0,
            expected_decoded_bytes: 0,
            expected_raw_bytes: 0,
            bits_per_sample: 1,
            samples_per_pixel: 1,
            planar_config: PLANARCONFIG_CONTIG,
            photometric: PHOTOMETRIC_MINISBLACK,
            fill_order: FILLORDER_MSB2LSB,
            sample_format: SAMPLEFORMAT_UINT,
            is_tiled: false,
            is_big_endian: false,
        }
    }
}

impl ChunkInfo {
    /// Constructs a [`ChunkInfo`] from a directory snapshot and strip/tile geometry parameters.
    pub fn from_snapshot(
        index: u64,
        dir: &CodecDirSnapshot,
        width: u32,
        rows: u32,
        row_bytes: u64,
        expected_decoded_bytes: usize,
        expected_raw_bytes: usize,
    ) -> Self {
        Self {
            index,
            width,
            rows,
            row_bytes,
            expected_decoded_bytes,
            expected_raw_bytes,
            bits_per_sample: dir.bits_per_sample,
            samples_per_pixel: dir.samples_per_pixel,
            planar_config: dir.planar_config,
            photometric: dir.photometric,
            fill_order: dir.fill_order,
            sample_format: dir.sample_format,
            is_tiled: dir.is_tiled,
            is_big_endian: dir.is_big_endian,
        }
    }

    /// Returns sample stride per pixel within a stored plane (`1` for separate planes,
    /// `samples_per_pixel.max(1)` for contiguous chunky data).
    pub const fn effective_stride(&self) -> usize {
        if self.planar_config == PLANARCONFIG_SEPARATE || self.samples_per_pixel == 0 {
            1
        } else {
            self.samples_per_pixel as usize
        }
    }
}

/// Bounds compressed-to-decompressed expansion and caps output buffer reservations via
/// [`AllocTracker`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CompressionBombGuard {
    /// Maximum permitted `decoded / compressed` expansion ratio (`0` disables ratio limit).
    pub max_ratio: u64,
    /// Maximum permitted decompressed byte count per chunk (`0` disables absolute limit).
    pub max_decoded_bytes: usize,
}

impl CompressionBombGuard {
    /// Creates a [`CompressionBombGuard`] with explicit ratio and absolute decoded-byte limits.
    pub const fn new(max_ratio: u64, max_decoded_bytes: usize) -> Self {
        Self {
            max_ratio,
            max_decoded_bytes,
        }
    }

    /// Creates an unrestricted [`CompressionBombGuard`] (`max_ratio = 0`, `max_decoded_bytes = 0`).
    pub const fn unlimited() -> Self {
        Self {
            max_ratio: 0,
            max_decoded_bytes: 0,
        }
    }

    /// Computes the stricter effective decoded-byte cap for `compressed_bytes`, or `None` when
    /// both limits are `0`.
    pub fn effective_limit(&self, compressed_bytes: usize) -> Option<u64> {
        let ratio_cap = if self.max_ratio > 0 {
            Some((compressed_bytes as u64).saturating_mul(self.max_ratio))
        } else {
            None
        };
        let abs_cap = if self.max_decoded_bytes > 0 {
            Some(self.max_decoded_bytes as u64)
        } else {
            None
        };
        match (ratio_cap, abs_cap) {
            (Some(r), Some(a)) => Some(r.min(a)),
            (Some(r), None) => Some(r),
            (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    /// Validates that `decoded_bytes` does not exceed the configured ratio or absolute cap for
    /// `compressed_bytes`, returning [`TiffError::CompressionBomb`] otherwise.
    pub fn check_output(&self, compressed_bytes: usize, decoded_bytes: u64) -> TiffResult<()> {
        if let Some(limit) = self.effective_limit(compressed_bytes) {
            if decoded_bytes > limit {
                return Err(TiffError::CompressionBomb {
                    decoded: decoded_bytes,
                    limit,
                });
            }
        }
        Ok(())
    }

    /// Validates `decoded_bytes` against bomb limits and fallibly reserves capacity in a fresh
    /// `Vec<u8>` via `tracker.try_reserve_vec`.
    pub fn reserve_output(
        &self,
        compressed_bytes: usize,
        decoded_bytes: usize,
        tracker: &mut AllocTracker,
        module: &str,
    ) -> TiffResult<Vec<u8>> {
        self.check_output(compressed_bytes, decoded_bytes as u64)?;
        let mut buf = Vec::new();
        tracker.try_reserve_vec(&mut buf, decoded_bytes, module)?;
        Ok(buf)
    }

    /// Validates `decoded_bytes` against bomb limits, reserves capacity via `tracker`, and
    /// zero-fills `decoded_bytes` bytes.
    pub fn alloc_zeroed_output(
        &self,
        compressed_bytes: usize,
        decoded_bytes: usize,
        tracker: &mut AllocTracker,
        module: &str,
    ) -> TiffResult<Vec<u8>> {
        let mut buf = self.reserve_output(compressed_bytes, decoded_bytes, tracker, module)?;
        buf.resize(decoded_bytes, 0);
        Ok(buf)
    }

    /// Checks total decoded size (`out.len() + additional_decoded`) against bomb limits and
    /// reserves `additional_decoded` bytes in `out` via `tracker.try_reserve_vec`.
    pub fn check_and_reserve(
        &self,
        out: &mut Vec<u8>,
        compressed_bytes: usize,
        additional_decoded: usize,
        tracker: &mut AllocTracker,
        module: &str,
    ) -> TiffResult<usize> {
        let total = out
            .len()
            .checked_add(additional_decoded)
            .ok_or_else(|| TiffError::integer_overflow(module.to_owned()))?;
        self.check_output(compressed_bytes, total as u64)?;
        tracker.try_reserve_vec(out, additional_decoded, module)
    }
}

/// User-space chunk buffer layout reported by codecs that decouple in-memory sample widths
/// or numeric formats from on-disk IFD `BitsPerSample`/`SampleFormat` tags (e.g., SGILog and
/// PixarLog).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserChunkLayout {
    /// Uncompressed user scanline byte width for one chunk row.
    pub row_bytes: u64,
    /// Expected uncompressed byte count for the entire chunk (`row_bytes * rows`).
    pub expected_decoded_bytes: usize,
    /// Effective user sample bit width (`BitsPerSample`).
    pub bits_per_sample: u16,
    /// Effective user sample numeric format (`SampleFormat`).
    pub sample_format: u16,
}

/// Returns `true` when the compilation target is big-endian.
pub(crate) const fn host_is_big_endian() -> bool {
    cfg!(target_endian = "big")
}

/// Applies a codec `vset_field` result and marks `flag` when the tag was accepted.
pub(crate) fn apply_tracked_field(flag: &mut bool, res: TiffResult<bool>) -> TiffResult<bool> {
    let handled = res?;
    if handled {
        *flag = true;
    }
    Ok(handled)
}

/// Validates that a caller decode output slice holds at least `expected_decoded_bytes`.
pub(crate) fn check_out_capacity(
    scheme: u16,
    label: &str,
    out_len: usize,
    expected_decoded_bytes: usize,
) -> TiffResult<()> {
    if expected_decoded_bytes > 0 && out_len < expected_decoded_bytes {
        return Err(TiffError::Codec {
            scheme,
            message: format!(
                "{label}: Output buffer {out_len} smaller than expected {expected_decoded_bytes} bytes"
            ),
        });
    }
    Ok(())
}

/// Unified trait implemented by all pure-Rust and FFI-backed TIFF compression codecs.
pub trait CompressionCodec: Send {
    /// Returns the numeric `COMPRESSION_*` tag scheme handled by this codec.
    fn scheme(&self) -> u16;

    /// Returns the human-readable codec name (e.g. `"None"`, `"PackBits"`, `"LZW"`).
    fn name(&self) -> &str;

    /// Returns `true` if this codec supports encoding.
    fn can_encode(&self) -> bool {
        true
    }

    /// Returns `true` if this codec supports decoding.
    fn can_decode(&self) -> bool {
        true
    }

    /// Returns `true` if this codec supports TIFF horizontal/floating-point predictors.
    fn supports_predictor(&self) -> bool {
        false
    }

    /// Returns `true` if the generic pipeline predictor pass should wrap this codec.
    ///
    /// Defaults to [`Self::supports_predictor`]. Codecs that execute generic predictor passes
    /// in the pipeline on native-endian user buffers override only [`Self::native_endian_user_buf`].
    fn applies_generic_predictor(&self) -> bool {
        self.supports_predictor()
    }

    /// Returns `true` if this codec natively handles `FillOrder = LSB2MSB` bit reversal.
    fn handles_fill_order(&self) -> bool {
        false
    }

    /// Returns `true` if user buffers are always exchanged in host endianness regardless of file
    /// byte order (e.g., SGILog / PixarLog).
    fn native_endian_user_buf(&self) -> bool {
        false
    }

    /// Returns `true` if the codec can decode a truncated/short target prefix (for smaller caller
    /// buffers or row-level truncated strip delivery).
    fn supports_partial_decode(&self) -> bool {
        false
    }

    /// Returns `true` if uncompressed raw bytes can bypass temporary staging buffers on I/O when
    /// MSB2LSB, non-swabbed, and without predictors.
    fn supports_direct_raw_io(&self) -> bool {
        false
    }

    /// Propagates the pipeline's [`CompressionBombGuard::max_ratio`] limit into codecs that perform
    /// bounded stream decompression internally (e.g., PixarLog).
    fn set_max_ratio(&mut self, _max_ratio: u64) {}

    /// Optionally reports a codec-specific user buffer layout overriding raw IFD geometry.
    fn user_layout(
        &self,
        _dir: &CodecDirSnapshot,
        _width: u32,
        _rows: u32,
        _is_encode: bool,
    ) -> TiffResult<Option<UserChunkLayout>> {
        Ok(None)
    }

    /// Returns `true` if this codec upsamples subsampled chroma output.
    fn is_upsampled(&self) -> bool {
        false
    }

    /// Returns codec-specific field descriptors registered when this scheme is active.
    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        &[]
    }

    /// Returns linked directory `(tag, value)` updates to persist after a codec/pseudo-tag
    /// `vset_field` succeeds.
    fn linked_dir_fields(&self, _tag: u32, _dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        Vec::new()
    }

    /// Returns directory `(tag, value)` updates to persist before pre-write codec
    /// `fixup_tags` runs when encoding/writing a directory.
    fn pre_write_dir_fields(&self, _dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        Vec::new()
    }

    /// Returns an upper bound on compression expansion ratio (`TIFFGetMaxCompressionRatio`),
    /// or `0` when codec-unspecified.
    fn max_compression_ratio(&self, _dir: &CodecDirSnapshot) -> u64 {
        0
    }

    /// Prepares codec state for decoding with directory and positional I/O context.
    fn setup_decode(&mut self, dir: &CodecDirSnapshot, io: &mut dyn CodecIoContext) -> TiffResult<()> {
        let _ = (dir, io);
        Ok(())
    }

    /// Prepares codec state for encoding (`tif_setupencode`).
    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        let _ = dir;
        Ok(())
    }

    /// Applies codec-specific directory tag fixups (`tif_fixuptags`).
    fn fixup_tags(
        &mut self,
        dir: &mut CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        let _ = (dir, io);
        Ok(())
    }

    /// Initializes per-sample decoding state before decoding a strip/tile (`tif_predecode`).
    fn pre_decode(&mut self, sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        let _ = (sample, dir);
        Ok(())
    }

    /// Initializes per-sample encoding state before encoding a strip/tile (`tif_preencode`).
    fn pre_encode(&mut self, sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        let _ = (sample, dir);
        Ok(())
    }

    /// Finalizes encoding state at end of strip/tile/directory (`tif_postencode`).
    fn post_encode(&mut self) -> TiffResult<()> {
        Ok(())
    }

    /// Sets a codec-owned tag or pseudo-tag; returns `Ok(true)` if handled.
    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        let _ = (tag, val);
        Ok(false)
    }

    /// Retrieves a codec-owned tag or pseudo-tag value if present.
    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        let _ = tag;
        None
    }

    /// Appends codec-specific state to `out` during `TIFFPrintDirectory`.
    fn print_dir(&self, out: &mut dyn fmt::Write, flags: u32) -> fmt::Result {
        let _ = (out, flags);
        Ok(())
    }

    /// Computes codec-preferred default `RowsPerStrip` from nominal `s`.
    fn default_strip_size(&self, s: u32) -> u32 {
        s
    }

    /// Computes codec-preferred default tile dimensions `(width, length)`.
    fn default_tile_size(&self, w: u32, l: u32) -> (u32, u32) {
        (w, l)
    }

    /// Releases any scratch buffers held by the codec (`tif_cleanup`).
    fn cleanup(&mut self) {}

    /// Decompresses `input` into `out`, returning the number of decoded bytes written.
    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize>;

    /// Compresses `input`, appending the encoded bytes into `out`.
    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()>;

    /// Clones this codec instance into a fresh boxed trait object.
    fn clone_codec(&self) -> Box<dyn CompressionCodec>;
}

/// Adapter exposing any [`CompressionCodec`] as a `tiff-io` [`CodecHooks`] implementation.
pub struct CodecHooksAdapter {
    inner: Box<dyn CompressionCodec>,
    tracker: AllocTracker,
    post_encode_flushed: bool,
}

impl CodecHooksAdapter {
    /// Wraps `inner` in a [`CodecHooksAdapter`].
    pub fn new(inner: Box<dyn CompressionCodec>) -> Self {
        Self::with_tracker(inner, AllocTracker::default())
    }

    /// Wraps `inner` in a [`CodecHooksAdapter`] configured with an explicit [`AllocTracker`].
    pub fn with_tracker(inner: Box<dyn CompressionCodec>, tracker: AllocTracker) -> Self {
        Self {
            inner,
            tracker,
            post_encode_flushed: false,
        }
    }

    /// Returns a shared reference to the adapter's fallback [`AllocTracker`].
    pub fn tracker(&self) -> &AllocTracker {
        &self.tracker
    }

    /// Returns a mutable reference to the adapter's fallback [`AllocTracker`].
    pub fn tracker_mut(&mut self) -> &mut AllocTracker {
        &mut self.tracker
    }

    /// Replaces the fallback [`AllocTracker`] used when non-`_with_io` hook methods are invoked.
    pub fn set_tracker(&mut self, tracker: AllocTracker) {
        self.tracker = tracker;
    }

    /// Returns a shared reference to the wrapped [`CompressionCodec`].
    pub fn inner(&self) -> &dyn CompressionCodec {
        &*self.inner
    }

    /// Returns a mutable reference to the wrapped [`CompressionCodec`].
    pub fn inner_mut(&mut self) -> &mut dyn CompressionCodec {
        &mut *self.inner
    }

    /// Unwraps and returns the boxed [`CompressionCodec`].
    pub fn into_inner(self) -> Box<dyn CompressionCodec> {
        self.inner
    }
}

impl Clone for CodecHooksAdapter {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone_codec(),
            tracker: self.tracker.clone(),
            post_encode_flushed: self.post_encode_flushed,
        }
    }
}

impl fmt::Debug for CodecHooksAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodecHooksAdapter")
            .field("scheme", &self.inner.scheme())
            .field("name", &self.inner.name())
            .finish()
    }
}

impl CodecHooks for CodecHooksAdapter {
    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }

    fn scheme(&self) -> u16 {
        self.inner.scheme()
    }

    fn name(&self) -> &str {
        self.inner.name()
    }

    fn setup_decode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        let mut noop = NoopCodecIoContext::with_tracker(std::mem::take(&mut self.tracker));
        let res = self.inner.setup_decode(dir, &mut noop);
        std::mem::swap(&mut self.tracker, noop.tracker());
        res
    }

    fn setup_decode_with_io(
        &mut self,
        dir: &CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.inner.setup_decode(dir, io)
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.post_encode_flushed = false;
        self.inner.setup_encode(dir)
    }

    fn fixup_tags(&mut self, dir: &mut CodecDirSnapshot) -> TiffResult<()> {
        let mut noop = NoopCodecIoContext::with_tracker(std::mem::take(&mut self.tracker));
        let res = self.inner.fixup_tags(dir, &mut noop);
        std::mem::swap(&mut self.tracker, noop.tracker());
        res
    }

    fn fixup_tags_with_io(
        &mut self,
        dir: &mut CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.inner.fixup_tags(dir, io)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        self.inner.vset_field(tag, val)
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        self.inner.vget_field(tag)
    }

    fn print_dir(&self, out: &mut dyn fmt::Write, flags: u32) -> fmt::Result {
        self.inner.print_dir(out, flags)
    }

    fn pre_encode(&mut self, sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.post_encode_flushed = false;
        self.inner.pre_encode(sample, dir)
    }

    fn post_encode(&mut self) -> TiffResult<()> {
        if self.post_encode_flushed {
            return Ok(());
        }
        self.inner.post_encode()?;
        self.post_encode_flushed = true;
        Ok(())
    }

    fn cleanup(&mut self) {
        self.post_encode_flushed = false;
        self.inner.cleanup();
    }

    fn default_strip_size(&self, s: u32) -> u32 {
        self.inner.default_strip_size(s)
    }

    fn default_tile_size(&self, w: u32, l: u32) -> (u32, u32) {
        self.inner.default_tile_size(w, l)
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        self.inner.codec_fields()
    }

    fn linked_dir_fields(&self, tag: u32, dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        self.inner.linked_dir_fields(tag, dir)
    }

    fn pre_write_dir_fields(&self, dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        self.inner.pre_write_dir_fields(dir)
    }

    fn max_compression_ratio(&self, dir: &CodecDirSnapshot) -> u64 {
        self.inner.max_compression_ratio(dir)
    }

    fn is_upsampled(&self) -> bool {
        self.inner.is_upsampled()
    }

    fn can_encode(&self) -> bool {
        self.inner.can_encode()
    }

    fn can_decode(&self) -> bool {
        self.inner.can_decode()
    }
}

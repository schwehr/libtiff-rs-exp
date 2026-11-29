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

//! TIFF horizontal integer differencing (`Predictor = 2`) and Adobe TIFF Technical Note 3
//! IEEE floating-point byte-plane shuffling (`Predictor = 3`) matching LibTIFF 4.7.2
//! `tif_predict.c`.

#![deny(unsafe_code)]

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::math::TIFF_TMSIZE_T_MAX;
use tiff_core::tags::{
    PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL, PREDICTOR_NONE,
    SAMPLEFORMAT_IEEEFP, TIFFTAG_PREDICTOR,
};
use tiff_io::codec_hooks::CodecDirSnapshot;

use crate::codec::ChunkInfo;

#[cfg(test)]
#[path = "predictor_tests.rs"]
mod predictor_tests;

const PRED_MODULE: &str = "Predictor";

#[cfg(target_endian = "big")]
const HOST_IS_BIG_ENDIAN: bool = true;
#[cfg(not(target_endian = "big"))]
const HOST_IS_BIG_ENDIAN: bool = false;

/// TIFF compression predictor scheme (`TIFFTAG_PREDICTOR`, tag 317).
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PredictorKind {
    /// No prediction (`PREDICTOR_NONE = 1`).
    #[default]
    None = PREDICTOR_NONE,
    /// Horizontal integer differencing (`PREDICTOR_HORIZONTAL = 2`).
    Horizontal = PREDICTOR_HORIZONTAL,
    /// Adobe TechNote #3 floating-point byte-plane predictor (`PREDICTOR_FLOATINGPOINT = 3`).
    FloatingPoint = PREDICTOR_FLOATINGPOINT,
}

impl PredictorKind {
    /// Converts a raw `TIFFTAG_PREDICTOR` value into [`PredictorKind`].
    pub fn from_u16(raw: u16) -> TiffResult<Self> {
        match raw {
            PREDICTOR_NONE => Ok(Self::None),
            PREDICTOR_HORIZONTAL => Ok(Self::Horizontal),
            PREDICTOR_FLOATINGPOINT => Ok(Self::FloatingPoint),
            other => Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_PREDICTOR,
                message: format!("Unsupported Predictor value {other}"),
            }),
        }
    }

    /// Returns the raw 16-bit TIFF tag code for this predictor.
    pub const fn as_u16(self) -> u16 {
        self as u16
    }
}

/// Parameters required to apply or invert horizontal or floating-point prediction on scanlines,
/// strips, or tiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PredictorContext {
    /// Active predictor algorithm (`None`, `Horizontal`, or `FloatingPoint`).
    pub kind: PredictorKind,
    /// Sample stride in elements per pixel (`samples_per_pixel` for `Contig`, `1` for `Separate`).
    pub stride: usize,
    /// Width of a single row in pixels (`0` skips explicit pixel-count cross-check).
    pub row_width_pixels: usize,
    /// Sample bit depth (`8`/`16`/`32`/`64` for `Horizontal`; `16`/`24`/`32`/`64` for `FloatingPoint`).
    pub bits_per_sample: u16,
    /// `true` if the backing TIFF stream is big-endian (`'MM'`).
    pub is_big_endian_file: bool,
    /// Byte length of a single uncompressed row within the strip or tile.
    pub tile_or_strip_row_bytes: usize,
}

impl PredictorContext {
    /// Builds a [`PredictorContext`] from a directory snapshot, pixel row width, and row byte size,
    /// validating `dir.sample_format` for floating-point predictors.
    pub fn from_snapshot(
        dir: &CodecDirSnapshot,
        row_width_pixels: usize,
        tile_or_strip_row_bytes: usize,
    ) -> TiffResult<Self> {
        Self::with_sample_format(dir, row_width_pixels, tile_or_strip_row_bytes, dir.sample_format)
    }

    /// Builds a [`PredictorContext`] from a directory snapshot with an explicit `sample_format`
    /// override, enforcing `SAMPLEFORMAT_IEEEFP` when `dir.predictor == PREDICTOR_FLOATINGPOINT`.
    pub fn with_sample_format(
        dir: &CodecDirSnapshot,
        row_width_pixels: usize,
        tile_or_strip_row_bytes: usize,
        sample_format: u16,
    ) -> TiffResult<Self> {
        let kind = PredictorKind::from_u16(dir.predictor)?;
        let stride = if dir.planar_config == PLANARCONFIG_SEPARATE || dir.samples_per_pixel == 0 {
            1
        } else {
            usize::from(dir.samples_per_pixel)
        };
        let ctx = Self {
            kind,
            stride,
            row_width_pixels,
            bits_per_sample: dir.bits_per_sample,
            is_big_endian_file: dir.is_big_endian,
            tile_or_strip_row_bytes,
        };
        ctx.validate_with_sample_format(sample_format)?;
        Ok(ctx)
    }

    /// Builds a [`PredictorContext`] from a raw `predictor` tag value and [`ChunkInfo`],
    /// validating `chunk.sample_format` for floating-point predictors.
    pub fn from_chunk(predictor: u16, chunk: &ChunkInfo) -> TiffResult<Self> {
        let kind = PredictorKind::from_u16(predictor)?;
        if chunk.row_bytes > TIFF_TMSIZE_T_MAX as u64 {
            return Err(TiffError::integer_overflow(PRED_MODULE));
        }
        let row_bytes = chunk.row_bytes as usize;
        let ctx = Self {
            kind,
            stride: chunk.effective_stride(),
            row_width_pixels: chunk.width as usize,
            bits_per_sample: chunk.bits_per_sample,
            is_big_endian_file: chunk.is_big_endian,
            tile_or_strip_row_bytes: row_bytes,
        };
        ctx.validate_with_sample_format(chunk.sample_format)?;
        Ok(ctx)
    }

    /// Returns `true` when this predictor handles host/file byte-order conversion internally
    /// (matching `tif_predict.c`, which overrides `tif_postdecode` for predictors `2` and `3`).
    pub const fn handles_byte_swap(&self) -> bool {
        !matches!(self.kind, PredictorKind::None)
    }

    /// Validates predictor parameters including `sample_format` (`SAMPLEFORMAT_IEEEFP` required
    /// for [`PredictorKind::FloatingPoint`]).
    pub fn validate_with_sample_format(&self, sample_format: u16) -> TiffResult<()> {
        if self.kind == PredictorKind::FloatingPoint && sample_format != SAMPLEFORMAT_IEEEFP {
            return Err(TiffError::Unsupported(format!(
                "Floating point \"Predictor\" not supported with {sample_format} data format"
            )));
        }
        self.validate()
    }

    /// Validates predictor parameters (`kind`, `bits_per_sample`, `stride`, and `tile_or_strip_row_bytes`).
    pub fn validate(&self) -> TiffResult<()> {
        match self.kind {
            PredictorKind::None => Ok(()),
            PredictorKind::Horizontal => {
                if !matches!(self.bits_per_sample, 8 | 16 | 32 | 64) {
                    return Err(TiffError::Unsupported(format!(
                        "Horizontal differencing Predictor not supported with {}-bit samples",
                        self.bits_per_sample
                    )));
                }
                self.validate_row_layout()
            }
            PredictorKind::FloatingPoint => {
                if !matches!(self.bits_per_sample, 16 | 24 | 32 | 64) {
                    return Err(TiffError::Unsupported(format!(
                        "Floating point Predictor not supported with {}-bit samples",
                        self.bits_per_sample
                    )));
                }
                self.validate_row_layout()
            }
        }
    }

    #[allow(clippy::manual_is_multiple_of)]
    fn validate_row_layout(&self) -> TiffResult<()> {
        if self.stride == 0 {
            return Err(TiffError::invalid_argument(
                PRED_MODULE,
                "Predictor stride must be non-zero in %s",
            ));
        }
        let bps_bytes = usize::from(self.bits_per_sample / 8);
        let pixel_bytes = self
            .stride
            .checked_mul(bps_bytes)
            .ok_or_else(|| TiffError::integer_overflow(PRED_MODULE))?;
        if self.tile_or_strip_row_bytes == 0 || self.tile_or_strip_row_bytes % pixel_bytes != 0 {
            return Err(TiffError::Codec {
                scheme: self.kind.as_u16(),
                message: format!(
                    "Row byte length {} is invalid for stride {} and {}-bit samples",
                    self.tile_or_strip_row_bytes, self.stride, self.bits_per_sample
                ),
            });
        }
        if self.row_width_pixels > 0 {
            let expected = self
                .row_width_pixels
                .checked_mul(pixel_bytes)
                .ok_or_else(|| TiffError::integer_overflow(PRED_MODULE))?;
            if expected != self.tile_or_strip_row_bytes {
                return Err(TiffError::Codec {
                    scheme: self.kind.as_u16(),
                    message: format!(
                        "Row byte length {} does not match width {} * stride {} * {} bytes ({})",
                        self.tile_or_strip_row_bytes,
                        self.row_width_pixels,
                        self.stride,
                        bps_bytes,
                        expected
                    ),
                });
            }
        }
        Ok(())
    }

    fn require_row_len(&self, row: &[u8]) -> TiffResult<()> {
        if row.len() != self.tile_or_strip_row_bytes {
            return Err(TiffError::Codec {
                scheme: self.kind.as_u16(),
                message: format!(
                    "Predictor row length {} does not match expected {}",
                    row.len(),
                    self.tile_or_strip_row_bytes
                ),
            });
        }
        Ok(())
    }

    /// Reconstructs one row in place from compressed-decoded bytes to native (host-endian) samples.
    pub fn decode_row(&self, row: &mut [u8]) -> TiffResult<()> {
        self.validate()?;
        match self.kind {
            PredictorKind::None => Ok(()),
            PredictorKind::Horizontal => {
                self.require_row_len(row)?;
                self.decode_hor_row_with_endian(row, HOST_IS_BIG_ENDIAN);
                Ok(())
            }
            PredictorKind::FloatingPoint => {
                self.require_row_len(row)?;
                let mut scratch = alloc_zeroed_row(row.len())?;
                self.decode_fp_row_with_endian(row, &mut scratch, HOST_IS_BIG_ENDIAN);
                Ok(())
            }
        }
    }

    /// Applies prediction in place on one row of native (host-endian) samples prior to compression.
    pub fn encode_row(&self, row: &mut [u8]) -> TiffResult<()> {
        self.validate()?;
        match self.kind {
            PredictorKind::None => Ok(()),
            PredictorKind::Horizontal => {
                self.require_row_len(row)?;
                self.encode_hor_row_with_endian(row, HOST_IS_BIG_ENDIAN);
                Ok(())
            }
            PredictorKind::FloatingPoint => {
                self.require_row_len(row)?;
                let mut scratch = alloc_zeroed_row(row.len())?;
                self.encode_fp_row_with_endian(row, &mut scratch, HOST_IS_BIG_ENDIAN);
                Ok(())
            }
        }
    }

    /// Reconstructs all rows of a strip or tile buffer in place into native (host-endian) samples,
    /// bounding any scratch row allocation with `tracker`.
    pub fn decode_chunk(&self, buf: &mut [u8], tracker: &mut AllocTracker) -> TiffResult<()> {
        self.decode_chunk_with_host_endian(buf, tracker, HOST_IS_BIG_ENDIAN)
    }

    /// Applies prediction in place across all rows of a strip or tile buffer of native
    /// (host-endian) samples, bounding any scratch row allocation with `tracker`.
    pub fn encode_chunk(&self, buf: &mut [u8], tracker: &mut AllocTracker) -> TiffResult<()> {
        self.encode_chunk_with_host_endian(buf, tracker, HOST_IS_BIG_ENDIAN)
    }

    /// Copies `input` into `out` (tracked via `tracker`) and applies prediction in place across
    /// all rows, rolling back `out` and tracker accounting cleanly on validation or allocation failure.
    #[allow(clippy::manual_is_multiple_of)]
    pub fn encode_chunk_into(
        &self,
        input: &[u8],
        out: &mut Vec<u8>,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        self.validate()?;
        if self.kind != PredictorKind::None && input.len() % self.tile_or_strip_row_bytes != 0 {
            return Err(TiffError::Codec {
                scheme: self.kind.as_u16(),
                message: format!(
                    "Predictor chunk length {} is not a multiple of row bytes {}",
                    input.len(),
                    self.tile_or_strip_row_bytes
                ),
            });
        }
        let start = out.len();
        let delta = tracker.try_reserve_vec(out, input.len(), PRED_MODULE)?;
        out.extend_from_slice(input);
        if let Err(err) = self.encode_chunk(&mut out[start..], tracker) {
            if start == 0 {
                *out = Vec::new();
                tracker.record_free(delta);
            } else {
                let cap_before = out.capacity();
                out.truncate(start);
                out.shrink_to_fit();
                let freed = cap_before.saturating_sub(out.capacity()).min(delta);
                tracker.record_free(freed);
            }
            return Err(err);
        }
        Ok(())
    }

    /// Decodes a multi-row buffer with explicit target word endianness (`host_is_big_endian`),
    /// allowing deterministic testing of both little- and big-endian word output layouts.
    #[allow(clippy::manual_is_multiple_of)]
    pub fn decode_chunk_with_host_endian(
        &self,
        buf: &mut [u8],
        tracker: &mut AllocTracker,
        host_is_big_endian: bool,
    ) -> TiffResult<()> {
        self.validate()?;
        if buf.is_empty() {
            return Ok(());
        }
        let row_bytes = self.tile_or_strip_row_bytes;
        if self.kind != PredictorKind::None && buf.len() % row_bytes != 0 {
            return Err(TiffError::Codec {
                scheme: self.kind.as_u16(),
                message: format!(
                    "Predictor chunk length {} is not a multiple of row bytes {row_bytes}",
                    buf.len()
                ),
            });
        }
        match self.kind {
            PredictorKind::None => Ok(()),
            PredictorKind::Horizontal => {
                for row in buf.chunks_exact_mut(row_bytes) {
                    self.decode_hor_row_with_endian(row, host_is_big_endian);
                }
                Ok(())
            }
            PredictorKind::FloatingPoint => {
                let mut scratch = Vec::new();
                let tracked = tracker.try_reserve_vec(&mut scratch, row_bytes, PRED_MODULE)?;
                scratch.resize(row_bytes, 0);
                for row in buf.chunks_exact_mut(row_bytes) {
                    self.decode_fp_row_with_endian(row, &mut scratch, host_is_big_endian);
                }
                tracker.record_free(tracked);
                Ok(())
            }
        }
    }

    /// Encodes a multi-row buffer with explicit source word endianness (`host_is_big_endian`),
    /// allowing deterministic testing of both little- and big-endian word input layouts.
    #[allow(clippy::manual_is_multiple_of)]
    pub fn encode_chunk_with_host_endian(
        &self,
        buf: &mut [u8],
        tracker: &mut AllocTracker,
        host_is_big_endian: bool,
    ) -> TiffResult<()> {
        self.validate()?;
        if buf.is_empty() {
            return Ok(());
        }
        let row_bytes = self.tile_or_strip_row_bytes;
        if self.kind != PredictorKind::None && buf.len() % row_bytes != 0 {
            return Err(TiffError::Codec {
                scheme: self.kind.as_u16(),
                message: format!(
                    "Predictor chunk length {} is not a multiple of row bytes {row_bytes}",
                    buf.len()
                ),
            });
        }
        match self.kind {
            PredictorKind::None => Ok(()),
            PredictorKind::Horizontal => {
                for row in buf.chunks_exact_mut(row_bytes) {
                    self.encode_hor_row_with_endian(row, host_is_big_endian);
                }
                Ok(())
            }
            PredictorKind::FloatingPoint => {
                let mut scratch = Vec::new();
                let tracked = tracker.try_reserve_vec(&mut scratch, row_bytes, PRED_MODULE)?;
                scratch.resize(row_bytes, 0);
                for row in buf.chunks_exact_mut(row_bytes) {
                    self.encode_fp_row_with_endian(row, &mut scratch, host_is_big_endian);
                }
                tracker.record_free(tracked);
                Ok(())
            }
        }
    }

    /// Decodes a single floating-point row directly into file-endian words (matching the
    /// intermediate big-endian-plane-to-file-endian step of TechNote #3 / `fpAcc` when
    /// `swab` is performed separately).
    pub fn decode_fp_row_to_file_endian(&self, row: &mut [u8], scratch: &mut [u8]) -> TiffResult<()> {
        self.validate()?;
        if self.kind != PredictorKind::FloatingPoint {
            return Err(TiffError::invalid_argument(
                PRED_MODULE,
                "decode_fp_row_to_file_endian requires PredictorKind::FloatingPoint in %s",
            ));
        }
        self.require_row_len(row)?;
        if scratch.len() < row.len() {
            return Err(TiffError::Codec {
                scheme: self.kind.as_u16(),
                message: "Floating-point predictor scratch buffer too small".into(),
            });
        }
        self.decode_fp_row_with_endian(row, &mut scratch[..row.len()], self.is_big_endian_file);
        Ok(())
    }

    fn decode_hor_row_with_endian(&self, row: &mut [u8], host_is_big_endian: bool) {
        let swab = self.bits_per_sample > 8 && self.is_big_endian_file != host_is_big_endian;
        match self.bits_per_sample {
            8 => hor_acc_8(row, self.stride),
            16 => hor_acc_multi::<u16>(row, self.stride, swab, host_is_big_endian),
            32 => hor_acc_multi::<u32>(row, self.stride, swab, host_is_big_endian),
            _ => hor_acc_multi::<u64>(row, self.stride, swab, host_is_big_endian),
        }
    }

    fn encode_hor_row_with_endian(&self, row: &mut [u8], host_is_big_endian: bool) {
        let swab = self.bits_per_sample > 8 && self.is_big_endian_file != host_is_big_endian;
        match self.bits_per_sample {
            8 => hor_diff_8(row, self.stride),
            16 => hor_diff_multi::<u16>(row, self.stride, swab, host_is_big_endian),
            32 => hor_diff_multi::<u32>(row, self.stride, swab, host_is_big_endian),
            _ => hor_diff_multi::<u64>(row, self.stride, swab, host_is_big_endian),
        }
    }

    fn decode_fp_row_with_endian(
        &self,
        row: &mut [u8],
        scratch: &mut [u8],
        output_big_endian: bool,
    ) {
        // Fuse horizontal accumulation straight into `scratch`, then transpose + endian-swap
        // directly back into `row` in two memory passes with zero `copy_from_slice` / `swab`.
        hor_acc_8_into(row, scratch, self.stride);
        let bps_bytes = usize::from(self.bits_per_sample / 8);
        let wc = row.len() / bps_bytes;
        // TechNote #3: byte-planes are always MSB (plane 0) .. LSB (plane bps_bytes - 1).
        match (bps_bytes, output_big_endian) {
            (4, false) => {
                let (p0, r1) = scratch.split_at(wc);
                let (p1, r2) = r1.split_at(wc);
                let (p2, p3) = r2.split_at(wc);
                for (dst, (((&b3, &b2), &b1), &b0)) in
                    row.chunks_exact_mut(4).zip(p3.iter().zip(p2).zip(p1).zip(p0))
                {
                    dst[0] = b3;
                    dst[1] = b2;
                    dst[2] = b1;
                    dst[3] = b0;
                }
            }
            (4, true) => {
                let (p0, r1) = scratch.split_at(wc);
                let (p1, r2) = r1.split_at(wc);
                let (p2, p3) = r2.split_at(wc);
                for (dst, (((&b0, &b1), &b2), &b3)) in
                    row.chunks_exact_mut(4).zip(p0.iter().zip(p1).zip(p2).zip(p3))
                {
                    dst[0] = b0;
                    dst[1] = b1;
                    dst[2] = b2;
                    dst[3] = b3;
                }
            }
            (2, false) => {
                let (p0, p1) = scratch.split_at(wc);
                for (dst, (&b1, &b0)) in row.chunks_exact_mut(2).zip(p1.iter().zip(p0)) {
                    dst[0] = b1;
                    dst[1] = b0;
                }
            }
            (2, true) => {
                let (p0, p1) = scratch.split_at(wc);
                for (dst, (&b0, &b1)) in row.chunks_exact_mut(2).zip(p0.iter().zip(p1)) {
                    dst[0] = b0;
                    dst[1] = b1;
                }
            }
            (3, false) => {
                let (p0, r1) = scratch.split_at(wc);
                let (p1, p2) = r1.split_at(wc);
                for (dst, ((&b2, &b1), &b0)) in
                    row.chunks_exact_mut(3).zip(p2.iter().zip(p1).zip(p0))
                {
                    dst[0] = b2;
                    dst[1] = b1;
                    dst[2] = b0;
                }
            }
            (3, true) => {
                let (p0, r1) = scratch.split_at(wc);
                let (p1, p2) = r1.split_at(wc);
                for (dst, ((&b0, &b1), &b2)) in
                    row.chunks_exact_mut(3).zip(p0.iter().zip(p1).zip(p2))
                {
                    dst[0] = b0;
                    dst[1] = b1;
                    dst[2] = b2;
                }
            }
            _ => {
                // 64-bit IEEE double (bps_bytes == 8).
                let planes: [&[u8]; 8] = std::array::from_fn(|p| &scratch[p * wc..(p + 1) * wc]);
                for (count, dst) in row.chunks_exact_mut(8).enumerate() {
                    if output_big_endian {
                        for (plane, d) in dst.iter_mut().enumerate() {
                            *d = planes[plane][count];
                        }
                    } else {
                        for (plane, d) in dst.iter_mut().enumerate() {
                            *d = planes[7 - plane][count];
                        }
                    }
                }
            }
        }
    }

    fn encode_fp_row_with_endian(
        &self,
        row: &mut [u8],
        scratch: &mut [u8],
        input_big_endian: bool,
    ) {
        let bps_bytes = usize::from(self.bits_per_sample / 8);
        let wc = row.len() / bps_bytes;
        match (bps_bytes, input_big_endian) {
            (4, false) => {
                let (p0, r1) = scratch.split_at_mut(wc);
                let (p1, r2) = r1.split_at_mut(wc);
                let (p2, p3) = r2.split_at_mut(wc);
                for (src, (((d3, d2), d1), d0)) in row
                    .chunks_exact(4)
                    .zip(p3.iter_mut().zip(p2).zip(p1).zip(p0))
                {
                    *d3 = src[0];
                    *d2 = src[1];
                    *d1 = src[2];
                    *d0 = src[3];
                }
            }
            (4, true) => {
                let (p0, r1) = scratch.split_at_mut(wc);
                let (p1, r2) = r1.split_at_mut(wc);
                let (p2, p3) = r2.split_at_mut(wc);
                for (src, (((d0, d1), d2), d3)) in row
                    .chunks_exact(4)
                    .zip(p0.iter_mut().zip(p1).zip(p2).zip(p3))
                {
                    *d0 = src[0];
                    *d1 = src[1];
                    *d2 = src[2];
                    *d3 = src[3];
                }
            }
            (2, false) => {
                let (p0, p1) = scratch.split_at_mut(wc);
                for (src, (d1, d0)) in row.chunks_exact(2).zip(p1.iter_mut().zip(p0)) {
                    *d1 = src[0];
                    *d0 = src[1];
                }
            }
            (2, true) => {
                let (p0, p1) = scratch.split_at_mut(wc);
                for (src, (d0, d1)) in row.chunks_exact(2).zip(p0.iter_mut().zip(p1)) {
                    *d0 = src[0];
                    *d1 = src[1];
                }
            }
            (3, false) => {
                let (p0, r1) = scratch.split_at_mut(wc);
                let (p1, p2) = r1.split_at_mut(wc);
                for (src, ((d2, d1), d0)) in row.chunks_exact(3).zip(p2.iter_mut().zip(p1).zip(p0))
                {
                    *d2 = src[0];
                    *d1 = src[1];
                    *d0 = src[2];
                }
            }
            (3, true) => {
                let (p0, r1) = scratch.split_at_mut(wc);
                let (p1, p2) = r1.split_at_mut(wc);
                for (src, ((d0, d1), d2)) in row.chunks_exact(3).zip(p0.iter_mut().zip(p1).zip(p2))
                {
                    *d0 = src[0];
                    *d1 = src[1];
                    *d2 = src[2];
                }
            }
            _ => {
                for count in 0..wc {
                    let base = count * 8;
                    for plane in 0..8 {
                        let src_idx = if input_big_endian {
                            base + plane
                        } else {
                            base + (7 - plane)
                        };
                        scratch[plane * wc + count] = row[src_idx];
                    }
                }
            }
        }
        hor_diff_8_into(scratch, row, self.stride);
    }
}

fn alloc_zeroed_row(len: usize) -> TiffResult<Vec<u8>> {
    let mut scratch = Vec::new();
    if scratch.try_reserve_exact(len).is_err() {
        return Err(TiffError::out_of_memory(PRED_MODULE, len));
    }
    scratch.resize(len, 0);
    Ok(scratch)
}

fn hor_acc_8(row: &mut [u8], stride: usize) {
    match stride {
        1 => {
            let mut acc = 0_u8;
            for b in row.iter_mut() {
                acc = acc.wrapping_add(*b);
                *b = acc;
            }
        }
        3 => {
            let (mut a0, mut a1, mut a2) = (0_u8, 0_u8, 0_u8);
            for px in row.chunks_exact_mut(3) {
                a0 = a0.wrapping_add(px[0]);
                a1 = a1.wrapping_add(px[1]);
                a2 = a2.wrapping_add(px[2]);
                px[0] = a0;
                px[1] = a1;
                px[2] = a2;
            }
        }
        4 => {
            let (mut a0, mut a1, mut a2, mut a3) = (0_u8, 0_u8, 0_u8, 0_u8);
            for px in row.chunks_exact_mut(4) {
                a0 = a0.wrapping_add(px[0]);
                a1 = a1.wrapping_add(px[1]);
                a2 = a2.wrapping_add(px[2]);
                a3 = a3.wrapping_add(px[3]);
                px[0] = a0;
                px[1] = a1;
                px[2] = a2;
                px[3] = a3;
            }
        }
        _ => {
            for i in stride..row.len() {
                row[i] = row[i].wrapping_add(row[i - stride]);
            }
        }
    }
}

fn hor_acc_8_into(src: &[u8], dst: &mut [u8], stride: usize) {
    match stride {
        1 => {
            let mut acc = 0_u8;
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                acc = acc.wrapping_add(s);
                *d = acc;
            }
        }
        3 => {
            let (mut a0, mut a1, mut a2) = (0_u8, 0_u8, 0_u8);
            for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(3)) {
                a0 = a0.wrapping_add(s[0]);
                a1 = a1.wrapping_add(s[1]);
                a2 = a2.wrapping_add(s[2]);
                d[0] = a0;
                d[1] = a1;
                d[2] = a2;
            }
        }
        4 => {
            let (mut a0, mut a1, mut a2, mut a3) = (0_u8, 0_u8, 0_u8, 0_u8);
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                a0 = a0.wrapping_add(s[0]);
                a1 = a1.wrapping_add(s[1]);
                a2 = a2.wrapping_add(s[2]);
                a3 = a3.wrapping_add(s[3]);
                d[0] = a0;
                d[1] = a1;
                d[2] = a2;
                d[3] = a3;
            }
        }
        _ => {
            let n = src.len().min(dst.len());
            let head = stride.min(n);
            dst[..head].copy_from_slice(&src[..head]);
            for i in head..n {
                dst[i] = src[i].wrapping_add(dst[i - stride]);
            }
        }
    }
}

fn hor_diff_8(row: &mut [u8], stride: usize) {
    match stride {
        1 => {
            let mut prev = 0_u8;
            for b in row.iter_mut() {
                let cur = *b;
                *b = cur.wrapping_sub(prev);
                prev = cur;
            }
        }
        3 => {
            let (mut p0, mut p1, mut p2) = (0_u8, 0_u8, 0_u8);
            for px in row.chunks_exact_mut(3) {
                let (c0, c1, c2) = (px[0], px[1], px[2]);
                px[0] = c0.wrapping_sub(p0);
                px[1] = c1.wrapping_sub(p1);
                px[2] = c2.wrapping_sub(p2);
                p0 = c0;
                p1 = c1;
                p2 = c2;
            }
        }
        4 => {
            let (mut p0, mut p1, mut p2, mut p3) = (0_u8, 0_u8, 0_u8, 0_u8);
            for px in row.chunks_exact_mut(4) {
                let (c0, c1, c2, c3) = (px[0], px[1], px[2], px[3]);
                px[0] = c0.wrapping_sub(p0);
                px[1] = c1.wrapping_sub(p1);
                px[2] = c2.wrapping_sub(p2);
                px[3] = c3.wrapping_sub(p3);
                p0 = c0;
                p1 = c1;
                p2 = c2;
                p3 = c3;
            }
        }
        _ => {
            for i in (stride..row.len()).rev() {
                row[i] = row[i].wrapping_sub(row[i - stride]);
            }
        }
    }
}

fn hor_diff_8_into(src: &[u8], dst: &mut [u8], stride: usize) {
    match stride {
        1 => {
            let mut prev = 0_u8;
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                *d = s.wrapping_sub(prev);
                prev = s;
            }
        }
        3 => {
            let (mut p0, mut p1, mut p2) = (0_u8, 0_u8, 0_u8);
            for (d, s) in dst.chunks_exact_mut(3).zip(src.chunks_exact(3)) {
                d[0] = s[0].wrapping_sub(p0);
                d[1] = s[1].wrapping_sub(p1);
                d[2] = s[2].wrapping_sub(p2);
                p0 = s[0];
                p1 = s[1];
                p2 = s[2];
            }
        }
        4 => {
            let (mut p0, mut p1, mut p2, mut p3) = (0_u8, 0_u8, 0_u8, 0_u8);
            for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                d[0] = s[0].wrapping_sub(p0);
                d[1] = s[1].wrapping_sub(p1);
                d[2] = s[2].wrapping_sub(p2);
                d[3] = s[3].wrapping_sub(p3);
                p0 = s[0];
                p1 = s[1];
                p2 = s[2];
                p3 = s[3];
            }
        }
        _ => {
            let n = src.len().min(dst.len());
            let head = stride.min(n);
            dst[..head].copy_from_slice(&src[..head]);
            for i in head..n {
                dst[i] = src[i].wrapping_sub(src[i - stride]);
            }
        }
    }
}

trait HorWord: Copy {
    const BYTES: usize;
    fn read_le(chunk: &[u8]) -> Self;
    fn read_be(chunk: &[u8]) -> Self;
    fn write_le(self, chunk: &mut [u8]);
    fn write_be(self, chunk: &mut [u8]);
    fn wrap_add(self, rhs: Self) -> Self;
    fn wrap_sub(self, rhs: Self) -> Self;
}

impl HorWord for u16 {
    const BYTES: usize = 2;
    #[inline(always)]
    fn read_le(chunk: &[u8]) -> Self {
        Self::from_le_bytes([chunk[0], chunk[1]])
    }
    #[inline(always)]
    fn read_be(chunk: &[u8]) -> Self {
        Self::from_be_bytes([chunk[0], chunk[1]])
    }
    #[inline(always)]
    fn write_le(self, chunk: &mut [u8]) {
        chunk.copy_from_slice(&self.to_le_bytes());
    }
    #[inline(always)]
    fn write_be(self, chunk: &mut [u8]) {
        chunk.copy_from_slice(&self.to_be_bytes());
    }
    #[inline(always)]
    fn wrap_add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
    #[inline(always)]
    fn wrap_sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

impl HorWord for u32 {
    const BYTES: usize = 4;
    #[inline(always)]
    fn read_le(chunk: &[u8]) -> Self {
        Self::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
    }
    #[inline(always)]
    fn read_be(chunk: &[u8]) -> Self {
        Self::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
    }
    #[inline(always)]
    fn write_le(self, chunk: &mut [u8]) {
        chunk.copy_from_slice(&self.to_le_bytes());
    }
    #[inline(always)]
    fn write_be(self, chunk: &mut [u8]) {
        chunk.copy_from_slice(&self.to_be_bytes());
    }
    #[inline(always)]
    fn wrap_add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
    #[inline(always)]
    fn wrap_sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

impl HorWord for u64 {
    const BYTES: usize = 8;
    #[inline(always)]
    fn read_le(chunk: &[u8]) -> Self {
        Self::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ])
    }
    #[inline(always)]
    fn read_be(chunk: &[u8]) -> Self {
        Self::from_be_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ])
    }
    #[inline(always)]
    fn write_le(self, chunk: &mut [u8]) {
        chunk.copy_from_slice(&self.to_le_bytes());
    }
    #[inline(always)]
    fn write_be(self, chunk: &mut [u8]) {
        chunk.copy_from_slice(&self.to_be_bytes());
    }
    #[inline(always)]
    fn wrap_add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
    #[inline(always)]
    fn wrap_sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

#[inline(always)]
fn hor_acc_multi<T: HorWord>(row: &mut [u8], stride: usize, swab: bool, host_be: bool) {
    let n = T::BYTES;
    let count = row.len() / n;
    let h_read = if host_be { T::read_be } else { T::read_le };
    let h_write = if host_be { T::write_be } else { T::write_le };
    if swab {
        let f_read = if host_be { T::read_le } else { T::read_be };
        for slot in row.chunks_exact_mut(n).take(stride.min(count)) {
            h_write(f_read(slot), slot);
        }
        for i in stride..count {
            let prev = h_read(&row[(i - stride) * n..(i - stride + 1) * n]);
            let cur = f_read(&row[i * n..(i + 1) * n]);
            h_write(cur.wrap_add(prev), &mut row[i * n..(i + 1) * n]);
        }
    } else {
        for i in stride..count {
            let prev = h_read(&row[(i - stride) * n..(i - stride + 1) * n]);
            let cur = h_read(&row[i * n..(i + 1) * n]);
            h_write(cur.wrap_add(prev), &mut row[i * n..(i + 1) * n]);
        }
    }
}

#[inline(always)]
fn hor_diff_multi<T: HorWord>(row: &mut [u8], stride: usize, swab: bool, host_be: bool) {
    let n = T::BYTES;
    let count = row.len() / n;
    let h_read = if host_be { T::read_be } else { T::read_le };
    let h_write = if host_be { T::write_be } else { T::write_le };
    if swab {
        let f_write = if host_be { T::write_le } else { T::write_be };
        for i in (stride..count).rev() {
            let prev = h_read(&row[(i - stride) * n..(i - stride + 1) * n]);
            let cur = h_read(&row[i * n..(i + 1) * n]);
            f_write(cur.wrap_sub(prev), &mut row[i * n..(i + 1) * n]);
        }
        for slot in row.chunks_exact_mut(n).take(stride.min(count)) {
            f_write(h_read(slot), slot);
        }
    } else {
        for i in (stride..count).rev() {
            let prev = h_read(&row[(i - stride) * n..(i - stride + 1) * n]);
            let cur = h_read(&row[i * n..(i + 1) * n]);
            h_write(cur.wrap_sub(prev), &mut row[i * n..(i + 1) * n]);
        }
    }
}

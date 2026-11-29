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

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::math::TIFF_TMSIZE_T_MAX;
use tiff_core::swab::{
    swab_16bit_data, swab_32bit_data, swab_64bit_data, swab_array_of_triples,
};
use tiff_core::tags::{
    PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL, PREDICTOR_NONE,
    TIFFTAG_PREDICTOR,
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
    /// Builds a [`PredictorContext`] from a directory snapshot, pixel row width, and row byte size.
    pub fn from_snapshot(
        dir: &CodecDirSnapshot,
        row_width_pixels: usize,
        tile_or_strip_row_bytes: usize,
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
        ctx.validate()?;
        Ok(ctx)
    }

    /// Builds a [`PredictorContext`] from a raw `predictor` tag value and [`ChunkInfo`].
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
        ctx.validate()?;
        Ok(ctx)
    }

    /// Returns `true` when this predictor handles host/file byte-order conversion internally
    /// (matching `tif_predict.c`, which overrides `tif_postdecode` for predictors `2` and `3`).
    pub const fn handles_byte_swap(&self) -> bool {
        !matches!(self.kind, PredictorKind::None)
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
                let mut scratch = vec![0_u8; row.len()];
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
                let mut scratch = vec![0_u8; row.len()];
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
    /// all rows, rolling back `out` on validation or allocation failure.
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
            out.truncate(start);
            tracker.record_free(delta);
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
        if swab {
            swab_samples(row, self.bits_per_sample);
        }
        match self.bits_per_sample {
            8 => hor_acc_8(row, self.stride),
            16 => hor_acc_multi::<u16>(row, self.stride, host_is_big_endian),
            32 => hor_acc_multi::<u32>(row, self.stride, host_is_big_endian),
            _ => hor_acc_multi::<u64>(row, self.stride, host_is_big_endian),
        }
    }

    fn encode_hor_row_with_endian(&self, row: &mut [u8], host_is_big_endian: bool) {
        match self.bits_per_sample {
            8 => hor_diff_8(row, self.stride),
            16 => hor_diff_multi::<u16>(row, self.stride, host_is_big_endian),
            32 => hor_diff_multi::<u32>(row, self.stride, host_is_big_endian),
            _ => hor_diff_multi::<u64>(row, self.stride, host_is_big_endian),
        }
        let swab = self.bits_per_sample > 8 && self.is_big_endian_file != host_is_big_endian;
        if swab {
            swab_samples(row, self.bits_per_sample);
        }
    }

    fn decode_fp_row_with_endian(
        &self,
        row: &mut [u8],
        scratch: &mut [u8],
        output_big_endian: bool,
    ) {
        hor_acc_8(row, self.stride);
        scratch.copy_from_slice(row);
        let bps_bytes = usize::from(self.bits_per_sample / 8);
        let wc = row.len() / bps_bytes;
        // TechNote #3: byte-planes are always MSB (plane 0) .. LSB (plane bps_bytes - 1).
        for count in 0..wc {
            let base = count * bps_bytes;
            for plane in 0..bps_bytes {
                row[base + plane] = scratch[plane * wc + count];
            }
        }
        if !output_big_endian {
            swab_samples(row, self.bits_per_sample);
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
        for count in 0..wc {
            let base = count * bps_bytes;
            for plane in 0..bps_bytes {
                let src_idx = if input_big_endian {
                    base + plane
                } else {
                    base + (bps_bytes - 1 - plane)
                };
                scratch[plane * wc + count] = row[src_idx];
            }
        }
        row.copy_from_slice(scratch);
        hor_diff_8(row, self.stride);
    }
}

fn swab_samples(row: &mut [u8], bits_per_sample: u16) {
    match bits_per_sample {
        16 => swab_16bit_data(row),
        24 => swab_array_of_triples(row),
        32 => swab_32bit_data(row),
        _ => swab_64bit_data(row),
    }
}

fn hor_acc_8(row: &mut [u8], stride: usize) {
    for i in stride..row.len() {
        row[i] = row[i].wrapping_add(row[i - stride]);
    }
}

fn hor_diff_8(row: &mut [u8], stride: usize) {
    for i in (stride..row.len()).rev() {
        row[i] = row[i].wrapping_sub(row[i - stride]);
    }
}

trait HorWord: Copy {
    const BYTES: usize;
    fn read_endian(chunk: &[u8], big_endian: bool) -> Self;
    fn write_endian(self, chunk: &mut [u8], big_endian: bool);
    fn wrap_add(self, rhs: Self) -> Self;
    fn wrap_sub(self, rhs: Self) -> Self;
}

impl HorWord for u16 {
    const BYTES: usize = 2;
    fn read_endian(chunk: &[u8], big_endian: bool) -> Self {
        let arr = [chunk[0], chunk[1]];
        if big_endian {
            Self::from_be_bytes(arr)
        } else {
            Self::from_le_bytes(arr)
        }
    }
    fn write_endian(self, chunk: &mut [u8], big_endian: bool) {
        let bytes = if big_endian {
            self.to_be_bytes()
        } else {
            self.to_le_bytes()
        };
        chunk.copy_from_slice(&bytes);
    }
    fn wrap_add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
    fn wrap_sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

impl HorWord for u32 {
    const BYTES: usize = 4;
    fn read_endian(chunk: &[u8], big_endian: bool) -> Self {
        let arr = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if big_endian {
            Self::from_be_bytes(arr)
        } else {
            Self::from_le_bytes(arr)
        }
    }
    fn write_endian(self, chunk: &mut [u8], big_endian: bool) {
        let bytes = if big_endian {
            self.to_be_bytes()
        } else {
            self.to_le_bytes()
        };
        chunk.copy_from_slice(&bytes);
    }
    fn wrap_add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
    fn wrap_sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

impl HorWord for u64 {
    const BYTES: usize = 8;
    fn read_endian(chunk: &[u8], big_endian: bool) -> Self {
        let arr = [
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ];
        if big_endian {
            Self::from_be_bytes(arr)
        } else {
            Self::from_le_bytes(arr)
        }
    }
    fn write_endian(self, chunk: &mut [u8], big_endian: bool) {
        let bytes = if big_endian {
            self.to_be_bytes()
        } else {
            self.to_le_bytes()
        };
        chunk.copy_from_slice(&bytes);
    }
    fn wrap_add(self, rhs: Self) -> Self {
        self.wrapping_add(rhs)
    }
    fn wrap_sub(self, rhs: Self) -> Self {
        self.wrapping_sub(rhs)
    }
}

fn hor_acc_multi<T: HorWord>(row: &mut [u8], stride: usize, big_endian: bool) {
    let n = T::BYTES;
    let count = row.len() / n;
    for i in stride..count {
        let prev = T::read_endian(&row[(i - stride) * n..(i - stride + 1) * n], big_endian);
        let cur = T::read_endian(&row[i * n..(i + 1) * n], big_endian);
        cur.wrap_add(prev)
            .write_endian(&mut row[i * n..(i + 1) * n], big_endian);
    }
}

fn hor_diff_multi<T: HorWord>(row: &mut [u8], stride: usize, big_endian: bool) {
    let n = T::BYTES;
    let count = row.len() / n;
    for i in (stride..count).rev() {
        let prev = T::read_endian(&row[(i - stride) * n..(i - stride + 1) * n], big_endian);
        let cur = T::read_endian(&row[i * n..(i + 1) * n], big_endian);
        cur.wrap_sub(prev)
            .write_endian(&mut row[i * n..(i + 1) * n], big_endian);
    }
}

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

//! Checked 64-bit strip/tile layout geometry and strip chopping matching LibTIFF 4.7.2.

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::math::{
    add_64, cast_u64_to_u32, compute_row_size_64, howmany8_64, multiply_32, multiply_64,
};
use tiff_core::tags::{
    COMPRESSION_NONE, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG,
    PLANARCONFIG_SEPARATE, SAMPLEFORMAT_UINT, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLESPERPIXEL,
    TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_YCBCRSUBSAMPLING,
};

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod geometry_tests;

/// Default target byte size per strip used by `TIFFDefaultStripSize` and Classic strip chopping.
pub const STRIPCHOP_DEFAULT_SIZE: u64 = 8192;
/// Maximum single strip byte size (`0x7FFF_FFFF`, 2 GiB - 1) before `TryChopUpUncompressedBigTiff` splits strips.
pub const BIGTIFF_CHOP_THRESHOLD: u64 = i32::MAX as u64;
/// Target byte size per strip (`512 MiB`) when chopping huge BigTIFF strips.
pub const BIGTIFF_CHOP_TARGET_SIZE: u64 = 0x2000_0000;

const _: () = assert!(
    (((u32::MAX as u128 * u16::MAX as u128).div_ceil(8)) * u16::MAX as u128) <= u64::MAX as u128
);
const _: () = assert!((u32::MAX as u128) * (BIGTIFF_CHOP_THRESHOLD as u128) <= u64::MAX as u128);
const _: () = assert!(u32::MAX as usize <= isize::MAX as usize);

/// Core TIFF image geometry fields used for scanline, strip, tile, and chop calculations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGeometry {
    /// Image width in pixels (`ImageWidth`, tag 256).
    pub width: u32,
    /// Image height in rows (`ImageLength`, tag 257).
    pub length: u32,
    /// Image Z-depth in slices (`ImageDepth`, tag 32997, default `1`).
    pub image_depth: u32,
    /// Bits per sample (`BitsPerSample`, tag 258, default `1`).
    pub bits_per_sample: u16,
    /// Samples per pixel (`SamplesPerPixel`, tag 277, default `1`).
    pub samples_per_pixel: u16,
    /// Sample storage organization (`PlanarConfig`, tag 284, default `PLANARCONFIG_CONTIG`).
    pub planar_config: u16,
    /// Tile width in pixels (`TileWidth`, tag 322, `0` when stripped).
    pub tile_width: u32,
    /// Tile height in rows (`TileLength`, tag 323, `0` when stripped).
    pub tile_length: u32,
    /// Tile depth in slices (`TileDepth`, tag 32998, default `1`).
    pub tile_depth: u32,
    /// Rows per strip (`RowsPerStrip`, tag 278, default `u32::MAX`).
    pub rows_per_strip: u32,
    /// Photometric interpretation (`PhotometricInterpretation`, tag 262).
    pub photometric: u16,
    /// Horizontal and vertical YCbCr chroma subsampling factors (`[2, 2]` default).
    pub ycbcr_subsampling: [u16; 2],
    /// Sample numeric format (`SampleFormat`, tag 339, default `SAMPLEFORMAT_UINT`).
    pub sample_format: u16,
    /// Compression scheme (`Compression`, tag 259, default `COMPRESSION_NONE`).
    pub compression: u16,
}

impl Default for ImageGeometry {
    fn default() -> Self {
        Self {
            width: 0,
            length: 0,
            image_depth: 1,
            bits_per_sample: 1,
            samples_per_pixel: 1,
            planar_config: PLANARCONFIG_CONTIG,
            tile_width: 0,
            tile_length: 0,
            tile_depth: 1,
            rows_per_strip: u32::MAX,
            photometric: PHOTOMETRIC_MINISBLACK,
            ycbcr_subsampling: [2, 2],
            sample_format: SAMPLEFORMAT_UINT,
            compression: COMPRESSION_NONE,
        }
    }
}

/// Virtual strip array produced by Classic or BigTIFF uncompressed strip chopping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoppedStripLayout {
    /// New virtual `RowsPerStrip`.
    pub rows_per_strip: u32,
    /// Virtual strip byte offsets.
    pub offsets: Vec<u64>,
    /// Virtual strip byte counts.
    pub byte_counts: Vec<u64>,
}

fn validate_subsampling_factor(val: u16, axis: &str) -> TiffResult<u16> {
    if matches!(val, 1 | 2 | 4) {
        Ok(val)
    } else {
        Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_YCBCRSUBSAMPLING,
            message: format!("Invalid YCbCr {axis} subsampling factor {val} (expected 1, 2, or 4)"),
        })
    }
}

impl ImageGeometry {
    /// Returns `true` if tile dimensions are configured (`tile_width > 0 || tile_length > 0`).
    pub const fn is_tiled(&self) -> bool {
        self.tile_width > 0 || self.tile_length > 0
    }

    fn ycbcr_yblock_bytes(&self, span_x: u32, module: &str) -> TiffResult<(u64, u16)> {
        if self.samples_per_pixel != 3 {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_SAMPLESPERPIXEL,
                message: format!(
                    "Invalid td_samplesperpixel value {} for YCbCr packed storage",
                    self.samples_per_pixel
                ),
            });
        }
        if span_x == 0
            || self.ycbcr_subsampling[0] == 0
            || self.ycbcr_subsampling[1] == 0
            || self.bits_per_sample == 0
        {
            return Err(TiffError::invalid_argument(
                module.to_owned(),
                "Zero dimension, subsampling, or bit depth for YCbCr storage in %s",
            ));
        }
        let sub_x = validate_subsampling_factor(self.ycbcr_subsampling[0], "horizontal")?;
        let sub_y = validate_subsampling_factor(self.ycbcr_subsampling[1], "vertical")?;
        let sampling_area = u64::from(sub_x) * u64::from(sub_y);
        let samples_per_block = sampling_area + 2;
        // sub_x is in {1,2,4} and span_x is u32, so x_blocks * samples_per_block * bps fits u64.
        let x_blocks = u64::from(span_x).div_ceil(u64::from(sub_x));
        let bits = x_blocks * samples_per_block * u64::from(self.bits_per_sample);
        Ok((howmany8_64(bits), sub_y))
    }

    fn is_packed_ycbcr(&self, is_upsampled: bool) -> bool {
        self.planar_config == PLANARCONFIG_CONTIG
            && self.photometric == PHOTOMETRIC_YCBCR
            && !is_upsampled
    }

    /// Computes encoded/stored scanline byte size (`TIFFScanlineSize64`) assuming non-upsampled decoding.
    pub fn scanline_size64(&self) -> TiffResult<u64> {
        self.scanline_size64_upsampled(false)
    }

    /// Computes stored scanline byte size (`TIFFScanlineSize64`), accounting for upsampling state.
    pub fn scanline_size64_upsampled(&self, is_upsampled: bool) -> TiffResult<u64> {
        const MOD: &str = "TIFFScanlineSize64";
        let bytes = if self.planar_config == PLANARCONFIG_CONTIG {
            if self.photometric == PHOTOMETRIC_YCBCR
                && self.samples_per_pixel == 3
                && !is_upsampled
            {
                let (yblock_bytes, sub_y) = self.ycbcr_yblock_bytes(self.width, MOD)?;
                yblock_bytes / u64::from(sub_y)
            } else {
                compute_row_size_64(self.width, self.samples_per_pixel, self.bits_per_sample)
            }
        } else {
            compute_row_size_64(self.width, 1, self.bits_per_sample)
        };

        if bytes == 0 {
            return Err(TiffError::invalid_argument(
                MOD,
                "Computed scanline size is zero in %s",
            ));
        }
        Ok(bytes)
    }

    /// Computes unpacked raster scanline byte size (`TIFFRasterScanlineSize64`) across all samples.
    pub fn raster_scanline_size64(&self) -> TiffResult<u64> {
        const MOD: &str = "TIFFRasterScanlineSize64";
        let bytes = if self.planar_config == PLANARCONFIG_SEPARATE {
            let per_plane = compute_row_size_64(self.width, 1, self.bits_per_sample);
            per_plane * u64::from(self.samples_per_pixel)
        } else {
            compute_row_size_64(self.width, self.samples_per_pixel, self.bits_per_sample)
        };
        if bytes == 0 {
            return Err(TiffError::invalid_argument(
                MOD,
                "Computed raster scanline size is zero in %s",
            ));
        }
        Ok(bytes)
    }

    fn ycbcr_strile_bytes(&self, span_x: u32, nrows: u32, module: &str) -> TiffResult<u64> {
        let (yblock_bytes, sub_y) = self.ycbcr_yblock_bytes(span_x, module)?;
        let y_blocks = u64::from(nrows).div_ceil(u64::from(sub_y));
        multiply_64(yblock_bytes, y_blocks, module)
    }

    /// Computes byte size of a strip containing `nrows` rows (`TIFFVStripSize64`).
    pub fn vstrip_size64(&self, nrows: u32) -> TiffResult<u64> {
        self.vstrip_size64_upsampled(nrows, false)
    }

    /// Computes byte size of a strip containing `nrows` rows (`TIFFVStripSize64`), given `is_upsampled`.
    pub fn vstrip_size64_upsampled(&self, nrows: u32, is_upsampled: bool) -> TiffResult<u64> {
        const MOD: &str = "TIFFVStripSize64";
        let rows = if nrows == u32::MAX {
            self.length
        } else {
            nrows
        };
        if rows == 0 {
            return Ok(0);
        }
        if self.is_packed_ycbcr(is_upsampled) {
            self.ycbcr_strile_bytes(self.width, rows, MOD)
        } else {
            let scanline = self.scanline_size64_upsampled(is_upsampled)?;
            multiply_64(u64::from(rows), scanline, MOD)
        }
    }

    fn effective_rows_per_strip(&self) -> u32 {
        if self.rows_per_strip == 0 || self.rows_per_strip > self.length {
            self.length
        } else {
            self.rows_per_strip
        }
    }

    /// Computes nominal strip byte size (`TIFFStripSize64`), clamping `rows_per_strip == 0` or `> length` to `length`.
    pub fn strip_size64(&self) -> TiffResult<u64> {
        self.strip_size64_upsampled(false)
    }

    /// Computes nominal strip byte size (`TIFFStripSize64`), accounting for `is_upsampled`.
    pub fn strip_size64_upsampled(&self, is_upsampled: bool) -> TiffResult<u64> {
        self.vstrip_size64_upsampled(self.effective_rows_per_strip(), is_upsampled)
    }

    /// Computes the expected uncompressed byte size of `strip` (handling a shorter final strip).
    pub fn expected_strip_size64(&self, strip: u32) -> TiffResult<u64> {
        let (nstrips, per_plane) = self.number_of_strips_with_plane()?;
        if strip >= nstrips {
            return Err(TiffError::InvalidIfd(format!(
                "Strip index {strip} out of range (max {nstrips})"
            )));
        }
        let eff_rps = self.effective_rows_per_strip();
        let row_start = (strip % per_plane).saturating_mul(eff_rps);
        let nrows = self.length.saturating_sub(row_start).min(eff_rps);
        self.vstrip_size64(nrows)
    }

    /// Returns the raw byte count of `strip` (`TIFFRawStripSize64`), validating non-zero directory counts when provided.
    pub fn raw_strip_size64(
        &self,
        strip: u32,
        strip_byte_counts: Option<&[u64]>,
    ) -> TiffResult<u64> {
        let nstrips = self.number_of_strips()?;
        if strip >= nstrips {
            return Err(TiffError::InvalidIfd(format!(
                "Strip index {strip} out of range (max {nstrips})"
            )));
        }
        if let Some(counts) = strip_byte_counts {
            let count = counts.get(strip as usize).copied().ok_or_else(|| {
                TiffError::InvalidTagValue {
                    tag: TIFFTAG_STRIPBYTECOUNTS,
                    message: format!("Missing StripByteCounts entry for strip {strip}"),
                }
            })?;
            if count == 0 {
                return Err(TiffError::InvalidTagValue {
                    tag: TIFFTAG_STRIPBYTECOUNTS,
                    message: format!("Invalid zero byte count for strip {strip}"),
                });
            }
            Ok(count)
        } else {
            self.expected_strip_size64(strip)
        }
    }

    fn strips_per_plane(&self) -> TiffResult<u32> {
        if self.rows_per_strip == 0 {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_ROWSPERSTRIP,
                message: "RowsPerStrip must be non-zero".to_owned(),
            });
        }
        if self.rows_per_strip == u32::MAX {
            return Ok(1);
        }
        Ok(self.length.div_ceil(self.rows_per_strip))
    }

    fn number_of_strips_with_plane(&self) -> TiffResult<(u32, u32)> {
        const MOD: &str = "TIFFNumberOfStrips";
        let per_plane = self.strips_per_plane()?;
        let total = if self.planar_config == PLANARCONFIG_SEPARATE {
            multiply_32(per_plane, u32::from(self.samples_per_pixel), MOD)?
        } else {
            per_plane
        };
        Ok((total, per_plane))
    }

    /// Computes total number of strips (`TIFFNumberOfStrips`).
    pub fn number_of_strips(&self) -> TiffResult<u32> {
        self.number_of_strips_with_plane().map(|(total, _)| total)
    }

    /// Computes the strip index containing `row` and `sample` (`TIFFComputeStrip`).
    pub fn compute_strip(&self, row: u32, sample: u16) -> TiffResult<u32> {
        const MOD: &str = "TIFFComputeStrip";
        let per_plane = u64::from(self.strips_per_plane()?);
        let base_strip = u64::from(row / self.rows_per_strip);
        if self.planar_config == PLANARCONFIG_SEPARATE {
            if sample >= self.samples_per_pixel {
                return Err(TiffError::InvalidTagValue {
                    tag: TIFFTAG_SAMPLESPERPIXEL,
                    message: format!(
                        "Sample {sample} out of range (max {})",
                        self.samples_per_pixel
                    ),
                });
            }
            let idx = base_strip + u64::from(sample) * per_plane;
            cast_u64_to_u32(idx, MOD)
        } else {
            cast_u64_to_u32(base_strip, MOD)
        }
    }

    /// Suggests a default `RowsPerStrip` targeting ~8 KiB strips (`TIFFDefaultStripSize`).
    ///
    /// Signed values `< 1` (`0` or `>= 0x8000_0000`, e.g. `-1`) are treated as unspecified,
    /// matching LibTIFF `TIFFDefaultStripSize`.
    pub fn default_strip_size(&self, request: u32) -> TiffResult<u32> {
        if (request as i32) >= 1 {
            return Ok(request);
        }
        let scanline = self.scanline_size64()?;
        let rows = (STRIPCHOP_DEFAULT_SIZE / scanline).max(1);
        Ok(rows.min(u64::from(u32::MAX)) as u32)
    }

    fn resolved_tile_dims(&self) -> (u32, u32, u32) {
        if self.tile_width == 0 && self.tile_length == 0 {
            let tl = if self.rows_per_strip == 0 {
                0
            } else {
                self.effective_rows_per_strip()
            };
            (self.width, tl, self.tile_depth)
        } else {
            (self.tile_width, self.tile_length, self.tile_depth)
        }
    }

    fn require_tile_dims(&self, module: &str) -> TiffResult<(u32, u32, u32)> {
        let (tw, tl, td) = self.resolved_tile_dims();
        if tw == 0 || tl == 0 || td == 0 {
            return Err(TiffError::invalid_argument(
                module.to_owned(),
                "Non-zero tile dimensions required in %s",
            ));
        }
        Ok((tw, tl, td))
    }

    /// Computes byte size of one uncompressed tile row (`TIFFTileRowSize64`).
    pub fn tile_row_size64(&self) -> TiffResult<u64> {
        const MOD: &str = "TIFFTileRowSize64";
        let (tw, tl, _) = self.resolved_tile_dims();
        if tw == 0 || tl == 0 {
            return Err(TiffError::invalid_argument(
                MOD,
                "TileWidth and TileLength must be non-zero in %s",
            ));
        }
        let spp = if self.planar_config == PLANARCONFIG_CONTIG {
            if self.samples_per_pixel == 0 {
                return Err(TiffError::InvalidTagValue {
                    tag: TIFFTAG_SAMPLESPERPIXEL,
                    message: "SamplesPerPixel must be non-zero".to_owned(),
                });
            }
            self.samples_per_pixel
        } else {
            1
        };
        let bytes = compute_row_size_64(tw, spp, self.bits_per_sample);
        if bytes == 0 {
            return Err(TiffError::invalid_argument(
                MOD,
                "Computed tile row size is zero in %s",
            ));
        }
        Ok(bytes)
    }

    /// Computes byte size of `nrows` rows within a tile (`TIFFVTileSize64`).
    pub fn vtile_size64(&self, nrows: u32) -> TiffResult<u64> {
        self.vtile_size64_upsampled(nrows, false)
    }

    /// Computes byte size of `nrows` rows within a tile (`TIFFVTileSize64`), accounting for `is_upsampled`.
    pub fn vtile_size64_upsampled(&self, nrows: u32, is_upsampled: bool) -> TiffResult<u64> {
        const MOD: &str = "TIFFVTileSize64";
        let (tw, _, _) = self.require_tile_dims(MOD)?;
        if nrows == 0 {
            return Ok(0);
        }
        if self.is_packed_ycbcr(is_upsampled) {
            self.ycbcr_strile_bytes(tw, nrows, MOD)
        } else {
            let row_bytes = self.tile_row_size64()?;
            multiply_64(u64::from(nrows), row_bytes, MOD)
        }
    }

    /// Computes full tile byte size (`TIFFTileSize64`).
    pub fn tile_size64(&self) -> TiffResult<u64> {
        self.tile_size64_upsampled(false)
    }

    /// Computes full tile byte size (`TIFFTileSize64`), accounting for `is_upsampled`.
    pub fn tile_size64_upsampled(&self, is_upsampled: bool) -> TiffResult<u64> {
        let (_, tl, _) = self.require_tile_dims("TIFFTileSize64")?;
        self.vtile_size64_upsampled(tl, is_upsampled)
    }

    fn effective_tile_extents(&self, module: &str) -> TiffResult<(u32, u32, u32, u32)> {
        let dz = if self.image_depth == 0 {
            1
        } else {
            self.image_depth
        };
        let (raw_tw, raw_tl, raw_td) = self.resolved_tile_dims();
        let tw = if raw_tw == u32::MAX {
            self.width
        } else {
            raw_tw
        };
        let tl = if raw_tl == u32::MAX {
            self.length
        } else {
            raw_tl
        };
        let td = if raw_td == u32::MAX {
            dz
        } else {
            raw_td
        };
        if tw == 0 || tl == 0 || td == 0 {
            return Err(TiffError::invalid_argument(
                module.to_owned(),
                "Non-zero tile dimensions required in %s",
            ));
        }
        Ok((tw, tl, td, dz))
    }

    /// Validates tile coordinates `(x, y, z, sample)` against image bounds (`TIFFCheckTile`).
    pub fn check_tile(&self, x: u32, y: u32, z: u32, sample: u16) -> TiffResult<()> {
        if x >= self.width {
            return Err(TiffError::InvalidArgument {
                module: "TIFFCheckTile".into(),
                fmt: "Col out of range in %s",
            });
        }
        if y >= self.length {
            return Err(TiffError::InvalidArgument {
                module: "TIFFCheckTile".into(),
                fmt: "Row out of range in %s",
            });
        }
        let dz = if self.image_depth == 0 {
            1
        } else {
            self.image_depth
        };
        if z >= dz {
            return Err(TiffError::InvalidArgument {
                module: "TIFFCheckTile".into(),
                fmt: "Depth out of range in %s",
            });
        }
        if self.planar_config == PLANARCONFIG_SEPARATE && sample >= self.samples_per_pixel {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_SAMPLESPERPIXEL,
                message: format!(
                    "Sample {sample} out of range (max {})",
                    self.samples_per_pixel
                ),
            });
        }
        Ok(())
    }

    /// Computes linear tile index for `(x, y, z, sample)` (`TIFFComputeTile`).
    pub fn compute_tile(&self, x: u32, y: u32, z: u32, sample: u16) -> TiffResult<u32> {
        const MOD: &str = "TIFFComputeTile";
        let (tw, tl, td, dz) = self.effective_tile_extents(MOD)?;
        let z_clamped = if dz == 1 { 0 } else { z };
        let tiles_across = u64::from(self.width.div_ceil(tw));
        let tiles_down = u64::from(self.length.div_ceil(tl));
        let tiles_deep = u64::from(dz.div_ceil(td));

        let tx = u64::from(x / tw);
        let ty = u64::from(y / tl);
        let tz = u64::from(z_clamped / td);

        let xy_plane = tiles_across * tiles_down;
        let mut tile_u128 = u128::from(tx)
            + u128::from(ty) * u128::from(tiles_across)
            + u128::from(tz) * u128::from(xy_plane);

        if self.planar_config == PLANARCONFIG_SEPARATE {
            if sample >= self.samples_per_pixel {
                return Err(TiffError::InvalidTagValue {
                    tag: TIFFTAG_SAMPLESPERPIXEL,
                    message: format!(
                        "Sample {sample} out of range (max {})",
                        self.samples_per_pixel
                    ),
                });
            }
            let tiles_per_plane = u128::from(xy_plane) * u128::from(tiles_deep);
            tile_u128 += u128::from(sample) * tiles_per_plane;
        }

        u32::try_from(tile_u128).map_err(|_| TiffError::integer_overflow_unnamed(MOD))
    }

    /// Computes total number of tiles (`TIFFNumberOfTiles`).
    pub fn number_of_tiles(&self) -> TiffResult<u32> {
        const MOD: &str = "TIFFNumberOfTiles";
        let (tw, tl, td, dz) = self.effective_tile_extents(MOD)?;
        let tiles_across = self.width.div_ceil(tw);
        let tiles_down = self.length.div_ceil(tl);
        let tiles_deep = dz.div_ceil(td);

        let mut total = multiply_32(tiles_across, tiles_down, MOD)?;
        total = multiply_32(total, tiles_deep, MOD)?;
        if self.planar_config == PLANARCONFIG_SEPARATE {
            total = multiply_32(total, u32::from(self.samples_per_pixel), MOD)?;
        }
        Ok(total)
    }

    /// Rounds `(width, length)` up to multiples of 16, defaulting signed `< 1` (`0` or
    /// `>= 0x8000_0000`) to `256` (`TIFFDefaultTileSize`).
    pub fn default_tile_size(&self, width: u32, length: u32) -> (u32, u32) {
        let round_axis = |v: u32| -> u32 {
            if (v as i32) < 1 {
                256
            } else {
                v.saturating_add(15) & !15
            }
        };
        (round_axis(width), round_axis(length))
    }

    fn plan_chopped_strip_layout(
        &self,
        strip_offsets: &[u64],
        strip_byte_counts: &[u64],
        strip_chop_enabled: bool,
        file_size: Option<u64>,
    ) -> TiffResult<Option<ChopPlan>> {
        const MOD: &str = "chopped_strip_layout";
        if !strip_chop_enabled
            || self.is_tiled()
            || self.compression != COMPRESSION_NONE
            || self.width == 0
            || self.length == 0
            || self.bits_per_sample == 0
            || self.samples_per_pixel == 0
            || strip_offsets.is_empty()
            || strip_offsets.len() != strip_byte_counts.len()
        {
            return Ok(None);
        }
        if self.planar_config != PLANARCONFIG_CONTIG && self.samples_per_pixel != 1 {
            return Ok(None);
        }

        let (rows_unit, row_unit_bytes) = if self.is_packed_ycbcr(false) {
            if self.samples_per_pixel != 3
                || !matches!(self.ycbcr_subsampling[0], 1 | 2 | 4)
                || !matches!(self.ycbcr_subsampling[1], 1 | 2 | 4)
            {
                return Ok(None);
            }
            let sub_x = u64::from(self.ycbcr_subsampling[0]);
            let sub_y = u64::from(self.ycbcr_subsampling[1]);
            let x_blocks = u64::from(self.width).div_ceil(sub_x);
            let bits = x_blocks * (sub_x * sub_y + 2) * u64::from(self.bits_per_sample);
            (self.ycbcr_subsampling[1] as u32, howmany8_64(bits))
        } else {
            let spp = if self.planar_config == PLANARCONFIG_CONTIG {
                self.samples_per_pixel
            } else {
                1
            };
            (1, compute_row_size_64(self.width, spp, self.bits_per_sample))
        };
        if row_unit_bytes > BIGTIFF_CHOP_THRESHOLD {
            return Ok(None);
        }

        let (new_rps_u64, new_strip_bytes) = if strip_offsets.len() == 1 {
            let (new_rps, new_bytes) =
                chop_chunk_size(STRIPCHOP_DEFAULT_SIZE, rows_unit, row_unit_bytes);
            let omits_or_exceeds_rps = new_rps < u64::from(self.rows_per_strip);
            let oversized_single_strip =
                new_rps < u64::from(self.length) && strip_byte_counts[0] > new_bytes;
            if new_rps == 0 || (!omits_or_exceeds_rps && !oversized_single_strip) {
                return Ok(None);
            }
            (new_rps, new_bytes)
        } else {
            let Ok(orig_strip_bytes) = self.strip_size64() else {
                return Ok(None);
            };
            if orig_strip_bytes <= BIGTIFF_CHOP_THRESHOLD || self.rows_per_strip == 0 {
                return Ok(None);
            }
            let n = strip_offsets.len();
            for i in 0..n {
                if i > 0 {
                    let expected_off = add_64(strip_offsets[i - 1], strip_byte_counts[i - 1], MOD)?;
                    if strip_offsets[i] != expected_off {
                        return Ok(None);
                    }
                }
                if i + 1 < n {
                    if strip_byte_counts[i] != orig_strip_bytes {
                        return Ok(None);
                    }
                } else {
                    let consumed = u128::from(self.rows_per_strip) * (i as u128);
                    if consumed >= u128::from(self.length) {
                        return Ok(None);
                    }
                    let rem_rows = (u128::from(self.length) - consumed) as u32;
                    if rem_rows > self.rows_per_strip {
                        return Ok(None);
                    }
                    let expected_last =
                        u64::from(rem_rows.div_ceil(rows_unit)) * row_unit_bytes;
                    if strip_byte_counts[i] < expected_last {
                        return Ok(None);
                    }
                }
            }
            let (new_rps, new_bytes) =
                chop_chunk_size(BIGTIFF_CHOP_TARGET_SIZE, rows_unit, row_unit_bytes);
            if new_rps >= u64::from(self.length) || new_rps >= u64::from(self.rows_per_strip) {
                return Ok(None);
            }
            (new_rps, new_bytes)
        };

        let new_rps = new_rps_u64 as u32;
        let new_nstrips_u64 = u64::from(self.length).div_ceil(new_rps_u64);
        let new_nstrips = new_nstrips_u64 as usize;

        let start_offset = strip_offsets[0];
        let total_orig_bytes: u64 = strip_byte_counts
            .iter()
            .try_fold(0_u64, |acc, &b| add_64(acc, b, MOD))?;
        let Some(fsz) = file_size else {
            return Ok(None);
        };
        let last_start = (new_nstrips_u64 - 1) * new_strip_bytes;
        let last_end = add_64(start_offset, last_start, MOD)?;
        if last_end > fsz {
            return Ok(None);
        }

        Ok(Some(ChopPlan {
            rows_unit,
            row_unit_bytes,
            new_rps,
            new_strip_bytes,
            new_nstrips,
            start_offset,
            total_orig_bytes,
        }))
    }

    /// Returns `true` when strip chopping should split the provided uncompressed strip layout
    /// without allocating virtual strip vectors.
    pub fn should_chop_strips(
        &self,
        strip_offsets: &[u64],
        strip_byte_counts: &[u64],
        _is_big_tiff: bool,
        strip_chop_enabled: bool,
        file_size: Option<u64>,
    ) -> bool {
        self.plan_chopped_strip_layout(strip_offsets, strip_byte_counts, strip_chop_enabled, file_size)
            .is_ok_and(|plan| plan.is_some())
    }

    /// Computes a virtual chopped strip layout matching `ChopUpSingleUncompressedStrip` and
    /// `TryChopUpUncompressedBigTiff` in LibTIFF 4.7.2, or returns `Ok(None)` if not applicable.
    pub fn chopped_strip_layout(
        &self,
        strip_offsets: &[u64],
        strip_byte_counts: &[u64],
        _is_big_tiff: bool,
        strip_chop_enabled: bool,
        file_size: Option<u64>,
        tracker: &mut AllocTracker,
    ) -> TiffResult<Option<ChoppedStripLayout>> {
        const MOD: &str = "chopped_strip_layout";
        let Some(plan) = self.plan_chopped_strip_layout(
            strip_offsets,
            strip_byte_counts,
            strip_chop_enabled,
            file_size,
        )?
        else {
            return Ok(None);
        };

        let mut offsets = Vec::new();
        let mut byte_counts = Vec::new();
        let tracked_offs = tracker.try_reserve_vec(&mut offsets, plan.new_nstrips, MOD)?;
        let tracked_bcs = match tracker.try_reserve_vec(&mut byte_counts, plan.new_nstrips, MOD) {
            Ok(delta) => delta,
            Err(e) => {
                tracker.record_free(tracked_offs);
                return Err(e);
            }
        };

        let mut build = || -> TiffResult<()> {
            let mut cur_off = plan.start_offset;
            let mut remaining_bytes = plan.total_orig_bytes;
            let mut remaining_rows = self.length;
            for _ in 0..plan.new_nstrips {
                let chunk_rows = remaining_rows.min(plan.new_rps);
                let expected_chunk = if chunk_rows == plan.new_rps {
                    plan.new_strip_bytes
                } else {
                    u64::from(chunk_rows.div_ceil(plan.rows_unit)) * plan.row_unit_bytes
                };
                let chunk_bytes = expected_chunk.min(remaining_bytes);
                if chunk_bytes == 0 {
                    offsets.push(0);
                } else {
                    offsets.push(cur_off);
                    cur_off = add_64(cur_off, chunk_bytes, MOD)?;
                }
                byte_counts.push(chunk_bytes);
                remaining_bytes -= chunk_bytes;
                remaining_rows -= chunk_rows;
            }
            Ok(())
        };

        if let Err(e) = build() {
            tracker.record_free(tracked_offs + tracked_bcs);
            return Err(e);
        }

        Ok(Some(ChoppedStripLayout {
            rows_per_strip: plan.new_rps,
            offsets,
            byte_counts,
        }))
    }
}

struct ChopPlan {
    rows_unit: u32,
    row_unit_bytes: u64,
    new_rps: u32,
    new_strip_bytes: u64,
    new_nstrips: usize,
    start_offset: u64,
    total_orig_bytes: u64,
}

fn chop_chunk_size(target: u64, rows_unit: u32, row_unit_bytes: u64) -> (u64, u64) {
    if row_unit_bytes <= target {
        let factor = target / row_unit_bytes;
        (factor * u64::from(rows_unit), factor * row_unit_bytes)
    } else {
        (u64::from(rows_unit), row_unit_bytes)
    }
}

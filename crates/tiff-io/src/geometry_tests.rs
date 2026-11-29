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

use super::*;
use tiff_core::alloc::OpenOptions;

fn rgb_geom(w: u32, h: u32, planar: u16, rps: u32) -> ImageGeometry {
    ImageGeometry {
        width: w,
        length: h,
        bits_per_sample: 8,
        samples_per_pixel: 3,
        planar_config: planar,
        rows_per_strip: rps,
        photometric: tiff_core::tags::PHOTOMETRIC_RGB,
        ..Default::default()
    }
}

fn ycbcr_geom(w: u32, h: u32, bps: u16, planar: u16, rps: u32, sub: [u16; 2]) -> ImageGeometry {
    ImageGeometry {
        width: w,
        length: h,
        bits_per_sample: bps,
        samples_per_pixel: 3,
        planar_config: planar,
        rows_per_strip: rps,
        photometric: PHOTOMETRIC_YCBCR,
        ycbcr_subsampling: sub,
        ..Default::default()
    }
}

#[test]
fn test_scanline_and_strip_geometry_parity_with_libtiff() {
    // Verified against /usr/lib/x86_64-linux-gnu/libtiff.so.6 (4.7.2).
    let rgb_c = rgb_geom(10, 20, PLANARCONFIG_CONTIG, 7);
    assert!(!rgb_c.is_tiled());
    assert_eq!(rgb_c.scanline_size64().unwrap(), 30);
    assert_eq!(rgb_c.raster_scanline_size64().unwrap(), 30);
    assert_eq!(rgb_c.strip_size64().unwrap(), 210);
    assert_eq!(rgb_c.vstrip_size64(3).unwrap(), 90);
    assert_eq!(rgb_c.vstrip_size64(0).unwrap(), 0);
    assert_eq!(rgb_c.vstrip_size64(u32::MAX).unwrap(), 600);
    assert_eq!(rgb_c.number_of_strips().unwrap(), 3);
    assert_eq!(rgb_c.compute_strip(5, 1).unwrap(), 0);
    assert_eq!(rgb_c.default_strip_size(0).unwrap(), 273);
    assert_eq!(rgb_c.default_strip_size(100).unwrap(), 100);
    assert_eq!(rgb_c.expected_strip_size64(0).unwrap(), 210);
    assert_eq!(rgb_c.expected_strip_size64(2).unwrap(), 180);

    let rgb_s = rgb_geom(10, 20, PLANARCONFIG_SEPARATE, 7);
    assert_eq!(rgb_s.scanline_size64().unwrap(), 10);
    assert_eq!(rgb_s.raster_scanline_size64().unwrap(), 30);
    assert_eq!(rgb_s.strip_size64().unwrap(), 70);
    assert_eq!(rgb_s.vstrip_size64(3).unwrap(), 30);
    assert_eq!(rgb_s.number_of_strips().unwrap(), 9);
    assert_eq!(rgb_s.compute_strip(5, 0).unwrap(), 0);
    assert_eq!(rgb_s.compute_strip(5, 1).unwrap(), 3);
    assert_eq!(rgb_s.compute_strip(5, 2).unwrap(), 6);
    assert_eq!(rgb_s.compute_strip(7, 1).unwrap(), 4);
    assert_eq!(rgb_s.default_strip_size(0).unwrap(), 819);
    assert!(rgb_s.compute_strip(0, 3).is_err());

    // 1-bit packed pixels (separate vs contig) and rows_per_strip == 0 / u32::MAX clamping.
    let sep_bit1 = ImageGeometry {
        width: 10,
        length: 0,
        bits_per_sample: 1,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_SEPARATE,
        rows_per_strip: u32::MAX,
        ..Default::default()
    };
    assert_eq!(sep_bit1.scanline_size64().unwrap(), 2);
    assert_eq!(sep_bit1.raster_scanline_size64().unwrap(), 6);
    assert_eq!(sep_bit1.number_of_strips().unwrap(), 3);
    assert_eq!(sep_bit1.expected_strip_size64(0).unwrap(), 0);

    let mut bit1 = ImageGeometry {
        width: 10,
        length: 20,
        bits_per_sample: 1,
        samples_per_pixel: 1,
        rows_per_strip: u32::MAX,
        ..Default::default()
    };
    assert_eq!(bit1.scanline_size64().unwrap(), 2);
    assert_eq!(bit1.strip_size64().unwrap(), 40);
    assert_eq!(bit1.number_of_strips().unwrap(), 1);
    assert_eq!(bit1.default_strip_size(0).unwrap(), 4096);
    assert_eq!(bit1.default_strip_size(u32::MAX).unwrap(), 4096);
    assert_eq!(bit1.default_strip_size(0x8000_0000).unwrap(), 4096);

    bit1.rows_per_strip = 0;
    assert_eq!(bit1.strip_size64().unwrap(), 40);
    assert!(bit1.number_of_strips().is_err());
    assert!(bit1.compute_strip(0, 0).is_err());

    // Zero-height image with explicit rows_per_strip vs u32::MAX, and huge scanline clamping.
    let zero_h = rgb_geom(10, 0, PLANARCONFIG_CONTIG, 5);
    assert_eq!(zero_h.number_of_strips().unwrap(), 0);
    let zero_h_max = rgb_geom(10, 0, PLANARCONFIG_CONTIG, u32::MAX);
    assert_eq!(zero_h_max.number_of_strips().unwrap(), 1);
    let huge_sl = rgb_geom(10_000, 100, PLANARCONFIG_CONTIG, 5);
    assert_eq!(huge_sl.default_strip_size(0).unwrap(), 1);

    // Zero-width / zero-rps error propagation through vstrip_size64 / expected_strip / default_strip_size.
    let zero_w = rgb_geom(0, 10, PLANARCONFIG_CONTIG, 5);
    assert!(zero_w.vstrip_size64(2).is_err());
    assert!(zero_w.default_strip_size(0).is_err());
    let zero_rps_g = rgb_geom(10, 10, PLANARCONFIG_CONTIG, 0);
    assert!(zero_rps_g.expected_strip_size64(0).is_err());
    assert!(zero_rps_g.raw_strip_size64(0, None).is_err());
    let mut bad_rps_sep = rgb_geom(10, 10, PLANARCONFIG_SEPARATE, 0);
    bad_rps_sep.rows_per_strip = 0;
    assert!(bad_rps_sep.compute_strip(0, 0).is_err());

    // Overflow checks in number_of_strips, compute_strip, and vstrip_size64.
    let strip_ovf = ImageGeometry {
        width: u32::MAX,
        length: u32::MAX,
        bits_per_sample: u16::MAX,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_SEPARATE,
        rows_per_strip: 1,
        ..Default::default()
    };
    assert!(matches!(
        strip_ovf.number_of_strips(),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        strip_ovf.compute_strip(0, 2),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        strip_ovf.vstrip_size64(u32::MAX - 1),
        Err(TiffError::IntegerOverflow { .. })
    ));
}

#[test]
fn test_raw_strip_size_and_validation() {
    let g = rgb_geom(10, 20, PLANARCONFIG_CONTIG, 7);
    assert_eq!(g.raw_strip_size64(2, None).unwrap(), 180);
    assert_eq!(g.raw_strip_size64(1, Some(&[210, 199, 150])).unwrap(), 199);

    assert!(g.expected_strip_size64(3).is_err());
    assert!(g.raw_strip_size64(3, None).is_err());
    assert!(g.raw_strip_size64(2, Some(&[210, 210])).is_err());
    assert!(g.raw_strip_size64(0, Some(&[0, 210, 180])).is_err());
}

#[test]
fn test_ycbcr_scanline_strip_and_tile_sizes() {
    // Verified YCbCr vectors from LibTIFF 4.7.2.
    let y22 = ycbcr_geom(11, 13, 8, PLANARCONFIG_CONTIG, 5, [2, 2]);
    assert_eq!(y22.scanline_size64().unwrap(), 18);
    assert_eq!(y22.raster_scanline_size64().unwrap(), 33);
    assert_eq!(y22.vstrip_size64(3).unwrap(), 72);
    assert_eq!(y22.strip_size64().unwrap(), 108);
    assert_eq!(y22.default_strip_size(0).unwrap(), 455);
    // Upsampled decoding disables chroma packing in scanline & strip sizing.
    assert_eq!(y22.scanline_size64_upsampled(true).unwrap(), 33);
    assert_eq!(y22.vstrip_size64_upsampled(3, true).unwrap(), 99);
    assert_eq!(y22.strip_size64_upsampled(true).unwrap(), 165);

    let y42 = ycbcr_geom(13, 15, 8, PLANARCONFIG_CONTIG, 5, [4, 2]);
    assert_eq!(y42.scanline_size64().unwrap(), 20);
    assert_eq!(y42.raster_scanline_size64().unwrap(), 39);
    assert_eq!(y42.vstrip_size64(3).unwrap(), 80);
    assert_eq!(y42.strip_size64().unwrap(), 120);

    let y_sep = ycbcr_geom(11, 13, 8, PLANARCONFIG_SEPARATE, 5, [2, 2]);
    assert_eq!(y_sep.scanline_size64().unwrap(), 11);
    assert_eq!(y_sep.vstrip_size64(3).unwrap(), 33);
    assert_eq!(y_sep.strip_size64().unwrap(), 55);

    // 16-bit YCbCr subsampling [1,1], [2,1], [2,2], [4,4].
    for (sub, exp_sl, exp_v1, exp_v2, exp_v3, exp_strip) in [
        ([1, 1], 66, 66, 132, 198, 330),
        ([2, 1], 48, 48, 96, 144, 240),
        ([2, 2], 36, 72, 72, 144, 216),
        ([4, 4], 27, 108, 108, 108, 216),
    ] {
        let g = ycbcr_geom(11, 13, 16, PLANARCONFIG_CONTIG, 5, sub);
        assert_eq!(g.scanline_size64().unwrap(), exp_sl);
        assert_eq!(g.vstrip_size64(1).unwrap(), exp_v1);
        assert_eq!(g.vstrip_size64(2).unwrap(), exp_v2);
        assert_eq!(g.vstrip_size64(3).unwrap(), exp_v3);
        assert_eq!(g.strip_size64().unwrap(), exp_strip);
    }

    // Subsampled integer division floor on w=4, sub=[4,4].
    let y4_floor = ycbcr_geom(4, 4, 8, PLANARCONFIG_CONTIG, 4, [4, 4]);
    assert_eq!(y4_floor.scanline_size64().unwrap(), 4);
    assert_eq!(y4_floor.vstrip_size64(1).unwrap(), 18);

    // YCbCr validation errors.
    let mut bad_spp = y22.clone();
    bad_spp.samples_per_pixel = 4;
    assert_eq!(bad_spp.scanline_size64().unwrap(), 44);
    assert!(bad_spp.vstrip_size64(1).is_err());

    let mut bad_sub = y22.clone();
    bad_sub.ycbcr_subsampling = [3, 2];
    assert!(bad_sub.scanline_size64().is_err());
    bad_sub.ycbcr_subsampling = [2, 3];
    assert!(bad_sub.scanline_size64().is_err());
    bad_sub.ycbcr_subsampling = [2, 0];
    assert!(matches!(
        bad_sub.vstrip_size64(1),
        Err(TiffError::InvalidArgument { .. })
    ));
    bad_sub.ycbcr_subsampling = [0, 2];
    assert!(matches!(
        bad_sub.vstrip_size64(1),
        Err(TiffError::InvalidArgument { .. })
    ));
    let zero_w_y = ycbcr_geom(0, 10, 8, PLANARCONFIG_CONTIG, 4, [2, 2]);
    assert!(matches!(
        zero_w_y.scanline_size64(),
        Err(TiffError::InvalidArgument { .. })
    ));
    let zero_bps_y = ycbcr_geom(10, 10, 0, PLANARCONFIG_CONTIG, 4, [2, 2]);
    assert!(matches!(
        zero_bps_y.scanline_size64(),
        Err(TiffError::InvalidArgument { .. })
    ));
    let tiny_1bit_y = ycbcr_geom(1, 4, 1, PLANARCONFIG_CONTIG, 4, [4, 4]);
    assert!(matches!(
        tiny_1bit_y.scanline_size64(),
        Err(TiffError::InvalidArgument { .. })
    ));

    // Zero scanline / raster scanline size errors.
    let zero_w = rgb_geom(0, 10, PLANARCONFIG_CONTIG, 5);
    assert!(zero_w.scanline_size64().is_err());
    assert!(zero_w.raster_scanline_size64().is_err());
}

#[test]
fn test_tile_geometry_and_validation() {
    // Tiled YCbCr 3D + 2x2 subsampling verified vs LibTIFF 4.7.2.
    let mut ty = ImageGeometry {
        width: 35,
        length: 35,
        image_depth: 2,
        bits_per_sample: 8,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_CONTIG,
        tile_width: 16,
        tile_length: 16,
        tile_depth: 1,
        photometric: PHOTOMETRIC_YCBCR,
        ycbcr_subsampling: [2, 2],
        ..Default::default()
    };
    assert!(ty.is_tiled());
    assert_eq!(ty.tile_row_size64().unwrap(), 48);
    assert_eq!(ty.vtile_size64(0).unwrap(), 0);
    assert_eq!(ty.vtile_size64(3).unwrap(), 96);
    assert_eq!(ty.vtile_size64(u32::MAX).unwrap(), 103_079_215_104);
    assert_eq!(ty.vtile_size64(0x7FFF_FFFF).unwrap(), 51_539_607_552);
    assert_eq!(ty.tile_size64().unwrap(), 384);
    assert_eq!(ty.tile_size64_upsampled(true).unwrap(), 768);
    assert_eq!(ty.number_of_tiles().unwrap(), 18);
    assert_eq!(ty.compute_tile(17, 17, 0, 1).unwrap(), 4);
    assert_eq!(ty.default_tile_size(0, 0), (256, 256));
    assert_eq!(ty.default_tile_size(u32::MAX, 0x8000_0000), (256, 256));
    assert_eq!(ty.default_tile_size(0x7FFF_FFFF, 17), (0x8000_0000, 32));
    assert_eq!(ty.default_tile_size(17, 1), (32, 16));
    assert_eq!(ty.default_tile_size(16, 16), (16, 16));

    // TIFFVTileSize64(-1) on 1-bit 16-px tile matches 8589934590 and YCbCr spp!=3 errors.
    let bit1_tile = ImageGeometry {
        width: 32,
        length: 32,
        bits_per_sample: 1,
        samples_per_pixel: 1,
        tile_width: 16,
        tile_length: 16,
        ..Default::default()
    };
    assert_eq!(bit1_tile.vtile_size64(u32::MAX).unwrap(), 8_589_934_590);
    let mut bad_y_tile = ty.clone();
    bad_y_tile.samples_per_pixel = 4;
    assert!(bad_y_tile.vtile_size64(2).is_err());
    ty.check_tile(17, 17, 0, 1).unwrap();
    assert!(ty.check_tile(35, 0, 0, 0).is_err());
    assert!(ty.check_tile(0, 35, 0, 0).is_err());
    assert!(ty.check_tile(0, 0, 2, 0).is_err());

    // 3D separate RGB tiles.
    let t_sep = ImageGeometry {
        width: 35,
        length: 35,
        image_depth: 3,
        bits_per_sample: 8,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_SEPARATE,
        tile_width: 16,
        tile_length: 16,
        tile_depth: 2,
        photometric: tiff_core::tags::PHOTOMETRIC_RGB,
        ..Default::default()
    };
    assert_eq!(t_sep.tile_row_size64().unwrap(), 16);
    assert_eq!(t_sep.vtile_size64(3).unwrap(), 48);
    assert_eq!(t_sep.tile_size64().unwrap(), 256);
    assert_eq!(t_sep.number_of_tiles().unwrap(), 54);
    assert_eq!(t_sep.compute_tile(17, 17, 0, 1).unwrap(), 22);
    assert!(t_sep.check_tile(0, 0, 0, 3).is_err());
    assert!(t_sep.compute_tile(0, 0, 0, 3).is_err());

    // image_depth == 0 & u32::MAX tile extents sentinel fallback.
    ty.image_depth = 0;
    ty.check_tile(0, 0, 0, 0).unwrap();
    assert_eq!(ty.compute_tile(0, 0, 5, 0).unwrap(), 0);
    ty.tile_width = u32::MAX;
    ty.tile_length = u32::MAX;
    ty.tile_depth = u32::MAX;
    assert_eq!(ty.number_of_tiles().unwrap(), 1);

    // Invalid tile dimension / zero size errors.
    let mut bad_tile = ImageGeometry::default();
    assert!(bad_tile.tile_row_size64().is_err());
    assert!(bad_tile.vtile_size64(1).is_err());
    assert!(bad_tile.tile_size64().is_err());
    assert!(bad_tile.compute_tile(0, 0, 0, 0).is_err());
    assert!(bad_tile.number_of_tiles().is_err());
    bad_tile.tile_width = 16;
    bad_tile.tile_length = 16;
    bad_tile.bits_per_sample = 0;
    assert!(bad_tile.tile_row_size64().is_err());
    bad_tile.bits_per_sample = 8;
    bad_tile.samples_per_pixel = 0;
    assert!(bad_tile.tile_row_size64().is_err());
    bad_tile.samples_per_pixel = 1;
    bad_tile.bits_per_sample = 0;
    assert!(bad_tile.vtile_size64(2).is_err());

    // Tile index / count / byte-size overflow checks (across XY, Z, and SPP multipliers).
    let tile_ovf = ImageGeometry {
        width: u32::MAX,
        length: u32::MAX,
        image_depth: 2,
        bits_per_sample: u16::MAX,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_SEPARATE,
        tile_width: 1,
        tile_length: 1,
        tile_depth: 1,
        ..Default::default()
    };
    assert!(matches!(
        tile_ovf.number_of_tiles(),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        tile_ovf.compute_tile(0, 0, 1, 2),
        Err(TiffError::IntegerOverflow { .. })
    ));
    let tile_ovf_z = ImageGeometry {
        width: u32::MAX,
        length: 1,
        image_depth: 2,
        tile_width: 1,
        tile_length: 1,
        tile_depth: 1,
        ..Default::default()
    };
    assert!(matches!(
        tile_ovf_z.number_of_tiles(),
        Err(TiffError::IntegerOverflow { .. })
    ));
    let tile_ovf_spp = ImageGeometry {
        width: u32::MAX,
        length: 1,
        image_depth: 1,
        samples_per_pixel: 2,
        planar_config: PLANARCONFIG_SEPARATE,
        tile_width: 1,
        tile_length: 1,
        tile_depth: 1,
        ..Default::default()
    };
    assert!(matches!(
        tile_ovf_spp.number_of_tiles(),
        Err(TiffError::IntegerOverflow { .. })
    ));
    let wide_tile = ImageGeometry {
        width: u32::MAX,
        length: u32::MAX,
        bits_per_sample: u16::MAX,
        samples_per_pixel: 3,
        tile_width: u32::MAX,
        tile_length: u32::MAX - 1,
        tile_depth: 1,
        ..Default::default()
    };
    assert!(matches!(
        wide_tile.tile_size64(),
        Err(TiffError::IntegerOverflow { .. })
    ));
    let ycbcr_tile_ovf = ImageGeometry {
        width: u32::MAX,
        length: u32::MAX,
        bits_per_sample: u16::MAX,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_CONTIG,
        tile_width: u32::MAX,
        tile_length: u32::MAX - 1,
        tile_depth: 1,
        photometric: PHOTOMETRIC_YCBCR,
        ycbcr_subsampling: [2, 2],
        ..Default::default()
    };
    assert!(matches!(
        ycbcr_tile_ovf.tile_size64(),
        Err(TiffError::IntegerOverflow { .. })
    ));
}

#[test]
fn test_strip_chopping_classic_and_bigtiff() {
    let mut tracker = AllocTracker::default();
    // 1024x17 single uncompressed strip -> chopped into 3 strips (8192, 8192, 1024).
    let g = ImageGeometry {
        width: 1024,
        length: 17,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: 17,
        ..Default::default()
    };
    let g_fsz = Some(8 + 17_408);
    assert!(g.should_chop_strips(&[8], &[17_408], false, true, g_fsz));
    assert!(!g.should_chop_strips(&[8], &[17_408], false, false, g_fsz));
    // Mandatory EOF bound: missing file_size or truncated file_size (< last_end) refuses chopping.
    assert!(!g.should_chop_strips(&[8], &[17_408], false, true, None));
    assert!(!g.should_chop_strips(&[8], &[17_408], false, true, Some(16_391)));
    assert!(g
        .chopped_strip_layout(&[8], &[17_408], false, true, None, &mut tracker)
        .unwrap()
        .is_none());
    assert!(g
        .chopped_strip_layout(&[8], &[17_408], false, true, Some(16_391), &mut tracker)
        .unwrap()
        .is_none());

    let layout = g
        .chopped_strip_layout(&[8], &[17_408], false, true, g_fsz, &mut tracker)
        .unwrap()
        .unwrap();
    assert_eq!(layout.rows_per_strip, 8);
    assert_eq!(layout.offsets, vec![8, 8200, 16_392]);
    assert_eq!(layout.byte_counts, vec![8192, 8192, 1024]);

    // rows_per_strip = 1000 on length = 10 (still chops single strip > 8192) and rows_per_strip = 2
    // on single strip (removed extra new_rps >= eff_orig_rps guard!).
    let rps_large = ImageGeometry {
        width: 2000,
        length: 10,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: 1000,
        ..Default::default()
    };
    let rps_l = rps_large
        .chopped_strip_layout(&[8], &[20_000], false, true, Some(30_000), &mut tracker)
        .unwrap()
        .unwrap();
    assert_eq!(rps_l.rows_per_strip, 4);
    assert_eq!(rps_l.byte_counts, vec![8000, 8000, 4000]);
    let rps_small_tag = ImageGeometry {
        rows_per_strip: 2,
        ..rps_large.clone()
    };
    assert!(rps_small_tag
        .chopped_strip_layout(&[8], &[20_000], false, true, Some(30_000), &mut tracker)
        .unwrap()
        .is_none());

    // Truncated / padding trailing zero-byte chopped strips receive offset 0.
    let trunc_g = ImageGeometry {
        width: 1024,
        length: 30,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: 30,
        ..Default::default()
    };
    let trunc_l = trunc_g
        .chopped_strip_layout(&[8], &[16_384], false, true, Some(40_000), &mut tracker)
        .unwrap()
        .unwrap();
    assert_eq!(trunc_l.offsets, vec![8, 8200, 0, 0]);
    assert_eq!(trunc_l.byte_counts, vec![8192, 8192, 0, 0]);

    // Scanline > 8192 (10000x10) with default omitted RPS (u32::MAX) -> rows_per_strip = 1,
    // 10 strips of 10000; explicit rows_per_strip == 0 does not increase to 1.
    let wide = ImageGeometry {
        width: 10_000,
        length: 10,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: u32::MAX,
        ..Default::default()
    };
    let wide_l = wide
        .chopped_strip_layout(&[100], &[100_000], false, true, Some(100_100), &mut tracker)
        .unwrap()
        .unwrap();
    assert_eq!(wide_l.rows_per_strip, 1);
    assert_eq!(wide_l.offsets.len(), 10);
    assert_eq!(wide_l.byte_counts, vec![10_000; 10]);

    let wide_zero_rps = ImageGeometry {
        rows_per_strip: 0,
        ..wide.clone()
    };
    assert!(wide_zero_rps
        .chopped_strip_layout(&[100], &[100_000], false, true, Some(100_100), &mut tracker)
        .unwrap()
        .is_none());

    // YCbCr single-strip chopping aligns to vertical subsampling factor!
    let ycbcr_big = ycbcr_geom(1024, 32, 8, PLANARCONFIG_CONTIG, 32, [2, 2]);
    let y_l = ycbcr_big
        .chopped_strip_layout(&[16], &[49_152], false, true, Some(50_000), &mut tracker)
        .unwrap()
        .unwrap();
    assert_eq!(y_l.rows_per_strip, 4); // 8192 / 3072 = 2 -> 2 * 2 = 4 rows = 6144 bytes
    assert_eq!(y_l.offsets.len(), 8);
    assert_eq!(y_l.byte_counts, vec![6144; 8]);

    // Separate single-sample YCbCr does not use packed YCbCr subsampling.
    let ycbcr_sep1 = ImageGeometry {
        width: 1024,
        length: 17,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        planar_config: PLANARCONFIG_SEPARATE,
        rows_per_strip: 17,
        photometric: PHOTOMETRIC_YCBCR,
        ycbcr_subsampling: [2, 0],
        ..Default::default()
    };
    let y_sep_l = ycbcr_sep1
        .chopped_strip_layout(&[8], &[17_408], false, true, g_fsz, &mut tracker)
        .unwrap()
        .unwrap();
    assert_eq!(y_sep_l.rows_per_strip, 8);

    // BUG-029: Degenerate YCbCr subsampling / zero dimensions return Ok(None) cleanly without panicking.
    let bad_y_sub0 = ycbcr_geom(1024, 32, 8, PLANARCONFIG_CONTIG, 32, [2, 0]);
    assert!(bad_y_sub0
        .chopped_strip_layout(&[16], &[49_152], false, true, Some(50_000), &mut tracker)
        .unwrap()
        .is_none());
    let bad_y_sub3 = ycbcr_geom(1024, 32, 8, PLANARCONFIG_CONTIG, 32, [3, 2]);
    assert!(bad_y_sub3
        .chopped_strip_layout(&[16], &[49_152], false, true, Some(50_000), &mut tracker)
        .unwrap()
        .is_none());
    let mut bad_y_spp = ycbcr_big.clone();
    bad_y_spp.samples_per_pixel = 1;
    assert!(bad_y_spp
        .chopped_strip_layout(&[16], &[49_152], false, true, Some(50_000), &mut tracker)
        .unwrap()
        .is_none());
    let zero_w_chop = rgb_geom(0, 10, PLANARCONFIG_CONTIG, 10);
    assert!(zero_w_chop
        .chopped_strip_layout(&[8], &[100], false, true, Some(1000), &mut tracker)
        .unwrap()
        .is_none());
    let mut zero_bps = g.clone();
    zero_bps.bits_per_sample = 0;
    assert!(zero_bps
        .chopped_strip_layout(&[8], &[17_408], false, true, g_fsz, &mut tracker)
        .unwrap()
        .is_none());
    let mut zero_spp = g.clone();
    zero_spp.samples_per_pixel = 0;
    assert!(zero_spp
        .chopped_strip_layout(&[8], &[17_408], false, true, g_fsz, &mut tracker)
        .unwrap()
        .is_none());

    // Non-choppable conditions: <= 8192 bytes, tiled, compressed, planar separate spp>1, mismatched slices.
    let small = ImageGeometry {
        width: 1024,
        length: 8,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: 8,
        ..Default::default()
    };
    assert!(!small.should_chop_strips(&[8], &[8192], false, true, Some(10_000)));

    let mut tiled = g.clone();
    tiled.tile_width = 16;
    tiled.tile_length = 16;
    assert!(!tiled.should_chop_strips(&[8], &[17_408], false, true, g_fsz));

    let mut comp = g.clone();
    comp.compression = tiff_core::tags::COMPRESSION_LZW;
    assert!(!comp.should_chop_strips(&[8], &[17_408], false, true, g_fsz));

    let sep = rgb_geom(1024, 32, PLANARCONFIG_SEPARATE, 32);
    assert!(!sep.should_chop_strips(&[8, 32776, 65544], &[32768; 3], false, true, Some(100_000)));

    assert!(!g.should_chop_strips(&[], &[], false, true, g_fsz));
    assert!(!g.should_chop_strips(&[8, 16], &[17_408], false, true, g_fsz));

    // Classic row unit > 2 GiB rejects chopping safely.
    let giant_row = ImageGeometry {
        width: u32::MAX,
        length: 2,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: 2,
        ..Default::default()
    };
    assert!(!giant_row.should_chop_strips(
        &[8],
        &[u64::from(u32::MAX) * 2],
        true,
        true,
        Some(10_000_000_000),
    ));

    // Small-count & large-count EOF DoS guard rejects oversized claims on small files.
    let many = ImageGeometry {
        width: 10_000,
        length: 1_000_002,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: 1_000_002,
        ..Default::default()
    };
    assert!(many
        .chopped_strip_layout(&[16], &[10_000_020_000], true, true, Some(1024), &mut tracker)
        .unwrap()
        .is_none());

    // AllocTracker limit enforcement + rollback on failure (offsets succeeds, byte_counts exceeds cumulated).
    let mut single_lim = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(16));
    assert!(matches!(
        g.chopped_strip_layout(&[8], &[17_408], false, true, g_fsz, &mut single_lim),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(single_lim.current_cumulated(), 0);

    let mut cum_lim = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(24));
    assert!(matches!(
        g.chopped_strip_layout(&[8], &[17_408], false, true, g_fsz, &mut cum_lim),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(cum_lim.current_cumulated(), 0);

    // BigTIFF multi-strip chopping (TryChopUpUncompressedBigTiff: > 2 GiB - 1 contiguous strips).
    let row_bytes = 1_048_576_u32; // 1 MiB/row
    let rps = 2048_u32; // 2 GiB/strip (> 0x7FFF_FFFF!)
    let total_rows = 4100_u32; // 3 strips: 2048 + 2048 + 4 rows
    let big_g = ImageGeometry {
        width: row_bytes,
        length: total_rows,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: rps,
        ..Default::default()
    };
    let s_full = 2_147_483_648_u64;
    let s_last = 4_u64 * 1_048_576;
    let big_offs = vec![16, 16 + s_full, 16 + 2 * s_full];
    let big_bcs = vec![s_full, s_full, s_last];
    let big_fsz = Some(16 + 2 * s_full + s_last);
    let big_layout = big_g
        .chopped_strip_layout(&big_offs, &big_bcs, true, true, big_fsz, &mut tracker)
        .unwrap()
        .unwrap();
    assert_eq!(big_layout.rows_per_strip, 512);
    assert_eq!(big_layout.offsets.len(), 9);
    assert_eq!(big_layout.byte_counts[0], BIGTIFF_CHOP_TARGET_SIZE);
    assert_eq!(big_layout.byte_counts[8], s_last);

    // BigTIFF multi-strip > 512 MiB per row unit (1 row = 1 GiB > 512 MiB, rps=2 -> 2 GiB).
    let big_row_g = ImageGeometry {
        width: 1_073_741_824, // 1 GiB/row
        length: 4,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: 2,
        ..Default::default()
    };
    let big_row_l = big_row_g
        .chopped_strip_layout(
            &[16, 16 + 2_147_483_648],
            &[2_147_483_648, 2_147_483_648],
            true,
            true,
            Some(16 + 4_294_967_296),
            &mut tracker,
        )
        .unwrap()
        .unwrap();
    assert_eq!(big_row_l.rows_per_strip, 1);
    assert_eq!(big_row_l.byte_counts, vec![1_073_741_824; 4]);

    // Multi-strip rejections: <= 2 GiB, non-contiguous, bad byte count, short last strip,
    // over-consumed, under-covered rem_rows > rps, strip_size64 overflow, rps == 0.
    assert!(!g.should_chop_strips(&[8, 8200], &[8192, 9216], false, true, g_fsz));
    let mut non_contig = big_offs.clone();
    non_contig[1] += 1;
    assert!(!big_g.should_chop_strips(&non_contig, &big_bcs, true, true, big_fsz));
    let mut bad_mid_bc = big_bcs.clone();
    bad_mid_bc[0] -= 1;
    assert!(!big_g.should_chop_strips(&big_offs, &bad_mid_bc, true, true, big_fsz));
    let mut short_last = big_bcs.clone();
    short_last[2] -= 1;
    assert!(!big_g.should_chop_strips(&big_offs, &short_last, true, true, big_fsz));
    let mut short_len = big_g.clone();
    short_len.length = 4096; // 3 strips but 2*2048 already consumes all rows
    assert!(!short_len.should_chop_strips(&big_offs, &big_bcs, true, true, big_fsz));
    let mut too_few_strips = big_g.clone();
    too_few_strips.length = 10_000; // 3 strips of 2048 rows leaves rem_rows > 2048
    assert!(!too_few_strips.should_chop_strips(&big_offs, &big_bcs, true, true, big_fsz));

    let mut strip_ovf_g = big_row_g.clone();
    strip_ovf_g.length = u32::MAX;
    strip_ovf_g.rows_per_strip = u32::MAX; // 1 GiB * u32::MAX overflows strip_size64 -> Ok(None)
    assert!(!strip_ovf_g.should_chop_strips(
        &[16, 16 + 2_147_483_648],
        &[2_147_483_648, 2_147_483_648],
        true,
        true,
        Some(16 + 4_294_967_296),
    ));

    // When rows_per_strip == 0 in multi-strip call, rejected safely.
    let mut zero_rps = big_g.clone();
    zero_rps.rows_per_strip = 0;
    assert!(!zero_rps.should_chop_strips(&big_offs, &big_bcs, true, true, big_fsz));

    // When new_rps >= rps in BigTIFF multi-strip (not eligible because orig <= 2GiB-1).
    let single_row_unit = ImageGeometry {
        width: 1_073_741_824,
        length: 2,
        bits_per_sample: 8,
        samples_per_pixel: 1,
        rows_per_strip: 1,
        ..Default::default()
    };
    assert!(!single_row_unit.should_chop_strips(
        &[16, 16 + 1_073_741_824],
        &[1_073_741_824, 1_073_741_824],
        true,
        true,
        Some(16 + 2_147_483_648),
    ));

    // Overflow checks on corrupt huge offsets/byte_counts in chopped_strip_layout + build rollback.
    assert!(matches!(
        big_g.chopped_strip_layout(&[u64::MAX - 10, 0, 0], &big_bcs, true, true, big_fsz, &mut tracker),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        big_g.chopped_strip_layout(&big_offs, &[s_full, s_full, u64::MAX], true, true, big_fsz, &mut tracker),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        g.chopped_strip_layout(&[u64::MAX - 100], &[17_408], false, true, Some(u64::MAX), &mut tracker),
        Err(TiffError::IntegerOverflow { .. })
    ));
    let mut build_ovf_tracker = AllocTracker::default();
    assert!(matches!(
        g.chopped_strip_layout(
            &[u64::MAX - 16_384 - 100],
            &[17_408],
            false,
            true,
            Some(u64::MAX),
            &mut build_ovf_tracker,
        ),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert_eq!(build_ovf_tracker.current_cumulated(), 0);
    assert!(matches!(
        many.chopped_strip_layout(
            &[u64::MAX - 10],
            &[10_000_020_000],
            true,
            true,
            Some(u64::MAX),
            &mut tracker,
        ),
        Err(TiffError::IntegerOverflow { .. })
    ));
    // > 1_000_000 strips accepted when file_size covers all strips.
    let many_ok = many
        .chopped_strip_layout(
            &[16],
            &[10_000_020_000],
            true,
            true,
            Some(20_000_000_000),
            &mut tracker,
        )
        .unwrap()
        .unwrap();
    assert_eq!(many_ok.offsets.len(), 1_000_002);
}

#[test]
fn test_mini_wave_6d1_stripped_tile_queries_and_ycbcr_subsampling() {
    // F8: Stripped image (tile_width=0, tile_length=0, is_tiled()==false) allows tile queries
    // using tw = width and tl = effective_rows_per_strip().
    let stripped = ImageGeometry {
        width: 35,
        length: 20,
        bits_per_sample: 8,
        samples_per_pixel: 3,
        rows_per_strip: 8,
        photometric: tiff_core::tags::PHOTOMETRIC_RGB,
        ..Default::default()
    };
    assert!(!stripped.is_tiled());
    assert_eq!(stripped.tile_row_size64().unwrap(), 105);
    assert_eq!(stripped.vtile_size64(0).unwrap(), 0);
    assert_eq!(stripped.vtile_size64(3).unwrap(), 315);
    assert_eq!(stripped.tile_size64().unwrap(), 840);
    assert_eq!(stripped.number_of_tiles().unwrap(), 3);
    assert_eq!(stripped.compute_tile(0, 10, 0, 0).unwrap(), 1);

    // RowsPerStrip == u32::MAX clamps tl to length.
    let single_strip = ImageGeometry {
        rows_per_strip: u32::MAX,
        ..stripped.clone()
    };
    assert_eq!(single_strip.tile_size64().unwrap(), 2100);
    assert_eq!(single_strip.number_of_tiles().unwrap(), 1);

    // Reject width == 0, length == 0, rows_per_strip == 0, or half-configured tile extents.
    let mut bad_zero_rps = stripped.clone();
    bad_zero_rps.rows_per_strip = 0;
    assert!(bad_zero_rps.tile_row_size64().is_err());
    assert!(bad_zero_rps.tile_size64().is_err());
    assert!(bad_zero_rps.number_of_tiles().is_err());

    let mut bad_half_tile = stripped.clone();
    bad_half_tile.tile_width = 16;
    assert!(bad_half_tile.is_tiled());
    assert!(bad_half_tile.tile_row_size64().is_err());
    assert!(bad_half_tile.number_of_tiles().is_err());

    // F9: 16x16 YCbCr tiles match upstream LibTIFF TIFFTileSize64 (2x1->512, 2x2/4x1->384, 4x2->320).
    for (sub, expected) in [([2, 1], 512_u64), ([2, 2], 384), ([4, 1], 384), ([4, 2], 320)] {
        let g = ImageGeometry {
            width: 32,
            length: 32,
            bits_per_sample: 8,
            samples_per_pixel: 3,
            tile_width: 16,
            tile_length: 16,
            photometric: PHOTOMETRIC_YCBCR,
            ycbcr_subsampling: sub,
            ..Default::default()
        };
        assert_eq!(g.tile_size64().unwrap(), expected, "tile sub {:?}", sub);
        assert_eq!(g.tile_size64_upsampled(true).unwrap(), 768);
    }

    // F32: 19x16 YCbCr 4x vertical subsampling strips (4x4->180, 1x4->228).
    for (sub, expected) in [([4, 4], 180_u64), ([1, 4], 228)] {
        let g = ImageGeometry {
            width: 19,
            length: 16,
            bits_per_sample: 8,
            samples_per_pixel: 3,
            rows_per_strip: 8,
            photometric: PHOTOMETRIC_YCBCR,
            ycbcr_subsampling: sub,
            ..Default::default()
        };
        assert_eq!(g.strip_size64().unwrap(), expected, "strip sub {:?}", sub);
        assert_eq!(g.tile_size64().unwrap(), expected, "stripped tile {:?}", sub);
    }

    // Omitted ROWSPERSTRIP (u32::MAX) on a small single-strip uncompressed image chops
    // ROWSPERSTRIP to 8192 while keeping 1 strip (matching ChopUpSingleUncompressedStrip).
    let mut tracker = AllocTracker::default();
    let omitted_rps = ImageGeometry {
        width: 8,
        length: 4,
        bits_per_sample: 1,
        samples_per_pixel: 1,
        rows_per_strip: u32::MAX,
        ..Default::default()
    };
    let omitted_l = omitted_rps
        .chopped_strip_layout(&[100], &[4], false, true, Some(200), &mut tracker)
        .unwrap()
        .unwrap();
    assert_eq!(omitted_l.rows_per_strip, 8192);
    assert_eq!(omitted_l.offsets, vec![100]);
    assert_eq!(omitted_l.byte_counts, vec![4]);

    // 100x100 gray (1 strip, new_rps = 81): strip chop NEVER increases RowsPerStrip.
    for (rps, expect_chop) in [
        (1_u32, false),
        (50_u32, false),
        (100_u32, true),
        (u32::MAX, true),
    ] {
        let g_rps = ImageGeometry {
            width: 100,
            length: 100,
            bits_per_sample: 8,
            samples_per_pixel: 1,
            rows_per_strip: rps,
            ..Default::default()
        };
        let plan = g_rps
            .chopped_strip_layout(&[100], &[10_000], false, true, Some(20_000), &mut tracker)
            .unwrap();
        if expect_chop {
            let layout = plan.expect("expected chop when new_rps < rows_per_strip");
            assert_eq!(layout.rows_per_strip, 81);
            assert_eq!(layout.offsets, vec![100, 8200]);
            assert_eq!(layout.byte_counts, vec![8100, 1900]);
        } else {
            assert!(plan.is_none(), "RPS={rps} must not be chopped upward to 81");
        }
    }
}

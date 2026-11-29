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

#![allow(clippy::excessive_precision)]

use super::*;
use std::error::Error;

fn assert_close_f32(actual: f32, expected: f32, tol: f32) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "f32 mismatch: actual={actual} expected={expected} diff={diff} > tol={tol}"
    );
}

fn assert_close_f64(actual: f64, expected: f64, rel_tol: f64) {
    if expected == 0.0 {
        assert_eq!(actual, 0.0);
    } else {
        let rel = (actual - expected).abs() / expected.abs();
        assert!(
            rel <= rel_tol,
            "f64 mismatch: actual={actual} expected={expected} rel={rel} > rel_tol={rel_tol}"
        );
    }
}

#[test]
fn test_color_error_display_and_trait() {
    let variants = [
        ColorError::InvalidLumaCoefficients,
        ColorError::InvalidRefBlackWhite,
        ColorError::InvalidDisplayMatrix,
        ColorError::InvalidDisplayParams,
        ColorError::InvalidReferenceWhite,
    ];
    for err in variants {
        let msg = format!("{err}");
        assert!(!msg.is_empty());
        assert!(err.source().is_none());
        let te: TiffError = err.into();
        assert!(!te.to_string().is_empty());
    }
    assert_ne!(
        ColorError::InvalidLumaCoefficients,
        ColorError::InvalidRefBlackWhite
    );
}

#[test]
fn test_ycbcr_reference_vectors_and_tables() {
    let bt601 = [0.299_f32, 0.587, 0.114];
    let full = [0.0_f32, 255.0, 128.0, 255.0, 128.0, 255.0];
    let studio = [16.0_f32, 235.0, 128.0, 240.0, 128.0, 240.0];
    let bt709 = [0.2126_f32, 0.7152, 0.0722];

    let c0 = YCbCrToRgb::init(&bt601, &full).unwrap();
    assert_eq!(YCbCrToRgb::CLAMP_OFFSET, 256);
    assert!(c0.clamp_buffer()[..256].iter().all(|&v| v == 0));
    for i in 0..256 {
        assert_eq!(c0.clamp_buffer()[256 + i], i as u8);
    }
    assert!(c0.clamp_buffer()[512..].iter().all(|&v| v == 255));

    assert_eq!(
        (
            c0.y_tab()[0],
            c0.cr_r_tab()[0],
            c0.cb_b_tab()[0],
            c0.cr_g_tab()[0],
            c0.cb_g_tab()[0]
        ),
        (0, -179, -227, 5_990_656, 2_919_552)
    );
    assert_eq!(
        (
            c0.y_tab()[128],
            c0.cr_r_tab()[128],
            c0.cb_b_tab()[128],
            c0.cr_g_tab()[128],
            c0.cb_g_tab()[128]
        ),
        (128, 0, 0, 0, 32768)
    );
    assert_eq!(
        (
            c0.y_tab()[255],
            c0.cr_r_tab()[255],
            c0.cb_b_tab()[255],
            c0.cr_g_tab()[255],
            c0.cb_g_tab()[255]
        ),
        (255, 178, 225, -5_943_854, -2_831_463)
    );

    assert_eq!(c0.ycbcr_to_rgb(16, -10, 200), (117, 9, 0));
    assert_eq!(c0.ycbcr_to_rgb(128, 64, 200), (229, 99, 15));
    assert_eq!(c0.ycbcr8_to_rgb8(128, 64, 200), [229, 99, 15]);
    assert_eq!(c0.ycbcr_to_rgb(128, 128, 128), (128, 128, 128));
    assert_eq!(c0.ycbcr8_to_rgb8(128, 128, 128), [128, 128, 128]);
    assert_eq!(c0.ycbcr_to_rgb(300, 128, 200), (255, 204, 255));
    assert_eq!(c0.ycbcr_to_rgb(300, -10, 290), (255, 208, 28));

    let c1 = YCbCrToRgb::init(&bt601, &studio).unwrap();
    assert_eq!(
        (
            c1.y_tab()[0],
            c1.cr_r_tab()[0],
            c1.cb_b_tab()[0],
            c1.cr_g_tab()[0],
            c1.cb_g_tab()[0]
        ),
        (-18, -203, -257, 6_786_290, 3_302_953)
    );
    assert_eq!(
        (
            c1.y_tab()[235],
            c1.cr_r_tab()[235],
            c1.cb_b_tab()[235],
            c1.cr_g_tab()[235],
            c1.cb_g_tab()[235]
        ),
        (255, 170, 214, -5_663_042, -2_696_145)
    );
    assert_eq!(c1.ycbcr_to_rgb(128, 64, 200), (244, 97, 2));
    assert_eq!(c1.ycbcr_to_rgb(300, 64, 255), (255, 200, 150));

    let c2 = YCbCrToRgb::init(&bt709, &[15.5, 235.5, 127.5, 240.5, 128.25, 239.75]).unwrap();
    assert_eq!(
        (
            c2.y_tab()[255],
            c2.cr_r_tab()[255],
            c2.cb_b_tab()[255],
            c2.cr_g_tab()[255],
            c2.cb_g_tab()[255]
        ),
        (278, 227, 263, -4_417_776, -1_710_424)
    );
}

#[test]
fn test_ycbcr_edge_cases_and_validation() {
    let valid_rbw = [0.0_f32, 255.0, 128.0, 255.0, 128.0, 255.0];
    let valid_luma = [0.299_f32, 0.587, 0.114];

    for bad_luma in [
        [0.0, 0.0, 0.0],
        [0.299, 0.0, 0.114],
        [0.0, 1.0, 0.0],
        [-0.1, 0.5, 0.6],
        [0.3, -0.5, 0.2],
        [0.3, 0.5, -0.2],
        [f32::NAN, 0.5, 0.2],
        [0.3, f32::INFINITY, 0.2],
        [0.3, f32::NEG_INFINITY, 0.2],
    ] {
        let res = YCbCrToRgb::init(&bad_luma, &valid_rbw);
        if bad_luma == [0.0, 1.0, 0.0] {
            assert!(res.is_ok());
        } else {
            assert_eq!(res, Err(ColorError::InvalidLumaCoefficients));
        }
    }

    for bad in [
        [f32::NAN, 255.0, 128.0, 255.0, 128.0, 255.0],
        [0.0, f32::INFINITY, 128.0, 255.0, 128.0, 255.0],
        [0.0, f32::NEG_INFINITY, 128.0, 255.0, 128.0, 255.0],
        [-2_147_483_520.0, 255.0, 128.0, 255.0, 128.0, 255.0],
        [0.0, 2_147_483_648.0, 128.0, 255.0, 128.0, 255.0],
        [10.0, 10.0, 128.0, 255.0, 128.0, 255.0],
        [0.0, 255.0, 128.0, 128.0, 128.0, 255.0],
        [0.0, 255.0, 128.0, 255.0, 128.0, 128.0],
    ] {
        assert_eq!(
            YCbCrToRgb::init(&valid_luma, &bad),
            Err(ColorError::InvalidRefBlackWhite)
        );
        // Upstream total init_lenient never fails even on zero/degenerate RBW spans!
        let _ = YCbCrToRgb::init_lenient(&valid_luma, &bad);
    }

    // Extreme RBW boundary near RBW_MIN/RBW_MAX and zero all-RBW span matching upstream C.
    let zero_rbw = [0.0_f32; 6];
    let lenient_zero = YCbCrToRgb::init_lenient(&valid_luma, &zero_rbw);
    assert_eq!(lenient_zero.y_tab()[1], 255);
    let extreme_rbw = [-2_147_483_392.0_f32, 2_147_483_520.0, -2_147_483_392.0, 2_147_483_520.0, -2_147_483_392.0, 2_147_483_520.0];
    assert!(YCbCrToRgb::init(&valid_luma, &extreme_rbw).is_ok());

    let clamped_hi_lo = YCbCrToRgb::init(&[1.5, 0.01, 0.0], &valid_rbw).unwrap();
    assert_eq!(clamped_hi_lo.cr_r_tab()[255], 0);
    let clamped_d2 = YCbCrToRgb::init(&[0.5, 0.01, 0.5], &valid_rbw).unwrap();
    assert!(clamped_d2.cr_g_tab()[255] < 0);
    let nan_clamped = YCbCrToRgb::init_lenient(&[f32::NAN, 1.0, 0.0], &valid_rbw);
    assert_eq!(nan_clamped.cr_r_tab()[255], 0);

    let tiny_span =
        YCbCrToRgb::init(&valid_luma, &[128.0, 128.0001, 128.0, 128.0001, 128.0, 128.0001])
            .unwrap();
    assert_eq!(tiny_span.y_tab()[0], -4096);
    assert_eq!(tiny_span.y_tab()[255], 4096);
}

#[test]
fn test_cielab_reference_vectors() {
    let srgb = TiffDisplay::srgb();
    let d50 = CieLabToRgb::init_boxed(&srgb, &[D50_X0, D50_Y0, D50_Z0]).unwrap();
    assert_eq!(d50.range(), CIELABTORGB_TABLE_RANGE);
    assert_eq!(d50.white_point(), [D50_X0, D50_Y0, D50_Z0]);
    assert_eq!(*d50.display(), srgb);
    assert_close_f32(d50.rstep(), 0.066, 1e-6);
    assert_close_f32(d50.gstep(), 0.066, 1e-6);
    assert_close_f32(d50.bstep(), 0.066, 1e-6);

    type CieLabVector = (u32, i32, i32, (f32, f32, f32), (u32, u32, u32));
    let d50_cases: &[CieLabVector] = &[
        (0, -128, -128, (-3.16998863, 0.0, 38.8247604), (0, 64, 174)),
        (0, 0, 0, (1.27317671e-5, 0.0, 1.08889117e-5), (0, 0, 0)),
        (22, 0, 127, (0.922728777, 0.9551121, -5.93727589), (63, 0, 0)),
        (23, 0, -128, (0.967513919, 1.00338495, 51.6688881), (0, 51, 197)),
        (23, 127, -128, (9.9910984, 1.00338495, 51.6688881), (67, 0, 198)),
        (128, 0, 0, (17.9189434, 18.5832977, 15.3252735), (133, 123, 107)),
        (128, 127, -50, (54.0764122, 18.5832977, 45.5794067), (255, 0, 186)),
        (255, 0, 0, (96.4250031, 100.0, 82.4680023), (255, 252, 222)),
        (255, 127, 127, (190.143814, 100.0, 4.01018238), (255, 55, 0)),
    ];
    for &(l, a, b, (ex, ey, ez), ergb) in d50_cases {
        let (x, y, z) = d50.cielab_to_xyz(l, a, b);
        assert_close_f32(x, ex, 1e-4);
        assert_close_f32(y, ey, 1e-4);
        assert_close_f32(z, ez, 1e-4);
        assert_eq!(d50.xyz_to_rgb(x, y, z), ergb);
    }

    let (x16, y16, z16) = d50.cielab16_to_xyz(5800, -1000, 2500);
    assert_close_f32(x16, 0.848020554, 1e-5);
    assert_close_f32(y16, 0.979775429, 1e-5);
    assert_close_f32(z16, 0.290899336, 1e-5);
    let (x16b, y16b, z16b) = d50.cielab16_to_xyz(32768, -1000, 2500);
    assert_close_f32(x16b, 17.0391884, 1e-4);
    assert_close_f32(y16b, 18.4192905, 1e-4);
    assert_close_f32(z16b, 11.6052961, 1e-4);

    let d65 = CieLabToRgb::init(&srgb, &[D65_X0, D65_Y0, D65_Z0]).unwrap();
    let (wx, wy, wz) = d65.cielab_to_xyz(255, 0, 0);
    assert_close_f32(wx, D65_X0, 1e-4);
    assert_close_f32(wy, D65_Y0, 1e-4);
    assert_close_f32(wz, D65_Z0, 1e-4);
    assert_eq!(d65.xyz_to_rgb(wx, wy, wz), (255, 255, 255));

    let custom = TiffDisplay {
        d_mat: srgb.d_mat,
        d_ycr: 100.0,
        d_ycg: 200.0,
        d_ycb: 300.0,
        d_vrwr: 255,
        d_vrwg: 1023,
        d_vrwb: 65535,
        d_y0r: 1.0,
        d_y0g: 2.0,
        d_y0b: 3.0,
        d_gamma_r: 2.2,
        d_gamma_g: 1.8,
        d_gamma_b: 2.4,
    };
    let custom_lab = CieLabToRgb::init(&custom, &[D65_X0, D65_Y0, D65_Z0]).unwrap();
    assert_close_f32(custom_lab.yr2r()[750], 186.083725, 1e-4);
    assert_close_f32(custom_lab.yg2g()[750], 696.044067, 1e-3);
    assert_close_f32(custom_lab.yb2b()[750], 49095.7773, 1e-1);
    assert_eq!(custom_lab.xyz_to_rgb(50.0, 60.0, 70.0), (157, 810, 53748));
    assert_eq!(
        custom_lab.xyz_to_rgb(1000.0, 1000.0, 1000.0),
        (255, 1023, 65535)
    );
    assert_eq!(custom_lab.xyz_to_rgb(-10.0, -10.0, -10.0), (0, 0, 0));
    assert_eq!(
        custom_lab.xyz_to_rgb(f32::NAN, f32::INFINITY, f32::NEG_INFINITY),
        (0, 0, 0)
    );
}

#[test]
fn test_cielab_validation_errors_and_lenient() {
    let srgb = TiffDisplay::srgb();
    let white = [D65_X0, D65_Y0, D65_Z0];

    for bad_w in [
        [0.0, 100.0, 100.0],
        [95.0, 0.0, 100.0],
        [95.0, 100.0, -1.0],
        [f32::NAN, 100.0, 100.0],
        [95.0, f32::INFINITY, 100.0],
    ] {
        assert_eq!(
            CieLabToRgb::init(&srgb, &bad_w),
            Err(ColorError::InvalidReferenceWhite)
        );
        let _ = CieLabToRgb::init_lenient(&srgb, &bad_w);
    }

    let mut singular = srgb;
    singular.d_mat[2] = singular.d_mat[0];
    assert_eq!(
        CieLabToRgb::init(&singular, &white),
        Err(ColorError::InvalidDisplayMatrix)
    );
    let mut nan_mat = srgb;
    nan_mat.d_mat[1][1] = f32::NAN;
    assert_eq!(
        CieLabToRgb::init(&nan_mat, &white),
        Err(ColorError::InvalidDisplayMatrix)
    );
    let mut bad_gamma = srgb;
    bad_gamma.d_gamma_r = 0.0;
    assert_eq!(
        CieLabToRgb::init(&bad_gamma, &white),
        Err(ColorError::InvalidDisplayParams)
    );
    bad_gamma.d_gamma_r = 2.4;
    bad_gamma.d_gamma_g = -1.0;
    assert_eq!(
        CieLabToRgb::init(&bad_gamma, &white),
        Err(ColorError::InvalidDisplayParams)
    );
    bad_gamma.d_gamma_g = 2.4;
    bad_gamma.d_gamma_b = 0.0;
    assert_eq!(
        CieLabToRgb::init(&bad_gamma, &white),
        Err(ColorError::InvalidDisplayParams)
    );
    bad_gamma.d_gamma_b = f32::INFINITY;
    assert_eq!(
        CieLabToRgb::init(&bad_gamma, &white),
        Err(ColorError::InvalidDisplayParams)
    );

    let mut bad_span = srgb;
    bad_span.d_ycr = 1.0;
    assert_eq!(
        CieLabToRgb::init(&bad_span, &white),
        Err(ColorError::InvalidDisplayParams)
    );
    bad_span.d_ycr = 100.0;
    bad_span.d_ycg = 0.5;
    assert_eq!(
        CieLabToRgb::init(&bad_span, &white),
        Err(ColorError::InvalidDisplayParams)
    );
    bad_span.d_ycg = 100.0;
    bad_span.d_ycb = 0.5;
    assert_eq!(
        CieLabToRgb::init(&bad_span, &white),
        Err(ColorError::InvalidDisplayParams)
    );

    let mut overflow_span = srgb;
    overflow_span.d_ycr = f32::MAX;
    overflow_span.d_y0r = -f32::MAX;
    assert_eq!(
        CieLabToRgb::init(&overflow_span, &white),
        Err(ColorError::InvalidDisplayParams)
    );

    let mut overflow_g = srgb;
    overflow_g.d_ycg = f32::MAX;
    overflow_g.d_y0g = -f32::MAX;
    assert_eq!(
        CieLabToRgb::init(&overflow_g, &white),
        Err(ColorError::InvalidDisplayParams)
    );

    let mut overflow_b = srgb;
    overflow_b.d_ycb = f32::MAX;
    overflow_b.d_y0b = -f32::MAX;
    assert_eq!(
        CieLabToRgb::init(&overflow_b, &white),
        Err(ColorError::InvalidDisplayParams)
    );

    let mut subnormal_rstep = srgb;
    subnormal_rstep.d_y0r = 0.0;
    subnormal_rstep.d_ycr = f32::MIN_POSITIVE;
    let _ = CieLabToRgb::init(&subnormal_rstep, &white);
}

#[test]
fn test_logl16_and_logl10_conversions() {
    assert_eq!(logl16_to_y(0), 0.0);
    assert_eq!(logl16_to_y(0x8000), 0.0);
    assert_close_f64(logl16_to_y(1), 5.4430725766481543e-20, 1e-12);
    assert_close_f64(logl16_to_y(16384), 1.0013547198921049, 1e-12);
    assert_close_f64(logl16_to_y(0x7fff), 1.8421787711448689e+19, 1e-12);
    assert_close_f64(logl16_to_y(0x8001), -5.4430725766481543e-20, 1e-12);
    assert_close_f64(logl16_to_y(0xffff), -1.8421787711448689e+19, 1e-12);

    assert_eq!(logl16_from_y(0.0, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl16_from_y(1e-21, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl16_from_y(-1e-21, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl16_from_y(f64::NAN, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl16_from_y(5.5e-20, SGILOGENCODE_NODITHER), 5);
    assert_eq!(logl16_from_y(1.0, SGILOGENCODE_NODITHER), 16384);
    assert_eq!(logl16_from_y(100.0, SGILOGENCODE_NODITHER), 18084);
    assert_eq!(logl16_from_y(1e20, SGILOGENCODE_NODITHER), 0x7fff);
    assert_eq!(logl16_from_y(f64::INFINITY, SGILOGENCODE_NODITHER), 0x7fff);
    assert_eq!(logl16_from_y(-5.5e-20, SGILOGENCODE_NODITHER), -32763);
    assert_eq!(logl16_from_y(-1.0, SGILOGENCODE_NODITHER), -16384);
    assert_eq!(
        logl16_to_y(logl16_from_y(-1.0, SGILOGENCODE_NODITHER)),
        logl16_to_y(0xc000)
    );
    assert_eq!(logl16_from_y(-1e20, SGILOGENCODE_NODITHER), 0xffff);
    assert_eq!(
        logl16_from_y(f64::NEG_INFINITY, SGILOGENCODE_NODITHER),
        0xffff
    );

    for _ in 0..32 {
        let d = logl16_from_y(1.0, SGILOGENCODE_RANDITHER);
        assert!((d - 16384).abs() <= 1);
        let d_min = logl16_from_y(LOGL16_MIN_Y * 1.0001, SGILOGENCODE_RANDITHER);
        assert!((0..=2).contains(&d_min));
    }

    assert_eq!(logl10_to_y(0), 0.0);
    assert_close_f64(logl10_to_y(1), 0.0002481392370388072, 1e-12);
    assert_close_f64(logl10_to_y(17), 0.00029508894619789585, 1e-12);
    assert_close_f64(logl10_to_y(765), 0.97328720878961705, 1e-12);
    assert_close_f64(logl10_to_y(1020), 15.404847549088997, 1e-12);
    assert_close_f64(logl10_to_y(1023), 15.913590775738143, 1e-12);
    assert!(logl10_to_y(1024) > logl10_to_y(1023));

    assert_eq!(logl10_from_y(0.0, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl10_from_y(-1.0, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl10_from_y(f64::NEG_INFINITY, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl10_from_y(f64::NAN, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl10_from_y(0.0001, SGILOGENCODE_NODITHER), 0);
    assert_eq!(logl10_from_y(0.0003, SGILOGENCODE_NODITHER), 19);
    assert_eq!(logl10_from_y(0.1, SGILOGENCODE_NODITHER), 555);
    assert_eq!(logl10_from_y(1.0, SGILOGENCODE_NODITHER), 768);
    assert_eq!(logl10_from_y(15.741, SGILOGENCODE_NODITHER), 1022);
    assert_eq!(logl10_from_y(15.75, SGILOGENCODE_NODITHER), 1023);
    assert_eq!(logl10_from_y(f64::INFINITY, SGILOGENCODE_NODITHER), 1023);

    for _ in 0..32 {
        let d = logl10_from_y(1.0, SGILOGENCODE_RANDITHER);
        assert!((d - 768).abs() <= 1);
        let d_hi = logl10_from_y(LOGL10_MAX_Y - 1e-6, SGILOGENCODE_RANDITHER);
        assert!((1021..=1023).contains(&d_hi));
    }
}

#[test]
fn test_uv_encode_decode_and_logluv() {
    assert_eq!(uv_decode(-1), None);
    assert_eq!(uv_decode(16289), None);

    for em in 0..16289 {
        let (u, v) = uv_decode(em).expect("valid uv index");
        assert_eq!(uv_encode(u, v, SGILOGENCODE_NODITHER), em);
    }

    let (u0, v0) = uv_decode(0).unwrap();
    assert_close_f64(u0, 0.249413006240502, 1e-12);
    assert_close_f64(v0, 0.018689999589696527, 1e-12);
    let (u_end, v_end) = uv_decode(16288).unwrap();
    assert_close_f64(u_end, 0.09540900238789618, 1e-12);
    assert_close_f64(v_end, 0.58569001709111035, 1e-12);

    assert_eq!(uv_encode(U_NEU, V_NEU, SGILOGENCODE_NODITHER), 12266);
    assert_eq!(uv_encode(f64::NAN, 0.5, SGILOGENCODE_NODITHER), 12266);
    assert_eq!(uv_encode(0.2, f64::NAN, SGILOGENCODE_NODITHER), 12266);
    assert_eq!(uv_encode(0.2, 0.0, SGILOGENCODE_NODITHER), 260);
    assert_eq!(uv_encode(0.25, 0.0, SGILOGENCODE_NODITHER), 1);
    assert_eq!(uv_encode(0.2, 0.9, SGILOGENCODE_NODITHER), 16094);
    assert_eq!(uv_encode(0.0, V_NEU, SGILOGENCODE_NODITHER), 12549);
    assert_eq!(uv_encode(0.9, V_NEU, SGILOGENCODE_NODITHER), 13064);
    assert_eq!(uv_encode(f64::INFINITY, V_NEU, SGILOGENCODE_NODITHER), 13064);
    assert_eq!(uv_encode(U_NEU, f64::INFINITY, SGILOGENCODE_NODITHER), 16094);
    assert_eq!(uv_encode(-1.0, V_NEU, SGILOGENCODE_NODITHER), 12549);

    // OOG quadrants & RANDITHER near UV_VSTART
    for &(u, v) in &[(0.8, 0.8), (0.0, 0.8), (0.0, 0.0), (0.8, 0.0)] {
        let idx = uv_encode(u, v, SGILOGENCODE_NODITHER);
        assert!((0..16289).contains(&idx));
    }
    for _ in 0..16 {
        let idx = uv_encode(0.248, UV_VSTART + 0.001, SGILOGENCODE_RANDITHER);
        assert!((0..16289).contains(&idx));
    }

    type LogLuvVector = ([f32; 3], u32, [f32; 3], u32, [f32; 3], [u8; 3]);
    let luv_cases: &[LogLuvVector] = &[
        (
            [0.0, 0.0, 0.0],
            12266,
            [0.0, 0.0, 0.0],
            22210,
            [0.0, 0.0, 0.0],
            [0, 0, 0],
        ),
        (
            [0.95047, 1.0, 1.08883],
            12_594_838,
            [0.956099331, 1.00542986, 1.11730528],
            1_073_762_752,
            [0.95388788, 1.00135469, 1.07353032],
            [233, 255, 255],
        ),
        (
            [0.4124, 0.2126, 0.0193],
            10_254_740,
            [0.414323151, 0.213667214, 0.0199076347],
            1_036_302_550,
            [0.41183728, 0.212801188, 0.0189735331],
            [233, 0, 0],
        ),
        (
            [0.3576, 0.7152, 0.1192],
            12_090_930,
            [0.357304245, 0.718688011, 0.129408613],
            1_065_628_646,
            [0.359828323, 0.715775013, 0.120719105],
            [0, 255, 3],
        ),
        (
            [0.1805, 0.0722, 0.9505],
            8_603_021,
            [0.179514349, 0.0723400041, 0.946033895],
            1_010_124_608,
            [0.180185333, 0.0722421333, 0.956368268],
            [0, 3, 255],
        ),
        (
            [0.001, 0.002, 0.003],
            3_189_568,
            [0.00099739444, 0.0020067303, 0.00303620961],
            923_281_848,
            [0.00101148488, 0.00199859682, 0.00299383304],
            [0, 14, 14],
        ),
        (
            [-0.5, 1.0, 0.5],
            12_597_953,
            [0.00947840977, 1.00542986, 0.626754403],
            1_073_742_054,
            [0.00488730613, 1.00135469, 0.335051984],
            [0, 255, 146],
        ),
        (
            [0.5, -1.0, 0.5],
            12266,
            [0.0, 0.0, 0.0],
            3_221_247_682,
            [0.0, 0.0, 0.0],
            [255, 0, 234],
        ),
    ];

    for &(xyz, c24, exp_d24, c32, exp_d32, exp_rgb) in luv_cases {
        assert_eq!(logluv24_from_xyz(&xyz, SGILOGENCODE_NODITHER), c24);
        let d24 = logluv24_to_xyz(c24);
        for i in 0..3 {
            assert_close_f32(d24[i], exp_d24[i], 1e-5);
        }
        assert_eq!(logluv32_from_xyz(&xyz, SGILOGENCODE_NODITHER), c32);
        let d32 = logluv32_to_xyz(c32);
        for i in 0..3 {
            assert_close_f32(d32[i], exp_d32[i], 1e-5);
        }
        assert_eq!(xyz_to_rgb24(&xyz), exp_rgb);
    }

    let bad_uv24 = logluv24_to_xyz((500 << 14) | 0x3fff);
    assert_close_f32(bad_uv24[0], 0.0551808886, 1e-6);
    assert_close_f32(bad_uv24[1], 0.0551808886, 1e-6);
    assert_close_f32(bad_uv24[2], 0.0551808886, 1e-6);
    assert_eq!(logluv32_to_xyz(0x8001_56c2), [0.0, 0.0, 0.0]);

    assert_eq!(
        logluv24_from_xyz(&[f32::NAN, 1.0, 1.0], SGILOGENCODE_NODITHER),
        (768 << 14) | 12266
    );
    assert_eq!(
        logluv24_from_xyz(&[1.0, f32::NAN, 1.0], SGILOGENCODE_NODITHER),
        12266
    );
    assert_eq!(
        logluv32_from_xyz(&[f32::NAN, 1.0, 1.0], SGILOGENCODE_NODITHER),
        0x4000_56c2
    );
    assert_eq!(
        logluv32_from_xyz(&[f32::INFINITY, 1.0, 1.0], SGILOGENCODE_NODITHER),
        0x4000_56c2
    );
    assert_eq!(
        logluv32_from_xyz(&[1.0, 0.001, -1.0], SGILOGENCODE_NODITHER),
        0x3608_56c2
    );
    assert_eq!(
        logluv32_from_xyz(&[1.0, 0.001, 0.0], SGILOGENCODE_NODITHER),
        0x3608_ff03
    );
    assert_eq!(
        logluv32_from_xyz(&[0.001, -0.01, 1.0], SGILOGENCODE_NODITHER),
        0xb95b_0000
    );
    assert_eq!(
        logluv32_from_xyz(&[0.5, 1.0, -5.0], SGILOGENCODE_NODITHER),
        0x4000_ffff
    );
    assert_eq!(
        logluv32_from_xyz(&[1e30, 1e-18, 0.0], SGILOGENCODE_NODITHER),
        0x0434_ff00
    );

    let r24 = logluv24_from_xyz(&[0.4, 0.5, 0.6], SGILOGENCODE_RANDITHER);
    assert!((r24 & 0x3fff) < 16289);
    let r32 = logluv32_from_xyz(&[0.4, 0.5, 0.6], SGILOGENCODE_RANDITHER);
    assert_ne!(r32, 0);

    assert_eq!(xyz_to_rgb24(&[f32::NAN, 0.5, 2.0]), [0, 0, 0]);
    assert_eq!(xyz_to_rgb24(&[10.0, 10.0, 10.0]), [255, 255, 255]);
    assert_eq!(xyz_to_rgb24(&[-1.0, -1.0, -1.0]), [0, 0, 0]);
    assert_eq!(linear_to_rgb24_byte(0.25), 128);
}

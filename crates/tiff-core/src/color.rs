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

//! Color space conversion math matching upstream LibTIFF (`tif_color.c` & `tif_luv.c`).

use core::cell::Cell;
use core::fmt;

/// CIE D65 standard illuminant white point X coordinate.
pub const D65_X0: f32 = 95.0470;
/// CIE D65 standard illuminant white point Y coordinate.
pub const D65_Y0: f32 = 100.0;
/// CIE D65 standard illuminant white point Z coordinate.
pub const D65_Z0: f32 = 108.8827;

/// CIE D50 standard illuminant white point X coordinate.
pub const D50_X0: f32 = 96.4250;
/// CIE D50 standard illuminant white point Y coordinate.
pub const D50_Y0: f32 = 100.0;
/// CIE D50 standard illuminant white point Z coordinate.
pub const D50_Z0: f32 = 82.4680;

/// Number of steps in the `CieLabToRgb` gamma lookup tables (`Yr2r`, `Yg2g`, `Yb2b`).
pub const CIELABTORGB_TABLE_RANGE: usize = 1500;

/// CIE 1976 UCS `(u', v')` neutral white point `u'` coordinate (`4/19`).
pub const U_NEU: f64 = 0.210526316;
/// CIE 1976 UCS `(u', v')` neutral white point `v'` coordinate (`9/19`).
pub const V_NEU: f64 = 0.473684211;
/// Quantization scale for 8-bit `(u', v')` encoding in SGI LogLuv.
pub const UVSCALE: f64 = 410.0;

/// SGI LogLuv encoding control: truncate without dithering.
pub const SGILOGENCODE_NODITHER: i32 = 0;
/// SGI LogLuv encoding control: add uniform `[-0.5, +0.5]` random dither.
pub const SGILOGENCODE_RANDITHER: i32 = 1;

const YCBCR_SHIFT: i32 = 16;
const YCBCR_ONE_HALF: i32 = 1 << (YCBCR_SHIFT - 1);

/// Lower/upper bounds used by LibTIFF `initYCbCrConversion` for safe `f32 -> i32` casts.
const RBW_MIN: f32 = -2_147_483_520.0;
const RBW_MAX: f32 = 2_147_483_648.0;

const UV_NVS: usize = 163;
const UV_NDX: i32 = 16289;
const UV_SQSIZ: f64 = 0.0035_f32 as f64;
const UV_INV_SQSIZ: f64 = 1.0_f64 / UV_SQSIZ;
const UV_VSTART: f64 = 0.01694_f32 as f64;

const LOGL16_MAX_Y: f64 = 1.8371976e+19;
const LOGL16_MIN_Y: f64 = 5.4136769e-20;
const LOGL10_MAX_Y: f64 = 15.742;
const LOGL10_MIN_Y: f64 = 0.00024283;

/// Errors returned when initializing color conversion tables with invalid parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorError {
    /// YCbCr luma coefficients contain non-finite/negative values or zero green luma.
    InvalidLumaCoefficients,
    /// YCbCr reference black/white values are non-finite, out of range, or degenerate.
    InvalidRefBlackWhite,
    /// Display XYZ->luminance matrix is non-finite or singular (non-invertible).
    InvalidDisplayMatrix,
    /// Display luminance bounds (`d_Y0*`, `d_YC*`) or gamma values are invalid.
    InvalidDisplayParams,
    /// Reference white point contains non-finite or non-positive coordinates.
    InvalidReferenceWhite,
}

impl fmt::Display for ColorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLumaCoefficients => {
                f.write_str("invalid or zero YCbCr luma coefficients")
            }
            Self::InvalidRefBlackWhite => {
                f.write_str("invalid or degenerate YCbCr reference black/white values")
            }
            Self::InvalidDisplayMatrix => {
                f.write_str("invalid or non-invertible display XYZ-to-luminance matrix")
            }
            Self::InvalidDisplayParams => {
                f.write_str("invalid display luminance bounds or gamma parameters")
            }
            Self::InvalidReferenceWhite => {
                f.write_str("invalid or non-positive CIE reference white point")
            }
        }
    }
}

impl std::error::Error for ColorError {}

/// Lookup-table state for YCbCr-to-RGB conversion matching upstream `TIFFYCbCrToRGB`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YCbCrToRgb {
    clamptab: [u8; 1024],
    cr_r_tab: [i32; 256],
    cb_b_tab: [i32; 256],
    cr_g_tab: [i32; 256],
    cb_g_tab: [i32; 256],
    y_tab: [i32; 256],
}

impl YCbCrToRgb {
    /// Zero-based index inside [`YCbCrToRgb::clamp_buffer`] where `0..=255` identity starts.
    pub const CLAMP_OFFSET: usize = 256;

    /// Initializes YCbCr-to-RGB conversion tables matching `TIFFYCbCrToRGBInit`.
    ///
    /// Returns `Err` for NaN/Inf/negative/zero-green `luma` or non-finite,
    /// out-of-range, or zero-span `ref_black_white` values without panicking
    /// or dividing by zero.
    pub fn init(luma: [f32; 3], ref_black_white: &[f32; 6]) -> Result<Self, ColorError> {
        if luma.iter().any(|&v| !v.is_finite()) || luma[0] < 0.0 || luma[1] <= 0.0 || luma[2] < 0.0
        {
            return Err(ColorError::InvalidLumaCoefficients);
        }
        if ref_black_white
            .iter()
            .any(|&v| !(v > RBW_MIN && v < RBW_MAX))
        {
            return Err(ColorError::InvalidRefBlackWhite);
        }

        let d5 = ref_black_white[2] - 128.0_f32;
        let d6 = (ref_black_white[3] - 128.0_f32) - d5;
        let d7 = ref_black_white[4] - 128.0_f32;
        let d8 = (ref_black_white[5] - 128.0_f32) - d7;
        let y_black = ref_black_white[0];
        let y_range = ref_black_white[1] - y_black;

        if d6 == 0.0 || d8 == 0.0 || y_range == 0.0 {
            return Err(ColorError::InvalidRefBlackWhite);
        }

        let mut clamptab = [0_u8; 1024];
        for (i, slot) in clamptab[256..512].iter_mut().enumerate() {
            *slot = i as u8;
        }
        clamptab[512..1024].fill(255);

        let d1 = 2.0_f32 - 2.0_f32 * luma[0];
        let d1_fix = fix_clamped(d1);
        let d2_fix = -fix_clamped((luma[0] * d1) / luma[1]);
        let d3 = 2.0_f32 - 2.0_f32 * luma[2];
        let d3_fix = fix_clamped(d3);
        let d4_fix = -fix_clamped((luma[2] * d3) / luma[1]);

        let d5_i = d5 as i32;
        let d7_i = d7 as i32;
        let yb_i = y_black as i32;

        let mut cr_r_tab = [0_i32; 256];
        let mut cb_b_tab = [0_i32; 256];
        let mut cr_g_tab = [0_i32; 256];
        let mut cb_g_tab = [0_i32; 256];
        let mut y_tab = [0_i32; 256];

        for i in 0..256_i32 {
            let idx = i as usize;
            let cr_v = code_to_v((i - 128) - d7_i, 127.0_f32, d8);
            let cb_v = code_to_v((i - 128) - d5_i, 127.0_f32, d6);
            let y_v = code_to_v(i - yb_i, 255.0_f32, y_range);

            cr_r_tab[idx] = (d1_fix * cr_v + YCBCR_ONE_HALF) >> YCBCR_SHIFT;
            cb_b_tab[idx] = (d3_fix * cb_v + YCBCR_ONE_HALF) >> YCBCR_SHIFT;
            cr_g_tab[idx] = d2_fix * cr_v;
            cb_g_tab[idx] = d4_fix * cb_v + YCBCR_ONE_HALF;
            y_tab[idx] = y_v;
        }

        Ok(Self {
            clamptab,
            cr_r_tab,
            cb_b_tab,
            cr_g_tab,
            cb_g_tab,
            y_tab,
        })
    }

    /// Converts a YCbCr sample triple `(y, cb, cr)` into clamped 8-bit `(r, g, b)`
    /// matching upstream `TIFFYCbCrtoRGB`.
    #[inline]
    pub fn ycbcr_to_rgb(&self, y: u32, cb: i32, cr: i32) -> (u32, u32, u32) {
        let yi = y.min(255) as usize;
        let cbi = cb.clamp(0, 255) as usize;
        let cri = cr.clamp(0, 255) as usize;
        let y_val = self.y_tab[yi];
        let r = (y_val + self.cr_r_tab[cri]).clamp(0, 255) as u32;
        let g = (y_val + ((self.cr_g_tab[cri] + self.cb_g_tab[cbi]) >> YCBCR_SHIFT))
            .clamp(0, 255) as u32;
        let b = (y_val + self.cb_b_tab[cbi]).clamp(0, 255) as u32;
        (r, g, b)
    }

    /// Returns the 1024-byte clamping buffer (`[0; 256]`, `0..=255`, `[255; 512]`).
    #[inline]
    pub fn clamp_buffer(&self) -> &[u8; 1024] {
        &self.clamptab
    }

    /// Returns the `Cr -> R` offset lookup table (`Cr_r_tab`).
    #[inline]
    pub fn cr_r_tab(&self) -> &[i32; 256] {
        &self.cr_r_tab
    }

    /// Returns the `Cb -> B` offset lookup table (`Cb_b_tab`).
    #[inline]
    pub fn cb_b_tab(&self) -> &[i32; 256] {
        &self.cb_b_tab
    }

    /// Returns the fixed-point `Cr -> G` lookup table (`Cr_g_tab`).
    #[inline]
    pub fn cr_g_tab(&self) -> &[i32; 256] {
        &self.cr_g_tab
    }

    /// Returns the fixed-point `Cb -> G` lookup table (`Cb_g_tab`, pre-biased by `1 << 15`).
    #[inline]
    pub fn cb_g_tab(&self) -> &[i32; 256] {
        &self.cb_g_tab
    }

    /// Returns the `Y` scaling lookup table (`Y_tab`).
    #[inline]
    pub fn y_tab(&self) -> &[i32; 256] {
        &self.y_tab
    }
}

#[inline]
fn fix_clamped(x: f32) -> i32 {
    if x < 0.0 {
        0
    } else if x > 2.0 {
        2 << YCBCR_SHIFT
    } else {
        ((x as f64) * ((1_i64 << YCBCR_SHIFT) as f64) + 0.5) as i32
    }
}

#[inline]
fn code_to_v(diff: i32, cr: f32, range: f32) -> i32 {
    let v = (diff as f32) * cr / range;
    v.clamp(-4096.0_f32, 4096.0_f32) as i32
}

/// Display device characteristics matching C `TIFFDisplay` in `tiffio.h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TiffDisplay {
    /// 3x3 XYZ-to-RGB-luminance conversion matrix.
    pub d_mat: [[f32; 3]; 3],
    /// Red light output for reference white.
    pub d_ycr: f32,
    /// Green light output for reference white.
    pub d_ycg: f32,
    /// Blue light output for reference white.
    pub d_ycb: f32,
    /// Pixel value for reference white (red).
    pub d_vrwr: u32,
    /// Pixel value for reference white (green).
    pub d_vrwg: u32,
    /// Pixel value for reference white (blue).
    pub d_vrwb: u32,
    /// Residual black light output (red).
    pub d_y0r: f32,
    /// Residual black light output (green).
    pub d_y0g: f32,
    /// Residual black light output (blue).
    pub d_y0b: f32,
    /// Red channel gamma exponent.
    pub d_gamma_r: f32,
    /// Green channel gamma exponent.
    pub d_gamma_g: f32,
    /// Blue channel gamma exponent.
    pub d_gamma_b: f32,
}

impl TiffDisplay {
    /// Returns the default sRGB display profile used by upstream LibTIFF `tif_getimage.c`.
    pub const fn srgb() -> Self {
        Self {
            d_mat: [
                [3.2410, -1.5374, -0.4986],
                [-0.9692, 1.8760, 0.0416],
                [0.0556, -0.2040, 1.0570],
            ],
            d_ycr: 100.0,
            d_ycg: 100.0,
            d_ycb: 100.0,
            d_vrwr: 255,
            d_vrwg: 255,
            d_vrwb: 255,
            d_y0r: 1.0,
            d_y0g: 1.0,
            d_y0b: 1.0,
            d_gamma_r: 2.4,
            d_gamma_g: 2.4,
            d_gamma_b: 2.4,
        }
    }
}

/// CIE `L*a*b*` 1976-to-XYZ-to-RGB converter matching upstream `TIFFCIELabToRGB`.
#[derive(Debug, Clone, PartialEq)]
pub struct CieLabToRgb {
    range: usize,
    rstep: f32,
    gstep: f32,
    bstep: f32,
    x0: f32,
    y0: f32,
    z0: f32,
    display: TiffDisplay,
    yr2r: [f32; CIELABTORGB_TABLE_RANGE + 1],
    yg2g: [f32; CIELABTORGB_TABLE_RANGE + 1],
    yb2b: [f32; CIELABTORGB_TABLE_RANGE + 1],
}

impl CieLabToRgb {
    /// Initializes CIE Lab-to-RGB state matching upstream `TIFFCIELabToRGBInit`.
    ///
    /// Validates white-point positivity, matrix finiteness and invertibility,
    /// positive display gamma values, and strictly increasing luminance bounds.
    pub fn init(display: &TiffDisplay, ref_white: &[f32; 3]) -> Result<Self, ColorError> {
        if ref_white.iter().any(|&v| !v.is_finite() || v <= 0.0) {
            return Err(ColorError::InvalidReferenceWhite);
        }

        let m = &display.d_mat;
        if m.iter().flatten().any(|&v| !v.is_finite()) {
            return Err(ColorError::InvalidDisplayMatrix);
        }
        let det = (m[0][0] as f64)
            * ((m[1][1] as f64) * (m[2][2] as f64) - (m[1][2] as f64) * (m[2][1] as f64))
            - (m[0][1] as f64)
                * ((m[1][0] as f64) * (m[2][2] as f64) - (m[1][2] as f64) * (m[2][0] as f64))
            + (m[0][2] as f64)
                * ((m[1][0] as f64) * (m[2][1] as f64) - (m[1][1] as f64) * (m[2][0] as f64));
        if !det.is_finite() || det.abs() <= 1e-12 {
            return Err(ColorError::InvalidDisplayMatrix);
        }

        let bounds = [
            display.d_ycr,
            display.d_ycg,
            display.d_ycb,
            display.d_y0r,
            display.d_y0g,
            display.d_y0b,
            display.d_gamma_r,
            display.d_gamma_g,
            display.d_gamma_b,
        ];
        if bounds.iter().any(|&v| !v.is_finite())
            || display.d_gamma_r <= 0.0
            || display.d_gamma_g <= 0.0
            || display.d_gamma_b <= 0.0
            || display.d_ycr <= display.d_y0r
            || display.d_ycg <= display.d_y0g
            || display.d_ycb <= display.d_y0b
        {
            return Err(ColorError::InvalidDisplayParams);
        }

        let rstep = (display.d_ycr - display.d_y0r) / (CIELABTORGB_TABLE_RANGE as f32);
        if !rstep.is_finite() || rstep <= 0.0 {
            return Err(ColorError::InvalidDisplayParams);
        }

        // Upstream LibTIFF 4.7.2 sets rstep, gstep, and bstep identically from d_YCR - d_Y0R.
        let gstep = rstep;
        let bstep = rstep;

        let mut yr2r = [0.0_f32; CIELABTORGB_TABLE_RANGE + 1];
        let mut yg2g = [0.0_f32; CIELABTORGB_TABLE_RANGE + 1];
        let mut yb2b = [0.0_f32; CIELABTORGB_TABLE_RANGE + 1];
        fill_gamma_table(&mut yr2r, display.d_vrwr, display.d_gamma_r);
        fill_gamma_table(&mut yg2g, display.d_vrwg, display.d_gamma_g);
        fill_gamma_table(&mut yb2b, display.d_vrwb, display.d_gamma_b);

        Ok(Self {
            range: CIELABTORGB_TABLE_RANGE,
            rstep,
            gstep,
            bstep,
            x0: ref_white[0],
            y0: ref_white[1],
            z0: ref_white[2],
            display: *display,
            yr2r,
            yg2g,
            yb2b,
        })
    }

    /// Converts 8-bit CIE `L*a*b*` coordinates into CIE XYZ, matching `TIFFCIELabToXYZ`.
    #[inline]
    pub fn cielab_to_xyz(&self, l: u32, a: i32, b: i32) -> (f32, f32, f32) {
        self.cielab16_to_xyz(
            l.wrapping_shl(8).wrapping_add(l),
            a.wrapping_shl(8),
            b.wrapping_shl(8),
        )
    }

    /// Converts 16-bit CIE `L*a*b*` coordinates into CIE XYZ, matching `TIFFCIELab16ToXYZ`.
    pub fn cielab16_to_xyz(&self, l: u32, a: i32, b: i32) -> (f32, f32, f32) {
        let l_star = (l as f32) * 100.0_f32 / 65535.0_f32;
        let (y, tmp) = if l_star < 8.856_f32 {
            let y = (l_star * self.y0) / 903.292_f32;
            let tmp = 7.787_f32 * (y / self.y0) + 16.0_f32 / 116.0_f32;
            (y, tmp)
        } else {
            let tmp = (l_star + 16.0_f32) / 116.0_f32;
            let y = self.y0 * tmp * tmp * tmp;
            (y, tmp)
        };

        let tmp_a = (a as f32) * (1.0_f32 / 256.0_f32) / 500.0_f32 + tmp;
        let x = if tmp_a < 0.2069_f32 {
            (self.x0 * (tmp_a - 0.13793_f32)) / 7.787_f32
        } else {
            self.x0 * tmp_a * tmp_a * tmp_a
        };

        let tmp_b = tmp - (b as f32) * (1.0_f32 / 256.0_f32) / 200.0_f32;
        let z = if tmp_b < 0.2069_f32 {
            (self.z0 * (tmp_b - 0.13793_f32)) / 7.787_f32
        } else {
            self.z0 * tmp_b * tmp_b * tmp_b
        };

        (x, y, z)
    }

    /// Converts CIE XYZ coordinates to display RGB pixel values, matching `TIFFXYZToRGB`.
    pub fn xyz_to_rgb(&self, x: f32, y: f32, z: f32) -> (u32, u32, u32) {
        let m = &self.display.d_mat;
        let yr = (m[0][0] * x + m[0][1] * y) + m[0][2] * z;
        let yg = (m[1][0] * x + m[1][1] * y) + m[1][2] * z;
        let yb = (m[2][0] * x + m[2][1] * y) + m[2][2] * z;

        let r = channel_from_luminance(
            yr,
            self.display.d_y0r,
            self.display.d_ycr,
            self.rstep,
            self.display.d_vrwr,
            &self.yr2r,
        );
        let g = channel_from_luminance(
            yg,
            self.display.d_y0g,
            self.display.d_ycg,
            self.gstep,
            self.display.d_vrwg,
            &self.yg2g,
        );
        let b = channel_from_luminance(
            yb,
            self.display.d_y0b,
            self.display.d_ycb,
            self.bstep,
            self.display.d_vrwb,
            &self.yb2b,
        );
        (r, g, b)
    }

    /// Returns the lookup table range (`1500`).
    #[inline]
    pub fn range(&self) -> usize {
        self.range
    }

    /// Returns the red luminance step size (`rstep`).
    #[inline]
    pub fn rstep(&self) -> f32 {
        self.rstep
    }

    /// Returns the green luminance step size (`gstep`).
    #[inline]
    pub fn gstep(&self) -> f32 {
        self.gstep
    }

    /// Returns the blue luminance step size (`bstep`).
    #[inline]
    pub fn bstep(&self) -> f32 {
        self.bstep
    }

    /// Returns the reference white point `[X0, Y0, Z0]`.
    #[inline]
    pub fn white_point(&self) -> [f32; 3] {
        [self.x0, self.y0, self.z0]
    }

    /// Returns the display profile copied into this converter.
    #[inline]
    pub fn display(&self) -> &TiffDisplay {
        &self.display
    }

    /// Returns the red gamma lookup table (`Yr2r`).
    #[inline]
    pub fn yr2r(&self) -> &[f32; CIELABTORGB_TABLE_RANGE + 1] {
        &self.yr2r
    }

    /// Returns the green gamma lookup table (`Yg2g`).
    #[inline]
    pub fn yg2g(&self) -> &[f32; CIELABTORGB_TABLE_RANGE + 1] {
        &self.yg2g
    }

    /// Returns the blue gamma lookup table (`Yb2b`).
    #[inline]
    pub fn yb2b(&self) -> &[f32; CIELABTORGB_TABLE_RANGE + 1] {
        &self.yb2b
    }
}

fn fill_gamma_table(table: &mut [f32; CIELABTORGB_TABLE_RANGE + 1], v_white: u32, gamma: f32) {
    let inv_gamma = 1.0_f64 / (gamma as f64);
    let max_i = CIELABTORGB_TABLE_RANGE as f64;
    let vw = v_white as f32;
    for (i, slot) in table.iter_mut().enumerate() {
        let base = (i as f64) / max_i;
        *slot = vw * (base.powf(inv_gamma) as f32);
    }
}

#[inline]
fn channel_from_luminance(
    y_lum: f32,
    y0: f32,
    yc: f32,
    step: f32,
    vrw: u32,
    table: &[f32; CIELABTORGB_TABLE_RANGE + 1],
) -> u32 {
    let clamped = y_lum.max(y0).min(yc);
    let idx = (((clamped - y0) / step) as usize).min(CIELABTORGB_TABLE_RANGE);
    let v = table[idx];
    let rounded = if v > 0.0 { v + 0.5 } else { v - 0.5 };
    (rounded.max(0.0) as u32).min(vrw)
}

thread_local! {
    static DITHER_STATE: Cell<u32> = const { Cell::new(0x1357_9bdf) };
}

#[inline]
fn tiff_itrunc(x: f64, em: i32) -> i32 {
    if em == SGILOGENCODE_NODITHER {
        x as i32
    } else {
        let jitter = DITHER_STATE.with(|cell| {
            let next = cell.get().wrapping_mul(1_103_515_245).wrapping_add(12_345);
            cell.set(next);
            ((next >> 16) & 0x7fff) as f64 / 32_767.0 - 0.5
        });
        (x + jitter) as i32
    }
}

/// Decodes a 16-bit signed SGI LogL value to CIE Y luminance, matching `LogL16toY`.
pub fn logl16_to_y(l16: i32) -> f64 {
    let mag = l16 & 0x7fff;
    if mag == 0 {
        return 0.0;
    }
    let y = (((mag as f64) + 0.5) * (core::f64::consts::LN_2 / 256.0)
        - 64.0 * core::f64::consts::LN_2)
        .exp();
    if (l16 & 0x8000) != 0 {
        -y
    } else {
        y
    }
}

/// Encodes a CIE Y luminance to 16-bit signed SGI LogL, matching `LogL16fromY`.
pub fn logl16_from_y(y: f64, em: i32) -> i32 {
    if y >= LOGL16_MAX_Y {
        0x7fff
    } else if y <= -LOGL16_MAX_Y {
        0xffff
    } else if y > LOGL16_MIN_Y {
        tiff_itrunc(256.0 * (y.log2() + 64.0), em)
    } else if y < -LOGL16_MIN_Y {
        (!0x7fff_i32) | tiff_itrunc(256.0 * ((-y).log2() + 64.0), em)
    } else {
        0
    }
}

/// Decodes a 10-bit SGI LogL value to CIE Y luminance, matching `LogL10toY`.
pub fn logl10_to_y(l10: i32) -> f64 {
    if l10 == 0 {
        return 0.0;
    }
    (((l10 as f64) + 0.5) * (core::f64::consts::LN_2 / 64.0) - 12.0 * core::f64::consts::LN_2)
        .exp()
}

/// Encodes a CIE Y luminance to 10-bit SGI LogL (`0..=1023`), matching `LogL10fromY`.
///
/// Non-positive and NaN inputs map cleanly to `0`; `+inf` and values `>= 15.742` map to `1023`.
pub fn logl10_from_y(y: f64, em: i32) -> i32 {
    if y >= LOGL10_MAX_Y {
        0x3ff
    } else if y.is_nan() || y <= LOGL10_MIN_Y {
        0
    } else {
        tiff_itrunc(64.0 * (y.log2() + 12.0), em).clamp(0, 0x3ff)
    }
}

#[derive(Clone, Copy)]
struct UvRow {
    u_beg: f32,
    nus: i16,
    v_strt: i16,
}

#[rustfmt::skip]
const UV_ROW: [UvRow; UV_NVS] = [
    UvRow { u_beg: 0.247663, nus: 4, v_strt: 0 },
    UvRow { u_beg: 0.243779, nus: 6, v_strt: 4 },
    UvRow { u_beg: 0.241684, nus: 7, v_strt: 10 },
    UvRow { u_beg: 0.237874, nus: 9, v_strt: 17 },
    UvRow { u_beg: 0.235906, nus: 10, v_strt: 26 },
    UvRow { u_beg: 0.232153, nus: 12, v_strt: 36 },
    UvRow { u_beg: 0.228352, nus: 14, v_strt: 48 },
    UvRow { u_beg: 0.226259, nus: 15, v_strt: 62 },
    UvRow { u_beg: 0.222371, nus: 17, v_strt: 77 },
    UvRow { u_beg: 0.220410, nus: 18, v_strt: 94 },
    UvRow { u_beg: 0.214710, nus: 21, v_strt: 112 },
    UvRow { u_beg: 0.212714, nus: 22, v_strt: 133 },
    UvRow { u_beg: 0.210721, nus: 23, v_strt: 155 },
    UvRow { u_beg: 0.204976, nus: 26, v_strt: 178 },
    UvRow { u_beg: 0.202986, nus: 27, v_strt: 204 },
    UvRow { u_beg: 0.199245, nus: 29, v_strt: 231 },
    UvRow { u_beg: 0.195525, nus: 31, v_strt: 260 },
    UvRow { u_beg: 0.193560, nus: 32, v_strt: 291 },
    UvRow { u_beg: 0.189878, nus: 34, v_strt: 323 },
    UvRow { u_beg: 0.186216, nus: 36, v_strt: 357 },
    UvRow { u_beg: 0.186216, nus: 36, v_strt: 393 },
    UvRow { u_beg: 0.182592, nus: 38, v_strt: 429 },
    UvRow { u_beg: 0.179003, nus: 40, v_strt: 467 },
    UvRow { u_beg: 0.175466, nus: 42, v_strt: 507 },
    UvRow { u_beg: 0.172001, nus: 44, v_strt: 549 },
    UvRow { u_beg: 0.172001, nus: 44, v_strt: 593 },
    UvRow { u_beg: 0.168612, nus: 46, v_strt: 637 },
    UvRow { u_beg: 0.168612, nus: 46, v_strt: 683 },
    UvRow { u_beg: 0.163575, nus: 49, v_strt: 729 },
    UvRow { u_beg: 0.158642, nus: 52, v_strt: 778 },
    UvRow { u_beg: 0.158642, nus: 52, v_strt: 830 },
    UvRow { u_beg: 0.158642, nus: 52, v_strt: 882 },
    UvRow { u_beg: 0.153815, nus: 55, v_strt: 934 },
    UvRow { u_beg: 0.153815, nus: 55, v_strt: 989 },
    UvRow { u_beg: 0.149097, nus: 58, v_strt: 1044 },
    UvRow { u_beg: 0.149097, nus: 58, v_strt: 1102 },
    UvRow { u_beg: 0.142746, nus: 62, v_strt: 1160 },
    UvRow { u_beg: 0.142746, nus: 62, v_strt: 1222 },
    UvRow { u_beg: 0.142746, nus: 62, v_strt: 1284 },
    UvRow { u_beg: 0.138270, nus: 65, v_strt: 1346 },
    UvRow { u_beg: 0.138270, nus: 65, v_strt: 1411 },
    UvRow { u_beg: 0.138270, nus: 65, v_strt: 1476 },
    UvRow { u_beg: 0.132166, nus: 69, v_strt: 1541 },
    UvRow { u_beg: 0.132166, nus: 69, v_strt: 1610 },
    UvRow { u_beg: 0.126204, nus: 73, v_strt: 1679 },
    UvRow { u_beg: 0.126204, nus: 73, v_strt: 1752 },
    UvRow { u_beg: 0.126204, nus: 73, v_strt: 1825 },
    UvRow { u_beg: 0.120381, nus: 77, v_strt: 1898 },
    UvRow { u_beg: 0.120381, nus: 77, v_strt: 1975 },
    UvRow { u_beg: 0.120381, nus: 77, v_strt: 2052 },
    UvRow { u_beg: 0.120381, nus: 77, v_strt: 2129 },
    UvRow { u_beg: 0.112962, nus: 82, v_strt: 2206 },
    UvRow { u_beg: 0.112962, nus: 82, v_strt: 2288 },
    UvRow { u_beg: 0.112962, nus: 82, v_strt: 2370 },
    UvRow { u_beg: 0.107450, nus: 86, v_strt: 2452 },
    UvRow { u_beg: 0.107450, nus: 86, v_strt: 2538 },
    UvRow { u_beg: 0.107450, nus: 86, v_strt: 2624 },
    UvRow { u_beg: 0.107450, nus: 86, v_strt: 2710 },
    UvRow { u_beg: 0.100343, nus: 91, v_strt: 2796 },
    UvRow { u_beg: 0.100343, nus: 91, v_strt: 2887 },
    UvRow { u_beg: 0.100343, nus: 91, v_strt: 2978 },
    UvRow { u_beg: 0.095126, nus: 95, v_strt: 3069 },
    UvRow { u_beg: 0.095126, nus: 95, v_strt: 3164 },
    UvRow { u_beg: 0.095126, nus: 95, v_strt: 3259 },
    UvRow { u_beg: 0.095126, nus: 95, v_strt: 3354 },
    UvRow { u_beg: 0.088276, nus: 100, v_strt: 3449 },
    UvRow { u_beg: 0.088276, nus: 100, v_strt: 3549 },
    UvRow { u_beg: 0.088276, nus: 100, v_strt: 3649 },
    UvRow { u_beg: 0.088276, nus: 100, v_strt: 3749 },
    UvRow { u_beg: 0.081523, nus: 105, v_strt: 3849 },
    UvRow { u_beg: 0.081523, nus: 105, v_strt: 3954 },
    UvRow { u_beg: 0.081523, nus: 105, v_strt: 4059 },
    UvRow { u_beg: 0.081523, nus: 105, v_strt: 4164 },
    UvRow { u_beg: 0.074861, nus: 110, v_strt: 4269 },
    UvRow { u_beg: 0.074861, nus: 110, v_strt: 4379 },
    UvRow { u_beg: 0.074861, nus: 110, v_strt: 4489 },
    UvRow { u_beg: 0.074861, nus: 110, v_strt: 4599 },
    UvRow { u_beg: 0.068290, nus: 115, v_strt: 4709 },
    UvRow { u_beg: 0.068290, nus: 115, v_strt: 4824 },
    UvRow { u_beg: 0.068290, nus: 115, v_strt: 4939 },
    UvRow { u_beg: 0.068290, nus: 115, v_strt: 5054 },
    UvRow { u_beg: 0.063573, nus: 119, v_strt: 5169 },
    UvRow { u_beg: 0.063573, nus: 119, v_strt: 5288 },
    UvRow { u_beg: 0.063573, nus: 119, v_strt: 5407 },
    UvRow { u_beg: 0.063573, nus: 119, v_strt: 5526 },
    UvRow { u_beg: 0.057219, nus: 124, v_strt: 5645 },
    UvRow { u_beg: 0.057219, nus: 124, v_strt: 5769 },
    UvRow { u_beg: 0.057219, nus: 124, v_strt: 5893 },
    UvRow { u_beg: 0.057219, nus: 124, v_strt: 6017 },
    UvRow { u_beg: 0.050985, nus: 129, v_strt: 6141 },
    UvRow { u_beg: 0.050985, nus: 129, v_strt: 6270 },
    UvRow { u_beg: 0.050985, nus: 129, v_strt: 6399 },
    UvRow { u_beg: 0.050985, nus: 129, v_strt: 6528 },
    UvRow { u_beg: 0.050985, nus: 129, v_strt: 6657 },
    UvRow { u_beg: 0.044859, nus: 134, v_strt: 6786 },
    UvRow { u_beg: 0.044859, nus: 134, v_strt: 6920 },
    UvRow { u_beg: 0.044859, nus: 134, v_strt: 7054 },
    UvRow { u_beg: 0.044859, nus: 134, v_strt: 7188 },
    UvRow { u_beg: 0.040571, nus: 138, v_strt: 7322 },
    UvRow { u_beg: 0.040571, nus: 138, v_strt: 7460 },
    UvRow { u_beg: 0.040571, nus: 138, v_strt: 7598 },
    UvRow { u_beg: 0.040571, nus: 138, v_strt: 7736 },
    UvRow { u_beg: 0.036339, nus: 142, v_strt: 7874 },
    UvRow { u_beg: 0.036339, nus: 142, v_strt: 8016 },
    UvRow { u_beg: 0.036339, nus: 142, v_strt: 8158 },
    UvRow { u_beg: 0.036339, nus: 142, v_strt: 8300 },
    UvRow { u_beg: 0.032139, nus: 146, v_strt: 8442 },
    UvRow { u_beg: 0.032139, nus: 146, v_strt: 8588 },
    UvRow { u_beg: 0.032139, nus: 146, v_strt: 8734 },
    UvRow { u_beg: 0.032139, nus: 146, v_strt: 8880 },
    UvRow { u_beg: 0.027947, nus: 150, v_strt: 9026 },
    UvRow { u_beg: 0.027947, nus: 150, v_strt: 9176 },
    UvRow { u_beg: 0.027947, nus: 150, v_strt: 9326 },
    UvRow { u_beg: 0.023739, nus: 154, v_strt: 9476 },
    UvRow { u_beg: 0.023739, nus: 154, v_strt: 9630 },
    UvRow { u_beg: 0.023739, nus: 154, v_strt: 9784 },
    UvRow { u_beg: 0.023739, nus: 154, v_strt: 9938 },
    UvRow { u_beg: 0.019504, nus: 158, v_strt: 10092 },
    UvRow { u_beg: 0.019504, nus: 158, v_strt: 10250 },
    UvRow { u_beg: 0.019504, nus: 158, v_strt: 10408 },
    UvRow { u_beg: 0.016976, nus: 161, v_strt: 10566 },
    UvRow { u_beg: 0.016976, nus: 161, v_strt: 10727 },
    UvRow { u_beg: 0.016976, nus: 161, v_strt: 10888 },
    UvRow { u_beg: 0.016976, nus: 161, v_strt: 11049 },
    UvRow { u_beg: 0.012639, nus: 165, v_strt: 11210 },
    UvRow { u_beg: 0.012639, nus: 165, v_strt: 11375 },
    UvRow { u_beg: 0.012639, nus: 165, v_strt: 11540 },
    UvRow { u_beg: 0.009991, nus: 168, v_strt: 11705 },
    UvRow { u_beg: 0.009991, nus: 168, v_strt: 11873 },
    UvRow { u_beg: 0.009991, nus: 168, v_strt: 12041 },
    UvRow { u_beg: 0.009016, nus: 170, v_strt: 12209 },
    UvRow { u_beg: 0.009016, nus: 170, v_strt: 12379 },
    UvRow { u_beg: 0.009016, nus: 170, v_strt: 12549 },
    UvRow { u_beg: 0.006217, nus: 173, v_strt: 12719 },
    UvRow { u_beg: 0.006217, nus: 173, v_strt: 12892 },
    UvRow { u_beg: 0.005097, nus: 175, v_strt: 13065 },
    UvRow { u_beg: 0.005097, nus: 175, v_strt: 13240 },
    UvRow { u_beg: 0.005097, nus: 175, v_strt: 13415 },
    UvRow { u_beg: 0.003909, nus: 177, v_strt: 13590 },
    UvRow { u_beg: 0.003909, nus: 177, v_strt: 13767 },
    UvRow { u_beg: 0.002340, nus: 177, v_strt: 13944 },
    UvRow { u_beg: 0.002389, nus: 170, v_strt: 14121 },
    UvRow { u_beg: 0.001068, nus: 164, v_strt: 14291 },
    UvRow { u_beg: 0.001653, nus: 157, v_strt: 14455 },
    UvRow { u_beg: 0.000717, nus: 150, v_strt: 14612 },
    UvRow { u_beg: 0.001614, nus: 143, v_strt: 14762 },
    UvRow { u_beg: 0.000270, nus: 136, v_strt: 14905 },
    UvRow { u_beg: 0.000484, nus: 129, v_strt: 15041 },
    UvRow { u_beg: 0.001103, nus: 123, v_strt: 15170 },
    UvRow { u_beg: 0.001242, nus: 115, v_strt: 15293 },
    UvRow { u_beg: 0.001188, nus: 109, v_strt: 15408 },
    UvRow { u_beg: 0.001011, nus: 103, v_strt: 15517 },
    UvRow { u_beg: 0.000709, nus: 97, v_strt: 15620 },
    UvRow { u_beg: 0.000301, nus: 89, v_strt: 15717 },
    UvRow { u_beg: 0.002416, nus: 82, v_strt: 15806 },
    UvRow { u_beg: 0.003251, nus: 76, v_strt: 15888 },
    UvRow { u_beg: 0.003246, nus: 69, v_strt: 15964 },
    UvRow { u_beg: 0.004141, nus: 62, v_strt: 16033 },
    UvRow { u_beg: 0.005963, nus: 55, v_strt: 16095 },
    UvRow { u_beg: 0.008839, nus: 47, v_strt: 16150 },
    UvRow { u_beg: 0.010490, nus: 40, v_strt: 16197 },
    UvRow { u_beg: 0.016994, nus: 31, v_strt: 16237 },
    UvRow { u_beg: 0.023659, nus: 21, v_strt: 16268 },
];

/// Out-of-gamut boundary lookup table indexed by quantized polar angle around `(U_NEU, V_NEU)`.
#[rustfmt::skip]
const OOG_TABLE: [i32; 100] = [
    11873, 11375, 10727, 10250, 9784, 9176, 8734, 8300, 7736, 7322,
    6786, 6270, 5893, 5407, 4824, 4379, 3849, 3354, 2796, 2370,
    1825, 1411, 934, 549, 260, 77, 1, 76, 259, 548,
    829, 1159, 1609, 1897, 2287, 2795, 3163, 3548, 4058, 4598,
    5168, 5644, 6269, 6785, 7459, 8157, 9025, 9783, 10726, 11872,
    13064, 14290, 14761, 15040, 15292, 15407, 15516, 15619, 15716, 15716,
    15805, 15805, 15887, 15887, 15887, 15963, 15963, 15963, 16032, 16032,
    16032, 16032, 16094, 16094, 16094, 16094, 16149, 16149, 16149, 16196,
    16196, 16196, 16236, 16236, 16236, 16267, 16267, 16288, 16285, 16280,
    16274, 16268, 16150, 15888, 15517, 15041, 14455, 13767, 13065, 12549,
];

#[inline]
fn oog_encode(u: f64, v: f64) -> i32 {
    let ang = (v - V_NEU).atan2(u - U_NEU);
    let idx = (ang * (50.0 / 3.141592659876_f64) + 50.0) as isize;
    OOG_TABLE[idx.clamp(0, 99) as usize]
}

/// Encodes CIE 1976 `(u', v')` chromaticity into a 14-bit gamut-mapped index (`0..=16288`),
/// matching `uv_encode`.
///
/// Out-of-gamut and infinite coordinates are projected onto the CIE gamut boundary;
/// NaN coordinates map to the neutral `(U_NEU, V_NEU)` index.
pub fn uv_encode(u: f64, v: f64, em: i32) -> i32 {
    let (u, v) = if u.is_nan() || v.is_nan() {
        (U_NEU, V_NEU)
    } else {
        (u, v)
    };
    if v < UV_VSTART {
        return oog_encode(u, v);
    }
    let vi = tiff_itrunc((v - UV_VSTART) * UV_INV_SQSIZ, em);
    if (vi as u32) >= (UV_NVS as u32) {
        return oog_encode(u, v);
    }
    let row = &UV_ROW[vi as usize];
    let u_beg = row.u_beg as f64;
    if u < u_beg {
        return oog_encode(u, v);
    }
    let ui = tiff_itrunc((u - u_beg) * UV_INV_SQSIZ, em);
    if (ui as u32) >= (row.nus as u32) {
        return oog_encode(u, v);
    }
    row.v_strt as i32 + ui
}

/// Decodes a 14-bit SGI LogLuv chromaticity index (`0..=16288`) back into `(u', v')`,
/// matching `uv_decode`. Returns `None` for out-of-range indices.
pub fn uv_decode(em: i32) -> Option<(f64, f64)> {
    if !(0..UV_NDX).contains(&em) {
        return None;
    }
    let mut ndx = 0usize;
    let mut limit = UV_NVS;
    while limit - ndx > 1 {
        let step = (ndx + limit) >> 1;
        let v_strt = UV_ROW[step].v_strt as i32;
        if em == v_strt {
            ndx = step;
            break;
        } else if em < v_strt {
            limit = step;
        } else {
            ndx = step;
        }
    }
    let u = ((em - UV_ROW[ndx].v_strt as i32) as f64 + 0.5) * UV_SQSIZ
        + (UV_ROW[ndx].u_beg as f64);
    let v = (ndx as f64 + 0.5) * UV_SQSIZ + UV_VSTART;
    Some((u, v))
}

#[inline]
fn uv_to_xyz(y: f64, u: f64, v: f64) -> [f32; 3] {
    let d = 6.0 * u - 16.0 * v + 12.0;
    let x_chrom = 9.0 * u / d;
    let y_chrom = 4.0 * v / d;
    let z_chrom = 1.0 - x_chrom - y_chrom;
    [
        (x_chrom / y_chrom * y) as f32,
        y as f32,
        (z_chrom / y_chrom * y) as f32,
    ]
}

#[inline]
fn xyz_to_uv(xyz: &[f32; 3]) -> (f64, f64) {
    let x = xyz[0] as f64;
    let y = xyz[1] as f64;
    let z = xyz[2] as f64;
    let d = x + 15.0 * y + 3.0 * z;
    if !d.is_finite() || d <= 0.0 {
        return (U_NEU, V_NEU);
    }
    // Since x, y, z originate as f32 (|val| <= 3.4e38) and d > 0.0 is finite,
    // 4*x/d and 9*y/d cannot overflow f64.
    (4.0 * x / d, 9.0 * y / d)
}

/// Decodes a 24-bit packed SGI LogLuv pixel into CIE XYZ, matching `LogLuv24toXYZ`.
pub fn logluv24_to_xyz(encoded: u32) -> [f32; 3] {
    let y = logl10_to_y(((encoded >> 14) & 0x3ff) as i32);
    if y <= 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let (u, v) = uv_decode((encoded & 0x3fff) as i32).unwrap_or((U_NEU, V_NEU));
    uv_to_xyz(y, u, v)
}

/// Encodes CIE XYZ into a 24-bit packed SGI LogLuv pixel, matching `LogLuv24fromXYZ`.
pub fn logluv24_from_xyz(xyz: &[f32; 3], em: i32) -> u32 {
    let l = logl10_from_y(xyz[1] as f64, em);
    let (u, v) = if l == 0 {
        (U_NEU, V_NEU)
    } else {
        xyz_to_uv(xyz)
    };
    let uv = uv_encode(u, v, em) as u32;
    ((l as u32) << 14) | (uv & 0x3fff)
}

/// Decodes a 32-bit packed SGI LogLuv pixel into CIE XYZ, matching `LogLuv32toXYZ`.
pub fn logluv32_to_xyz(encoded: u32) -> [f32; 3] {
    let y = logl16_to_y((encoded >> 16) as i32);
    if y <= 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let u = (((encoded >> 8) & 0xff) as f64 + 0.5) * (1.0 / UVSCALE);
    let v = ((encoded & 0xff) as f64 + 0.5) * (1.0 / UVSCALE);
    uv_to_xyz(y, u, v)
}

/// Encodes CIE XYZ into a 32-bit packed SGI LogLuv pixel, matching `LogLuv32fromXYZ`.
pub fn logluv32_from_xyz(xyz: &[f32; 3], em: i32) -> u32 {
    let l = logl16_from_y(xyz[1] as f64, em);
    let (u, v) = if l == 0 {
        (U_NEU, V_NEU)
    } else {
        xyz_to_uv(xyz)
    };
    let u_code = if u > 0.0 {
        tiff_itrunc(u * UVSCALE, em).clamp(0, 0xff) as u32
    } else {
        0
    };
    let v_code = if v > 0.0 {
        tiff_itrunc(v * UVSCALE, em).clamp(0, 0xff) as u32
    } else {
        0
    };
    ((l as u32) << 16) | (u_code << 8) | v_code
}

#[inline]
fn linear_to_rgb24_byte(val: f64) -> u8 {
    if val >= 1.0 {
        255
    } else if val > 0.0 {
        ((256.0 * val.sqrt()) as u32).min(255) as u8
    } else {
        0
    }
}

/// Converts CIE XYZ to 24-bit gamma-2.0 sRGB-like `[R, G, B]`, matching `XYZtoRGB24`.
pub fn xyz_to_rgb24(xyz: &[f32; 3]) -> [u8; 3] {
    let x = xyz[0] as f64;
    let y = xyz[1] as f64;
    let z = xyz[2] as f64;
    let r = 2.690 * x - 1.276 * y - 0.414 * z;
    let g = -1.022 * x + 1.978 * y + 0.044 * z;
    let b = 0.061 * x - 0.224 * y + 1.163 * z;
    [
        linear_to_rgb24_byte(r),
        linear_to_rgb24_byte(g),
        linear_to_rgb24_byte(b),
    ]
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod color_tests;

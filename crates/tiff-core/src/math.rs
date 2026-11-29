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

//! Checked integer and floating-point arithmetic matching LibTIFF 4.7.2 binary ABI semantics.

use crate::error::{TiffError, TiffResult, FMT_INVALID_ADD_SSIZE, FMT_INVALID_MUL_SSIZE};

#[cfg(test)]
#[path = "math_tests.rs"]
mod math_tests;

/// Maximum positive signed size (`(tmsize_t)(SIZE_MAX >> 1)` in `include/tiffio.h`).
pub const TIFF_TMSIZE_T_MAX: usize = isize::MAX as usize;

const _: () =
    assert!((u32::MAX as u128) * (u16::MAX as u128) * (u16::MAX as u128) <= u64::MAX as u128);

/// Checked `u32` multiplication matching `_TIFFMultiply32`.
///
/// Zero operands return `Ok(0)`; overflow produces [`TiffError::IntegerOverflow`] with
/// `"Integer overflow in %s"`.
pub fn multiply_32(first: u32, second: u32, module: &'static str) -> TiffResult<u32> {
    first
        .checked_mul(second)
        .ok_or_else(|| TiffError::integer_overflow(module))
}

/// Checked `u64` multiplication matching `_TIFFMultiply64`.
///
/// Zero operands return `Ok(0)`; overflow produces [`TiffError::IntegerOverflow`] with
/// `"Integer overflow in %s"`.
pub fn multiply_64(first: u64, second: u64, module: &'static str) -> TiffResult<u64> {
    first
        .checked_mul(second)
        .ok_or_else(|| TiffError::integer_overflow(module))
}

/// Checked `u64` addition matching `_TIFFAdd64`.
pub fn add_64(first: u64, second: u64, module: &'static str) -> TiffResult<u64> {
    first
        .checked_add(second)
        .ok_or_else(|| TiffError::integer_overflow(module))
}

/// Checked positive `isize` (`tmsize_t`) multiplication matching `_TIFFMultiplySSize`.
///
/// Rejects `first <= 0` or `second <= 0` with `"Invalid argument to _TIFFMultiplySSize() in %s"`,
/// and rejects products exceeding `isize::MAX` with `"Integer overflow in %s"`.
pub fn multiply_ssize(first: isize, second: isize, module: &'static str) -> TiffResult<isize> {
    if first <= 0 || second <= 0 {
        return Err(TiffError::invalid_argument(module, FMT_INVALID_MUL_SSIZE));
    }
    first
        .checked_mul(second)
        .ok_or_else(|| TiffError::integer_overflow(module))
}

/// Checked non-negative `isize` (`tmsize_t`) addition matching `_TIFFAddSSize`.
///
/// Rejects `first < 0` or `second < 0` with `"Invalid argument to _TIFFAddSSize() in %s"`
/// (allowing `0`), and rejects sums exceeding `isize::MAX` with `"Integer overflow in %s"`.
pub fn add_ssize(first: isize, second: isize, module: &'static str) -> TiffResult<isize> {
    if first < 0 || second < 0 {
        return Err(TiffError::invalid_argument(module, FMT_INVALID_ADD_SSIZE));
    }
    first
        .checked_add(second)
        .ok_or_else(|| TiffError::integer_overflow(module))
}

/// Checked conversion from `u64` to `isize` (`tmsize_t`) matching `_TIFFCastUInt64ToSSize`.
///
/// Rejects values exceeding [`TIFF_TMSIZE_T_MAX`] with `"Integer overflow"`.
pub fn cast_u64_to_ssize(val: u64, module: &'static str) -> TiffResult<isize> {
    isize::try_from(val).map_err(|_| TiffError::integer_overflow_unnamed(module))
}

/// Checked conversion from `u64` to `u32` matching `_TIFFCastUInt64ToUInt32`.
///
/// Rejects values exceeding `u32::MAX` with `"Integer overflow"`.
pub fn cast_u64_to_u32(val: u64, module: &'static str) -> TiffResult<u32> {
    u32::try_from(val).map_err(|_| TiffError::integer_overflow_unnamed(module))
}

/// Computes byte offset of `row` matching `_TIFFComputeRowOffset`.
///
/// Returns `Ok(0)` immediately when `row == 0` (even if `row_size <= 0`), and delegates to
/// [`multiply_ssize`] when `row > 0`.
pub fn compute_row_offset(row_size: isize, row: u32, module: &'static str) -> TiffResult<isize> {
    if row == 0 {
        return Ok(0);
    }
    #[cfg(target_pointer_width = "32")]
    let row_ssize = isize::try_from(row).map_err(|_| TiffError::integer_overflow(module))?;
    #[cfg(not(target_pointer_width = "32"))]
    let row_ssize = row as isize;
    multiply_ssize(row_size, row_ssize, module)
}

/// Computes bit offset `pixel * spp * bps` matching `_TIFFComputeBitOffset`.
///
/// The product of `u32 * u16 * u16` cannot exceed `u64::MAX`, verified at compile time.
pub const fn compute_bit_offset(pixel: u32, spp: u16, bps: u16) -> u64 {
    (pixel as u64) * (spp as u64) * (bps as u64)
}

/// Ceiling division by 8 (`TIFFhowmany8_64`) without intermediate addition overflow.
pub const fn howmany8_64(bits: u64) -> u64 {
    (bits >> 3) + ((bits & 7) != 0) as u64
}

/// Computes row byte size `ceil(width * spp * bps / 8)` matching `_TIFFComputeRowSize64`.
///
/// Because `u32 * u16 * u16` never overflows `u64` and [`howmany8_64`] avoids overflow, this
/// computation is total across all `u32`, `u16`, `u16` inputs.
pub const fn compute_row_size_64(width: u32, spp: u16, bps: u16) -> u64 {
    howmany8_64(compute_bit_offset(width, spp, bps))
}

/// Overflow-safe ceiling division `ceil(x / y)` (`TIFFhowmany_64`), rejecting `y == 0`.
pub fn howmany_64(x: u64, y: u64, module: &'static str) -> TiffResult<u64> {
    if y == 0 {
        return Err(TiffError::invalid_argument(
            module,
            "Division by zero in %s",
        ));
    }
    Ok(x.div_ceil(y))
}

/// Overflow-safe round-up of `x` to a multiple of `y` (`TIFFroundup_64`), rejecting `y == 0`
/// or `u64` overflow.
pub fn roundup_64(x: u64, y: u64, module: &'static str) -> TiffResult<u64> {
    let blocks = howmany_64(x, y, module)?;
    multiply_64(blocks, y, module)
}

/// Clamps an `f64` to `u32` matching `/usr/lib/x86_64-linux-gnu/libtiff.so.6`
/// (`_TIFFClampDoubleToUInt32`).
///
/// Note on LibTIFF 4.7.2 binary ABI quirk:
/// - Negative values (including `-INFINITY`) return `0`.
/// - Values `> u32::MAX as f64` (including `+INFINITY`) **and `NaN` / `-NaN`** return `u32::MAX`
///   (`0xFFFF_FFFF`), matching the compiled `ucomisd`/`jp` behavior of upstream 4.7.2.
/// - Finite values in `[0.0, u32::MAX as f64]` truncate toward zero.
pub fn clamp_double_to_u32(val: f64) -> u32 {
    if val < 0.0 {
        0
    } else if val > f64::from(u32::MAX) || val.is_nan() {
        u32::MAX
    } else {
        val as u32
    }
}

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
use crate::error::FMT_INTEGER_OVERFLOW_IN;

#[test]
fn test_tmsize_t_max() {
    assert_eq!(TIFF_TMSIZE_T_MAX, isize::MAX as usize);
    assert_eq!(TIFF_TMSIZE_T_MAX, usize::MAX >> 1);
}

#[test]
fn test_multiply_32_and_64_and_add_64() {
    assert_eq!(multiply_32(0, u32::MAX, "m32"), Ok(0));
    assert_eq!(multiply_32(u32::MAX, 0, "m32"), Ok(0));
    assert_eq!(multiply_32(65535, 65537, "m32"), Ok(u32::MAX));
    assert_eq!(
        multiply_32(0x10000, 0x10000, "m32"),
        Err(TiffError::integer_overflow("m32"))
    );

    assert_eq!(multiply_64(0, u64::MAX, "m64"), Ok(0));
    assert_eq!(multiply_64(u64::MAX, 1, "m64"), Ok(u64::MAX));
    assert_eq!(
        multiply_64(1 << 32, 1 << 32, "m64"),
        Err(TiffError::integer_overflow("m64"))
    );

    assert_eq!(add_64(0, 0, "a64"), Ok(0));
    assert_eq!(add_64(u64::MAX - 1, 1, "a64"), Ok(u64::MAX));
    assert_eq!(
        add_64(u64::MAX, 1, "a64"),
        Err(TiffError::integer_overflow("a64"))
    );
}

#[test]
fn test_multiply_ssize_and_add_ssize() {
    assert_eq!(
        multiply_ssize(0, 5, "ms"),
        Err(TiffError::invalid_argument("ms", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(
        multiply_ssize(5, 0, "ms"),
        Err(TiffError::invalid_argument("ms", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(
        multiply_ssize(-1, 5, "ms"),
        Err(TiffError::invalid_argument("ms", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(
        multiply_ssize(5, -2, "ms"),
        Err(TiffError::invalid_argument("ms", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(
        multiply_ssize(isize::MIN, -1, "ms"),
        Err(TiffError::invalid_argument("ms", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(multiply_ssize(1, isize::MAX, "ms"), Ok(isize::MAX));
    assert_eq!(multiply_ssize(6, 7, "ms"), Ok(42));
    assert_eq!(
        multiply_ssize(isize::MAX, 2, "ms"),
        Err(TiffError::integer_overflow("ms"))
    );

    assert_eq!(add_ssize(0, 0, "as"), Ok(0));
    assert_eq!(add_ssize(0, isize::MAX, "as"), Ok(isize::MAX));
    assert_eq!(add_ssize(10, 20, "as"), Ok(30));
    assert_eq!(
        add_ssize(-1, 5, "as"),
        Err(TiffError::invalid_argument("as", FMT_INVALID_ADD_SSIZE))
    );
    assert_eq!(
        add_ssize(5, -1, "as"),
        Err(TiffError::invalid_argument("as", FMT_INVALID_ADD_SSIZE))
    );
    assert_eq!(
        add_ssize(isize::MIN, 0, "as"),
        Err(TiffError::invalid_argument("as", FMT_INVALID_ADD_SSIZE))
    );
    assert_eq!(
        add_ssize(isize::MAX, 1, "as"),
        Err(TiffError::integer_overflow("as"))
    );
}

#[test]
fn test_casts() {
    assert_eq!(cast_u64_to_ssize(0, "cs"), Ok(0));
    assert_eq!(
        cast_u64_to_ssize(TIFF_TMSIZE_T_MAX as u64, "cs"),
        Ok(isize::MAX)
    );
    let err_s = cast_u64_to_ssize((TIFF_TMSIZE_T_MAX as u64) + 1, "cs").unwrap_err();
    assert_eq!(err_s, TiffError::integer_overflow_unnamed("cs"));
    assert_eq!(err_s.to_diagnostic().fmt, "Integer overflow");
    assert_ne!(err_s.to_diagnostic().fmt, FMT_INTEGER_OVERFLOW_IN);

    assert_eq!(cast_u64_to_u32(0, "cu"), Ok(0));
    assert_eq!(cast_u64_to_u32(u64::from(u32::MAX), "cu"), Ok(u32::MAX));
    assert_eq!(
        cast_u64_to_u32(u64::from(u32::MAX) + 1, "cu"),
        Err(TiffError::integer_overflow_unnamed("cu"))
    );
}

#[test]
fn test_compute_row_and_bit_offsets_and_row_size() {
    assert_eq!(compute_row_offset(-5, 0, "ro"), Ok(0));
    assert_eq!(compute_row_offset(isize::MIN, 0, "ro"), Ok(0));
    assert_eq!(compute_row_offset(0, 0, "ro"), Ok(0));
    assert_eq!(compute_row_offset(1024, 0, "ro"), Ok(0));

    assert_eq!(
        compute_row_offset(-5, 1, "ro"),
        Err(TiffError::invalid_argument("ro", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(
        compute_row_offset(0, 1, "ro"),
        Err(TiffError::invalid_argument("ro", FMT_INVALID_MUL_SSIZE))
    );
    assert_eq!(compute_row_offset(1024, 4, "ro"), Ok(4096));
    assert_eq!(
        compute_row_offset(1, u32::MAX, "ro"),
        Ok(u32::MAX as isize)
    );
    assert_eq!(
        compute_row_offset(isize::MAX, 2, "ro"),
        Err(TiffError::integer_overflow("ro"))
    );

    assert_eq!(compute_bit_offset(0, 3, 8), 0);
    assert_eq!(compute_bit_offset(10, 3, 8), 240);
    assert_eq!(
        compute_bit_offset(u32::MAX, u16::MAX, u16::MAX),
        u64::from(u32::MAX) * u64::from(u16::MAX) * u64::from(u16::MAX)
    );

    assert_eq!(compute_row_size_64(0, 3, 8), 0);
    assert_eq!(compute_row_size_64(10, 0, 8), 0);
    assert_eq!(compute_row_size_64(10, 3, 1), 4);
    assert_eq!(compute_row_size_64(8, 1, 1), 1);
    assert_eq!(compute_row_size_64(9, 1, 1), 2);
    assert_eq!(howmany8_64(u64::MAX), (u64::MAX >> 3) + 1);
}

#[test]
fn test_howmany_and_roundup_64() {
    assert_eq!(howmany_64(0, 8, "hm"), Ok(0));
    assert_eq!(howmany_64(9, 8, "hm"), Ok(2));
    assert_eq!(howmany_64(u64::MAX, 1, "hm"), Ok(u64::MAX));
    assert_eq!(howmany_64(u64::MAX, u64::MAX, "hm"), Ok(1));
    assert_eq!(howmany_64(u64::MAX, 2, "hm"), Ok((u64::MAX >> 1) + 1));
    assert_eq!(
        howmany_64(0, 0, "hm"),
        Err(TiffError::invalid_argument("hm", "Division by zero in %s"))
    );
    assert_eq!(
        howmany_64(10, 0, "hm"),
        Err(TiffError::invalid_argument("hm", "Division by zero in %s"))
    );

    assert_eq!(roundup_64(0, 8, "ru"), Ok(0));
    assert_eq!(roundup_64(8, 8, "ru"), Ok(8));
    assert_eq!(roundup_64(9, 8, "ru"), Ok(16));
    assert_eq!(roundup_64(u64::MAX - 7, 8, "ru"), Ok(u64::MAX - 7));
    assert_eq!(
        roundup_64(u64::MAX - 6, 8, "ru"),
        Err(TiffError::integer_overflow("ru"))
    );
    assert_eq!(
        roundup_64(9, 0, "ru"),
        Err(TiffError::invalid_argument("ru", "Division by zero in %s"))
    );
}

#[test]
fn test_clamp_double_to_u32_matches_libtiff_472() {
    assert_eq!(clamp_double_to_u32(-f64::MIN_POSITIVE), 0);
    assert_eq!(clamp_double_to_u32(-1.0), 0);
    assert_eq!(clamp_double_to_u32(-0.0), 0);
    assert_eq!(clamp_double_to_u32(0.0), 0);
    assert_eq!(clamp_double_to_u32(0.5), 0);
    assert_eq!(clamp_double_to_u32(42.9), 42);
    assert_eq!(clamp_double_to_u32(f64::from(u32::MAX) - 0.1), u32::MAX - 1);
    assert_eq!(clamp_double_to_u32(f64::from(u32::MAX)), u32::MAX);
    assert_eq!(clamp_double_to_u32(f64::from(u32::MAX) + 0.5), u32::MAX);
    assert_eq!(clamp_double_to_u32(f64::from(u32::MAX) + 1.0), u32::MAX);
    assert_eq!(clamp_double_to_u32(f64::INFINITY), u32::MAX);
    assert_eq!(clamp_double_to_u32(f64::NEG_INFINITY), 0);
    assert_eq!(clamp_double_to_u32(f64::NAN), u32::MAX);
    assert_eq!(clamp_double_to_u32(-f64::NAN), u32::MAX);
}

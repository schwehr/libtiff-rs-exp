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

use std::io;

use super::*;

#[test]
fn test_diagnostic_formatting_and_display() {
    let warn = Diagnostic::warning(
        "TIFFReadDirectory",
        FMT_UNKNOWN_FIELD,
        vec![DiagArg::I32(34735), DiagArg::U32(34735)],
    );
    assert!(warn.is_warning);
    assert_eq!(
        warn.format_message(),
        "Unknown field with tag 34735 (0x87af) encountered"
    );
    assert_eq!(
        warn.to_string(),
        "TIFFReadDirectory: Unknown field with tag 34735 (0x87af) encountered"
    );

    let no_mod = Diagnostic::error("", FMT_MAX_FILE_SIZE_EXCEEDED, vec![]);
    assert!(!no_mod.is_warning);
    assert_eq!(no_mod.to_string(), "Maximum TIFF file size exceeded");
    assert_eq!(no_mod.clone(), no_mod);
    assert!(!format!("{no_mod:?}").is_empty());
}

#[test]
fn test_format_printf_specifiers_and_edge_cases() {
    // Literal %, zero-padded int/uint/hex, #x/#X, float with and without precision.
    let s = format_printf(
        "100%% %04d %i %ld %05u %#06x %#X %#X %X %.2f %g %s %s %s",
        &[
            DiagArg::I32(7),
            DiagArg::I64(-9),
            DiagArg::U32(12),
            DiagArg::U64(42),
            DiagArg::U32(0x1f),
            DiagArg::U32(0),
            DiagArg::U32(0x2a),
            DiagArg::I32(0xab),
            DiagArg::F64(12.345),
            DiagArg::I64(5),
            DiagArg::Str("ok".to_owned()),
            DiagArg::U32(11),
            DiagArg::I64(-3),
        ],
    );
    assert_eq!(s, "100% 0007 -9 12 00042 0x001f 0 0X2A AB 12.35 5 ok 11 -3");

    // Cross-type coercions and fallbacks when arg type mismatches specifier.
    let cross = format_printf(
        "%d %d %u %u %x %f %f %f %f",
        &[
            DiagArg::U64(u64::MAX),
            DiagArg::Str("bad_int".to_owned()),
            DiagArg::I32(-1),
            DiagArg::F64(1.5),
            DiagArg::Str("bad_hex".to_owned()),
            DiagArg::I32(-2),
            DiagArg::U32(3),
            DiagArg::U64(4),
            DiagArg::Str("bad_flt".to_owned()),
        ],
    );
    assert_eq!(
        cross,
        format!("{} bad_int -1 1.5 bad_hex -2 3 4 bad_flt", u64::MAX)
    );
    assert_eq!(DiagArg::F64(2.5).as_i64(), None);
    assert_eq!(DiagArg::Str("x".into()).as_u64(), None);
    assert_eq!(DiagArg::I64(9).as_u64(), Some(9));
    assert_eq!(DiagArg::U32(8).as_f64(), Some(8.0));

    // Malformed / incomplete / missing-arg format strings must not panic.
    assert_eq!(format_printf("tail%", &[]), "tail%");
    assert_eq!(format_printf("tail%04l", &[]), "tail%04l");
    assert_eq!(format_printf("val=%d", &[]), "val=%d");
    assert_eq!(
        format_printf("unknown=%q", &[DiagArg::I32(1)]),
        "unknown=%q"
    );
}

#[test]
fn test_tiff_error_variants_and_diagnostics() {
    let io_err: TiffError = io::Error::new(io::ErrorKind::UnexpectedEof, "short read").into();
    assert_eq!(io_err.to_diagnostic().fmt, "%s");
    assert_eq!(io_err.to_string(), "TiffIo: short read");
    let _: &dyn std::error::Error = &io_err;

    let hdr = TiffError::InvalidHeader("bad magic".into());
    assert_eq!(hdr.to_string(), "TIFFOpen: bad magic");

    let inv = TiffError::invalid_argument("_TIFFMultiplySSize", FMT_INVALID_MUL_SSIZE);
    assert_eq!(
        inv.to_string(),
        "_TIFFMultiplySSize: Invalid argument to _TIFFMultiplySSize() in _TIFFMultiplySSize"
    );

    let ov_named = TiffError::integer_overflow("TIFFReadDirectory");
    assert_eq!(ov_named.to_diagnostic().fmt, FMT_INTEGER_OVERFLOW_IN);
    assert_eq!(
        ov_named.to_string(),
        "TIFFReadDirectory: Integer overflow in TIFFReadDirectory"
    );

    let ov_unnamed = TiffError::integer_overflow_unnamed("_TIFFCastUInt64ToUInt32");
    assert_eq!(ov_unnamed.to_diagnostic().fmt, FMT_INTEGER_OVERFLOW);
    assert_eq!(
        ov_unnamed.to_string(),
        "_TIFFCastUInt64ToUInt32: Integer overflow"
    );

    let oom = TiffError::out_of_memory("Alloc", 4096);
    assert_eq!(
        oom.to_string(),
        "Alloc: Out of memory allocating 4096 bytes"
    );

    let single = TiffError::single_alloc_limit("Alloc", 200, 100);
    assert_eq!(single.to_diagnostic().fmt, FMT_ALLOC_SINGLE_LIMIT);
    assert_eq!(
        single.to_string(),
        "Alloc: Memory allocation of 200 bytes is beyond the 100 byte limit defined in open options"
    );

    let cum = TiffError::cumulated_alloc_limit("Alloc", 60, 50, 100);
    assert_eq!(cum.to_diagnostic().fmt, FMT_ALLOC_CUMULATED_LIMIT);
    assert_eq!(
        cum.to_string(),
        "Alloc: Cumulated memory allocation of 60 + 50 bytes is beyond the 100 cumulated byte limit defined in open options"
    );

    let max_sz = TiffError::MaxFileSizeExceeded {
        module: "TIFFWriteDirectory",
    };
    assert_eq!(max_sz.to_diagnostic().fmt, FMT_MAX_FILE_SIZE_EXCEEDED);
    assert_eq!(
        max_sz.to_string(),
        "TIFFWriteDirectory: Maximum TIFF file size exceeded"
    );

    let unk = TiffError::UnknownTag {
        module: "TIFFReadDirectory",
        tag: 65000,
    };
    let unk_diag = unk.to_diagnostic();
    assert!(unk_diag.is_warning);
    assert_eq!(unk_diag.fmt, FMT_UNKNOWN_FIELD);
    assert_eq!(
        unk.to_string(),
        "TIFFReadDirectory: Unknown field with tag 65000 (0xfde8) encountered"
    );

    let ifd = TiffError::InvalidIfd("bad count".into());
    assert_eq!(ifd.to_string(), "TIFFReadDirectory: bad count");

    let loop_err = TiffError::IfdLoop {
        dir_index: 2,
        offset: 512,
    };
    assert_eq!(
        loop_err.to_string(),
        "TIFFReadDirectory: TIFF directory 2 has IFD looping at offset 0x200 (512)"
    );

    let miss = TiffError::MissingTag(256);
    assert_eq!(
        miss.to_string(),
        "TIFFReadDirectory: TIFF directory is missing required tag 256 (0x100)"
    );

    let bad_val = TiffError::InvalidTagValue {
        tag: 258,
        message: "zero bps".into(),
    };
    assert_eq!(
        bad_val.to_string(),
        "TIFFSetField: Invalid value for tag 258: zero bps"
    );

    let unsup = TiffError::Unsupported("12-bit jpeg".into());
    assert_eq!(unsup.to_string(), "libtiff: 12-bit jpeg");

    let codec = TiffError::Codec {
        scheme: 5,
        message: "bad code".into(),
    };
    assert_eq!(codec.to_string(), "TIFFCodec: Codec 5 error: bad code");

    let bomb = TiffError::CompressionBomb {
        decoded: 1_000_000,
        limit: 1024,
    };
    assert_eq!(
        bomb.to_string(),
        "TIFFCodec: Decompressed size 1000000 exceeds limit 1024"
    );

    let custom = TiffError::Diagnostic(Diagnostic::error(
        "Mod",
        "Custom %s",
        vec![DiagArg::Str("msg".into())],
    ));
    assert_eq!(custom.to_string(), "Mod: Custom msg");
    assert_eq!(custom.clone(), custom);
}

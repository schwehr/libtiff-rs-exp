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
        vec![DiagArg::U32(34735), DiagArg::U32(34735)],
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

    let dyn_mod = Diagnostic::error(
        String::from("/tmp/example.tif"),
        FMT_INTEGER_OVERFLOW_IN,
        vec![DiagArg::Str("read".into())],
    );
    assert_eq!(dyn_mod.to_string(), "/tmp/example.tif: Integer overflow in read");

    let no_mod = Diagnostic::error("", FMT_MAX_FILE_SIZE_EXCEEDED, vec![]);
    assert!(!no_mod.is_warning);
    assert_eq!(no_mod.to_string(), "Maximum TIFF file size exceeded");
    assert_eq!(no_mod.clone(), no_mod);
    assert!(!format!("{no_mod:?}").is_empty());
}

#[test]
fn test_format_printf_specifiers_and_edge_cases() {
    // Literal %, zero-padded / space-padded / left-aligned / signed / precision specifiers.
    let s = format_printf(
        "100%% %04d %+d % d %-5d %5u %05lu %#06x %#X %#o %c %.3s %.2f %.1e %g %s %s",
        &[
            DiagArg::I32(7),
            DiagArg::I64(9),
            DiagArg::I32(4),
            DiagArg::I32(-3),
            DiagArg::U32(12),
            DiagArg::U64(42),
            DiagArg::U32(0x1f),
            DiagArg::U32(0x2a),
            DiagArg::U32(9),
            DiagArg::I32(b'Z' as i32),
            DiagArg::Str("abcdef".to_owned()),
            DiagArg::F64(12.345),
            DiagArg::F64(150.0),
            DiagArg::I64(5),
            DiagArg::U32(11),
            DiagArg::I64(-3),
        ],
    );
    assert_eq!(
        s,
        "100% 0007 +9  4 -3       12 00042 0x001f 0X2A 011 Z abc 12.35 1.5e2 5 11 -3"
    );

    // %u and %x on negative I32 match C unsigned 32-bit vs %lu/%lx 64-bit extension.
    assert_eq!(
        format_printf("%u %x %lu %lx", &[
            DiagArg::I32(-1),
            DiagArg::I32(-1),
            DiagArg::I32(-1),
            DiagArg::I32(-1),
        ]),
        format!("4294967295 ffffffff {} ffffffffffffffff", u64::MAX)
    );

    // Length modifiers %h / %z and empty precision %.f, plus UTF-8 char truncation in %.Ns.
    assert_eq!(
        format_printf("%hd %zu %.f %.3s", &[
            DiagArg::I32(5),
            DiagArg::U64(99),
            DiagArg::F64(1.9),
            DiagArg::Str("aéb".to_owned()),
        ]),
        "5 99 2 aéb".replace("aéb", "aé")
    );

    // Cross-type coercions and fallbacks when arg type mismatches specifier.
    let cross = format_printf(
        "%d %d %u %o %x %f %f %f %f",
        &[
            DiagArg::U64(u64::MAX),
            DiagArg::Str("bad_int".to_owned()),
            DiagArg::F64(1.5),
            DiagArg::F64(2.5),
            DiagArg::Str("bad_hex".to_owned()),
            DiagArg::I32(-2),
            DiagArg::U32(3),
            DiagArg::U64(4),
            DiagArg::Str("bad_flt".to_owned()),
        ],
    );
    assert_eq!(
        cross,
        format!("{} bad_int 1.5 2.5 bad_hex -2.000000 3.000000 4.000000 bad_flt", u64::MAX)
    );
    assert_eq!(DiagArg::F64(2.5).as_i64(), None);
    assert_eq!(DiagArg::Str("x".into()).as_u64_for_printf(false), None);
    assert_eq!(DiagArg::I64(-1).as_u64_for_printf(false), Some(u64::MAX));
    assert_eq!(DiagArg::U32(8).as_f64(), Some(8.0));

    // Malformed / incomplete / missing-arg format strings must not panic.
    assert_eq!(format_printf("", &[]), "");
    assert_eq!(format_printf("tail%", &[]), "tail%");
    assert_eq!(format_printf("tail%04l", &[]), "tail%04l");
    assert_eq!(format_printf("val=%d", &[]), "val=%d");
    assert_eq!(
        format_printf("unknown=%q", &[DiagArg::I32(1)]),
        "unknown=%q"
    );

    // Regression: multi-byte UTF-8 after '%' or flags/width must never panic.
    assert_eq!(format_printf("%é", &[]), "%é");
    assert_eq!(format_printf("%é", &[DiagArg::I32(1)]), "%é");
    assert_eq!(format_printf("%04🎉", &[DiagArg::I32(1)]), "%04🎉");
    assert_eq!(format_printf("x%#l€y", &[DiagArg::I32(1)]), "x%#l€y");

    // Security regression: huge width / precision must be capped at MAX_PRINTF_WIDTH (no OOM).
    let huge_d = format_printf("%010000000000d", &[DiagArg::I32(7)]);
    assert_eq!(huge_d.len(), MAX_PRINTF_WIDTH);
    assert!(huge_d.ends_with("0007"));
    let huge_x = format_printf("%#010000000000x", &[DiagArg::U32(0x2a)]);
    assert_eq!(huge_x.len(), MAX_PRINTF_WIDTH);
    assert!(huge_x.starts_with("0x00"));
    let huge_f = format_printf("%.10000000000f", &[DiagArg::F64(1.5)]);
    assert_eq!(huge_f.len(), MAX_PRINTF_WIDTH + 2);
}

#[test]
fn test_tiff_error_variants_and_diagnostics() {
    let io_err: TiffError = io::Error::new(io::ErrorKind::UnexpectedEof, "short read").into();
    assert_eq!(io_err.to_diagnostic().fmt, "%s");
    assert_eq!(io_err.to_string(), "TIFFRead: short read");
    assert!(matches!(
        io_err,
        TiffError::Io {
            kind: io::ErrorKind::UnexpectedEof,
            ..
        }
    ));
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

    let single = TiffError::single_alloc_limit("_TIFFmallocExt", 200, 100);
    assert_eq!(single.to_diagnostic().fmt, FMT_ALLOC_SINGLE_LIMIT);
    assert_eq!(
        single.to_string(),
        "_TIFFmallocExt: Memory allocation of 200 bytes is beyond the 100 byte limit defined in open options"
    );

    let cum = TiffError::cumulated_alloc_limit("_TIFFmallocExt", 1544, 11000, 3000);
    assert_eq!(cum.to_diagnostic().fmt, FMT_ALLOC_CUMULATED_LIMIT);
    assert_eq!(
        cum.to_string(),
        "_TIFFmallocExt: Cumulated memory allocation of 1544 + 11000 bytes is beyond the 3000 cumulated byte limit defined in open options"
    );

    let max_sz = TiffError::MaxFileSizeExceeded {
        module: "TIFFWriteDirectory".into(),
    };
    assert_eq!(max_sz.to_diagnostic().fmt, FMT_MAX_FILE_SIZE_EXCEEDED);
    assert_eq!(
        max_sz.to_string(),
        "TIFFWriteDirectory: Maximum TIFF file size exceeded"
    );

    let unk = TiffError::UnknownTag {
        module: "TIFFReadDirectory".into(),
        tag: u32::MAX,
    };
    let unk_diag = unk.to_diagnostic();
    assert!(unk_diag.is_warning);
    assert_eq!(unk_diag.fmt, FMT_UNKNOWN_FIELD);
    assert_eq!(
        unk.to_string(),
        "TIFFReadDirectory: Unknown field with tag 4294967295 (0xffffffff) encountered"
    );

    let ifd = TiffError::InvalidIfd("bad count".into());
    assert_eq!(ifd.to_string(), "TIFFReadDirectory: bad count");

    let loop_err = TiffError::IfdLoop {
        dir_index: 2,
        offset: 512,
    };
    let loop_diag = loop_err.to_diagnostic();
    assert!(loop_diag.is_warning);
    assert_eq!(loop_diag.fmt, FMT_IFD_LOOP);
    assert_eq!(
        loop_err.to_string(),
        "_TIFFCheckDirNumberAndOffset: TIFF directory 2 has IFD looping to directory 2 at offset 0x200 (512)"
    );

    let miss = TiffError::MissingTag {
        tag: 256,
        name: "ImageWidth".into(),
    };
    assert_eq!(miss.to_diagnostic().fmt, FMT_MISSING_TAG);
    assert_eq!(
        miss.to_string(),
        "TIFFReadDirectory: TIFF directory is missing required \"ImageWidth\" field"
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
    assert_eq!(unsup.to_string(), "TIFFClientOpen: 12-bit jpeg");

    let codec = TiffError::Codec {
        scheme: 5,
        message: "bad code".into(),
    };
    assert_eq!(
        codec.to_string(),
        "TIFFReadEncodedStrip: Codec 5 error: bad code"
    );

    let bomb = TiffError::CompressionBomb {
        decoded: 1_000_000,
        limit: 1024,
    };
    assert_eq!(
        bomb.to_string(),
        "TIFFReadEncodedStrip: Decompressed size 1000000 exceeds limit 1024"
    );

    let custom = TiffError::Diagnostic(Diagnostic::warning(
        "Mod",
        "Custom %s",
        vec![DiagArg::Str("msg".into())],
    ));
    assert!(custom.to_diagnostic().is_warning);
    assert_eq!(custom.to_string(), "Mod: Custom msg");
    assert_eq!(custom.clone(), custom);
}

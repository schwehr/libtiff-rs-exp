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
use crate::stream::VecDiagnosticHandler;
use tiff_core::alloc::OpenOptions;
use tiff_core::error::DiagArg;

fn unlimited_tracker() -> AllocTracker {
    AllocTracker::new(&OpenOptions::new())
}

#[test]
fn test_all_16_variants_metadata_and_roundtrip() {
    let cases = [
        (TagValue::Byte(vec![1, 2, 255]), TiffDataType::Byte, 3usize, 3usize),
        (TagValue::Ascii(b"hello\0".to_vec()), TiffDataType::Ascii, 6, 6),
        (TagValue::Short(vec![0x1234, 0xabcd]), TiffDataType::Short, 2, 4),
        (TagValue::Long(vec![0x1234_5678]), TiffDataType::Long, 1, 4),
        (
            TagValue::Rational(vec![(300, 1), (72, 1)]),
            TiffDataType::Rational,
            2,
            16,
        ),
        (TagValue::SByte(vec![-128, 0, 127]), TiffDataType::Sbyte, 3, 3),
        (
            TagValue::Undefined(vec![0xde, 0xad, 0xbe, 0xef]),
            TiffDataType::Undefined,
            4,
            4,
        ),
        (TagValue::SShort(vec![-32768, 32767]), TiffDataType::Sshort, 2, 4),
        (TagValue::SLong(vec![-100_000, 100_000]), TiffDataType::Slong, 2, 8),
        (
            TagValue::SRational(vec![(-3, 2), (5, 4)]),
            TiffDataType::Srational,
            2,
            16,
        ),
        (TagValue::Float(vec![1.5, -2.25]), TiffDataType::Float, 2, 8),
        (
            TagValue::Double(vec![std::f64::consts::PI, -0.5]),
            TiffDataType::Double,
            2,
            16,
        ),
        (TagValue::Ifd(vec![8, 1024]), TiffDataType::Ifd, 2, 8),
        (
            TagValue::Long8(vec![1, 0x0102_0304_0506_0708]),
            TiffDataType::Long8,
            2,
            16,
        ),
        (
            TagValue::SLong8(vec![i64::MIN, i64::MAX]),
            TiffDataType::Slong8,
            2,
            16,
        ),
        (
            TagValue::Ifd8(vec![16, 0x0000_0002_0000_0000]),
            TiffDataType::Ifd8,
            2,
            16,
        ),
    ];

    let mut tracker = unlimited_tracker();
    for (val, dt, len, byte_len) in cases {
        assert_eq!(val.data_type(), dt);
        assert_eq!(val.len(), len);
        assert!(!val.is_empty());
        assert_eq!(val.encoded_byte_len(), Some(byte_len));

        for is_be in [false, true] {
            let encoded = val.encode_bytes(is_be, &mut tracker).expect("encode");
            assert_eq!(encoded.len(), byte_len);
            let decoded =
                TagValue::decode_bytes(dt, &encoded, is_be, &mut tracker).expect("decode");
            assert_eq!(decoded, val);
        }
    }

    let empty = TagValue::Long8(Vec::new());
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.encoded_byte_len(), Some(0));
    let empty_enc = empty.encode_bytes(false, &mut tracker).expect("empty encode");
    assert!(empty_enc.is_empty());
    assert_eq!(
        TagValue::decode_bytes(TiffDataType::Long8, &[], true, &mut tracker).expect("empty dec"),
        empty
    );
}

#[test]
fn test_endian_wire_bytes_explicit() {
    let mut tracker = unlimited_tracker();
    let val = TagValue::Rational(vec![(0x0102_0304, 0x0506_0708)]);
    let le = val.encode_bytes(false, &mut tracker).unwrap();
    assert_eq!(le, [4, 3, 2, 1, 8, 7, 6, 5]);
    let be = val.encode_bytes(true, &mut tracker).unwrap();
    assert_eq!(be, [1, 2, 3, 4, 5, 6, 7, 8]);

    let s = TagValue::Short(vec![0x1234]);
    assert_eq!(s.encode_bytes(false, &mut tracker).unwrap(), [0x34, 0x12]);
    assert_eq!(s.encode_bytes(true, &mut tracker).unwrap(), [0x12, 0x34]);

    let u8_le = TagValue::Long8(vec![0x0102_0304_0506_0708])
        .encode_bytes(false, &mut tracker)
        .unwrap();
    assert_eq!(u8_le, [8, 7, 6, 5, 4, 3, 2, 1]);
}

#[test]
fn test_ascii_helpers_and_normalization() {
    let single = TagValue::from_str("GeoTIFF");
    assert_eq!(single, TagValue::Ascii(b"GeoTIFF\0".to_vec()));
    assert_eq!(single.as_str(), Some("GeoTIFF"));
    assert_eq!(single.as_str_list(), Some(vec!["GeoTIFF"]));

    let already_nul = TagValue::from_str("already\0");
    assert_eq!(already_nul, TagValue::Ascii(b"already\0".to_vec()));
    assert_eq!(already_nul.as_str(), Some("already"));

    let empty_str = TagValue::from_str("");
    assert_eq!(empty_str, TagValue::Ascii(vec![0]));
    assert_eq!(empty_str.as_str(), Some(""));
    assert_eq!(empty_str.as_str_list(), Some(vec![""]));

    let multi = TagValue::from_str_list(vec!["Cyan", "Magenta", "", "Yellow"]);
    assert_eq!(
        multi,
        TagValue::Ascii(b"Cyan\0Magenta\0\0Yellow\0".to_vec())
    );
    assert_eq!(multi.as_str(), Some("Cyan"));
    assert_eq!(
        multi.as_str_list(),
        Some(vec!["Cyan", "Magenta", "", "Yellow"])
    );

    let empty_list = TagValue::from_str_list(Vec::<&str>::new());
    assert!(empty_list.is_empty());
    assert_eq!(empty_list.as_str(), Some(""));
    assert_eq!(empty_list.as_str_list(), Some(Vec::new()));

    // Non-ASCII variants return None
    assert_eq!(TagValue::Byte(b"abc\0".to_vec()).as_str(), None);
    assert_eq!(TagValue::Byte(b"abc\0".to_vec()).as_str_list(), None);

    // Invalid UTF-8 returns None
    let bad_utf8 = TagValue::Ascii(vec![0xff, 0xfe, 0x00]);
    assert_eq!(bad_utf8.as_str(), None);
    assert_eq!(bad_utf8.as_str_list(), None);

    // decode_bytes normalizes non-empty unterminated ASCII
    let mut tracker = unlimited_tracker();
    let decoded = TagValue::decode_bytes(TiffDataType::Ascii, b"GDAL", false, &mut tracker)
        .expect("normalize ascii");
    assert_eq!(decoded, TagValue::Ascii(b"GDAL\0".to_vec()));

    let decoded_multi =
        TagValue::decode_bytes(TiffDataType::Ascii, b"a\0b", false, &mut tracker)
            .expect("normalize multi");
    assert_eq!(decoded_multi, TagValue::Ascii(b"a\0b\0".to_vec()));

    let decoded_empty =
        TagValue::decode_bytes(TiffDataType::Ascii, b"", false, &mut tracker).expect("empty ascii");
    assert_eq!(decoded_empty, TagValue::Ascii(Vec::new()));
}

#[test]
fn test_scalar_and_slice_extractors() {
    assert_eq!(TagValue::Byte(vec![42]).as_u16(), Some(42));
    assert_eq!(TagValue::Byte(vec![42]).as_u32(), Some(42));
    assert_eq!(TagValue::Byte(vec![42]).as_u64(), Some(42));
    assert_eq!(TagValue::Byte(vec![42]).as_i32(), Some(42));
    assert_eq!(TagValue::Byte(vec![42]).as_i64(), Some(42));
    assert_eq!(TagValue::Byte(vec![42]).as_f32(), Some(42.0));
    assert_eq!(TagValue::Byte(vec![42]).as_f64(), Some(42.0));

    assert_eq!(TagValue::SByte(vec![-5]).as_u16(), None);
    assert_eq!(TagValue::SByte(vec![-5]).as_i32(), Some(-5));
    assert_eq!(TagValue::SByte(vec![-5]).as_i64(), Some(-5));

    assert_eq!(TagValue::Short(vec![65535]).as_u16(), Some(65535));
    assert_eq!(TagValue::SShort(vec![-10]).as_i32(), Some(-10));
    assert_eq!(TagValue::Long(vec![70_000]).as_u16(), None);
    assert_eq!(TagValue::Long(vec![70_000]).as_u32(), Some(70_000));
    assert_eq!(TagValue::Ifd(vec![128]).as_u32(), Some(128));
    assert_eq!(TagValue::Ifd(vec![128]).as_f64(), None);

    assert_eq!(TagValue::SLong(vec![-1]).as_u32(), None);
    assert_eq!(TagValue::SLong(vec![-1]).as_i32(), Some(-1));

    assert_eq!(TagValue::Long8(vec![u64::MAX]).as_u64(), Some(u64::MAX));
    assert_eq!(TagValue::Long8(vec![u64::MAX]).as_u32(), None);
    assert_eq!(TagValue::Long8(vec![u64::MAX]).as_i64(), None);
    assert_eq!(TagValue::Ifd8(vec![4096]).as_u64(), Some(4096));
    assert_eq!(TagValue::Ifd8(vec![4096]).as_f64(), None);
    assert_eq!(TagValue::SLong8(vec![i64::MIN]).as_i64(), Some(i64::MIN));
    assert_eq!(TagValue::SLong8(vec![i64::MIN]).as_u64(), None);

    // Multi-element values return None for scalar extractors
    assert_eq!(TagValue::Short(vec![1, 2]).as_u16(), None);
    assert_eq!(TagValue::Float(vec![1.0, 2.0]).as_f32(), None);
    assert_eq!(TagValue::Double(vec![1.0, 2.0]).as_f64(), None);

    // Non-numeric types
    assert_eq!(TagValue::from_str("123").as_u32(), None);
    assert_eq!(TagValue::from_str("123").as_f64(), None);
    assert_eq!(TagValue::Undefined(vec![1]).as_u32(), None);
    assert_eq!(TagValue::Undefined(vec![1]).as_f64(), None);

    // Floats and Rationals (including zero denominator)
    assert_eq!(TagValue::Float(vec![1.25]).as_f32(), Some(1.25));
    assert_eq!(TagValue::Float(vec![1.25]).as_f64(), Some(1.25));
    assert_eq!(TagValue::Double(vec![2.5]).as_f32(), Some(2.5));
    assert_eq!(TagValue::Double(vec![2.5]).as_f64(), Some(2.5));
    assert_eq!(TagValue::Rational(vec![(3, 4)]).as_f64(), Some(0.75));
    assert_eq!(TagValue::Rational(vec![(3, 4)]).as_f32(), Some(0.75));
    assert_eq!(TagValue::Rational(vec![(3, 0)]).as_f64(), None);
    assert_eq!(TagValue::SRational(vec![(-3, 4)]).as_f64(), Some(-0.75));
    assert_eq!(TagValue::SRational(vec![(-3, 0)]).as_f64(), None);

    // Slice extractors
    assert_eq!(
        TagValue::Short(vec![1, 2]).as_u16_slice(),
        Some(&[1u16, 2][..])
    );
    assert_eq!(TagValue::Long(vec![1, 2]).as_u16_slice(), None);

    assert_eq!(
        TagValue::Long(vec![10, 20]).as_u32_slice(),
        Some(&[10u32, 20][..])
    );
    assert_eq!(
        TagValue::Ifd(vec![8, 16]).as_u32_slice(),
        Some(&[8u32, 16][..])
    );
    assert_eq!(TagValue::Short(vec![1]).as_u32_slice(), None);

    assert_eq!(
        TagValue::Long8(vec![100, 200]).as_u64_slice(),
        Some(&[100u64, 200][..])
    );
    assert_eq!(
        TagValue::Ifd8(vec![32, 64]).as_u64_slice(),
        Some(&[32u64, 64][..])
    );
    assert_eq!(TagValue::Long(vec![1]).as_u64_slice(), None);

    assert_eq!(
        TagValue::Float(vec![1.0, 2.0]).as_f32_slice(),
        Some(&[1.0f32, 2.0][..])
    );
    assert_eq!(TagValue::Double(vec![1.0]).as_f32_slice(), None);

    assert_eq!(
        TagValue::Double(vec![1.0, 2.0]).as_f64_slice(),
        Some(&[1.0f64, 2.0][..])
    );
    assert_eq!(TagValue::Float(vec![1.0]).as_f64_slice(), None);

    assert_eq!(
        TagValue::Byte(vec![1, 2]).as_bytes(),
        Some(&[1u8, 2][..])
    );
    assert_eq!(
        TagValue::Ascii(b"hi\0".to_vec()).as_bytes(),
        Some(&b"hi\0"[..])
    );
    assert_eq!(
        TagValue::Undefined(vec![9, 8]).as_bytes(),
        Some(&[9u8, 8][..])
    );
    assert_eq!(TagValue::SByte(vec![1]).as_bytes(), None);
}

#[test]
fn test_decode_encode_validation_and_alloc_limits() {
    let mut tracker = unlimited_tracker();

    // Reject TIFF_NOTYPE
    let err = TagValue::decode_bytes(TiffDataType::Notype, &[1, 2], false, &mut tracker)
        .expect_err("notype rejected");
    assert!(matches!(err, TiffError::InvalidTagValue { .. }));

    // Reject misaligned byte counts
    for (dt, bad_len) in [
        (TiffDataType::Short, 3),
        (TiffDataType::Long, 5),
        (TiffDataType::Double, 12),
    ] {
        let raw = vec![0u8; bad_len];
        let err = TagValue::decode_bytes(dt, &raw, false, &mut tracker).expect_err("misaligned");
        assert!(matches!(err, TiffError::InvalidTagValue { .. }));
    }

    // Single allocation limit enforced on decode & encode
    let mut limited = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(8));
    assert!(matches!(
        TagValue::decode_bytes(TiffDataType::Long, &[0u8; 12], false, &mut limited),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: false,
            ..
        })
    ));
    // ASCII +1 NUL normalization triggers single limit cleanly
    assert!(matches!(
        TagValue::decode_bytes(TiffDataType::Ascii, b"12345678", false, &mut limited),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: false,
            ..
        })
    ));
    // All 16 data types respect AllocTracker single limits cleanly
    for dt in [
        TiffDataType::Byte,
        TiffDataType::Ascii,
        TiffDataType::Short,
        TiffDataType::Long,
        TiffDataType::Rational,
        TiffDataType::Sbyte,
        TiffDataType::Undefined,
        TiffDataType::Sshort,
        TiffDataType::Slong,
        TiffDataType::Srational,
        TiffDataType::Float,
        TiffDataType::Double,
        TiffDataType::Ifd,
        TiffDataType::Long8,
        TiffDataType::Slong8,
        TiffDataType::Ifd8,
    ] {
        assert!(matches!(
            TagValue::decode_bytes(dt, &[0u8; 16], false, &mut limited),
            Err(TiffError::AllocationLimitExceeded {
                cumulated: false,
                ..
            })
        ));
    }

    let too_big = TagValue::Long(vec![1, 2, 3]);
    assert!(matches!(
        too_big.encode_bytes(false, &mut limited),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: false,
            ..
        })
    ));

    // Cumulated limit across decode + encode
    let mut cum = AllocTracker::new(&OpenOptions::new().with_max_cumulated_mem_alloc(12));
    let val = TagValue::decode_bytes(TiffDataType::Long, &[1, 0, 0, 0, 2, 0, 0, 0], false, &mut cum)
        .expect("8 bytes ok");
    assert_eq!(cum.current_cumulated(), 8);
    assert!(matches!(
        val.encode_bytes(false, &mut cum),
        Err(TiffError::AllocationLimitExceeded {
            cumulated: true,
            ..
        })
    ));
}

#[test]
fn test_decode_bytes_with_diag_ascii_nul_warnings() {
    let mut tracker = unlimited_tracker();
    let diag = VecDiagnosticHandler::new();

    // Empty and valid single-NUL ASCII emit zero warnings.
    let v_empty = TagValue::decode_bytes_with_diag(
        TiffDataType::Ascii,
        b"",
        false,
        &mut tracker,
        "ImageDescription",
        false,
        Some(&diag),
    )
    .unwrap();
    assert_eq!(v_empty, TagValue::Ascii(Vec::new()));

    let v_ok = TagValue::decode_bytes_with_diag(
        TiffDataType::Ascii,
        b"ok\0",
        false,
        &mut tracker,
        "ImageDescription",
        false,
        Some(&diag),
    )
    .unwrap();
    assert_eq!(v_ok, TagValue::Ascii(b"ok\0".to_vec()));

    let v_just_nul = TagValue::decode_bytes_with_diag(
        TiffDataType::Ascii,
        b"\0",
        false,
        &mut tracker,
        "ImageDescription",
        false,
        Some(&diag),
    )
    .unwrap();
    assert_eq!(v_just_nul, TagValue::Ascii(b"\0".to_vec()));
    assert!(diag.is_empty());

    // Non-empty lacking trailing NUL emits no-NUL warning and appends trailing NUL.
    let v_no_nul = TagValue::decode_bytes_with_diag(
        TiffDataType::Ascii,
        b"GDAL",
        false,
        &mut tracker,
        "ImageDescription",
        false,
        Some(&diag),
    )
    .unwrap();
    assert_eq!(v_no_nul, TagValue::Ascii(b"GDAL\0".to_vec()));
    let w1 = diag.take_all();
    assert_eq!(w1.len(), 1);
    assert!(w1[0].is_warning);
    assert_eq!(w1[0].module, "TIFFReadDirectory");
    assert_eq!(
        w1[0].fmt,
        "ASCII value for tag \"%s\" does not end in null byte. Forcing it to be null"
    );
    assert_eq!(w1[0].args, vec![DiagArg::Str("ImageDescription".to_owned())]);

    // Single-string tag with embedded NUL (and trailing NUL) emits embedded-NUL warning.
    let v_embedded = TagValue::decode_bytes_with_diag(
        TiffDataType::Ascii,
        b"a\0b\0",
        false,
        &mut tracker,
        "Make",
        false,
        Some(&diag),
    )
    .unwrap();
    assert_eq!(v_embedded, TagValue::Ascii(b"a\0b\0".to_vec()));
    assert_eq!(v_embedded.as_str(), Some("a"));
    let w2 = diag.take_all();
    assert_eq!(w2.len(), 1);
    assert!(w2[0].is_warning);
    assert_eq!(w2[0].module, "TIFFReadDirectory");
    assert_eq!(
        w2[0].fmt,
        "ASCII value for tag \"%s\" contains null byte in value; value incorrectly truncated during reading due to implementation limitations"
    );
    assert_eq!(w2[0].args, vec![DiagArg::Str("Make".to_owned())]);

    // Single-string tag with embedded NUL AND missing trailing NUL emits both warnings.
    let v_both = TagValue::decode_bytes_with_diag(
        TiffDataType::Ascii,
        b"a\0b",
        false,
        &mut tracker,
        "Artist",
        false,
        Some(&diag),
    )
    .unwrap();
    assert_eq!(v_both, TagValue::Ascii(b"a\0b\0".to_vec()));
    assert_eq!(diag.take_all().len(), 2);

    // Multi-string ASCII tag (C0Ascii / C16Ascii / C32Ascii) preserves internal NULs without warning.
    let v_multi_ok = TagValue::decode_bytes_with_diag(
        TiffDataType::Ascii,
        b"Cyan\0Magenta\0",
        false,
        &mut tracker,
        "InkNames",
        true,
        Some(&diag),
    )
    .unwrap();
    assert_eq!(
        v_multi_ok.as_str_list(),
        Some(vec!["Cyan", "Magenta"])
    );
    assert!(diag.is_empty());

    // Multi-string ASCII tag missing trailing NUL still emits only the trailing-NUL warning.
    let v_multi_no_nul = TagValue::decode_bytes_with_diag(
        TiffDataType::Ascii,
        b"Cyan\0Magenta",
        false,
        &mut tracker,
        "InkNames",
        true,
        Some(&diag),
    )
    .unwrap();
    assert_eq!(
        v_multi_no_nul.as_str_list(),
        Some(vec!["Cyan", "Magenta"])
    );
    let w3 = diag.take_all();
    assert_eq!(w3.len(), 1);
    assert_eq!(
        w3[0].fmt,
        "ASCII value for tag \"%s\" does not end in null byte. Forcing it to be null"
    );
}

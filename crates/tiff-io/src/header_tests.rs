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
use crate::stream::MemoryIo;

#[test]
fn test_endian_properties() {
    assert_eq!(Endian::from_magic(TIFF_LITTLEENDIAN), Some(Endian::Little));
    assert_eq!(Endian::from_magic(TIFF_BIGENDIAN), Some(Endian::Big));
    assert_eq!(Endian::from_magic(0x1234), None);

    assert_eq!(Endian::Little.magic(), 0x4949);
    assert_eq!(Endian::Big.magic(), 0x4D4D);
    assert_eq!(Endian::Little.magic_bytes(), *b"II");
    assert_eq!(Endian::Big.magic_bytes(), *b"MM");

    assert!(Endian::Little.is_little_endian());
    assert!(!Endian::Little.is_big_endian());
    assert!(Endian::Big.is_big_endian());
    assert!(!Endian::Big.is_little_endian());

    assert!(!Endian::host().is_byte_swapped());
    let non_host = match Endian::host() {
        Endian::Little => Endian::Big,
        Endian::Big => Endian::Little,
    };
    assert!(non_host.is_byte_swapped());
}

#[test]
fn test_endian_numeric_roundtrips_and_errors() {
    for endian in [Endian::Little, Endian::Big] {
        let mut buf = [0_u8; 8];
        endian.write_u16(0x1234, &mut buf).unwrap();
        assert_eq!(endian.read_u16(&buf).unwrap(), 0x1234);
        endian.write_i16(-1234, &mut buf).unwrap();
        assert_eq!(endian.read_i16(&buf).unwrap(), -1234);

        endian.write_u32(0x1234_5678, &mut buf).unwrap();
        assert_eq!(endian.read_u32(&buf).unwrap(), 0x1234_5678);
        endian.write_i32(-0x0123_4567, &mut buf).unwrap();
        assert_eq!(endian.read_i32(&buf).unwrap(), -0x0123_4567);

        endian.write_u64(0x0123_4567_89AB_CDEF, &mut buf).unwrap();
        assert_eq!(endian.read_u64(&buf).unwrap(), 0x0123_4567_89AB_CDEF);
        endian.write_i64(-0x0123_4567_89AB_CDEF, &mut buf).unwrap();
        assert_eq!(endian.read_i64(&buf).unwrap(), -0x0123_4567_89AB_CDEF);

        endian.write_f32(3.5_f32, &mut buf).unwrap();
        assert_eq!(endian.read_f32(&buf).unwrap(), 3.5_f32);
        endian.write_f64(-123.75_f64, &mut buf).unwrap();
        assert_eq!(endian.read_f64(&buf).unwrap(), -123.75_f64);

        let u16s = [1_u16, 0x0203, 0xFFFF];
        let enc16 = endian.encode_u16_slice(&u16s).unwrap();
        let mut out16 = vec![0_u8; enc16.len()];
        endian.write_u16_slice(&u16s, &mut out16).unwrap();
        assert_eq!(out16, enc16);
        assert_eq!(endian.read_u16_slice(&enc16).unwrap(), u16s);

        let i16s = [-10_i16, 0, 32000];
        let enc_i16 = endian.encode_i16_slice(&i16s).unwrap();
        let mut out_i16 = vec![0_u8; enc_i16.len()];
        endian.write_i16_slice(&i16s, &mut out_i16).unwrap();
        assert_eq!(out_i16, enc_i16);
        assert_eq!(endian.read_i16_slice(&enc_i16).unwrap(), i16s);

        let u32s = [1_u32, 0xDEAD_BEEF];
        let enc32 = endian.encode_u32_slice(&u32s).unwrap();
        let mut out32 = vec![0_u8; enc32.len()];
        endian.write_u32_slice(&u32s, &mut out32).unwrap();
        assert_eq!(out32, enc32);
        assert_eq!(endian.read_u32_slice(&enc32).unwrap(), u32s);

        let i32s = [-5_i32, 123_456];
        let enc_i32 = endian.encode_i32_slice(&i32s).unwrap();
        let mut out_i32 = vec![0_u8; enc_i32.len()];
        endian.write_i32_slice(&i32s, &mut out_i32).unwrap();
        assert_eq!(out_i32, enc_i32);
        assert_eq!(endian.read_i32_slice(&enc_i32).unwrap(), i32s);

        let u64s = [0_u64, 0xCAFE_BABE_1234_5678];
        let enc64 = endian.encode_u64_slice(&u64s).unwrap();
        let mut out64 = vec![0_u8; enc64.len()];
        endian.write_u64_slice(&u64s, &mut out64).unwrap();
        assert_eq!(out64, enc64);
        assert_eq!(endian.read_u64_slice(&enc64).unwrap(), u64s);

        let i64s = [i64::MIN, i64::MAX];
        let enc_i64 = endian.encode_i64_slice(&i64s).unwrap();
        let mut out_i64 = vec![0_u8; enc_i64.len()];
        endian.write_i64_slice(&i64s, &mut out_i64).unwrap();
        assert_eq!(out_i64, enc_i64);
        assert_eq!(endian.read_i64_slice(&enc_i64).unwrap(), i64s);

        let f32s = [1.25_f32, -0.5_f32];
        let enc_f32 = endian.encode_f32_slice(&f32s).unwrap();
        let mut out_f32 = vec![0_u8; enc_f32.len()];
        endian.write_f32_slice(&f32s, &mut out_f32).unwrap();
        assert_eq!(out_f32, enc_f32);
        assert_eq!(endian.read_f32_slice(&enc_f32).unwrap(), f32s);

        let f64s = [std::f64::consts::PI, -0.0_f64];
        let enc_f64 = endian.encode_f64_slice(&f64s).unwrap();
        let mut out_f64 = vec![0_u8; enc_f64.len()];
        endian.write_f64_slice(&f64s, &mut out_f64).unwrap();
        assert_eq!(out_f64, enc_f64);
        assert_eq!(endian.read_f64_slice(&enc_f64).unwrap(), f64s);
    }

    // Specific byte-layout verification.
    assert_eq!(Endian::Little.encode_u16(0x1234), [0x34, 0x12]);
    assert_eq!(Endian::Big.encode_u16(0x1234), [0x12, 0x34]);

    // Error paths: short buffers, misaligned slices, mismatched output slices.
    assert!(Endian::Little.read_u16(&[1]).is_err());
    assert!(Endian::Little.read_u64(&[1; 7]).is_err());
    let mut small = [0_u8; 1];
    assert!(Endian::Little.write_u16(1, &mut small).is_err());
    assert!(Endian::Little.write_u64(1, &mut small).is_err());
    assert!(Endian::Little.read_u16_slice(&[1, 2, 3]).is_err());
    assert!(Endian::Little.read_u32_slice(&[1, 2, 3]).is_err());
    assert!(Endian::Little.read_u64_slice(&[1, 2, 3]).is_err());
    assert!(Endian::Little.write_u16_slice(&[1, 2], &mut [0_u8; 2]).is_err());
    assert!(Endian::Little.write_u64_slice(&[1], &mut [0_u8; 4]).is_err());
    assert!(matches!(
        reserve_byte_vec(usize::MAX),
        Err(TiffError::OutOfMemory { .. })
    ));
}

#[test]
fn test_tiff_header_classic_and_bigtiff_roundtrip() {
    for endian in [Endian::Little, Endian::Big] {
        let classic = TiffHeader::classic(endian, 8);
        assert!(!classic.is_big_tiff());
        assert!(!classic.is_mdi());
        assert_eq!(classic.header_byte_size(), 8);
        assert_eq!(classic.format.code(), 42);

        let mut mem = MemoryIo::new("classic");
        classic.write_to(&mut mem).unwrap();
        assert_eq!(mem.size().unwrap(), 8);
        assert_eq!(TiffHeader::read_from(&mut mem).unwrap(), classic);

        let big = TiffHeader::big_tiff(endian, 0x0001_0000_0000_0010);
        assert!(big.is_big_tiff());
        assert!(!big.is_mdi());
        assert_eq!(big.header_byte_size(), 16);
        assert_eq!(big.format.code(), 43);

        let mut mem_big = MemoryIo::new("big");
        big.write_to(&mut mem_big).unwrap();
        assert_eq!(mem_big.size().unwrap(), 16);
        assert_eq!(TiffHeader::read_from(&mut mem_big).unwrap(), big);
    }

    // Verified MDI magic bytes ('E','P' + version 42 LE -> MdiLittle).
    let mdi = TiffHeader {
        endian: Endian::Little,
        format: TiffFormat::MdiLittle,
        offset_byte_size: 4,
        first_dir_offset: 16,
    };
    assert!(mdi.is_mdi());
    assert_eq!(mdi.format.code(), MDI_LITTLEENDIAN);
    let mut mem_mdi = MemoryIo::new("mdi");
    mdi.write_to(&mut mem_mdi).unwrap();
    assert_eq!(&mem_mdi.as_slice()[0..2], &[0x45, 0x50]);
    assert_eq!(TiffHeader::read_from(&mut mem_mdi).unwrap(), mdi);

    // MdiBig write_to / code coverage.
    let mdi_big = TiffHeader {
        endian: Endian::Big,
        format: TiffFormat::MdiBig,
        offset_byte_size: 8,
        first_dir_offset: 32,
    };
    assert!(mdi_big.is_mdi());
    assert_eq!(mdi_big.format.code(), MDI_BIGENDIAN);
    let mut mem_mdi_big = MemoryIo::new("mdi_big");
    mdi_big.write_to(&mut mem_mdi_big).unwrap();
    assert_eq!(&mem_mdi_big.as_slice()[0..2], &[0x45, 0x50]);
}

#[test]
fn test_tiff_header_validation_and_error_cases() {
    // Truncated header (< 8 bytes) and truncated BigTIFF header (8..16 bytes).
    let mut empty = MemoryIo::read_only(vec![b'I', b'I', 42, 0], "short");
    assert_eq!(
        TiffHeader::read_from(&mut empty).unwrap_err(),
        TiffError::InvalidHeader("Cannot read TIFF header".into())
    );

    let mut short_big = MemoryIo::read_only(vec![b'I', b'I', 43, 0, 8, 0, 0, 0], "short_big");
    assert_eq!(
        TiffHeader::read_from(&mut short_big).unwrap_err(),
        TiffError::InvalidHeader("Cannot read TIFF header".into())
    );

    // Non-EOF IO error propagation from read_from.
    struct ErrIo;
    impl TiffIo for ErrIo {
        fn read_at(&mut self, _: u64, _: &mut [u8]) -> TiffResult<usize> {
            Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: "denied".into(),
            })
        }
        fn write_at(&mut self, _: u64, _: &[u8]) -> TiffResult<usize> {
            Ok(0)
        }
        fn size(&mut self) -> TiffResult<u64> {
            Ok(0)
        }
        fn flush(&mut self) -> TiffResult<()> {
            Ok(())
        }
    }
    assert!(matches!(
        TiffHeader::read_from(&mut ErrIo),
        Err(TiffError::Io {
            kind: io::ErrorKind::PermissionDenied,
            ..
        })
    ));

    // Bad magic and bad version.
    let mut bad_magic = MemoryIo::read_only(vec![0x50, 0x45, 42, 0, 8, 0, 0, 0], "pe");
    assert!(matches!(
        TiffHeader::read_from(&mut bad_magic),
        Err(TiffError::InvalidHeader(_))
    ));

    let mut bad_ver = MemoryIo::read_only(vec![b'I', b'I', 99, 0, 8, 0, 0, 0], "ver99");
    assert!(matches!(
        TiffHeader::read_from(&mut bad_ver),
        Err(TiffError::InvalidHeader(_))
    ));

    // BigTIFF bad offset_byte_size and non-zero reserved field.
    let mut bad_off_sz = MemoryIo::read_only(
        vec![b'I', b'I', 43, 0, 16, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0],
        "off16",
    );
    assert_eq!(
        TiffHeader::read_from(&mut bad_off_sz).unwrap_err(),
        TiffError::InvalidHeader("Not a TIFF file, bad BigTIFF offsetsize 16 (0x10)".into())
    );

    let mut bad_res = MemoryIo::read_only(
        vec![b'I', b'I', 43, 0, 8, 0, 1, 0, 16, 0, 0, 0, 0, 0, 0, 0],
        "res1",
    );
    assert_eq!(
        TiffHeader::read_from(&mut bad_res).unwrap_err(),
        TiffError::InvalidHeader("Not a TIFF file, bad BigTIFF unused 1 (0x1)".into())
    );

    // Header write_to validation errors.
    let mut mem = MemoryIo::new("w");
    let bad_classic_sz = TiffHeader {
        endian: Endian::Little,
        format: TiffFormat::Classic,
        offset_byte_size: 8,
        first_dir_offset: 8,
    };
    assert!(matches!(
        bad_classic_sz.write_to(&mut mem),
        Err(TiffError::InvalidHeader(_))
    ));

    let bad_big_sz = TiffHeader {
        endian: Endian::Little,
        format: TiffFormat::BigTiff,
        offset_byte_size: 4,
        first_dir_offset: 8,
    };
    assert!(matches!(
        bad_big_sz.write_to(&mut mem),
        Err(TiffError::InvalidHeader(_))
    ));

    let bad_mdi_sz = TiffHeader {
        endian: Endian::Little,
        format: TiffFormat::MdiLittle,
        offset_byte_size: 2,
        first_dir_offset: 8,
    };
    assert!(matches!(
        bad_mdi_sz.write_to(&mut mem),
        Err(TiffError::InvalidHeader(_))
    ));

    let classic_overflow = TiffHeader {
        endian: Endian::Little,
        format: TiffFormat::Classic,
        offset_byte_size: 4,
        first_dir_offset: (u32::MAX as u64) + 1,
    };
    assert!(matches!(
        classic_overflow.write_to(&mut mem),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
}

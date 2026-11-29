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
use tiff_core::tags::{
    COMPRESSION_JBIG, COMPRESSION_JPEG, COMPRESSION_LZW, PHOTOMETRIC_YCBCR, TIFFTAG_JPEGQUALITY,
};

#[test]
fn test_codec_field_val_accessors() {
    let v16 = CodecFieldVal::U16(8);
    assert_eq!(v16.as_u16(), Some(8));
    assert_eq!(v16.as_u32(), None);
    assert_eq!(v16.as_ascii(), None);
    assert_eq!(v16.as_str(), None);
    assert_eq!(v16.as_u32_slice(), None);
    assert_eq!(v16.as_f32_slice(), None);
    assert_eq!(v16.as_f64_slice(), None);

    let v32 = CodecFieldVal::U32(1024);
    assert_eq!(v32.as_u32(), Some(1024));
    assert_eq!(v32.as_u16(), None);

    let vi32 = CodecFieldVal::I32(85);
    assert_eq!(vi32.as_i32(), Some(85));
    assert_eq!(vi32.as_u64(), None);

    let v64 = CodecFieldVal::U64(1_000_000);
    assert_eq!(v64.as_u64(), Some(1_000_000));
    assert_eq!(v64.as_i32(), None);

    let vf64 = CodecFieldVal::F64(0.25);
    assert_eq!(vf64.as_f64(), Some(0.25));
    assert_eq!(vf64.as_u16_slice(), None);

    let vascii = CodecFieldVal::Ascii(b"libtiff\0extra\0".to_vec());
    assert_eq!(vascii.as_ascii(), Some(&b"libtiff\0extra\0"[..]));
    assert_eq!(vascii.as_str(), Some("libtiff"));
    assert_eq!(vascii.as_bytes(), None);
    assert_eq!(
        CodecFieldVal::Ascii(vec![0xff, 0x00]).as_str(),
        None
    );

    let vs16 = CodecFieldVal::U16Slice(vec![2, 2]);
    assert_eq!(vs16.as_u16_slice(), Some(&[2, 2][..]));
    assert_eq!(vs16.as_f64(), None);

    let vs32 = CodecFieldVal::U32Slice(vec![4, 1, 0]);
    assert_eq!(vs32.as_u32_slice(), Some(&[4, 1, 0][..]));
    assert_eq!(vs32.as_u16_slice(), None);
    assert_eq!(vs32.as_u64_slice(), None);

    let vs64 = CodecFieldVal::U64Slice(vec![0x1_0000_0001, 42]);
    assert_eq!(vs64.as_u64_slice(), Some(&[0x1_0000_0001, 42][..]));
    assert_eq!(vs64.as_u32_slice(), None);

    let vsf32 = CodecFieldVal::F32Slice(vec![1.5, -2.25]);
    assert_eq!(vsf32.as_f32_slice(), Some(&[1.5_f32, -2.25][..]));
    assert_eq!(vsf32.as_f64_slice(), None);

    let vsf64 = CodecFieldVal::F64Slice(vec![0.125, 3.5]);
    assert_eq!(vsf64.as_f64_slice(), Some(&[0.125_f64, 3.5][..]));
    assert_eq!(vsf64.as_f32_slice(), None);

    let vbytes = CodecFieldVal::Bytes(vec![0xFF, 0xD8]);
    assert_eq!(vbytes.as_bytes(), Some(&[0xFF, 0xD8][..]));
    assert_eq!(vbytes.as_u16(), None);
    assert_eq!(v16.as_bytes(), None);
}

#[test]
fn test_codec_dir_snapshot_geometry_and_upsampled_scanline() {
    let geom = ImageGeometry {
        width: 640,
        length: 480,
        bits_per_sample: 8,
        samples_per_pixel: 3,
        tile_width: 256,
        tile_length: 256,
        compression: COMPRESSION_JPEG,
        photometric: PHOTOMETRIC_YCBCR,
        ycbcr_subsampling: [2, 2],
        ..Default::default()
    };
    let mut snap = CodecDirSnapshot::from_geometry(&geom);
    assert!(snap.is_tiled);
    assert!(!snap.is_upsampled);
    assert_eq!(snap.compression, COMPRESSION_JPEG);
    assert_eq!(snap.fill_order, FILLORDER_MSB2LSB);
    assert_eq!(snap.predictor, PREDICTOR_NONE);
    assert_eq!(snap.to_geometry(), geom);

    // Non-upsampled YCbCr [2,2] packed scanline: (640/2) * 6 / 2 = 960
    assert_eq!(snap.upsampled_scanline_size64().unwrap(), 960);
    // Upsampled RGB scanline: 640 * 3 = 1920
    snap.is_upsampled = true;
    assert_eq!(snap.upsampled_scanline_size64().unwrap(), 1920);
}

#[test]
fn test_noop_codec_hooks_context_and_factory() {
    let mut hooks = NoopCodecHooks::default();
    assert_eq!(hooks.scheme(), COMPRESSION_NONE);
    assert_eq!(hooks.name(), "None");

    let mut snap = CodecDirSnapshot::default();
    let mut noop_ctx = NoopCodecIoContext::new();
    let mut buf = [0_u8; 4];
    assert_eq!(noop_ctx.strile_count(), 0);
    assert!(noop_ctx.read_raw_at(0, &mut buf).is_err());
    assert!(noop_ctx.strile_offset(0).is_err());
    assert!(noop_ctx.strile_byte_count(0).is_err());
    noop_ctx.emit_diagnostic(&Diagnostic::warning("test", "msg", Vec::new()));
    assert_eq!(noop_ctx.tracker().max_single(), 0);

    let mut limited_ctx = NoopCodecIoContext::with_tracker(AllocTracker::new(
        &OpenOptions::new().with_max_single_mem_alloc(64),
    ));
    assert_eq!(limited_ctx.tracker().max_single(), 64);

    hooks.setup_decode(&snap).unwrap();
    hooks.setup_decode_with_io(&snap, &mut noop_ctx).unwrap();
    hooks.setup_encode(&snap).unwrap();
    hooks.fixup_tags(&mut snap).unwrap();
    hooks.fixup_tags_with_io(&mut snap, &mut noop_ctx).unwrap();
    assert!(!hooks
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(75))
        .unwrap());
    assert_eq!(hooks.vget_field(TIFFTAG_JPEGQUALITY), None);

    let mut printed = String::new();
    hooks.print_dir(&mut printed, 0).unwrap();
    assert!(printed.is_empty());

    hooks.pre_encode(0, &snap).unwrap();
    hooks.post_encode().unwrap();
    hooks.cleanup();
    assert_eq!(hooks.default_strip_size(64), 64);
    assert_eq!(hooks.default_tile_size(256, 256), (256, 256));
    assert!(hooks.codec_fields().is_empty());
    assert!(!hooks.is_upsampled());
    assert!(hooks.can_encode());
    assert!(hooks.can_decode());
    assert!(hooks.as_any().is_none());
    assert!(hooks.as_any_mut().is_none());

    let custom = NoopCodecHooks::new(COMPRESSION_LZW, "LZW");
    assert_eq!(custom.scheme(), COMPRESSION_LZW);
    assert_eq!(custom.name(), "LZW");

    let noop_factory = NoopCodecFactory;
    assert!(noop_factory.create_hooks(COMPRESSION_NONE).is_none());
    assert!(noop_factory.find_codec(COMPRESSION_NONE).is_none());
    assert!(!noop_factory.is_configured(COMPRESSION_NONE));
}

#[test]
fn test_not_configured_codec_hooks_fail_closed() {
    let mut hooks = NotConfiguredCodecHooks::new(COMPRESSION_JBIG, "JBIG");
    assert_eq!(hooks.scheme(), COMPRESSION_JBIG);
    assert_eq!(hooks.name(), "JBIG");
    assert!(!hooks.can_encode());
    assert!(!hooks.can_decode());
    assert!(hooks.codec_fields().is_empty());
    assert!(hooks.as_any().is_none());
    assert!(hooks.as_any_mut().is_none());

    let mut snap = CodecDirSnapshot::default();
    let mut ctx = NoopCodecIoContext::new();
    let expected = "JBIG compression support is not configured";
    for res in [
        hooks.setup_decode(&snap),
        hooks.setup_decode_with_io(&snap, &mut ctx),
        hooks.setup_encode(&snap),
        hooks.fixup_tags(&mut snap),
        hooks.fixup_tags_with_io(&mut snap, &mut ctx),
        hooks.pre_encode(0, &snap),
        hooks.post_encode(),
    ] {
        assert!(matches!(res, Err(TiffError::Unsupported(ref m)) if m == expected));
    }
}

struct MockCodecFactory;

struct MockJpegHooks {
    quality: i32,
}

impl CodecHooks for MockJpegHooks {
    fn scheme(&self) -> u16 {
        COMPRESSION_JPEG
    }
    fn name(&self) -> &str {
        "JPEG"
    }
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        if tag == TIFFTAG_JPEGQUALITY {
            if let Some(q) = val.as_i32() {
                self.quality = q;
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        if tag == TIFFTAG_JPEGQUALITY {
            Some(CodecFieldVal::I32(self.quality))
        } else {
            None
        }
    }
}

impl CodecFactory for MockCodecFactory {
    fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
        if scheme == COMPRESSION_JPEG {
            Some(Box::new(MockJpegHooks { quality: 75 }))
        } else {
            None
        }
    }

    fn find_codec(&self, scheme: u16) -> Option<CodecInfo> {
        if scheme == COMPRESSION_JPEG {
            Some(CodecInfo {
                name: Cow::Borrowed("JPEG"),
                scheme,
                is_configured: true,
            })
        } else {
            None
        }
    }
}

#[test]
fn test_custom_codec_factory_and_hooks() {
    let factory = MockCodecFactory;
    assert!(factory.is_configured(COMPRESSION_JPEG));
    assert!(!factory.is_configured(COMPRESSION_LZW));

    let info = factory.find_codec(COMPRESSION_JPEG).unwrap();
    assert_eq!(info.name, "JPEG");
    assert_eq!(info.scheme, COMPRESSION_JPEG);
    assert!(info.is_configured);

    let mut hooks = factory.create_hooks(COMPRESSION_JPEG).unwrap();
    assert_eq!(
        hooks.vget_field(TIFFTAG_JPEGQUALITY),
        Some(CodecFieldVal::I32(75))
    );
    assert!(hooks
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(90))
        .unwrap());
    assert_eq!(
        hooks.vget_field(TIFFTAG_JPEGQUALITY),
        Some(CodecFieldVal::I32(90))
    );

    // Downcast via as_any / as_any_mut on &'static-bounded trait object.
    let trait_ref: &dyn CodecHooks = &*hooks;
    assert_eq!(
        trait_ref
            .as_any()
            .and_then(|a| a.downcast_ref::<MockJpegHooks>())
            .map(|m| m.quality),
        Some(90)
    );
    assert!(trait_ref
        .as_any()
        .and_then(|a| a.downcast_ref::<NoopCodecHooks>())
        .is_none());
    let trait_mut: &mut dyn CodecHooks = &mut *hooks;
    trait_mut
        .as_any_mut()
        .and_then(|a| a.downcast_mut::<MockJpegHooks>())
        .unwrap()
        .quality = 95;
    assert_eq!(
        hooks.vget_field(TIFFTAG_JPEGQUALITY),
        Some(CodecFieldVal::I32(95))
    );

    let snap = CodecDirSnapshot::default();
    assert!(hooks.linked_dir_fields(TIFFTAG_JPEGQUALITY, &snap).is_empty());
    assert!(hooks.pre_write_dir_fields(&snap).is_empty());
    assert_eq!(hooks.max_compression_ratio(&snap), 0);
    let hooks_with_opts = factory
        .create_hooks_with_options(COMPRESSION_JPEG, &OpenOptions::default())
        .unwrap();
    assert_eq!(hooks_with_opts.scheme(), COMPRESSION_JPEG);
    assert!(factory
        .create_hooks_with_options(COMPRESSION_LZW, &OpenOptions::default())
        .is_none());
}

#[test]
fn test_codec_field_val_tag_value_round_trip_and_hints() {
    use SetGetFieldType as SG;

    let round_trips = [
        (CodecFieldVal::U16(9), TagValue::Short(vec![9])),
        (CodecFieldVal::U32(99), TagValue::Long(vec![99])),
        (CodecFieldVal::I32(-5), TagValue::SLong(vec![-5])),
        (
            CodecFieldVal::U64(0x1_0000_0007),
            TagValue::Long8(vec![0x1_0000_0007]),
        ),
        (CodecFieldVal::F64(3.25), TagValue::Double(vec![3.25])),
        (
            CodecFieldVal::Ascii(b"abc\0".to_vec()),
            TagValue::Ascii(b"abc\0".to_vec()),
        ),
        (
            CodecFieldVal::U16Slice(vec![1, 2]),
            TagValue::Short(vec![1, 2]),
        ),
        (
            CodecFieldVal::U32Slice(vec![4, 0]),
            TagValue::Long(vec![4, 0]),
        ),
        (
            CodecFieldVal::U64Slice(vec![10, 0x2_0000_0000]),
            TagValue::Long8(vec![10, 0x2_0000_0000]),
        ),
        (
            CodecFieldVal::F32Slice(vec![1.5, 2.5]),
            TagValue::Float(vec![1.5, 2.5]),
        ),
        (
            CodecFieldVal::F64Slice(vec![1.25, 2.5]),
            TagValue::Double(vec![1.25, 2.5]),
        ),
        (
            CodecFieldVal::Bytes(vec![0xFF, 0xD8]),
            TagValue::Undefined(vec![0xFF, 0xD8]),
        ),
    ];
    for (cv, tv) in round_trips {
        assert_eq!(cv.into_tag_value(), tv);
    }

    // Signed integer hints.
    for sg in [SG::Int, SG::Sint8, SG::Sint16, SG::Sint32, SG::Sint64] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::SLong(vec![-7]), Some(sg)),
            Some(CodecFieldVal::I32(-7))
        );
    }
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Double(vec![1.5]), Some(SG::Int)),
        Some(CodecFieldVal::F64(1.5))
    );

    // Byte / undefined hints.
    for sg in [
        SG::Uint8,
        SG::C0Uint8,
        SG::C16Uint8,
        SG::C32Uint8,
        SG::C0Sint8,
        SG::C16Sint8,
        SG::C32Sint8,
    ] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Byte(vec![1, 2]), Some(sg)),
            Some(CodecFieldVal::Bytes(vec![1, 2]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Undefined(vec![3]), Some(sg)),
            Some(CodecFieldVal::Bytes(vec![3]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::SByte(vec![-1, 2]), Some(sg)),
            Some(CodecFieldVal::Bytes(vec![0xFF, 2]))
        );
    }
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Short(vec![8]), Some(SG::Uint8)),
        Some(CodecFieldVal::U16(8))
    );

    // U16 and U16-slice hints.
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Long(vec![7]), Some(SG::Uint16)),
        Some(CodecFieldVal::U16(7))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Long(vec![1, 2]), Some(SG::Uint16)),
        Some(CodecFieldVal::U32Slice(vec![1, 2]))
    );
    for sg in [
        SG::Uint16Pair,
        SG::C0Uint16,
        SG::C16Uint16,
        SG::C32Uint16,
        SG::C0Sint16,
        SG::C16Sint16,
        SG::C32Sint16,
    ] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Short(vec![2, 2]), Some(sg)),
            Some(CodecFieldVal::U16Slice(vec![2, 2]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Byte(vec![5]), Some(sg)),
            Some(CodecFieldVal::U16Slice(vec![5]))
        );
    }
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Ascii(b"z\0".to_vec()), Some(SG::C16Uint16)),
        Some(CodecFieldVal::Ascii(b"z\0".to_vec()))
    );

    // U32 and U32-slice hints.
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Short(vec![12]), Some(SG::Uint32)),
        Some(CodecFieldVal::U32(12))
    );
    for sg in [
        SG::C0Uint32,
        SG::C16Uint32,
        SG::C32Uint32,
        SG::C0Sint32,
        SG::C16Sint32,
        SG::C32Sint32,
    ] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Ifd(vec![10, 20]), Some(sg)),
            Some(CodecFieldVal::U32Slice(vec![10, 20]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Short(vec![6]), Some(sg)),
            Some(CodecFieldVal::U32Slice(vec![6]))
        );
    }
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Ascii(b"x\0".to_vec()), Some(SG::C16Uint32)),
        Some(CodecFieldVal::Ascii(b"x\0".to_vec()))
    );

    // U64 / Ifd8 and 64-bit slice hints.
    for sg in [SG::Uint64, SG::Ifd8] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Short(vec![42]), Some(sg)),
            Some(CodecFieldVal::U64(42))
        );
    }
    for sg in [
        SG::C0Uint64,
        SG::C16Uint64,
        SG::C32Uint64,
        SG::C0Ifd8,
        SG::C16Ifd8,
        SG::C32Ifd8,
        SG::C0Sint64,
        SG::C16Sint64,
        SG::C32Sint64,
    ] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Long8(vec![1, 0x2_0000_0000]), Some(sg)),
            Some(CodecFieldVal::U64Slice(vec![1, 0x2_0000_0000]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Ifd8(vec![3, 4]), Some(sg)),
            Some(CodecFieldVal::U64Slice(vec![3, 4]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Long(vec![7, 8]), Some(sg)),
            Some(CodecFieldVal::U32Slice(vec![7, 8]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Short(vec![9]), Some(sg)),
            Some(CodecFieldVal::U64Slice(vec![9]))
        );
    }
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Ascii(b"w\0".to_vec()), Some(SG::C32Uint64)),
        Some(CodecFieldVal::Ascii(b"w\0".to_vec()))
    );

    // Float / Double hints.
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Float(vec![2.25]), Some(SG::Float)),
        Some(CodecFieldVal::F64(2.25))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Rational(vec![(3, 2)]), Some(SG::Double)),
        Some(CodecFieldVal::F64(1.5))
    );
    for sg in [SG::C0Float, SG::C16Float, SG::C32Float] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Float(vec![1.0, 2.0]), Some(sg)),
            Some(CodecFieldVal::F32Slice(vec![1.0, 2.0]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::SLong(vec![3]), Some(sg)),
            Some(CodecFieldVal::F32Slice(vec![3.0]))
        );
    }
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Ascii(b"f\0".to_vec()), Some(SG::C16Float)),
        Some(CodecFieldVal::Ascii(b"f\0".to_vec()))
    );
    for sg in [SG::C0Double, SG::C16Double, SG::C32Double] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Double(vec![1.25, 2.5]), Some(sg)),
            Some(CodecFieldVal::F64Slice(vec![1.25, 2.5]))
        );
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Byte(vec![4]), Some(sg)),
            Some(CodecFieldVal::F64Slice(vec![4.0]))
        );
    }
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Ascii(b"d\0".to_vec()), Some(SG::C32Double)),
        Some(CodecFieldVal::Ascii(b"d\0".to_vec()))
    );

    // Ascii, Undefined, and Other hints.
    for sg in [SG::Ascii, SG::C0Ascii, SG::C16Ascii, SG::C32Ascii] {
        assert_eq!(
            CodecFieldVal::from_tag_value(&TagValue::Ascii(b"hi\0".to_vec()), Some(sg)),
            Some(CodecFieldVal::Ascii(b"hi\0".to_vec()))
        );
    }
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Short(vec![1]), Some(SG::Ascii)),
        Some(CodecFieldVal::U16(1))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Short(vec![1]), Some(SG::Undefined)),
        Some(CodecFieldVal::U16(1))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Short(vec![2]), Some(SG::Other)),
        Some(CodecFieldVal::U16(2))
    );

    // Unhinted fallback across all TagValue shapes + non-convertible Rational fallback.
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Short(vec![1, 2]), None),
        Some(CodecFieldVal::U16Slice(vec![1, 2]))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Ifd(vec![7]), None),
        Some(CodecFieldVal::U32(7))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Long8(vec![8]), None),
        Some(CodecFieldVal::U64(8))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Ifd8(vec![8, 9]), None),
        Some(CodecFieldVal::U64Slice(vec![8, 9]))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Double(vec![1.5, 2.5]), None),
        Some(CodecFieldVal::F64Slice(vec![1.5, 2.5]))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Float(vec![2.5]), None),
        Some(CodecFieldVal::F64(2.5))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Float(vec![2.5, 3.5]), None),
        Some(CodecFieldVal::F32Slice(vec![2.5, 3.5]))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Byte(vec![1, 2]), None),
        Some(CodecFieldVal::Bytes(vec![1, 2]))
    );
    assert_eq!(
        CodecFieldVal::from_tag_value(&TagValue::Rational(vec![(1, 2)]), None),
        None
    );
}

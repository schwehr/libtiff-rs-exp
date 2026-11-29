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
use tiff_core::tags::{COMPRESSION_JPEG, COMPRESSION_LZW, TIFFTAG_JPEGQUALITY};

#[test]
fn test_codec_field_val_accessors() {
    let v16 = CodecFieldVal::U16(8);
    assert_eq!(v16.as_u16(), Some(8));
    assert_eq!(v16.as_u32(), None);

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

    let vs16 = CodecFieldVal::U16Slice(vec![2, 2]);
    assert_eq!(vs16.as_u16_slice(), Some(&[2, 2][..]));
    assert_eq!(vs16.as_f64(), None);

    let vbytes = CodecFieldVal::Bytes(vec![0xFF, 0xD8]);
    assert_eq!(vbytes.as_bytes(), Some(&[0xFF, 0xD8][..]));
    assert_eq!(vbytes.as_u16(), None);
    assert_eq!(v16.as_bytes(), None);
}

#[test]
fn test_codec_dir_snapshot_geometry_roundtrip() {
    let geom = ImageGeometry {
        width: 640,
        length: 480,
        bits_per_sample: 8,
        samples_per_pixel: 3,
        tile_width: 256,
        tile_length: 256,
        compression: COMPRESSION_JPEG,
        ..Default::default()
    };
    let snap = CodecDirSnapshot::from_geometry(&geom);
    assert!(snap.is_tiled);
    assert_eq!(snap.compression, COMPRESSION_JPEG);
    assert_eq!(snap.fill_order, FILLORDER_MSB2LSB);
    assert_eq!(snap.predictor, PREDICTOR_NONE);
    assert_eq!(snap.to_geometry(), geom);
}

#[test]
fn test_noop_codec_hooks_and_factory() {
    let mut hooks = NoopCodecHooks::default();
    assert_eq!(hooks.scheme(), COMPRESSION_NONE);
    assert_eq!(hooks.name(), "None");

    let mut snap = CodecDirSnapshot::default();
    hooks.setup_decode(&snap).unwrap();
    hooks.setup_encode(&snap).unwrap();
    hooks.fixup_tags(&mut snap).unwrap();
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
    assert!(!hooks.is_upsampled());
    assert!(hooks.can_encode());
    assert!(hooks.can_decode());

    let custom = NoopCodecHooks::new(COMPRESSION_LZW, "LZW");
    assert_eq!(custom.scheme(), COMPRESSION_LZW);
    assert_eq!(custom.name(), "LZW");

    let noop_factory = NoopCodecFactory;
    assert!(noop_factory.create_hooks(COMPRESSION_NONE).is_none());
    assert!(noop_factory.find_codec(COMPRESSION_NONE).is_none());
    assert!(!noop_factory.is_configured(COMPRESSION_NONE));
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
}

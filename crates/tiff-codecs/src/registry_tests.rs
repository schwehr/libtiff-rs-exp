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

use std::sync::Arc;
use std::thread;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::TiffResult;
use tiff_core::tags::{
    CLEANFAXDATA_CLEAN, CLEANFAXDATA_REGENERATED, CLEANFAXDATA_UNCLEAN, COMPRESSION_CCITTFAX3,
    COMPRESSION_CCITTFAX4, COMPRESSION_CCITTRLE, COMPRESSION_CCITTRLEW, COMPRESSION_LZW,
    COMPRESSION_NEXT, COMPRESSION_NONE, COMPRESSION_PACKBITS, COMPRESSION_PIXARLOG,
    COMPRESSION_SGILOG, COMPRESSION_SGILOG24, COMPRESSION_THUNDERSCAN, FAXMODE_NORTC,
    FILLORDER_MSB2LSB, GROUP3OPT_2DENCODING, GROUP3OPT_FILLBITS, GROUP3OPT_UNCOMPRESSED,
    GROUP4OPT_UNCOMPRESSED, PHOTOMETRIC_LOGL, PHOTOMETRIC_LOGLUV, PHOTOMETRIC_MINISBLACK,
    PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE,
    PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL, PREDICTOR_NONE, SAMPLEFORMAT_IEEEFP,
    SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, SGILOGDATAFMT_16BIT, SGILOGDATAFMT_8BIT,
    SGILOGDATAFMT_FLOAT, SGILOGDATAFMT_RAW, SGILOGENCODE_RANDITHER, TIFFTAG_BADFAXLINES,
    TIFFTAG_CLEANFAXDATA, TIFFTAG_CONSECUTIVEBADFAXLINES, TIFFTAG_FAXMODE, TIFFTAG_GROUP3OPTIONS,
    TIFFTAG_GROUP4OPTIONS, TIFFTAG_IMAGEWIDTH, TIFFTAG_PIXARLOGDATAFMT, TIFFTAG_PIXARLOGQUALITY,
    TIFFTAG_PREDICTOR, TIFFTAG_SGILOGDATAFMT, TIFFTAG_SGILOGENCODE, TIFFTAG_ZIPQUALITY,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFactory, CodecFieldVal, NoopCodecIoContext};

use crate::codec::{ChunkInfo, CompressionCodec};
use crate::dump::DumpCodec;
use crate::logluv::{SgiLogDataFmt, SgiLogEncodeMode};
use crate::pixarlog::PixarLogDataFmt;
use crate::registry::{
    apply_tracked_field, CcittCodec, CodecRegistry, NextCodec, PixarLogCodec, RegistryRef,
    SgiLogCodec, ThunderScanCodec,
};

#[derive(Clone, Debug)]
struct CustomXorCodec {
    scheme: u16,
    key: u8,
}

impl CompressionCodec for CustomXorCodec {
    fn scheme(&self) -> u16 {
        self.scheme
    }

    fn name(&self) -> &str {
        "CustomXOR"
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        _chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        let n = input.len().min(out.len());
        for (dst, &src) in out[..n].iter_mut().zip(&input[..n]) {
            *dst = src ^ self.key;
        }
        Ok(n)
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        tracker.try_reserve_vec(out, input.len(), "CustomXOR")?;
        for &b in input {
            out.push(b ^ self.key);
        }
        Ok(())
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

#[test]
fn test_registry_builtins_and_exact_libtiff_names() {
    let reg = CodecRegistry::default_registry();
    let expected = [
        (COMPRESSION_NONE, "None"),
        (COMPRESSION_CCITTRLE, "CCITT RLE"),
        (COMPRESSION_CCITTFAX3, "CCITT Group 3"),
        (COMPRESSION_CCITTFAX4, "CCITT Group 4"),
        (COMPRESSION_LZW, "LZW"),
        (COMPRESSION_NEXT, "NeXT"),
        (COMPRESSION_CCITTRLEW, "CCITT RLE/W"),
        (COMPRESSION_PACKBITS, "PackBits"),
        (COMPRESSION_THUNDERSCAN, "ThunderScan"),
        (COMPRESSION_PIXARLOG, "PixarLog"),
        (COMPRESSION_SGILOG, "SGILog"),
        (COMPRESSION_SGILOG24, "SGILog24"),
    ];
    let list = reg.configured_codecs();
    assert_eq!(list.len(), expected.len());
    for (info, (exp_scheme, exp_name)) in list.iter().zip(expected.iter()) {
        assert_eq!(info.scheme, *exp_scheme);
        assert_eq!(info.name.as_ref(), *exp_name);
        assert!(info.is_configured);
        assert!(reg.is_configured(*exp_scheme));
        assert!(reg.create_codec(*exp_scheme).is_some());
        let hooks = reg.create_hooks(*exp_scheme).expect("hooks");
        assert_eq!(hooks.scheme(), *exp_scheme);
        assert_eq!(hooks.name(), *exp_name);
    }

    let iso = CodecRegistry::default();
    assert_eq!(iso.configured_codecs().len(), expected.len());
    assert!(format!("{iso:?}").contains("configured_count: 12"));
}

#[test]
fn test_registry_dynamic_register_unregister_and_shared_ref_threads() {
    let reg = CodecRegistry::empty();
    assert!(reg.configured_codecs().is_empty());
    assert!(!reg.is_configured(COMPRESSION_NONE));

    let clone_a: RegistryRef = reg.clone_ref();
    let factory: Arc<dyn CodecFactory> = reg.as_factory();

    assert!(clone_a
        .register_unconfigured(COMPRESSION_NONE, "DisabledNone")
        .is_none());
    let unconf = factory.find_codec(COMPRESSION_NONE).unwrap();
    assert!(!unconf.is_configured);
    assert!(!factory.is_configured(COMPRESSION_NONE));
    assert!(factory.create_hooks(COMPRESSION_NONE).is_none());

    let prev = clone_a.register_codec(Box::new(DumpCodec)).unwrap();
    assert_eq!(prev.name, "DisabledNone");
    assert!(factory.is_configured(COMPRESSION_NONE));

    let custom_scheme = 65001;
    assert!(clone_a
        .register_codec(Box::new(CustomXorCodec {
            scheme: custom_scheme,
            key: 0x5A,
        }))
        .is_none());

    let mut handles = Vec::new();
    for tid in 0..4 {
        let r = reg.clone_ref();
        handles.push(thread::spawn(move || {
            for _ in 0..10 {
                let mut c = r.create_codec(custom_scheme).expect("custom codec");
                let mut tracker = AllocTracker::default();
                let mut enc = Vec::new();
                let chunk = ChunkInfo::default();
                c.encode_chunk(&[tid as u8, 0xFF], &mut enc, &chunk, &mut tracker)
                    .unwrap();
                let mut dec = [0_u8; 2];
                c.decode_chunk(&enc, &mut dec, &chunk, &mut tracker)
                    .unwrap();
                assert_eq!(dec, [tid as u8, 0xFF]);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let removed = reg.unregister_codec(custom_scheme).unwrap();
    assert_eq!(removed.name, "CustomXOR");
    assert!(!factory.is_configured(custom_scheme));
    assert!(reg.unregister_codec(custom_scheme).is_none());
}

#[test]
fn test_ccitt_codec_wrapper_lifecycle_and_errors() {
    assert!(CcittCodec::new(COMPRESSION_LZW).is_err());

    let mut fax3 = CcittCodec::new(COMPRESSION_CCITTFAX3).unwrap();
    assert_eq!(fax3.scheme(), COMPRESSION_CCITTFAX3);
    assert_eq!(fax3.name(), "CCITT Group 3");
    assert!(!fax3.codec_fields().is_empty());

    let mut io = NoopCodecIoContext::new();
    let mut dir = CodecDirSnapshot {
        compression: COMPRESSION_CCITTFAX3,
        width: 16,
        length: 4,
        bits_per_sample: 8,
        photometric: PHOTOMETRIC_MINISWHITE,
        fill_order: FILLORDER_MSB2LSB,
        ..Default::default()
    };
    assert!(fax3.setup_decode(&dir, &mut io).is_err());
    dir.bits_per_sample = 1;
    dir.fill_order = 9;
    assert!(fax3.setup_encode(&dir).is_err());
    dir.fill_order = FILLORDER_MSB2LSB;
    dir.photometric = PHOTOMETRIC_RGB;
    assert!(fax3.pre_decode(0, &dir).is_err());
    dir.photometric = PHOTOMETRIC_MINISBLACK;
    assert!(fax3.pre_encode(0, &dir).is_ok());
    assert!(fax3.setup_decode(&dir, &mut io).is_ok());

    assert!(!fax3
        .vset_field(TIFFTAG_GROUP4OPTIONS, CodecFieldVal::U32(0))
        .unwrap());
    assert!(!fax3
        .vset_field(TIFFTAG_IMAGEWIDTH, CodecFieldVal::U32(16))
        .unwrap());
    assert!(fax3.vget_field(TIFFTAG_GROUP3OPTIONS).is_none());
    assert!(fax3.vget_field(TIFFTAG_FAXMODE).is_some());

    assert!(fax3
        .vset_field(
            TIFFTAG_GROUP3OPTIONS,
            CodecFieldVal::U32(
                GROUP3OPT_2DENCODING | GROUP3OPT_UNCOMPRESSED | GROUP3OPT_FILLBITS
            ),
        )
        .unwrap());
    assert!(fax3
        .vset_field(TIFFTAG_FAXMODE, CodecFieldVal::I32(FAXMODE_NORTC))
        .unwrap());
    assert!(fax3
        .vset_field(TIFFTAG_BADFAXLINES, CodecFieldVal::U32(3))
        .unwrap());
    assert!(fax3
        .vset_field(
            TIFFTAG_CLEANFAXDATA,
            CodecFieldVal::U16(CLEANFAXDATA_REGENERATED)
        )
        .unwrap());
    assert!(fax3
        .vset_field(TIFFTAG_CONSECUTIVEBADFAXLINES, CodecFieldVal::U32(2))
        .unwrap());
    assert!(fax3.vget_field(TIFFTAG_GROUP3OPTIONS).is_some());
    assert!(fax3.vget_field(TIFFTAG_BADFAXLINES).is_some());
    assert!(fax3.vget_field(TIFFTAG_CLEANFAXDATA).is_some());
    assert!(fax3.vget_field(TIFFTAG_CONSECUTIVEBADFAXLINES).is_some());
    assert_eq!(fax3.config().group3_options & GROUP3OPT_2DENCODING, GROUP3OPT_2DENCODING);

    let mut text = String::new();
    fax3.print_dir(&mut text, 0).unwrap();
    assert!(text.contains("Group 3 Options: 2-d encoding uncompressed data EOL padding"));
    assert!(text.contains("Clean Fax Data: regenerated (1)"));
    assert!(text.contains("Bad Fax Lines: 3"));
    assert!(text.contains("Consecutive Bad Fax Lines: 2"));

    // Clean + unclean + unknown branches for print_dir and fax4 options.
    assert!(fax3
        .vset_field(TIFFTAG_CLEANFAXDATA, CodecFieldVal::U16(CLEANFAXDATA_CLEAN))
        .unwrap());
    text.clear();
    fax3.print_dir(&mut text, 0).unwrap();
    assert!(text.contains("clean (0)"));
    assert!(fax3
        .vset_field(TIFFTAG_CLEANFAXDATA, CodecFieldVal::U16(CLEANFAXDATA_UNCLEAN))
        .unwrap());
    text.clear();
    fax3.print_dir(&mut text, 0).unwrap();
    assert!(text.contains("unclean (2)"));
    assert!(fax3
        .vset_field(TIFFTAG_CLEANFAXDATA, CodecFieldVal::U16(99))
        .unwrap());
    text.clear();
    fax3.print_dir(&mut text, 0).unwrap();
    assert!(text.contains("unknown (99)"));

    let mut fax4 = CcittCodec::fax4();
    assert_eq!(fax4.name(), "CCITT Group 4");
    assert!(!fax4
        .vset_field(TIFFTAG_GROUP3OPTIONS, CodecFieldVal::U32(0))
        .unwrap());
    assert!(fax4
        .vset_field(
            TIFFTAG_GROUP4OPTIONS,
            CodecFieldVal::U32(GROUP4OPT_UNCOMPRESSED)
        )
        .unwrap());
    assert!(fax4.vget_field(TIFFTAG_GROUP4OPTIONS).is_some());
    text.clear();
    fax4.print_dir(&mut text, 0).unwrap();
    assert!(text.contains("Group 4 Options: uncompressed data"));

    // Roundtrip G4 and RLE/RLEW + fallback default scheme name branch via clone.
    let mut tracker = AllocTracker::default();
    let chunk = ChunkInfo {
        width: 16,
        rows: 4,
        row_bytes: 2,
        expected_decoded_bytes: 8,
        bits_per_sample: 1,
        photometric: PHOTOMETRIC_MINISWHITE,
        fill_order: FILLORDER_MSB2LSB,
        ..Default::default()
    };
    let src = [0xAA_u8, 0x55, 0xF0, 0x0F, 0x12, 0x34, 0x00, 0xFF];
    for mut codec in [
        CcittCodec::rle(),
        CcittCodec::fax3(),
        CcittCodec::fax4(),
        CcittCodec::rlew(),
    ] {
        let cloned = codec.clone_codec();
        assert_eq!(cloned.scheme(), codec.scheme());
        let mut enc = Vec::new();
        codec
            .encode_chunk(&src, &mut enc, &chunk, &mut tracker)
            .unwrap();
        let mut out = [0_u8; 8];
        let n = codec
            .decode_chunk(&enc, &mut out, &chunk, &mut tracker)
            .unwrap();
        assert_eq!(n, 8);
        assert_eq!(out, src);

        // Wrong bps and short output capacity errors.
        let mut bad_bps = chunk.clone();
        bad_bps.bits_per_sample = 8;
        assert!(codec
            .encode_chunk(&src, &mut enc, &bad_bps, &mut tracker)
            .is_err());
        assert!(codec
            .decode_chunk(&enc, &mut out, &bad_bps, &mut tracker)
            .is_err());
        assert!(codec
            .decode_chunk(&enc, &mut out[..2], &chunk, &mut tracker)
            .is_err());
    }

    // Corrupt G3 payload triggers bad fax lines tracking on decode_chunk.
    let mut bad_fax = CcittCodec::fax3();
    let mut bad_out = [0_u8; 8];
    let _ = bad_fax
        .decode_chunk(&[0xFF; 4], &mut bad_out, &chunk, &mut tracker)
        .unwrap();
    assert!(bad_fax.vget_field(TIFFTAG_BADFAXLINES).is_some());
    assert!(bad_fax.vget_field(TIFFTAG_CLEANFAXDATA).is_some());
    assert!(bad_fax.vget_field(TIFFTAG_CONSECUTIVEBADFAXLINES).is_some());

    fax3.cleanup();
    assert!(fax3.vget_field(TIFFTAG_GROUP3OPTIONS).is_none());
    assert!(fax3.vget_field(TIFFTAG_BADFAXLINES).is_none());
    assert!(fax3.vget_field(TIFFTAG_UNKNOWN_CHECK).is_none());
}

const TIFFTAG_UNKNOWN_CHECK: u32 = 65009;

#[test]
fn test_thunderscan_and_next_codec_wrappers() {
    let mut ts = ThunderScanCodec;
    let mut nx = NextCodec;
    assert!(!ts.can_encode());
    assert!(ts.can_decode());
    assert!(!nx.can_encode());
    assert!(nx.can_decode());
    assert_eq!(ts.clone_codec().name(), "ThunderScan");
    assert_eq!(nx.clone_codec().name(), "NeXT");

    let mut io = NoopCodecIoContext::new();
    let mut tracker = AllocTracker::default();

    let bad_dir = CodecDirSnapshot {
        bits_per_sample: 8,
        ..Default::default()
    };
    assert!(ts.setup_decode(&bad_dir, &mut io).is_err());
    assert!(nx.setup_decode(&bad_dir, &mut io).is_err());
    assert!(ts.setup_encode(&bad_dir).is_err());
    assert!(nx.setup_encode(&bad_dir).is_err());
    assert!(ts
        .encode_chunk(&[], &mut Vec::new(), &ChunkInfo::default(), &mut tracker)
        .is_err());
    assert!(nx
        .encode_chunk(&[], &mut Vec::new(), &ChunkInfo::default(), &mut tracker)
        .is_err());

    // ThunderScan 4-bit literal raw pixels: 4 pixels [0x1, 0x2, 0x3, 0x4]
    let ts_dir = CodecDirSnapshot {
        bits_per_sample: 4,
        ..Default::default()
    };
    ts.setup_decode(&ts_dir, &mut io).unwrap();
    let ts_chunk = ChunkInfo {
        width: 4,
        rows: 1,
        row_bytes: 2,
        expected_decoded_bytes: 2,
        bits_per_sample: 4,
        ..Default::default()
    };
    let mut ts_out = [0_u8; 2];
    let n = ts
        .decode_chunk(&[0xC1, 0xC2, 0xC3, 0xC4], &mut ts_out, &ts_chunk, &mut tracker)
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(ts_out, [0x12, 0x34]);
    assert!(ts
        .decode_chunk(&[0xC1], &mut ts_out[..1], &ts_chunk, &mut tracker)
        .is_err());
    let mut ts_bad_bps = ts_chunk.clone();
    ts_bad_bps.bits_per_sample = 8;
    assert!(ts
        .decode_chunk(&[0xC1], &mut ts_out, &ts_bad_bps, &mut tracker)
        .is_err());

    // NeXT 2-bit literal row: width=4 => 1 byte per row
    let nx_dir = CodecDirSnapshot {
        bits_per_sample: 2,
        ..Default::default()
    };
    nx.setup_decode(&nx_dir, &mut io).unwrap();
    let nx_chunk = ChunkInfo {
        width: 4,
        rows: 1,
        row_bytes: 1,
        expected_decoded_bytes: 1,
        bits_per_sample: 2,
        ..Default::default()
    };
    let mut nx_out = [0_u8; 1];
    let n = nx
        .decode_chunk(&[0x00, 0xE4], &mut nx_out, &nx_chunk, &mut tracker)
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(nx_out, [0xE4]);
    assert!(nx
        .decode_chunk(&[0x00, 0xE4], &mut [], &nx_chunk, &mut tracker)
        .is_err());
    let mut nx_bad_bps = nx_chunk.clone();
    nx_bad_bps.bits_per_sample = 8;
    assert!(nx
        .decode_chunk(&[0x00, 0xE4], &mut nx_out, &nx_bad_bps, &mut tracker)
        .is_err());
}

#[test]
fn test_sgilog_codec_wrapper_roundtrip_and_fixups() {
    assert!(SgiLogCodec::new(COMPRESSION_LZW).is_err());
    let mut sgi32 = SgiLogCodec::new(COMPRESSION_SGILOG).unwrap();
    let mut sgi24 = SgiLogCodec::log24();
    assert_eq!(sgi32.name(), "SGILog");
    assert_eq!(sgi24.name(), "SGILog24");
    assert_eq!(sgi24.clone_codec().name(), "SGILog24");
    assert_eq!(sgi32.config().scheme, COMPRESSION_SGILOG);
    assert!(!sgi32.codec_fields().is_empty());

    let mut io = NoopCodecIoContext::new();
    let mut tracker = AllocTracker::default();

    // Directory validation checks.
    let bad_photo = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG,
        photometric: PHOTOMETRIC_RGB,
        ..Default::default()
    };
    assert!(sgi32.setup_decode(&bad_photo, &mut io).is_err());

    let bad_planar = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG,
        photometric: PHOTOMETRIC_LOGLUV,
        planar_config: PLANARCONFIG_SEPARATE,
        samples_per_pixel: 3,
        ..Default::default()
    };
    assert!(sgi32.setup_encode(&bad_planar).is_err());

    let bad_spp = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG,
        photometric: PHOTOMETRIC_LOGLUV,
        planar_config: PLANARCONFIG_CONTIG,
        samples_per_pixel: 1,
        ..Default::default()
    };
    assert!(sgi32.setup_encode(&bad_spp).is_err());

    // Infer formats in read mode via fixup_tags across Float / Raw / 8Bit / 16Bit.
    for (bps, sf, exp_fmt) in [
        (32, SAMPLEFORMAT_IEEEFP, SgiLogDataFmt::Float),
        (32, SAMPLEFORMAT_UINT, SgiLogDataFmt::Raw),
        (32, SAMPLEFORMAT_INT, SgiLogDataFmt::Float),
        (8, SAMPLEFORMAT_UINT, SgiLogDataFmt::Bit8),
        (16, SAMPLEFORMAT_INT, SgiLogDataFmt::Bit16),
    ] {
        sgi32.cleanup();
        let mut dir = CodecDirSnapshot {
            compression: COMPRESSION_SGILOG,
            photometric: PHOTOMETRIC_LOGLUV,
            planar_config: PLANARCONFIG_CONTIG,
            samples_per_pixel: 3,
            bits_per_sample: bps,
            sample_format: sf,
            read_mode: true,
            ..Default::default()
        };
        sgi32.fixup_tags(&mut dir, &mut io).unwrap();
        assert_eq!(sgi32.config().data_fmt, exp_fmt);
    }

    // Write-mode fixup_tags normalizes to 16-bit signed integer on disk.
    let mut write_dir = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG24,
        photometric: PHOTOMETRIC_LOGLUV,
        planar_config: PLANARCONFIG_CONTIG,
        samples_per_pixel: 3,
        bits_per_sample: 32,
        sample_format: SAMPLEFORMAT_IEEEFP,
        read_mode: false,
        ..Default::default()
    };
    assert!(sgi24
        .vset_field(
            TIFFTAG_SGILOGDATAFMT,
            CodecFieldVal::I32(SGILOGDATAFMT_FLOAT)
        )
        .unwrap());
    assert!(sgi24
        .vset_field(
            TIFFTAG_SGILOGENCODE,
            CodecFieldVal::I32(SGILOGENCODE_RANDITHER)
        )
        .unwrap());
    assert!(!sgi24
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U16(PREDICTOR_NONE))
        .unwrap());
    assert_eq!(
        sgi24.vget_field(TIFFTAG_SGILOGDATAFMT),
        Some(CodecFieldVal::I32(SGILOGDATAFMT_FLOAT))
    );
    assert_eq!(sgi24.config().encode_mode, SgiLogEncodeMode::RanDither);
    let mut pdir = String::new();
    sgi24.print_dir(&mut pdir, 0).unwrap();
    assert!(pdir.contains("SGILog Data Format: Float"));
    assert!(pdir.contains("SGILog Encode Mode: RanDither"));

    sgi24.pre_encode(0, &write_dir).unwrap();
    sgi24.fixup_tags(&mut write_dir, &mut io).unwrap();
    assert_eq!(write_dir.bits_per_sample, 16);
    assert_eq!(write_dir.sample_format, SAMPLEFORMAT_INT);

    // Encode + Decode LogL Float32 roundtrip via SGILog32 wrapper.
    let mut logl = SgiLogCodec::log32();
    let logl_dir = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG,
        photometric: PHOTOMETRIC_LOGL,
        planar_config: PLANARCONFIG_CONTIG,
        samples_per_pixel: 1,
        bits_per_sample: 32,
        sample_format: SAMPLEFORMAT_IEEEFP,
        read_mode: false,
        ..Default::default()
    };
    logl.setup_encode(&logl_dir).unwrap();
    let chunk = ChunkInfo {
        width: 2,
        rows: 1,
        row_bytes: 8,
        expected_decoded_bytes: 8,
        bits_per_sample: 32,
        samples_per_pixel: 1,
        photometric: PHOTOMETRIC_LOGL,
        sample_format: SAMPLEFORMAT_IEEEFP,
        ..Default::default()
    };
    let mut input = Vec::new();
    for v in [1.0_f32, 0.25_f32] {
        input.extend_from_slice(&v.to_ne_bytes());
    }
    let mut enc = Vec::new();
    logl.encode_chunk(&input, &mut enc, &chunk, &mut tracker)
        .unwrap();
    logl.pre_decode(0, &logl_dir).unwrap();
    let mut out = [0_u8; 8];
    let n = logl
        .decode_chunk(&enc, &mut out, &chunk, &mut tracker)
        .unwrap();
    assert_eq!(n, 8);
    assert!(logl
        .decode_chunk(&enc, &mut out[..4], &chunk, &mut tracker)
        .is_err());

    // 8-bit SGILOG is decode-only check.
    let mut ro8 = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG,
        photometric: PHOTOMETRIC_LOGLUV,
        planar_config: PLANARCONFIG_CONTIG,
        samples_per_pixel: 3,
        bits_per_sample: 16,
        sample_format: SAMPLEFORMAT_INT,
        read_mode: true,
        ..Default::default()
    };
    sgi32.cleanup();
    sgi32
        .vset_field(TIFFTAG_SGILOGDATAFMT, CodecFieldVal::I32(SGILOGDATAFMT_8BIT))
        .unwrap();
    assert!(sgi32.setup_encode(&ro8).is_err());
    assert!(sgi32.setup_decode(&ro8, &mut io).is_ok());
    sgi32
        .vset_field(TIFFTAG_SGILOGDATAFMT, CodecFieldVal::I32(SGILOGDATAFMT_RAW))
        .unwrap();
    sgi32
        .vset_field(
            TIFFTAG_SGILOGDATAFMT,
            CodecFieldVal::I32(SGILOGDATAFMT_16BIT),
        )
        .unwrap();
    sgi32.fixup_tags(&mut ro8, &mut io).unwrap();
}

#[test]
fn test_pixarlog_codec_wrapper_roundtrip_and_fixups() {
    let mut pix = PixarLogCodec::default();
    assert_eq!(pix.scheme(), COMPRESSION_PIXARLOG);
    assert_eq!(pix.name(), "PixarLog");
    assert!(pix.supports_predictor());
    assert!(!pix.codec_fields().is_empty());
    assert_eq!(pix.config().predictor, PREDICTOR_NONE);
    assert_eq!(pix.clone_codec().name(), "PixarLog");

    let mut io = NoopCodecIoContext::new();
    let mut tracker = AllocTracker::default();

    // Unset predictor should return None, while data_fmt/quality return Some.
    assert!(pix.vget_field(TIFFTAG_PREDICTOR).is_none());
    assert!(pix.vget_field(TIFFTAG_PIXARLOGDATAFMT).is_some());
    assert!(pix.vget_field(TIFFTAG_PIXARLOGQUALITY).is_some());

    // FloatingPoint predictor is unsupported by PixarLog.
    let bad_pred_dir = CodecDirSnapshot {
        compression: COMPRESSION_PIXARLOG,
        predictor: PREDICTOR_FLOATINGPOINT,
        ..Default::default()
    };
    assert!(pix.setup_decode(&bad_pred_dir, &mut io).is_err());

    // Infer format when not explicitly overridden.
    for (bps, sf, exp_fmt) in [
        (32, SAMPLEFORMAT_IEEEFP, PixarLogDataFmt::Float),
        (16, SAMPLEFORMAT_UINT, PixarLogDataFmt::Bit16),
        (8, SAMPLEFORMAT_UINT, PixarLogDataFmt::Bit8),
    ] {
        pix.cleanup();
        let d = CodecDirSnapshot {
            compression: COMPRESSION_PIXARLOG,
            bits_per_sample: bps,
            sample_format: sf,
            predictor: PREDICTOR_NONE,
            ..Default::default()
        };
        pix.setup_decode(&d, &mut io).unwrap();
        assert_eq!(pix.config().data_fmt, exp_fmt);
    }

    assert!(pix
        .vset_field(
            TIFFTAG_PIXARLOGDATAFMT,
            CodecFieldVal::I32(crate::pixarlog::PixarLogDataFmt::Bit8.as_i32())
        )
        .unwrap());
    assert!(pix
        .vset_field(TIFFTAG_ZIPQUALITY, CodecFieldVal::I32(6))
        .unwrap());
    assert!(pix
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U32(u32::from(PREDICTOR_HORIZONTAL)))
        .unwrap());
    assert!(pix
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U32(u32::MAX))
        .is_err());
    assert!(!pix
        .vset_field(TIFFTAG_IMAGEWIDTH, CodecFieldVal::U32(10))
        .unwrap());
    assert_eq!(
        pix.vget_field(TIFFTAG_PREDICTOR),
        Some(CodecFieldVal::U16(PREDICTOR_HORIZONTAL))
    );
    assert_eq!(
        pix.vget_field(TIFFTAG_PIXARLOGQUALITY),
        Some(CodecFieldVal::I32(6))
    );

    let mut pdir = String::new();
    pix.print_dir(&mut pdir, 0).unwrap();
    assert!(pdir.contains("PixarLog Data Format: Bit8"));

    let mut write_dir = CodecDirSnapshot {
        compression: COMPRESSION_PIXARLOG,
        bits_per_sample: 32,
        sample_format: SAMPLEFORMAT_IEEEFP,
        predictor: PREDICTOR_HORIZONTAL,
        samples_per_pixel: 3,
        read_mode: false,
        ..Default::default()
    };
    pix.setup_encode(&write_dir).unwrap();
    pix.pre_encode(0, &write_dir).unwrap();
    pix.pre_decode(0, &write_dir).unwrap();
    pix.fixup_tags(&mut write_dir, &mut io).unwrap();
    assert_eq!(write_dir.bits_per_sample, 8);
    assert_eq!(write_dir.sample_format, SAMPLEFORMAT_UINT);
    // Read-mode fixup leaves bits_per_sample intact.
    write_dir.read_mode = true;
    write_dir.bits_per_sample = 16;
    pix.fixup_tags(&mut write_dir, &mut io).unwrap();
    assert_eq!(write_dir.bits_per_sample, 16);

    // Roundtrip 8-bit RGB via wrapper.
    let chunk = ChunkInfo {
        width: 4,
        rows: 1,
        row_bytes: 12,
        expected_decoded_bytes: 12,
        bits_per_sample: 8,
        samples_per_pixel: 3,
        photometric: PHOTOMETRIC_RGB,
        ..Default::default()
    };
    let pixels = [10_u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
    let mut enc = Vec::new();
    pix.encode_chunk(&pixels, &mut enc, &chunk, &mut tracker)
        .unwrap();
    let mut out = [0_u8; 12];
    let n = pix
        .decode_chunk(&enc, &mut out, &chunk, &mut tracker)
        .unwrap();
    assert_eq!(n, 12);
    assert_eq!(out, pixels);
    assert!(pix
        .decode_chunk(&enc, &mut out[..4], &chunk, &mut tracker)
        .is_err());

    pix.cleanup();
    assert!(pix.vget_field(TIFFTAG_PREDICTOR).is_none());
}

#[test]
fn test_codec_print_dir_writer_errors_and_empty_options() {
    use std::fmt;

    struct FailAfter(usize);
    impl fmt::Write for FailAfter {
        fn write_str(&mut self, _s: &str) -> fmt::Result {
            if self.0 == 0 {
                Err(fmt::Error)
            } else {
                self.0 -= 1;
                Ok(())
            }
        }
    }

    let mut fax3 = CcittCodec::fax3();
    fax3.vset_field(TIFFTAG_GROUP3OPTIONS, CodecFieldVal::U32(0))
        .unwrap();
    fax3.vset_field(TIFFTAG_CLEANFAXDATA, CodecFieldVal::U16(CLEANFAXDATA_CLEAN))
        .unwrap();
    fax3.vset_field(TIFFTAG_BADFAXLINES, CodecFieldVal::U32(1))
        .unwrap();
    fax3.vset_field(TIFFTAG_CONSECUTIVEBADFAXLINES, CodecFieldVal::U32(1))
        .unwrap();
    let mut s = String::new();
    fax3.print_dir(&mut s, 0).unwrap();
    assert!(s.contains("Group 3 Options: (0 = 0x0)"));
    for limit in 0..=4 {
        let mut fw = FailAfter(limit);
        let _ = fax3.print_dir(&mut fw, 0);
    }

    let mut fax4 = CcittCodec::fax4();
    fax4.vset_field(TIFFTAG_GROUP4OPTIONS, CodecFieldVal::U32(0))
        .unwrap();
    let mut fw4 = FailAfter(0);
    assert!(fax4.print_dir(&mut fw4, 0).is_err());

    let mut sgi = SgiLogCodec::log32();
    sgi.vset_field(
        TIFFTAG_SGILOGDATAFMT,
        CodecFieldVal::I32(SGILOGDATAFMT_FLOAT),
    )
    .unwrap();
    sgi.vset_field(
        TIFFTAG_SGILOGENCODE,
        CodecFieldVal::I32(SGILOGENCODE_RANDITHER),
    )
    .unwrap();
    for limit in 0..=1 {
        let mut fw = FailAfter(limit);
        assert!(sgi.print_dir(&mut fw, 0).is_err());
    }

    let mut pix = PixarLogCodec::new();
    pix.vset_field(
        TIFFTAG_PIXARLOGDATAFMT,
        CodecFieldVal::I32(PixarLogDataFmt::Float.as_i32()),
    )
    .unwrap();
    let mut fwp = FailAfter(0);
    assert!(pix.print_dir(&mut fwp, 0).is_err());

    // Exercise apply_tracked_field across Ok(true), Ok(false), and Err.
    let mut flag = false;
    assert!(!apply_tracked_field(&mut flag, Ok(false)).unwrap());
    assert!(!flag);
    assert!(apply_tracked_field(&mut flag, Ok(true)).unwrap());
    assert!(flag);
    assert!(apply_tracked_field(
        &mut flag,
        Err(tiff_core::error::TiffError::Unsupported("err".into()))
    )
    .is_err());

    // Fresh codecs with no explicit print_dir flags emit nothing.
    let clean_sgi = SgiLogCodec::log32();
    let mut empty = String::new();
    clean_sgi.print_dir(&mut empty, 0).unwrap();
    assert!(empty.is_empty());
    let clean_pix = PixarLogCodec::new();
    clean_pix.print_dir(&mut empty, 0).unwrap();
    assert!(empty.is_empty());

    // Fail on the N-th line (`\n`) to exercise every `?` arm in print_dir independently.
    struct FailOnNewline(usize);
    impl fmt::Write for FailOnNewline {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            for b in s.bytes() {
                if b == b'\n' {
                    if self.0 == 0 {
                        return Err(fmt::Error);
                    }
                    self.0 -= 1;
                }
            }
            Ok(())
        }
    }
    for line_idx in 0..5 {
        let mut fw = FailOnNewline(line_idx);
        let _ = fax3.print_dir(&mut fw, 0);
    }
    for line_idx in 0..2 {
        let mut fw = FailOnNewline(line_idx);
        assert!(sgi.print_dir(&mut fw, 0).is_err());
    }

    // Exercise SgiLogCodec::fixup_tags when read-mode dir has non-LogL photometric.
    let mut sgi_non_logl = SgiLogCodec::log32();
    let mut non_logl_dir = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG,
        photometric: PHOTOMETRIC_RGB,
        read_mode: true,
        ..Default::default()
    };
    sgi_non_logl.fixup_tags(&mut non_logl_dir, &mut NoopCodecIoContext::new()).unwrap();
    assert_eq!(sgi_non_logl.config().photometric, PHOTOMETRIC_LOGLUV);

    // Exercise CcittCodec::decode_chunk error propagation via bad fill_order=0 or invalid G4 stream.
    let mut bad_g4 = CcittCodec::fax4();
    let bad_chunk = ChunkInfo {
        width: 16,
        rows: 4,
        row_bytes: 2,
        expected_decoded_bytes: 8,
        bits_per_sample: 1,
        photometric: PHOTOMETRIC_MINISWHITE,
        fill_order: 99,
        ..Default::default()
    };
    let mut dec_out = [0_u8; 8];
    assert!(bad_g4
        .decode_chunk(&[0xFF; 4], &mut dec_out, &bad_chunk, &mut AllocTracker::default())
        .is_err());
}

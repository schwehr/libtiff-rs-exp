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

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::TiffResult;
use tiff_core::tags::{
    CLEANFAXDATA_CLEAN, CLEANFAXDATA_REGENERATED, CLEANFAXDATA_UNCLEAN, COMPRESSION_ADOBE_DEFLATE,
    COMPRESSION_CCITTFAX3, COMPRESSION_CCITTFAX4, COMPRESSION_CCITTRLE, COMPRESSION_CCITTRLEW,
    COMPRESSION_DEFLATE, COMPRESSION_JBIG, COMPRESSION_JPEG, COMPRESSION_LERC, COMPRESSION_LZMA,
    COMPRESSION_LZW, COMPRESSION_NEXT, COMPRESSION_NONE, COMPRESSION_OJPEG, COMPRESSION_PACKBITS,
    COMPRESSION_PIXARLOG, COMPRESSION_SGILOG, COMPRESSION_SGILOG24, COMPRESSION_THUNDERSCAN,
    COMPRESSION_WEBP, COMPRESSION_ZSTD, FAXMODE_NORTC, FILLORDER_MSB2LSB, GROUP3OPT_2DENCODING,
    GROUP3OPT_FILLBITS, GROUP3OPT_UNCOMPRESSED, GROUP4OPT_UNCOMPRESSED, PHOTOMETRIC_LOGL,
    PHOTOMETRIC_LOGLUV, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_RGB,
    PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL,
    PREDICTOR_NONE, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, SGILOGDATAFMT_16BIT,
    SGILOGDATAFMT_8BIT, SGILOGDATAFMT_FLOAT, SGILOGDATAFMT_RAW, SGILOGENCODE_RANDITHER,
    TIFFTAG_BADFAXLINES, TIFFTAG_CLEANFAXDATA, TIFFTAG_CONSECUTIVEBADFAXLINES, TIFFTAG_FAXMODE,
    TIFFTAG_GROUP3OPTIONS, TIFFTAG_GROUP4OPTIONS, TIFFTAG_IMAGEWIDTH, TIFFTAG_PIXARLOGDATAFMT,
    TIFFTAG_PIXARLOGQUALITY, TIFFTAG_PREDICTOR, TIFFTAG_SGILOGDATAFMT, TIFFTAG_SGILOGENCODE,
    TIFFTAG_ZIPQUALITY,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFactory, CodecFieldVal, NoopCodecIoContext};

use crate::ccitt::CcittCodec;
use crate::codec::{ChunkInfo, CodecHooksAdapter, CompressionCodec};
use crate::deflate::DeflateCodec;
use crate::dump::DumpCodec;
use crate::jbig_codec::JbigCodec;
use crate::jpeg_codec::JpegCodec;
use crate::lerc_codec::LercCodec;
use crate::logluv::{SgiLogCodec, SgiLogDataFmt, SgiLogEncodeMode};
use crate::lzma_codec::LzmaCodec;
use crate::next::NextCodec;
use crate::ojpeg_codec::OjpegCodec;
use crate::pixarlog::{PixarLogCodec, PixarLogDataFmt};
use crate::registry::{CodecRegistry, RegistryRef};
use crate::thunderscan::ThunderScanCodec;
use crate::webp_codec::WebpCodec;
use crate::zstd_codec::ZstdCodec;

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
    let mut expected = vec![
        (COMPRESSION_NONE, "None"),
        (COMPRESSION_CCITTRLE, "CCITT RLE"),
        (COMPRESSION_CCITTFAX3, "CCITT Group 3"),
        (COMPRESSION_CCITTFAX4, "CCITT Group 4"),
        (COMPRESSION_LZW, "LZW"),
        (COMPRESSION_OJPEG, "Old-style JPEG"),
        (COMPRESSION_JPEG, "JPEG"),
        (COMPRESSION_ADOBE_DEFLATE, "AdobeDeflate"),
        (COMPRESSION_NEXT, "NeXT"),
        (COMPRESSION_CCITTRLEW, "CCITT RLE/W"),
        (COMPRESSION_PACKBITS, "PackBits"),
        (COMPRESSION_THUNDERSCAN, "ThunderScan"),
        (COMPRESSION_PIXARLOG, "PixarLog"),
        (COMPRESSION_DEFLATE, "Deflate"),
    ];
    #[cfg(feature = "jbig")]
    expected.push((COMPRESSION_JBIG, "ISO JBIG"));
    expected.extend([
        (COMPRESSION_SGILOG, "SGILog"),
        (COMPRESSION_SGILOG24, "SGILog24"),
        (COMPRESSION_LERC, "LERC"),
        (COMPRESSION_LZMA, "LZMA"),
        (COMPRESSION_ZSTD, "ZSTD"),
        (COMPRESSION_WEBP, "WEBP"),
    ]);

    let list = reg.configured_codecs();
    assert_eq!(list.len(), expected.len());
    let bounded_opts = OpenOptions::new()
        .with_max_single_mem_alloc(4096)
        .with_max_cumulated_mem_alloc(8192);
    for (info, (exp_scheme, exp_name)) in list.iter().zip(expected.iter()) {
        assert_eq!(info.scheme, *exp_scheme);
        assert_eq!(info.name.as_ref(), *exp_name);
        assert!(info.is_configured);
        assert!(reg.is_configured(*exp_scheme));
        assert!(reg.create_codec(*exp_scheme).is_some());
        let hooks = reg.create_hooks(*exp_scheme).expect("hooks");
        assert_eq!(hooks.scheme(), *exp_scheme);
        assert_eq!(hooks.name(), *exp_name);
        let bounded = reg
            .create_hooks_with_options(*exp_scheme, &bounded_opts)
            .expect("hooks with options");
        let adapter = bounded
            .as_any()
            .and_then(|a| a.downcast_ref::<CodecHooksAdapter>())
            .expect("CodecHooksAdapter");
        assert_eq!(adapter.tracker().max_single(), 4096);
        assert_eq!(adapter.tracker().max_cumulated(), 8192);
    }

    let iso = CodecRegistry::default();
    assert_eq!(iso.configured_codecs().len(), expected.len());
    let expected_fmt = format!("configured_count: {}", expected.len());
    assert!(format!("{iso:?}").contains(&expected_fmt));

    // Verify all re-exported Stage 4 constructors instantiate matching schemes.
    assert_eq!(DeflateCodec::adobe_deflate().scheme(), COMPRESSION_ADOBE_DEFLATE);
    assert_eq!(DeflateCodec::legacy_deflate().scheme(), COMPRESSION_DEFLATE);
    assert_eq!(JpegCodec::new().scheme(), COMPRESSION_JPEG);
    assert_eq!(OjpegCodec::new().scheme(), COMPRESSION_OJPEG);
    assert_eq!(WebpCodec::new().scheme(), COMPRESSION_WEBP);
    assert_eq!(LercCodec::new().scheme(), COMPRESSION_LERC);
    assert_eq!(JbigCodec::new().scheme(), COMPRESSION_JBIG);
    assert_eq!(ZstdCodec::new().scheme(), COMPRESSION_ZSTD);
    assert_eq!(LzmaCodec::new().scheme(), COMPRESSION_LZMA);

    #[cfg(feature = "jbig")]
    {
        let jhooks = reg
            .create_hooks_with_options(COMPRESSION_JBIG, &bounded_opts)
            .expect("configured JBIG hooks with options");
        let jadapter = jhooks
            .as_any()
            .and_then(|a| a.downcast_ref::<CodecHooksAdapter>())
            .expect("CodecHooksAdapter");
        assert_eq!(jadapter.tracker().max_single(), 4096);
    }
    #[cfg(not(feature = "jbig"))]
    {
        let info = reg.find_codec(COMPRESSION_JBIG).expect("unconfigured JBIG entry");
        assert_eq!(info.scheme, COMPRESSION_JBIG);
        assert_eq!(info.name.as_ref(), "ISO JBIG");
        assert!(!info.is_configured);
        assert!(!reg.is_configured(COMPRESSION_JBIG));
        assert!(reg.create_codec(COMPRESSION_JBIG).is_none());
        assert!(reg.create_hooks(COMPRESSION_JBIG).is_none());
        assert!(reg
            .create_hooks_with_options(COMPRESSION_JBIG, &bounded_opts)
            .is_none());
    }
}

#[test]
fn test_registry_layered_overrides_and_restore_builtins() {
    let reg = CodecRegistry::new();
    let base_count = reg.configured_codecs().len();
    assert_eq!(base_count, if cfg!(feature = "jbig") { 21 } else { 20 });

    // Initial built-in lookup works, unregistering a non-overridden scheme returns None.
    assert!(reg.unregister_codec(COMPRESSION_LZW).is_none());
    assert_eq!(reg.create_codec(COMPRESSION_LZW).unwrap().name(), "LZW");

    // Override built-in LZW with custom codec -> previous entry metadata is returned.
    let prev = reg
        .register_codec(Box::new(CustomXorCodec {
            scheme: COMPRESSION_LZW,
            key: 0x3C,
        }))
        .unwrap();
    assert_eq!(prev.name, "LZW");
    assert_eq!(reg.create_codec(COMPRESSION_LZW).unwrap().name(), "CustomXOR");

    // Replace override with a second override (drops displaced entry after lock release).
    let prev2 = reg
        .register_codec(Box::new(CustomXorCodec {
            scheme: COMPRESSION_LZW,
            key: 0x77,
        }))
        .unwrap();
    assert_eq!(prev2.name, "CustomXOR");

    // Unregistering restores the underlying built-in LZW codec.
    let removed = reg.unregister_codec(COMPRESSION_LZW).unwrap();
    assert_eq!(removed.name, "CustomXOR");
    assert_eq!(reg.create_codec(COMPRESSION_LZW).unwrap().name(), "LZW");

    // Overriding a built-in with an unconfigured marker hides it from configured_codecs().
    let disabled = reg.register_unconfigured(COMPRESSION_LZW, "DisabledLZW").unwrap();
    assert_eq!(disabled.name, "LZW");
    assert!(!reg.is_configured(COMPRESSION_LZW));
    assert_eq!(reg.configured_codecs().len(), base_count - 1);
    assert!(reg.unregister_codec(COMPRESSION_LZW).is_some());
    assert!(reg.is_configured(COMPRESSION_LZW));
    assert_eq!(reg.configured_codecs().len(), base_count);

    // Override built-in Stage 4 AdobeDeflate with custom codec, then restore built-in.
    let prev_def = reg
        .register_codec(Box::new(CustomXorCodec {
            scheme: COMPRESSION_ADOBE_DEFLATE,
            key: 0x11,
        }))
        .unwrap();
    assert!(prev_def.is_configured);
    assert_eq!(prev_def.name, "AdobeDeflate");
    assert_eq!(reg.configured_codecs().len(), base_count);
    assert_eq!(reg.create_codec(COMPRESSION_ADOBE_DEFLATE).unwrap().name(), "CustomXOR");
    reg.unregister_codec(COMPRESSION_ADOBE_DEFLATE).unwrap();
    assert!(reg.is_configured(COMPRESSION_ADOBE_DEFLATE));
    assert_eq!(
        reg.create_codec(COMPRESSION_ADOBE_DEFLATE).unwrap().name(),
        "AdobeDeflate"
    );

    // Registering an unconfigured marker then configuring it adds it to configured_codecs().
    assert!(reg.register_unconfigured(65002, "FutureCodec").is_none());
    let prev_future = reg
        .register_codec(Box::new(CustomXorCodec {
            scheme: 65002,
            key: 0x22,
        }))
        .unwrap();
    assert!(!prev_future.is_configured);
    assert_eq!(prev_future.name, "FutureCodec");
    assert_eq!(reg.configured_codecs().len(), base_count + 1);
    reg.unregister_codec(65002).unwrap();
    assert_eq!(reg.configured_codecs().len(), base_count);

    #[cfg(not(feature = "jbig"))]
    {
        let prev_jbig = reg
            .register_codec(Box::new(CustomXorCodec {
                scheme: COMPRESSION_JBIG,
                key: 0x33,
            }))
            .unwrap();
        assert!(!prev_jbig.is_configured);
        assert_eq!(prev_jbig.name, "ISO JBIG");
        assert_eq!(reg.configured_codecs().len(), base_count + 1);
        reg.unregister_codec(COMPRESSION_JBIG).unwrap();
        assert!(!reg.is_configured(COMPRESSION_JBIG));
        assert_eq!(reg.configured_codecs().len(), base_count);
    }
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
    assert!(text.contains("Group 3 Options: 2-d encoding+EOL padding+uncompressed data (7 = 0x7)"));
    assert!(text.contains("Fax Data: receiver regenerated (1 = 0x1)"));
    assert!(text.contains("Bad Fax Lines: 3"));
    assert!(text.contains("Consecutive Bad Fax Lines: 2"));

    // Clean + unclean + unknown branches for print_dir and fax4 options.
    assert!(fax3
        .vset_field(TIFFTAG_CLEANFAXDATA, CodecFieldVal::U16(CLEANFAXDATA_CLEAN))
        .unwrap());
    text.clear();
    fax3.print_dir(&mut text, 0).unwrap();
    assert!(text.contains("Fax Data: clean (0 = 0x0)"));
    assert!(fax3
        .vset_field(TIFFTAG_CLEANFAXDATA, CodecFieldVal::U16(CLEANFAXDATA_UNCLEAN))
        .unwrap());
    text.clear();
    fax3.print_dir(&mut text, 0).unwrap();
    assert!(text.contains("Fax Data: uncorrected errors (2 = 0x2)"));
    assert!(fax3
        .vset_field(TIFFTAG_CLEANFAXDATA, CodecFieldVal::U16(99))
        .unwrap());
    text.clear();
    fax3.print_dir(&mut text, 0).unwrap();
    assert!(text.contains("Fax Data: unknown (99 = 0x63)"));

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

    // LibTIFF 4.7.2 decode_chunk NEVER mutates BadFaxLines / CleanFaxData / ConsecutiveBadFaxLines.
    let mut bad_fax = CcittCodec::fax3();
    assert!(bad_fax.handles_fill_order());
    let mut bad_out = [0_u8; 8];
    assert_eq!(
        bad_fax
            .decode_chunk(&[0xFF; 4], &mut bad_out, &chunk, &mut tracker)
            .unwrap(),
        8
    );
    assert!(bad_fax.vget_field(TIFFTAG_BADFAXLINES).is_none());
    assert!(bad_fax.vget_field(TIFFTAG_CLEANFAXDATA).is_none());
    assert!(bad_fax.vget_field(TIFFTAG_CONSECUTIVEBADFAXLINES).is_none());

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
    assert!(sgi24.native_endian_user_buf());
    let sgi_layout = sgi24
        .user_layout(&write_dir, 4, 2, true)
        .unwrap()
        .expect("SgiLog user_layout");
    assert_eq!(sgi_layout.row_bytes, 4 * 12);
    assert_eq!(sgi_layout.expected_decoded_bytes, 4 * 2 * 12);
    assert_eq!(sgi_layout.bits_per_sample, 32);
    assert_eq!(sgi_layout.sample_format, SAMPLEFORMAT_IEEEFP);
    assert!(sgi24.user_layout(&write_dir, u32::MAX, 1, true).is_ok());
    assert!(sgi24.user_layout(&write_dir, u32::MAX, u32::MAX, true).is_err());
    let mut pdir = String::new();
    sgi24.print_dir(&mut pdir, 0).unwrap();
    assert!(pdir.is_empty());

    sgi24.pre_encode(0, &write_dir).unwrap();
    sgi24.fixup_tags(&mut write_dir, &mut io).unwrap();
    assert_eq!(write_dir.bits_per_sample, 16);
    assert_eq!(write_dir.sample_format, SAMPLEFORMAT_INT);

    // Explicit inferred data_fmt survives pre-write fixup_tags (`BitsPerSample=16`).
    let mut sgi_inferred = SgiLogCodec::log32();
    let mut inf_dir = CodecDirSnapshot {
        compression: COMPRESSION_SGILOG,
        photometric: PHOTOMETRIC_LOGLUV,
        planar_config: PLANARCONFIG_CONTIG,
        samples_per_pixel: 3,
        bits_per_sample: 32,
        sample_format: SAMPLEFORMAT_IEEEFP,
        read_mode: false,
        ..Default::default()
    };
    sgi_inferred.setup_encode(&inf_dir).unwrap();
    sgi_inferred.fixup_tags(&mut inf_dir, &mut io).unwrap();
    assert_eq!(inf_dir.bits_per_sample, 16);
    let post_fix_layout = sgi_inferred.user_layout(&inf_dir, 2, 1, true).unwrap().unwrap();
    assert_eq!(post_fix_layout.bits_per_sample, 32);
    assert_eq!(post_fix_layout.sample_format, SAMPLEFORMAT_IEEEFP);

    // Also test Raw/Bit16/Bit8 layout mappings cleanly.
    let mut sgi_fmt_probe = SgiLogCodec::log32();
    sgi_fmt_probe
        .vset_field(TIFFTAG_SGILOGDATAFMT, CodecFieldVal::I32(SGILOGDATAFMT_16BIT))
        .unwrap();
    assert_eq!(
        sgi_fmt_probe.user_layout(&write_dir, 2, 1, false).unwrap().unwrap().bits_per_sample,
        16
    );
    sgi_fmt_probe
        .vset_field(TIFFTAG_SGILOGDATAFMT, CodecFieldVal::I32(SGILOGDATAFMT_RAW))
        .unwrap();
    assert_eq!(
        sgi_fmt_probe.user_layout(&write_dir, 2, 1, false).unwrap().unwrap().sample_format,
        SAMPLEFORMAT_UINT
    );
    sgi_fmt_probe
        .vset_field(TIFFTAG_SGILOGDATAFMT, CodecFieldVal::I32(SGILOGDATAFMT_8BIT))
        .unwrap();
    assert_eq!(
        sgi_fmt_probe.user_layout(&write_dir, 2, 1, false).unwrap().unwrap().bits_per_sample,
        8
    );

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

    // Infer formats in read mode via setup_decode across Float / 16 / 12 / 11 / 8 and reject invalid.
    for (bps, sf, exp_fmt) in [
        (32, SAMPLEFORMAT_IEEEFP, PixarLogDataFmt::Float),
        (16, SAMPLEFORMAT_UINT, PixarLogDataFmt::Bit16),
        (12, SAMPLEFORMAT_UINT, PixarLogDataFmt::Bit12Picio),
        (11, SAMPLEFORMAT_UINT, PixarLogDataFmt::Bit11Log),
        (8, SAMPLEFORMAT_UINT, PixarLogDataFmt::Bit8),
    ] {
        pix.cleanup();
        let d = CodecDirSnapshot {
            compression: COMPRESSION_PIXARLOG,
            bits_per_sample: bps,
            sample_format: sf,
            samples_per_pixel: 3,
            planar_config: PLANARCONFIG_CONTIG,
            predictor: PREDICTOR_NONE,
            read_mode: true,
            ..Default::default()
        };
        pix.setup_decode(&d, &mut io).unwrap();
        assert_eq!(pix.config().data_fmt, exp_fmt);
        let ul = pix.user_layout(&d, 4, 2, false).unwrap().unwrap();
        assert_eq!(ul.bits_per_sample, bps);
    }
    let bad_bps_dir = CodecDirSnapshot {
        compression: COMPRESSION_PIXARLOG,
        bits_per_sample: 4,
        sample_format: SAMPLEFORMAT_UINT,
        ..Default::default()
    };
    assert!(pix.setup_decode(&bad_bps_dir, &mut io).is_err());

    assert!(pix.native_endian_user_buf());
    pix.set_max_ratio(42);
    assert_eq!(pix.config().max_ratio, 42);
    let sep_dir = CodecDirSnapshot {
        compression: COMPRESSION_PIXARLOG,
        bits_per_sample: 16,
        sample_format: SAMPLEFORMAT_UINT,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_SEPARATE,
        read_mode: false,
        ..Default::default()
    };
    pix.cleanup();
    assert_eq!(pix.user_layout(&sep_dir, 4, 2, true).unwrap().unwrap().row_bytes, 8);
    let mut sep_mut = sep_dir.clone();
    pix.fixup_tags(&mut sep_mut, &mut io).unwrap();
    assert_eq!(sep_mut.bits_per_sample, 8);
    assert_eq!(pix.user_layout(&sep_mut, 4, 2, true).unwrap().unwrap().bits_per_sample, 16);
    pix.cleanup();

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
    assert!(pdir.is_empty());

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
    assert!(s.contains("Fax Data: clean (0 = 0x0)"));
    struct CountWrites(usize);
    impl fmt::Write for CountWrites {
        fn write_str(&mut self, _s: &str) -> fmt::Result {
            self.0 += 1;
            Ok(())
        }
    }
    let mut cw = CountWrites(0);
    fax3.print_dir(&mut cw, 0).unwrap();
    for limit in 0..cw.0 {
        let mut fw = FailAfter(limit);
        assert!(fax3.print_dir(&mut fw, 0).is_err());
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
    let mut sgi_dir = String::new();
    sgi.print_dir(&mut sgi_dir, 0).unwrap();
    assert!(sgi_dir.is_empty());

    let mut pix = PixarLogCodec::new();
    pix.vset_field(
        TIFFTAG_PIXARLOGDATAFMT,
        CodecFieldVal::I32(PixarLogDataFmt::Float.as_i32()),
    )
    .unwrap();
    let mut pix_dir = String::new();
    pix.print_dir(&mut pix_dir, 0).unwrap();
    assert!(pix_dir.is_empty());

    // Fail on the N-th line (`\n`) to exercise every `?` arm in Fax3PrintDir independently.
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
    // `fax3` prints 4 lines (`Group 3 Options`, `Fax Data`, `Bad Fax Lines`, `Consecutive Bad Fax Lines`).
    for line_idx in 0..4 {
        let mut fw = FailOnNewline(line_idx);
        assert!(fax3.print_dir(&mut fw, 0).is_err());
    }
    let mut ok_fw = FailOnNewline(4);
    assert!(fax3.print_dir(&mut ok_fw, 0).is_ok());

    // Exercise Option separator error inside `Group 3 Options` write! loop.
    let mut fax3_flags = CcittCodec::fax3();
    fax3_flags
        .vset_field(TIFFTAG_GROUP3OPTIONS, CodecFieldVal::U32(GROUP3OPT_2DENCODING | GROUP3OPT_FILLBITS))
        .unwrap();
    for limit in 0..=2 {
        assert!(fax3_flags.print_dir(&mut FailAfter(limit), 0).is_err());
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

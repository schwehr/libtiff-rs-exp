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
    COMPRESSION_JPEG, COMPRESSION_LZW, COMPRESSION_NONE, FILLORDER_LSB2MSB, PHOTOMETRIC_RGB,
    PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, SAMPLEFORMAT_IEEEFP, TIFFTAG_BITSPERSAMPLE,
    TIFFTAG_JPEGQUALITY, TIFFTAG_PREDICTOR, TIFFTAG_REFERENCEBLACKWHITE,
};
use tiff_io::field::codec_fields_for_scheme;

#[derive(Debug, Clone, Default)]
struct MinimalCodec;

impl CompressionCodec for MinimalCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_NONE
    }

    fn name(&self) -> &str {
        "Minimal"
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        _chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        let n = input.len().min(out.len());
        out[..n].copy_from_slice(&input[..n]);
        Ok(n)
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        tracker.try_reserve_vec(out, input.len(), "Minimal")?;
        out.extend_from_slice(input);
        Ok(())
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

#[derive(Debug, Clone)]
struct CustomHookCodec {
    quality: i32,
    upsampled: bool,
    cleaned: bool,
    setup_io_called: bool,
    fixup_io_called: bool,
    pre_encode_sample: Option<u16>,
    post_encode_called: bool,
}

impl Default for CustomHookCodec {
    fn default() -> Self {
        Self {
            quality: 75,
            upsampled: true,
            cleaned: false,
            setup_io_called: false,
            fixup_io_called: false,
            pre_encode_sample: None,
            post_encode_called: false,
        }
    }
}

impl CompressionCodec for CustomHookCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_JPEG
    }

    fn name(&self) -> &str {
        "CustomJPEG"
    }

    fn can_encode(&self) -> bool {
        true
    }

    fn can_decode(&self) -> bool {
        false
    }

    fn supports_predictor(&self) -> bool {
        false
    }

    fn is_upsampled(&self) -> bool {
        self.upsampled
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_JPEG)
    }

    fn linked_dir_fields(&self, tag: u32, _dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        if tag == TIFFTAG_JPEGQUALITY {
            vec![(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))]
        } else {
            Vec::new()
        }
    }

    fn pre_write_dir_fields(&self, _dir: &CodecDirSnapshot) -> Vec<(u32, TagValue)> {
        vec![(
            TIFFTAG_REFERENCEBLACKWHITE,
            TagValue::Rational(vec![(0, 1), (255, 1)]),
        )]
    }

    fn max_compression_ratio(&self, _dir: &CodecDirSnapshot) -> u64 {
        256
    }

    fn setup_decode(
        &mut self,
        _dir: &CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.setup_io_called = true;
        // Allocate 64 bytes through io.tracker() to confirm adapter forwards a bounded tracker.
        let buf = io.tracker().alloc_bytes(64, "custom_setup")?;
        io.tracker().free_vec_bytes(buf);
        Ok(())
    }

    fn setup_encode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Ok(())
    }

    fn fixup_tags(
        &mut self,
        dir: &mut CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.fixup_io_called = true;
        let buf = io.tracker().alloc_bytes(32, "custom_fixup")?;
        io.tracker().free_vec_bytes(buf);
        dir.ycbcr_subsampling = [1, 1];
        Ok(())
    }

    fn pre_encode(&mut self, sample: u16, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.pre_encode_sample = Some(sample);
        Ok(())
    }

    fn post_encode(&mut self) -> TiffResult<()> {
        self.post_encode_called = true;
        Ok(())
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

    fn print_dir(&self, out: &mut dyn fmt::Write, _flags: u32) -> fmt::Result {
        writeln!(out, "  JPEG Quality: {}", self.quality)
    }

    fn default_strip_size(&self, s: u32) -> u32 {
        s.div_ceil(16) * 16
    }

    fn default_tile_size(&self, w: u32, l: u32) -> (u32, u32) {
        (w.div_ceil(16) * 16, l.div_ceil(16) * 16)
    }

    fn cleanup(&mut self) {
        self.cleaned = true;
    }

    fn decode_chunk(
        &mut self,
        _input: &[u8],
        _out: &mut [u8],
        _chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        Err(TiffError::Unsupported("decode disabled".into()))
    }

    fn encode_chunk(
        &mut self,
        _input: &[u8],
        _out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        Ok(())
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

#[test]
fn test_chunk_info_default_snapshot_and_stride() {
    let def = ChunkInfo::default();
    assert_eq!(def.bits_per_sample, 1);
    assert_eq!(def.samples_per_pixel, 1);
    assert_eq!(def.planar_config, PLANARCONFIG_CONTIG);
    assert_eq!(def.fill_order, FILLORDER_MSB2LSB);
    assert_eq!(def.effective_stride(), 1);

    let snap = CodecDirSnapshot {
        compression: COMPRESSION_LZW,
        width: 128,
        length: 64,
        bits_per_sample: 32,
        samples_per_pixel: 3,
        planar_config: PLANARCONFIG_CONTIG,
        photometric: PHOTOMETRIC_RGB,
        fill_order: FILLORDER_LSB2MSB,
        sample_format: SAMPLEFORMAT_IEEEFP,
        is_tiled: true,
        is_big_endian: true,
        ..Default::default()
    };
    let chunk = ChunkInfo::from_snapshot(2, &snap, 64, 32, 64 * 12, 64 * 32 * 12, 1024);
    assert_eq!(chunk.index, 2);
    assert_eq!(chunk.width, 64);
    assert_eq!(chunk.rows, 32);
    assert_eq!(chunk.row_bytes, 768);
    assert_eq!(chunk.expected_decoded_bytes, 64 * 32 * 12);
    assert_eq!(chunk.expected_raw_bytes, 1024);
    assert_eq!(chunk.bits_per_sample, 32);
    assert_eq!(chunk.samples_per_pixel, 3);
    assert_eq!(chunk.planar_config, PLANARCONFIG_CONTIG);
    assert_eq!(chunk.photometric, PHOTOMETRIC_RGB);
    assert_eq!(chunk.fill_order, FILLORDER_LSB2MSB);
    assert_eq!(chunk.sample_format, SAMPLEFORMAT_IEEEFP);
    assert!(chunk.is_tiled);
    assert!(chunk.is_big_endian);
    assert_eq!(chunk.effective_stride(), 3);

    let sep = ChunkInfo {
        planar_config: PLANARCONFIG_SEPARATE,
        samples_per_pixel: 4,
        ..chunk.clone()
    };
    assert_eq!(sep.effective_stride(), 1);

    let zero_spp = ChunkInfo {
        samples_per_pixel: 0,
        ..chunk
    };
    assert_eq!(zero_spp.effective_stride(), 1);
}

#[test]
fn test_compression_bomb_guard_limits_and_allocations() {
    let unlimited = CompressionBombGuard::default();
    assert_eq!(unlimited, CompressionBombGuard::unlimited());
    assert_eq!(unlimited.effective_limit(10), None);
    unlimited.check_output(0, 1_000_000).unwrap();

    let ratio_only = CompressionBombGuard::new(10, 0);
    assert_eq!(ratio_only.effective_limit(100), Some(1000));
    ratio_only.check_output(100, 1000).unwrap();
    let err = ratio_only.check_output(100, 1001).unwrap_err();
    assert_eq!(
        err,
        TiffError::CompressionBomb {
            decoded: 1001,
            limit: 1000
        }
    );

    // Zero compressed bytes with positive decoded triggers bomb under ratio limit.
    assert_eq!(
        ratio_only.check_output(0, 1).unwrap_err(),
        TiffError::CompressionBomb {
            decoded: 1,
            limit: 0
        }
    );
    ratio_only.check_output(0, 0).unwrap();

    let abs_only = CompressionBombGuard::new(0, 512);
    assert_eq!(abs_only.effective_limit(1), Some(512));
    abs_only.check_output(1, 512).unwrap();
    assert_eq!(
        abs_only.check_output(1, 513).unwrap_err(),
        TiffError::CompressionBomb {
            decoded: 513,
            limit: 512
        }
    );

    let both = CompressionBombGuard::new(10, 500);
    assert_eq!(both.effective_limit(10), Some(100));
    assert_eq!(both.effective_limit(100), Some(500));

    let mut tracker = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(256));
    let reserved = both.reserve_output(20, 100, &mut tracker, "test").unwrap();
    assert_eq!(reserved.capacity(), 100);
    assert_eq!(tracker.current_cumulated(), 100);
    tracker.record_free(reserved.capacity());

    let zeroed = both
        .alloc_zeroed_output(20, 128, &mut tracker, "test")
        .unwrap();
    assert_eq!(zeroed.len(), 128);
    assert!(zeroed.iter().all(|&b| b == 0));
    tracker.free_vec_bytes(zeroed);

    // Tracker limit still blocks oversized allocations within bomb limit, and bomb limits
    // block reserve_output / alloc_zeroed_output cleanly.
    assert_eq!(
        both.reserve_output(10, 101, &mut tracker, "test").unwrap_err(),
        TiffError::CompressionBomb {
            decoded: 101,
            limit: 100
        }
    );
    assert_eq!(
        both.alloc_zeroed_output(10, 101, &mut tracker, "test")
            .unwrap_err(),
        TiffError::CompressionBomb {
            decoded: 101,
            limit: 100
        }
    );
    assert!(matches!(
        both.reserve_output(50, 300, &mut tracker, "test"),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // check_and_reserve covers incremental growth & overflow checks.
    let mut out = Vec::new();
    let delta = both
        .check_and_reserve(&mut out, 20, 64, &mut tracker, "test")
        .unwrap();
    assert_eq!(delta, 64);
    out.resize(64, 1);
    assert_eq!(
        both.check_and_reserve(&mut out, 20, 200, &mut tracker, "test")
            .unwrap_err(),
        TiffError::CompressionBomb {
            decoded: 264,
            limit: 200
        }
    );
    assert!(matches!(
        both.check_and_reserve(&mut out, 20, usize::MAX, &mut tracker, "test"),
        Err(TiffError::IntegerOverflow { .. })
    ));
}

#[test]
fn test_minimal_codec_defaults_and_adapter() {
    let mut codec = MinimalCodec;
    let mut dir = CodecDirSnapshot::default();
    let mut io = NoopCodecIoContext::new();

    assert!(codec.can_encode());
    assert!(codec.can_decode());
    assert!(!codec.supports_predictor());
    assert!(!codec.applies_generic_predictor());
    assert!(!codec.handles_fill_order());
    assert!(!codec.native_endian_user_buf());
    assert!(!codec.supports_partial_decode());
    assert!(!codec.supports_direct_raw_io());
    codec.set_max_ratio(8);
    assert_eq!(codec.user_layout(&dir, 4, 2, false).unwrap(), None);
    assert!(!codec.is_upsampled());
    assert!(codec.codec_fields().is_empty());
    assert!(codec.linked_dir_fields(TIFFTAG_JPEGQUALITY, &dir).is_empty());
    assert!(codec.pre_write_dir_fields(&dir).is_empty());
    assert_eq!(codec.max_compression_ratio(&dir), 0);
    assert!(check_out_capacity(COMPRESSION_NONE, "Minimal", 5, 5).is_ok());
    assert!(check_out_capacity(COMPRESSION_NONE, "Minimal", 5, 0).is_ok());
    assert!(check_out_capacity(COMPRESSION_NONE, "Minimal", 3, 5).is_err());

    let mut flag = false;
    assert!(!apply_tracked_field(&mut flag, Ok(false)).unwrap());
    assert!(!flag);
    assert!(apply_tracked_field(&mut flag, Ok(true)).unwrap());
    assert!(flag);
    assert!(apply_tracked_field(&mut flag, Err(TiffError::Unsupported("err".into()))).is_err());
    let _ = host_is_big_endian();
    codec.setup_decode(&dir, &mut io).unwrap();
    codec.setup_encode(&dir).unwrap();
    codec.fixup_tags(&mut dir, &mut io).unwrap();
    codec.pre_decode(0, &dir).unwrap();
    codec.pre_encode(0, &dir).unwrap();
    codec.post_encode().unwrap();
    assert!(!codec
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U16(2))
        .unwrap());
    assert_eq!(codec.vget_field(TIFFTAG_PREDICTOR), None);
    let mut s = String::new();
    codec.print_dir(&mut s, 0).unwrap();
    assert!(s.is_empty());
    assert_eq!(codec.default_strip_size(13), 13);
    assert_eq!(codec.default_tile_size(32, 48), (32, 48));
    codec.cleanup();

    let mut tracker = AllocTracker::default();
    let chunk = ChunkInfo::default();
    let mut encoded = Vec::new();
    codec
        .encode_chunk(b"hello", &mut encoded, &chunk, &mut tracker)
        .unwrap();
    let mut decoded = [0_u8; 5];
    assert_eq!(
        codec
            .decode_chunk(&encoded, &mut decoded, &chunk, &mut tracker)
            .unwrap(),
        5
    );
    assert_eq!(&decoded, b"hello");

    let adapter = CodecHooksAdapter::new(codec.clone_codec());
    assert_eq!(adapter.scheme(), COMPRESSION_NONE);
    assert_eq!(adapter.name(), "Minimal");
    let cloned = adapter.clone();
    assert_eq!(cloned.name(), "Minimal");
}

#[test]
fn test_codec_hooks_adapter_forwarding_and_helpers() {
    let tight_opts = OpenOptions::default().with_max_single_mem_alloc(16);
    let mut adapter = CodecHooksAdapter::with_tracker(
        Box::new(CustomHookCodec::default()),
        AllocTracker::new(&tight_opts),
    );
    assert_eq!(adapter.tracker().max_single(), 16);
    assert_eq!(adapter.tracker_mut().current_cumulated(), 0);
    assert!(adapter.as_any().is_some());
    assert!(adapter
        .as_any_mut()
        .and_then(|a| a.downcast_mut::<CodecHooksAdapter>())
        .is_some());
    assert_eq!(adapter.scheme(), COMPRESSION_JPEG);
    assert_eq!(adapter.name(), "CustomJPEG");
    assert!(format!("{adapter:?}").contains("CustomJPEG"));
    assert!(adapter.can_encode());
    assert!(!adapter.can_decode());
    assert!(adapter.is_upsampled());
    assert!(!adapter.codec_fields().is_empty());
    assert_eq!(adapter.default_strip_size(17), 32);
    assert_eq!(adapter.default_tile_size(17, 33), (32, 48));

    let mut dir = CodecDirSnapshot::default();
    assert_eq!(
        adapter.linked_dir_fields(TIFFTAG_JPEGQUALITY, &dir),
        vec![(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))]
    );
    assert!(adapter.linked_dir_fields(TIFFTAG_PREDICTOR, &dir).is_empty());
    assert_eq!(
        adapter.pre_write_dir_fields(&dir),
        vec![(
            TIFFTAG_REFERENCEBLACKWHITE,
            TagValue::Rational(vec![(0, 1), (255, 1)]),
        )]
    );
    assert_eq!(adapter.max_compression_ratio(&dir), 256);
    let mut io = NoopCodecIoContext::new();
    // Bounded adapter tracker enforces limit during non-_with_io setup_decode/fixup_tags.
    assert!(matches!(
        adapter.setup_decode(&dir),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert!(matches!(
        adapter.fixup_tags(&mut dir),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    adapter.set_tracker(AllocTracker::new(
        &OpenOptions::default().with_max_single_mem_alloc(128),
    ));
    adapter.setup_decode(&dir).unwrap();
    assert_eq!(adapter.tracker().peak_cumulated(), 64);
    adapter.setup_decode_with_io(&dir, &mut io).unwrap();
    adapter.setup_encode(&dir).unwrap();
    adapter.fixup_tags(&mut dir).unwrap();
    assert_eq!(dir.ycbcr_subsampling, [1, 1]);
    dir.ycbcr_subsampling = [2, 2];
    adapter.fixup_tags_with_io(&mut dir, &mut io).unwrap();
    assert_eq!(dir.ycbcr_subsampling, [1, 1]);

    assert!(adapter
        .vset_field(TIFFTAG_JPEGQUALITY, CodecFieldVal::I32(92))
        .unwrap());
    assert!(!adapter
        .vset_field(TIFFTAG_PREDICTOR, CodecFieldVal::U16(2))
        .unwrap());
    assert_eq!(
        adapter.vget_field(TIFFTAG_JPEGQUALITY),
        Some(CodecFieldVal::I32(92))
    );
    assert_eq!(adapter.vget_field(TIFFTAG_PREDICTOR), None);

    let mut printed = String::new();
    adapter.print_dir(&mut printed, 0).unwrap();
    assert_eq!(printed, "  JPEG Quality: 92\n");

    adapter.pre_encode(1, &dir).unwrap();
    adapter.post_encode().unwrap();
    // Second consecutive post_encode without another pre_encode is an idempotent no-op.
    adapter.post_encode().unwrap();
    assert_eq!(adapter.inner().name(), "CustomJPEG");
    adapter.inner_mut().cleanup();
    adapter.cleanup();

    let boxed = adapter.into_inner();
    assert_eq!(boxed.scheme(), COMPRESSION_JPEG);
}

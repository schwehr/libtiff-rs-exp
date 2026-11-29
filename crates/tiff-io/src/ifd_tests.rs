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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tiff_core::error::DiagArg;
use tiff_core::tags::{
    TIFFTAG_ARTIST, TIFFTAG_EXIFIFD, TIFFTAG_GPSIFD, TIFFTAG_IMAGELENGTH, TIFFTAG_IMAGEWIDTH,
    TIFFTAG_SOFTWARE, TIFFTAG_STRIPBYTECOUNTS, TIFFTAG_STRIPOFFSETS, TIFFTAG_SUBIFD,
    TIFFTAG_TILEBYTECOUNTS, TIFFTAG_TILEOFFSETS,
};

use super::*;
use crate::stream::{MemoryIo, NoopDiagnosticHandler, VecDiagnosticHandler};

struct CountingIo {
    inner: MemoryIo,
    read_calls: Arc<AtomicUsize>,
    max_single_read: Arc<AtomicUsize>,
    fail_on_offset: Option<u64>,
}

impl CountingIo {
    fn new(data: Vec<u8>) -> (Self, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let max_read = Arc::new(AtomicUsize::new(0));
        (
            Self {
                inner: MemoryIo::from_vec(data, "counting"),
                read_calls: Arc::clone(&calls),
                max_single_read: Arc::clone(&max_read),
                fail_on_offset: None,
            },
            calls,
            max_read,
        )
    }
}

impl TiffIo for CountingIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        if self.fail_on_offset == Some(offset) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "injected read error".into(),
            });
        }
        self.read_calls.fetch_add(1, Ordering::Relaxed);
        self.max_single_read.fetch_max(buf.len(), Ordering::Relaxed);
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        self.inner.write_at(offset, buf)
    }

    fn size(&mut self) -> TiffResult<u64> {
        self.inner.size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.inner.flush()
    }
}

#[test]
fn test_strile_tag_helpers_and_align_even() {
    assert_eq!(TIFF_MAX_DIR_COUNT, 1_048_576);
    assert!(is_strile_tag(TIFFTAG_STRIPOFFSETS as u16));
    assert!(is_strile_tag(TIFFTAG_STRIPBYTECOUNTS as u16));
    assert!(is_strile_tag(TIFFTAG_TILEOFFSETS as u16));
    assert!(is_strile_tag(TIFFTAG_TILEBYTECOUNTS as u16));
    assert!(!is_strile_tag(TIFFTAG_IMAGEWIDTH as u16));

    assert!(is_strile_offset_tag(TIFFTAG_STRIPOFFSETS as u16));
    assert!(is_strile_offset_tag(TIFFTAG_TILEOFFSETS as u16));
    assert!(!is_strile_offset_tag(TIFFTAG_STRIPBYTECOUNTS as u16));

    assert!(is_strile_bytecount_tag(TIFFTAG_STRIPBYTECOUNTS as u16));
    assert!(is_strile_bytecount_tag(TIFFTAG_TILEBYTECOUNTS as u16));
    assert!(!is_strile_bytecount_tag(TIFFTAG_TILEOFFSETS as u16));

    assert_eq!(align_even(8, false, "test").unwrap(), 8);
    assert_eq!(align_even(9, false, "test").unwrap(), 10);
    assert!(matches!(
        align_even(u64::from(u32::MAX), false, "test"),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert_eq!(
        align_even(u64::from(u32::MAX), true, "test").unwrap(),
        u64::from(u32::MAX) + 1
    );
    assert!(matches!(
        align_even(u64::MAX, true, "test"),
        Err(TiffError::IntegerOverflow { .. })
    ));
}

#[test]
fn test_ifd_roundtrip_classic_and_bigtiff_both_endians() {
    let cases = [
        (Endian::Little, false),
        (Endian::Big, false),
        (Endian::Little, true),
        (Endian::Big, true),
    ];

    for (endian, is_big) in cases {
        let mut io = MemoryIo::new("roundtrip");
        let mut tracker = AllocTracker::default();
        let header = if is_big {
            TiffHeader::big_tiff(endian, 16)
        } else {
            TiffHeader::classic(endian, 8)
        };
        header.write_to(&mut io).unwrap();

        let mut tags = BTreeMap::new();
        tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![64]));
        tags.insert(TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![32]));
        // Odd length ASCII payload (5 bytes) -> padded to 2-byte word alignment on disk.
        tags.insert(TIFFTAG_ARTIST as u16, TagValue::from_str("Jane"));
        tags.insert(TIFFTAG_SOFTWARE as u16, TagValue::Ascii(Vec::new()));
        tags.insert(
            TIFFTAG_STRIPOFFSETS as u16,
            if is_big {
                TagValue::Long8(vec![1000, 5_000_000_000])
            } else {
                TagValue::Long(vec![1000, 2000])
            },
        );
        tags.insert(
            TIFFTAG_STRIPBYTECOUNTS as u16,
            TagValue::Short(vec![500, 600]),
        );
        tags.insert(TIFFTAG_SUBIFD as u16, TagValue::Long(vec![4096]));
        tags.insert(TIFFTAG_EXIFIFD as u16, TagValue::Long(vec![8192]));
        tags.insert(TIFFTAG_GPSIFD as u16, TagValue::Ifd(vec![12288]));

        let written = write_ifd(
            &mut io,
            &header,
            header.header_byte_size(),
            &tags,
            0,
            false,
            &mut tracker,
        )
        .unwrap();
        assert_eq!(written.ifd_offset, header.header_byte_size());
        assert!(written.end_offset.is_multiple_of(2));
        assert!(written.subifd_array_offset.is_some());
        assert!(written.deferred_strile_patches.is_empty());

        let mut reg = FieldRegistry::standard();
        let diag = VecDiagnosticHandler::new();
        let mut parsed = read_ifd(
            &mut io,
            &header,
            written.ifd_offset,
            &OpenOptions::default(),
            &OpenMode::parse("r").unwrap(),
            &mut reg,
            &mut tracker,
            &diag,
        )
        .unwrap();
        assert!(diag.is_empty());
        assert_eq!(parsed.entry_count_offset, written.ifd_offset);
        assert_eq!(parsed.next_ifd_ptr_offset, written.next_ifd_ptr_offset);
        assert_eq!(parsed.next_ifd_offset, 0);
        assert_eq!(parsed.values[&(TIFFTAG_IMAGEWIDTH as u16)].as_u32(), Some(64));
        assert_eq!(parsed.values[&(TIFFTAG_ARTIST as u16)].as_str(), Some("Jane"));
        assert_eq!(
            parsed
                .get_strile_offset_with_err(1, &mut io, endian, &mut tracker)
                .unwrap(),
            if is_big { 5_000_000_000 } else { 2000 }
        );
        assert_eq!(
            parsed
                .get_strile_byte_count_with_err(1, &mut io, endian, &mut tracker)
                .unwrap(),
            600
        );
        assert!(parsed
            .get_strile_offset_with_err(2, &mut io, endian, &mut tracker)
            .is_err());
    }
}

#[test]
fn test_lazy_strile_modes_d_and_o_across_short_long_long8() {
    let mut io = MemoryIo::new("lazy");
    let mut tracker = AllocTracker::default();
    let header = TiffHeader::big_tiff(Endian::Little, 16);
    header.write_to(&mut io).unwrap();

    // Test out-of-line Long8 offsets (1500 entries = 12000 bytes > 8192 stack chunk)
    // and inline Short bytecounts (3 entries = 6 bytes <= 8 bytes BigTIFF inline).
    let offs: Vec<u64> = (0..1500).map(|i| 100_000 + i * 512).collect();
    let cnts: Vec<u16> = (0..1500).map(|i| (i % 1000 + 1) as u16).collect();
    let mut tags = BTreeMap::new();
    tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16]));
    tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long8(offs.clone()));
    tags.insert(TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Short(cnts.clone()));
    let written = write_ifd(&mut io, &header, 16, &tags, 0, false, &mut tracker).unwrap();

    // 1. 'D' mode (defer_strile_load=true, lazy_strile_load=false): load-and-cache on first lookup.
    let (mut cio_d, calls_d, max_read_d) = CountingIo::new(io.as_slice().to_vec());
    let mut reg = FieldRegistry::standard();
    let diag = NoopDiagnosticHandler;
    let mut parsed_d = read_ifd(
        &mut cio_d,
        &header,
        written.ifd_offset,
        &OpenOptions::default(),
        &OpenMode::parse("rD").unwrap(),
        &mut reg,
        &mut tracker,
        &diag,
    )
    .unwrap();
    assert!(parsed_d.cached_strile_offsets.is_none());
    assert!(parsed_d.cached_strile_bytecounts.is_none());
    assert!(!parsed_d.on_demand_strile);

    let calls_before = calls_d.load(Ordering::Relaxed);
    assert_eq!(
        parsed_d
            .get_strile_offset_with_err(1499, &mut cio_d, Endian::Little, &mut tracker)
            .unwrap(),
        offs[1499]
    );
    assert!(calls_d.load(Ordering::Relaxed) > calls_before);
    assert!(parsed_d.cached_strile_offsets.is_some());

    // Second lookup hits cache with zero I/O reads!
    let calls_cached = calls_d.load(Ordering::Relaxed);
    assert_eq!(
        parsed_d
            .get_strile_offset_with_err(5, &mut cio_d, Endian::Little, &mut tracker)
            .unwrap(),
        offs[5]
    );
    assert_eq!(calls_d.load(Ordering::Relaxed), calls_cached);
    assert_eq!(
        parsed_d
            .get_strile_byte_count_with_err(5, &mut cio_d, Endian::Little, &mut tracker)
            .unwrap(),
        u64::from(cnts[5])
    );

    // 2. 'O' mode (lazy_strile_load=true): single-element O(1) read_exact_at without caching.
    let (mut cio_o, calls_o, max_read_o) = CountingIo::new(io.as_slice().to_vec());
    let mut parsed_o = read_ifd(
        &mut cio_o,
        &header,
        written.ifd_offset,
        &OpenOptions::default(),
        &OpenMode::parse("rO").unwrap(),
        &mut reg,
        &mut tracker,
        &diag,
    )
    .unwrap();
    assert!(parsed_o.on_demand_strile);
    max_read_o.store(0, Ordering::Relaxed);
    let o_before = calls_o.load(Ordering::Relaxed);
    assert_eq!(
        parsed_o
            .get_strile_offset_with_err(1234, &mut cio_o, Endian::Little, &mut tracker)
            .unwrap(),
        offs[1234]
    );
    assert_eq!(calls_o.load(Ordering::Relaxed), o_before + 1);
    assert_eq!(max_read_o.load(Ordering::Relaxed), 8);
    assert!(parsed_o.cached_strile_offsets.is_none());

    // Also test inline SHORT / LONG lookups directly via StrileArrayLocation::read_element_at and load_all.
    let inline_short = StrileArrayLocation {
        tag: TIFFTAG_STRIPBYTECOUNTS as u16,
        data_type: TiffDataType::Short,
        count: 3,
        inline_or_offset: 0,
        is_inline: true,
        inline_bytes: [10, 0, 20, 0, 30, 0, 0, 0],
        data_offset: 0,
    };
    assert_eq!(
        inline_short
            .read_element_at(2, &mut cio_o, Endian::Little)
            .unwrap(),
        30
    );
    assert_eq!(
        inline_short
            .load_all(&mut cio_o, Endian::Little, &mut tracker)
            .unwrap(),
        vec![10, 20, 30]
    );
    assert!(inline_short
        .read_element_at(3, &mut cio_o, Endian::Little)
        .is_err());

    let inline_long = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Long,
        count: 2,
        inline_or_offset: 0,
        is_inline: true,
        inline_bytes: [0, 0, 0, 1, 0, 0, 0, 2],
        data_offset: 0,
    };
    assert_eq!(
        inline_long
            .read_element_at(1, &mut cio_o, Endian::Big)
            .unwrap(),
        2
    );
    assert_eq!(
        inline_long
            .load_all(&mut cio_o, Endian::Big, &mut tracker)
            .unwrap(),
        vec![1, 2]
    );

    // Test lookup_with_err out-of-range both before caching ('D') and after caching!
    assert!(parsed_d
        .get_strile_offset_with_err(9999, &mut cio_d, Endian::Little, &mut tracker)
        .is_err());
    let mut parsed_d_oor = read_ifd(
        &mut cio_d,
        &header,
        written.ifd_offset,
        &OpenOptions::default(),
        &OpenMode::parse("rD").unwrap(),
        &mut reg,
        &mut tracker,
        &diag,
    )
    .unwrap();
    assert!(parsed_d_oor
        .get_strile_offset_with_err(9999, &mut cio_d, Endian::Little, &mut tracker)
        .is_err());

    // tag_value_to_u64_vec fallback
    assert!(tag_value_to_u64_vec(&TagValue::Float(vec![1.0])).is_none());

    // StrileArrayLocation error branches: invalid type, empty load_all, oversized inline, EOF out-of-line.
    let bad_type = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Ascii,
        count: 1,
        inline_or_offset: 0,
        is_inline: true,
        inline_bytes: [0; 8],
        data_offset: 0,
    };
    assert!(bad_type.elem_width().is_err());
    assert!(bad_type.load_all(&mut CountingIo::new(Vec::new()).0, Endian::Little, &mut tracker).is_err());

    let empty_loc = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Long,
        count: 0,
        inline_or_offset: 0,
        is_inline: true,
        inline_bytes: [0; 8],
        data_offset: 0,
    };
    assert_eq!(
        empty_loc
            .load_all(&mut cio_o, Endian::Little, &mut tracker)
            .unwrap(),
        Vec::<u64>::new()
    );

    let bad_inline = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Long8,
        count: 2,
        inline_or_offset: 0,
        is_inline: true,
        inline_bytes: [0; 8],
        data_offset: 0,
    };
    assert!(bad_inline.read_element_at(1, &mut cio_o, Endian::Little).is_err());
    assert!(bad_inline
        .load_all(&mut cio_o, Endian::Little, &mut tracker)
        .is_err());

    let eof_loc = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Long,
        count: 4,
        inline_or_offset: 999_999_999,
        is_inline: false,
        inline_bytes: [0; 8],
        data_offset: 999_999_999,
    };
    assert!(eof_loc
        .load_all(&mut cio_o, Endian::Little, &mut tracker)
        .is_err());

    // Missing strile location on ParsedIfd
    parsed_o.strile_offsets_loc = None;
    assert!(parsed_o
        .get_strile_offset_with_err(0, &mut cio_o, Endian::Little, &mut tracker)
        .is_err());
    assert_ne!(max_read_d.load(Ordering::Relaxed), 0);
}

#[test]
fn test_read_ifd_duplicates_unsorted_unknown_and_corrupt_entries() {
    let header = TiffHeader::classic(Endian::Little, 8);
    // Construct a raw Classic LE IFD at offset 8 with 8 entries:
    // 0: tag=257 (ImageLength), Short, count=1, val=32 (out of order before 256!)
    // 1: tag=256 (ImageWidth), Short, count=1, val=64
    // 2: tag=257 (ImageLength duplicate!), Short, count=1, val=99 -> must keep 32 and warn!
    // 3: tag=258 (BitsPerSample), raw_type=99 (invalid type) -> warn and ignore
    // 4: tag=259 (Compression), raw_type=0 (Notype) -> warn and ignore
    // 5: tag=256 (ImageWidth duplicate with wrong type), Ascii -> duplicate warning
    // 6: tag=262 (Photometric), Ascii (incompatible type!) -> warn and ignore
    // 7: tag=65001 (unknown tag), Short, count=1, val=777 -> anonymous + optional warning
    let mut raw = Vec::new();
    raw.extend_from_slice(&header.endian.magic_bytes());
    raw.extend_from_slice(&42_u16.to_le_bytes());
    raw.extend_from_slice(&8_u32.to_le_bytes());
    raw.extend_from_slice(&8_u16.to_le_bytes()); // 8 entries

    let push_entry = |buf: &mut Vec<u8>, tag: u16, dt: u16, count: u32, val: u32| {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&dt.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&val.to_le_bytes());
    };
    push_entry(&mut raw, 257, 3, 1, 32);
    push_entry(&mut raw, 256, 3, 1, 64);
    push_entry(&mut raw, 257, 3, 1, 99);
    push_entry(&mut raw, 258, 99, 1, 8);
    push_entry(&mut raw, 259, 0, 1, 1);
    push_entry(&mut raw, 256, 2, 1, 0);
    push_entry(&mut raw, 262, 2, 2, 0x0041);
    push_entry(&mut raw, 65001, 3, 1, 777);
    raw.extend_from_slice(&0_u32.to_le_bytes()); // next_ifd = 0

    // With warn_about_unknown_tags = false: NO unknown field warning emitted, anonymous registered.
    let mut io = MemoryIo::from_vec(raw.clone(), "corrupt");
    let mut reg_silent = FieldRegistry::standard();
    let mut tracker = AllocTracker::default();
    let diag_silent = VecDiagnosticHandler::new();
    let parsed_silent = read_ifd(
        &mut io,
        &header,
        8,
        &OpenOptions::new().with_warn_about_unknown_tags(false),
        &OpenMode::parse("r").unwrap(),
        &mut reg_silent,
        &mut tracker,
        &diag_silent,
    )
    .unwrap();
    assert_eq!(parsed_silent.values[&257].as_u16(), Some(32));
    assert_eq!(parsed_silent.values[&256].as_u16(), Some(64));
    assert_eq!(parsed_silent.values[&65001].as_u16(), Some(777));
    assert!(!parsed_silent.values.contains_key(&258));
    assert!(!parsed_silent.values.contains_key(&259));
    assert!(!parsed_silent.values.contains_key(&262));
    assert!(reg_silent.field_with_tag(65001).is_some_and(|d| d.is_anonymous));
    assert!(!diag_silent
        .warnings()
        .iter()
        .any(|d| d.fmt == FMT_UNKNOWN_FIELD));
    assert!(diag_silent.warnings().len() >= 5);

    // With warn_about_unknown_tags = true: FMT_UNKNOWN_FIELD warning IS emitted!
    let mut reg_warn = FieldRegistry::standard();
    let diag_warn = VecDiagnosticHandler::new();
    let _ = read_ifd(
        &mut io,
        &header,
        8,
        &OpenOptions::new().with_warn_about_unknown_tags(true),
        &OpenMode::parse("r").unwrap(),
        &mut reg_warn,
        &mut tracker,
        &diag_warn,
    )
    .unwrap();
    assert!(diag_warn
        .warnings()
        .iter()
        .any(|d| d.fmt == FMT_UNKNOWN_FIELD && d.args == vec![DiagArg::U32(65001), DiagArg::U32(65001)]));
}

#[test]
fn test_read_ifd_bounds_overflow_and_alloc_limits() {
    let mut reg = FieldRegistry::standard();
    let mode = OpenMode::parse("r").unwrap();
    let diag = NoopDiagnosticHandler;
    let opts = OpenOptions::default();

    // Offset 0 and Classic > 4 GiB
    let classic = TiffHeader::classic(Endian::Little, 8);
    let mut empty_io = MemoryIo::from_vec(vec![0; 32], "bounds");
    let mut tracker = AllocTracker::default();
    assert!(matches!(
        read_ifd(&mut empty_io, &classic, 0, &opts, &mode, &mut reg, &mut tracker, &diag),
        Err(TiffError::InvalidIfd(_))
    ));
    assert!(matches!(
        read_ifd(
            &mut empty_io,
            &classic,
            u64::from(u32::MAX) + 2,
            &opts,
            &mode,
            &mut reg,
            &mut tracker,
            &diag
        ),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(matches!(
        read_ifd(&mut empty_io, &classic, 31, &opts, &mode, &mut reg, &mut tracker, &diag),
        Err(TiffError::InvalidIfd(_))
    ));
    // 0-entry IFD rejected
    assert!(matches!(
        read_ifd(&mut empty_io, &classic, 8, &opts, &mode, &mut reg, &mut tracker, &diag),
        Err(TiffError::InvalidIfd(_))
    ));

    // Entry count exceeding remaining file size
    let mut bad_cnt = vec![0; 16];
    bad_cnt[8..10].copy_from_slice(&5_u16.to_le_bytes());
    let mut bad_cnt_io = MemoryIo::from_vec(bad_cnt, "badcnt");
    assert!(matches!(
        read_ifd(&mut bad_cnt_io, &classic, 8, &opts, &mode, &mut reg, &mut tracker, &diag),
        Err(TiffError::InvalidIfd(_))
    ));

    // BigTIFF entry_count * 20 integer overflow
    let big = TiffHeader::big_tiff(Endian::Little, 16);
    let mut overflow_raw = vec![0; 32];
    overflow_raw[16..24].copy_from_slice(&(u64::MAX / 4).to_le_bytes());
    let mut overflow_io = MemoryIo::from_vec(overflow_raw, "bigoverflow");
    assert!(matches!(
        read_ifd(&mut overflow_io, &big, 16, &opts, &mode, &mut reg, &mut tracker, &diag),
        Err(TiffError::IntegerOverflow { .. })
    ));

    // Out-of-line tag payload overflowing u64 or exceeding Classic 4 GiB or EOF
    let build_single_tag_ifd = |count: u32, offset: u32| -> MemoryIo {
        let mut buf = vec![0; 26];
        buf[8..10].copy_from_slice(&1_u16.to_le_bytes());
        buf[10..12].copy_from_slice(&(TIFFTAG_ARTIST as u16).to_le_bytes());
        buf[12..14].copy_from_slice(&2_u16.to_le_bytes()); // Ascii
        buf[14..18].copy_from_slice(&count.to_le_bytes());
        buf[18..22].copy_from_slice(&offset.to_le_bytes());
        MemoryIo::from_vec(buf, "payload_bounds")
    };
    let mut eof_payload_io = build_single_tag_ifd(20, 100);
    assert!(matches!(
        read_ifd(&mut eof_payload_io, &classic, 8, &opts, &mode, &mut reg, &mut tracker, &diag),
        Err(TiffError::InvalidIfd(_))
    ));
    let mut classic_4g_io = build_single_tag_ifd(10, u32::MAX - 2);
    assert!(matches!(
        read_ifd(&mut classic_4g_io, &classic, 8, &opts, &mode, &mut reg, &mut tracker, &diag),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));

    // BigTIFF payload count * 8 overflow
    let mut big_tag_overflow = vec![0; 56];
    big_tag_overflow[16..24].copy_from_slice(&1_u64.to_le_bytes());
    big_tag_overflow[24..26].copy_from_slice(&(TIFFTAG_STRIPOFFSETS as u16).to_le_bytes());
    big_tag_overflow[26..28].copy_from_slice(&(TiffDataType::Long8.as_u16()).to_le_bytes());
    big_tag_overflow[28..36].copy_from_slice(&(u64::MAX / 2).to_le_bytes());
    big_tag_overflow[36..44].copy_from_slice(&100_u64.to_le_bytes());
    let mut big_tag_io = MemoryIo::from_vec(big_tag_overflow, "tag_mul_overflow");
    assert!(matches!(
        read_ifd(&mut big_tag_io, &big, 16, &opts, &mode, &mut reg, &mut tracker, &diag),
        Err(TiffError::IntegerOverflow { .. })
    ));

    // AllocTracker single limit & I/O failure cleanup
    let mut good_io = MemoryIo::new("alloc");
    let mut tags = BTreeMap::new();
    tags.insert(TIFFTAG_ARTIST as u16, TagValue::from_str("0123456789abcdef0123456789"));
    let written = write_ifd(&mut good_io, &classic, 8, &tags, 0, false, &mut tracker).unwrap();

    // Limit too small for RawIfdEntry vec or raw_table
    let mut tiny_tracker = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(8));
    assert!(matches!(
        read_ifd(&mut good_io, &classic, written.ifd_offset, &opts, &mode, &mut reg, &mut tiny_tracker, &diag),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert_eq!(tiny_tracker.current_cumulated(), 0);

    // Limit allows 12-byte table + RawIfdEntry, rejects 27-byte out-of-line Artist string
    let mut mid_tracker = AllocTracker::new(&OpenOptions::new().with_max_single_mem_alloc(20));
    assert!(matches!(
        read_ifd(&mut good_io, &classic, written.ifd_offset, &opts, &mode, &mut reg, &mut mid_tracker, &diag),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Injected I/O error when reading raw_table frees tracked bytes cleanly
    let (mut err_io, _, _) = CountingIo::new(good_io.as_slice().to_vec());
    err_io.fail_on_offset = Some(10);
    let mut io_err_tracker = AllocTracker::default();
    assert!(matches!(
        read_ifd(&mut err_io, &classic, written.ifd_offset, &opts, &mode, &mut reg, &mut io_err_tracker, &diag),
        Err(TiffError::Io { .. })
    ));
    assert_eq!(io_err_tracker.current_cumulated(), 0);
}

#[test]
fn test_deferred_strile_write_and_patch_helpers() {
    let mut io = MemoryIo::new("defer_patch");
    let mut tracker = AllocTracker::default();
    let header = TiffHeader::classic(Endian::Little, 8);
    header.write_to(&mut io).unwrap();

    let mut tags = BTreeMap::new();
    tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![16]));
    tags.insert(TIFFTAG_IMAGELENGTH as u16, TagValue::Long(vec![16]));
    tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![0, 0, 0]));
    tags.insert(TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![0, 0, 0]));

    let written = write_ifd(&mut io, &header, 8, &tags, 0, true, &mut tracker).unwrap();
    assert_eq!(written.deferred_strile_patches.len(), 2);

    let mut append_off = written.end_offset;
    let offs_patch = written
        .deferred_strile_patches
        .iter()
        .find(|p| p.tag == TIFFTAG_STRIPOFFSETS as u16)
        .unwrap();
    let cnts_patch = written
        .deferred_strile_patches
        .iter()
        .find(|p| p.tag == TIFFTAG_STRIPBYTECOUNTS as u16)
        .unwrap();

    append_off = patch_strile_array(
        &mut io,
        &header,
        offs_patch,
        &[200, 400, 600],
        append_off,
        &mut tracker,
    )
    .unwrap();
    // 2 elements <= 4 bytes -> inline Short! append_off unchanged; 1 element odd? No, 3 Short elements = 6 bytes -> out of line & padded!
    append_off = patch_strile_array(
        &mut io,
        &header,
        cnts_patch,
        &[100, 150, 250],
        append_off,
        &mut tracker,
    )
    .unwrap();
    assert!(append_off.is_multiple_of(2));

    // Inline 2-element Short bytecounts patch (doesn't advance append_off)
    let inline_end = patch_strile_array(
        &mut io,
        &header,
        cnts_patch,
        &[100, 150],
        append_off,
        &mut tracker,
    )
    .unwrap();
    assert_eq!(inline_end, append_off);

    // Classic > u32::MAX error in patch_strile_array, patch_next_ifd_pointer, patch_ifd_entry_in_place
    assert!(matches!(
        patch_strile_array(&mut io, &header, offs_patch, &[u64::from(u32::MAX) + 1], append_off, &mut tracker),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(matches!(
        patch_next_ifd_pointer(&mut io, &header, 4, u64::from(u32::MAX) + 1),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(patch_ifd_entry_in_place(&mut io, &header, 10, TiffDataType::Long, 1, &[1; 5]).is_err());
    assert!(matches!(
        patch_ifd_entry_in_place(&mut io, &header, u64::from(u32::MAX), TiffDataType::Long, 1, &[1; 4]),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(matches!(
        patch_ifd_entry_in_place(&mut io, &header, 10, TiffDataType::Long, u64::from(u32::MAX) + 1, &[1; 4]),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));

    // BigTIFF patch_strile_array (> u32::MAX -> Long8, <= u32::MAX -> Long, <= u16::MAX -> Short)
    let big_hdr = TiffHeader::big_tiff(Endian::Big, 16);
    let mut big_io = MemoryIo::new("big_patch");
    big_hdr.write_to(&mut big_io).unwrap();
    let big_written = write_ifd(&mut big_io, &big_hdr, 16, &tags, 0, true, &mut tracker).unwrap();
    let big_off_patch = big_written
        .deferred_strile_patches
        .iter()
        .find(|p| p.tag == TIFFTAG_STRIPOFFSETS as u16)
        .unwrap();
    let big_cnt_patch = big_written
        .deferred_strile_patches
        .iter()
        .find(|p| p.tag == TIFFTAG_STRIPBYTECOUNTS as u16)
        .unwrap();

    let next = patch_strile_array(
        &mut big_io,
        &big_hdr,
        big_off_patch,
        &[100, 6_000_000_000],
        big_written.end_offset,
        &mut tracker,
    )
    .unwrap();
    let next = patch_strile_array(
        &mut big_io,
        &big_hdr,
        big_cnt_patch,
        &[70_000, 80_000, 90_000],
        next,
        &mut tracker,
    )
    .unwrap();
    assert!(next > big_written.end_offset);

    let mut reg = FieldRegistry::standard();
    let diag = NoopDiagnosticHandler;
    let parsed = read_ifd(
        &mut big_io,
        &big_hdr,
        big_written.ifd_offset,
        &OpenOptions::default(),
        &OpenMode::parse("r").unwrap(),
        &mut reg,
        &mut tracker,
        &diag,
    )
    .unwrap();
    assert_eq!(parsed.cached_strile_offsets, Some(vec![100, 6_000_000_000]));
    assert_eq!(parsed.cached_strile_bytecounts, Some(vec![70_000, 80_000, 90_000]));
}

#[test]
fn test_write_ifd_normalization_errors_and_multi_subifd() {
    let classic = TiffHeader::classic(Endian::Little, 8);
    let mut io = MemoryIo::new("norm");
    let mut tracker = AllocTracker::default();

    // Long8 > u32::MAX rejected in Classic TIFF
    let mut bad_long8 = BTreeMap::new();
    bad_long8.insert(
        TIFFTAG_STRIPOFFSETS as u16,
        TagValue::Long8(vec![u64::from(u32::MAX) + 1]),
    );
    assert!(matches!(
        write_ifd(&mut io, &classic, 8, &bad_long8, 0, false, &mut tracker),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));

    // SLong8 out of i32 range rejected in Classic TIFF
    let mut bad_slong8 = BTreeMap::new();
    bad_slong8.insert(65000, TagValue::SLong8(vec![i64::from(i32::MAX) + 1]));
    assert!(matches!(
        write_ifd(&mut io, &classic, 8, &bad_slong8, 0, false, &mut tracker),
        Err(TiffError::InvalidTagValue { .. })
    ));

    // Valid SLong8 / Long8 / Ifd8 downcast in Classic TIFF + multi-element SubIFD out-of-line
    let mut ok_tags = BTreeMap::new();
    ok_tags.insert(TIFFTAG_SUBIFD as u16, TagValue::Long8(vec![100, 200]));
    ok_tags.insert(65000, TagValue::SLong8(vec![-42]));
    let w = write_ifd(&mut io, &classic, 8, &ok_tags, 0, false, &mut tracker).unwrap();
    assert!(w.subifd_array_offset.is_some());
    assert!(w.subifd_array_offset.unwrap() >= w.next_ifd_ptr_offset + 4);

    // Classic TIFF IFD entry count > u16::MAX (65536 entries) rejected
    let mut too_many = BTreeMap::new();
    for k in 0..=u16::MAX {
        too_many.insert(k, TagValue::Short(vec![1]));
    }
    assert!(matches!(
        write_ifd(&mut io, &classic, 8, &too_many, 0, false, &mut tracker),
        Err(TiffError::InvalidIfd(_))
    ));
}

#[test]
fn test_cycle_tracker_loop_and_depth_cap() {
    let mut tracker = CycleTracker::default();
    assert_eq!(tracker.max_dir_count(), TIFF_MAX_DIR_COUNT);
    assert!(tracker.is_empty());

    tracker.set_max_dir_count(2);
    let diag = VecDiagnosticHandler::new();

    tracker.record_visit(0, 8, &diag).unwrap();
    assert!(tracker.contains(8));
    assert_eq!(tracker.len(), 1);
    tracker.record_visit(1, 64, &diag).unwrap();

    // Loop back to directory 0 at offset 8
    let err = tracker.record_visit(2, 8, &diag).unwrap_err();
    assert_eq!(err, TiffError::IfdLoop { dir_index: 0, offset: 8 });
    let warnings = diag.warnings();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].fmt, FMT_IFD_LOOP);
    assert_eq!(
        warnings[0].args,
        vec![
            DiagArg::I32(2),
            DiagArg::U32(0),
            DiagArg::U64(8),
            DiagArg::U64(8),
        ]
    );

    // Depth cap reached (visited.len() == 2 >= max_dir_count 2)
    assert!(matches!(
        tracker.record_visit(2, 128, &diag),
        Err(TiffError::InvalidIfd(_))
    ));

    tracker.remove(8);
    assert!(!tracker.contains(8));
    tracker.clear();
    assert!(tracker.is_empty());
}

#[derive(Clone)]
struct FaultIo {
    inner: MemoryIo,
    reads: usize,
    writes: usize,
    sizes: usize,
    fail_read_on: Option<usize>,
    fail_write_on: Option<usize>,
    fail_size_on: Option<usize>,
}

impl FaultIo {
    fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            inner: MemoryIo::from_vec(bytes.to_vec(), "fault"),
            reads: 0,
            writes: 0,
            sizes: 0,
            fail_read_on: None,
            fail_write_on: None,
            fail_size_on: None,
        }
    }

    fn reset(&mut self, fail_read_on: Option<usize>, fail_write_on: Option<usize>, fail_size_on: Option<usize>) {
        self.reads = 0;
        self.writes = 0;
        self.sizes = 0;
        self.fail_read_on = fail_read_on;
        self.fail_write_on = fail_write_on;
        self.fail_size_on = fail_size_on;
    }
}

impl crate::stream::TiffIo for FaultIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        let idx = self.reads;
        self.reads += 1;
        if self.fail_read_on == Some(idx) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "injected read fault".into(),
            });
        }
        self.inner.read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        let idx = self.writes;
        self.writes += 1;
        if self.fail_write_on == Some(idx) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "injected write fault".into(),
            });
        }
        self.inner.write_at(offset, buf)
    }

    fn size(&mut self) -> TiffResult<u64> {
        let idx = self.sizes;
        self.sizes += 1;
        if self.fail_size_on == Some(idx) {
            return Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "injected size fault".into(),
            });
        }
        self.inner.size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.inner.flush()
    }
}

#[test]
fn test_ifd_io_fault_injection_and_boundary_errors() {
    let classic = TiffHeader::classic(Endian::Little, 8);
    let big = TiffHeader::big_tiff(Endian::Big, 16);
    let mut tracker = AllocTracker::new(&OpenOptions::default());
    let diag = NoopDiagnosticHandler;

    let mut tags = BTreeMap::new();
    tags.insert(TIFFTAG_IMAGEWIDTH as u16, TagValue::Long(vec![64]));
    tags.insert(TIFFTAG_SOFTWARE as u16, TagValue::Ascii(b"abcd\0".to_vec())); // 5 bytes -> odd padding
    tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![100, 200, 300]));
    tags.insert(TIFFTAG_STRIPBYTECOUNTS as u16, TagValue::Long(vec![10, 20, 30]));
    tags.insert(TIFFTAG_SUBIFD as u16, TagValue::Ifd(vec![0, 0]));

    for (hdr, start_off) in [(classic, 8_u64), (big, 16_u64)] {
        let mut base = FaultIo::from_bytes(&[]);
        hdr.write_to(&mut base).unwrap();
        let written = write_ifd(&mut base, &hdr, start_off, &tags, 0, true, &mut tracker).unwrap();

        // Sweep write faults across write_ifd (deferred=false vs true) and patch helpers
        let mut non_def = tags.clone();
        non_def.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![500]));
        for fail_idx in 0..=12 {
            let mut fio = FaultIo::from_bytes(base.inner.as_slice());
            fio.reset(None, Some(fail_idx), None);
            let _ = write_ifd(&mut fio, &hdr, start_off, &non_def, 0, false, &mut tracker);

            fio.reset(None, Some(fail_idx), None);
            let patch = written.deferred_strile_patches[0].clone();
            let _ = patch_strile_array(&mut fio, &hdr, &patch, &[111, 222, 333], written.end_offset, &mut tracker);

            fio.reset(None, Some(fail_idx), None);
            let inline_patch = DeferredStrilePatch {
                tag: TIFFTAG_STRIPOFFSETS as u16,
                entry_offset: patch.entry_offset,
                data_type: patch.data_type,
                count: 1,
            };
            let _ = patch_strile_array(&mut fio, &hdr, &inline_patch, &[777], written.end_offset, &mut tracker);

            fio.reset(None, Some(fail_idx), None);
            let _ = patch_next_ifd_pointer(&mut fio, &hdr, written.next_ifd_ptr_offset, 128);
        }

        // Now patch strile arrays cleanly for reading
        let end1 = patch_strile_array(
            &mut base,
            &hdr,
            &written.deferred_strile_patches[0],
            &[1000, 2000, 3000],
            written.end_offset,
            &mut tracker,
        )
        .unwrap();
        let _end2 = patch_strile_array(
            &mut base,
            &hdr,
            &written.deferred_strile_patches[1],
            &[10, 20, 30],
            end1,
            &mut tracker,
        )
        .unwrap();

        let disk_bytes = base.inner.as_slice().to_vec();
        let mut reg = FieldRegistry::standard();
        let lazy_mode = OpenMode::parse("rO").unwrap();
        let eager_mode = OpenMode::parse("r").unwrap();
        let opts = OpenOptions::default();

        let mut parsed_lazy = read_ifd(
            &mut FaultIo::from_bytes(&disk_bytes),
            &hdr,
            written.ifd_offset,
            &opts,
            &lazy_mode,
            &mut reg,
            &mut tracker,
            &diag,
        )
        .unwrap();
        let loc_out = parsed_lazy.strile_offsets_loc.clone().unwrap();

        // Sweep read & size faults across read_ifd, peek_ifd_header, read_element_at, load_all, lookup_with_err
        for fail_idx in 0..=20 {
            let mut fio = FaultIo::from_bytes(&disk_bytes);
            fio.reset(Some(fail_idx), None, None);
            let _ = read_ifd(&mut fio, &hdr, written.ifd_offset, &opts, &eager_mode, &mut reg, &mut tracker, &diag);

            fio.reset(None, None, Some(fail_idx));
            let _ = read_ifd(&mut fio, &hdr, written.ifd_offset, &opts, &eager_mode, &mut reg, &mut tracker, &diag);

            fio.reset(Some(fail_idx), None, None);
            let _ = peek_ifd_header(&mut fio, &hdr, written.ifd_offset);

            fio.reset(Some(fail_idx), None, None);
            let _ = loc_out.read_element_at(1, &mut fio, hdr.endian);

            fio.reset(Some(fail_idx), None, None);
            let _ = loc_out.load_all(&mut fio, hdr.endian, &mut tracker);

            fio.reset(None, None, Some(fail_idx));
            let _ = loc_out.load_all(&mut fio, hdr.endian, &mut tracker);

            fio.reset(Some(fail_idx), None, None);
            let _ = parsed_lazy.get_strile_offset_with_err(1, &mut fio, hdr.endian, &mut tracker);
        }
    }

    // Inline StrileArrayLocation read + fault/decode error + AllocTracker limits
    let bad_loc = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Ascii,
        count: 1,
        inline_or_offset: 0,
        is_inline: true,
        inline_bytes: [b'a', 0, 0, 0, 0, 0, 0, 0],
        data_offset: 0,
    };
    let mut mem = MemoryIo::from_vec(vec![0; 64], "mem");
    assert!(bad_loc.read_element_at(0, &mut mem, Endian::Little).is_err());
    assert!(bad_loc.load_all(&mut mem, Endian::Little, &mut tracker).is_err());
    assert!(bad_loc
        .lookup_with_err(0, &mut None, true, &mut mem, Endian::Little, &mut tracker)
        .is_err());

    let inline_short_loc = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Short,
        count: 2,
        inline_or_offset: 0,
        is_inline: true,
        inline_bytes: [1, 0, 2, 0, 0, 0, 0, 0],
        data_offset: 0,
    };
    let out_short_loc = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Short,
        count: 4,
        inline_or_offset: 8,
        is_inline: false,
        inline_bytes: [0; 8],
        data_offset: 8,
    };
    let mut tiny_tracker = AllocTracker::new(&OpenOptions {
        max_single_mem_alloc: 4,
        ..OpenOptions::default()
    });
    assert!(inline_short_loc.load_all(&mut mem, Endian::Little, &mut tiny_tracker).is_err());
    assert!(out_short_loc.load_all(&mut mem, Endian::Little, &mut tiny_tracker).is_err());

    // normalize_value_for_disk edge cases
    assert!(normalize_value_for_disk(
        TIFFTAG_SUBIFD as u16,
        &TagValue::Ifd8(vec![u64::from(u32::MAX) + 1]),
        false
    )
    .is_err());
    assert!(normalize_value_for_disk(
        TIFFTAG_SUBIFD as u16,
        &TagValue::Long8(vec![u64::from(u32::MAX) + 1]),
        false
    )
    .is_err());
    assert!(normalize_value_for_disk(
        TIFFTAG_STRIPOFFSETS as u16,
        &TagValue::Long8(vec![u64::from(u32::MAX) + 1]),
        false
    )
    .is_err());
    assert!(matches!(
        normalize_value_for_disk(TIFFTAG_SUBIFD as u16, &TagValue::Byte(vec![1]), true).unwrap(),
        std::borrow::Cow::Borrowed(_)
    ));
    assert_eq!(
        normalize_value_for_disk(TIFFTAG_EXIFIFD as u16, &TagValue::Long(vec![100]), true)
            .unwrap()
            .into_owned(),
        TagValue::Long8(vec![100])
    );
    assert!(matches!(
        normalize_value_for_disk(TIFFTAG_EXIFIFD as u16, &TagValue::Byte(vec![1]), true).unwrap(),
        std::borrow::Cow::Borrowed(_)
    ));

    // Classic 4 GiB offset bounds + write tracker limits
    assert!(matches!(
        patch_next_ifd_pointer(&mut mem, &classic, CLASSIC_MAX_OFFSET, 10),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(matches!(
        patch_ifd_entry_in_place(&mut mem, &classic, CLASSIC_MAX_OFFSET, TiffDataType::Long, 1, &[1, 0, 0, 0]),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    let cl_patch = DeferredStrilePatch {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        entry_offset: 10,
        data_type: TiffDataType::Long,
        count: 2,
    };
    assert!(matches!(
        patch_strile_array(&mut mem, &classic, &cl_patch, &[1, 2], CLASSIC_MAX_OFFSET - 2, &mut tracker),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(matches!(
        write_ifd(&mut mem, &classic, CLASSIC_MAX_OFFSET, &tags, 0, false, &mut tracker),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(matches!(
        write_ifd(&mut mem, &classic, 8, &tags, CLASSIC_MAX_OFFSET + 1, false, &mut tracker),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));
    assert!(matches!(
        write_ifd(&mut mem, &classic, 8, &tags, 0, false, &mut tiny_tracker),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Corrupt strile entry on disk with field_type = Byte (valid integer type per check_type, invalid strile width)
    let mut bad_io = MemoryIo::new("bad_strile");
    classic.write_to(&mut bad_io).unwrap();
    let mut bad_strile_buf = bad_io.as_slice().to_vec();
    bad_strile_buf.extend_from_slice(&1_u16.to_le_bytes()); // 1 entry
    bad_strile_buf.extend_from_slice(&(TIFFTAG_STRIPOFFSETS as u16).to_le_bytes());
    bad_strile_buf.extend_from_slice(&(TiffDataType::Byte.as_u16()).to_le_bytes());
    bad_strile_buf.extend_from_slice(&1_u32.to_le_bytes());
    bad_strile_buf.extend_from_slice(&[7, 0, 0, 0]);
    bad_strile_buf.extend_from_slice(&0_u32.to_le_bytes());
    let mut bad_io = MemoryIo::from_vec(bad_strile_buf, "bad_strile_2");
    let mut reg = FieldRegistry::standard();
    assert!(read_ifd(
        &mut bad_io,
        &classic,
        8,
        &OpenOptions::default(),
        &OpenMode::parse("r").unwrap(),
        &mut reg,
        &mut tracker,
        &diag,
    )
    .is_err());

    // Overflow & 4 GiB header bounds in StrileArrayLocation, peek_ifd_header, parse_ifd_entries, write_ifd
    let overflow_loc = StrileArrayLocation {
        tag: TIFFTAG_STRIPOFFSETS as u16,
        data_type: TiffDataType::Long8,
        count: u64::MAX,
        inline_or_offset: u64::MAX - 2,
        is_inline: false,
        inline_bytes: [0; 8],
        data_offset: u64::MAX - 2,
    };
    assert!(overflow_loc.read_element_at(u64::MAX / 4, &mut bad_io, Endian::Little).is_err());
    let overflow_loc2 = StrileArrayLocation {
        count: 4,
        ..overflow_loc.clone()
    };
    assert!(overflow_loc2.read_element_at(2, &mut bad_io, Endian::Little).is_err());
    assert!(overflow_loc.load_all(&mut bad_io, Endian::Little, &mut tracker).is_err());
    let mul_ovf_loc = StrileArrayLocation {
        count: (isize::MAX as u64 / 4) + 1,
        ..overflow_loc.clone()
    };
    assert!(mul_ovf_loc.load_all(&mut bad_io, Endian::Little, &mut tracker).is_err());
    assert!(overflow_loc2.load_all(&mut bad_io, Endian::Little, &mut tracker).is_err());

    assert!(matches!(
        peek_ifd_header(&mut bad_io, &big, u64::MAX),
        Err(TiffError::IntegerOverflow { .. })
    ));

    // HugeSizeIo: returns u64::MAX for size() and maps a tiny window near base without allocating 4 GiB
    struct HugeSizeIo {
        base: u64,
        data: Vec<u8>,
    }
    impl crate::stream::TiffIo for HugeSizeIo {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            let rel = offset.saturating_sub(self.base) as usize;
            if offset < self.base || rel >= self.data.len() {
                return Ok(0);
            }
            let n = (self.data.len() - rel).min(buf.len());
            buf[..n].copy_from_slice(&self.data[rel..rel + n]);
            Ok(n)
        }
        fn write_at(&mut self, _offset: u64, buf: &[u8]) -> TiffResult<usize> {
            Ok(buf.len())
        }
        fn size(&mut self) -> TiffResult<u64> {
            Ok(u64::MAX)
        }
        fn flush(&mut self) -> TiffResult<()> {
            Ok(())
        }
    }

    let mut huge_io = HugeSizeIo {
        base: CLASSIC_MAX_OFFSET - 4,
        data: 1_u16.to_le_bytes().to_vec(),
    };
    assert!(matches!(
        peek_ifd_header(&mut huge_io, &classic, CLASSIC_MAX_OFFSET - 4),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));

    // Write Classic IFD at CLASSIC_MAX_OFFSET - 11 -> align_even gives CLASSIC_MAX_OFFSET - 10, table_end > CLASSIC_MAX_OFFSET
    let one_tag = BTreeMap::from([(TIFFTAG_IMAGEWIDTH as u16, TagValue::Short(vec![8]))]);
    assert!(matches!(
        write_ifd(&mut huge_io, &classic, CLASSIC_MAX_OFFSET - 11, &one_tag, 0, false, &mut tracker),
        Err(TiffError::MaxFileSizeExceeded { .. })
    ));

    // Out-of-line entry offset + byte_len overflow & tight AllocTracker limits on parse_ifd_entries
    let mut ovf_ifd_buf = Vec::new();
    let mut hdr_mem = MemoryIo::new("h");
    big.write_to(&mut hdr_mem).unwrap();
    ovf_ifd_buf.extend_from_slice(hdr_mem.as_slice()); // 16 bytes
    ovf_ifd_buf.extend_from_slice(&1_u64.to_be_bytes());
    ovf_ifd_buf.extend_from_slice(&(TIFFTAG_STRIPOFFSETS as u16).to_be_bytes());
    ovf_ifd_buf.extend_from_slice(&(TiffDataType::Long8.as_u16()).to_be_bytes());
    ovf_ifd_buf.extend_from_slice(&2_u64.to_be_bytes());
    ovf_ifd_buf.extend_from_slice(&(u64::MAX - 4).to_be_bytes());
    ovf_ifd_buf.extend_from_slice(&0_u64.to_be_bytes());
    let mut ovf_io = MemoryIo::from_vec(ovf_ifd_buf, "ovf_ifd");
    assert!(read_ifd(
        &mut ovf_io,
        &big,
        16,
        &OpenOptions::default(),
        &OpenMode::parse("r").unwrap(),
        &mut reg,
        &mut tracker,
        &diag,
    )
    .is_err());

    // Valid Classic IFD with 1 inline Ascii + 1 out-of-line Long array -> test single=16 and cumulated limits
    let mut mem_two = MemoryIo::new("two");
    classic.write_to(&mut mem_two).unwrap();
    let mut two_tags = BTreeMap::new();
    two_tags.insert(TIFFTAG_SOFTWARE as u16, TagValue::Ascii(b"abc\0".to_vec())); // inline 4B
    two_tags.insert(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![1, 2, 3, 4, 5])); // 20B out-of-line
    write_ifd(&mut mem_two, &classic, 8, &two_tags, 0, false, &mut tracker).unwrap();
    let two_bytes = mem_two.as_slice().to_vec();

    // raw_table = 24B, out-of-line raw = 20B -> single_limit=24 allows raw_table(24)? No, single_limit=24 >= 24;
    // try cumulated_mem_alloc = 26 -> table(24) passes, inline Software decode_bytes(4) hits 28 > 26!
    let mut t_cum = AllocTracker::new(&OpenOptions {
        max_cumulated_mem_alloc: 26,
        ..OpenOptions::default()
    });
    assert!(matches!(
        read_ifd(
            &mut MemoryIo::from_vec(two_bytes.clone(), "t1"),
            &classic,
            8,
            &OpenOptions::default(),
            &OpenMode::parse("r").unwrap(),
            &mut reg,
            &mut t_cum,
            &diag,
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Single limit = 24 allows 24B table and 20B? Use single_limit=14 on 1-entry 20B out-of-line tag
    let mut mem_one = MemoryIo::new("one");
    classic.write_to(&mut mem_one).unwrap();
    let one_big = BTreeMap::from([(TIFFTAG_STRIPOFFSETS as u16, TagValue::Long(vec![1, 2, 3, 4, 5]))]);
    write_ifd(&mut mem_one, &classic, 8, &one_big, 0, false, &mut tracker).unwrap();
    let mut t_single = AllocTracker::new(&OpenOptions {
        max_single_mem_alloc: 16,
        ..OpenOptions::default()
    });
    assert!(matches!(
        read_ifd(
            &mut MemoryIo::from_vec(mem_one.as_slice().to_vec(), "t2"),
            &classic,
            8,
            &OpenOptions::default(),
            &OpenMode::parse("r").unwrap(),
            &mut reg,
            &mut t_single,
            &diag,
        ),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
}

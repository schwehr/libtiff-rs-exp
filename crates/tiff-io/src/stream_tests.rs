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
use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tiff_core::error::DiagArg;

fn temp_test_path(tag: &str) -> std::path::PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "libtiff_rs_io_test_{}_{}_{}_{}.tif",
        tag,
        std::process::id(),
        nanos,
        n
    ))
}

#[test]
fn test_open_access_predicates() {
    assert!(!OpenAccess::Read.allows_write());
    assert!(OpenAccess::Read.is_read_only());
    assert!(!OpenAccess::Read.is_create());
    assert!(!OpenAccess::Read.is_truncate());
    assert_eq!(OpenAccess::Read.posix_open_mode(), 0);

    assert!(OpenAccess::ReadWrite.allows_write());
    assert!(!OpenAccess::ReadWrite.is_read_only());
    assert!(!OpenAccess::ReadWrite.is_create());
    assert!(!OpenAccess::ReadWrite.is_truncate());
    assert_eq!(OpenAccess::ReadWrite.posix_open_mode(), 2);

    assert!(OpenAccess::WriteTruncate.allows_write());
    assert!(!OpenAccess::WriteTruncate.is_read_only());
    assert!(OpenAccess::WriteTruncate.is_create());
    assert!(OpenAccess::WriteTruncate.is_truncate());
    assert_eq!(OpenAccess::WriteTruncate.posix_open_mode(), 2);

    assert!(OpenAccess::Append.allows_write());
    assert!(!OpenAccess::Append.is_read_only());
    assert!(OpenAccess::Append.is_create());
    assert!(!OpenAccess::Append.is_truncate());
    assert_eq!(OpenAccess::Append.posix_open_mode(), 2);
}

#[test]
fn test_open_mode_parse_valid_and_canonical() {
    let r = OpenMode::parse("r").unwrap();
    assert_eq!(r.access, OpenAccess::Read);
    assert_eq!(r.endian_override, None);
    assert_eq!(r.format_override, None);
    assert_eq!(r.fill_order, ModeFillOrder::Msb2Lsb);
    assert_eq!(r.fill_order.as_tag_value(), FILLORDER_MSB2LSB);
    assert!(!r.deprecated_host_fill_order);
    assert!(!r.fill_order_h_deprecated());
    assert!(r.allow_mmap);
    assert!(r.strip_chop);
    assert!(!r.header_only);
    assert!(!r.defer_strile_load);
    assert!(!r.lazy_strile_load);
    assert!(!r.creates_big_tiff());
    assert_eq!(r.as_canonical_mode_flags(), "r");
    assert_eq!(r.to_string(), "r");

    let r_plus = "r+".parse::<OpenMode>().unwrap();
    assert_eq!(r_plus.access, OpenAccess::ReadWrite);
    assert!(!r_plus.allow_mmap);
    assert!(r_plus.strip_chop);
    assert_eq!(r_plus.as_canonical_mode_flags(), "r+");

    let w8b = OpenMode::parse("w+8bLhD").unwrap();
    assert_eq!(w8b.access, OpenAccess::WriteTruncate);
    assert_eq!(w8b.endian_override, Some(ModeEndianOverride::Big));
    assert_eq!(w8b.format_override, Some(ModeFormatOverride::BigTiff));
    assert_eq!(w8b.fill_order, ModeFillOrder::Lsb2Msb);
    assert_eq!(w8b.fill_order.as_tag_value(), FILLORDER_LSB2MSB);
    assert!(!w8b.strip_chop);
    assert!(w8b.header_only);
    assert!(w8b.defer_strile_load);
    assert!(!w8b.lazy_strile_load);
    assert!(w8b.creates_big_tiff());
    assert_eq!(w8b.as_canonical_mode_flags(), "wb8hLD");
    assert_eq!(OpenMode::parse(&w8b.as_canonical_mode_flags()).unwrap(), w8b);

    let a4l = OpenMode::parse("a+4lHB").unwrap();
    assert_eq!(a4l.access, OpenAccess::Append);
    assert_eq!(a4l.endian_override, Some(ModeEndianOverride::Little));
    assert_eq!(a4l.format_override, Some(ModeFormatOverride::Classic));
    assert_eq!(a4l.fill_order, ModeFillOrder::Msb2Lsb);
    assert!(a4l.deprecated_host_fill_order);
    assert!(a4l.fill_order_h_deprecated());
    assert!(!a4l.strip_chop);
    assert!(!a4l.creates_big_tiff());
    assert_eq!(a4l.as_canonical_mode_flags(), "al4");

    let r_all = OpenMode::parse("rmcO").unwrap();
    assert!(!r_all.allow_mmap);
    assert!(!r_all.strip_chop);
    assert!(r_all.defer_strile_load);
    assert!(r_all.lazy_strile_load);
    assert_eq!(r_all.as_canonical_mode_flags(), "rmcO");
    assert_eq!(
        OpenMode::parse(&r_all.as_canonical_mode_flags()).unwrap(),
        r_all
    );

    let r_mc = OpenMode::parse("rMC").unwrap();
    assert!(r_mc.allow_mmap);
    assert!(r_mc.strip_chop);
    assert_eq!(r_mc.as_canonical_mode_flags(), "r");

    // 'O' in write mode is ignored matching TIFFClientOpen O_RDONLY gate.
    let w_o = OpenMode::parse("wO").unwrap();
    assert!(!w_o.lazy_strile_load);
    assert!(!w_o.defer_strile_load);
    assert!(!w_o.strip_chop);
    assert_eq!(w_o.as_canonical_mode_flags(), "w");

    let r_d = OpenMode::parse("rD").unwrap();
    assert!(r_d.defer_strile_load);
    assert!(!r_d.lazy_strile_load);
    assert_eq!(r_d.as_canonical_mode_flags(), "rD");

    // Liberal LibTIFF 4.7.2 mode strings and precedence rules.
    let rb_plus = OpenMode::parse("rb+").unwrap();
    assert_eq!(rb_plus.access, OpenAccess::Read);
    assert_eq!(rb_plus.endian_override, Some(ModeEndianOverride::Big));
    assert!(rb_plus.strip_chop);

    for benign in ["rx", "rt", "rw", "r?"] {
        let parsed = OpenMode::parse(benign).unwrap();
        assert_eq!(parsed.access, OpenAccess::Read);
        assert!(parsed.strip_chop);
    }
    let r_plus_plus = OpenMode::parse("r++").unwrap();
    assert_eq!(r_plus_plus.access, OpenAccess::ReadWrite);
    assert!(r_plus_plus.strip_chop);

    let rlb = OpenMode::parse("rlb").unwrap();
    assert_eq!(rlb.endian_override, Some(ModeEndianOverride::Big));
    let rbl = OpenMode::parse("rbl").unwrap();
    assert_eq!(rbl.endian_override, Some(ModeEndianOverride::Big));
    let wbl = OpenMode::parse("wbl").unwrap();
    assert_eq!(wbl.access, OpenAccess::WriteTruncate);
    assert_eq!(wbl.endian_override, Some(ModeEndianOverride::Big));
    assert!(!wbl.strip_chop);

    let wb_plus = OpenMode::parse("wb+").unwrap();
    assert_eq!(wb_plus.access, OpenAccess::WriteTruncate);
    assert_eq!(wb_plus.endian_override, Some(ModeEndianOverride::Big));
    assert!(!wb_plus.strip_chop);
    let wx = OpenMode::parse("wx").unwrap();
    assert_eq!(wx.access, OpenAccess::WriteTruncate);
    assert!(!wx.strip_chop);

    assert!(OpenMode::parse("w48").unwrap().creates_big_tiff());
    assert!(OpenMode::parse("w84").unwrap().creates_big_tiff());
    assert!(!OpenMode::parse("w4").unwrap().creates_big_tiff());

    let rc_c = OpenMode::parse("rcC").unwrap();
    assert!(rc_c.strip_chop);
    let r_cc = OpenMode::parse("rCc").unwrap();
    assert!(!r_cc.strip_chop);
    let rm_m = OpenMode::parse("rmM").unwrap();
    assert!(rm_m.allow_mmap);
    let r_mm = OpenMode::parse("rMm").unwrap();
    assert!(!r_mm.allow_mmap);

    // 'c'/'C'/'m'/'M' on w/a/r+ match upstream O_RDONLY gate and default strip_chop/allow_mmap.
    assert!(!OpenMode::parse("wc").unwrap().strip_chop);
    assert!(!OpenMode::parse("wC").unwrap().strip_chop);
    assert!(!OpenMode::parse("wm").unwrap().allow_mmap);
    assert!(!OpenMode::parse("wM").unwrap().allow_mmap);
    assert!(!OpenMode::parse("ac").unwrap().strip_chop);
    assert!(!OpenMode::parse("aC").unwrap().strip_chop);
    assert!(!OpenMode::parse("am").unwrap().allow_mmap);
    assert!(!OpenMode::parse("aM").unwrap().allow_mmap);
    assert!(OpenMode::parse("r+c").unwrap().strip_chop);
    assert!(OpenMode::parse("r+C").unwrap().strip_chop);

    let r_hl = OpenMode::parse("rHL").unwrap();
    assert_eq!(r_hl.fill_order, ModeFillOrder::Lsb2Msb);
    assert!(r_hl.fill_order_h_deprecated());
    let r_lh = OpenMode::parse("rLH").unwrap();
    assert_eq!(r_lh.fill_order, ModeFillOrder::Msb2Lsb);
    assert!(r_lh.fill_order_h_deprecated());

    // Upstream 'H' deprecation warning helper.
    let diag = VecDiagnosticHandler::new();
    r.emit_mode_warnings("ok.tif", &diag);
    assert!(diag.is_empty());
    r_hl.emit_mode_warnings("legacy.tif", &diag);
    let warnings = diag.warnings();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].module.as_ref(), "legacy.tif");
    assert_eq!(
        warnings[0].fmt,
        "H(ost) mode is deprecated. Since libtiff 4.5.1, it is an alias of 'B' / FILLORDER_MSB2LSB."
    );
    assert!(warnings[0].args.is_empty());
}

#[test]
fn test_open_mode_parse_invalid_and_conflicts() {
    for bad in ["", "x", "z+", "\u{00e9}"] {
        let err = OpenMode::parse(bad).unwrap_err();
        match err {
            TiffError::Diagnostic(d) => {
                assert!(!d.is_warning);
                assert_eq!(d.module.as_ref(), "TIFFOpen");
                assert_eq!(d.fmt, "\"%s\": Bad mode");
                assert_eq!(d.args, vec![DiagArg::Str(bad.to_owned())]);
            }
            other => panic!("expected Diagnostic Bad mode for '{bad}', got {other:?}"),
        }
    }
}

#[test]
fn test_memory_io_and_tiff_io_defaults() {
    let mut mem = MemoryIo::new("mem.tif");
    assert_eq!(mem.name(), "mem.tif");
    assert_eq!(mem.access(), OpenAccess::ReadWrite);
    assert_eq!(mem.size().unwrap(), 0);
    mem.flush().unwrap();

    // Empty read/write are no-ops.
    assert_eq!(mem.read_at(0, &mut []).unwrap(), 0);
    assert_eq!(mem.write_at(10, &[]).unwrap(), 0);
    mem.read_exact_at(0, &mut []).unwrap();
    mem.write_all_at(0, &[]).unwrap();

    // Sparse grow write and append.
    mem.write_all_at(4, b"TIFF").unwrap();
    assert_eq!(mem.as_slice(), b"\0\0\0\0TIFF");
    assert_eq!(mem.size().unwrap(), 8);
    let appended_at = mem.append(b"!!").unwrap();
    assert_eq!(appended_at, 8);
    assert_eq!(mem.as_slice(), b"\0\0\0\0TIFF!!");

    let mut buf = [0_u8; 4];
    mem.read_exact_at(4, &mut buf).unwrap();
    assert_eq!(&buf, b"TIFF");
    assert_eq!(mem.read_at(100, &mut buf).unwrap(), 0);

    // Truncate shrink and grow, plus overflow / OOM checks.
    mem.truncate(6).unwrap();
    assert_eq!(mem.as_slice(), b"\0\0\0\0TI");
    mem.truncate(9).unwrap();
    assert_eq!(mem.as_slice(), b"\0\0\0\0TI\0\0\0");
    assert!(matches!(
        mem.truncate(u64::MAX),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        mem.truncate(isize::MAX as u64),
        Err(TiffError::OutOfMemory { .. })
    ));
    assert!(matches!(
        mem.write_at(u64::MAX, b"x"),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        mem.write_at(isize::MAX as u64, b"x"),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        mem.write_at((isize::MAX as u64) - 4, b"x"),
        Err(TiffError::OutOfMemory { .. })
    ));

    // EOF error on read_exact_at past end.
    let mut big = [0_u8; 16];
    let err = mem.read_exact_at(5, &mut big).unwrap_err();
    assert!(matches!(
        err,
        TiffError::Io {
            kind: io::ErrorKind::UnexpectedEof,
            ..
        }
    ));

    // Read-only MemoryIo and with_access(WriteTruncate).
    let raw = mem.into_vec();
    let mut ro = MemoryIo::read_only(raw.clone(), "ro");
    assert_eq!(ro.access(), OpenAccess::Read);
    assert!(matches!(
        ro.write_at(0, b"a"),
        Err(TiffError::Io {
            kind: io::ErrorKind::PermissionDenied,
            ..
        })
    ));
    assert!(matches!(
        ro.truncate(1),
        Err(TiffError::Io {
            kind: io::ErrorKind::PermissionDenied,
            ..
        })
    ));
    assert!(matches!(
        ro.append(b"x"),
        Err(TiffError::Io {
            kind: io::ErrorKind::PermissionDenied,
            ..
        })
    ));
    assert_eq!(ro.seek_end().unwrap(), raw.len() as u64);

    let mut non_trunc = MemoryIo::with_access(raw.clone(), "rw_keep", OpenAccess::ReadWrite);
    assert_eq!(non_trunc.as_slice(), raw.as_slice());
    assert_eq!(non_trunc.seek_end().unwrap(), raw.len() as u64);
    let append_keep = MemoryIo::with_access(raw.clone(), "app_keep", OpenAccess::Append);
    assert_eq!(append_keep.as_slice(), raw.as_slice());

    let trunc = MemoryIo::with_access(raw, "trunc", OpenAccess::WriteTruncate);
    assert!(trunc.as_slice().is_empty());

    let mut from_v = MemoryIo::from_vec(vec![1, 2, 3], "vec");
    assert_eq!(from_v.size().unwrap(), 3);
}

#[test]
fn test_memory_io_write_at_paths_and_geometric_growth() {
    // 1. Append at EOF uses geometric growth (far fewer reallocs than append count).
    let mut mem = MemoryIo::new("geom.tif");
    let mut cap_changes = 0_usize;
    let mut prev_cap = mem.data.capacity();
    let chunk = [0xAB_u8; 32];
    for i in 0..512_u64 {
        let off = i * (chunk.len() as u64);
        assert_eq!(mem.write_at(off, &chunk).unwrap(), chunk.len());
        let cap = mem.data.capacity();
        if cap != prev_cap {
            cap_changes += 1;
            prev_cap = cap;
        }
    }
    assert_eq!(mem.size().unwrap(), 512 * 32);
    assert!(
        cap_changes <= 20,
        "expected amortized geometric capacity growth, observed {cap_changes} reallocations"
    );
    assert!(mem.as_slice().iter().all(|&b| b == 0xAB));

    // 2. Gap past EOF zero-fills only the gap and appends payload cleanly.
    let mut gap_io = MemoryIo::from_vec(vec![1, 2], "gap.tif");
    assert_eq!(gap_io.write_at(6, b"XYZ").unwrap(), 3);
    assert_eq!(gap_io.as_slice(), b"\x01\x02\0\0\0\0XYZ");

    // 3. Overwrite strictly within 0..len.
    assert_eq!(gap_io.write_at(2, b"ab").unwrap(), 2);
    assert_eq!(gap_io.as_slice(), b"\x01\x02ab\0\0XYZ");
    // Overwrite ending exactly at cur_len.
    assert_eq!(gap_io.write_at(7, b"yz").unwrap(), 2);
    assert_eq!(gap_io.as_slice(), b"\x01\x02ab\0\0Xyz");

    // 4. Overwrite starting within 0..len and extending past cur_len.
    assert_eq!(gap_io.write_at(7, b"12345").unwrap(), 5);
    assert_eq!(gap_io.as_slice(), b"\x01\x02ab\0\0X12345");

    // 5. OOM leaves existing bytes unmodified (atomic failure).
    let snapshot = gap_io.as_slice().to_vec();
    assert!(matches!(
        gap_io.write_at((isize::MAX as u64) - 8, b"oom"),
        Err(TiffError::OutOfMemory { .. })
    ));
    assert_eq!(gap_io.as_slice(), snapshot.as_slice());
}

struct StubChunkedIo {
    data: Vec<u8>,
    max_chunk: usize,
    oversize_read: bool,
    oversize_write: bool,
    zero_write: bool,
}

impl TiffIo for StubChunkedIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        if self.oversize_read {
            return Ok(buf.len() + 1);
        }
        let off = offset as usize;
        if off >= self.data.len() {
            return Ok(0);
        }
        let n = (self.data.len() - off).min(buf.len()).min(self.max_chunk);
        buf[..n].copy_from_slice(&self.data[off..off + n]);
        Ok(n)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        if self.oversize_write {
            return Ok(buf.len() + 1);
        }
        if self.zero_write {
            return Ok(0);
        }
        let off = offset as usize;
        let n = buf.len().min(self.max_chunk);
        if off + n > self.data.len() {
            self.data.resize(off + n, 0);
        }
        self.data[off..off + n].copy_from_slice(&buf[..n]);
        Ok(n)
    }

    fn size(&mut self) -> TiffResult<u64> {
        Ok(self.data.len() as u64)
    }

    fn flush(&mut self) -> TiffResult<()> {
        Ok(())
    }
}

#[test]
fn test_tiff_io_partial_loops_and_guards() {
    let mut io = StubChunkedIo {
        data: Vec::new(),
        max_chunk: 2,
        oversize_read: false,
        oversize_write: false,
        zero_write: false,
    };
    io.write_all_at(0, b"ABCDEFG").unwrap();
    assert_eq!(io.size().unwrap(), 7);
    assert_eq!(io.seek_end().unwrap(), 7);
    let mut out = [0_u8; 7];
    io.read_exact_at(0, &mut out).unwrap();
    assert_eq!(&out, b"ABCDEFG");

    io.zero_write = true;
    assert!(matches!(
        io.write_all_at(0, b"x"),
        Err(TiffError::Io {
            kind: io::ErrorKind::WriteZero,
            ..
        })
    ));
    io.zero_write = false;

    io.oversize_write = true;
    assert!(matches!(
        io.write_all_at(0, b"x"),
        Err(TiffError::Io {
            kind: io::ErrorKind::InvalidData,
            ..
        })
    ));
    io.oversize_write = false;

    io.oversize_read = true;
    assert!(matches!(
        io.read_exact_at(0, &mut out),
        Err(TiffError::Io {
            kind: io::ErrorKind::InvalidData,
            ..
        })
    ));
    io.oversize_read = false;

    // Offset u64::MAX overflow in read_exact_at_dyn / write_all_at_dyn.
    io.data = vec![1, 2, 3];
    struct MaxOffIo;
    impl TiffIo for MaxOffIo {
        fn read_at(&mut self, _: u64, _: &mut [u8]) -> TiffResult<usize> {
            Ok(1)
        }
        fn write_at(&mut self, _: u64, _: &[u8]) -> TiffResult<usize> {
            Ok(1)
        }
        fn size(&mut self) -> TiffResult<u64> {
            Ok(u64::MAX)
        }
        fn flush(&mut self) -> TiffResult<()> {
            Ok(())
        }
    }
    let mut max_io = MaxOffIo;
    assert!(matches!(
        max_io.read_exact_at(u64::MAX, &mut [0_u8; 2]),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert!(matches!(
        max_io.write_all_at(u64::MAX, b"ab"),
        Err(TiffError::IntegerOverflow { .. })
    ));
}

#[test]
fn test_file_io_and_fd_io_roundtrip() {
    let path = temp_test_path("file_fd");

    // WriteTruncate creates and writes.
    {
        let mut fio = FileIo::open(&path, OpenAccess::WriteTruncate).unwrap();
        assert_eq!(fio.access(), OpenAccess::WriteTruncate);
        assert_eq!(fio.name(), path.to_string_lossy());
        fio.write_all_at(0, b"II*\0\x08\0\0\0").unwrap();
        fio.flush().unwrap();
        assert_eq!(fio.size().unwrap(), 8);
        assert_eq!(fio.seek_end().unwrap(), 8);
        let cloned = fio.try_clone_file().unwrap();
        assert_eq!(cloned.metadata().unwrap().len(), 8);
    }

    // Append opens without O_APPEND so positional patching works!
    {
        let mut fio = FileIo::open_str(&path, "a").unwrap();
        fio.write_all_at(4, b"\x10\0\0\0").unwrap();
        fio.write_all_at(8, b"TAIL").unwrap();
        fio.flush().unwrap();
        let mut buf = [0_u8; 12];
        fio.read_exact_at(0, &mut buf).unwrap();
        assert_eq!(&buf, b"II*\0\x10\0\0\0TAIL");
    }

    // ReadWrite opens existing without truncation.
    {
        let mut fio = FileIo::open_str(&path, "r+").unwrap();
        fio.write_all_at(8, b"DONE").unwrap();
        let mut fd_io = fio.into_fd_io();
        fd_io.set_name("custom_fd");
        assert_eq!(fd_io.name(), "custom_fd");
        assert_eq!(fd_io.access(), OpenAccess::ReadWrite);
        assert_eq!(fd_io.file().metadata().unwrap().len(), 12);
        let mut buf = [0_u8; 4];
        fd_io.read_exact_at(8, &mut buf).unwrap();
        assert_eq!(&buf, b"DONE");
        let raw_file = fd_io.into_file();
        let mut fd2 = FdIo::from_file(raw_file, "fd2");
        assert_eq!(fd2.size().unwrap(), 12);
        assert_eq!(fd2.seek_end().unwrap(), 12);
    }

    // Read rejects writes cleanly.
    {
        let mut fio = FileIo::open(&path, OpenAccess::Read).unwrap();
        let mut buf = [0_u8; 4];
        fio.read_exact_at(0, &mut buf).unwrap();
        assert_eq!(&buf, b"II*\0");
        assert!(matches!(
            fio.write_at(0, b"XX"),
            Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                ..
            })
        ));
        fio.flush().unwrap();
    }

    // Nonexistent path & invalid open mode error paths.
    let missing = temp_test_path("missing");
    assert!(matches!(
        FileIo::open(&missing, OpenAccess::Read),
        Err(TiffError::Io {
            kind: io::ErrorKind::NotFound,
            ..
        })
    ));
    assert!(matches!(
        FileIo::open_str(&path, "invalid"),
        Err(TiffError::Diagnostic(_))
    ));

    let _ = std::fs::remove_file(&path);
}

#[test]
fn test_client_callback_io() {
    let backing = Arc::new(Mutex::new(Cursor::new(vec![0_u8; 0])));
    let closed_flag = Arc::new(AtomicBool::new(false));
    let seek_count = Arc::new(AtomicUsize::new(0));

    let b_r = Arc::clone(&backing);
    let b_w = Arc::clone(&backing);
    let b_s = Arc::clone(&backing);
    let b_z = Arc::clone(&backing);
    let c_f = Arc::clone(&closed_flag);
    let s_c = Arc::clone(&seek_count);

    let mut cio = ClientCallbackIo::from_closures(
        "cb_mem",
        move |buf| {
            let mut g = b_r.lock().unwrap();
            io::Read::read(&mut *g, buf).map_err(Into::into)
        },
        move |buf| {
            let mut g = b_w.lock().unwrap();
            io::Write::write(&mut *g, buf).map_err(Into::into)
        },
        move |off, origin| {
            s_c.fetch_add(1, Ordering::Relaxed);
            let mut g = b_s.lock().unwrap();
            let pos = match origin {
                SeekOrigin::Start => io::SeekFrom::Start(off),
                SeekOrigin::Current => io::SeekFrom::Current(off as i64),
                SeekOrigin::End => io::SeekFrom::End(off as i64),
            };
            io::Seek::seek(&mut *g, pos).map_err(Into::into)
        },
        move || {
            c_f.store(true, Ordering::Relaxed);
            Ok(())
        },
        move || {
            let g = b_z.lock().unwrap();
            Ok(g.get_ref().len() as u64)
        },
    );

    assert_eq!(cio.name(), "cb_mem");
    assert_eq!(cio.current_pos(), None);
    assert!(!cio.is_closed());
    assert!(format!("{cio:?}").contains("cb_mem"));

    // Empty read/write are no-ops without seeking.
    assert_eq!(cio.read_at(0, &mut []).unwrap(), 0);
    assert_eq!(cio.write_at(0, &[]).unwrap(), 0);
    assert_eq!(seek_count.load(Ordering::Relaxed), 0);

    // Mandatory seek before every non-empty write and read (no seek elision).
    cio.write_all_at(0, b"HELLO").unwrap();
    assert_eq!(cio.current_pos(), Some(5));
    assert_eq!(seek_count.load(Ordering::Relaxed), 1);

    cio.write_all_at(5, b"WORLD").unwrap();
    assert_eq!(cio.current_pos(), Some(10));
    assert_eq!(seek_count.load(Ordering::Relaxed), 2);

    assert_eq!(cio.size().unwrap(), 10);
    // size() resets pos_known so internal callback seeks cannot desync position tracking.
    assert_eq!(cio.current_pos(), None);
    assert_eq!(cio.seek_end().unwrap(), 10);
    assert_eq!(cio.current_pos(), Some(10));
    assert_eq!(seek_count.load(Ordering::Relaxed), 3);
    cio.flush().unwrap();

    let mut out = [0_u8; 5];
    cio.read_exact_at(0, &mut out).unwrap();
    assert_eq!(&out, b"HELLO");
    assert_eq!(cio.current_pos(), Some(5));
    cio.read_exact_at(5, &mut out).unwrap();
    assert_eq!(&out, b"WORLD");
    assert_eq!(seek_count.load(Ordering::Relaxed), 5);

    // Explicit close and idempotent second close, plus post-close errors.
    assert!(cio.is_close_armed());
    cio.close().unwrap();
    assert!(cio.is_closed());
    assert!(!cio.is_close_armed());
    assert!(closed_flag.load(Ordering::Relaxed));
    cio.close().unwrap();
    assert!(matches!(
        cio.read_at(0, &mut out),
        Err(TiffError::Io {
            kind: io::ErrorKind::BrokenPipe,
            ..
        })
    ));
    assert!(matches!(
        cio.write_at(0, b"a"),
        Err(TiffError::Io {
            kind: io::ErrorKind::BrokenPipe,
            ..
        })
    ));
    assert!(matches!(
        cio.size(),
        Err(TiffError::Io {
            kind: io::ErrorKind::BrokenPipe,
            ..
        })
    ));
    assert!(matches!(
        cio.seek_end(),
        Err(TiffError::Io {
            kind: io::ErrorKind::BrokenPipe,
            ..
        })
    ));
    assert!(matches!(
        cio.flush(),
        Err(TiffError::Io {
            kind: io::ErrorKind::BrokenPipe,
            ..
        })
    ));

    // disarm_close prevents Drop from invoking close callback (Stage 6 TIFFCleanup).
    let disarmed_closed = Arc::new(AtomicBool::new(false));
    let dc_flag = Arc::clone(&disarmed_closed);
    {
        let mut cio_disarmed = ClientCallbackIo::from_closures(
            "cb_disarmed",
            |_| Ok(0),
            |_| Ok(0),
            |off, _| Ok(off),
            move || {
                dc_flag.store(true, Ordering::Relaxed);
                Ok(())
            },
            || Ok(0),
        );
        assert!(cio_disarmed.is_close_armed());
        cio_disarmed.disarm_close();
        assert!(!cio_disarmed.is_close_armed());
    }
    assert!(!disarmed_closed.load(Ordering::Relaxed));

    // Callback panic leaves pos_known == false.
    let mut panic_io = ClientCallbackIo::from_closures(
        "cb_panic",
        |_| panic!("boom during read"),
        |_| panic!("boom during write"),
        |off, origin| Ok(if origin == SeekOrigin::End { 16 } else { off }),
        || Ok(()),
        || Ok(16),
    );
    assert_eq!(panic_io.seek_end().unwrap(), 16);
    assert_eq!(panic_io.current_pos(), Some(16));
    assert!(catch_unwind(AssertUnwindSafe(|| panic_io.read_at(0, &mut [0_u8; 2]))).is_err());
    assert_eq!(panic_io.current_pos(), None);
    assert_eq!(panic_io.seek_end().unwrap(), 16);
    assert!(catch_unwind(AssertUnwindSafe(|| panic_io.write_at(0, b"ab"))).is_err());
    assert_eq!(panic_io.current_pos(), None);

    // SeekOrigin Current / End direct coverage + Drop-triggered close.
    let drop_closed = Arc::new(AtomicBool::new(false));
    let dc = Arc::clone(&drop_closed);
    {
        let mut cio2 = ClientCallbackIo::from_closures(
            "cb_drop",
            |_buf| {
                Err(TiffError::Io {
                    kind: io::ErrorKind::Other,
                    message: "read err".into(),
                })
            },
            |_buf| Ok(999), // triggers oversize write guard
            |off, origin| match origin {
                SeekOrigin::Start => Ok(off + 1), // mismatch!
                SeekOrigin::Current | SeekOrigin::End => Ok(off),
            },
            move || {
                dc.store(true, Ordering::Relaxed);
                Ok(())
            },
            || Ok(0),
        );
        // Seek mismatch error.
        assert!(matches!(
            cio2.read_at(10, &mut out),
            Err(TiffError::Io {
                kind: io::ErrorKind::InvalidInput,
                ..
            })
        ));
    }
    assert!(drop_closed.load(Ordering::Relaxed));

    // Oversized read/write & inner error reset pos_known.
    let mut cio3 = ClientCallbackIo::from_closures(
        "cb_errs",
        |_| Ok(100),
        |_| {
            Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "write err".into(),
            })
        },
        |off, origin| {
            let _ = origin;
            Ok(off)
        },
        || Ok(()),
        || Ok(0),
    );
    assert!(matches!(
        cio3.read_at(0, &mut out),
        Err(TiffError::Io {
            kind: io::ErrorKind::InvalidData,
            ..
        })
    ));
    assert_eq!(cio3.current_pos(), None);
    assert!(cio3.write_at(0, b"a").is_err());
    assert_eq!(cio3.current_pos(), None);

    // Oversize write & read error paths.
    let mut cio4 = ClientCallbackIo::from_closures(
        "cb_errs2",
        |_| {
            Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "read fail".into(),
            })
        },
        |_| Ok(50),
        |off, _| Ok(off),
        || Ok(()),
        || Ok(0),
    );
    assert!(cio4.read_at(0, &mut out).is_err());
    assert!(matches!(
        cio4.write_at(0, b"a"),
        Err(TiffError::Io {
            kind: io::ErrorKind::InvalidData,
            ..
        })
    ));

    // Direct ClosureClientIo SeekOrigin::Current and SeekOrigin::End coverage + seek err + pos overflow.
    let mut raw_ops = ClosureClientIo::new(
        |_| Ok(0),
        |_| Ok(0),
        |off, origin| match origin {
            SeekOrigin::Start => Ok(off),
            SeekOrigin::Current => Ok(off + 1),
            SeekOrigin::End => Ok(off + 2),
        },
        || Ok(()),
        || Ok(0),
    );
    assert_eq!(raw_ops.seek(3, SeekOrigin::Current).unwrap(), 4);
    assert_eq!(raw_ops.seek(3, SeekOrigin::End).unwrap(), 5);

    let mut seek_err_io = ClientCallbackIo::from_closures(
        "seek_err",
        |_| Ok(1),
        |_| Ok(1),
        |_, _| {
            Err(TiffError::Io {
                kind: io::ErrorKind::Other,
                message: "seek fail".into(),
            })
        },
        || Ok(()),
        || Ok(0),
    );
    assert!(seek_err_io.read_at(0, &mut out).is_err());
    assert!(seek_err_io.write_at(0, b"a").is_err());
    assert!(seek_err_io.seek_end().is_err());
    assert_eq!(seek_err_io.current_pos(), None);

    let mut pos_ovf_io = ClientCallbackIo::from_closures(
        "pos_ovf",
        |_| Ok(1),
        |_| Ok(1),
        |off, _| Ok(off),
        || Ok(()),
        || Ok(u64::MAX),
    );
    assert!(matches!(
        pos_ovf_io.read_at(u64::MAX, &mut [0_u8; 1]),
        Err(TiffError::IntegerOverflow { .. })
    ));
    assert_eq!(pos_ovf_io.current_pos(), None);
}

#[test]
fn test_diagnostic_handlers() {
    let noop = NoopDiagnosticHandler;
    let warn = Diagnostic::warning("Mod", "Tag %u", vec![DiagArg::U32(256)]);
    let err = Diagnostic::error("Mod", "Overflow in %s", vec![DiagArg::Str("x".into())]);
    noop.emit(&warn);
    noop.emit(&err);

    let collector = Arc::new(VecDiagnosticHandler::new());
    assert!(collector.is_empty());

    let sink: Arc<dyn DiagnosticHandler> = collector.clone();
    let t1 = {
        let s = Arc::clone(&sink);
        let w = warn.clone();
        std::thread::spawn(move || s.emit(&w))
    };
    let t2 = {
        let s = Arc::clone(&sink);
        let e = err.clone();
        std::thread::spawn(move || s.emit(&e))
    };
    t1.join().unwrap();
    t2.join().unwrap();

    assert_eq!(collector.len(), 2);
    assert!(!collector.is_empty());
    assert_eq!(collector.warnings(), vec![warn.clone()]);
    assert_eq!(collector.errors(), vec![err.clone()]);
    assert_eq!(collector.snapshot().len(), 2);

    let drained = collector.take_all();
    assert_eq!(drained.len(), 2);
    assert!(collector.is_empty());

    collector.emit(&err);
    assert_eq!(collector.len(), 1);
    collector.clear();
    assert!(collector.is_empty());

    let count = Arc::new(AtomicUsize::new(0));
    let count_c = Arc::clone(&count);
    let fn_handler = FnDiagnosticHandler::new(move |_| {
        count_c.fetch_add(1, Ordering::Relaxed);
    });
    fn_handler.emit(&warn);
    assert_eq!(count.load(Ordering::Relaxed), 1);

    // Poisoned mutex recovery in VecDiagnosticHandler.
    let poisoned = Arc::new(VecDiagnosticHandler::new());
    let poisoned_c = Arc::clone(&poisoned);
    let _ = std::thread::spawn(move || {
        let _guard = poisoned_c.diagnostics.lock().unwrap();
        panic!("intentional poison test");
    })
    .join();
    poisoned.emit(&err);
    assert_eq!(poisoned.len(), 1);
    assert_eq!(poisoned.snapshot(), vec![err]);
}

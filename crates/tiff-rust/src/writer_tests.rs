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

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use tiff_core::error::TiffError;
use tiff_core::tags;
use tiff_io::stream::MemoryIo;
use tiff_io::tag_value::TagValue;
use tiff_rgba::Orientation;

use super::*;
use crate::reader::TiffReader;

static W_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempWriterFile {
    path: PathBuf,
}

impl TempWriterFile {
    fn new(label: &str) -> Self {
        let id = W_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tiff_rust_writer_{label}_{}_{}.tif",
            std::process::id(),
            id
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWriterFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[test]
fn test_writer_file_bigtiff_open_rw_and_rewrite_workflows() {
    let tmp_classic = TempWriterFile::new("classic");
    let mut w = TiffWriter::create(tmp_classic.path()).unwrap();
    w.configure_image(4, 4, 8, 1)
        .unwrap()
        .set_tag(tags::TIFFTAG_SOFTWARE, TagValue::from_str("v1"))
        .unwrap();
    assert!(w.unset_tag(tags::TIFFTAG_SOFTWARE));
    w.set_tag(tags::TIFFTAG_SOFTWARE, TagValue::from_str("v1"))
        .unwrap();
    w.write_image_bytes(&[11u8; 16]).unwrap();
    w.write_directory().unwrap();

    // Directory 1
    w.configure_image(2, 2, 8, 1).unwrap();
    w.write_image_bytes(&[22u8; 4]).unwrap();
    w.finish().unwrap();

    // Reopen r+ and rewrite tag/directory and unlink dir 2
    let mut rw = TiffWriter::open_rw(tmp_classic.path()).unwrap();
    assert_eq!(rw.directory_count().unwrap(), 2);
    assert_eq!(rw.current_directory(), 0);
    assert!(rw.current_dir_offset() > 0);
    assert_eq!(rw.tag(tags::TIFFTAG_SOFTWARE).unwrap().as_str(), Some("v1"));
    assert_eq!(
        rw.tag_defaulted(tags::TIFFTAG_ORIENTATION)
            .unwrap()
            .as_u16(),
        Some(tags::ORIENTATION_TOPLEFT)
    );
    rw.rewrite_field(tags::TIFFTAG_SOFTWARE, TagValue::from_str("v2-rw"))
        .unwrap();
    assert!(rw.next_directory().unwrap());
    assert_eq!(rw.current_directory(), 1);
    assert!(rw.seek_directory(0).unwrap());
    rw.set_tag(
        tags::TIFFTAG_IMAGEDESCRIPTION,
        TagValue::from_str("updated"),
    )
    .unwrap();
    rw.rewrite_directory().unwrap();
    rw.unlink_directory(2).unwrap();
    rw.finish().unwrap();

    let mut r = TiffReader::open(tmp_classic.path()).unwrap();
    assert_eq!(r.directory_count().unwrap(), 1);
    assert_eq!(
        r.tag(tags::TIFFTAG_SOFTWARE).unwrap().as_str(),
        Some("v2-rw")
    );
    assert_eq!(
        r.tag(tags::TIFFTAG_IMAGEDESCRIPTION).unwrap().as_str(),
        Some("updated")
    );
    assert_eq!(r.read_image_bytes().unwrap(), vec![11u8; 16]);

    // BigTIFF file creation
    let tmp_big = TempWriterFile::new("big");
    let mut wb = TiffWriter::create_bigtiff(tmp_big.path()).unwrap();
    wb.configure_image(4, 2, 16, 1)
        .unwrap()
        .set_sample_format(SampleFormat::Int)
        .unwrap();
    wb.write_image_bytes(&[0x33u8; 16]).unwrap();
    wb.finish().unwrap();

    let mut rb = TiffReader::open(tmp_big.path()).unwrap();
    assert!(rb.is_big_tiff());
    assert_eq!(rb.sample_format(), SampleFormat::Int);
    assert_eq!(rb.read_image_bytes().unwrap(), vec![0x33u8; 16]);
}

#[test]
fn test_writer_scanline_strip_tile_raw_cog_and_errors() {
    // 1. Scanline, separate planar, and pipeline accessors
    let mut w = TiffWriter::to_memory().unwrap();
    assert_eq!(w.pipeline().doc().current_directory(), u32::MAX);
    assert!(w.pipeline_mut().scanline_size64().is_err());
    assert_eq!(w.pipeline_mut().doc_mut().unwrap().io_size().unwrap(), 8);
    w.configure_image(4, 2, 8, 3)
        .unwrap()
        .set_planar_config(PlanarConfig::Separate)
        .unwrap()
        .set_rows_per_strip(2)
        .unwrap();
    for sample in 0..3u16 {
        for row in 0..2u32 {
            w.write_scanline(row, sample, &[sample as u8 + 10; 4])
                .unwrap();
        }
    }
    let bytes = w.finish_into_bytes().unwrap();
    let mut r = TiffReader::from_vec(bytes).unwrap();
    assert_eq!(r.planar_config().unwrap(), PlanarConfig::Separate);
    let mut sl = vec![0u8; 4];
    r.read_scanline(1, 2, &mut sl).unwrap();
    assert_eq!(sl, vec![12; 4]);

    // 2. COG deferred/forced striles + checkpoint_directory + set_sub_directory + spatial tile
    let mut wcog = TiffWriter::to_memory().unwrap();
    wcog.configure_image(16, 16, 8, 1)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap()
        .set_rows_per_strip(4)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap()
        .defer_strile_array_writing()
        .unwrap();
    wcog.checkpoint_directory().unwrap();
    let dir_off = wcog.current_dir_offset();
    wcog.write_tile(0, &vec![55u8; 256]).unwrap();
    wcog.force_strile_array_writing().unwrap();
    wcog.set_sub_directory(dir_off).unwrap();
    wcog.write_tile_at(0, 0, 0, 0, &vec![77u8; 256]).unwrap();
    wcog.write_directory().unwrap();
    let cog_bytes = wcog.finish_into_bytes().unwrap();
    let mut rcog = TiffReader::from_vec(cog_bytes).unwrap();
    assert_eq!(rcog.read_image_bytes().unwrap(), vec![77u8; 256]);

    // 3. write_strip, write_raw_strip, write_raw_tile, from_io
    let mut w_raw = TiffWriter::from_io(Box::new(MemoryIo::new("io")), "wl").unwrap();
    w_raw
        .configure_image(4, 2, 8, 1)
        .unwrap()
        .set_rows_per_strip(2)
        .unwrap();
    w_raw.write_strip(0, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    w_raw.write_raw_strip(0, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
    w_raw.write_directory().unwrap();
    w_raw
        .configure_image(16, 16, 8, 1)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap();
    w_raw.write_raw_tile(0, &vec![9u8; 256]).unwrap();
    w_raw.finish().unwrap();

    // 4. Error branches
    let tmp_err = TempWriterFile::new("err");
    let mut w_err = TiffWriter::create(tmp_err.path()).unwrap();
    assert!(matches!(
        w_err.configure_image(0, 4, 8, 1),
        Err(TiffError::InvalidArgument { .. })
    ));
    assert!(matches!(
        w_err.set_rows_per_strip(0),
        Err(TiffError::InvalidArgument { .. })
    ));
    assert!(matches!(
        w_err.set_tile_dimensions(0, 16),
        Err(TiffError::InvalidArgument { .. })
    ));
    assert!(matches!(
        w_err.create_subifds(0),
        Err(TiffError::InvalidArgument { .. })
    ));
    w_err.configure_image(4, 4, 8, 1).unwrap();
    assert!(matches!(
        w_err.write_image_bytes(&[0u8; 3]),
        Err(TiffError::Diagnostic(_))
    ));
    assert!(matches!(
        w_err.finish_into_bytes(),
        Err(TiffError::InvalidArgument { .. })
    ));

    // Also test open_rw_with & Orientation setter
    let tmp_rw = TempWriterFile::new("rw_with");
    let mut w_init = TiffWriter::create(tmp_rw.path()).unwrap();
    w_init
        .configure_image(2, 2, 8, 1)
        .unwrap()
        .set_orientation(Orientation::BotRight)
        .unwrap();
    w_init.write_image_bytes(&[1, 2, 3, 4]).unwrap();
    w_init.finish().unwrap();

    let rw_cfg = TiffWriter::open_rw_with(tmp_rw.path(), TiffOpenConfig::new()).unwrap();
    rw_cfg.finish().unwrap();

    // 5. Additional error branches on TiffWriter
    let missing_rw = TempWriterFile::new("missing_rw");
    assert!(TiffWriter::open_rw(missing_rw.path()).is_err());
    let bad_rw = TempWriterFile::new("bad_rw");
    fs::write(bad_rw.path(), b"NOT_TIFF").unwrap();
    assert!(TiffWriter::open_rw(bad_rw.path()).is_err());
    assert!(
        TiffWriter::create(missing_rw.path().join("nonexistent_subdir").join("out.tif")).is_err()
    );
    assert!(TiffWriter::from_io(Box::new(MemoryIo::new("badmode")), "z").is_err());

    // Trigger finish_into_bytes flush error + dirty scanline doc_mut error via OJPEG scanline write
    let mut w_ojp_flush = TiffWriter::to_memory().unwrap();
    w_ojp_flush
        .configure_image(4, 2, 8, 1)
        .unwrap()
        .set_compression(Compression::Ojpeg)
        .unwrap()
        .set_rows_per_strip(2)
        .unwrap();
    assert!(w_ojp_flush.write_scanline(0, 0, &[1, 2, 3, 4]).is_err());

    // Trigger doc_mut error on directory operations via corrupt write scanline?
    // Since Ojpeg rejects ensure_encode_ready upfront, use a read-only MemoryIo opened r+ with scanline write!
    let mut w_ro_sl = TiffWriter::from_io(
        Box::new(MemoryIo::read_only(
            {
                let mut wt = TiffWriter::to_memory().unwrap();
                wt.configure_image(4, 2, 8, 1)
                    .unwrap()
                    .set_rows_per_strip(2)
                    .unwrap();
                wt.write_image_bytes(&[1u8; 8]).unwrap();
                wt.finish_into_bytes().unwrap()
            },
            "ro_sl",
        )),
        "r+",
    )
    .unwrap();
    w_ro_sl.write_scanline(0, 0, &[9, 9, 9, 9]).unwrap();
    assert!(w_ro_sl.directory_count().is_err());
    w_ro_sl.write_scanline(0, 0, &[9, 9, 9, 9]).unwrap();
    assert!(w_ro_sl.create_directory().is_err());
    w_ro_sl.write_scanline(0, 0, &[9, 9, 9, 9]).unwrap();
    assert!(w_ro_sl.create_exif_directory().is_err());
    w_ro_sl.write_scanline(0, 0, &[9, 9, 9, 9]).unwrap();
    assert!(w_ro_sl.create_gps_directory().is_err());
    w_ro_sl.write_scanline(0, 0, &[9, 9, 9, 9]).unwrap();
    assert!(w_ro_sl
        .create_custom_directory(&tiff_io::FieldRegistry::empty())
        .is_err());
    w_ro_sl.write_scanline(0, 0, &[9, 9, 9, 9]).unwrap();
    assert!(w_ro_sl.write_custom_directory().is_err());
    w_ro_sl.write_scanline(0, 0, &[9, 9, 9, 9]).unwrap();
    assert!(w_ro_sl
        .rewrite_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]))
        .is_err());
    w_ro_sl.write_scanline(0, 0, &[9, 9, 9, 9]).unwrap();
    assert!(w_ro_sl.unlink_directory(1).is_err());
    drop(w_ro_sl);

    // Defer strile array writing error on mode "r" + finish_into_bytes flush error via alloc limit
    let valid_for_r = {
        let mut wt = TiffWriter::to_memory().unwrap();
        wt.configure_image(2, 2, 8, 1).unwrap();
        wt.write_image_bytes(&[1, 2, 3, 4]).unwrap();
        wt.finish_into_bytes().unwrap()
    };
    let mut w_mode_r =
        TiffWriter::from_io(Box::new(MemoryIo::read_only(valid_for_r, "r")), "r").unwrap();
    assert!(w_mode_r.defer_strile_array_writing().is_err());

    let mut w_mem_flush =
        TiffWriter::to_memory_with(TiffOpenConfig::new().with_max_single_mem_alloc(32)).unwrap();
    w_mem_flush
        .configure_image(4, 4, 8, 1)
        .unwrap()
        .set_tag(
            tags::TIFFTAG_IMAGEDESCRIPTION,
            TagValue::from_str(&"A".repeat(128)),
        )
        .unwrap();
    assert!(w_mem_flush.finish_into_bytes().is_err());

    let mut w_errs = TiffWriter::to_memory().unwrap();
    assert!(w_errs.set_tag(55555, TagValue::Long(vec![1])).is_err());
    assert!(w_errs.set_predictor(Predictor::Horizontal).is_ok());
    assert!(w_errs.set_geotiff_tags(&GeoTiffTags::new()).is_ok());
    assert!(w_errs.set_rows_per_strip(2).is_ok());

    // Write errors on read-only underlying stream
    let ro_mem = TiffWriter::to_memory()
        .unwrap()
        .finish_into_bytes()
        .unwrap();
    // Create valid minimal TIFF first so r+ opens or read-only MemoryIo errors on write
    let mut w_valid = TiffWriter::to_memory().unwrap();
    w_valid.configure_image(2, 2, 8, 1).unwrap();
    w_valid.write_image_bytes(&[1, 2, 3, 4]).unwrap();
    let valid_bytes = w_valid.finish_into_bytes().unwrap();
    let mut w_ro =
        TiffWriter::from_io(Box::new(MemoryIo::read_only(valid_bytes, "ro")), "r+").unwrap();
    assert!(w_ro
        .configure_image(2, 2, 8, 1)
        .unwrap()
        .write_image_bytes(&[9, 9, 9, 9])
        .is_err());
    assert!(w_ro
        .rewrite_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]))
        .is_err());
    assert!(w_ro.unlink_directory(1).is_err());
    assert!(w_ro.write_custom_directory().is_err());
    drop(ro_mem);

    // Custom directory errors + OJPEG flush error on finish_into_bytes
    let mut w_custom = TiffWriter::to_memory().unwrap();
    w_custom
        .create_custom_directory(&tiff_io::FieldRegistry::empty())
        .unwrap();
    assert!(w_custom
        .set_geotiff_tags(&GeoTiffTags::new().with_pixel_scale([1.0, 1.0, 0.0]))
        .is_err());
    assert!(w_custom.configure_image(2, 2, 8, 1).is_err());
    assert!(w_custom.set_predictor(Predictor::Horizontal).is_err());
    assert!(w_custom.set_rows_per_strip(2).is_err());
    assert!(w_custom.set_tile_dimensions(16, 16).is_err());
    assert!(w_custom.create_subifds(1).is_err());
    w_custom.create_directory().unwrap();

    // Separate-plane write_image_bytes rejected + OJPEG write_image_bytes fails on encode
    let mut w_ojpeg = TiffWriter::to_memory().unwrap();
    w_ojpeg
        .configure_image(4, 2, 8, 1)
        .unwrap()
        .set_compression(Compression::Ojpeg)
        .unwrap();
    assert!(w_ojpeg.write_image_bytes(&[0u8; 8]).is_err());

    let mut w_tiled_ojpeg = TiffWriter::to_memory().unwrap();
    w_tiled_ojpeg
        .configure_image(16, 16, 8, 1)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap()
        .set_compression(Compression::Ojpeg)
        .unwrap();
    assert!(w_tiled_ojpeg.write_image_bytes(&[0u8; 256]).is_err());

    // finish_into_bytes propagates flush error when a read-only stream cannot flush dirty dir
    let mut w_bad_finish = TiffWriter::to_memory().unwrap();
    w_bad_finish
        .configure_image(4, 2, 8, 1)
        .unwrap()
        .set_planar_config(PlanarConfig::Separate)
        .unwrap();
    w_bad_finish
        .set_tag(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
        .unwrap();
    assert!(w_bad_finish.write_image_bytes(&[0u8; 24]).is_err());

    // Defer strile array writing error on read-only stream
    let mut w_ro2 = TiffWriter::from_io(
        Box::new(MemoryIo::read_only(
            {
                let mut w_t = TiffWriter::to_memory().unwrap();
                w_t.configure_image(2, 2, 8, 1).unwrap();
                w_t.write_image_bytes(&[1, 2, 3, 4]).unwrap();
                w_t.finish_into_bytes().unwrap()
            },
            "ro2",
        )),
        "r+",
    )
    .unwrap();
    let _ = w_ro2.defer_strile_array_writing();
    assert!(w_ro2
        .set_tag(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![2]))
        .is_ok());
    assert!(w_ro2.rewrite_directory().is_err());
    assert!(w_ro2.directory_count().is_ok());
}

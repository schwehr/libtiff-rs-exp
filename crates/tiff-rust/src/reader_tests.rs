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
use std::sync::Arc;

use tiff_core::error::TiffError;
use tiff_core::tags;
use tiff_io::field::{FieldInfo, FieldRegistry, FIELD_CUSTOM};
use tiff_io::header::Endian;
use tiff_io::stream::{MemoryIo, VecDiagnosticHandler};
use tiff_io::tag_value::TagValue;
use tiff_rgba::{rgba_get_a, rgba_get_b, rgba_get_g, rgba_get_r, Orientation, RgbaDecodeMode};

use super::*;
use crate::writer::TiffWriter;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempTiffPath {
    path: PathBuf,
}

impl TempTiffPath {
    fn new(label: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "tiff_rust_reader_{label}_{}_{}.tif",
            std::process::id(),
            id
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempTiffPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn make_sample_rgb_bytes() -> Vec<u8> {
    let mut w = TiffWriter::to_memory().unwrap();
    w.configure_image(4, 4, 8, 3)
        .unwrap()
        .set_photometric(Photometric::Rgb)
        .unwrap()
        .set_compression(Compression::Lzw)
        .unwrap()
        .set_predictor(Predictor::Horizontal)
        .unwrap()
        .set_rows_per_strip(2)
        .unwrap()
        .set_orientation(Orientation::TopLeft)
        .unwrap();
    let mut data = Vec::with_capacity(4 * 4 * 3);
    for y in 0..4u8 {
        for x in 0..4u8 {
            data.extend_from_slice(&[x * 60 + 10, y * 60 + 20, 128]);
        }
    }
    w.write_image_bytes(&data).unwrap();
    w.finish_into_bytes().unwrap()
}

#[test]
fn test_open_constructors_and_basic_accessors() {
    let tmp = TempTiffPath::new("open");
    let raw_bytes = make_sample_rgb_bytes();
    fs::write(tmp.path(), &raw_bytes).unwrap();

    // open & open_with
    let r_file = TiffReader::open(tmp.path()).unwrap();
    assert_eq!(r_file.width().unwrap(), 4);
    assert_eq!(r_file.height().unwrap(), 4);
    assert_eq!(r_file.format(), TiffFormat::Classic);
    assert!(!r_file.is_big_tiff());
    assert_eq!(r_file.endian(), Endian::host());
    assert_eq!(r_file.is_big_endian(), cfg!(target_endian = "big"));
    assert_eq!(r_file.bits_per_sample(), 8);
    assert_eq!(r_file.samples_per_pixel(), 3);
    assert_eq!(r_file.compression(), Compression::Lzw);
    assert_eq!(r_file.photometric().unwrap(), Photometric::Rgb);
    assert_eq!(r_file.planar_config(), PlanarConfig::Contig);
    assert_eq!(r_file.sample_format(), SampleFormat::Uint);
    assert_eq!(r_file.predictor(), Predictor::Horizontal);
    assert_eq!(r_file.orientation().unwrap(), Orientation::TopLeft);
    assert!(!r_file.is_tiled());
    assert_eq!(r_file.tile_size(), None);
    assert_eq!(r_file.rows_per_strip(), 2);
    assert_eq!(r_file.number_of_strips().unwrap(), 2);
    assert_eq!(r_file.scanline_size().unwrap(), 12);
    assert_eq!(r_file.strip_size().unwrap(), 24);
    assert!(r_file.geometry().is_ok());
    assert!(r_file.directory_info().is_ok());
    assert!(r_file.geotiff_tags().is_empty());
    assert_eq!(
        r_file
            .tag_defaulted(tags::TIFFTAG_ORIENTATION)
            .unwrap()
            .as_u16(),
        Some(tags::ORIENTATION_TOPLEFT)
    );

    let mut r_file_with =
        TiffReader::open_with(tmp.path(), TiffOpenConfig::new().with_lazy_striles(true)).unwrap();
    assert_eq!(r_file_with.pipeline().doc().current_directory(), 0);
    assert!(r_file_with.pipeline_mut().scanline_size64().is_ok());

    // from_bytes / from_bytes_with / from_vec / from_io
    let r_slice = TiffReader::from_bytes(&raw_bytes).unwrap();
    assert_eq!(r_slice.width().unwrap(), 4);
    let r_slice_with =
        TiffReader::from_bytes_with(&raw_bytes, TiffOpenConfig::new().with_stop_on_error(false))
            .unwrap();
    assert!(!r_slice_with.stop_on_error());

    let mut r_io = TiffReader::from_io(Box::new(MemoryIo::read_only(raw_bytes, "io"))).unwrap();
    assert!(r_io.stop_on_error());
    r_io.set_stop_on_error(false);
    assert!(!r_io.stop_on_error());
    let r_io = r_io.with_stop_on_error(true);
    assert!(r_io.stop_on_error());
}

#[test]
fn test_navigation_scanline_strip_tile_and_raw_reads() {
    // Build multi-directory + EXIF + GPS + Custom + SubIFD + tiled file
    let mut w = TiffWriter::to_memory_with(TiffOpenConfig::new().with_endian(Endian::Big)).unwrap();

    // Custom EXIF & GPS & Private IFDs
    w.create_exif_directory().unwrap();
    w.set_tag(tags::EXIFTAG_ISOSPEED, TagValue::Long(vec![400]))
        .unwrap();
    let exif_off = w.write_custom_directory().unwrap();

    w.create_gps_directory().unwrap();
    w.set_tag(tags::GPSTAG_LATITUDEREF, TagValue::from_str("N"))
        .unwrap();
    let gps_off = w.write_custom_directory().unwrap();

    let mut custom_reg = FieldRegistry::empty();
    custom_reg
        .merge_field_info(&[FieldInfo {
            tag: 65000,
            read_count: 1,
            write_count: 1,
            field_type: tags::TiffDataType::Long,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "MyPrivate".into(),
        }])
        .unwrap();
    w.create_custom_directory(&custom_reg).unwrap();
    w.set_tag(65000, TagValue::Long(vec![777])).unwrap();
    let custom_off = w.write_custom_directory().unwrap();

    // Main IFD 0 (stripped with 1 SubIFD + EXIF + GPS)
    w.create_directory().unwrap();
    w.configure_image(4, 4, 8, 1)
        .unwrap()
        .set_rows_per_strip(2)
        .unwrap()
        .set_exif_ifd_offset(exif_off)
        .unwrap()
        .set_gps_ifd_offset(gps_off)
        .unwrap()
        .create_subifds(1)
        .unwrap();
    let dir0_pixels: Vec<u8> = (0..16).collect();
    w.write_image_bytes(&dir0_pixels).unwrap();
    w.write_directory().unwrap();

    // SubIFD child (stripped)
    w.configure_image(2, 2, 8, 1).unwrap();
    w.write_image_bytes(&[10, 20, 30, 40]).unwrap();
    w.write_directory().unwrap();

    // Main IFD 1 (tiled 20x20 with 16x16 tiles)
    w.configure_image(20, 20, 8, 1)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap()
        .set_compression(Compression::PackBits)
        .unwrap();
    let tiled_pixels: Vec<u8> = (0..400).map(|i| (i % 251) as u8).collect();
    w.write_image_bytes(&tiled_pixels).unwrap();
    w.write_directory().unwrap();

    let bytes = w.finish_into_bytes().unwrap();
    let mut r = TiffReader::from_vec(bytes).unwrap();
    assert!(r.is_big_endian());
    assert_eq!(r.directory_count().unwrap(), 2);
    assert_eq!(r.current_directory(), 0);
    assert!(r.current_dir_offset() > 0);
    assert!(!r.last_directory());

    // EXIF / GPS / Custom / SubIFD navigation + DirectoryInfo with EXIF/GPS links
    let info0 = r.directory_info().unwrap();
    assert_eq!(info0.exif_offset, Some(exif_off));
    assert_eq!(info0.gps_offset, Some(gps_off));
    assert_eq!(r.exif_ifd_offset(), Some(exif_off));
    assert_eq!(r.gps_ifd_offset(), Some(gps_off));
    let sub_offs = r.subifd_offsets();
    assert_eq!(sub_offs.len(), 1);

    // Scanline, strip, raw strip reads on IFD 0
    let mut row_buf = vec![0u8; 4];
    assert_eq!(r.read_scanline(1, 0, &mut row_buf).unwrap(), 4);
    assert_eq!(row_buf, vec![4, 5, 6, 7]);
    let mut strip_buf = vec![0u8; 8];
    assert_eq!(r.read_strip(1, &mut strip_buf).unwrap(), 8);
    assert_eq!(strip_buf, (8..16).collect::<Vec<u8>>());
    let mut raw_strip = vec![0u8; 16];
    assert_eq!(r.read_raw_strip(0, &mut raw_strip).unwrap(), 8);

    // Jump to SubIFD
    r.set_sub_directory(sub_offs[0]).unwrap();
    assert_eq!(r.width().unwrap(), 2);
    assert_eq!(r.read_image_bytes().unwrap(), vec![10, 20, 30, 40]);

    // Read EXIF, GPS, Custom IFDs
    r.read_exif_directory(exif_off).unwrap();
    assert_eq!(r.tag(tags::EXIFTAG_ISOSPEED).unwrap().as_u32(), Some(400));
    r.read_gps_directory(gps_off).unwrap();
    assert_eq!(r.tag(tags::GPSTAG_LATITUDEREF).unwrap().as_str(), Some("N"));
    r.read_custom_directory(custom_off, &custom_reg).unwrap();
    assert_eq!(r.tag(65000).unwrap().as_u32(), Some(777));

    // Seek back to main IFD 0 and advance to tiled IFD 1
    assert!(r.seek_directory(0).unwrap());
    assert!(r.next_directory().unwrap());
    assert!(r.last_directory());
    assert!(!r.next_directory().unwrap());
    assert!(r.is_tiled());
    assert_eq!(r.tile_size(), Some((16, 16)));
    assert_eq!(r.number_of_tiles().unwrap(), 4);
    assert_eq!(r.tile_size_bytes().unwrap(), 256);

    let mut tile_buf = vec![0u8; 256];
    assert_eq!(r.read_tile(0, &mut tile_buf).unwrap(), 256);
    assert_eq!(r.read_tile_at(16, 0, 0, 0, &mut tile_buf).unwrap(), 256);
    let mut raw_tile = vec![0u8; 512];
    assert!(r.read_raw_tile(0, &mut raw_tile).unwrap() > 0);
    assert_eq!(r.read_image_bytes().unwrap(), tiled_pixels);

    // Tile RGBA read
    let rgba_tile = r.read_rgba_tile(0, 0).unwrap();
    assert_eq!(rgba_tile.width, 16);
    assert_eq!(rgba_tile.height, 16);

    // Stripped tile error on stripped IFD 0
    assert!(r.seek_directory(0).unwrap());
    assert!(r.read_rgba_tile(0, 0).is_err());
    let rgba_strip = r.read_rgba_strip(0).unwrap();
    assert_eq!(rgba_strip.width, 4);
    assert_eq!(rgba_strip.height, 2);
    assert!(r.read_rgba_strip(99).is_err());
}

#[test]
fn test_rgba_modes_orientations_stop_on_error_and_limits() {
    // 1. 32-bit IEEE float image: fails LibTiff rgba_ok, passes Extended mode
    let mut w = TiffWriter::to_memory().unwrap();
    w.configure_image(2, 2, 32, 1)
        .unwrap()
        .set_sample_format(SampleFormat::IeeeFp)
        .unwrap();
    let mut fp_bytes = Vec::new();
    for f in [0.0_f32, 0.5, 1.0, 0.25] {
        fp_bytes.extend_from_slice(&f.to_ne_bytes());
    }
    w.write_image_bytes(&fp_bytes).unwrap();
    let bytes_fp = w.finish_into_bytes().unwrap();

    let mut r_fp = TiffReader::from_vec(bytes_fp).unwrap();
    assert!(r_fp.rgba_ok().is_err());
    assert!(r_fp.rgba_ok_with_mode(RgbaDecodeMode::Extended).is_ok());
    let ext = r_fp
        .read_rgba_with_mode(Orientation::TopLeft, RgbaDecodeMode::Extended)
        .unwrap();
    assert_eq!(rgba_get_r(ext.pixels[0]), 0);
    assert_eq!(rgba_get_r(ext.pixels[2]), 255);

    // 2. Corrupt strip + stop_on_error true vs false
    let mut wc = TiffWriter::to_memory().unwrap();
    wc.configure_image(4, 4, 8, 3)
        .unwrap()
        .set_photometric(Photometric::Rgb)
        .unwrap()
        .set_compression(Compression::Lzw)
        .unwrap()
        .set_rows_per_strip(2)
        .unwrap();
    wc.write_image_bytes(&[100u8; 4 * 4 * 3]).unwrap();
    wc.write_raw_strip(1, &[0xFF, 0x00, 0xFF]).unwrap(); // corrupt strip 1
    let corrupt_bytes = wc.finish_into_bytes().unwrap();

    let mut r_stop = TiffReader::from_bytes(&corrupt_bytes).unwrap();
    assert!(r_stop.read_rgba().is_err());

    let diag = Arc::new(VecDiagnosticHandler::new());
    let mut r_cont = TiffReader::from_bytes_with(
        &corrupt_bytes,
        TiffOpenConfig::new()
            .with_stop_on_error(false)
            .with_diagnostics(Arc::clone(&diag) as Arc<dyn tiff_io::DiagnosticHandler>),
    )
    .unwrap();
    let (buf, clean) = r_cont.read_rgba_status(Orientation::TopLeft).unwrap();
    assert!(!clean);
    assert_eq!(buf.width, 4);
    assert_eq!(buf.height, 4);
    assert_eq!(rgba_get_g(buf.pixels[0]), 100);
    assert!(!diag.warnings().is_empty());

    // 3. Tiled image rejects read_rgba_strip
    let mut wt = TiffWriter::to_memory().unwrap();
    wt.configure_image(16, 16, 8, 3)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap();
    wt.write_image_bytes(&vec![200u8; 16 * 16 * 3]).unwrap();
    let tiled_bytes = wt.finish_into_bytes().unwrap();
    let mut rt = TiffReader::from_vec(tiled_bytes.clone()).unwrap();
    assert!(rt.read_rgba_strip(0).is_err());

    // 4. Memory allocation limit and compression bomb limit (unconditional!)
    let mut r_mem_limit = TiffReader::from_bytes_with(
        &tiled_bytes,
        TiffOpenConfig::new().with_max_single_mem_alloc(512),
    )
    .unwrap();
    assert!(matches!(
        r_mem_limit.read_image_bytes(),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    assert!(matches!(
        r_mem_limit.read_rgba(),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // Cumulative allocation tracking across out + tile_buf + internal pipe buffers
    let mut r_cum_tight = TiffReader::from_bytes_with(
        &tiled_bytes,
        TiffOpenConfig::new().with_max_cumulated_mem_alloc(1024),
    )
    .unwrap();
    assert!(matches!(
        r_cum_tight.read_image_bytes(),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    let mut r_cum_ok = TiffReader::from_bytes_with(
        &tiled_bytes,
        TiffOpenConfig::new().with_max_cumulated_mem_alloc(2560),
    )
    .unwrap();
    assert_eq!(r_cum_ok.read_image_bytes().unwrap().len(), 16 * 16 * 3);
    // Tracker rolls back after read completes so repeating under exact budget still succeeds.
    assert_eq!(r_cum_ok.read_image_bytes().unwrap().len(), 16 * 16 * 3);
    let mut r_rgba_cum = TiffReader::from_bytes_with(
        &tiled_bytes,
        TiffOpenConfig::new().with_max_cumulated_mem_alloc(1200),
    )
    .unwrap();
    assert!(matches!(
        r_rgba_cum.read_rgba(),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // 5. Missing tags, Unknown PlanarConfig/Predictor, BigTiff format(), invalid orientation
    let mut w_big = TiffWriter::to_memory_bigtiff().unwrap();
    w_big.configure_image(2, 2, 8, 1).unwrap();
    w_big.write_image_bytes(&[1, 2, 3, 4]).unwrap();
    let r_big = TiffReader::from_vec(w_big.finish_into_bytes().unwrap()).unwrap();
    assert_eq!(r_big.format(), TiffFormat::BigTiff);

    let empty_pipe = tiff_codecs::TiffPipeline::from_document(
        tiff_io::TiffDocument::open(Box::new(MemoryIo::new("empty")), "w").unwrap(),
        tiff_codecs::CodecRegistry::new(),
    );
    let mut r_empty = TiffReader {
        pipe: empty_pipe,
        stop_on_error: true,
    };
    assert!(r_empty.read_image_bytes().is_err());
    assert!(checked_i32_coord(u32::MAX, "test").is_err());
    assert!(matches!(r_empty.width(), Err(TiffError::MissingTag { .. })));
    assert!(matches!(
        r_empty.height(),
        Err(TiffError::MissingTag { .. })
    ));
    assert!(matches!(
        r_empty.photometric(),
        Err(TiffError::MissingTag { .. })
    ));
    r_empty
        .pipe
        .set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![9]))
        .unwrap();
    assert_eq!(r_empty.planar_config(), PlanarConfig::Unknown(9));
    r_empty
        .pipe
        .set_field(
            tags::TIFFTAG_COMPRESSION,
            TagValue::Short(vec![tags::COMPRESSION_LZW]),
        )
        .unwrap();
    r_empty
        .pipe
        .set_field(tags::TIFFTAG_PREDICTOR, TagValue::Short(vec![34892]))
        .unwrap();
    assert_eq!(r_empty.predictor(), Predictor::Unknown(34892));
    r_empty
        .pipe
        .set_field(tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![77]))
        .unwrap();
    assert!(matches!(
        r_empty.orientation(),
        Err(TiffError::InvalidTagValue {
            tag: tags::TIFFTAG_ORIENTATION,
            ..
        })
    ));

    // 6. Read RGBA oriented BotLeft on RGB sample + fields check
    let rgb_bytes = make_sample_rgb_bytes();
    let mut r_rgb = TiffReader::from_vec(rgb_bytes).unwrap();
    let bot_left = r_rgb.read_rgba_oriented(Orientation::BotLeft).unwrap();
    assert_eq!(bot_left.orientation, Orientation::BotLeft);
    assert_eq!(bot_left.valid_width, 4);
    assert_eq!(bot_left.valid_height, 4);
    assert!(bot_left.clean);
    assert_eq!(rgba_get_b(bot_left.pixels[0]), 128);
    assert_eq!(rgba_get_r(bot_left.pixels[0]), 10);

    // 7. Edge-cropped TopLeft read_rgba_strip & read_rgba_tile + bounds checked before alloc
    let mut w_edge_strip = TiffWriter::to_memory().unwrap();
    w_edge_strip
        .configure_image(5, 5, 8, 3)
        .unwrap()
        .set_rows_per_strip(3)
        .unwrap();
    let mut edge_strip_rgb = Vec::with_capacity(5 * 5 * 3);
    for y in 0..5u8 {
        for x in 0..5u8 {
            edge_strip_rgb.extend_from_slice(&[x * 40 + 10, y * 40 + 20, x + y]);
        }
    }
    w_edge_strip.write_image_bytes(&edge_strip_rgb).unwrap();
    let edge_strip_bytes = w_edge_strip.finish_into_bytes().unwrap();

    let mut r_es = TiffReader::from_bytes(&edge_strip_bytes).unwrap();
    let es_tail = r_es.read_rgba_strip(3).unwrap();
    assert_eq!(es_tail.width, 5);
    assert_eq!(es_tail.height, 2);
    assert_eq!(es_tail.valid_width, 5);
    assert_eq!(es_tail.valid_height, 2);
    assert_eq!(es_tail.orientation, Orientation::TopLeft);
    assert!(es_tail.clean);
    // Row 3 col 0 -> (10, 140, 3), Row 4 col 4 -> (170, 180, 8)
    assert_eq!(rgba_get_r(es_tail.pixels[0]), 10);
    assert_eq!(rgba_get_g(es_tail.pixels[0]), 140);
    assert_eq!(rgba_get_a(es_tail.pixels[0]), 255);
    assert_eq!(rgba_get_r(es_tail.pixels[9]), 170);
    assert_eq!(rgba_get_g(es_tail.pixels[9]), 180);

    let es_bl = r_es
        .read_rgba_strip_oriented(3, Orientation::BotLeft)
        .unwrap();
    assert_eq!(es_bl.orientation, Orientation::BotLeft);
    assert_eq!(rgba_get_g(es_bl.pixels[0]), 180);

    // Non-square edge-clipped tiled image (20x18 RGB with 16x16 tiles) + read_rgba_tile TopLeft crop
    let mut w_ns_tile = TiffWriter::to_memory().unwrap();
    w_ns_tile
        .configure_image(20, 18, 8, 3)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap();
    let mut ns_tile_rgb = Vec::with_capacity(20 * 18 * 3);
    for y in 0..18u8 {
        for x in 0..20u8 {
            ns_tile_rgb.extend_from_slice(&[x * 10 + 1, y * 10 + 2, x ^ y]);
        }
    }
    w_ns_tile.write_image_bytes(&ns_tile_rgb).unwrap();
    let ns_tile_bytes = w_ns_tile.finish_into_bytes().unwrap();

    let mut r_ns = TiffReader::from_bytes(&ns_tile_bytes).unwrap();
    assert_eq!(r_ns.read_image_bytes().unwrap(), ns_tile_rgb);
    let corner_tile = r_ns.read_rgba_tile(16, 16).unwrap();
    assert_eq!(corner_tile.width, 4);
    assert_eq!(corner_tile.height, 2);
    assert_eq!(corner_tile.valid_width, 4);
    assert_eq!(corner_tile.valid_height, 2);
    assert_eq!(corner_tile.orientation, Orientation::TopLeft);
    assert_eq!(corner_tile.pixels.len(), 8);
    // (16, 16) -> (161, 162, 0), (19, 17) -> (191, 172, 2)
    assert_eq!(rgba_get_r(corner_tile.pixels[0]), 161);
    assert_eq!(rgba_get_g(corner_tile.pixels[0]), 162);
    assert_eq!(rgba_get_r(corner_tile.pixels[7]), 191);
    assert_eq!(rgba_get_g(corner_tile.pixels[7]), 172);
    let corner_bl = r_ns
        .read_rgba_tile_oriented(16, 16, Orientation::BotLeft)
        .unwrap();
    assert_eq!(rgba_get_g(corner_bl.pixels[0]), 172);
    assert_eq!(rgba_get_r(corner_bl.pixels[0]), 161);

    // Corrupt strip with stop_on_error = false propagates clean = false to read_rgba_strip
    let mut r_corrupt_strip = TiffReader::from_bytes_with(
        &corrupt_bytes,
        TiffOpenConfig::new().with_stop_on_error(false),
    )
    .unwrap();
    let bad_strip_rgba = r_corrupt_strip.read_rgba_strip(2).unwrap();
    assert!(!bad_strip_rgba.clean);

    // Invalid bounds/alignment must fail with InvalidArgument BEFORE raster allocation limit
    let mut r_precheck = TiffReader::from_bytes_with(
        &ns_tile_bytes,
        TiffOpenConfig::new().with_max_single_mem_alloc(512),
    )
    .unwrap();
    assert!(matches!(
        r_precheck.read_rgba_tile(1, 0),
        Err(TiffError::InvalidArgument { .. })
    ));
    assert!(matches!(
        r_precheck.read_rgba_tile(0, 0),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // 8. Additional open/header/rgba/tiled error paths
    let missing_path = TempTiffPath::new("does_not_exist");
    assert!(TiffReader::open(missing_path.path()).is_err());
    let bad_file = TempTiffPath::new("bad_content");
    fs::write(bad_file.path(), b"NOT_A_TIFF").unwrap();
    assert!(TiffReader::open(bad_file.path()).is_err());
    assert!(TiffReader::from_bytes(b"NOT_A_TIFF").is_err());

    // read_rgba_strip on empty pipe lacking width/height, and unaligned strip row
    let mut r_empty_strip = TiffReader {
        pipe: tiff_codecs::TiffPipeline::from_document(
            tiff_io::TiffDocument::open(Box::new(MemoryIo::new("e2")), "w").unwrap(),
            tiff_codecs::CodecRegistry::new(),
        ),
        stop_on_error: true,
    };
    assert!(r_empty_strip.read_rgba_strip(0).is_err());
    r_empty_strip
        .pipe
        .set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]))
        .unwrap();
    assert!(r_empty_strip.read_rgba_strip(0).is_err());

    let mut r_unaligned_strip = TiffReader::from_bytes(&make_sample_rgb_bytes()).unwrap();
    assert!(r_unaligned_strip.read_rgba_strip(1).is_err());

    // read_image_bytes fails on tile_buf limit when tile > image size
    let mut w_edge_tile = TiffWriter::to_memory().unwrap();
    w_edge_tile
        .configure_image(4, 4, 8, 1)
        .unwrap()
        .set_tile_dimensions(32, 32)
        .unwrap();
    w_edge_tile.write_image_bytes(&[1u8; 16]).unwrap();
    let edge_tile_bytes = w_edge_tile.finish_into_bytes().unwrap();
    let mut r_edge_lim = TiffReader::from_bytes_with(
        &edge_tile_bytes,
        TiffOpenConfig::new().with_max_single_mem_alloc(512),
    )
    .unwrap();
    assert!(matches!(
        r_edge_lim.read_image_bytes(),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    // tile_size returns None when TileLength is missing
    let mut partial_tile_pipe =
        tiff_codecs::TiffPipeline::create(Box::new(MemoryIo::new("pt")), "wl").unwrap();
    partial_tile_pipe
        .set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]))
        .unwrap();
    let r_pt = TiffReader {
        pipe: partial_tile_pipe,
        stop_on_error: true,
    };
    assert_eq!(r_pt.tile_size(), None);

    // read_rgba unsupported format returns Err(Unsupported), read_rgba_tile / read_rgba_strip limits
    let mut w_mask = TiffWriter::to_memory().unwrap();
    w_mask
        .configure_image(4, 4, 8, 1)
        .unwrap()
        .set_photometric(Photometric::Mask)
        .unwrap()
        .set_rows_per_strip(4)
        .unwrap();
    w_mask.write_image_bytes(&[0u8; 16]).unwrap();
    let mask_bytes = w_mask.finish_into_bytes().unwrap();
    let mut r_mask = TiffReader::from_vec(mask_bytes).unwrap();
    assert!(matches!(r_mask.read_rgba(), Err(TiffError::Unsupported(_))));
    assert!(matches!(
        r_mask.read_rgba_status(Orientation::TopLeft),
        Err(TiffError::Unsupported(_))
    ));

    // read_image_bytes fails on corrupt tiled chunk and separate multi-plane
    let mut w_bad_tile = TiffWriter::to_memory().unwrap();
    w_bad_tile
        .configure_image(16, 16, 8, 1)
        .unwrap()
        .set_compression(Compression::Lzw)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap();
    w_bad_tile.write_raw_tile(0, &[0xFF, 0x00, 0xFF]).unwrap();
    let bad_tile_bytes = w_bad_tile.finish_into_bytes().unwrap();
    let mut r_bad_tile = TiffReader::from_vec(bad_tile_bytes).unwrap();
    assert!(r_bad_tile.read_image_bytes().is_err());

    // read_rgba_strip & read_rgba_tile allocation limit failures + directory_count/read_* on invalid pipe
    let mut w_big_strip = TiffWriter::to_memory().unwrap();
    w_big_strip
        .configure_image(64, 4, 8, 3)
        .unwrap()
        .set_rows_per_strip(4)
        .unwrap();
    w_big_strip.write_image_bytes(&[0u8; 64 * 4 * 3]).unwrap();
    let big_strip_bytes = w_big_strip.finish_into_bytes().unwrap();
    let mut r_strip_lim = TiffReader::from_bytes_with(
        &big_strip_bytes,
        TiffOpenConfig::new().with_max_single_mem_alloc(512),
    )
    .unwrap();
    assert!(matches!(
        r_strip_lim.read_rgba_strip(0),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));
    let r_strip_lim2 = TiffReader::from_bytes_with(
        &big_strip_bytes,
        TiffOpenConfig::new().with_max_single_mem_alloc(20),
    );
    assert!(matches!(
        r_strip_lim2,
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    let mut r_tile_lim = TiffReader::from_bytes_with(
        &tiled_bytes,
        TiffOpenConfig::new().with_max_single_mem_alloc(512),
    )
    .unwrap();
    assert!(matches!(
        r_tile_lim.read_rgba_tile(0, 0),
        Err(TiffError::AllocationLimitExceeded { .. })
    ));

    let mut r_tile_oob = TiffReader::from_bytes(&tiled_bytes).unwrap();
    assert!(r_tile_oob.read_rgba_tile(99, 0).is_err());
    assert!(r_tile_oob.read_exif_directory(999_999).is_err());
    assert!(r_tile_oob.read_gps_directory(999_999).is_err());
    assert!(r_tile_oob
        .read_custom_directory(999_999, &FieldRegistry::empty())
        .is_err());

    // Separate multi-plane strip & tiled roundtrips + sub-byte non-square tiled + short strip err
    let mut w_sep = TiffWriter::to_memory().unwrap();
    w_sep
        .configure_image(5, 3, 8, 3)
        .unwrap()
        .set_planar_config(PlanarConfig::Separate)
        .unwrap()
        .set_rows_per_strip(2)
        .unwrap();
    let sep_strip_data: Vec<u8> = (0u8..45).collect();
    w_sep.write_image_bytes(&sep_strip_data).unwrap();
    let mut r_sep = TiffReader::from_vec(w_sep.finish_into_bytes().unwrap()).unwrap();
    assert_eq!(r_sep.read_image_bytes().unwrap(), sep_strip_data);

    let mut w_sep_tile = TiffWriter::to_memory().unwrap();
    w_sep_tile
        .configure_image(20, 18, 8, 3)
        .unwrap()
        .set_planar_config(PlanarConfig::Separate)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap();
    let sep_tile_data: Vec<u8> = (0..(20 * 18 * 3)).map(|i| (i % 251) as u8).collect();
    w_sep_tile.write_image_bytes(&sep_tile_data).unwrap();
    let mut r_sep_tile = TiffReader::from_vec(w_sep_tile.finish_into_bytes().unwrap()).unwrap();
    assert_eq!(r_sep_tile.read_image_bytes().unwrap(), sep_tile_data);

    // Sub-byte 4-bit edge-clipped non-square tiled roundtrip (21x19, tiles 16x16 -> row_bytes = 11)
    let mut w_sub4 = TiffWriter::to_memory().unwrap();
    w_sub4
        .configure_image(21, 19, 4, 1)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap();
    let sub4_data: Vec<u8> = (0..(19 * 11)).map(|i| (i * 17) as u8).collect();
    w_sub4.write_image_bytes(&sub4_data).unwrap();
    let mut r_sub4 = TiffReader::from_vec(w_sub4.finish_into_bytes().unwrap()).unwrap();
    assert_eq!(r_sub4.read_image_bytes().unwrap(), sub4_data);

    // Unexpected short strip cleanly fails instead of shifting subsequent rows
    let mut w_short = TiffWriter::to_memory().unwrap();
    w_short
        .configure_image(4, 4, 8, 1)
        .unwrap()
        .set_rows_per_strip(2)
        .unwrap();
    w_short.write_raw_strip(0, &[1, 2, 3]).unwrap();
    w_short.write_raw_strip(1, &[9; 8]).unwrap();
    let mut r_short = TiffReader::from_vec(w_short.finish_into_bytes().unwrap()).unwrap();
    assert!(r_short.read_image_bytes().is_err());
}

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

use tiff_codecs::{CodecRegistry, TiffPipeline};
use tiff_core::error::TiffError;
use tiff_core::tags;
use tiff_io::header::Endian;
use tiff_io::stream::MemoryIo;
use tiff_io::tag_value::TagValue;
use tiff_rgba::Orientation;

use super::*;
use crate::reader::TiffReader;
use crate::writer::TiffWriter;

#[test]
fn test_geotiff_tags_builder_and_roundtrip() {
    let empty = GeoTiffTags::new();
    assert!(empty.is_empty());

    let geo = GeoTiffTags::new()
        .with_pixel_scale([2.5, 2.5, 0.0])
        .with_tiepoints([0.0, 0.0, 0.0, 100.0, 200.0, 0.0])
        .with_transformation([
            1.0, 0.0, 0.0, 10.0, 0.0, -1.0, 0.0, 20.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
        ])
        .with_geo_key_directory([1, 1, 0, 1, 1024, 0, 1, 2])
        .with_geo_double_params([6378137.0, 298.257223563])
        .with_geo_ascii_params("WGS 84|")
        .with_gdal_metadata("<GDALMetadata><Item name=\"STAT\">ok</Item></GDALMetadata>")
        .with_gdal_nodata("nan");
    assert!(!geo.is_empty());
    assert_eq!(geo.pixel_scale(), Some(&[2.5, 2.5, 0.0][..]));
    assert_eq!(
        geo.tiepoints(),
        Some(&[0.0, 0.0, 0.0, 100.0, 200.0, 0.0][..])
    );
    assert_eq!(geo.transformation().unwrap().len(), 16);
    assert_eq!(
        geo.geo_key_directory(),
        Some(&[1, 1, 0, 1, 1024, 0, 1, 2][..])
    );
    assert_eq!(
        geo.geo_double_params(),
        Some(&[6378137.0, 298.257223563][..])
    );
    assert_eq!(geo.geo_ascii_params(), Some("WGS 84|"));
    assert_eq!(
        geo.gdal_metadata(),
        Some("<GDALMetadata><Item name=\"STAT\">ok</Item></GDALMetadata>")
    );
    assert_eq!(geo.gdal_nodata(), Some("nan"));

    let mut w = TiffWriter::to_memory().unwrap();
    w.configure_image(4, 4, 8, 1)
        .unwrap()
        .set_geotiff_tags(&geo)
        .unwrap();
    w.write_image_bytes(&[7u8; 16]).unwrap();
    let bytes = w.finish_into_bytes().unwrap();

    let r = TiffReader::from_vec(bytes).unwrap();
    assert_eq!(r.geotiff_tags(), geo);
}

#[test]
fn test_geotiff_helpers_edge_cases() {
    let mut pipe = TiffPipeline::create(Box::new(MemoryIo::new("mem")), "wl").unwrap();
    pipe.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]))
        .unwrap();

    // Non-double/float tag for read_f64_vec returns None, and Float converts cleanly.
    pipe.doc_mut()
        .unwrap()
        .current_dir()
        .get_field(tags::TIFFTAG_IMAGEWIDTH);
    assert!(read_f64_vec(&pipe, tags::TIFFTAG_IMAGEWIDTH).is_none());
    pipe.set_field(tags::TIFFTAG_XRESOLUTION, TagValue::Float(vec![72.0]))
        .unwrap();
    assert_eq!(
        read_f64_vec(&pipe, tags::TIFFTAG_XRESOLUTION),
        Some(vec![72.0])
    );

    // extract_subifd_offsets handles absent, u32/Ifd, u64/Ifd8, and non-integer fallback.
    assert!(extract_subifd_offsets(&pipe).is_empty());
    pipe.set_field(tags::TIFFTAG_SUBIFD, TagValue::Ifd(vec![128, 256]))
        .unwrap();
    assert_eq!(extract_subifd_offsets(&pipe), vec![128, 256]);
    pipe.set_field(tags::TIFFTAG_SUBIFD, TagValue::Ifd8(vec![512]))
        .unwrap();
    assert_eq!(extract_subifd_offsets(&pipe), vec![512]);
}

#[test]
fn test_directory_info_and_error_paths() {
    // Tiled BigTIFF DirectoryInfo
    let mut w = TiffWriter::to_memory_bigtiff().unwrap();
    w.configure_image(32, 32, 8, 3)
        .unwrap()
        .set_tile_dimensions(16, 16)
        .unwrap()
        .set_orientation(Orientation::RightTop)
        .unwrap()
        .set_compression(Compression::Lzw)
        .unwrap()
        .set_predictor(Predictor::Horizontal)
        .unwrap();
    w.write_image_bytes(&vec![1u8; 32 * 32 * 3]).unwrap();
    let bytes = w.finish_into_bytes().unwrap();

    let r = TiffReader::from_vec(bytes).unwrap();
    let info = r.directory_info().unwrap();
    assert_eq!(info.format, TiffFormat::BigTiff);
    assert_eq!(info.endian, Endian::host());
    assert_eq!(info.width, 32);
    assert_eq!(info.height, 32);
    assert!(info.is_tiled);
    assert_eq!(info.tile_width, Some(16));
    assert_eq!(info.tile_length, Some(16));
    assert_eq!(info.orientation, Orientation::RightTop);
    assert_eq!(info.compression, Compression::Lzw);
    assert_eq!(info.predictor, Predictor::Horizontal);

    // Invalid PlanarConfig / Predictor / Orientation on DirectoryInfo
    let mut pipe = TiffPipeline::create(Box::new(MemoryIo::new("bad")), "wl").unwrap();
    pipe.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![9]))
        .unwrap();
    assert!(matches!(
        DirectoryInfo::from_pipeline(&pipe),
        Err(TiffError::InvalidTagValue {
            tag: tags::TIFFTAG_PLANARCONFIG,
            ..
        })
    ));

    pipe.set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![1]))
        .unwrap();
    pipe.set_field(
        tags::TIFFTAG_COMPRESSION,
        TagValue::Short(vec![tags::COMPRESSION_LZW]),
    )
    .unwrap();
    pipe.set_field(tags::TIFFTAG_PREDICTOR, TagValue::Short(vec![99]))
        .unwrap();
    assert!(matches!(
        DirectoryInfo::from_pipeline(&pipe),
        Err(TiffError::InvalidTagValue {
            tag: tags::TIFFTAG_PREDICTOR,
            ..
        })
    ));

    pipe.set_field(tags::TIFFTAG_PREDICTOR, TagValue::Short(vec![1]))
        .unwrap();
    pipe.set_field(tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![42]))
        .unwrap();
    assert!(matches!(
        DirectoryInfo::from_pipeline(&pipe),
        Err(TiffError::InvalidTagValue {
            tag: tags::TIFFTAG_ORIENTATION,
            ..
        })
    ));

    // Empty custom pipe gives width=0, photometric=None, is_tiled=false
    let empty_pipe = TiffPipeline::from_document(
        tiff_io::TiffDocument::open(Box::new(MemoryIo::new("empty")), "w").unwrap(),
        CodecRegistry::new(),
    );
    let empty_info = DirectoryInfo::from_pipeline(&empty_pipe).unwrap();
    assert_eq!(empty_info.width, 0);
    assert_eq!(empty_info.photometric, None);
    assert!(!empty_info.is_tiled);
}

#[test]
fn test_contig_image_layout_validation_branches() {
    // Zero dimensions
    let pipe = TiffPipeline::create(Box::new(MemoryIo::new("z")), "wl").unwrap();
    assert!(ContigImageLayout::from_pipeline(&pipe, "test").is_err());

    // Separate multi-plane rejected
    let mut sep_pipe = TiffPipeline::create(Box::new(MemoryIo::new("sep")), "wl").unwrap();
    sep_pipe
        .set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]))
        .unwrap();
    sep_pipe
        .set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]))
        .unwrap();
    sep_pipe
        .set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .unwrap();
    sep_pipe
        .set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
        .unwrap();
    sep_pipe
        .set_field(tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![2]))
        .unwrap();
    assert!(matches!(
        ContigImageLayout::from_pipeline(&sep_pipe, "test"),
        Err(TiffError::Unsupported(_))
    ));

    // Subsampled packed YCbCr rejected
    let mut ycbcr_pipe = TiffPipeline::create(Box::new(MemoryIo::new("ycbcr")), "wl").unwrap();
    ycbcr_pipe
        .set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![4]))
        .unwrap();
    ycbcr_pipe
        .set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![4]))
        .unwrap();
    ycbcr_pipe
        .set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .unwrap();
    ycbcr_pipe
        .set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
        .unwrap();
    ycbcr_pipe
        .set_field(
            tags::TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![tags::PHOTOMETRIC_YCBCR]),
        )
        .unwrap();
    assert!(matches!(
        ContigImageLayout::from_pipeline(&ycbcr_pipe, "test"),
        Err(TiffError::Unsupported(_))
    ));

    // Tiled with zero TileLength
    let mut t0_pipe = TiffPipeline::create(Box::new(MemoryIo::new("t0")), "wl").unwrap();
    t0_pipe
        .set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16]))
        .unwrap();
    t0_pipe
        .set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16]))
        .unwrap();
    t0_pipe
        .set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]))
        .unwrap();
    assert!(ContigImageLayout::from_pipeline(&t0_pipe, "test").is_err());

    // Unaligned sub-byte tile width (tw=4, bps=1, spp=1)
    let mut unaligned_pipe =
        TiffPipeline::create(Box::new(MemoryIo::new("unaligned")), "wl").unwrap();
    unaligned_pipe
        .set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16]))
        .unwrap();
    unaligned_pipe
        .set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16]))
        .unwrap();
    unaligned_pipe
        .set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![1]))
        .unwrap();
    unaligned_pipe
        .set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![4]))
        .unwrap();
    unaligned_pipe
        .set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16]))
        .unwrap();
    assert!(matches!(
        ContigImageLayout::from_pipeline(&unaligned_pipe, "test"),
        Err(TiffError::Unsupported(_))
    ));

    // PixarLog tiled layout path computes user bits_per_pixel cleanly
    let mut pix_pipe = TiffPipeline::create(Box::new(MemoryIo::new("pix")), "wl").unwrap();
    pix_pipe
        .set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16]))
        .unwrap();
    pix_pipe
        .set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16]))
        .unwrap();
    pix_pipe
        .set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .unwrap();
    pix_pipe
        .set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
        .unwrap();
    pix_pipe
        .set_field(
            tags::TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![tags::PHOTOMETRIC_RGB]),
        )
        .unwrap();
    pix_pipe
        .set_field(
            tags::TIFFTAG_COMPRESSION,
            TagValue::Short(vec![tags::COMPRESSION_PIXARLOG]),
        )
        .unwrap();
    pix_pipe
        .set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]))
        .unwrap();
    pix_pipe
        .set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16]))
        .unwrap();
    let pix_layout = ContigImageLayout::from_pipeline(&pix_pipe, "test").unwrap();
    assert_eq!(pix_layout.bits_per_pixel, 24);

    // Multi-element Short tag exercises first_u16_defaulted fallback + apply_to_pipeline Err
    pix_pipe
        .set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8, 8]))
        .unwrap();
    assert_eq!(
        first_u16_defaulted(&pix_pipe, tags::TIFFTAG_BITSPERSAMPLE, 1),
        8
    );

    // Invalid YCbCr subsampling causes scanline_size64/tile_size64 error in ContigImageLayout
    let mut bad_sub = TiffPipeline::create(Box::new(MemoryIo::new("badsub")), "wl").unwrap();
    bad_sub
        .set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![8]))
        .unwrap();
    bad_sub
        .set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![8]))
        .unwrap();
    bad_sub
        .set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]))
        .unwrap();
    bad_sub
        .set_field(
            tags::TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![tags::PHOTOMETRIC_YCBCR]),
        )
        .unwrap();
    bad_sub
        .set_field(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![3, 3]))
        .unwrap();
    assert!(ContigImageLayout::from_pipeline(&bad_sub, "test").is_err());

    bad_sub
        .set_field(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![16]))
        .unwrap();
    bad_sub
        .set_field(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![16]))
        .unwrap();
    assert!(ContigImageLayout::from_pipeline(&bad_sub, "test").is_err());

    // Overflow total_bytes in ContigImageLayout (u32::MAX width * 4 spp * u32::MAX height)
    let mut ovf = TiffPipeline::create(Box::new(MemoryIo::new("ovf")), "wl").unwrap();
    ovf.set_field(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![u32::MAX]))
        .unwrap();
    ovf.set_field(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![u32::MAX]))
        .unwrap();
    ovf.set_field(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8]))
        .unwrap();
    ovf.set_field(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![4]))
        .unwrap();
    assert!(matches!(
        ContigImageLayout::from_pipeline(&ovf, "test"),
        Err(TiffError::IntegerOverflow { .. })
    ));

    // apply_to_pipeline error when pipe is on custom directory without GeoTIFF fields
    let mut custom_p = TiffPipeline::create(Box::new(MemoryIo::new("c")), "wl").unwrap();
    custom_p
        .doc_mut()
        .unwrap()
        .create_custom_directory(&tiff_io::FieldRegistry::empty())
        .unwrap();
    let geo_err = GeoTiffTags::new().with_pixel_scale([1.0, 1.0, 0.0]);
    assert!(geo_err.apply_to_pipeline(&mut custom_p).is_err());
}

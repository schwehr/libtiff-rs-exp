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
use crate::GLOBAL_EXTENDER_TEST_MUTEX;

#[test]
fn test_field_count_conversions_and_matching() {
    assert_eq!(FieldCount::from_raw(0), FieldCount::Fixed(0));
    assert_eq!(FieldCount::from_raw(1), FieldCount::Fixed(1));
    assert_eq!(FieldCount::from_raw(20), FieldCount::Fixed(20));
    assert_eq!(FieldCount::from_raw(-1), FieldCount::Variable16);
    assert_eq!(FieldCount::from_raw(-2), FieldCount::Spp);
    assert_eq!(FieldCount::from_raw(-3), FieldCount::Variable32);
    assert_eq!(FieldCount::from_raw(-4), FieldCount::Custom);
    assert_eq!(FieldCount::from_raw(-99), FieldCount::Custom);

    assert_eq!(FieldCount::Fixed(16).to_i32(), 16);
    assert_eq!(FieldCount::Variable16.to_i32(), -1);
    assert_eq!(FieldCount::Spp.to_i32(), -2);
    assert_eq!(FieldCount::Variable32.to_i32(), -3);
    assert_eq!(FieldCount::Custom.to_i32(), -4);

    assert!(!FieldCount::Fixed(1).is_variable());
    assert!(FieldCount::Variable16.is_variable());
    assert!(FieldCount::Spp.is_variable());
    assert!(FieldCount::Variable32.is_variable());
    assert!(FieldCount::Custom.is_variable());

    assert!(FieldCount::Fixed(3).matches_count(3, 1));
    assert!(!FieldCount::Fixed(3).matches_count(2, 1));
    assert!(FieldCount::Variable16.matches_count(65535, 1));
    assert!(!FieldCount::Variable16.matches_count(65536, 1));
    assert!(FieldCount::Variable32.matches_count(100_000, 1));
    assert!(FieldCount::Spp.matches_count(3, 3));
    assert!(FieldCount::Spp.matches_count(1, 0));
    assert!(!FieldCount::Spp.matches_count(2, 3));
    assert!(FieldCount::Custom.matches_count(12345, 1));
}

#[test]
fn test_set_get_field_type_sizes_and_counts() {
    use SetGetFieldType as SG;
    let all = [
        (SG::Undefined, 1, 0),
        (SG::Ascii, 1, 0),
        (SG::Uint8, 1, 0),
        (SG::Sint8, 1, 0),
        (SG::Uint16, 2, 0),
        (SG::Sint16, 2, 0),
        (SG::Uint32, 4, 0),
        (SG::Sint32, 4, 0),
        (SG::Uint64, 8, 0),
        (SG::Sint64, 8, 0),
        (SG::Float, 4, 0),
        (SG::Double, 8, 0),
        (SG::Ifd8, 8, 0),
        (SG::Int, 4, 0),
        (SG::Uint16Pair, 4, 0),
        (SG::C0Ascii, 1, 0),
        (SG::C0Uint8, 1, 0),
        (SG::C0Sint8, 1, 0),
        (SG::C0Uint16, 2, 0),
        (SG::C0Sint16, 2, 0),
        (SG::C0Uint32, 4, 0),
        (SG::C0Sint32, 4, 0),
        (SG::C0Uint64, 8, 0),
        (SG::C0Sint64, 8, 0),
        (SG::C0Float, 4, 0),
        (SG::C0Double, 8, 0),
        (SG::C0Ifd8, 8, 0),
        (SG::C16Ascii, 1, 2),
        (SG::C16Uint8, 1, 2),
        (SG::C16Sint8, 1, 2),
        (SG::C16Uint16, 2, 2),
        (SG::C16Sint16, 2, 2),
        (SG::C16Uint32, 4, 2),
        (SG::C16Sint32, 4, 2),
        (SG::C16Uint64, 8, 2),
        (SG::C16Sint64, 8, 2),
        (SG::C16Float, 4, 2),
        (SG::C16Double, 8, 2),
        (SG::C16Ifd8, 8, 2),
        (SG::C32Ascii, 1, 4),
        (SG::C32Uint8, 1, 4),
        (SG::C32Sint8, 1, 4),
        (SG::C32Uint16, 2, 4),
        (SG::C32Sint16, 2, 4),
        (SG::C32Uint32, 4, 4),
        (SG::C32Sint32, 4, 4),
        (SG::C32Uint64, 8, 4),
        (SG::C32Sint64, 8, 4),
        (SG::C32Float, 4, 4),
        (SG::C32Double, 8, 4),
        (SG::C32Ifd8, 8, 4),
        (SG::Other, 1, 0),
    ];

    for (idx, (sg, sz, cnt)) in all.into_iter().enumerate() {
        assert_eq!(sg as usize, idx);
        assert_eq!(sg.set_get_size(), sz, "size mismatch for {sg:?}");
        assert_eq!(sg.set_get_count_size(), cnt, "count size mismatch for {sg:?}");
    }
    assert_eq!(TiffSetGetFieldType::CUSTOM, SetGetFieldType::Other);
}

#[test]
fn test_built_in_tables_counts_and_subfields() {
    let core = core_tiff_fields();
    assert_eq!(core.len(), 153);

    let exif = exif_fields();
    assert_eq!(exif.len(), 81);

    let gps = gps_fields();
    assert_eq!(gps.len(), 32);

    let geo = geotiff_gdal_fields();
    assert_eq!(geo.len(), 10);
    assert_eq!(geotiff_and_gdal_fields().len(), 10);

    let reg = FieldRegistry::standard();
    let ext = FieldRegistry::with_extensions();
    assert!(!reg.is_empty());
    assert_eq!(reg.len(), ext.len());
    assert!(reg.len() > core.len() + geo.len());
    // Built-in descriptors borrow static names (`Cow::Borrowed`), avoiding heap allocations.
    assert!(core.iter().all(|d| matches!(d.name, Cow::Borrowed(_))));
    // `core_tiff()` contains strictly the 153 upstream core fields (no GeoTIFF/GDAL/codec-only tags).
    let core_reg = FieldRegistry::core_tiff();
    assert_eq!(core_reg.len(), 153);
    assert!(core_reg.field_with_tag(TIFFTAG_GEO_PIXEL_SCALE).is_none());
    assert!(core_reg.field_with_tag(tags::TIFFTAG_GDAL_METADATA).is_none());
    assert!(core_reg.field_with_tag(tags::TIFFTAG_GDAL_NODATA).is_none());
    assert!(core_reg.field_with_tag(tags::TIFFTAG_PREDICTOR).is_none());
    assert!(core_reg.field_with_tag(tags::TIFFTAG_JPEGTABLES).is_none());
    assert!(core_reg.field_with_tag(tags::TIFFTAG_JPEGQUALITY).is_none());
    assert!(core_reg.field_with_tag(tags::TIFFTAG_LERC_PARAMETERS).is_none());
    assert!(core_reg.field_with_tag(tags::TIFFTAG_ZSTD_LEVEL).is_none());
    assert!(core_reg.field_with_tag(tags::TIFFTAG_OSUBFILETYPE).unwrap().is_ignored());
    assert!(!core_reg.field_with_tag(tags::TIFFTAG_IMAGEWIDTH).unwrap().is_ignored());
    assert_eq!(FIELD_IGNORE, 0);

    // Codec fields per scheme match LibTIFF 4.7.2.
    assert!(codec_fields_for_scheme(COMPRESSION_NONE).is_empty());
    assert!(codec_fields_for_scheme(COMPRESSION_LZW)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_PREDICTOR));
    assert!(codec_fields_for_scheme(COMPRESSION_ADOBE_DEFLATE)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_ZIPQUALITY));
    assert!(codec_fields_for_scheme(COMPRESSION_DEFLATE)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_DEFLATE_SUBCODEC));
    assert!(codec_fields_for_scheme(COMPRESSION_JPEG)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_JPEGTABLES));
    assert!(codec_fields_for_scheme(COMPRESSION_OJPEG)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_JPEGQTABLES));
    assert!(codec_fields_for_scheme(COMPRESSION_CCITTRLE)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_FAXMODE));
    assert!(codec_fields_for_scheme(COMPRESSION_CCITTFAX3)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_GROUP3OPTIONS));
    assert!(codec_fields_for_scheme(COMPRESSION_CCITTFAX4)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_GROUP4OPTIONS));
    assert!(codec_fields_for_scheme(COMPRESSION_PIXARLOG)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_PIXARLOGDATAFMT));
    assert!(codec_fields_for_scheme(COMPRESSION_SGILOG)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_SGILOGDATAFMT));
    assert!(codec_fields_for_scheme(COMPRESSION_SGILOG24)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_SGILOGENCODE));
    assert!(codec_fields_for_scheme(COMPRESSION_LERC)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_LERC_PARAMETERS));
    assert!(codec_fields_for_scheme(COMPRESSION_LZMA)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_LZMAPRESET));
    assert!(codec_fields_for_scheme(COMPRESSION_ZSTD)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_ZSTD_LEVEL));
    assert!(codec_fields_for_scheme(COMPRESSION_WEBP)
        .iter()
        .any(|d| d.tag == tags::TIFFTAG_WEBP_LEVEL));
    assert!(codec_fields_for_scheme(65432).is_empty());

    // Subfields wired for EXIF and GPS
    let exif_ifd = reg
        .field_with_tag(tags::TIFFTAG_EXIFIFD)
        .expect("EXIFIFDOffset");
    assert_eq!(exif_ifd.name(), "EXIFIFDOffset");
    assert_eq!(exif_ifd.data_type(), TiffDataType::Long8);
    assert_eq!(exif_ifd.set_get_size(), 8);
    assert_eq!(exif_ifd.sub_fields.as_ref().map(Vec::len), Some(81));

    let gps_ifd = reg
        .field_with_tag(tags::TIFFTAG_GPSIFD)
        .expect("GPSIFDOffset");
    assert_eq!(gps_ifd.sub_fields.as_ref().map(Vec::len), Some(32));

    // Verify key LibTIFF 4.7.2 descriptors and accessors
    let width = reg.field_with_name("ImageWidth").expect("ImageWidth");
    assert_eq!(width.tag(), tags::TIFFTAG_IMAGEWIDTH);
    assert_eq!(width.data_type(), TiffDataType::Long);
    assert!(!width.pass_count());
    assert_eq!(width.read_count(), FieldCount::Fixed(1));
    assert_eq!(width.read_count_raw(), 1);
    assert_eq!(width.write_count(), FieldCount::Fixed(1));
    assert_eq!(width.write_count_raw(), 1);
    assert!(!width.is_anonymous());
    assert_eq!(width.set_get_size(), 4);
    assert_eq!(width.set_get_count_size(), 0);
    assert_eq!(reg.field_with_name("imagewidth"), None);

    let subifd = reg.field_with_tag(tags::TIFFTAG_SUBIFD).expect("SubIFD");
    assert!(subifd.pass_count());
    assert_eq!(subifd.set_get_size(), 8);
    assert_eq!(subifd.set_get_count_size(), 2);

    let page_num = reg
        .field_with_tag(tags::TIFFTAG_PAGENUMBER)
        .expect("PageNumber");
    assert_eq!(page_num.set_get_type, SetGetFieldType::Uint16Pair);
    assert_eq!(page_num.set_get_size(), 4);

    // GeoTIFF, GDAL, DNG, and pseudo-tags present
    for expected_tag in [
        TIFFTAG_GEO_PIXEL_SCALE,
        tags::TIFFTAG_IRASB_TRANSORMATION_MATRIX,
        tags::TIFFTAG_MODELTIEPOINTTAG,
        tags::TIFFTAG_MODELTRANSFORMATIONTAG,
        TIFFTAG_GEO_KEY_DIRECTORY,
        TIFFTAG_GEO_DOUBLE_PARAMS,
        TIFFTAG_GEO_ASCII_PARAMS,
        tags::TIFFTAG_GDAL_METADATA,
        tags::TIFFTAG_GDAL_NODATA,
        tags::TIFFTAG_RPCCOEFFICIENT,
        tags::TIFFTAG_MATTEING,
        tags::TIFFTAG_DATATYPE,
        tags::TIFFTAG_IMAGEDEPTH,
        tags::TIFFTAG_TILEDEPTH,
        tags::TIFFTAG_ILLUMINANTDATA3,
        tags::TIFFTAG_FAXMODE,
        tags::TIFFTAG_LERC_MAXZERROR,
        tags::TIFFTAG_WEBP_LOSSLESS_EXACT,
        tags::TIFFTAG_DEFLATE_SUBCODEC,
    ] {
        assert!(
            reg.field_with_tag(expected_tag).is_some(),
            "missing tag {expected_tag}"
        );
    }

    // Core, EXIF, GPS registries
    let mut core_reg = FieldRegistry::core_tiff();
    assert_eq!(core_reg.len(), 153);
    assert_eq!(
        core_reg.merge_descriptors(codec_fields_for_scheme(COMPRESSION_LZW)),
        1
    );
    assert!(core_reg.field_with_tag(tags::TIFFTAG_PREDICTOR).is_some());
    assert_eq!(core_reg.merge_descriptors(&[]), 0);
    assert_eq!(
        core_reg.merge_descriptors(geotiff_and_gdal_fields()),
        10
    );
    assert!(core_reg.field_with_tag(TIFFTAG_GEO_PIXEL_SCALE).is_some());
    let exif_reg = FieldRegistry::exif();
    assert_eq!(exif_reg.len(), 81);
    assert_eq!(
        exif_reg
            .field_with_tag(tags::EXIFTAG_EXPOSURETIME)
            .unwrap()
            .name(),
        "ExposureTime"
    );
    let gps_reg = FieldRegistry::gps();
    assert_eq!(gps_reg.len(), 32);
    assert_eq!(
        gps_reg
            .field_with_tag(tags::GPSTAG_LATITUDE)
            .unwrap()
            .set_get_size(),
        8
    );

    let empty = FieldRegistry::empty();
    assert!(empty.is_empty());
    assert!(empty.fields().is_empty());
    assert!(!format!("{empty:?}").is_empty());
    let def = FieldRegistry::default();
    assert_eq!(def.len(), reg.len());
}

#[test]
fn test_check_type_compatibility() {
    let reg = FieldRegistry::standard();
    let width = reg.field_with_tag(tags::TIFFTAG_IMAGEWIDTH).unwrap();
    assert!(width.check_type(TiffDataType::Long));
    assert!(width.check_type(TiffDataType::Short));
    assert!(width.check_type(TiffDataType::Byte));
    assert!(!width.check_type(TiffDataType::Float));
    assert!(!width.check_type(TiffDataType::Ascii));
    assert!(!width.check_type(TiffDataType::Notype));

    let smin = reg.field_with_tag(tags::TIFFTAG_SMINSAMPLEVALUE).unwrap();
    assert!(smin.check_type(TiffDataType::Float));
    assert!(smin.check_type(TiffDataType::Notype));

    let doc = reg.field_with_tag(tags::TIFFTAG_DOCUMENTNAME).unwrap();
    assert!(doc.check_type(TiffDataType::Ascii));
    assert!(doc.check_type(TiffDataType::Byte));
    assert!(!doc.check_type(TiffDataType::Long));

    let dng = reg.field_with_tag(tags::TIFFTAG_DNGVERSION).unwrap();
    assert!(dng.check_type(TiffDataType::Byte));
    assert!(dng.check_type(TiffDataType::Undefined));
    assert!(!dng.check_type(TiffDataType::Short));

    let xres = reg.field_with_tag(tags::TIFFTAG_XRESOLUTION).unwrap();
    assert!(xres.check_type(TiffDataType::Rational));
    assert!(xres.check_type(TiffDataType::Double));
    assert!(xres.check_type(TiffDataType::Long));
    assert!(!xres.check_type(TiffDataType::Ascii));
}

#[test]
fn test_registry_find_merge_and_anonymous() {
    let mut reg = FieldRegistry::core_tiff();

    // find_field exact vs TIFF_ANY vs mismatch
    assert!(reg
        .find_field(tags::TIFFTAG_IMAGEWIDTH, TiffDataType::Long)
        .is_some());
    assert!(reg
        .find_field(tags::TIFFTAG_IMAGEWIDTH, TiffDataType::Short)
        .is_none());
    assert!(reg
        .find_field(tags::TIFFTAG_IMAGEWIDTH, TiffDataType::Notype)
        .is_some());
    assert!(reg.find_field(61999, TiffDataType::Notype).is_none());

    // Upstream TIFFMergeFieldInfo validation:
    // - read_count / write_count < -3 rejected atomically
    // - read_count / write_count == 0 rejected unless field_bit == FIELD_IGNORE (0)
    // - TIFF_NOTYPE accepted (maps to SetGetFieldType::Undefined)
    let bad_neg4 = [
        FieldInfo {
            tag: 60000,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Short,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "ValidFirst".to_owned(),
        },
        FieldInfo {
            tag: 60001,
            read_count: -4,
            write_count: 1,
            field_type: TiffDataType::Short,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "InvalidCount".to_owned(),
        },
    ];
    assert!(reg.merge_field_info(&bad_neg4).is_err());
    assert!(reg.field_with_tag(60000).is_none());

    let bad_zero = [FieldInfo {
        tag: 60002,
        read_count: 0,
        write_count: 1,
        field_type: TiffDataType::Short,
        field_bit: FIELD_CUSTOM,
        ok_to_change: true,
        pass_count: false,
        name: "InvalidZeroNonIgnore".to_owned(),
    }];
    assert!(reg.merge_field_info(&bad_zero).is_err());
    assert!(reg.field_with_tag(60002).is_none());

    // TIFF_NOTYPE and field_bit == FIELD_IGNORE with 0 counts are accepted per LibTIFF 4.7.2.
    let notype_and_ignored = [
        FieldInfo {
            tag: 60003,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Notype,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "ValidNoType".to_owned(),
        },
        FieldInfo {
            tag: 60004,
            read_count: 0,
            write_count: 0,
            field_type: TiffDataType::Notype,
            field_bit: FIELD_IGNORE,
            ok_to_change: false,
            pass_count: false,
            name: "IgnoredTag".to_owned(),
        },
    ];
    assert_eq!(reg.merge_field_info(&notype_and_ignored).unwrap(), 2);
    let nt_desc = reg.field_with_tag(60003).unwrap();
    assert_eq!(nt_desc.set_get_type, SetGetFieldType::Undefined);
    assert_eq!(nt_desc.set_get_size(), 1);
    assert_eq!(nt_desc.set_get_count_size(), 0);
    assert!(reg.field_with_tag(60004).unwrap().is_ignored());

    // Merge all types across scalar / C0 / C16 / C32 / Ascii / fallback
    let custom = [
        FieldInfo {
            tag: 60010,
            read_count: -1,
            write_count: -1,
            field_type: TiffDataType::Ascii,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomAsciiVar".to_owned(),
        },
        FieldInfo {
            tag: 60011,
            read_count: 4,
            write_count: 4,
            field_type: TiffDataType::Ascii,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomAscii4".to_owned(),
        },
        FieldInfo {
            tag: 60012,
            read_count: -1,
            write_count: -1,
            field_type: TiffDataType::Ascii,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: true,
            name: "CustomAscii16".to_owned(),
        },
        FieldInfo {
            tag: 60013,
            read_count: -3,
            write_count: -3,
            field_type: TiffDataType::Ascii,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: true,
            name: "CustomAscii32".to_owned(),
        },
        FieldInfo {
            tag: 60014,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Sbyte,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomSByte1".to_owned(),
        },
        FieldInfo {
            tag: 60015,
            read_count: 2,
            write_count: 2,
            field_type: TiffDataType::Sshort,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomSShort2".to_owned(),
        },
        FieldInfo {
            tag: 60016,
            read_count: -1,
            write_count: -1,
            field_type: TiffDataType::Slong,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: true,
            name: "CustomSLong16".to_owned(),
        },
        FieldInfo {
            tag: 60017,
            read_count: -3,
            write_count: -3,
            field_type: TiffDataType::Slong8,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: true,
            name: "CustomSLong8_32".to_owned(),
        },
        FieldInfo {
            tag: 60018,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Long8,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomLong8_1".to_owned(),
        },
        FieldInfo {
            tag: 60019,
            read_count: -1,
            write_count: -1,
            field_type: TiffDataType::Byte,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "CustomByteVarNoPass".to_owned(),
        },
        FieldInfo {
            tag: 60020,
            read_count: 2,
            write_count: 2,
            field_type: TiffDataType::Short,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: true,
            name: "CustomShort2Pass".to_owned(),
        },
        FieldInfo {
            tag: 60021,
            read_count: -1,
            write_count: -1,
            field_type: TiffDataType::Ifd,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: true,
            name: "CustomIfd16".to_owned(),
        },
        // Duplicate of existing tag is skipped
        FieldInfo {
            tag: tags::TIFFTAG_IMAGEWIDTH,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Short,
            field_bit: FIELD_CUSTOM,
            ok_to_change: false,
            pass_count: false,
            name: "DuplicateImageWidth".to_owned(),
        },
    ];
    let added = reg.merge_field_info(&custom).expect("merge ok");
    assert_eq!(added, custom.len() - 1);
    assert_eq!(
        reg.field_with_tag(60010).unwrap().set_get_type,
        SetGetFieldType::Ascii
    );
    assert_eq!(
        reg.field_with_tag(60011).unwrap().set_get_type,
        SetGetFieldType::C0Ascii
    );
    assert_eq!(
        reg.field_with_tag(60012).unwrap().set_get_type,
        SetGetFieldType::C16Ascii
    );
    assert_eq!(
        reg.field_with_tag(60013).unwrap().set_get_type,
        SetGetFieldType::C32Ascii
    );
    assert_eq!(
        reg.field_with_tag(60014).unwrap().set_get_type,
        SetGetFieldType::Sint8
    );
    assert_eq!(
        reg.field_with_tag(60015).unwrap().set_get_type,
        SetGetFieldType::C0Sint16
    );
    assert_eq!(
        reg.field_with_tag(60016).unwrap().set_get_type,
        SetGetFieldType::C16Sint32
    );
    assert_eq!(
        reg.field_with_tag(60017).unwrap().set_get_type,
        SetGetFieldType::C32Sint64
    );
    assert_eq!(
        reg.field_with_tag(60018).unwrap().set_get_type,
        SetGetFieldType::Uint64
    );
    assert_eq!(
        reg.field_with_tag(60019).unwrap().set_get_type,
        SetGetFieldType::Undefined
    );
    assert_eq!(
        reg.field_with_tag(60020).unwrap().set_get_type,
        SetGetFieldType::Undefined
    );
    assert_eq!(
        reg.field_with_tag(60021).unwrap().set_get_type,
        SetGetFieldType::C16Ifd8
    );
    assert_eq!(
        reg.field_with_tag(tags::TIFFTAG_IMAGEWIDTH).unwrap().name(),
        "ImageWidth"
    );

    // Verify FieldInfo -> SetGetFieldType across all 16 TiffDataType variants and groups
    let mut next_tag = 60100u32;
    let all_types = [
        TiffDataType::Byte,
        TiffDataType::Ascii,
        TiffDataType::Short,
        TiffDataType::Long,
        TiffDataType::Rational,
        TiffDataType::Sbyte,
        TiffDataType::Undefined,
        TiffDataType::Sshort,
        TiffDataType::Slong,
        TiffDataType::Srational,
        TiffDataType::Float,
        TiffDataType::Double,
        TiffDataType::Ifd,
        TiffDataType::Long8,
        TiffDataType::Slong8,
        TiffDataType::Ifd8,
    ];
    for dt in all_types {
        for (rc, wc, pass) in [(1, 1, false), (2, 2, false), (-1, -1, true), (-3, -3, true)] {
            let t = next_tag;
            next_tag += 1;
            reg.merge_field_info(&[FieldInfo {
                tag: t,
                read_count: rc,
                write_count: wc,
                field_type: dt,
                field_bit: FIELD_CUSTOM,
                ok_to_change: true,
                pass_count: pass,
                name: format!("Bulk_{t}"),
            }])
            .expect("bulk merge ok");
            assert!(reg.field_with_tag(t).is_some());
        }
    }

    // Anonymous fields
    let anon = reg
        .register_anonymous(61234, TiffDataType::Short)
        .clone();
    assert_eq!(anon.name(), "Tag 61234");
    assert!(anon.is_anonymous());
    assert!(anon.pass_count());
    assert_eq!(anon.read_count(), FieldCount::Variable32);
    assert_eq!(anon.write_count(), FieldCount::Variable32);
    assert_eq!(anon.set_get_type, SetGetFieldType::C32Uint16);

    // Re-registering returns existing anonymous descriptor
    let anon_again = reg.register_anonymous(61234, TiffDataType::Short).clone();
    assert_eq!(anon_again, anon);

    // Regression: registering a second type for the same tag twice must NOT insert duplicates!
    let anon_long1 = reg.register_anonymous(61234, TiffDataType::Long).clone();
    let anon_long2 = reg.register_anonymous(61234, TiffDataType::Long).clone();
    assert_eq!(anon_long1, anon_long2);
    let count_61234 = reg.fields().iter().filter(|f| f.tag == 61234).count();
    assert_eq!(count_61234, 2);
    assert_eq!(
        reg.find_field(61234, TiffDataType::Long),
        Some(&anon_long1)
    );

    // Registering anonymous with Notype yields Undefined set_get_type cleanly
    let anon_nt = reg
        .register_anonymous(61235, TiffDataType::Notype)
        .clone();
    assert_eq!(anon_nt.set_get_type, SetGetFieldType::Undefined);

    // clear_anonymous_fields removes synthesized entries and is a no-op when already clean.
    reg.clear_anonymous_fields();
    assert!(reg.field_with_tag(61234).is_none());
    assert!(reg.field_with_tag(61235).is_none());
    assert!(reg.field_with_tag(tags::TIFFTAG_IMAGEWIDTH).is_some());
    reg.clear_anonymous_fields();

    // insert_descriptors_vec upgrades an existing anonymous entry when merging a concrete descriptor.
    let mut upg_reg = FieldRegistry::core_tiff();
    let anon_pred = upg_reg
        .register_anonymous(tags::TIFFTAG_PREDICTOR, TiffDataType::Short)
        .clone();
    assert!(anon_pred.is_anonymous());
    let added = upg_reg.merge_descriptors(codec_fields_for_scheme(COMPRESSION_LZW));
    assert_eq!(added, 0);
    let upgraded = upg_reg.field_with_tag(tags::TIFFTAG_PREDICTOR).unwrap();
    assert!(!upgraded.is_anonymous());
    assert_eq!(upgraded.name(), "Predictor");
    assert_eq!(upgraded.set_get_type, SetGetFieldType::Uint16);

    // Non-anonymous entries remain intact when merging another non-anonymous descriptor.
    assert_eq!(
        upg_reg.merge_descriptors(codec_fields_for_scheme(COMPRESSION_LZW)),
        0
    );

    // is_known_disk_codec_tag excludes core tags (< 65536 non-codec) and pseudo-tags (>= 65536).
    assert!(is_known_disk_codec_tag(tags::TIFFTAG_PREDICTOR));
    assert!(is_known_disk_codec_tag(tags::TIFFTAG_GROUP3OPTIONS));
    assert!(is_known_disk_codec_tag(tags::TIFFTAG_GROUP4OPTIONS));
    assert!(is_known_disk_codec_tag(tags::TIFFTAG_JPEGTABLES));
    assert!(is_known_disk_codec_tag(tags::TIFFTAG_LERC_PARAMETERS));
    assert!(!is_known_disk_codec_tag(tags::TIFFTAG_IMAGEWIDTH));
    assert!(!is_known_disk_codec_tag(tags::TIFFTAG_COMPRESSION));
    assert!(!is_known_disk_codec_tag(tags::TIFFTAG_JPEGQUALITY));
    assert!(is_known_codec_or_pseudo_tag(tags::TIFFTAG_JPEGQUALITY));
}

#[test]
fn test_per_registry_and_global_tag_extenders_reentrant() {
    let mut reg = FieldRegistry::core_tiff();
    reg.apply_extender(); // None branch
    let prev = reg.set_extender(Some(Arc::new(|r| {
        let _ = r.merge_field_info(&[FieldInfo {
            tag: 60500,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Long,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "LocalExtTag".to_owned(),
        }]);
    })));
    assert!(prev.is_none());
    reg.apply_extender();
    assert!(reg.field_with_tag(60500).is_some());

    // Global tag extender lock-free reentrancy test
    let _guard = GLOBAL_EXTENDER_TEST_MUTEX.lock().unwrap();
    let old = set_tag_extender(None);
    assert!(old.is_none());
    invoke_tag_extender(&mut reg);

    let test_tid = std::thread::current().id();
    set_tag_extender(Some(Arc::new(move |r| {
        if std::thread::current().id() != test_tid {
            return;
        }
        // Re-entrantly inspect & clear global extender inside callback (must not deadlock)
        let cur = get_tag_extender();
        assert!(cur.is_some());
        let _ = set_tag_extender(None);
        let _ = r.merge_field_info(&[FieldInfo {
            tag: 60501,
            read_count: 1,
            write_count: 1,
            field_type: TiffDataType::Double,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: false,
            name: "GlobalExtTag".to_owned(),
        }]);
    })));
    invoke_tag_extender(&mut reg);
    assert!(reg.field_with_tag(60501).is_some());
    assert!(get_tag_extender().is_none());
}

#[test]
fn test_format_directory_fields_and_flags() {
    let mut reg = FieldRegistry::standard();
    let mut pairs: Vec<(FieldDescriptor, TagValue)> = Vec::new();

    let mut add = |tag: u32, val: TagValue| {
        let desc = reg.field_with_tag(tag).expect("known tag").clone();
        pairs.push((desc, val));
    };

    add(
        tags::TIFFTAG_SUBFILETYPE,
        TagValue::Long(vec![
            FILETYPE_REDUCEDIMAGE | FILETYPE_PAGE | FILETYPE_MASK,
        ]),
    );
    add(tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16]));
    add(tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16]));
    add(tags::TIFFTAG_IMAGEDEPTH, TagValue::Long(vec![2]));
    add(tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![8]));
    add(tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![8]));
    add(tags::TIFFTAG_TILEDEPTH, TagValue::Long(vec![1]));
    add(tags::TIFFTAG_XRESOLUTION, TagValue::Rational(vec![(300, 1)]));
    add(tags::TIFFTAG_YRESOLUTION, TagValue::Rational(vec![(300, 1)]));
    add(
        tags::TIFFTAG_RESOLUTIONUNIT,
        TagValue::Short(vec![RESUNIT_INCH]),
    );
    add(tags::TIFFTAG_XPOSITION, TagValue::Rational(vec![(1, 2)]));
    add(tags::TIFFTAG_YPOSITION, TagValue::Rational(vec![(3, 2)]));
    add(tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8, 8]));
    add(
        tags::TIFFTAG_SAMPLEFORMAT,
        TagValue::Short(vec![SAMPLEFORMAT_UINT, SAMPLEFORMAT_UINT, SAMPLEFORMAT_UINT]),
    );
    add(
        tags::TIFFTAG_COMPRESSION,
        TagValue::Short(vec![COMPRESSION_LZW]),
    );
    add(
        tags::TIFFTAG_PHOTOMETRIC,
        TagValue::Short(vec![PHOTOMETRIC_RGB]),
    );
    add(
        tags::TIFFTAG_INKNAMES,
        TagValue::from_str_list(["Cyan", "Magenta"]),
    );
    add(tags::TIFFTAG_NUMBEROFINKS, TagValue::Short(vec![2]));
    add(
        tags::TIFFTAG_THRESHHOLDING,
        TagValue::Short(vec![THRESHHOLD_HALFTONE]),
    );
    add(
        tags::TIFFTAG_FILLORDER,
        TagValue::Short(vec![FILLORDER_MSB2LSB]),
    );
    add(
        tags::TIFFTAG_ORIENTATION,
        TagValue::Short(vec![ORIENTATION_TOPLEFT]),
    );
    add(tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3]));
    add(tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16]));
    add(tags::TIFFTAG_MINSAMPLEVALUE, TagValue::Short(vec![1, 1, 1]));
    add(tags::TIFFTAG_MAXSAMPLEVALUE, TagValue::Short(vec![254, 254, 254]));
    add(tags::TIFFTAG_SMINSAMPLEVALUE, TagValue::Double(vec![0.25]));
    add(tags::TIFFTAG_SMAXSAMPLEVALUE, TagValue::Double(vec![0.75]));
    add(
        tags::TIFFTAG_PLANARCONFIG,
        TagValue::Short(vec![PLANARCONFIG_CONTIG]),
    );
    add(tags::TIFFTAG_PAGENUMBER, TagValue::Short(vec![1, 4]));
    add(tags::TIFFTAG_HALFTONEHINTS, TagValue::Short(vec![10, 240]));
    add(tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2]));
    add(
        tags::TIFFTAG_YCBCRPOSITIONING,
        TagValue::Short(vec![tags::YCBCRPOSITION_COSITED]),
    );
    add(
        tags::TIFFTAG_EXTRASAMPLES,
        TagValue::Short(vec![EXTRASAMPLE_ASSOCALPHA, 99]),
    );
    add(
        tags::TIFFTAG_PREDICTOR,
        TagValue::Short(vec![PREDICTOR_HORIZONTAL]),
    );
    add(
        tags::TIFFTAG_COLORMAP,
        TagValue::Short(vec![0, 65535, 10, 20, 30, 40]),
    );
    add(
        tags::TIFFTAG_REFERENCEBLACKWHITE,
        TagValue::Rational(vec![(0, 1), (255, 1), (0, 1), (255, 1), (0, 1), (255, 1)]),
    );
    add(tags::TIFFTAG_TRANSFERFUNCTION, TagValue::Short(vec![1, 2]));
    add(tags::TIFFTAG_GRAYRESPONSECURVE, TagValue::Short(vec![3, 4]));
    add(tags::TIFFTAG_SUBIFD, TagValue::Ifd8(vec![1024, 2048]));
    add(tags::TIFFTAG_STRIPOFFSETS, TagValue::Long8(vec![100, 200]));
    add(tags::TIFFTAG_STRIPBYTECOUNTS, TagValue::Long8(vec![50, 60]));
    add(tags::TIFFTAG_TILEOFFSETS, TagValue::Long(vec![300]));
    add(tags::TIFFTAG_TILEBYTECOUNTS, TagValue::Short(vec![70]));
    add(tags::TIFFTAG_JPEGQTABLES, TagValue::Long8(vec![500]));
    add(tags::TIFFTAG_JPEGDCTABLES, TagValue::Long8(vec![600]));
    add(tags::TIFFTAG_JPEGACTABLES, TagValue::Long8(vec![700]));
    add(tags::TIFFTAG_DOCUMENTNAME, TagValue::from_str("img.tif"));
    add(
        tags::TIFFTAG_WHITEPOINT,
        TagValue::Rational(vec![(3127, 10000), (329, 1000)]),
    );
    add(tags::TIFFTAG_DOTRANGE, TagValue::Short(vec![0, 255]));
    add(tags::TIFFTAG_XMLPACKET, TagValue::Byte(b"<xmp/>\0".to_vec()));
    add(tags::TIFFTAG_RICHTIFFIPTC, TagValue::Undefined(vec![1, 2, 3, 4]));
    add(tags::TIFFTAG_PHOTOSHOP, TagValue::Byte(vec![5, 6, 7]));
    add(tags::TIFFTAG_ICCPROFILE, TagValue::Undefined(vec![0; 16]));
    add(tags::TIFFTAG_STONITS, TagValue::Double(vec![12.5]));

    // Custom tags covering all remaining TagValue variants
    let custom_vals = [
        (61001, TiffDataType::Byte, TagValue::Byte(vec![1, 255])),
        (61002, TiffDataType::Sbyte, TagValue::SByte(vec![-5, 42])),
        (61003, TiffDataType::Sshort, TagValue::SShort(vec![-10, 10])),
        (61004, TiffDataType::Long, TagValue::Long(vec![1000, 2000])),
        (61005, TiffDataType::Slong, TagValue::SLong(vec![-1000, 1000])),
        (61006, TiffDataType::Long8, TagValue::Long8(vec![123456])),
        (61007, TiffDataType::Slong8, TagValue::SLong8(vec![-123456])),
        (61008, TiffDataType::Ifd, TagValue::Ifd(vec![0x100])),
        (61009, TiffDataType::Ifd8, TagValue::Ifd8(vec![0x2000])),
        (
            61010,
            TiffDataType::Undefined,
            TagValue::Undefined(vec![0xde, 0xad]),
        ),
        (61011, TiffDataType::Float, TagValue::Float(vec![1.5, -2.5])),
        (
            61012,
            TiffDataType::Double,
            TagValue::Double(vec![2.25, -0.5]),
        ),
        (
            61013,
            TiffDataType::Rational,
            TagValue::Rational(vec![(3, 4), (1, 0)]),
        ),
        (
            61014,
            TiffDataType::Srational,
            TagValue::SRational(vec![(-3, 4), (1, 0)]),
        ),
        (
            61015,
            TiffDataType::Ascii,
            TagValue::Ascii(vec![0xff, 0x00]),
        ),
    ];
    for (tag, dt, val) in custom_vals {
        let d = reg.register_anonymous(tag, dt).clone();
        pairs.push((d, val));
    }

    // Without optional flags
    let mut out_none = String::new();
    let refs: Vec<(&FieldDescriptor, &TagValue)> =
        pairs.iter().map(|(d, v)| (d, v)).collect();
    format_directory_fields(&mut out_none, refs.iter().copied(), 0).expect("fmt");
    assert!(out_none.contains("Subfile Type: reduced-resolution image/multi-page document/transparency mask"));
    assert!(out_none.contains("Image Width: 16 Image Length: 16 Image Depth: 2"));
    assert!(out_none.contains("Tile Width: 8 Tile Length: 8 Tile Depth: 1"));
    assert!(out_none.contains("Resolution: 300, 300 pixels/inch"));
    assert!(out_none.contains("Position: 0.5, 1.5"));
    assert!(out_none.contains("Bits/Sample: 8\n"));
    assert!(out_none.contains("Sample Format: unsigned integer\n"));
    assert!(out_none.contains("Ink Names: Cyan, Magenta\n"));
    assert!(out_none.contains("NumberOfInks: 2\n"));
    assert!(out_none.contains("Min Sample Value: 1\n"));
    assert!(out_none.contains("Max Sample Value: 254\n"));
    assert!(out_none.contains("SMin Sample Value: 0.25\n"));
    assert!(out_none.contains("SMax Sample Value: 0.75\n"));
    assert!(out_none.contains("Color Map: (present)"));
    assert!(out_none.contains("Reference Black/White:\n     0:     0   255"));
    assert!(out_none.contains("Transfer Function: (present)"));
    assert!(out_none.contains("Gray Response Curve: (present)"));
    assert!(out_none.contains("SubIFD Offsets:  1024  2048\n"));
    assert!(out_none.contains("White Point: 0.3127-0.329\n"));
    assert!(out_none.contains("Dot Range: 0-255\n"));
    assert!(out_none.contains("XMLPacket (XMP Metadata):\n<xmp/>\n"));
    assert!(out_none.contains("RichTIFFIPTC Data: <present>, 4 bytes\n"));
    assert!(out_none.contains("Photoshop Data: <present>, 3 bytes\n"));
    assert!(out_none.contains("ICC Profile: <present>, 16 bytes\n"));
    assert!(out_none.contains("Sample to Nits conversion factor: 12.5\n"));
    assert!(!out_none.contains("Strips:"));
    assert!(!out_none.contains("Tiles:"));
    assert!(!out_none.contains("JpegQTables:"));

    // Verify fixed LibTIFF 4.7.2 section order: core dims/bits/compression -> custom/metadata -> strips at END.
    let p_img = out_none.find("Image Width:").unwrap();
    let p_bps = out_none.find("Bits/Sample:").unwrap();
    let p_cmp = out_none.find("Compression Scheme:").unwrap();
    let p_doc = out_none.find("DocumentName:").unwrap();
    let p_tag = out_none.find("Tag 61001:").unwrap();
    assert!(p_img < p_bps && p_bps < p_cmp && p_cmp < p_doc && p_doc < p_tag);

    // With all TIFFPRINT_* flags
    let mut out_all = String::new();
    let all_flags = (TIFFPRINT_STRIPS
        | TIFFPRINT_CURVES
        | TIFFPRINT_COLORMAP
        | TIFFPRINT_JPEGQTABLES
        | TIFFPRINT_JPEGACTABLES) as u32;
    print_directory_tags(&mut out_all, refs, all_flags).expect("fmt all");
    assert!(out_all.contains("Color Map:\n       0:     0    10    30"));
    assert!(out_all.contains("Transfer Function:\n     0:     1"));
    assert!(out_all.contains("Gray Response Curve:\n     0:     3"));
    assert!(out_all.contains("2 Strips:"));
    assert!(out_all.contains("1 Tiles:"));
    assert!(out_all.contains("JpegQTables: 500"));
    assert!(out_all.contains("JpegDcTables: 600"));
    assert!(out_all.contains("JpegAcTables: 700"));
    assert!(out_all.contains("Tag 61001: 1,255"));
    assert!(out_all.contains("Tag 61008: 0x100"));
    assert!(out_all.contains("Tag 61010: 0xde,0xad"));
    assert!(out_all.contains("Tag 61013: 0.750000,0.000000"));
    assert!(out_all.contains("Tag 61014: -0.750000,0.000000"));
    assert!(out_all.contains("Tag 61015: <2 invalid UTF-8 bytes>"));
    assert!(out_all.find("Tag 61015:").unwrap() < out_all.find("2 Strips:").unwrap());

    // Cover fallback branches (SubfileType=0, unknown compression, unknown resolution unit,
    // mixed/scalar/empty BitsPerSample/SampleFormat, infinite RowsPerStrip, non-UTF8 XMLPacket,
    // Float/Double WhitePoint/RBW, short/wrong types, missing companion tags, Ifd/Ifd8 strile offsets)
    let fallback_pairs = [
        (
            reg.field_with_tag(tags::TIFFTAG_SUBFILETYPE)
                .unwrap()
                .clone(),
            TagValue::Long(vec![0]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_IMAGEWIDTH)
                .unwrap()
                .clone(),
            TagValue::Long(vec![32]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_TILEWIDTH)
                .unwrap()
                .clone(),
            TagValue::Long(vec![16]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_XRESOLUTION)
                .unwrap()
                .clone(),
            TagValue::Float(vec![72.0]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_RESOLUTIONUNIT)
                .unwrap()
                .clone(),
            TagValue::Short(vec![99]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_BITSPERSAMPLE)
                .unwrap()
                .clone(),
            TagValue::Short(vec![5, 6, 5]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_SAMPLEFORMAT)
                .unwrap()
                .clone(),
            TagValue::Short(vec![SAMPLEFORMAT_UINT, 99]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_ROWSPERSTRIP)
                .unwrap()
                .clone(),
            TagValue::Long(vec![u32::MAX]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_COMPRESSION)
                .unwrap()
                .clone(),
            TagValue::Short(vec![65000]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_PAGENUMBER)
                .unwrap()
                .clone(),
            TagValue::Short(vec![1]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_HALFTONEHINTS)
                .unwrap()
                .clone(),
            TagValue::Short(vec![1]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_YCBCRSUBSAMPLING)
                .unwrap()
                .clone(),
            TagValue::Short(vec![1]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_WHITEPOINT)
                .unwrap()
                .clone(),
            TagValue::Float(vec![0.5, 0.5]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_REFERENCEBLACKWHITE)
                .unwrap()
                .clone(),
            TagValue::Double(vec![0.0, 1.0]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_XMLPACKET)
                .unwrap()
                .clone(),
            TagValue::Byte(vec![0xff, 0xfe, 0x00]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_PREDICTOR)
                .unwrap()
                .clone(),
            TagValue::Short(vec![99]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_SUBIFD)
                .unwrap()
                .clone(),
            TagValue::Ifd8(Vec::new()),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_STRIPOFFSETS)
                .unwrap()
                .clone(),
            TagValue::Ascii(b"bad\0".to_vec()),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_TILEOFFSETS)
                .unwrap()
                .clone(),
            TagValue::Ifd8(vec![4096]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_TILEBYTECOUNTS)
                .unwrap()
                .clone(),
            TagValue::Ifd(vec![512]),
        ),
    ];
    let mut out_fb = String::new();
    let fb_refs: Vec<(&FieldDescriptor, &TagValue)> =
        fallback_pairs.iter().map(|(d, v)| (d, v)).collect();
    format_directory_fields(&mut out_fb, fb_refs, TIFFPRINT_STRIPS as u32).expect("fb");
    assert!(out_fb.contains("Subfile Type: (0 = 0x0)"));
    assert!(out_fb.contains("Image Width: 32\n"));
    assert!(out_fb.contains("Tile Width: 16\n"));
    assert!(out_fb.contains("Resolution: 72, 0 (unit 99 = 0x63)"));
    assert!(out_fb.contains("Bits/Sample: 5,6,5"));
    assert!(out_fb.contains("Sample Format: unsigned integer,99 (0x63)"));
    assert!(out_fb.contains("Rows/Strip: (infinite)"));
    assert!(out_fb.contains("White Point: 0.5-0.5"));
    assert!(out_fb.contains("XMLPacket (XMP Metadata): <present>, 3 bytes"));
    assert!(out_fb.contains("Predictor: unknown 99 (0x63)"));
    assert!(out_fb.contains("Compression Scheme: 65000 (0xfde8)"));
    assert!(out_fb.contains("0 Strips:"));
    assert!(out_fb.contains("1 Tiles:"));

    // Additional scalar/empty/short edge branches
    let scalar_edge_pairs = [
        (
            reg.field_with_tag(tags::TIFFTAG_BITSPERSAMPLE).unwrap().clone(),
            TagValue::Byte(vec![8]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_SAMPLEFORMAT).unwrap().clone(),
            TagValue::Byte(vec![u8::try_from(SAMPLEFORMAT_INT).unwrap()]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_XRESOLUTION).unwrap().clone(),
            TagValue::Rational(vec![(72, 1)]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_WHITEPOINT).unwrap().clone(),
            TagValue::Double(vec![0.3]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_REFERENCEBLACKWHITE).unwrap().clone(),
            TagValue::Double(vec![0.0]),
        ),
    ];
    let mut out_se = String::new();
    let se_refs: Vec<(&FieldDescriptor, &TagValue)> =
        scalar_edge_pairs.iter().map(|(d, v)| (d, v)).collect();
    format_directory_fields(&mut out_se, se_refs, 0).expect("se");
    assert!(out_se.contains("Bits/Sample: 8\n"));
    assert!(out_se.contains("Sample Format: signed integer\n"));
    assert!(out_se.contains("Resolution: 72, 0\n"));

    // Mismatched / empty TagValue type on special-formatted tags skips gracefully
    let mismatch_tags = [
        tags::TIFFTAG_SUBFILETYPE,
        tags::TIFFTAG_IMAGEWIDTH,
        tags::TIFFTAG_TILEWIDTH,
        tags::TIFFTAG_XRESOLUTION,
        tags::TIFFTAG_XPOSITION,
        tags::TIFFTAG_BITSPERSAMPLE,
        tags::TIFFTAG_SAMPLEFORMAT,
        tags::TIFFTAG_COMPRESSION,
        tags::TIFFTAG_PHOTOMETRIC,
        tags::TIFFTAG_EXTRASAMPLES,
        tags::TIFFTAG_INKNAMES,
        tags::TIFFTAG_NUMBEROFINKS,
        tags::TIFFTAG_THRESHHOLDING,
        tags::TIFFTAG_FILLORDER,
        tags::TIFFTAG_HALFTONEHINTS,
        tags::TIFFTAG_YCBCRSUBSAMPLING,
        tags::TIFFTAG_YCBCRPOSITIONING,
        tags::TIFFTAG_ORIENTATION,
        tags::TIFFTAG_SAMPLESPERPIXEL,
        tags::TIFFTAG_ROWSPERSTRIP,
        tags::TIFFTAG_MINSAMPLEVALUE,
        tags::TIFFTAG_MAXSAMPLEVALUE,
        tags::TIFFTAG_SMINSAMPLEVALUE,
        tags::TIFFTAG_SMAXSAMPLEVALUE,
        tags::TIFFTAG_PLANARCONFIG,
        tags::TIFFTAG_PAGENUMBER,
        tags::TIFFTAG_COLORMAP,
        tags::TIFFTAG_REFERENCEBLACKWHITE,
        tags::TIFFTAG_TRANSFERFUNCTION,
        tags::TIFFTAG_GRAYRESPONSECURVE,
        tags::TIFFTAG_WHITEPOINT,
        tags::TIFFTAG_DOTRANGE,
        tags::TIFFTAG_XMLPACKET,
        tags::TIFFTAG_RICHTIFFIPTC,
        tags::TIFFTAG_PHOTOSHOP,
        tags::TIFFTAG_ICCPROFILE,
        tags::TIFFTAG_STONITS,
        tags::TIFFTAG_PREDICTOR,
    ];
    let wrong_val = TagValue::SRational(vec![(1, 0)]);
    let mismatch_pairs: Vec<(FieldDescriptor, &TagValue)> = mismatch_tags
        .iter()
        .map(|&t| (reg.field_with_tag(t).unwrap().clone(), &wrong_val))
        .collect();
    let mut out_mm = String::new();
    let mm_refs: Vec<(&FieldDescriptor, &TagValue)> =
        mismatch_pairs.iter().map(|(d, v)| (d, *v)).collect();
    format_directory_fields(&mut out_mm, mm_refs, all_flags).expect("mismatch ok");
    assert!(out_mm.is_empty());

    let empty_shorts = [
        (
            reg.field_with_tag(tags::TIFFTAG_BITSPERSAMPLE).unwrap().clone(),
            TagValue::Short(Vec::new()),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_SAMPLEFORMAT).unwrap().clone(),
            TagValue::Short(Vec::new()),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_XMLPACKET).unwrap().clone(),
            TagValue::Byte(vec![0, 0]),
        ),
    ];
    let mut out_es = String::new();
    let es_refs: Vec<(&FieldDescriptor, &TagValue)> =
        empty_shorts.iter().map(|(d, v)| (d, v)).collect();
    format_directory_fields(&mut out_es, es_refs, 0).expect("es");
    assert!(out_es.contains("XMLPacket (XMP Metadata):\n\n"));
}

struct FailAfterWriter {
    remaining: usize,
}

impl fmt::Write for FailAfterWriter {
    fn write_str(&mut self, _s: &str) -> fmt::Result {
        if self.remaining == 0 {
            return Err(fmt::Error);
        }
        self.remaining -= 1;
        Ok(())
    }
}

#[test]
fn test_format_directory_fields_write_error_propagation() {
    let reg = FieldRegistry::standard();
    let tags_and_vals = [
        (tags::TIFFTAG_SUBFILETYPE, TagValue::Long(vec![FILETYPE_REDUCEDIMAGE])),
        (tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![10])),
        (tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![20])),
        (tags::TIFFTAG_IMAGEDEPTH, TagValue::Long(vec![1])),
        (tags::TIFFTAG_TILEWIDTH, TagValue::Long(vec![8])),
        (tags::TIFFTAG_TILELENGTH, TagValue::Long(vec![8])),
        (tags::TIFFTAG_TILEDEPTH, TagValue::Long(vec![1])),
        (tags::TIFFTAG_XRESOLUTION, TagValue::Rational(vec![(72, 1)])),
        (tags::TIFFTAG_YRESOLUTION, TagValue::Rational(vec![(72, 1)])),
        (tags::TIFFTAG_RESOLUTIONUNIT, TagValue::Short(vec![RESUNIT_CENTIMETER])),
        (tags::TIFFTAG_XPOSITION, TagValue::Rational(vec![(1, 2)])),
        (tags::TIFFTAG_YPOSITION, TagValue::Rational(vec![(3, 2)])),
        (tags::TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8, 8])),
        (tags::TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![SAMPLEFORMAT_UINT])),
        (tags::TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_NONE])),
        (tags::TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB])),
        (tags::TIFFTAG_INKNAMES, TagValue::from_str_list(["A", "B"])),
        (tags::TIFFTAG_NUMBEROFINKS, TagValue::Short(vec![2])),
        (tags::TIFFTAG_THRESHHOLDING, TagValue::Short(vec![THRESHHOLD_BILEVEL])),
        (tags::TIFFTAG_FILLORDER, TagValue::Short(vec![FILLORDER_MSB2LSB])),
        (tags::TIFFTAG_ORIENTATION, TagValue::Short(vec![ORIENTATION_TOPLEFT])),
        (tags::TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])),
        (tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16])),
        (tags::TIFFTAG_MINSAMPLEVALUE, TagValue::Short(vec![0])),
        (tags::TIFFTAG_MAXSAMPLEVALUE, TagValue::Short(vec![255])),
        (tags::TIFFTAG_SMINSAMPLEVALUE, TagValue::Double(vec![0.0])),
        (tags::TIFFTAG_SMAXSAMPLEVALUE, TagValue::Double(vec![1.0])),
        (tags::TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG])),
        (tags::TIFFTAG_PAGENUMBER, TagValue::Short(vec![1, 2])),
        (tags::TIFFTAG_HALFTONEHINTS, TagValue::Short(vec![0, 255])),
        (tags::TIFFTAG_YCBCRSUBSAMPLING, TagValue::Short(vec![2, 2])),
        (tags::TIFFTAG_YCBCRPOSITIONING, TagValue::Short(vec![tags::YCBCRPOSITION_CENTERED])),
        (tags::TIFFTAG_EXTRASAMPLES, TagValue::Short(vec![EXTRASAMPLE_UNSPECIFIED])),
        (tags::TIFFTAG_PREDICTOR, TagValue::Short(vec![PREDICTOR_NONE])),
        (tags::TIFFTAG_COLORMAP, TagValue::Short(vec![1, 2, 3])),
        (tags::TIFFTAG_REFERENCEBLACKWHITE, TagValue::Rational(vec![(0, 1), (1, 1)])),
        (tags::TIFFTAG_TRANSFERFUNCTION, TagValue::Short(vec![1, 2])),
        (tags::TIFFTAG_GRAYRESPONSECURVE, TagValue::Short(vec![3, 4])),
        (tags::TIFFTAG_SUBIFD, TagValue::Ifd(vec![500])),
        (tags::TIFFTAG_WHITEPOINT, TagValue::Rational(vec![(1, 3), (1, 3)])),
        (tags::TIFFTAG_DOTRANGE, TagValue::Short(vec![0, 255])),
        (tags::TIFFTAG_XMLPACKET, TagValue::Byte(b"<x/>\0".to_vec())),
        (tags::TIFFTAG_RICHTIFFIPTC, TagValue::Undefined(vec![1])),
        (tags::TIFFTAG_PHOTOSHOP, TagValue::Byte(vec![2])),
        (tags::TIFFTAG_ICCPROFILE, TagValue::Undefined(vec![3])),
        (tags::TIFFTAG_STONITS, TagValue::Double(vec![1.0])),
        (tags::TIFFTAG_STRIPOFFSETS, TagValue::Long(vec![100])),
        (tags::TIFFTAG_STRIPBYTECOUNTS, TagValue::Long(vec![50])),
        (tags::TIFFTAG_TILEOFFSETS, TagValue::Long(vec![200])),
        (tags::TIFFTAG_TILEBYTECOUNTS, TagValue::Long(vec![60])),
        (tags::TIFFTAG_JPEGQTABLES, TagValue::Long8(vec![200])),
        (tags::TIFFTAG_JPEGACTABLES, TagValue::Long8(vec![300])),
        (tags::TIFFTAG_DOCUMENTNAME, TagValue::from_str("x")),
    ];
    let pairs: Vec<(FieldDescriptor, TagValue)> = tags_and_vals
        .into_iter()
        .map(|(t, v)| (reg.field_with_tag(t).unwrap().clone(), v))
        .collect();
    let refs: Vec<(&FieldDescriptor, &TagValue)> =
        pairs.iter().map(|(d, v)| (d, v)).collect();
    let all_flags = (TIFFPRINT_STRIPS
        | TIFFPRINT_CURVES
        | TIFFPRINT_COLORMAP
        | TIFFPRINT_JPEGQTABLES
        | TIFFPRINT_JPEGACTABLES) as u32;

    for flags in [0u32, all_flags] {
        let mut succeeded = false;
        for limit in 0..2000 {
            let mut w = FailAfterWriter { remaining: limit };
            if format_directory_fields(&mut w, refs.iter().copied(), flags).is_ok() {
                succeeded = true;
                break;
            }
        }
        assert!(succeeded);
    }

    // Exercise infinite RowsPerStrip and non-UTF8 XMLPacket write error propagation too.
    let extra_err = [
        (
            reg.field_with_tag(tags::TIFFTAG_ROWSPERSTRIP).unwrap().clone(),
            TagValue::Long(vec![u32::MAX]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_XMLPACKET).unwrap().clone(),
            TagValue::Byte(vec![0xff, 0xfe]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_BITSPERSAMPLE).unwrap().clone(),
            TagValue::Short(vec![5, 6]),
        ),
        (
            reg.field_with_tag(tags::TIFFTAG_SAMPLEFORMAT).unwrap().clone(),
            TagValue::Short(vec![SAMPLEFORMAT_UINT, SAMPLEFORMAT_INT]),
        ),
    ];
    let extra_refs: Vec<(&FieldDescriptor, &TagValue)> =
        extra_err.iter().map(|(d, v)| (d, v)).collect();
    let mut w0 = FailAfterWriter { remaining: 0 };
    assert!(format_directory_fields(&mut w0, extra_refs.iter().copied(), 0).is_err());
    let mut succeeded = false;
    for limit in 0..100 {
        let mut w = FailAfterWriter { remaining: limit };
        if format_directory_fields(&mut w, extra_refs.iter().copied(), 0).is_ok() {
            succeeded = true;
            break;
        }
    }
    assert!(succeeded);

    // Built-in non-anonymous JPEGTables is omitted from generic tag dump (printed by JpegCodec::print_dir),
    // while anonymous tag 347 on non-JPEG IFDs formats inline.
    let std_reg = FieldRegistry::standard();
    let jt_desc = std_reg.field_with_tag(tags::TIFFTAG_JPEGTABLES).unwrap().clone();
    assert!(!jt_desc.is_anonymous);
    let mut anon_reg = FieldRegistry::core_tiff();
    let anon_jt = anon_reg.register_anonymous(tags::TIFFTAG_JPEGTABLES, TiffDataType::Undefined);
    assert!(anon_jt.is_anonymous);

    let mut out_builtin_jt = String::new();
    format_directory_fields(
        &mut out_builtin_jt,
        [(&jt_desc, &TagValue::Undefined(vec![0xff, 0xd8]))],
        0,
    )
    .unwrap();
    assert!(!out_builtin_jt.contains("JPEGTables:"));

    let mut out_anon_jt = String::new();
    format_directory_fields(
        &mut out_anon_jt,
        [(anon_jt, &TagValue::Undefined(vec![0xff, 0xd8]))],
        0,
    )
    .unwrap();
    assert!(out_anon_jt.contains("Tag 347: 0xff,0xd8"));
}

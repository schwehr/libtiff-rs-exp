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

use std::collections::HashSet;

use super::*;

#[test]
fn test_data_type_roundtrip_and_width() {
    let cases = [
        // LibTIFF 4.7.2 binary ABI quirk: TIFFDataWidth(TIFF_NOTYPE=0) returns 1.
        (0u16, TiffDataType::Notype, 1u32),
        (1, TiffDataType::Byte, 1),
        (2, TiffDataType::Ascii, 1),
        (3, TiffDataType::Short, 2),
        (4, TiffDataType::Long, 4),
        (5, TiffDataType::Rational, 8),
        (6, TiffDataType::Sbyte, 1),
        (7, TiffDataType::Undefined, 1),
        (8, TiffDataType::Sshort, 2),
        (9, TiffDataType::Slong, 4),
        (10, TiffDataType::Srational, 8),
        (11, TiffDataType::Float, 4),
        (12, TiffDataType::Double, 8),
        (13, TiffDataType::Ifd, 4),
        (16, TiffDataType::Long8, 8),
        (17, TiffDataType::Slong8, 8),
        (18, TiffDataType::Ifd8, 8),
    ];

    let mut seen = HashSet::new();
    for (raw, expected, width) in cases {
        let parsed = TiffDataType::from_u16(raw).expect("valid TIFFDataType");
        assert_eq!(parsed, expected);
        assert_eq!(parsed.as_u16(), raw);
        assert_eq!(u16::from(parsed), raw);
        assert_eq!(TiffDataType::try_from(raw), Ok(expected));
        assert_eq!(parsed.data_width(), width);
        assert_eq!(TiffDataType::data_width_from_u16(raw), width);
        assert!(!format!("{parsed:?}").is_empty());
        let copied = parsed;
        assert_eq!(copied, parsed.clone());
        assert!(seen.insert(parsed));
    }
    assert_eq!(seen.len(), 17);

    for invalid in [14u16, 15, 19, 20, 255, u16::MAX] {
        assert_eq!(TiffDataType::from_u16(invalid), None);
        assert_eq!(TiffDataType::try_from(invalid), Err(invalid));
        assert_eq!(TiffDataType::data_width_from_u16(invalid), 0);
        assert_eq!(TiffDataType::data_width_from_u32(u32::from(invalid)), 0);
    }
    assert_eq!(TiffDataType::data_width_from_u32(65537), 0);
    assert_eq!(TiffDataType::data_width_from_u32(TIFF_DOUBLE as u32), 8);
}

#[test]
fn test_tiffprint_flags() {
    assert_eq!(TIFFPRINT_NONE, 0x0);
    assert_eq!(TIFFPRINT_STRIPS, 0x1);
    assert_eq!(TIFFPRINT_CURVES, 0x2);
    assert_eq!(TIFFPRINT_COLORMAP, 0x4);
    assert_eq!(TIFFPRINT_JPEGQTABLES, 0x100);
    assert_eq!(TIFFPRINT_JPEGACTABLES, 0x200);
    assert_eq!(TIFFPRINT_JPEGDCTABLES, 0x200);
}

#[test]
fn test_header_and_field_marker_constants() {
    assert_eq!(TIFF_VERSION_CLASSIC, 42);
    assert_eq!(TIFF_VERSION_BIG, 43);
    assert_eq!(TIFF_BIGENDIAN, 0x4d4d);
    assert_eq!(TIFF_LITTLEENDIAN, 0x4949);
    assert_eq!(MDI_LITTLEENDIAN, 0x5045);
    assert_eq!(MDI_BIGENDIAN, 0x4550);

    assert_eq!(TIFF_NOTYPE, 0);
    assert_eq!(TIFF_ANY, TIFF_NOTYPE);
    assert_eq!(TIFF_VARIABLE, -1);
    assert_eq!(TIFF_SPP, -2);
    assert_eq!(TIFF_VARIABLE2, -3);
    assert_eq!(FIELD_CUSTOM, 65);
    assert_eq!(TIFF_IFD8, 18);
}

#[test]
fn test_tag_and_enum_constants_sample() {
    assert_eq!(TIFFTAG_SUBFILETYPE, 254);
    assert_eq!(FILETYPE_REDUCEDIMAGE, 0x1);
    assert_eq!(FILETYPE_PAGE, 0x2);
    assert_eq!(FILETYPE_MASK, 0x4);
    assert_eq!(OFILETYPE_IMAGE, 1);
    assert_eq!(OFILETYPE_REDUCEDIMAGE, 2);
    assert_eq!(OFILETYPE_PAGE, 3);

    assert_eq!(TIFFTAG_IMAGEWIDTH, 256);
    assert_eq!(TIFFTAG_IMAGELENGTH, 257);
    assert_eq!(TIFFTAG_BITSPERSAMPLE, 258);
    assert_eq!(TIFFTAG_COMPRESSION, 259);
    assert_eq!(COMPRESSION_NONE, 1);
    assert_eq!(COMPRESSION_CCITTRLE, 2);
    assert_eq!(COMPRESSION_CCITTFAX3, 3);
    assert_eq!(COMPRESSION_CCITT_T4, 3);
    assert_eq!(COMPRESSION_CCITTFAX4, 4);
    assert_eq!(COMPRESSION_CCITT_T6, 4);
    assert_eq!(COMPRESSION_LZW, 5);
    assert_eq!(COMPRESSION_OJPEG, 6);
    assert_eq!(COMPRESSION_JPEG, 7);
    assert_eq!(COMPRESSION_ADOBE_DEFLATE, 8);
    assert_eq!(COMPRESSION_NEXT, 32766);
    assert_eq!(COMPRESSION_CCITTRLEW, 32771);
    assert_eq!(COMPRESSION_PACKBITS, 32773);
    assert_eq!(COMPRESSION_THUNDERSCAN, 32809);
    assert_eq!(COMPRESSION_PIXARLOG, 32909);
    assert_eq!(COMPRESSION_DEFLATE, 32946);
    assert_eq!(COMPRESSION_JBIG, 34661);
    assert_eq!(COMPRESSION_SGILOG, 34676);
    assert_eq!(COMPRESSION_SGILOG24, 34677);
    assert_eq!(COMPRESSION_LERC, 34887);
    assert_eq!(COMPRESSION_LZMA, 34925);
    assert_eq!(COMPRESSION_ZSTD, 50000);
    assert_eq!(COMPRESSION_WEBP, 50001);
    assert_eq!(COMPRESSION_JXL_DNG_1_7, 52546);

    assert_eq!(PHOTOMETRIC_MINISWHITE, 0);
    assert_eq!(PHOTOMETRIC_MINISBLACK, 1);
    assert_eq!(PHOTOMETRIC_RGB, 2);
    assert_eq!(PHOTOMETRIC_PALETTE, 3);
    assert_eq!(PHOTOMETRIC_MASK, 4);
    assert_eq!(PHOTOMETRIC_SEPARATED, 5);
    assert_eq!(PHOTOMETRIC_YCBCR, 6);
    assert_eq!(PHOTOMETRIC_CIELAB, 8);
    assert_eq!(PHOTOMETRIC_ICCLAB, 9);
    assert_eq!(PHOTOMETRIC_ITULAB, 10);
    assert_eq!(PHOTOMETRIC_LOGL, 32844);
    assert_eq!(PHOTOMETRIC_LOGLUV, 32845);

    assert_eq!(THRESHHOLD_BILEVEL, 1);
    assert_eq!(FILLORDER_MSB2LSB, 1);
    assert_eq!(FILLORDER_LSB2MSB, 2);
    assert_eq!(ORIENTATION_TOPLEFT, 1);
    assert_eq!(ORIENTATION_LEFTBOT, 8);
    assert_eq!(PLANARCONFIG_CONTIG, 1);
    assert_eq!(PLANARCONFIG_SEPARATE, 2);
    assert_eq!(PREDICTOR_NONE, 1);
    assert_eq!(PREDICTOR_HORIZONTAL, 2);
    assert_eq!(PREDICTOR_FLOATINGPOINT, 3);
    assert_eq!(EXTRASAMPLE_UNSPECIFIED, 0);
    assert_eq!(EXTRASAMPLE_ASSOCALPHA, 1);
    assert_eq!(EXTRASAMPLE_UNASSALPHA, 2);
    assert_eq!(SAMPLEFORMAT_UINT, 1);
    assert_eq!(SAMPLEFORMAT_COMPLEXIEEEFP, 6);
    assert_eq!(GROUP3OPT_2DENCODING, 0x1);
    assert_eq!(GROUP3OPT_UNCOMPRESSED, 0x2);
    assert_eq!(GROUP3OPT_FILLBITS, 0x4);
    assert_eq!(GROUP4OPT_UNCOMPRESSED, 0x2);
    assert_eq!(RESUNIT_NONE, 1);
    assert_eq!(RESUNIT_INCH, 2);
    assert_eq!(RESUNIT_CENTIMETER, 3);
    assert_eq!(CLEANFAXDATA_CLEAN, 0);
    assert_eq!(INKSET_CMYK, 1);
    assert_eq!(YCBCRPOSITION_CENTERED, 1);
    assert_eq!(JPEGPROC_BASELINE, 1);
    assert_eq!(JPEGPROC_LOSSLESS, 14);
    assert_eq!(GRAYRESPONSEUNIT_10S, 1);
    assert_eq!(COLORRESPONSEUNIT_100000S, 5);
    assert_eq!(PROFILETYPE_G3_FAX, 1);
    assert_eq!(FAXPROFILE_M, 6);
    assert_eq!(CODINGMETHODS_T4_1D, 1 << 1);
    assert_eq!(CODINGMETHODS_T43, 1 << 6);

    // GeoTIFF, GDAL, DNG quirk, EXIF, GPS, and pseudo-tags
    assert_eq!(TIFFTAG_MODELTIEPOINTTAG, 33922);
    assert_eq!(TIFFTAG_MODELTRANSFORMATIONTAG, 34264);
    assert_eq!(TIFFTAG_EXIFIFD, 34665);
    assert_eq!(TIFFTAG_GPSIFD, 34853);
    assert_eq!(TIFFTAG_INTEROPERABILITYIFD, 40965);
    assert_eq!(TIFFTAG_GDAL_METADATA, 42112);
    assert_eq!(TIFFTAG_GDAL_NODATA, 42113);
    assert_eq!(TIFFTAG_RPCCOEFFICIENT, 50844);
    assert_eq!(TIFFTAG_ILLUMINANTDATA3, 53535);
    assert_eq!(TIFFTAG_DCSHUESHIFTVALUES, 65535);

    assert_eq!(TIFFTAG_FAXMODE, 65536);
    assert_eq!(FAXMODE_CLASSIC, 0);
    assert_eq!(FAXMODE_CLASSF, FAXMODE_NORTC);
    assert_eq!(TIFFTAG_JPEGQUALITY, 65537);
    assert_eq!(TIFFTAG_JPEGCOLORMODE, 65538);
    assert_eq!(JPEGCOLORMODE_RGB, 1);
    assert_eq!(TIFFTAG_JPEGTABLESMODE, 65539);
    assert_eq!(JPEGTABLESMODE_QUANT | JPEGTABLESMODE_HUFF, 3);
    assert_eq!(TIFFTAG_FAXFILLFUNC, 65540);
    assert_eq!(TIFFTAG_PIXARLOGDATAFMT, 65549);
    assert_eq!(PIXARLOGDATAFMT_FLOAT, 5);
    assert_eq!(TIFFTAG_DCSIMAGERTYPE, 65550);
    assert_eq!(DCSIMAGERMODEL_M6, 2);
    assert_eq!(DCSIMAGERFILTER_OTHER, 3);
    assert_eq!(TIFFTAG_DCSINTERPMODE, 65551);
    assert_eq!(DCSINTERPMODE_PREVIEW, 1);
    assert_eq!(TIFFTAG_DCSCLIPRECTANGLE, 65559);
    assert_eq!(TIFFTAG_SGILOGDATAFMT, 65560);
    assert_eq!(SGILOGDATAFMT_8BIT, 3);
    assert_eq!(TIFFTAG_SGILOGENCODE, 65561);
    assert_eq!(SGILOGENCODE_RANDITHER, 1);
    assert_eq!(TIFFTAG_LZMAPRESET, 65562);
    assert_eq!(TIFFTAG_PERSAMPLE, 65563);
    assert_eq!(PERSAMPLE_MULTI, 1);
    assert_eq!(TIFFTAG_ZSTD_LEVEL, 65564);
    assert_eq!(TIFFTAG_LERC_VERSION, 65565);
    assert_eq!(LERC_VERSION_2_4, 4);
    assert_eq!(TIFFTAG_LERC_ADD_COMPRESSION, 65566);
    assert_eq!(LERC_ADD_COMPRESSION_ZSTD, 2);
    assert_eq!(TIFFTAG_LERC_MAXZERROR, 65567);
    assert_eq!(TIFFTAG_WEBP_LEVEL, 65568);
    assert_eq!(TIFFTAG_WEBP_LOSSLESS, 65569);
    assert_eq!(TIFFTAG_DEFLATE_SUBCODEC, 65570);
    assert_eq!(DEFLATE_SUBCODEC_LIBDEFLATE, 1);
    assert_eq!(TIFFTAG_WEBP_LOSSLESS_EXACT, 65571);

    assert_eq!(EXIFTAG_EXPOSURETIME, 33434);
    assert_eq!(EXIFTAG_PHOTOGRAPHICSENSITIVITY, 34855);
    assert_eq!(EXIFTAG_GAMMA, 42240);
    assert_eq!(EXIFTAG_SOURCEEXPOSURETIMESOFCOMPOSITEIMAGE, 42082);

    assert_eq!(GPSTAG_VERSIONID, 0);
    assert_eq!(GPSTAG_GPSHPOSITIONINGERROR, 31);

    assert_eq!(max_color_channels(PHOTOMETRIC_MINISWHITE), 1);
    assert_eq!(max_color_channels(PHOTOMETRIC_MINISBLACK), 1);
    assert_eq!(max_color_channels(PHOTOMETRIC_PALETTE), 1);
    assert_eq!(max_color_channels(PHOTOMETRIC_RGB), 3);
    assert_eq!(max_color_channels(PHOTOMETRIC_YCBCR), 3);
    assert_eq!(max_color_channels(PHOTOMETRIC_CIELAB), 3);
    assert_eq!(max_color_channels(PHOTOMETRIC_ICCLAB), 3);
    assert_eq!(max_color_channels(PHOTOMETRIC_ITULAB), 3);
    assert_eq!(max_color_channels(PHOTOMETRIC_LOGLUV), 3);
    assert_eq!(max_color_channels(PHOTOMETRIC_SEPARATED), 4);
    assert_eq!(max_color_channels(PHOTOMETRIC_MASK), 4);
    assert_eq!(max_color_channels(PHOTOMETRIC_LOGL), 0);
    assert_eq!(max_color_channels(9999), 0);
}

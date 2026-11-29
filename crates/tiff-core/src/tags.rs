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

//! TIFF 6.0, BigTIFF, MDI, EXIF, GPS, DNG, GeoTIFF, and pseudo-tag constants and data types.

#[cfg(test)]
#[path = "tags_tests.rs"]
mod tags_tests;

/// Tag field data types defined by the TIFF and BigTIFF specifications (`TIFFDataType`).
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TiffDataType {
    /// Placeholder / wildcard data type (`TIFF_NOTYPE`).
    Notype = 0,
    /// 8-bit unsigned integer (`TIFF_BYTE`).
    Byte = 1,
    /// 8-bit NUL-terminated ASCII string bytes (`TIFF_ASCII`).
    Ascii = 2,
    /// 16-bit unsigned integer (`TIFF_SHORT`).
    Short = 3,
    /// 32-bit unsigned integer (`TIFF_LONG`).
    Long = 4,
    /// 64-bit unsigned rational fraction (two `u32` values) (`TIFF_RATIONAL`).
    Rational = 5,
    /// 8-bit signed integer (`TIFF_SBYTE`).
    Sbyte = 6,
    /// 8-bit untyped data (`TIFF_UNDEFINED`).
    Undefined = 7,
    /// 16-bit signed integer (`TIFF_SSHORT`).
    Sshort = 8,
    /// 32-bit signed integer (`TIFF_SLONG`).
    Slong = 9,
    /// 64-bit signed rational fraction (two `i32` values) (`TIFF_SRATIONAL`).
    Srational = 10,
    /// 32-bit IEEE 754 floating point (`TIFF_FLOAT`).
    Float = 11,
    /// 64-bit IEEE 754 floating point (`TIFF_DOUBLE`).
    Double = 12,
    /// 32-bit unsigned IFD offset (`TIFF_IFD`).
    Ifd = 13,
    /// BigTIFF 64-bit unsigned integer (`TIFF_LONG8`).
    Long8 = 16,
    /// BigTIFF 64-bit signed integer (`TIFF_SLONG8`).
    Slong8 = 17,
    /// BigTIFF 64-bit unsigned IFD offset (`TIFF_IFD8`).
    Ifd8 = 18,
}

impl TiffDataType {
    /// Converts a raw 16-bit TIFF type tag to [`TiffDataType`], returning `None` for unknown codes
    /// (such as `14`, `15`, or `>= 19`).
    pub const fn from_u16(value: u16) -> Option<Self> {
        match value {
            0 => Some(Self::Notype),
            1 => Some(Self::Byte),
            2 => Some(Self::Ascii),
            3 => Some(Self::Short),
            4 => Some(Self::Long),
            5 => Some(Self::Rational),
            6 => Some(Self::Sbyte),
            7 => Some(Self::Undefined),
            8 => Some(Self::Sshort),
            9 => Some(Self::Slong),
            10 => Some(Self::Srational),
            11 => Some(Self::Float),
            12 => Some(Self::Double),
            13 => Some(Self::Ifd),
            16 => Some(Self::Long8),
            17 => Some(Self::Slong8),
            18 => Some(Self::Ifd8),
            _ => None,
        }
    }

    /// Returns the raw 16-bit discriminant for this [`TiffDataType`].
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Returns the byte width matching upstream LibTIFF 4.7.2 `TIFFDataWidth(TIFFDataType)`.
    ///
    /// Note: Matches the verified `/usr/lib/x86_64-linux-gnu/libtiff.so.6` (4.7.2) binary ABI
    /// where `TIFF_NOTYPE (0)` falls through to `1` in `tif_dirinfo.c`, while unallocated
    /// codes `14`, `15`, and `> 18` return `0` via [`Self::data_width_from_u16`].
    pub const fn data_width(self) -> u32 {
        match self {
            Self::Notype | Self::Byte | Self::Ascii | Self::Sbyte | Self::Undefined => 1,
            Self::Short | Self::Sshort => 2,
            Self::Long | Self::Slong | Self::Float | Self::Ifd => 4,
            Self::Rational
            | Self::Srational
            | Self::Double
            | Self::Long8
            | Self::Slong8
            | Self::Ifd8 => 8,
        }
    }

    /// Returns the byte width for a raw `u16` type code matching `TIFFDataWidth`, returning `0`
    /// for unknown codes (`14`, `15`, `> 18`) and `1` for `0` (`TIFF_NOTYPE`).
    pub const fn data_width_from_u16(raw: u16) -> u32 {
        match Self::from_u16(raw) {
            Some(dt) => dt.data_width(),
            None => 0,
        }
    }

    /// Returns the byte width for a raw `u32` type code matching C `TIFFDataWidth(TIFFDataType)`
    /// without truncating values `>= 65536`.
    pub const fn data_width_from_u32(raw: u32) -> u32 {
        if raw > u16::MAX as u32 {
            0
        } else {
            Self::data_width_from_u16(raw as u16)
        }
    }
}

impl TryFrom<u16> for TiffDataType {
    type Error = u16;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        Self::from_u16(value).ok_or(value)
    }
}

impl From<TiffDataType> for u16 {
    fn from(value: TiffDataType) -> Self {
        value.as_u16()
    }
}

/// Raw `TIFFDataType` integer constants matching `include/tiff.h`.
pub const TIFF_NOTYPE: u16 = 0;
pub const TIFF_BYTE: u16 = 1;
pub const TIFF_ASCII: u16 = 2;
pub const TIFF_SHORT: u16 = 3;
pub const TIFF_LONG: u16 = 4;
pub const TIFF_RATIONAL: u16 = 5;
pub const TIFF_SBYTE: u16 = 6;
pub const TIFF_UNDEFINED: u16 = 7;
pub const TIFF_SSHORT: u16 = 8;
pub const TIFF_SLONG: u16 = 9;
pub const TIFF_SRATIONAL: u16 = 10;
pub const TIFF_FLOAT: u16 = 11;
pub const TIFF_DOUBLE: u16 = 12;
pub const TIFF_IFD: u16 = 13;
pub const TIFF_LONG8: u16 = 16;
pub const TIFF_SLONG8: u16 = 17;
pub const TIFF_IFD8: u16 = 18;

/// Field descriptor search wildcard and count sentinel constants from `include/tiffio.h`.
pub const TIFF_ANY: u16 = TIFF_NOTYPE;
pub const TIFF_VARIABLE: i16 = -1;
pub const TIFF_SPP: i16 = -2;
pub const TIFF_VARIABLE2: i16 = -3;
pub const FIELD_CUSTOM: u16 = 65;

pub const TIFF_VERSION_CLASSIC: u16 = 42;
pub const TIFF_VERSION_BIG: u16 = 43;
pub const TIFF_BIGENDIAN: u16 = 0x4d4d;
pub const TIFF_LITTLEENDIAN: u16 = 0x4949;
pub const MDI_LITTLEENDIAN: u16 = 0x5045;
pub const MDI_BIGENDIAN: u16 = 0x4550;
/// subfile data descriptor
pub const TIFFTAG_SUBFILETYPE: u32 = 254;
/// reduced resolution version
pub const FILETYPE_REDUCEDIMAGE: u32 = 0x1;
/// one page of many
pub const FILETYPE_PAGE: u32 = 0x2;
/// transparency mask
pub const FILETYPE_MASK: u32 = 0x4;
/// +kind of data in subfile
pub const TIFFTAG_OSUBFILETYPE: u32 = 255;
/// full resolution image data
pub const OFILETYPE_IMAGE: u16 = 1;
/// reduced size image data
pub const OFILETYPE_REDUCEDIMAGE: u16 = 2;
/// one page of many
pub const OFILETYPE_PAGE: u16 = 3;
/// image width in pixels
pub const TIFFTAG_IMAGEWIDTH: u32 = 256;
/// image height in pixels
pub const TIFFTAG_IMAGELENGTH: u32 = 257;
/// bits per channel (sample)
pub const TIFFTAG_BITSPERSAMPLE: u32 = 258;
/// data compression technique
pub const TIFFTAG_COMPRESSION: u32 = 259;
/// dump mode
pub const COMPRESSION_NONE: u16 = 1;
/// CCITT modified Huffman RLE
pub const COMPRESSION_CCITTRLE: u16 = 2;
/// CCITT Group 3 fax encoding
pub const COMPRESSION_CCITTFAX3: u16 = 3;
/// CCITT T.4 (TIFF 6 name)
pub const COMPRESSION_CCITT_T4: u16 = 3;
/// CCITT Group 4 fax encoding
pub const COMPRESSION_CCITTFAX4: u16 = 4;
/// CCITT T.6 (TIFF 6 name)
pub const COMPRESSION_CCITT_T6: u16 = 4;
/// Lempel-Ziv & Welch
pub const COMPRESSION_LZW: u16 = 5;
/// !6.0 JPEG
pub const COMPRESSION_OJPEG: u16 = 6;
/// %JPEG DCT compression
pub const COMPRESSION_JPEG: u16 = 7;
/// !TIFF/FX T.85 JBIG compression
pub const COMPRESSION_T85: u16 = 9;
/// !TIFF/FX T.43 colour by layered JBIG compression
pub const COMPRESSION_T43: u16 = 10;
/// NeXT 2-bit RLE
pub const COMPRESSION_NEXT: u16 = 32766;
/// #1 w/ word alignment
pub const COMPRESSION_CCITTRLEW: u16 = 32771;
/// Macintosh RLE
pub const COMPRESSION_PACKBITS: u16 = 32773;
/// ThunderScan RLE
pub const COMPRESSION_THUNDERSCAN: u16 = 32809;
/// IT8 CT w/padding
pub const COMPRESSION_IT8CTPAD: u16 = 32895;
/// IT8 Linework RLE
pub const COMPRESSION_IT8LW: u16 = 32896;
/// IT8 Monochrome picture
pub const COMPRESSION_IT8MP: u16 = 32897;
/// IT8 Binary line art
pub const COMPRESSION_IT8BL: u16 = 32898;
/// Pixar companded 10bit LZW
pub const COMPRESSION_PIXARFILM: u16 = 32908;
/// Pixar companded 11bit ZIP
pub const COMPRESSION_PIXARLOG: u16 = 32909;
/// Deflate compression, legacy tag
pub const COMPRESSION_DEFLATE: u16 = 32946;
/// Deflate compression, as recognized by Adobe
pub const COMPRESSION_ADOBE_DEFLATE: u16 = 8;
/// Kodak DCS encoding
pub const COMPRESSION_DCS: u16 = 32947;
/// ISO JBIG
pub const COMPRESSION_JBIG: u16 = 34661;
/// SGI Log Luminance RLE
pub const COMPRESSION_SGILOG: u16 = 34676;
/// SGI Log 24-bit packed
pub const COMPRESSION_SGILOG24: u16 = 34677;
/// Leadtools JPEG2000
pub const COMPRESSION_JP2000: u16 = 34712;
/// ESRI Lerc codec: <https://github.com/Esri/lerc>
pub const COMPRESSION_LERC: u16 = 34887;
/// LZMA2
pub const COMPRESSION_LZMA: u16 = 34925;
/// ZSTD: WARNING not registered in Adobe-maintained registry
pub const COMPRESSION_ZSTD: u16 = 50000;
/// WEBP: WARNING not registered in Adobe-maintained registry
pub const COMPRESSION_WEBP: u16 = 50001;
/// JPEGXL: WARNING not registered in Adobe-maintained registry
pub const COMPRESSION_JXL: u16 = 50002;
/// JPEGXL from DNG 1.7 specification
pub const COMPRESSION_JXL_DNG_1_7: u16 = 52546;
/// photometric interpretation
pub const TIFFTAG_PHOTOMETRIC: u32 = 262;
/// min value is white
pub const PHOTOMETRIC_MINISWHITE: u16 = 0;
/// min value is black
pub const PHOTOMETRIC_MINISBLACK: u16 = 1;
/// RGB color model
pub const PHOTOMETRIC_RGB: u16 = 2;
/// color map indexed
pub const PHOTOMETRIC_PALETTE: u16 = 3;
/// $holdout mask
pub const PHOTOMETRIC_MASK: u16 = 4;
/// !color separations
pub const PHOTOMETRIC_SEPARATED: u16 = 5;
/// !CCIR 601
pub const PHOTOMETRIC_YCBCR: u16 = 6;
/// !1976 CIE L*a*b*
pub const PHOTOMETRIC_CIELAB: u16 = 8;
/// ICC L*a*b* \[Adobe TIFF Technote 4\]
pub const PHOTOMETRIC_ICCLAB: u16 = 9;
/// ITU L*a*b*
pub const PHOTOMETRIC_ITULAB: u16 = 10;
/// color filter array
pub const PHOTOMETRIC_CFA: u16 = 32803;
/// CIE Log2(L)
pub const PHOTOMETRIC_LOGL: u16 = 32844;
/// CIE Log2(L) (u',v')
pub const PHOTOMETRIC_LOGLUV: u16 = 32845;
/// +thresholding used on data
pub const TIFFTAG_THRESHHOLDING: u32 = 263;
/// b&w art scan
pub const THRESHHOLD_BILEVEL: u16 = 1;
/// or dithered scan
pub const THRESHHOLD_HALFTONE: u16 = 2;
/// usually floyd-steinberg
pub const THRESHHOLD_ERRORDIFFUSE: u16 = 3;
/// +dithering matrix width
pub const TIFFTAG_CELLWIDTH: u32 = 264;
/// +dithering matrix height
pub const TIFFTAG_CELLLENGTH: u32 = 265;
/// data order within a byte
pub const TIFFTAG_FILLORDER: u32 = 266;
/// most significant -> least
pub const FILLORDER_MSB2LSB: u16 = 1;
/// least significant -> most
pub const FILLORDER_LSB2MSB: u16 = 2;
/// name of doc. image is from
pub const TIFFTAG_DOCUMENTNAME: u32 = 269;
/// info about image
pub const TIFFTAG_IMAGEDESCRIPTION: u32 = 270;
/// scanner manufacturer name
pub const TIFFTAG_MAKE: u32 = 271;
/// scanner model name/number
pub const TIFFTAG_MODEL: u32 = 272;
/// offsets to data strips
pub const TIFFTAG_STRIPOFFSETS: u32 = 273;
/// +image orientation
pub const TIFFTAG_ORIENTATION: u32 = 274;
/// row 0 top, col 0 lhs
pub const ORIENTATION_TOPLEFT: u16 = 1;
/// row 0 top, col 0 rhs
pub const ORIENTATION_TOPRIGHT: u16 = 2;
/// row 0 bottom, col 0 rhs
pub const ORIENTATION_BOTRIGHT: u16 = 3;
/// row 0 bottom, col 0 lhs
pub const ORIENTATION_BOTLEFT: u16 = 4;
/// row 0 lhs, col 0 top
pub const ORIENTATION_LEFTTOP: u16 = 5;
/// row 0 rhs, col 0 top
pub const ORIENTATION_RIGHTTOP: u16 = 6;
/// row 0 rhs, col 0 bottom
pub const ORIENTATION_RIGHTBOT: u16 = 7;
/// row 0 lhs, col 0 bottom
pub const ORIENTATION_LEFTBOT: u16 = 8;
/// samples per pixel
pub const TIFFTAG_SAMPLESPERPIXEL: u32 = 277;
/// rows per strip of data
pub const TIFFTAG_ROWSPERSTRIP: u32 = 278;
/// bytes counts for strips
pub const TIFFTAG_STRIPBYTECOUNTS: u32 = 279;
/// +minimum sample value
pub const TIFFTAG_MINSAMPLEVALUE: u32 = 280;
/// +maximum sample value
pub const TIFFTAG_MAXSAMPLEVALUE: u32 = 281;
/// pixels/resolution in x
pub const TIFFTAG_XRESOLUTION: u32 = 282;
/// pixels/resolution in y
pub const TIFFTAG_YRESOLUTION: u32 = 283;
/// storage organization
pub const TIFFTAG_PLANARCONFIG: u32 = 284;
/// single image plane
pub const PLANARCONFIG_CONTIG: u16 = 1;
/// separate planes of data
pub const PLANARCONFIG_SEPARATE: u16 = 2;
/// page name image is from
pub const TIFFTAG_PAGENAME: u32 = 285;
/// x page offset of image lhs
pub const TIFFTAG_XPOSITION: u32 = 286;
/// y page offset of image lhs
pub const TIFFTAG_YPOSITION: u32 = 287;
/// +byte offset to free block
pub const TIFFTAG_FREEOFFSETS: u32 = 288;
/// +sizes of free blocks
pub const TIFFTAG_FREEBYTECOUNTS: u32 = 289;
/// $gray scale curve accuracy
pub const TIFFTAG_GRAYRESPONSEUNIT: u32 = 290;
/// tenths of a unit
pub const GRAYRESPONSEUNIT_10S: u16 = 1;
/// hundredths of a unit
pub const GRAYRESPONSEUNIT_100S: u16 = 2;
/// thousandths of a unit
pub const GRAYRESPONSEUNIT_1000S: u16 = 3;
/// ten-thousandths of a unit
pub const GRAYRESPONSEUNIT_10000S: u16 = 4;
/// hundred-thousandths
pub const GRAYRESPONSEUNIT_100000S: u16 = 5;
/// $gray scale response curve
pub const TIFFTAG_GRAYRESPONSECURVE: u32 = 291;
/// 32 flag bits
pub const TIFFTAG_GROUP3OPTIONS: u32 = 292;
/// TIFF 6.0 proper name alias
pub const TIFFTAG_T4OPTIONS: u32 = 292;
/// 2-dimensional coding
pub const GROUP3OPT_2DENCODING: u32 = 0x1;
/// data not compressed
pub const GROUP3OPT_UNCOMPRESSED: u32 = 0x2;
/// fill to byte boundary
pub const GROUP3OPT_FILLBITS: u32 = 0x4;
/// 32 flag bits
pub const TIFFTAG_GROUP4OPTIONS: u32 = 293;
/// TIFF 6.0 proper name
pub const TIFFTAG_T6OPTIONS: u32 = 293;
/// data not compressed
pub const GROUP4OPT_UNCOMPRESSED: u32 = 0x2;
/// units of resolutions
pub const TIFFTAG_RESOLUTIONUNIT: u32 = 296;
/// no meaningful units
pub const RESUNIT_NONE: u16 = 1;
/// english
pub const RESUNIT_INCH: u16 = 2;
/// metric
pub const RESUNIT_CENTIMETER: u16 = 3;
/// page numbers of multi-page
pub const TIFFTAG_PAGENUMBER: u32 = 297;
/// $color curve accuracy
pub const TIFFTAG_COLORRESPONSEUNIT: u32 = 300;
/// tenths of a unit
pub const COLORRESPONSEUNIT_10S: u16 = 1;
/// hundredths of a unit
pub const COLORRESPONSEUNIT_100S: u16 = 2;
/// thousandths of a unit
pub const COLORRESPONSEUNIT_1000S: u16 = 3;
/// ten-thousandths of a unit
pub const COLORRESPONSEUNIT_10000S: u16 = 4;
/// hundred-thousandths
pub const COLORRESPONSEUNIT_100000S: u16 = 5;
/// !colorimetry info
pub const TIFFTAG_TRANSFERFUNCTION: u32 = 301;
/// name & release
pub const TIFFTAG_SOFTWARE: u32 = 305;
/// creation date and time
pub const TIFFTAG_DATETIME: u32 = 306;
/// creator of image
pub const TIFFTAG_ARTIST: u32 = 315;
/// machine where created
pub const TIFFTAG_HOSTCOMPUTER: u32 = 316;
/// prediction scheme w/ LZW
pub const TIFFTAG_PREDICTOR: u32 = 317;
/// no prediction scheme used
pub const PREDICTOR_NONE: u16 = 1;
/// horizontal differencing
pub const PREDICTOR_HORIZONTAL: u16 = 2;
/// floating point predictor
pub const PREDICTOR_FLOATINGPOINT: u16 = 3;
/// image white point
pub const TIFFTAG_WHITEPOINT: u32 = 318;
/// !primary chromaticities
pub const TIFFTAG_PRIMARYCHROMATICITIES: u32 = 319;
/// RGB map for palette image
pub const TIFFTAG_COLORMAP: u32 = 320;
/// !highlight+shadow info
pub const TIFFTAG_HALFTONEHINTS: u32 = 321;
/// !tile width in pixels
pub const TIFFTAG_TILEWIDTH: u32 = 322;
/// !tile height in pixels
pub const TIFFTAG_TILELENGTH: u32 = 323;
/// !offsets to data tiles
pub const TIFFTAG_TILEOFFSETS: u32 = 324;
/// !byte counts for tiles
pub const TIFFTAG_TILEBYTECOUNTS: u32 = 325;
/// lines w/ wrong pixel count
pub const TIFFTAG_BADFAXLINES: u32 = 326;
/// regenerated line info
pub const TIFFTAG_CLEANFAXDATA: u32 = 327;
/// no errors detected
pub const CLEANFAXDATA_CLEAN: u16 = 0;
/// receiver regenerated lines
pub const CLEANFAXDATA_REGENERATED: u16 = 1;
/// uncorrected errors exist
pub const CLEANFAXDATA_UNCLEAN: u16 = 2;
/// max consecutive bad lines
pub const TIFFTAG_CONSECUTIVEBADFAXLINES: u32 = 328;
/// subimage descriptors
pub const TIFFTAG_SUBIFD: u32 = 330;
/// !inks in separated image
pub const TIFFTAG_INKSET: u32 = 332;
/// !cyan-magenta-yellow-black color
pub const INKSET_CMYK: u16 = 1;
/// !multi-ink or hi-fi color
pub const INKSET_MULTIINK: u16 = 2;
/// !ascii names of inks
pub const TIFFTAG_INKNAMES: u32 = 333;
/// !number of inks
pub const TIFFTAG_NUMBEROFINKS: u32 = 334;
/// !0% and 100% dot codes
pub const TIFFTAG_DOTRANGE: u32 = 336;
/// !separation target
pub const TIFFTAG_TARGETPRINTER: u32 = 337;
/// !info about extra samples
pub const TIFFTAG_EXTRASAMPLES: u32 = 338;
/// !unspecified data
pub const EXTRASAMPLE_UNSPECIFIED: u16 = 0;
/// !associated alpha data
pub const EXTRASAMPLE_ASSOCALPHA: u16 = 1;
/// !unassociated alpha data
pub const EXTRASAMPLE_UNASSALPHA: u16 = 2;
/// !data sample format
pub const TIFFTAG_SAMPLEFORMAT: u32 = 339;
/// !unsigned integer data
pub const SAMPLEFORMAT_UINT: u16 = 1;
/// !signed integer data
pub const SAMPLEFORMAT_INT: u16 = 2;
/// !IEEE floating point data
pub const SAMPLEFORMAT_IEEEFP: u16 = 3;
/// !untyped data
pub const SAMPLEFORMAT_VOID: u16 = 4;
/// !complex signed int
pub const SAMPLEFORMAT_COMPLEXINT: u16 = 5;
/// !complex ieee floating
pub const SAMPLEFORMAT_COMPLEXIEEEFP: u16 = 6;
/// !variable MinSampleValue
pub const TIFFTAG_SMINSAMPLEVALUE: u32 = 340;
/// !variable MaxSampleValue
pub const TIFFTAG_SMAXSAMPLEVALUE: u32 = 341;
/// %ClipPath \[Adobe TIFF technote 2\]
pub const TIFFTAG_CLIPPATH: u32 = 343;
/// %XClipPathUnits \[Adobe TIFF technote 2\]
pub const TIFFTAG_XCLIPPATHUNITS: u32 = 344;
/// %YClipPathUnits \[Adobe TIFF technote 2\]
pub const TIFFTAG_YCLIPPATHUNITS: u32 = 345;
/// %Indexed \[Adobe TIFF Technote 3\]
pub const TIFFTAG_INDEXED: u32 = 346;
/// %JPEG table stream
pub const TIFFTAG_JPEGTABLES: u32 = 347;
/// %OPI Proxy \[Adobe TIFF technote\]
pub const TIFFTAG_OPIPROXY: u32 = 351;
/// !
pub const TIFFTAG_GLOBALPARAMETERSIFD: u32 = 400;
/// !
pub const TIFFTAG_PROFILETYPE: u32 = 401;
/// !
pub const PROFILETYPE_UNSPECIFIED: u32 = 0;
/// !
pub const PROFILETYPE_G3_FAX: u32 = 1;
/// !
pub const TIFFTAG_FAXPROFILE: u32 = 402;
/// !TIFF/FX FAX profile S
pub const FAXPROFILE_S: u16 = 1;
/// !TIFF/FX FAX profile F
pub const FAXPROFILE_F: u16 = 2;
/// !TIFF/FX FAX profile J
pub const FAXPROFILE_J: u16 = 3;
/// !TIFF/FX FAX profile C
pub const FAXPROFILE_C: u16 = 4;
/// !TIFF/FX FAX profile L
pub const FAXPROFILE_L: u16 = 5;
/// !TIFF/FX FAX profile LM
pub const FAXPROFILE_M: u16 = 6;
/// !TIFF/FX coding methods
pub const TIFFTAG_CODINGMETHODS: u32 = 403;
/// !T.4 1D
pub const CODINGMETHODS_T4_1D: u32 = 1 << 1;
/// !T.4 2D
pub const CODINGMETHODS_T4_2D: u32 = 1 << 2;
/// !T.6
pub const CODINGMETHODS_T6: u32 = 1 << 3;
/// !T.85 JBIG
pub const CODINGMETHODS_T85: u32 = 1 << 4;
/// !T.42 JPEG
pub const CODINGMETHODS_T42: u32 = 1 << 5;
/// !T.43 colour by layered JBIG
pub const CODINGMETHODS_T43: u32 = 1 << 6;
/// !TIFF/FX version year
pub const TIFFTAG_VERSIONYEAR: u32 = 404;
/// !TIFF/FX mode number
pub const TIFFTAG_MODENUMBER: u32 = 405;
/// !TIFF/FX decode
pub const TIFFTAG_DECODE: u32 = 433;
/// !TIFF/FX image base colour
pub const TIFFTAG_IMAGEBASECOLOR: u32 = 434;
/// !TIFF/FX T.82 options
pub const TIFFTAG_T82OPTIONS: u32 = 435;
/// !JPEG processing algorithm
pub const TIFFTAG_JPEGPROC: u32 = 512;
/// !baseline sequential
pub const JPEGPROC_BASELINE: u16 = 1;
/// !Huffman coded lossless
pub const JPEGPROC_LOSSLESS: u16 = 14;
/// !pointer to SOI marker
pub const TIFFTAG_JPEGIFOFFSET: u32 = 513;
/// !JFIF stream length
pub const TIFFTAG_JPEGIFBYTECOUNT: u32 = 514;
/// !restart interval length
pub const TIFFTAG_JPEGRESTARTINTERVAL: u32 = 515;
/// !lossless proc predictor
pub const TIFFTAG_JPEGLOSSLESSPREDICTORS: u32 = 517;
/// !lossless point transform
pub const TIFFTAG_JPEGPOINTTRANSFORM: u32 = 518;
/// !Q matrix offsets
pub const TIFFTAG_JPEGQTABLES: u32 = 519;
/// !DCT table offsets
pub const TIFFTAG_JPEGDCTABLES: u32 = 520;
/// !AC coefficient offsets
pub const TIFFTAG_JPEGACTABLES: u32 = 521;
/// !RGB -> YCbCr transform
pub const TIFFTAG_YCBCRCOEFFICIENTS: u32 = 529;
/// !YCbCr subsampling factors
pub const TIFFTAG_YCBCRSUBSAMPLING: u32 = 530;
/// !subsample positioning
pub const TIFFTAG_YCBCRPOSITIONING: u32 = 531;
/// !as in PostScript Level 2
pub const YCBCRPOSITION_CENTERED: u16 = 1;
/// !as in CCIR 601-1
pub const YCBCRPOSITION_COSITED: u16 = 2;
/// !colorimetry info
pub const TIFFTAG_REFERENCEBLACKWHITE: u32 = 532;
/// !TIFF/FX strip row counts
pub const TIFFTAG_STRIPROWCOUNTS: u32 = 559;
/// %XML packet \[Adobe XMP Specification, January 2004
pub const TIFFTAG_XMLPACKET: u32 = 700;
/// %OPI ImageID \[Adobe TIFF technote\]
pub const TIFFTAG_OPIIMAGEID: u32 = 32781;
pub const TIFFTAG_TIFFANNOTATIONDATA: u32 = 32932;
/// image reference points
pub const TIFFTAG_REFPTS: u32 = 32953;
/// region-xform tack point
pub const TIFFTAG_REGIONTACKPOINT: u32 = 32954;
/// warp quadrilateral
pub const TIFFTAG_REGIONWARPCORNERS: u32 = 32955;
/// affine transformation mat
pub const TIFFTAG_REGIONAFFINE: u32 = 32956;
/// $use ExtraSamples
pub const TIFFTAG_MATTEING: u32 = 32995;
/// $use SampleFormat
pub const TIFFTAG_DATATYPE: u32 = 32996;
/// z depth of image
pub const TIFFTAG_IMAGEDEPTH: u32 = 32997;
/// z depth/data tile
pub const TIFFTAG_TILEDEPTH: u32 = 32998;
/// full image size in x
pub const TIFFTAG_PIXAR_IMAGEFULLWIDTH: u32 = 33300;
/// full image size in y
pub const TIFFTAG_PIXAR_IMAGEFULLLENGTH: u32 = 33301;
/// texture map format
pub const TIFFTAG_PIXAR_TEXTUREFORMAT: u32 = 33302;
/// s & t wrap modes
pub const TIFFTAG_PIXAR_WRAPMODES: u32 = 33303;
/// cotan(fov) for env. maps
pub const TIFFTAG_PIXAR_FOVCOT: u32 = 33304;
pub const TIFFTAG_PIXAR_MATRIX_WORLDTOSCREEN: u32 = 33305;
pub const TIFFTAG_PIXAR_MATRIX_WORLDTOCAMERA: u32 = 33306;
/// device serial number
pub const TIFFTAG_WRITERSERIALNUMBER: u32 = 33405;
/// (alias for TIFFTAG_EP_CFAREPEATPATTERNDIM)
pub const TIFFTAG_CFAREPEATPATTERNDIM: u32 = 33421;
/// (alias for TIFFTAG_EP_CFAPATTERN)
pub const TIFFTAG_CFAPATTERN: u32 = 33422;
/// (alias for TIFFTAG_EP_BATTERYLEVEL)
pub const TIFFTAG_BATTERYLEVEL: u32 = 33423;
/// copyright string
pub const TIFFTAG_COPYRIGHT: u32 = 33432;
/// Specifies the pixel data format encoding in the GEL file format.
pub const TIFFTAG_MD_FILETAG: u32 = 33445;
/// scale factor
pub const TIFFTAG_MD_SCALEPIXEL: u32 = 33446;
/// conversion from 16bit to 8bit
pub const TIFFTAG_MD_COLORTABLE: u32 = 33447;
/// name of the lab that scanned this file.
pub const TIFFTAG_MD_LABNAME: u32 = 33448;
/// information about the scanned GEL sample
pub const TIFFTAG_MD_SAMPLEINFO: u32 = 33449;
/// information about the date the sample was prepared YY/MM/DD
pub const TIFFTAG_MD_PREPDATE: u32 = 33450;
/// information about the time the sample was prepared HH:MM
pub const TIFFTAG_MD_PREPTIME: u32 = 33451;
/// Units for data in this file, as used in the GEL file format.
pub const TIFFTAG_MD_FILEUNITS: u32 = 33452;
pub const TIFFTAG_RICHTIFFIPTC: u32 = 33723;
/// Intergraph Application specific storage.
pub const TIFFTAG_INGR_PACKET_DATA_TAG: u32 = 33918;
/// Intergraph Application specific flags.
pub const TIFFTAG_INGR_FLAG_REGISTERS: u32 = 33919;
/// Originally part of Intergraph's GeoTIFF tags, but likely understood by IrasB only.
pub const TIFFTAG_IRASB_TRANSORMATION_MATRIX: u32 = 33920;
/// GeoTIFF
pub const TIFFTAG_MODELTIEPOINTTAG: u32 = 33922;
/// site name
pub const TIFFTAG_IT8SITE: u32 = 34016;
/// color seq. \[RGB,CMYK,etc\]
pub const TIFFTAG_IT8COLORSEQUENCE: u32 = 34017;
/// DDES Header
pub const TIFFTAG_IT8HEADER: u32 = 34018;
/// raster scanline padding
pub const TIFFTAG_IT8RASTERPADDING: u32 = 34019;
/// # of bits in short run
pub const TIFFTAG_IT8BITSPERRUNLENGTH: u32 = 34020;
/// # of bits in long run
pub const TIFFTAG_IT8BITSPEREXTENDEDRUNLENGTH: u32 = 34021;
/// LW colortable
pub const TIFFTAG_IT8COLORTABLE: u32 = 34022;
/// BP/BL image color switch
pub const TIFFTAG_IT8IMAGECOLORINDICATOR: u32 = 34023;
/// BP/BL bg color switch
pub const TIFFTAG_IT8BKGCOLORINDICATOR: u32 = 34024;
/// BP/BL image color value
pub const TIFFTAG_IT8IMAGECOLORVALUE: u32 = 34025;
/// BP/BL bg color value
pub const TIFFTAG_IT8BKGCOLORVALUE: u32 = 34026;
/// MP pixel intensity value
pub const TIFFTAG_IT8PIXELINTENSITYRANGE: u32 = 34027;
/// HC transparency switch
pub const TIFFTAG_IT8TRANSPARENCYINDICATOR: u32 = 34028;
/// color character. table
pub const TIFFTAG_IT8COLORCHARACTERIZATION: u32 = 34029;
/// HC usage indicator
pub const TIFFTAG_IT8HCUSAGE: u32 = 34030;
/// Trapping indicator (untrapped=0, trapped=1)
pub const TIFFTAG_IT8TRAPINDICATOR: u32 = 34031;
/// CMYK color equivalents
pub const TIFFTAG_IT8CMYKEQUIVALENT: u32 = 34032;
/// Sequence Frame Count
pub const TIFFTAG_FRAMECOUNT: u32 = 34232;
/// Used in interchangeable GeoTIFF files
pub const TIFFTAG_MODELTRANSFORMATIONTAG: u32 = 34264;
pub const TIFFTAG_PHOTOSHOP: u32 = 34377;
/// Pointer to EXIF private directory
pub const TIFFTAG_EXIFIFD: u32 = 34665;
/// ICC profile data
pub const TIFFTAG_ICCPROFILE: u32 = 34675;
/// !TIFF/FX image layer information
pub const TIFFTAG_IMAGELAYER: u32 = 34732;
/// JBIG options
pub const TIFFTAG_JBIGOPTIONS: u32 = 34750;
/// Pointer to EXIF GPS private directory
pub const TIFFTAG_GPSIFD: u32 = 34853;
/// encoded Class 2 ses. params
pub const TIFFTAG_FAXRECVPARAMS: u32 = 34908;
/// received SubAddr string
pub const TIFFTAG_FAXSUBADDRESS: u32 = 34909;
/// receive time (secs)
pub const TIFFTAG_FAXRECVTIME: u32 = 34910;
/// encoded fax ses. params, Table 2/T.30
pub const TIFFTAG_FAXDCS: u32 = 34911;
/// Sample value to Nits
pub const TIFFTAG_STONITS: u32 = 37439;
/// unknown use
pub const TIFFTAG_FEDEX_EDR: u32 = 34929;
/// <http://justsolve.archiveteam.org/wiki/PSD,> <http://www.adobe.com/devnet-apps/photoshop/fileformatashtml/>
pub const TIFFTAG_IMAGESOURCEDATA: u32 = 37724;
/// Pointer to EXIF Interoperability private directory
pub const TIFFTAG_INTEROPERABILITYIFD: u32 = 40965;
/// Used by the GDAL library
pub const TIFFTAG_GDAL_METADATA: u32 = 42112;
/// Used by the GDAL library
pub const TIFFTAG_GDAL_NODATA: u32 = 42113;
/// Used in the Oce scanning process
pub const TIFFTAG_OCE_SCANJOB_DESCRIPTION: u32 = 50215;
/// Used in the Oce scanning process.
pub const TIFFTAG_OCE_APPLICATION_SELECTOR: u32 = 50216;
pub const TIFFTAG_OCE_IDENTIFICATION_NUMBER: u32 = 50217;
pub const TIFFTAG_OCE_IMAGELOGIC_CHARACTERISTICS: u32 = 50218;
/// Stores LERC version and additional compression method
pub const TIFFTAG_LERC_PARAMETERS: u32 = 50674;
/// &DNG version number
pub const TIFFTAG_DNGVERSION: u32 = 50706;
/// &DNG compatibility version
pub const TIFFTAG_DNGBACKWARDVERSION: u32 = 50707;
/// &name for the camera model
pub const TIFFTAG_UNIQUECAMERAMODEL: u32 = 50708;
/// &localized camera model name (UTF-8)
pub const TIFFTAG_LOCALIZEDCAMERAMODEL: u32 = 50709;
/// &CFAPattern->LinearRaw space mapping
pub const TIFFTAG_CFAPLANECOLOR: u32 = 50710;
/// &spatial layout of the CFA
pub const TIFFTAG_CFALAYOUT: u32 = 50711;
/// &lookup table description
pub const TIFFTAG_LINEARIZATIONTABLE: u32 = 50712;
/// &repeat pattern size for the BlackLevel tag
pub const TIFFTAG_BLACKLEVELREPEATDIM: u32 = 50713;
/// &zero light encoding level
pub const TIFFTAG_BLACKLEVEL: u32 = 50714;
/// &zero light encoding level differences (columns)
pub const TIFFTAG_BLACKLEVELDELTAH: u32 = 50715;
/// &zero light encoding level differences (rows)
pub const TIFFTAG_BLACKLEVELDELTAV: u32 = 50716;
/// &fully saturated encoding level
pub const TIFFTAG_WHITELEVEL: u32 = 50717;
/// &default scale factors
pub const TIFFTAG_DEFAULTSCALE: u32 = 50718;
/// &origin of the final image area
pub const TIFFTAG_DEFAULTCROPORIGIN: u32 = 50719;
/// &size of the final image area
pub const TIFFTAG_DEFAULTCROPSIZE: u32 = 50720;
/// &XYZ->reference color space transformation matrix 1
pub const TIFFTAG_COLORMATRIX1: u32 = 50721;
/// &XYZ->reference color space transformation matrix 2
pub const TIFFTAG_COLORMATRIX2: u32 = 50722;
/// &calibration matrix 1
pub const TIFFTAG_CAMERACALIBRATION1: u32 = 50723;
/// &calibration matrix 2
pub const TIFFTAG_CAMERACALIBRATION2: u32 = 50724;
/// &dimensionality reduction matrix 1
pub const TIFFTAG_REDUCTIONMATRIX1: u32 = 50725;
/// &dimensionality reduction matrix 2
pub const TIFFTAG_REDUCTIONMATRIX2: u32 = 50726;
/// &gain applied the stored raw values
pub const TIFFTAG_ANALOGBALANCE: u32 = 50727;
/// &selected white balance in linear reference space
pub const TIFFTAG_ASSHOTNEUTRAL: u32 = 50728;
/// &selected white balance in x-y chromaticity coordinates
pub const TIFFTAG_ASSHOTWHITEXY: u32 = 50729;
/// &how much to move the zero point
pub const TIFFTAG_BASELINEEXPOSURE: u32 = 50730;
/// &relative noise level
pub const TIFFTAG_BASELINENOISE: u32 = 50731;
/// &relative amount of sharpening
pub const TIFFTAG_BASELINESHARPNESS: u32 = 50732;
pub const TIFFTAG_BAYERGREENSPLIT: u32 = 50733;
/// &non-linear encoding range
pub const TIFFTAG_LINEARRESPONSELIMIT: u32 = 50734;
/// &camera's serial number
pub const TIFFTAG_CAMERASERIALNUMBER: u32 = 50735;
/// info about the lens
pub const TIFFTAG_LENSINFO: u32 = 50736;
/// &chroma blur radius
pub const TIFFTAG_CHROMABLURRADIUS: u32 = 50737;
/// &relative strength of the camera's anti-alias filter
pub const TIFFTAG_ANTIALIASSTRENGTH: u32 = 50738;
/// &used by Adobe Camera Raw
pub const TIFFTAG_SHADOWSCALE: u32 = 50739;
/// &manufacturer's private data
pub const TIFFTAG_DNGPRIVATEDATA: u32 = 50740;
/// &whether the EXIF MakerNote tag is safe to preserve along with the rest of the EXIF data
pub const TIFFTAG_MAKERNOTESAFETY: u32 = 50741;
/// &illuminant 1
pub const TIFFTAG_CALIBRATIONILLUMINANT1: u32 = 50778;
/// &illuminant 2
pub const TIFFTAG_CALIBRATIONILLUMINANT2: u32 = 50779;
/// &best quality multiplier
pub const TIFFTAG_BESTQUALITYSCALE: u32 = 50780;
/// &unique identifier for the raw image data
pub const TIFFTAG_RAWDATAUNIQUEID: u32 = 50781;
/// &file name of the original raw file (UTF-8)
pub const TIFFTAG_ORIGINALRAWFILENAME: u32 = 50827;
/// &contents of the original raw file
pub const TIFFTAG_ORIGINALRAWFILEDATA: u32 = 50828;
/// &active (non-masked) pixels of the sensor
pub const TIFFTAG_ACTIVEAREA: u32 = 50829;
/// &list of coordinates of fully masked pixels
pub const TIFFTAG_MASKEDAREAS: u32 = 50830;
/// &these two tags used to
pub const TIFFTAG_ASSHOTICCPROFILE: u32 = 50831;
/// map cameras's color space into ICC profile space
pub const TIFFTAG_ASSHOTPREPROFILEMATRIX: u32 = 50832;
/// &
pub const TIFFTAG_CURRENTICCPROFILE: u32 = 50833;
/// &
pub const TIFFTAG_CURRENTPREPROFILEMATRIX: u32 = 50834;
/// &colorimetric reference
pub const TIFFTAG_COLORIMETRICREFERENCE: u32 = 50879;
/// &camera calibration signature (UTF-8)
pub const TIFFTAG_CAMERACALIBRATIONSIGNATURE: u32 = 50931;
/// &profile calibration signature (UTF-8)
pub const TIFFTAG_PROFILECALIBRATIONSIGNATURE: u32 = 50932;
/// &as shot profile name (UTF-8)
pub const TIFFTAG_ASSHOTPROFILENAME: u32 = 50934;
/// &amount of applied noise reduction
pub const TIFFTAG_NOISEREDUCTIONAPPLIED: u32 = 50935;
/// &camera profile name (UTF-8)
pub const TIFFTAG_PROFILENAME: u32 = 50936;
/// &dimensions of HSV mapping
pub const TIFFTAG_PROFILEHUESATMAPDIMS: u32 = 50937;
/// &first HSV mapping table
pub const TIFFTAG_PROFILEHUESATMAPDATA1: u32 = 50938;
/// &second HSV mapping table
pub const TIFFTAG_PROFILEHUESATMAPDATA2: u32 = 50939;
/// &default tone curve
pub const TIFFTAG_PROFILETONECURVE: u32 = 50940;
/// &profile embedding policy
pub const TIFFTAG_PROFILEEMBEDPOLICY: u32 = 50941;
/// &profile copyright information (UTF-8)
pub const TIFFTAG_PROFILECOPYRIGHT: u32 = 50942;
/// &matrix for mapping white balanced camera colors to XYZ D50
pub const TIFFTAG_FORWARDMATRIX1: u32 = 50964;
/// &matrix for mapping white balanced camera colors to XYZ D50
pub const TIFFTAG_FORWARDMATRIX2: u32 = 50965;
/// &name of application that created preview (UTF-8)
pub const TIFFTAG_PREVIEWAPPLICATIONNAME: u32 = 50966;
/// &version of application that created preview (UTF-8)
pub const TIFFTAG_PREVIEWAPPLICATIONVERSION: u32 = 50967;
/// &name of conversion settings (UTF-8)
pub const TIFFTAG_PREVIEWSETTINGSNAME: u32 = 50968;
/// &unique id of conversion settings
pub const TIFFTAG_PREVIEWSETTINGSDIGEST: u32 = 50969;
/// &preview color space
pub const TIFFTAG_PREVIEWCOLORSPACE: u32 = 50970;
/// &date/time preview was rendered
pub const TIFFTAG_PREVIEWDATETIME: u32 = 50971;
/// &md5 of raw image data
pub const TIFFTAG_RAWIMAGEDIGEST: u32 = 50972;
/// &md5 of the data stored in the OriginalRawFileData tag
pub const TIFFTAG_ORIGINALRAWFILEDIGEST: u32 = 50973;
/// &subtile block size
pub const TIFFTAG_SUBTILEBLOCKSIZE: u32 = 50974;
/// &number of interleaved fields
pub const TIFFTAG_ROWINTERLEAVEFACTOR: u32 = 50975;
/// &num of input samples in each dim of default "look" table
pub const TIFFTAG_PROFILELOOKTABLEDIMS: u32 = 50981;
/// &default "look" table for use as starting point
pub const TIFFTAG_PROFILELOOKTABLEDATA: u32 = 50982;
/// &opcodes that should be applied to raw image after reading
pub const TIFFTAG_OPCODELIST1: u32 = 51008;
/// &opcodes that should be applied after mapping to linear reference
pub const TIFFTAG_OPCODELIST2: u32 = 51009;
/// &opcodes that should be applied after demosaicing
pub const TIFFTAG_OPCODELIST3: u32 = 51022;
/// &noise profile
pub const TIFFTAG_NOISEPROFILE: u32 = 51041;
/// &default user crop rectangle in relative coords
pub const TIFFTAG_DEFAULTUSERCROP: u32 = 51125;
/// &black rendering hint
pub const TIFFTAG_DEFAULTBLACKRENDER: u32 = 51110;
/// &baseline exposure offset
pub const TIFFTAG_BASELINEEXPOSUREOFFSET: u32 = 51109;
/// &3D LookTable indexing conversion
pub const TIFFTAG_PROFILELOOKTABLEENCODING: u32 = 51108;
/// &3D HueSatMap indexing conversion
pub const TIFFTAG_PROFILEHUESATMAPENCODING: u32 = 51107;
/// &default final size of larger original file for this proxy
pub const TIFFTAG_ORIGINALDEFAULTFINALSIZE: u32 = 51089;
/// &best quality final size of larger original file for this proxy
pub const TIFFTAG_ORIGINALBESTQUALITYFINALSIZE: u32 = 51090;
/// &the default crop size of larger original file for this proxy
pub const TIFFTAG_ORIGINALDEFAULTCROPSIZE: u32 = 51091;
/// &modified MD5 digest of the raw image data
pub const TIFFTAG_NEWRAWIMAGEDIGEST: u32 = 51111;
/// &The gain between the main raw FD and the preview IFD containing this tag
pub const TIFFTAG_RAWTOPREVIEWGAIN: u32 = 51112;
/// &encoding of the depth data in the file
pub const TIFFTAG_DEPTHFORMAT: u32 = 51177;
/// &distance from the camera represented by value 0 in the depth map
pub const TIFFTAG_DEPTHNEAR: u32 = 51178;
/// &distance from the camera represented by the maximum value in the depth map
pub const TIFFTAG_DEPTHFAR: u32 = 51179;
/// &measurement units for DepthNear and DepthFar
pub const TIFFTAG_DEPTHUNITS: u32 = 51180;
/// &measurement geometry for the depth map
pub const TIFFTAG_DEPTHMEASURETYPE: u32 = 51181;
/// &a string that documents how the enhanced image data was processed.
pub const TIFFTAG_ENHANCEPARAMS: u32 = 51182;
/// &spatially varying gain tables that can be applied as starting point
pub const TIFFTAG_PROFILEGAINTABLEMAP: u32 = 52525;
/// &a string that identifies the semantic mask
pub const TIFFTAG_SEMANTICNAME: u32 = 52526;
/// &a string that identifies a specific instance in a semantic mask
pub const TIFFTAG_SEMANTICINSTANCEID: u32 = 52528;
/// &the crop rectangle of this IFD's mask, relative to the main image
pub const TIFFTAG_MASKSUBAREA: u32 = 52536;
/// &color transforms to apply to masked image regions
pub const TIFFTAG_RGBTABLES: u32 = 52543;
/// &the illuminant used for the third set of color calibration tags
pub const TIFFTAG_CALIBRATIONILLUMINANT3: u32 = 52529;
/// &matrix to convert XYZ values to reference camera native color space under CalibrationIlluminant3
pub const TIFFTAG_COLORMATRIX3: u32 = 52531;
/// &matrix to transform reference camera native space values to individual camera native space values under CalibrationIlluminant3
pub const TIFFTAG_CAMERACALIBRATION3: u32 = 52530;
/// &dimensionality reduction matrix for use in color conversion to XYZ under CalibrationIlluminant3
pub const TIFFTAG_REDUCTIONMATRIX3: u32 = 52538;
/// &the data for the third HSV table
pub const TIFFTAG_PROFILEHUESATMAPDATA3: u32 = 52537;
/// &matrix to map white balanced camera colors to XYZ D50
pub const TIFFTAG_FORWARDMATRIX3: u32 = 52532;
/// &data for the first calibration illuminant
pub const TIFFTAG_ILLUMINANTDATA1: u32 = 52533;
/// &data for the second calibration illuminant
pub const TIFFTAG_ILLUMINANTDATA2: u32 = 52534;
/// &data for the third calibration illuminant
// Deliberately retains upstream `include/tiff.h` value `53535` (DNG 1.6 spec uses 52535) for ABI parity.
pub const TIFFTAG_ILLUMINANTDATA3: u32 = 53535;
/// dimensions of CFA pattern
pub const TIFFTAG_EP_CFAREPEATPATTERNDIM: u32 = 33421;
/// color filter array pattern
pub const TIFFTAG_EP_CFAPATTERN: u32 = 33422;
/// battery level (rational or ASCII)
pub const TIFFTAG_EP_BATTERYLEVEL: u32 = 33423;
/// Number of multi-field images
pub const TIFFTAG_EP_INTERLACE: u32 = 34857;
/// Alias IPTC/NAA Newspaper Association RichTIFF
pub const TIFFTAG_EP_IPTC_NAA: u32 = 33723;
/// Time zone offset relative to UTC
pub const TIFFTAG_EP_TIMEZONEOFFSET: u32 = 34858;
/// Number of seconds capture was delayed from button press
pub const TIFFTAG_EP_SELFTIMERMODE: u32 = 34859;
/// Flash energy, or range if there is uncertainty
pub const TIFFTAG_EP_FLASHENERGY: u32 = 37387;
/// Spatial frequency response
pub const TIFFTAG_EP_SPATIALFREQUENCYRESPONSE: u32 = 37388;
/// Camera noise measurement values
pub const TIFFTAG_EP_NOISE: u32 = 37389;
/// Focal plane X resolution
pub const TIFFTAG_EP_FOCALPLANEXRESOLUTION: u32 = 37390;
/// Focal plane Y resolution
pub const TIFFTAG_EP_FOCALPLANEYRESOLUTION: u32 = 37391;
/// Focal plane resolution unit
pub const TIFFTAG_EP_FOCALPLANERESOLUTIONUNIT: u32 = 37392;
/// Number of image when several of burst shot stored in same TIFF/EP
pub const TIFFTAG_EP_IMAGENUMBER: u32 = 37393;
/// Security classification
pub const TIFFTAG_EP_SECURITYCLASSIFICATION: u32 = 37394;
/// Record of what has been done to the image
pub const TIFFTAG_EP_IMAGEHISTORY: u32 = 37395;
/// Exposure index
pub const TIFFTAG_EP_EXPOSUREINDEX: u32 = 37397;
/// TIFF/EP standard version, n.n.n.n
pub const TIFFTAG_EP_STANDARDID: u32 = 37398;
/// Type of image sensor
pub const TIFFTAG_EP_SENSINGMETHOD: u32 = 37399;
/// Exposure time
pub const TIFFTAG_EP_EXPOSURETIME: u32 = 33434;
/// F number
pub const TIFFTAG_EP_FNUMBER: u32 = 33437;
/// Exposure program
pub const TIFFTAG_EP_EXPOSUREPROGRAM: u32 = 34850;
/// Spectral sensitivity
pub const TIFFTAG_EP_SPECTRALSENSITIVITY: u32 = 34852;
/// ISO speed rating
pub const TIFFTAG_EP_ISOSPEEDRATINGS: u32 = 34855;
/// Optoelectric conversion factor
pub const TIFFTAG_EP_OECF: u32 = 34856;
/// Date and time of original data generation
pub const TIFFTAG_EP_DATETIMEORIGINAL: u32 = 36867;
/// Image compression mode
pub const TIFFTAG_EP_COMPRESSEDBITSPERPIXEL: u32 = 37122;
/// Shutter speed
pub const TIFFTAG_EP_SHUTTERSPEEDVALUE: u32 = 37377;
/// Aperture
pub const TIFFTAG_EP_APERTUREVALUE: u32 = 37378;
/// Brightness
pub const TIFFTAG_EP_BRIGHTNESSVALUE: u32 = 37379;
/// Exposure bias
pub const TIFFTAG_EP_EXPOSUREBIASVALUE: u32 = 37380;
/// Maximum lens aperture
pub const TIFFTAG_EP_MAXAPERTUREVALUE: u32 = 37381;
/// Subject distance
pub const TIFFTAG_EP_SUBJECTDISTANCE: u32 = 37382;
/// Metering mode
pub const TIFFTAG_EP_METERINGMODE: u32 = 37383;
/// Light source
pub const TIFFTAG_EP_LIGHTSOURCE: u32 = 37384;
/// Flash
pub const TIFFTAG_EP_FLASH: u32 = 37385;
/// Lens focal length
pub const TIFFTAG_EP_FOCALLENGTH: u32 = 37386;
/// Subject location (area)
pub const TIFFTAG_EP_SUBJECTLOCATION: u32 = 37396;
/// Define by GDAL for geospatial georeferencing through RPC: <http://geotiff.maptools.org/rpc_prop.html>
pub const TIFFTAG_RPCCOEFFICIENT: u32 = 50844;
/// Alias Sketchbook Pro layer usage description.
pub const TIFFTAG_ALIAS_LAYER_METADATA: u32 = 50784;
/// <https://www.awaresystems.be/imaging/tiff/tifftags/tiff_rsid.html>
pub const TIFFTAG_TIFF_RSID: u32 = 50908;
/// <https://www.awaresystems.be/imaging/tiff/tifftags/geo_metadata.html>
pub const TIFFTAG_GEO_METADATA: u32 = 50909;
/// <http://wwwimages.adobe.com/www.adobe.com/content/dam/Adobe/en/products/photoshop/pdfs/dng_spec_1.4.0.0.pdf>
pub const TIFFTAG_EXTRACAMERAPROFILES: u32 = 50933;
/// hue shift correction data
pub const TIFFTAG_DCSHUESHIFTVALUES: u32 = 65535;
/// Group 3/4 format control
pub const TIFFTAG_FAXMODE: u32 = 65536;
/// default, include RTC
pub const FAXMODE_CLASSIC: i32 = 0x0000;
/// no RTC at end of data
pub const FAXMODE_NORTC: i32 = 0x0001;
/// no EOL code at end of row
pub const FAXMODE_NOEOL: i32 = 0x0002;
/// byte align row
pub const FAXMODE_BYTEALIGN: i32 = 0x0004;
/// word align row
pub const FAXMODE_WORDALIGN: i32 = 0x0008;
/// TIFF Class F
pub const FAXMODE_CLASSF: i32 = FAXMODE_NORTC;
/// Compression quality level
pub const TIFFTAG_JPEGQUALITY: u32 = 65537;
/// Auto RGB<=>YCbCr convert?
pub const TIFFTAG_JPEGCOLORMODE: u32 = 65538;
/// no conversion (default)
pub const JPEGCOLORMODE_RAW: i32 = 0x0000;
/// do auto conversion
pub const JPEGCOLORMODE_RGB: i32 = 0x0001;
/// What to put in JPEGTables
pub const TIFFTAG_JPEGTABLESMODE: u32 = 65539;
/// include quantization tbls
pub const JPEGTABLESMODE_QUANT: i32 = 0x0001;
/// include Huffman tbls
pub const JPEGTABLESMODE_HUFF: i32 = 0x0002;
/// G3/G4 fill function
pub const TIFFTAG_FAXFILLFUNC: u32 = 65540;
/// PixarLogCodec I/O data sz
pub const TIFFTAG_PIXARLOGDATAFMT: u32 = 65549;
/// regular u_char samples
pub const PIXARLOGDATAFMT_8BIT: i32 = 0;
/// ABGR-order u_chars
pub const PIXARLOGDATAFMT_8BITABGR: i32 = 1;
/// 11-bit log-encoded (raw)
pub const PIXARLOGDATAFMT_11BITLOG: i32 = 2;
/// as per PICIO (1.0==2048)
pub const PIXARLOGDATAFMT_12BITPICIO: i32 = 3;
/// signed short samples
pub const PIXARLOGDATAFMT_16BIT: i32 = 4;
/// IEEE float samples
pub const PIXARLOGDATAFMT_FLOAT: i32 = 5;
/// imager model & filter
pub const TIFFTAG_DCSIMAGERTYPE: u32 = 65550;
/// M3 chip (1280 x 1024)
pub const DCSIMAGERMODEL_M3: i32 = 0;
/// M5 chip (1536 x 1024)
pub const DCSIMAGERMODEL_M5: i32 = 1;
/// M6 chip (3072 x 2048)
pub const DCSIMAGERMODEL_M6: i32 = 2;
/// infrared filter
pub const DCSIMAGERFILTER_IR: i32 = 0;
/// monochrome filter
pub const DCSIMAGERFILTER_MONO: i32 = 1;
/// color filter array
pub const DCSIMAGERFILTER_CFA: i32 = 2;
/// other filter
pub const DCSIMAGERFILTER_OTHER: i32 = 3;
/// interpolation mode
pub const TIFFTAG_DCSINTERPMODE: u32 = 65551;
/// whole image, default
pub const DCSINTERPMODE_NORMAL: i32 = 0x0;
/// preview of image (384x256)
pub const DCSINTERPMODE_PREVIEW: i32 = 0x1;
/// color balance values
pub const TIFFTAG_DCSBALANCEARRAY: u32 = 65552;
/// color correction values
pub const TIFFTAG_DCSCORRECTMATRIX: u32 = 65553;
/// gamma value
pub const TIFFTAG_DCSGAMMA: u32 = 65554;
/// toe & shoulder points
pub const TIFFTAG_DCSTOESHOULDERPTS: u32 = 65555;
/// calibration file desc
pub const TIFFTAG_DCSCALIBRATIONFD: u32 = 65556;
/// compression quality level
pub const TIFFTAG_ZIPQUALITY: u32 = 65557;
/// PixarLog uses same scale
pub const TIFFTAG_PIXARLOGQUALITY: u32 = 65558;
/// area of image to acquire
pub const TIFFTAG_DCSCLIPRECTANGLE: u32 = 65559;
/// SGILog user data format
pub const TIFFTAG_SGILOGDATAFMT: u32 = 65560;
/// IEEE float samples
pub const SGILOGDATAFMT_FLOAT: i32 = 0;
/// 16-bit samples
pub const SGILOGDATAFMT_16BIT: i32 = 1;
/// uninterpreted data
pub const SGILOGDATAFMT_RAW: i32 = 2;
/// 8-bit RGB monitor values
pub const SGILOGDATAFMT_8BIT: i32 = 3;
/// SGILog data encoding control
pub const TIFFTAG_SGILOGENCODE: u32 = 65561;
/// do not dither encoded values
pub const SGILOGENCODE_NODITHER: i32 = 0;
/// randomly dither encd values
pub const SGILOGENCODE_RANDITHER: i32 = 1;
/// LZMA2 preset (compression level)
pub const TIFFTAG_LZMAPRESET: u32 = 65562;
/// interface for per sample tags
pub const TIFFTAG_PERSAMPLE: u32 = 65563;
/// present as a single value
pub const PERSAMPLE_MERGED: i32 = 0;
/// present as multiple values
pub const PERSAMPLE_MULTI: i32 = 1;
/// ZSTD compression level
pub const TIFFTAG_ZSTD_LEVEL: u32 = 65564;
/// LERC version
pub const TIFFTAG_LERC_VERSION: u32 = 65565;
pub const LERC_VERSION_2_4: i32 = 4;
/// LERC additional compression
pub const TIFFTAG_LERC_ADD_COMPRESSION: u32 = 65566;
pub const LERC_ADD_COMPRESSION_NONE: i32 = 0;
pub const LERC_ADD_COMPRESSION_DEFLATE: i32 = 1;
pub const LERC_ADD_COMPRESSION_ZSTD: i32 = 2;
/// LERC maximum error
pub const TIFFTAG_LERC_MAXZERROR: u32 = 65567;
/// WebP compression level
pub const TIFFTAG_WEBP_LEVEL: u32 = 65568;
/// WebP lossless/lossy
pub const TIFFTAG_WEBP_LOSSLESS: u32 = 65569;
/// WebP lossless exact mode. Set-only mode. Default is 1. Can be set to 0 to increase compression rate, but R,G,B in areas where alpha = 0 will not be preserved
pub const TIFFTAG_WEBP_LOSSLESS_EXACT: u32 = 65571;
/// ZIP codec: to get/set the sub-codec to use. Will default to libdeflate when available
pub const TIFFTAG_DEFLATE_SUBCODEC: u32 = 65570;
pub const DEFLATE_SUBCODEC_ZLIB: i32 = 0;
pub const DEFLATE_SUBCODEC_LIBDEFLATE: i32 = 1;
/// Exposure time
pub const EXIFTAG_EXPOSURETIME: u32 = 33434;
/// F number
pub const EXIFTAG_FNUMBER: u32 = 33437;
/// Exposure program
pub const EXIFTAG_EXPOSUREPROGRAM: u32 = 34850;
/// Spectral sensitivity
pub const EXIFTAG_SPECTRALSENSITIVITY: u32 = 34852;
/// ISO speed rating
pub const EXIFTAG_ISOSPEEDRATINGS: u32 = 34855;
/// Photographic Sensitivity (new name for tag 34855)
pub const EXIFTAG_PHOTOGRAPHICSENSITIVITY: u32 = 34855;
/// Optoelectric conversion factor
pub const EXIFTAG_OECF: u32 = 34856;
/// Exif version
pub const EXIFTAG_EXIFVERSION: u32 = 36864;
/// Date and time of original data generation
pub const EXIFTAG_DATETIMEORIGINAL: u32 = 36867;
/// Date and time of digital data generation
pub const EXIFTAG_DATETIMEDIGITIZED: u32 = 36868;
/// Meaning of each component
pub const EXIFTAG_COMPONENTSCONFIGURATION: u32 = 37121;
/// Image compression mode
pub const EXIFTAG_COMPRESSEDBITSPERPIXEL: u32 = 37122;
/// Shutter speed
pub const EXIFTAG_SHUTTERSPEEDVALUE: u32 = 37377;
/// Aperture
pub const EXIFTAG_APERTUREVALUE: u32 = 37378;
/// Brightness
pub const EXIFTAG_BRIGHTNESSVALUE: u32 = 37379;
/// Exposure bias
pub const EXIFTAG_EXPOSUREBIASVALUE: u32 = 37380;
/// Maximum lens aperture
pub const EXIFTAG_MAXAPERTUREVALUE: u32 = 37381;
/// Subject distance
pub const EXIFTAG_SUBJECTDISTANCE: u32 = 37382;
/// Metering mode
pub const EXIFTAG_METERINGMODE: u32 = 37383;
/// Light source
pub const EXIFTAG_LIGHTSOURCE: u32 = 37384;
/// Flash
pub const EXIFTAG_FLASH: u32 = 37385;
/// Lens focal length
pub const EXIFTAG_FOCALLENGTH: u32 = 37386;
/// Subject area
pub const EXIFTAG_SUBJECTAREA: u32 = 37396;
/// Manufacturer notes
pub const EXIFTAG_MAKERNOTE: u32 = 37500;
/// User comments
pub const EXIFTAG_USERCOMMENT: u32 = 37510;
/// DateTime subseconds
pub const EXIFTAG_SUBSECTIME: u32 = 37520;
/// DateTimeOriginal subseconds
pub const EXIFTAG_SUBSECTIMEORIGINAL: u32 = 37521;
/// DateTimeDigitized subseconds
pub const EXIFTAG_SUBSECTIMEDIGITIZED: u32 = 37522;
/// Supported Flashpix version
pub const EXIFTAG_FLASHPIXVERSION: u32 = 40960;
/// Color space information
pub const EXIFTAG_COLORSPACE: u32 = 40961;
/// Valid image width
pub const EXIFTAG_PIXELXDIMENSION: u32 = 40962;
/// Valid image height
pub const EXIFTAG_PIXELYDIMENSION: u32 = 40963;
/// Related audio file
pub const EXIFTAG_RELATEDSOUNDFILE: u32 = 40964;
/// Flash energy
pub const EXIFTAG_FLASHENERGY: u32 = 41483;
/// Spatial frequency response
pub const EXIFTAG_SPATIALFREQUENCYRESPONSE: u32 = 41484;
/// Focal plane X resolution
pub const EXIFTAG_FOCALPLANEXRESOLUTION: u32 = 41486;
/// Focal plane Y resolution
pub const EXIFTAG_FOCALPLANEYRESOLUTION: u32 = 41487;
/// Focal plane resolution unit
pub const EXIFTAG_FOCALPLANERESOLUTIONUNIT: u32 = 41488;
/// Subject location
pub const EXIFTAG_SUBJECTLOCATION: u32 = 41492;
/// Exposure index
pub const EXIFTAG_EXPOSUREINDEX: u32 = 41493;
/// Sensing method
pub const EXIFTAG_SENSINGMETHOD: u32 = 41495;
/// File source
pub const EXIFTAG_FILESOURCE: u32 = 41728;
/// Scene type
pub const EXIFTAG_SCENETYPE: u32 = 41729;
/// CFA pattern
pub const EXIFTAG_CFAPATTERN: u32 = 41730;
/// Custom image processing
pub const EXIFTAG_CUSTOMRENDERED: u32 = 41985;
/// Exposure mode
pub const EXIFTAG_EXPOSUREMODE: u32 = 41986;
/// White balance
pub const EXIFTAG_WHITEBALANCE: u32 = 41987;
/// Digital zoom ratio
pub const EXIFTAG_DIGITALZOOMRATIO: u32 = 41988;
/// Focal length in 35 mm film
pub const EXIFTAG_FOCALLENGTHIN35MMFILM: u32 = 41989;
/// Scene capture type
pub const EXIFTAG_SCENECAPTURETYPE: u32 = 41990;
/// Gain control
pub const EXIFTAG_GAINCONTROL: u32 = 41991;
/// Contrast
pub const EXIFTAG_CONTRAST: u32 = 41992;
/// Saturation
pub const EXIFTAG_SATURATION: u32 = 41993;
/// Sharpness
pub const EXIFTAG_SHARPNESS: u32 = 41994;
/// Device settings description
pub const EXIFTAG_DEVICESETTINGDESCRIPTION: u32 = 41995;
/// Subject distance range
pub const EXIFTAG_SUBJECTDISTANCERANGE: u32 = 41996;
/// Unique image ID
pub const EXIFTAG_IMAGEUNIQUEID: u32 = 42016;
/// The SensitivityType tag indicates which one of the parameters of ISO12232 is the PhotographicSensitivity tag.
pub const EXIFTAG_SENSITIVITYTYPE: u32 = 34864;
/// This tag indicates the standard output sensitivity value of a camera or input device defined in ISO 12232.
pub const EXIFTAG_STANDARDOUTPUTSENSITIVITY: u32 = 34865;
/// recommended exposure index
pub const EXIFTAG_RECOMMENDEDEXPOSUREINDEX: u32 = 34866;
/// ISO speed value
pub const EXIFTAG_ISOSPEED: u32 = 34867;
/// ISO speed latitude yyy
pub const EXIFTAG_ISOSPEEDLATITUDEYYY: u32 = 34868;
/// ISO speed latitude zzz
pub const EXIFTAG_ISOSPEEDLATITUDEZZZ: u32 = 34869;
/// offset from UTC of the time of DateTime tag.
pub const EXIFTAG_OFFSETTIME: u32 = 36880;
/// offset from UTC of the time of DateTimeOriginal tag.
pub const EXIFTAG_OFFSETTIMEORIGINAL: u32 = 36881;
/// offset from UTC of the time of DateTimeDigitized tag.
pub const EXIFTAG_OFFSETTIMEDIGITIZED: u32 = 36882;
/// Temperature as the ambient situation at the shot in dergee Celsius
pub const EXIFTAG_TEMPERATURE: u32 = 37888;
/// Humidity as the ambient situation at the shot in percent
pub const EXIFTAG_HUMIDITY: u32 = 37889;
/// Pressure as the ambient situation at the shot hecto-Pascal (hPa)
pub const EXIFTAG_PRESSURE: u32 = 37890;
/// WaterDepth as the ambient situation at the shot in meter (m)
pub const EXIFTAG_WATERDEPTH: u32 = 37891;
/// Acceleration (a scalar regardless of direction) as the ambientsituation at the shot in units of mGal (10-5 m/s^2)
pub const EXIFTAG_ACCELERATION: u32 = 37892;
pub const EXIFTAG_CAMERAELEVATIONANGLE: u32 = 37893;
/// owner of a camera
pub const EXIFTAG_CAMERAOWNERNAME: u32 = 42032;
/// serial number of the body of the camera
pub const EXIFTAG_BODYSERIALNUMBER: u32 = 42033;
pub const EXIFTAG_LENSSPECIFICATION: u32 = 42034;
/// the lens manufacturer
pub const EXIFTAG_LENSMAKE: u32 = 42035;
/// the lens model name and model number
pub const EXIFTAG_LENSMODEL: u32 = 42036;
/// the serial number of the interchangeable lens
pub const EXIFTAG_LENSSERIALNUMBER: u32 = 42037;
/// value of coefficient gamma
pub const EXIFTAG_GAMMA: u32 = 42240;
/// composite image
pub const EXIFTAG_COMPOSITEIMAGE: u32 = 42080;
/// source image number of composite image
pub const EXIFTAG_SOURCEIMAGENUMBEROFCOMPOSITEIMAGE: u32 = 42081;
/// source exposure times of composite image
pub const EXIFTAG_SOURCEEXPOSURETIMESOFCOMPOSITEIMAGE: u32 = 42082;
/// Indicates the version of GPSInfoIFD.
pub const GPSTAG_VERSIONID: u32 = 0;
/// Indicates whether the latitude is north or south latitude.
pub const GPSTAG_LATITUDEREF: u32 = 1;
/// Indicates the latitude.
pub const GPSTAG_LATITUDE: u32 = 2;
/// Indicates whether the longitude is east or west longitude.
pub const GPSTAG_LONGITUDEREF: u32 = 3;
/// Indicates the longitude.
pub const GPSTAG_LONGITUDE: u32 = 4;
/// Indicates the altitude used as the reference altitude.
pub const GPSTAG_ALTITUDEREF: u32 = 5;
/// Indicates the altitude based on the reference in GPSAltitudeRef.
pub const GPSTAG_ALTITUDE: u32 = 6;
/// Indicates the time as UTC (Coordinated Universal Time).
pub const GPSTAG_TIMESTAMP: u32 = 7;
/// Indicates the GPS satellites used for measurements.
pub const GPSTAG_SATELLITES: u32 = 8;
/// Indicates the status of the GPS receiver when the image is recorded.
pub const GPSTAG_STATUS: u32 = 9;
/// Indicates the GPS measurement mode.
pub const GPSTAG_MEASUREMODE: u32 = 10;
/// Indicates the GPS DOP (data degree of precision).
pub const GPSTAG_DOP: u32 = 11;
/// Indicates the unit used to express the GPS receiver speed of movement.
pub const GPSTAG_SPEEDREF: u32 = 12;
/// Indicates the speed of GPS receiver movement.
pub const GPSTAG_SPEED: u32 = 13;
/// Indicates the reference for giving the direction of GPS receiver movement.
pub const GPSTAG_TRACKREF: u32 = 14;
/// Indicates the direction of GPS receiver movement.
pub const GPSTAG_TRACK: u32 = 15;
/// Indicates the reference for giving the direction of the image when it is captured.
pub const GPSTAG_IMGDIRECTIONREF: u32 = 16;
/// Indicates the direction of the image when it was captured.
pub const GPSTAG_IMGDIRECTION: u32 = 17;
/// Indicates the geodetic survey data used by the GPS receiver. (e.g. WGS-84)
pub const GPSTAG_MAPDATUM: u32 = 18;
/// Indicates whether the latitude of the destination point is north or south latitude.
pub const GPSTAG_DESTLATITUDEREF: u32 = 19;
/// Indicates the latitude of the destination point.
pub const GPSTAG_DESTLATITUDE: u32 = 20;
/// Indicates whether the longitude of the destination point is east or west longitude.
pub const GPSTAG_DESTLONGITUDEREF: u32 = 21;
/// Indicates the longitude of the destination point.
pub const GPSTAG_DESTLONGITUDE: u32 = 22;
/// Indicates the reference used for giving the bearing to the destination point.
pub const GPSTAG_DESTBEARINGREF: u32 = 23;
/// Indicates the bearing to the destination point.
pub const GPSTAG_DESTBEARING: u32 = 24;
/// Indicates the unit used to express the distance to the destination point.
pub const GPSTAG_DESTDISTANCEREF: u32 = 25;
/// Indicates the distance to the destination point.
pub const GPSTAG_DESTDISTANCE: u32 = 26;
/// A character string recording the name of the method used for location finding.
pub const GPSTAG_PROCESSINGMETHOD: u32 = 27;
/// A character string recording the name of the GPS area.
pub const GPSTAG_AREAINFORMATION: u32 = 28;
/// A character string recording date and time information relative to UTC (Coordinated Universal Time).
pub const GPSTAG_DATESTAMP: u32 = 29;
/// Indicates whether differential correction is applied to the GPS receiver.
pub const GPSTAG_DIFFERENTIAL: u32 = 30;
/// Indicates horizontal positioning errors in meters.
pub const GPSTAG_GPSHPOSITIONINGERROR: u32 = 31;

/// `TIFFPrintDirectory` formatting flags (`TIFFPRINT_*` in `include/tiffio.h`).
pub const TIFFPRINT_NONE: i64 = 0x0;
pub const TIFFPRINT_STRIPS: i64 = 0x1;
pub const TIFFPRINT_CURVES: i64 = 0x2;
pub const TIFFPRINT_COLORMAP: i64 = 0x4;
pub const TIFFPRINT_JPEGQTABLES: i64 = 0x100;
pub const TIFFPRINT_JPEGACTABLES: i64 = 0x200;
pub const TIFFPRINT_JPEGDCTABLES: i64 = 0x200;

/// Returns the canonical number of color channels defined by a `PhotometricInterpretation` code,
/// matching upstream LibTIFF's `TIFFReadDirectory()` ExtraSamples normalization (`0` for unknown
/// or non-standard photometric codes such as `LogL`/`CFA`).
pub const fn max_color_channels(photometric: u16) -> u16 {
    match photometric {
        PHOTOMETRIC_PALETTE | PHOTOMETRIC_MINISWHITE | PHOTOMETRIC_MINISBLACK => 1,
        PHOTOMETRIC_RGB
        | PHOTOMETRIC_YCBCR
        | PHOTOMETRIC_CIELAB
        | PHOTOMETRIC_LOGLUV
        | PHOTOMETRIC_ITULAB
        | PHOTOMETRIC_ICCLAB => 3,
        PHOTOMETRIC_SEPARATED | PHOTOMETRIC_MASK => 4,
        _ => 0,
    }
}

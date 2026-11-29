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

//! LibTIFF 4.7.2 field descriptor tables (`tif_dirinfo.c`), custom tag merging
//! (`TIFFMergeFieldInfo`), tag extenders (`TIFFSetTagExtender`), anonymous fields, and
//! `TIFFPrintDirectory`-compatible formatting.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{
    self, TiffDataType, COMPRESSION_ADOBE_DEFLATE, COMPRESSION_CCITTFAX3, COMPRESSION_CCITTFAX4,
    COMPRESSION_CCITTRLE, COMPRESSION_CCITTRLEW, COMPRESSION_DEFLATE, COMPRESSION_JBIG,
    COMPRESSION_JPEG, COMPRESSION_LERC, COMPRESSION_LZMA, COMPRESSION_LZW, COMPRESSION_NEXT,
    COMPRESSION_NONE, COMPRESSION_OJPEG, COMPRESSION_PACKBITS, COMPRESSION_PIXARLOG,
    COMPRESSION_SGILOG, COMPRESSION_SGILOG24, COMPRESSION_THUNDERSCAN, COMPRESSION_WEBP,
    COMPRESSION_ZSTD, EXTRASAMPLE_ASSOCALPHA, EXTRASAMPLE_UNASSALPHA, EXTRASAMPLE_UNSPECIFIED,
    FILETYPE_MASK, FILETYPE_PAGE, FILETYPE_REDUCEDIMAGE, FILLORDER_LSB2MSB, FILLORDER_MSB2LSB,
    ORIENTATION_BOTLEFT, ORIENTATION_BOTRIGHT, ORIENTATION_LEFTBOT, ORIENTATION_LEFTTOP,
    ORIENTATION_RIGHTBOT, ORIENTATION_RIGHTTOP, ORIENTATION_TOPLEFT, ORIENTATION_TOPRIGHT,
    PHOTOMETRIC_CFA, PHOTOMETRIC_CIELAB, PHOTOMETRIC_ICCLAB, PHOTOMETRIC_ITULAB,
    PHOTOMETRIC_LOGL, PHOTOMETRIC_LOGLUV, PHOTOMETRIC_MASK, PHOTOMETRIC_MINISBLACK,
    PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_PALETTE, PHOTOMETRIC_RGB, PHOTOMETRIC_SEPARATED,
    PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, PREDICTOR_FLOATINGPOINT,
    PREDICTOR_HORIZONTAL, PREDICTOR_NONE, RESUNIT_CENTIMETER, RESUNIT_INCH, RESUNIT_NONE,
    SAMPLEFORMAT_COMPLEXIEEEFP, SAMPLEFORMAT_COMPLEXINT, SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_INT,
    SAMPLEFORMAT_UINT, SAMPLEFORMAT_VOID, THRESHHOLD_BILEVEL, THRESHHOLD_ERRORDIFFUSE,
    THRESHHOLD_HALFTONE, TIFFPRINT_COLORMAP, TIFFPRINT_CURVES, TIFFPRINT_JPEGACTABLES,
    TIFFPRINT_JPEGQTABLES, TIFFPRINT_STRIPS, TIFF_SPP, TIFF_VARIABLE, TIFF_VARIABLE2,
};

use crate::tag_value::TagValue;

#[cfg(test)]
#[path = "field_tests.rs"]
mod field_tests;

/// Sentinel read/write count value denoting custom/codec-managed counts (`-4`).
pub const FIELD_COUNT_CUSTOM: i16 = -4;

/// LibTIFF `field_bit` constants matching `tif_dir.h`.
pub const FIELD_PSEUDO: u16 = 0;
/// Alias for [`FIELD_PSEUDO`] (`0`): tags ignored when reading/writing IFDs (`tif_dir.h` `FIELD_IGNORE`).
pub const FIELD_IGNORE: u16 = 0;
pub const FIELD_IMAGEDIMENSIONS: u16 = 1;
pub const FIELD_TILEDIMENSIONS: u16 = 2;
pub const FIELD_RESOLUTION: u16 = 3;
pub const FIELD_POSITION: u16 = 4;
pub const FIELD_SUBFILETYPE: u16 = 5;
pub const FIELD_BITSPERSAMPLE: u16 = 6;
pub const FIELD_COMPRESSION: u16 = 7;
pub const FIELD_PHOTOMETRIC: u16 = 8;
pub const FIELD_THRESHHOLDING: u16 = 9;
pub const FIELD_FILLORDER: u16 = 10;
pub const FIELD_ORIENTATION: u16 = 15;
pub const FIELD_SAMPLESPERPIXEL: u16 = 16;
pub const FIELD_ROWSPERSTRIP: u16 = 17;
pub const FIELD_MINSAMPLEVALUE: u16 = 18;
pub const FIELD_MAXSAMPLEVALUE: u16 = 19;
pub const FIELD_PLANARCONFIG: u16 = 20;
pub const FIELD_RESOLUTIONUNIT: u16 = 22;
pub const FIELD_PAGENUMBER: u16 = 23;
pub const FIELD_STRIPBYTECOUNTS: u16 = 24;
pub const FIELD_STRIPOFFSETS: u16 = 25;
pub const FIELD_COLORMAP: u16 = 26;
pub const FIELD_EXTRASAMPLES: u16 = 31;
pub const FIELD_SAMPLEFORMAT: u16 = 32;
pub const FIELD_SMINSAMPLEVALUE: u16 = 33;
pub const FIELD_SMAXSAMPLEVALUE: u16 = 34;
pub const FIELD_IMAGEDEPTH: u16 = 35;
pub const FIELD_TILEDEPTH: u16 = 36;
pub const FIELD_HALFTONEHINTS: u16 = 37;
pub const FIELD_YCBCRSUBSAMPLING: u16 = 39;
pub const FIELD_YCBCRPOSITIONING: u16 = 40;
pub const FIELD_REFBLACKWHITE: u16 = 41;
pub const FIELD_TRANSFERFUNCTION: u16 = 44;
pub const FIELD_INKNAMES: u16 = 46;
pub const FIELD_SUBIFD: u16 = 49;
pub const FIELD_NUMBEROFINKS: u16 = 50;
pub const FIELD_CUSTOM: u16 = tags::FIELD_CUSTOM;
pub const FIELD_CODEC: u16 = 66;

/// GeoTIFF tag numbers registered by `libgeotiff`.
pub const TIFFTAG_GEO_PIXEL_SCALE: u32 = 33550;
pub const TIFFTAG_GEO_KEY_DIRECTORY: u32 = 34735;
pub const TIFFTAG_GEO_DOUBLE_PARAMS: u32 = 34736;
pub const TIFFTAG_GEO_ASCII_PARAMS: u32 = 34737;
/// Adobe TIFF 6.0 draft TransferRange tag (`342`).
pub const TIFFTAG_TRANSFERRANGE: u32 = 342;

/// Expected value count for a TIFF field (`field_readcount` / `field_writecount`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldCount {
    /// Fixed number of elements (including `0` for pseudo-tags).
    Fixed(u16),
    /// 16-bit variable count (`TIFF_VARIABLE = -1`).
    Variable16,
    /// Matches `SamplesPerPixel` (`TIFF_SPP = -2`).
    Spp,
    /// 32-bit variable count (`TIFF_VARIABLE2 = -3`).
    Variable32,
    /// Custom/unspecified count (`-4`).
    Custom,
}

impl FieldCount {
    /// Converts a C `short` read/write count (handling `-1`, `-2`, `-3`, `<= -4`).
    pub const fn from_raw(raw: i16) -> Self {
        match raw {
            TIFF_VARIABLE => Self::Variable16,
            TIFF_SPP => Self::Spp,
            TIFF_VARIABLE2 => Self::Variable32,
            ..=-4 => Self::Custom,
            n => Self::Fixed(n as u16),
        }
    }

    /// Converts this [`FieldCount`] to C `int` matching `TIFFFieldReadCount` / `TIFFFieldWriteCount`.
    pub const fn to_i32(self) -> i32 {
        match self {
            Self::Fixed(n) => n as i32,
            Self::Variable16 => TIFF_VARIABLE as i32,
            Self::Spp => TIFF_SPP as i32,
            Self::Variable32 => TIFF_VARIABLE2 as i32,
            Self::Custom => FIELD_COUNT_CUSTOM as i32,
        }
    }

    /// Returns `true` if the count is variable, per-sample, or custom.
    pub const fn is_variable(self) -> bool {
        !matches!(self, Self::Fixed(_))
    }

    /// Checks whether `actual_count` satisfies this count specification for `samples_per_pixel`.
    pub fn matches_count(self, actual_count: usize, samples_per_pixel: u16) -> bool {
        match self {
            Self::Fixed(n) => actual_count == usize::from(n),
            Self::Variable16 => actual_count <= usize::from(u16::MAX),
            Self::Variable32 => u32::try_from(actual_count).is_ok(),
            Self::Spp => actual_count == usize::from(samples_per_pixel.max(1)),
            Self::Custom => true,
        }
    }
}

/// Alias matching the LibTIFF C internal enum name (`TIFFSetGetFieldType`).
pub type TiffSetGetFieldType = SetGetFieldType;

/// C `TIFFGetField` / `TIFFSetField` ABI parameter passing convention matching LibTIFF 4.7.2
/// `TIFFSetGetFieldType` (`tif_dir.h`).
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SetGetFieldType {
    Undefined = 0,
    Ascii = 1,
    Uint8 = 2,
    Sint8 = 3,
    Uint16 = 4,
    Sint16 = 5,
    Uint32 = 6,
    Sint32 = 7,
    Uint64 = 8,
    Sint64 = 9,
    Float = 10,
    Double = 11,
    Ifd8 = 12,
    Int = 13,
    Uint16Pair = 14,
    C0Ascii = 15,
    C0Uint8 = 16,
    C0Sint8 = 17,
    C0Uint16 = 18,
    C0Sint16 = 19,
    C0Uint32 = 20,
    C0Sint32 = 21,
    C0Uint64 = 22,
    C0Sint64 = 23,
    C0Float = 24,
    C0Double = 25,
    C0Ifd8 = 26,
    C16Ascii = 27,
    C16Uint8 = 28,
    C16Sint8 = 29,
    C16Uint16 = 30,
    C16Sint16 = 31,
    C16Uint32 = 32,
    C16Sint32 = 33,
    C16Uint64 = 34,
    C16Sint64 = 35,
    C16Float = 36,
    C16Double = 37,
    C16Ifd8 = 38,
    C32Ascii = 39,
    C32Uint8 = 40,
    C32Sint8 = 41,
    C32Uint16 = 42,
    C32Sint16 = 43,
    C32Uint32 = 44,
    C32Sint32 = 45,
    C32Uint64 = 46,
    C32Sint64 = 47,
    C32Float = 48,
    C32Double = 49,
    C32Ifd8 = 50,
    Other = 51,
}

impl SetGetFieldType {
    /// Alias for [`Self::Other`] (`TIFF_SETGET_OTHER`).
    pub const CUSTOM: Self = Self::Other;

    /// Returns the element storage size in bytes matching `TIFFFieldSetGetSize`.
    pub const fn set_get_size(self) -> usize {
        match self {
            Self::Undefined
            | Self::Ascii
            | Self::Uint8
            | Self::Sint8
            | Self::C0Ascii
            | Self::C0Uint8
            | Self::C0Sint8
            | Self::C16Ascii
            | Self::C16Uint8
            | Self::C16Sint8
            | Self::C32Ascii
            | Self::C32Uint8
            | Self::C32Sint8
            | Self::Other => 1,
            Self::Uint16
            | Self::Sint16
            | Self::C0Uint16
            | Self::C0Sint16
            | Self::C16Uint16
            | Self::C16Sint16
            | Self::C32Uint16
            | Self::C32Sint16 => 2,
            Self::Uint32
            | Self::Sint32
            | Self::Float
            | Self::Int
            | Self::Uint16Pair
            | Self::C0Uint32
            | Self::C0Sint32
            | Self::C0Float
            | Self::C16Uint32
            | Self::C16Sint32
            | Self::C16Float
            | Self::C32Uint32
            | Self::C32Sint32
            | Self::C32Float => 4,
            Self::Uint64
            | Self::Sint64
            | Self::Double
            | Self::Ifd8
            | Self::C0Uint64
            | Self::C0Sint64
            | Self::C0Double
            | Self::C0Ifd8
            | Self::C16Uint64
            | Self::C16Sint64
            | Self::C16Double
            | Self::C16Ifd8
            | Self::C32Uint64
            | Self::C32Sint64
            | Self::C32Double
            | Self::C32Ifd8 => 8,
        }
    }

    /// Returns the count argument byte size (`0`, `2`, or `4`) matching `TIFFFieldSetGetCountSize`.
    pub const fn set_get_count_size(self) -> usize {
        match self {
            Self::C16Ascii
            | Self::C16Uint8
            | Self::C16Sint8
            | Self::C16Uint16
            | Self::C16Sint16
            | Self::C16Uint32
            | Self::C16Sint32
            | Self::C16Uint64
            | Self::C16Sint64
            | Self::C16Float
            | Self::C16Double
            | Self::C16Ifd8 => 2,
            Self::C32Ascii
            | Self::C32Uint8
            | Self::C32Sint8
            | Self::C32Uint16
            | Self::C32Sint16
            | Self::C32Uint32
            | Self::C32Sint32
            | Self::C32Uint64
            | Self::C32Sint64
            | Self::C32Float
            | Self::C32Double
            | Self::C32Ifd8 => 4,
            _ => 0,
        }
    }
}

/// Metadata describing a TIFF/EXIF/GPS/custom/anonymous field (`TIFFField`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDescriptor {
    /// Numeric tag identifier.
    pub tag: u32,
    /// Expected element count when reading.
    pub read_count: FieldCount,
    /// Expected element count when writing.
    pub write_count: FieldCount,
    /// Canonical TIFF data type.
    pub field_type: TiffDataType,
    /// Internal directory presence bit (`FIELD_*`).
    pub field_bit: u16,
    /// Whether this field can be modified after writing starts.
    pub ok_to_change: bool,
    /// Whether C `TIFFSetField` / `TIFFGetField` passes an explicit count argument.
    pub pass_count: bool,
    /// Human-readable field name (`"Tag <N>"` when anonymous).
    pub name: Cow<'static, str>,
    /// `true` if synthesized for an unrecognized tag (`_TIFFCreateAnonField`).
    pub is_anonymous: bool,
    /// C varargs `TIFFSetField`/`TIFFGetField` passing convention.
    pub set_get_type: SetGetFieldType,
    /// Optional sub-directory field descriptors (for `EXIFIFDOffset` and `GPSIFDOffset`).
    pub sub_fields: Option<Vec<FieldDescriptor>>,
}

impl FieldDescriptor {
    /// Returns the numeric tag (`TIFFFieldTag`).
    #[inline]
    pub fn tag(&self) -> u32 {
        self.tag
    }

    /// Returns the field name (`TIFFFieldName`).
    #[inline]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the canonical TIFF data type (`TIFFFieldDataType`).
    #[inline]
    pub fn data_type(&self) -> TiffDataType {
        self.field_type
    }

    /// Returns whether C varargs passes an explicit count (`TIFFFieldPassCount`).
    #[inline]
    pub fn pass_count(&self) -> bool {
        self.pass_count
    }

    /// Returns the read count specification (`TIFFFieldReadCount`).
    #[inline]
    pub fn read_count(&self) -> FieldCount {
        self.read_count
    }

    /// Returns the read count as C `int`.
    #[inline]
    pub fn read_count_raw(&self) -> i32 {
        self.read_count.to_i32()
    }

    /// Returns the write count specification (`TIFFFieldWriteCount`).
    #[inline]
    pub fn write_count(&self) -> FieldCount {
        self.write_count
    }

    /// Returns the write count as C `int`.
    #[inline]
    pub fn write_count_raw(&self) -> i32 {
        self.write_count.to_i32()
    }

    /// Returns whether this descriptor is anonymous (`TIFFFieldIsAnonymous`).
    #[inline]
    pub fn is_anonymous(&self) -> bool {
        self.is_anonymous
    }

    /// Returns `true` if this field has `field_bit == FIELD_IGNORE` (`0`).
    #[inline]
    pub const fn is_ignored(&self) -> bool {
        self.field_bit == FIELD_IGNORE
    }

    /// Returns the `SetGetFieldType` element size in bytes (`TIFFFieldSetGetSize`).
    #[inline]
    pub fn set_get_size(&self) -> usize {
        self.set_get_type.set_get_size()
    }

    /// Returns the `SetGetFieldType` count width in bytes (`TIFFFieldSetGetCountSize`).
    #[inline]
    pub fn set_get_count_size(&self) -> usize {
        self.set_get_type.set_get_count_size()
    }

    /// Checks whether an on-disk `actual` [`TiffDataType`] is compatible with this field
    /// (`TIFFFieldCheckType` / `CheckDirEntry` semantics).
    pub fn check_type(&self, actual: TiffDataType) -> bool {
        match self.field_type {
            TiffDataType::Notype => true,
            _ if actual == TiffDataType::Notype => false,
            dt if dt == actual => true,
            TiffDataType::Byte | TiffDataType::Undefined => {
                matches!(actual, TiffDataType::Byte | TiffDataType::Undefined)
            }
            TiffDataType::Ascii => matches!(
                actual,
                TiffDataType::Ascii | TiffDataType::Byte | TiffDataType::Undefined
            ),
            TiffDataType::Sbyte
            | TiffDataType::Short
            | TiffDataType::Sshort
            | TiffDataType::Long
            | TiffDataType::Slong
            | TiffDataType::Long8
            | TiffDataType::Slong8
            | TiffDataType::Ifd
            | TiffDataType::Ifd8 => is_integer_type(actual),
            TiffDataType::Rational
            | TiffDataType::Srational
            | TiffDataType::Float
            | TiffDataType::Double => is_numeric_type(actual),
        }
    }
}

#[inline]
const fn is_integer_type(dt: TiffDataType) -> bool {
    matches!(
        dt,
        TiffDataType::Byte
            | TiffDataType::Sbyte
            | TiffDataType::Short
            | TiffDataType::Sshort
            | TiffDataType::Long
            | TiffDataType::Slong
            | TiffDataType::Long8
            | TiffDataType::Slong8
            | TiffDataType::Ifd
            | TiffDataType::Ifd8
    )
}

#[inline]
const fn is_numeric_type(dt: TiffDataType) -> bool {
    is_integer_type(dt)
        || matches!(
            dt,
            TiffDataType::Rational
                | TiffDataType::Srational
                | TiffDataType::Float
                | TiffDataType::Double
        )
}

/// Custom field definition mirroring C `TIFFFieldInfo` (`include/tiffio.h`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldInfo {
    /// Numeric tag identifier.
    pub tag: u32,
    /// C `short` read count (`>= -3`; `0` allowed only when `field_bit == FIELD_IGNORE`).
    pub read_count: i16,
    /// C `short` write count (`>= -3`; `0` allowed only when `field_bit == FIELD_IGNORE`).
    pub write_count: i16,
    /// TIFF data type (`TIFF_NOTYPE` maps to [`SetGetFieldType::Undefined`]).
    pub field_type: TiffDataType,
    /// Directory field bit (`FIELD_CUSTOM` for user tags, `FIELD_IGNORE` for ignored tags).
    pub field_bit: u16,
    /// Whether the field can be changed after initial directory write.
    pub ok_to_change: bool,
    /// Whether `TIFFSetField`/`TIFFGetField` passes an explicit count argument.
    pub pass_count: bool,
    /// Field name.
    pub name: String,
}

impl FieldInfo {
    /// Converts this [`FieldInfo`] into a [`FieldDescriptor`] matching LibTIFF 4.7.2
    /// `TIFFMergeFieldInfo` validation and `set_field_type` assignment rules.
    pub fn to_descriptor(&self) -> TiffResult<FieldDescriptor> {
        if self.read_count < -3 || self.write_count < -3 {
            return Err(TiffError::Diagnostic(Diagnostic::error(
                "TIFFMergeFieldInfo",
                "The value of field_readcount %d and field_writecount %d must be greater than or equal to -3.",
                vec![
                    DiagArg::I32(i32::from(self.read_count)),
                    DiagArg::I32(i32::from(self.write_count)),
                ],
            )));
        }
        if (self.read_count == 0 || self.write_count == 0) && self.field_bit != FIELD_IGNORE {
            return Err(TiffError::Diagnostic(Diagnostic::error(
                "TIFFMergeFieldInfo",
                "The value of field_readcount %d and field_writecount %d may only be zero for field_bit = 0 (i.e. ignored tags).",
                vec![
                    DiagArg::I32(i32::from(self.read_count)),
                    DiagArg::I32(i32::from(self.write_count)),
                ],
            )));
        }
        let read_count = FieldCount::from_raw(self.read_count);
        let write_count = FieldCount::from_raw(self.write_count);
        let set_get_type = infer_set_get_type(self.field_type, write_count, self.pass_count);
        Ok(FieldDescriptor {
            tag: self.tag,
            read_count,
            write_count,
            field_type: self.field_type,
            field_bit: self.field_bit,
            ok_to_change: self.ok_to_change,
            pass_count: self.pass_count,
            name: Cow::Owned(self.name.clone()),
            is_anonymous: false,
            set_get_type,
            sub_fields: None,
        })
    }
}

#[derive(Clone, Copy)]
enum SetGetGroup {
    Scalar,
    C0,
    C16,
    C32,
}

fn map_type_by_group(dt: TiffDataType, grp: SetGetGroup) -> SetGetFieldType {
    use SetGetFieldType as SG;
    let (scalar, c0, c16, c32) = match dt {
        TiffDataType::Ascii => (SG::Ascii, SG::C0Ascii, SG::C16Ascii, SG::C32Ascii),
        TiffDataType::Byte | TiffDataType::Undefined => {
            (SG::Uint8, SG::C0Uint8, SG::C16Uint8, SG::C32Uint8)
        }
        TiffDataType::Sbyte => (SG::Sint8, SG::C0Sint8, SG::C16Sint8, SG::C32Sint8),
        TiffDataType::Short => (SG::Uint16, SG::C0Uint16, SG::C16Uint16, SG::C32Uint16),
        TiffDataType::Sshort => (SG::Sint16, SG::C0Sint16, SG::C16Sint16, SG::C32Sint16),
        TiffDataType::Long => (SG::Uint32, SG::C0Uint32, SG::C16Uint32, SG::C32Uint32),
        TiffDataType::Slong => (SG::Sint32, SG::C0Sint32, SG::C16Sint32, SG::C32Sint32),
        TiffDataType::Long8 => (SG::Uint64, SG::C0Uint64, SG::C16Uint64, SG::C32Uint64),
        TiffDataType::Slong8 => (SG::Sint64, SG::C0Sint64, SG::C16Sint64, SG::C32Sint64),
        TiffDataType::Rational | TiffDataType::Srational | TiffDataType::Float => {
            (SG::Float, SG::C0Float, SG::C16Float, SG::C32Float)
        }
        TiffDataType::Double => (SG::Double, SG::C0Double, SG::C16Double, SG::C32Double),
        TiffDataType::Ifd | TiffDataType::Ifd8 => (SG::Ifd8, SG::C0Ifd8, SG::C16Ifd8, SG::C32Ifd8),
        TiffDataType::Notype => return SG::Undefined,
    };
    match grp {
        SetGetGroup::Scalar => scalar,
        SetGetGroup::C0 => c0,
        SetGetGroup::C16 => c16,
        SetGetGroup::C32 => c32,
    }
}

fn infer_set_get_type(
    dt: TiffDataType,
    write_count: FieldCount,
    pass_count: bool,
) -> SetGetFieldType {
    if dt == TiffDataType::Ascii && write_count == FieldCount::Variable16 && !pass_count {
        return SetGetFieldType::Ascii;
    }
    match (write_count, pass_count) {
        (FieldCount::Fixed(1), false) => map_type_by_group(dt, SetGetGroup::Scalar),
        (FieldCount::Fixed(n), false) if n > 1 => map_type_by_group(dt, SetGetGroup::C0),
        (FieldCount::Variable16, true) => map_type_by_group(dt, SetGetGroup::C16),
        (FieldCount::Variable32, true) => map_type_by_group(dt, SetGetGroup::C32),
        _ => SetGetFieldType::Undefined,
    }
}

/// Callback invoked to merge custom field descriptors into a [`FieldRegistry`] (`TIFFExtendProc`).
pub type TagExtender = Arc<dyn Fn(&mut FieldRegistry) + Send + Sync>;

static GLOBAL_TAG_EXTENDER: Mutex<Option<TagExtender>> = Mutex::new(None);

fn lock_global_extender() -> std::sync::MutexGuard<'static, Option<TagExtender>> {
    GLOBAL_TAG_EXTENDER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Sets the process-global [`TagExtender`] callback (`TIFFSetTagExtender`), returning the previous
/// callback without holding the lock across user code.
pub fn set_tag_extender(extender: Option<TagExtender>) -> Option<TagExtender> {
    let mut guard = lock_global_extender();
    std::mem::replace(&mut *guard, extender)
}

/// Returns a clone of the currently installed global [`TagExtender`], if any.
pub fn get_tag_extender() -> Option<TagExtender> {
    lock_global_extender().clone()
}

/// Invokes the currently installed global [`TagExtender`] on `registry` after dropping the global
/// mutex so callbacks may re-entrantly query or update [`set_tag_extender`].
pub fn invoke_tag_extender(registry: &mut FieldRegistry) {
    if let Some(ext) = get_tag_extender() {
        ext(registry);
    }
}

/// Sorted, extensible registry of TIFF [`FieldDescriptor`] definitions (`tif_fields`).
///
/// Built-in base tables are cached globally in [`OnceLock`] with copy-on-write (`Arc`) sharing
/// and `Cow<'static, str>` names so opening a directory allocates zero descriptor strings.
#[derive(Clone)]
pub struct FieldRegistry {
    fields: Arc<Vec<FieldDescriptor>>,
    extender: Option<TagExtender>,
}

impl fmt::Debug for FieldRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldRegistry")
            .field("count", &self.fields.len())
            .field("has_extender", &self.extender.is_some())
            .finish()
    }
}

impl Default for FieldRegistry {
    fn default() -> Self {
        Self::standard()
    }
}

impl FieldRegistry {
    /// Creates an empty [`FieldRegistry`].
    pub fn empty() -> Self {
        static EMPTY_CACHE: OnceLock<Arc<Vec<FieldDescriptor>>> = OnceLock::new();
        Self {
            fields: Arc::clone(EMPTY_CACHE.get_or_init(|| Arc::new(Vec::new()))),
            extender: None,
        }
    }

    /// Creates a registry populated with standard TIFF 6.0, BigTIFF, GeoTIFF, GDAL, DNG, and
    /// codec/pseudo-tag descriptors (equivalent to [`Self::with_extensions`]).
    pub fn standard() -> Self {
        Self::with_extensions()
    }

    /// Creates a registry populated with core TIFF plus GeoTIFF, GDAL, extended DNG, and
    /// codec/pseudo-tag descriptors (cached via [`OnceLock`]).
    pub fn with_extensions() -> Self {
        Self {
            fields: Arc::clone(cached_with_extensions_arc()),
            extender: None,
        }
    }

    /// Creates a registry populated strictly with the 153 built-in LibTIFF 4.7.2 `tiffFields`
    /// (cached via [`OnceLock`]; excludes GeoTIFF, GDAL, extended DNG, and codec/pseudo tags).
    pub fn core_tiff() -> Self {
        Self {
            fields: Arc::clone(cached_core_tiff_arc()),
            extender: None,
        }
    }

    /// Creates a registry populated with the 81 EXIF private directory fields (`_TIFFGetExifFields`).
    pub fn exif() -> Self {
        Self {
            fields: Arc::clone(cached_exif_arc()),
            extender: None,
        }
    }

    /// Creates a registry populated with the 32 GPS private directory fields (`_TIFFGetGpsFields`).
    pub fn gps() -> Self {
        Self {
            fields: Arc::clone(cached_gps_arc()),
            extender: None,
        }
    }

    /// Builds a sorted registry from an iterator of [`FieldDescriptor`]s, deduplicating by `tag`.
    pub fn from_descriptors(descriptors: impl IntoIterator<Item = FieldDescriptor>) -> Self {
        let mut reg = Self::empty();
        let vec: Vec<FieldDescriptor> = descriptors.into_iter().collect();
        reg.insert_descriptors_vec(vec);
        reg
    }

    fn insert_descriptors_vec(&mut self, mut descriptors: Vec<FieldDescriptor>) -> usize {
        if descriptors.is_empty() {
            return 0;
        }
        let fields = Arc::make_mut(&mut self.fields);
        if fields.is_empty() {
            descriptors.sort_by(|a, b| {
                a.tag
                    .cmp(&b.tag)
                    .then_with(|| a.is_anonymous.cmp(&b.is_anonymous))
            });
            descriptors.dedup_by_key(|d| d.tag);
            let added = descriptors.len();
            *fields = descriptors;
            return added;
        }
        let mut added = 0usize;
        for desc in descriptors {
            let idx = fields.partition_point(|f| f.tag < desc.tag);
            if idx < fields.len() && fields[idx].tag == desc.tag {
                if fields[idx].is_anonymous && !desc.is_anonymous {
                    fields[idx] = desc;
                }
                continue;
            }
            fields.insert(idx, desc);
            added += 1;
        }
        added
    }

    /// Merges pre-built [`FieldDescriptor`] entries (such as [`codec_fields_for_scheme`] or
    /// [`geotiff_and_gdal_fields`]), skipping tags that are already registered.
    pub fn merge_descriptors(&mut self, descriptors: &[FieldDescriptor]) -> usize {
        self.insert_descriptors_vec(descriptors.to_vec())
    }

    /// Merges custom [`FieldInfo`] entries (`TIFFMergeFieldInfo`), validating all entries before
    /// modifying the registry and skipping tags that are already registered.
    pub fn merge_field_info(&mut self, infos: &[FieldInfo]) -> TiffResult<usize> {
        let mut converted = Vec::with_capacity(infos.len());
        for info in infos {
            converted.push(info.to_descriptor()?);
        }
        Ok(self.insert_descriptors_vec(converted))
    }

    /// Looks up a field descriptor matching `tag` and `data_type` (`TIFFFindField`).
    ///
    /// Passing [`TiffDataType::Notype`] (`TIFF_ANY`) matches any registered data type for `tag`.
    pub fn find_field(&self, tag: u32, data_type: TiffDataType) -> Option<&FieldDescriptor> {
        let start = self.fields.partition_point(|f| f.tag < tag);
        for desc in &self.fields[start..] {
            if desc.tag != tag {
                break;
            }
            if data_type == TiffDataType::Notype || desc.field_type == data_type {
                return Some(desc);
            }
        }
        None
    }

    /// Looks up a field descriptor by numeric tag (`TIFFFieldWithTag`).
    pub fn field_with_tag(&self, tag: u32) -> Option<&FieldDescriptor> {
        self.find_field(tag, TiffDataType::Notype)
    }

    /// Looks up a field descriptor by exact case-sensitive name (`TIFFFieldWithName`).
    pub fn field_with_name(&self, name: &str) -> Option<&FieldDescriptor> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// Returns an existing field for `(tag, data_type)` or registers a new anonymous descriptor
    /// named `"Tag {tag}"` matching `_TIFFCreateAnonField`.
    pub fn register_anonymous(&mut self, tag: u32, data_type: TiffDataType) -> &FieldDescriptor {
        let start = self.fields.partition_point(|f| f.tag < tag);
        let existing_idx = self.fields[start..]
            .iter()
            .take_while(|f| f.tag == tag)
            .position(|f| data_type == TiffDataType::Notype || f.field_type == data_type)
            .map(|rel| start + rel);
        if let Some(idx) = existing_idx {
            return &self.fields[idx];
        }
        let desc = FieldDescriptor {
            tag,
            read_count: FieldCount::Variable32,
            write_count: FieldCount::Variable32,
            field_type: data_type,
            field_bit: FIELD_CUSTOM,
            ok_to_change: true,
            pass_count: true,
            name: Cow::Owned(format!("Tag {tag}")),
            is_anonymous: true,
            set_get_type: map_type_by_group(data_type, SetGetGroup::C32),
            sub_fields: None,
        };
        let fields = Arc::make_mut(&mut self.fields);
        let insert_at = fields.partition_point(|f| f.tag <= tag);
        fields.insert(insert_at, desc);
        &fields[insert_at]
    }

    /// Removes all synthesized anonymous field descriptors (`is_anonymous == true`) from the
    /// registry, matching LibTIFF's per-directory cleanup before reading the next IFD.
    pub fn clear_anonymous_fields(&mut self) {
        if self.fields.iter().any(|f| f.is_anonymous) {
            Arc::make_mut(&mut self.fields).retain(|f| !f.is_anonymous);
        }
    }

    /// Installs a per-registry [`TagExtender`] callback, returning the previous callback.
    pub fn set_extender(&mut self, extender: Option<TagExtender>) -> Option<TagExtender> {
        std::mem::replace(&mut self.extender, extender)
    }

    /// Invokes the per-registry [`TagExtender`] (if any) without holding any internal borrow/lock.
    pub fn apply_extender(&mut self) {
        if let Some(ext) = self.extender.clone() {
            ext(self);
        }
    }

    /// Returns all registered field descriptors in sorted tag order.
    #[inline]
    pub fn fields(&self) -> &[FieldDescriptor] {
        &self.fields
    }

    /// Returns the number of registered field descriptors.
    #[inline]
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// Returns `true` if the registry contains zero field descriptors.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

#[derive(Clone, Copy)]
enum SubFieldsKind {
    None,
    Exif,
    Gps,
}

struct FieldSpec {
    tag: u32,
    read: i16,
    write: i16,
    dt: TiffDataType,
    sg: SetGetFieldType,
    bit: u16,
    ok: bool,
    pass: bool,
    name: &'static str,
    sub: SubFieldsKind,
}

macro_rules! fspec {
    ($tag:expr, $read:expr, $write:expr, $dt:expr, $sg:expr, $bit:expr, $ok:expr, $pass:expr, $name:expr) => {
        FieldSpec {
            tag: $tag,
            read: $read,
            write: $write,
            dt: $dt,
            sg: $sg,
            bit: $bit,
            ok: $ok,
            pass: $pass,
            name: $name,
            sub: SubFieldsKind::None,
        }
    };
}

macro_rules! fspec_sub {
    ($tag:expr, $read:expr, $write:expr, $dt:expr, $sg:expr, $bit:expr, $ok:expr, $pass:expr, $name:expr, $sub:expr) => {
        FieldSpec {
            tag: $tag,
            read: $read,
            write: $write,
            dt: $dt,
            sg: $sg,
            bit: $bit,
            ok: $ok,
            pass: $pass,
            name: $name,
            sub: $sub,
        }
    };
}

fn spec_to_descriptor(s: &FieldSpec) -> FieldDescriptor {
    FieldDescriptor {
        tag: s.tag,
        read_count: FieldCount::from_raw(s.read),
        write_count: FieldCount::from_raw(s.write),
        field_type: s.dt,
        field_bit: s.bit,
        ok_to_change: s.ok,
        pass_count: s.pass,
        name: Cow::Borrowed(s.name),
        is_anonymous: false,
        set_get_type: s.sg,
        sub_fields: match s.sub {
            SubFieldsKind::None => None,
            SubFieldsKind::Exif => Some(exif_fields()),
            SubFieldsKind::Gps => Some(gps_fields()),
        },
    }
}

fn build_sorted_unique(groups: &[&[FieldSpec]]) -> Arc<Vec<FieldDescriptor>> {
    let total: usize = groups.iter().map(|g| g.len()).sum();
    let mut vec = Vec::with_capacity(total);
    for &specs in groups {
        for s in specs {
            vec.push(spec_to_descriptor(s));
        }
    }
    vec.sort_by_key(|d| d.tag);
    vec.dedup_by_key(|d| d.tag);
    Arc::new(vec)
}

use SetGetFieldType as SG;
use TiffDataType as DT;

const CORE_TIFF_SPECS: &[FieldSpec] = &[
    fspec!(tags::TIFFTAG_SUBFILETYPE, 1, 1, DT::Long, SG::Uint32, FIELD_SUBFILETYPE, true, false, "SubfileType"),
    fspec!(tags::TIFFTAG_OSUBFILETYPE, 1, 1, DT::Short, SG::Undefined, FIELD_PSEUDO, true, false, "OldSubfileType"),
    fspec!(tags::TIFFTAG_IMAGEWIDTH, 1, 1, DT::Long, SG::Uint32, FIELD_IMAGEDIMENSIONS, false, false, "ImageWidth"),
    fspec!(tags::TIFFTAG_IMAGELENGTH, 1, 1, DT::Long, SG::Uint32, FIELD_IMAGEDIMENSIONS, true, false, "ImageLength"),
    fspec!(tags::TIFFTAG_BITSPERSAMPLE, 1, 1, DT::Short, SG::Uint16, FIELD_BITSPERSAMPLE, false, false, "BitsPerSample"),
    fspec!(tags::TIFFTAG_COMPRESSION, 1, 1, DT::Short, SG::Uint16, FIELD_COMPRESSION, false, false, "Compression"),
    fspec!(tags::TIFFTAG_PHOTOMETRIC, 1, 1, DT::Short, SG::Uint16, FIELD_PHOTOMETRIC, false, false, "PhotometricInterpretation"),
    fspec!(tags::TIFFTAG_THRESHHOLDING, 1, 1, DT::Short, SG::Uint16, FIELD_THRESHHOLDING, true, false, "Threshholding"),
    fspec!(tags::TIFFTAG_CELLWIDTH, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "CellWidth"),
    fspec!(tags::TIFFTAG_CELLLENGTH, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "CellLength"),
    fspec!(tags::TIFFTAG_FILLORDER, 1, 1, DT::Short, SG::Uint16, FIELD_FILLORDER, false, false, "FillOrder"),
    fspec!(tags::TIFFTAG_DOCUMENTNAME, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DocumentName"),
    fspec!(tags::TIFFTAG_IMAGEDESCRIPTION, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "ImageDescription"),
    fspec!(tags::TIFFTAG_MAKE, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "Make"),
    fspec!(tags::TIFFTAG_MODEL, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "Model"),
    fspec!(tags::TIFFTAG_STRIPOFFSETS, -1, -1, DT::Long8, SG::Undefined, FIELD_STRIPOFFSETS, false, false, "StripOffsets"),
    fspec!(tags::TIFFTAG_ORIENTATION, 1, 1, DT::Short, SG::Uint16, FIELD_ORIENTATION, false, false, "Orientation"),
    fspec!(tags::TIFFTAG_SAMPLESPERPIXEL, 1, 1, DT::Short, SG::Uint16, FIELD_SAMPLESPERPIXEL, false, false, "SamplesPerPixel"),
    fspec!(tags::TIFFTAG_ROWSPERSTRIP, 1, 1, DT::Long, SG::Uint32, FIELD_ROWSPERSTRIP, false, false, "RowsPerStrip"),
    fspec!(tags::TIFFTAG_STRIPBYTECOUNTS, -1, -1, DT::Long8, SG::Undefined, FIELD_STRIPBYTECOUNTS, false, false, "StripByteCounts"),
    fspec!(tags::TIFFTAG_MINSAMPLEVALUE, -2, -1, DT::Short, SG::Uint16, FIELD_MINSAMPLEVALUE, true, false, "MinSampleValue"),
    fspec!(tags::TIFFTAG_MAXSAMPLEVALUE, -2, -1, DT::Short, SG::Uint16, FIELD_MAXSAMPLEVALUE, true, false, "MaxSampleValue"),
    fspec!(tags::TIFFTAG_XRESOLUTION, 1, 1, DT::Rational, SG::Float, FIELD_RESOLUTION, true, false, "XResolution"),
    fspec!(tags::TIFFTAG_YRESOLUTION, 1, 1, DT::Rational, SG::Float, FIELD_RESOLUTION, true, false, "YResolution"),
    fspec!(tags::TIFFTAG_PLANARCONFIG, 1, 1, DT::Short, SG::Uint16, FIELD_PLANARCONFIG, false, false, "PlanarConfiguration"),
    fspec!(tags::TIFFTAG_PAGENAME, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "PageName"),
    fspec!(tags::TIFFTAG_XPOSITION, 1, 1, DT::Rational, SG::Float, FIELD_POSITION, true, false, "XPosition"),
    fspec!(tags::TIFFTAG_YPOSITION, 1, 1, DT::Rational, SG::Float, FIELD_POSITION, true, false, "YPosition"),
    fspec!(tags::TIFFTAG_FREEOFFSETS, -1, -1, DT::Long8, SG::Undefined, FIELD_PSEUDO, false, false, "FreeOffsets"),
    fspec!(tags::TIFFTAG_FREEBYTECOUNTS, -1, -1, DT::Long8, SG::Undefined, FIELD_PSEUDO, false, false, "FreeByteCounts"),
    fspec!(tags::TIFFTAG_GRAYRESPONSEUNIT, 1, 1, DT::Short, SG::Undefined, FIELD_PSEUDO, true, false, "GrayResponseUnit"),
    fspec!(tags::TIFFTAG_GRAYRESPONSECURVE, -1, -1, DT::Short, SG::Undefined, FIELD_PSEUDO, true, false, "GrayResponseCurve"),
    fspec!(tags::TIFFTAG_RESOLUTIONUNIT, 1, 1, DT::Short, SG::Uint16, FIELD_RESOLUTIONUNIT, true, false, "ResolutionUnit"),
    fspec!(tags::TIFFTAG_PAGENUMBER, 2, 2, DT::Short, SG::Uint16Pair, FIELD_PAGENUMBER, true, false, "PageNumber"),
    fspec!(tags::TIFFTAG_COLORRESPONSEUNIT, 1, 1, DT::Short, SG::Undefined, FIELD_PSEUDO, true, false, "ColorResponseUnit"),
    fspec!(tags::TIFFTAG_TRANSFERFUNCTION, -1, -1, DT::Short, SG::Other, FIELD_TRANSFERFUNCTION, true, false, "TransferFunction"),
    fspec!(tags::TIFFTAG_SOFTWARE, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "Software"),
    fspec!(tags::TIFFTAG_DATETIME, 20, 20, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DateTime"),
    fspec!(tags::TIFFTAG_ARTIST, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "Artist"),
    fspec!(tags::TIFFTAG_HOSTCOMPUTER, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "HostComputer"),
    fspec!(tags::TIFFTAG_WHITEPOINT, 2, 2, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "WhitePoint"),
    fspec!(tags::TIFFTAG_PRIMARYCHROMATICITIES, 6, 6, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "PrimaryChromaticities"),
    fspec!(tags::TIFFTAG_COLORMAP, -1, -1, DT::Short, SG::Other, FIELD_COLORMAP, true, false, "ColorMap"),
    fspec!(tags::TIFFTAG_HALFTONEHINTS, 2, 2, DT::Short, SG::Uint16Pair, FIELD_HALFTONEHINTS, true, false, "HalftoneHints"),
    fspec!(tags::TIFFTAG_TILEWIDTH, 1, 1, DT::Long, SG::Uint32, FIELD_TILEDIMENSIONS, false, false, "TileWidth"),
    fspec!(tags::TIFFTAG_TILELENGTH, 1, 1, DT::Long, SG::Uint32, FIELD_TILEDIMENSIONS, false, false, "TileLength"),
    fspec!(tags::TIFFTAG_TILEOFFSETS, -1, 1, DT::Long8, SG::Undefined, FIELD_STRIPOFFSETS, false, false, "TileOffsets"),
    fspec!(tags::TIFFTAG_TILEBYTECOUNTS, -1, 1, DT::Long8, SG::Undefined, FIELD_STRIPBYTECOUNTS, false, false, "TileByteCounts"),
    fspec!(tags::TIFFTAG_SUBIFD, -1, -1, DT::Ifd8, SG::C16Ifd8, FIELD_SUBIFD, true, true, "SubIFD"),
    fspec!(tags::TIFFTAG_INKSET, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, false, false, "InkSet"),
    fspec!(tags::TIFFTAG_INKNAMES, -1, -1, DT::Ascii, SG::C16Ascii, FIELD_INKNAMES, true, true, "InkNames"),
    fspec!(tags::TIFFTAG_NUMBEROFINKS, 1, 1, DT::Short, SG::Uint16, FIELD_NUMBEROFINKS, true, false, "NumberOfInks"),
    fspec!(tags::TIFFTAG_DOTRANGE, 2, 2, DT::Short, SG::Uint16Pair, FIELD_CUSTOM, false, false, "DotRange"),
    fspec!(tags::TIFFTAG_TARGETPRINTER, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "TargetPrinter"),
    fspec!(tags::TIFFTAG_EXTRASAMPLES, -1, -1, DT::Short, SG::C16Uint16, FIELD_EXTRASAMPLES, false, true, "ExtraSamples"),
    fspec!(tags::TIFFTAG_SAMPLEFORMAT, -1, -1, DT::Short, SG::Uint16, FIELD_SAMPLEFORMAT, false, false, "SampleFormat"),
    fspec!(tags::TIFFTAG_SMINSAMPLEVALUE, -2, -1, DT::Notype, SG::Double, FIELD_SMINSAMPLEVALUE, true, false, "SMinSampleValue"),
    fspec!(tags::TIFFTAG_SMAXSAMPLEVALUE, -2, -1, DT::Notype, SG::Double, FIELD_SMAXSAMPLEVALUE, true, false, "SMaxSampleValue"),
    fspec!(tags::TIFFTAG_CLIPPATH, -3, -3, DT::Byte, SG::C32Uint8, FIELD_CUSTOM, false, true, "ClipPath"),
    fspec!(tags::TIFFTAG_XCLIPPATHUNITS, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, false, false, "XClipPathUnits"),
    fspec!(tags::TIFFTAG_YCLIPPATHUNITS, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, false, false, "YClipPathUnits"),
    fspec!(tags::TIFFTAG_INDEXED, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "Indexed"),
    fspec!(tags::TIFFTAG_GLOBALPARAMETERSIFD, 1, 1, DT::Ifd8, SG::Ifd8, FIELD_CUSTOM, true, false, "GlobalParametersIFD"),
    fspec!(tags::TIFFTAG_PROFILETYPE, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ProfileType"),
    fspec!(tags::TIFFTAG_FAXPROFILE, 1, 1, DT::Byte, SG::Uint8, FIELD_CUSTOM, true, false, "FaxProfile"),
    fspec!(tags::TIFFTAG_CODINGMETHODS, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "CodingMethods"),
    fspec!(tags::TIFFTAG_VERSIONYEAR, 4, 4, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "VersionYear"),
    fspec!(tags::TIFFTAG_MODENUMBER, 1, 1, DT::Byte, SG::Uint8, FIELD_CUSTOM, true, false, "ModeNumber"),
    fspec!(tags::TIFFTAG_DECODE, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "Decode"),
    fspec!(tags::TIFFTAG_IMAGEBASECOLOR, -1, -1, DT::Short, SG::C16Uint16, FIELD_CUSTOM, true, true, "ImageBaseColor"),
    fspec!(tags::TIFFTAG_T82OPTIONS, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "T82Options"),
    fspec!(tags::TIFFTAG_YCBCRCOEFFICIENTS, 3, 3, DT::Rational, SG::C0Float, FIELD_CUSTOM, false, false, "YCbCrCoefficients"),
    fspec!(tags::TIFFTAG_YCBCRSUBSAMPLING, 2, 2, DT::Short, SG::Uint16Pair, FIELD_YCBCRSUBSAMPLING, false, false, "YCbCrSubsampling"),
    fspec!(tags::TIFFTAG_YCBCRPOSITIONING, 1, 1, DT::Short, SG::Uint16, FIELD_YCBCRPOSITIONING, false, false, "YCbCrPositioning"),
    fspec!(tags::TIFFTAG_REFERENCEBLACKWHITE, 6, 6, DT::Rational, SG::C0Float, FIELD_REFBLACKWHITE, true, false, "ReferenceBlackWhite"),
    fspec!(tags::TIFFTAG_STRIPROWCOUNTS, -1, -1, DT::Long, SG::C16Uint32, FIELD_CUSTOM, true, true, "StripRowCounts"),
    fspec!(tags::TIFFTAG_XMLPACKET, -3, -3, DT::Byte, SG::C32Uint8, FIELD_CUSTOM, true, true, "XMLPacket"),
    fspec!(tags::TIFFTAG_MATTEING, 1, 1, DT::Short, SG::Uint16, FIELD_EXTRASAMPLES, false, false, "Matteing"),
    fspec!(tags::TIFFTAG_DATATYPE, -2, -1, DT::Short, SG::Uint16, FIELD_SAMPLEFORMAT, false, false, "DataType"),
    fspec!(tags::TIFFTAG_IMAGEDEPTH, 1, 1, DT::Long, SG::Uint32, FIELD_IMAGEDEPTH, false, false, "ImageDepth"),
    fspec!(tags::TIFFTAG_TILEDEPTH, 1, 1, DT::Long, SG::Uint32, FIELD_TILEDEPTH, false, false, "TileDepth"),
    fspec!(tags::TIFFTAG_PIXAR_IMAGEFULLWIDTH, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ImageFullWidth"),
    fspec!(tags::TIFFTAG_PIXAR_IMAGEFULLLENGTH, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ImageFullLength"),
    fspec!(tags::TIFFTAG_PIXAR_TEXTUREFORMAT, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "TextureFormat"),
    fspec!(tags::TIFFTAG_PIXAR_WRAPMODES, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "TextureWrapModes"),
    fspec!(tags::TIFFTAG_PIXAR_FOVCOT, 1, 1, DT::Float, SG::Float, FIELD_CUSTOM, true, false, "FieldOfViewCotangent"),
    fspec!(tags::TIFFTAG_PIXAR_MATRIX_WORLDTOSCREEN, 16, 16, DT::Float, SG::C0Float, FIELD_CUSTOM, true, false, "MatrixWorldToScreen"),
    fspec!(tags::TIFFTAG_PIXAR_MATRIX_WORLDTOCAMERA, 16, 16, DT::Float, SG::C0Float, FIELD_CUSTOM, true, false, "MatrixWorldToCamera"),
    fspec!(tags::TIFFTAG_CFAREPEATPATTERNDIM, 2, 2, DT::Short, SG::C0Uint16, FIELD_CUSTOM, true, false, "EP CFARepeatPatternDim"),
    fspec!(tags::TIFFTAG_CFAPATTERN, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "EP CFAPattern"),
    fspec!(tags::TIFFTAG_COPYRIGHT, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "Copyright"),
    fspec!(tags::TIFFTAG_RICHTIFFIPTC, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "RichTIFFIPTC"),
    fspec!(tags::TIFFTAG_PHOTOSHOP, -3, -3, DT::Byte, SG::C32Uint8, FIELD_CUSTOM, true, true, "Photoshop"),
    fspec_sub!(tags::TIFFTAG_EXIFIFD, 1, 1, DT::Long8, SG::Uint64, FIELD_CUSTOM, true, false, "EXIFIFDOffset", SubFieldsKind::Exif),
    fspec!(tags::TIFFTAG_ICCPROFILE, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "ICC Profile"),
    fspec!(tags::TIFFTAG_IMAGELAYER, 2, 2, DT::Long, SG::C0Uint32, FIELD_CUSTOM, true, false, "ImageLayer"),
    fspec_sub!(tags::TIFFTAG_GPSIFD, 1, 1, DT::Long8, SG::Uint64, FIELD_CUSTOM, true, false, "GPSIFDOffset", SubFieldsKind::Gps),
    fspec!(tags::TIFFTAG_FAXRECVPARAMS, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "FaxRecvParams"),
    fspec!(tags::TIFFTAG_FAXSUBADDRESS, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "FaxSubAddress"),
    fspec!(tags::TIFFTAG_FAXRECVTIME, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "FaxRecvTime"),
    fspec!(tags::TIFFTAG_FAXDCS, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "FaxDcs"),
    fspec!(tags::TIFFTAG_STONITS, 1, 1, DT::Double, SG::Double, FIELD_CUSTOM, false, false, "StoNits"),
    fspec!(tags::TIFFTAG_IMAGESOURCEDATA, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "Adobe Photoshop Document Data Block"),
    fspec!(tags::TIFFTAG_INTEROPERABILITYIFD, 1, 1, DT::Ifd8, SG::Ifd8, FIELD_CUSTOM, false, false, "InteroperabilityIFDOffset"),
    fspec!(tags::TIFFTAG_DNGVERSION, 4, 4, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "DNGVersion"),
    fspec!(tags::TIFFTAG_DNGBACKWARDVERSION, 4, 4, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "DNGBackwardVersion"),
    fspec!(tags::TIFFTAG_UNIQUECAMERAMODEL, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "UniqueCameraModel"),
    fspec!(tags::TIFFTAG_LOCALIZEDCAMERAMODEL, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "LocalizedCameraModel"),
    fspec!(tags::TIFFTAG_CFAPLANECOLOR, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "CFAPlaneColor"),
    fspec!(tags::TIFFTAG_CFALAYOUT, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "CFALayout"),
    fspec!(tags::TIFFTAG_LINEARIZATIONTABLE, -1, -1, DT::Short, SG::C16Uint16, FIELD_CUSTOM, true, true, "LinearizationTable"),
    fspec!(tags::TIFFTAG_BLACKLEVELREPEATDIM, 2, 2, DT::Short, SG::C0Uint16, FIELD_CUSTOM, true, false, "BlackLevelRepeatDim"),
    fspec!(tags::TIFFTAG_BLACKLEVEL, -1, -1, DT::Rational, SG::C16Float, FIELD_CUSTOM, true, true, "BlackLevel"),
    fspec!(tags::TIFFTAG_BLACKLEVELDELTAH, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "BlackLevelDeltaH"),
    fspec!(tags::TIFFTAG_BLACKLEVELDELTAV, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "BlackLevelDeltaV"),
    fspec!(tags::TIFFTAG_WHITELEVEL, -1, -1, DT::Long, SG::C16Uint32, FIELD_CUSTOM, true, true, "WhiteLevel"),
    fspec!(tags::TIFFTAG_DEFAULTSCALE, 2, 2, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "DefaultScale"),
    fspec!(tags::TIFFTAG_DEFAULTCROPORIGIN, 2, 2, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "DefaultCropOrigin"),
    fspec!(tags::TIFFTAG_DEFAULTCROPSIZE, 2, 2, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "DefaultCropSize"),
    fspec!(tags::TIFFTAG_COLORMATRIX1, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ColorMatrix1"),
    fspec!(tags::TIFFTAG_COLORMATRIX2, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ColorMatrix2"),
    fspec!(tags::TIFFTAG_CAMERACALIBRATION1, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "CameraCalibration1"),
    fspec!(tags::TIFFTAG_CAMERACALIBRATION2, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "CameraCalibration2"),
    fspec!(tags::TIFFTAG_REDUCTIONMATRIX1, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ReductionMatrix1"),
    fspec!(tags::TIFFTAG_REDUCTIONMATRIX2, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ReductionMatrix2"),
    fspec!(tags::TIFFTAG_ANALOGBALANCE, -1, -1, DT::Rational, SG::C16Float, FIELD_CUSTOM, true, true, "AnalogBalance"),
    fspec!(tags::TIFFTAG_ASSHOTNEUTRAL, -1, -1, DT::Rational, SG::C16Float, FIELD_CUSTOM, true, true, "AsShotNeutral"),
    fspec!(tags::TIFFTAG_ASSHOTWHITEXY, 2, 2, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "AsShotWhiteXY"),
    fspec!(tags::TIFFTAG_BASELINEEXPOSURE, 1, 1, DT::Srational, SG::Float, FIELD_CUSTOM, true, false, "BaselineExposure"),
    fspec!(tags::TIFFTAG_BASELINENOISE, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "BaselineNoise"),
    fspec!(tags::TIFFTAG_BASELINESHARPNESS, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "BaselineSharpness"),
    fspec!(tags::TIFFTAG_BAYERGREENSPLIT, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "BayerGreenSplit"),
    fspec!(tags::TIFFTAG_LINEARRESPONSELIMIT, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "LinearResponseLimit"),
    fspec!(tags::TIFFTAG_CAMERASERIALNUMBER, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "CameraSerialNumber"),
    fspec!(tags::TIFFTAG_LENSINFO, 4, 4, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "LensInfo"),
    fspec!(tags::TIFFTAG_CHROMABLURRADIUS, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "ChromaBlurRadius"),
    fspec!(tags::TIFFTAG_ANTIALIASSTRENGTH, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "AntiAliasStrength"),
    fspec!(tags::TIFFTAG_SHADOWSCALE, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "ShadowScale"),
    fspec!(tags::TIFFTAG_DNGPRIVATEDATA, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "DNGPrivateData"),
    fspec!(tags::TIFFTAG_MAKERNOTESAFETY, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "MakerNoteSafety"),
    fspec!(tags::TIFFTAG_CALIBRATIONILLUMINANT1, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "CalibrationIlluminant1"),
    fspec!(tags::TIFFTAG_CALIBRATIONILLUMINANT2, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "CalibrationIlluminant2"),
    fspec!(tags::TIFFTAG_BESTQUALITYSCALE, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "BestQualityScale"),
    fspec!(tags::TIFFTAG_RAWDATAUNIQUEID, 16, 16, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "RawDataUniqueID"),
    fspec!(tags::TIFFTAG_ORIGINALRAWFILENAME, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "OriginalRawFileName"),
    fspec!(tags::TIFFTAG_ORIGINALRAWFILEDATA, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "OriginalRawFileData"),
    fspec!(tags::TIFFTAG_ACTIVEAREA, 4, 4, DT::Long, SG::C0Uint32, FIELD_CUSTOM, true, false, "ActiveArea"),
    fspec!(tags::TIFFTAG_MASKEDAREAS, -1, -1, DT::Long, SG::C16Uint32, FIELD_CUSTOM, true, true, "MaskedAreas"),
    fspec!(tags::TIFFTAG_ASSHOTICCPROFILE, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "AsShotICCProfile"),
    fspec!(tags::TIFFTAG_ASSHOTPREPROFILEMATRIX, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "AsShotPreProfileMatrix"),
    fspec!(tags::TIFFTAG_CURRENTICCPROFILE, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "CurrentICCProfile"),
    fspec!(tags::TIFFTAG_CURRENTPREPROFILEMATRIX, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "CurrentPreProfileMatrix"),
    fspec!(tags::TIFFTAG_PERSAMPLE, 0, 0, DT::Short, SG::Undefined, FIELD_PSEUDO, true, false, "PerSample"),
];

const GEOTIFF_GDAL_SPECS: &[FieldSpec] = &[
    fspec!(TIFFTAG_GEO_PIXEL_SCALE, -1, -1, DT::Double, SG::C16Double, FIELD_CUSTOM, true, true, "GeoPixelScale"),
    fspec!(tags::TIFFTAG_IRASB_TRANSORMATION_MATRIX, -1, -1, DT::Double, SG::C16Double, FIELD_CUSTOM, true, true, "Intergraph TransformationMatrix"),
    fspec!(tags::TIFFTAG_MODELTIEPOINTTAG, -1, -1, DT::Double, SG::C16Double, FIELD_CUSTOM, true, true, "GeoTiePoints"),
    fspec!(tags::TIFFTAG_MODELTRANSFORMATIONTAG, -1, -1, DT::Double, SG::C16Double, FIELD_CUSTOM, true, true, "GeoTransformationMatrix"),
    fspec!(TIFFTAG_GEO_KEY_DIRECTORY, -1, -1, DT::Short, SG::C16Uint16, FIELD_CUSTOM, true, true, "GeoKeyDirectory"),
    fspec!(TIFFTAG_GEO_DOUBLE_PARAMS, -1, -1, DT::Double, SG::C16Double, FIELD_CUSTOM, true, true, "GeoDoubleParams"),
    fspec!(TIFFTAG_GEO_ASCII_PARAMS, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "GeoASCIIParams"),
    fspec!(tags::TIFFTAG_GDAL_METADATA, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "GDALMetadata"),
    fspec!(tags::TIFFTAG_GDAL_NODATA, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "GDALNoDataValue"),
    fspec!(tags::TIFFTAG_RPCCOEFFICIENT, -1, -1, DT::Double, SG::C16Double, FIELD_CUSTOM, true, true, "RPCCoefficient"),
];

const EXTENDED_DNG_AND_SPEC_SPECS: &[FieldSpec] = &[
    fspec!(TIFFTAG_TRANSFERRANGE, 6, 6, DT::Short, SG::C0Uint16, FIELD_CUSTOM, true, false, "TransferRange"),
    fspec!(tags::TIFFTAG_OPIPROXY, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "OPIProxy"),
    fspec!(tags::TIFFTAG_OPIIMAGEID, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "OPIImageID"),
    fspec!(tags::TIFFTAG_TIFFANNOTATIONDATA, -3, -3, DT::Byte, SG::C32Uint8, FIELD_CUSTOM, true, true, "TIFFAnnotationData"),
    fspec!(tags::TIFFTAG_REFPTS, -1, -1, DT::Double, SG::C16Double, FIELD_CUSTOM, true, true, "RefPts"),
    fspec!(tags::TIFFTAG_REGIONTACKPOINT, 2, 2, DT::Double, SG::C0Double, FIELD_CUSTOM, true, false, "RegionTackPoint"),
    fspec!(tags::TIFFTAG_REGIONWARPCORNERS, 8, 8, DT::Double, SG::C0Double, FIELD_CUSTOM, true, false, "RegionWarpCorners"),
    fspec!(tags::TIFFTAG_REGIONAFFINE, 6, 6, DT::Double, SG::C0Double, FIELD_CUSTOM, true, false, "RegionAffine"),
    fspec!(tags::TIFFTAG_WRITERSERIALNUMBER, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "WriterSerialNumber"),
    fspec!(tags::TIFFTAG_BATTERYLEVEL, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "BatteryLevel"),
    fspec!(tags::TIFFTAG_FRAMECOUNT, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "FrameCount"),
    fspec!(tags::TIFFTAG_JBIGOPTIONS, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "JBIGOptions"),
    fspec!(tags::TIFFTAG_ALIAS_LAYER_METADATA, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "Alias Layer Metadata"),
    fspec!(tags::TIFFTAG_COLORIMETRICREFERENCE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "ColorimetricReference"),
    fspec!(tags::TIFFTAG_TIFF_RSID, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "TIFF_RSID"),
    fspec!(tags::TIFFTAG_GEO_METADATA, -3, -3, DT::Byte, SG::C32Uint8, FIELD_CUSTOM, true, true, "GEO_METADATA"),
    fspec!(tags::TIFFTAG_CAMERACALIBRATIONSIGNATURE, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "CameraCalibrationSignature"),
    fspec!(tags::TIFFTAG_PROFILECALIBRATIONSIGNATURE, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "ProfileCalibrationSignature"),
    fspec!(tags::TIFFTAG_EXTRACAMERAPROFILES, -1, -1, DT::Ifd8, SG::C16Ifd8, FIELD_CUSTOM, true, true, "ExtraCameraProfiles"),
    fspec!(tags::TIFFTAG_ASSHOTPROFILENAME, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "AsShotProfileName"),
    fspec!(tags::TIFFTAG_NOISEREDUCTIONAPPLIED, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "NoiseReductionApplied"),
    fspec!(tags::TIFFTAG_PROFILENAME, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "ProfileName"),
    fspec!(tags::TIFFTAG_PROFILEHUESATMAPDIMS, 3, 3, DT::Long, SG::C0Uint32, FIELD_CUSTOM, true, false, "ProfileHueSatMapDims"),
    fspec!(tags::TIFFTAG_PROFILEHUESATMAPDATA1, -1, -1, DT::Float, SG::C16Float, FIELD_CUSTOM, true, true, "ProfileHueSatMapData1"),
    fspec!(tags::TIFFTAG_PROFILEHUESATMAPDATA2, -1, -1, DT::Float, SG::C16Float, FIELD_CUSTOM, true, true, "ProfileHueSatMapData2"),
    fspec!(tags::TIFFTAG_PROFILETONECURVE, -1, -1, DT::Float, SG::C16Float, FIELD_CUSTOM, true, true, "ProfileToneCurve"),
    fspec!(tags::TIFFTAG_PROFILEEMBEDPOLICY, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ProfileEmbedPolicy"),
    fspec!(tags::TIFFTAG_PROFILECOPYRIGHT, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "ProfileCopyright"),
    fspec!(tags::TIFFTAG_FORWARDMATRIX1, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ForwardMatrix1"),
    fspec!(tags::TIFFTAG_FORWARDMATRIX2, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ForwardMatrix2"),
    fspec!(tags::TIFFTAG_PREVIEWAPPLICATIONNAME, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "PreviewApplicationName"),
    fspec!(tags::TIFFTAG_PREVIEWAPPLICATIONVERSION, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "PreviewApplicationVersion"),
    fspec!(tags::TIFFTAG_PREVIEWSETTINGSNAME, -1, -1, DT::Byte, SG::C16Uint8, FIELD_CUSTOM, true, true, "PreviewSettingsName"),
    fspec!(tags::TIFFTAG_PREVIEWSETTINGSDIGEST, 16, 16, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "PreviewSettingsDigest"),
    fspec!(tags::TIFFTAG_PREVIEWCOLORSPACE, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "PreviewColorSpace"),
    fspec!(tags::TIFFTAG_PREVIEWDATETIME, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "PreviewDateTime"),
    fspec!(tags::TIFFTAG_RAWIMAGEDIGEST, 16, 16, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "RawImageDigest"),
    fspec!(tags::TIFFTAG_ORIGINALRAWFILEDIGEST, 16, 16, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "OriginalRawFileDigest"),
    fspec!(tags::TIFFTAG_SUBTILEBLOCKSIZE, 2, 2, DT::Long, SG::C0Uint32, FIELD_CUSTOM, true, false, "SubTileBlockSize"),
    fspec!(tags::TIFFTAG_ROWINTERLEAVEFACTOR, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "RowInterleaveFactor"),
    fspec!(tags::TIFFTAG_PROFILELOOKTABLEDIMS, 3, 3, DT::Long, SG::C0Uint32, FIELD_CUSTOM, true, false, "ProfileLookTableDims"),
    fspec!(tags::TIFFTAG_PROFILELOOKTABLEDATA, -1, -1, DT::Float, SG::C16Float, FIELD_CUSTOM, true, true, "ProfileLookTableData"),
    fspec!(tags::TIFFTAG_OPCODELIST1, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "OpcodeList1"),
    fspec!(tags::TIFFTAG_OPCODELIST2, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "OpcodeList2"),
    fspec!(tags::TIFFTAG_OPCODELIST3, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "OpcodeList3"),
    fspec!(tags::TIFFTAG_NOISEPROFILE, -1, -1, DT::Double, SG::C16Double, FIELD_CUSTOM, true, true, "NoiseProfile"),
    fspec!(tags::TIFFTAG_ORIGINALDEFAULTFINALSIZE, 2, 2, DT::Long, SG::C0Uint32, FIELD_CUSTOM, true, false, "OriginalDefaultFinalSize"),
    fspec!(tags::TIFFTAG_ORIGINALBESTQUALITYFINALSIZE, 2, 2, DT::Long, SG::C0Uint32, FIELD_CUSTOM, true, false, "OriginalBestQualityFinalSize"),
    fspec!(tags::TIFFTAG_ORIGINALDEFAULTCROPSIZE, 2, 2, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "OriginalDefaultCropSize"),
    fspec!(tags::TIFFTAG_PROFILEHUESATMAPENCODING, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ProfileHueSatMapEncoding"),
    fspec!(tags::TIFFTAG_PROFILELOOKTABLEENCODING, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ProfileLookTableEncoding"),
    fspec!(tags::TIFFTAG_BASELINEEXPOSUREOFFSET, 1, 1, DT::Srational, SG::Float, FIELD_CUSTOM, true, false, "BaselineExposureOffset"),
    fspec!(tags::TIFFTAG_DEFAULTBLACKRENDER, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "DefaultBlackRender"),
    fspec!(tags::TIFFTAG_NEWRAWIMAGEDIGEST, 16, 16, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "NewRawImageDigest"),
    fspec!(tags::TIFFTAG_RAWTOPREVIEWGAIN, 1, 1, DT::Double, SG::Double, FIELD_CUSTOM, true, false, "RawToPreviewGain"),
    fspec!(tags::TIFFTAG_DEFAULTUSERCROP, 4, 4, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "DefaultUserCrop"),
    fspec!(tags::TIFFTAG_DEPTHFORMAT, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "DepthFormat"),
    fspec!(tags::TIFFTAG_DEPTHNEAR, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "DepthNear"),
    fspec!(tags::TIFFTAG_DEPTHFAR, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "DepthFar"),
    fspec!(tags::TIFFTAG_DEPTHUNITS, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "DepthUnits"),
    fspec!(tags::TIFFTAG_DEPTHMEASURETYPE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "DepthMeasureType"),
    fspec!(tags::TIFFTAG_ENHANCEPARAMS, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "EnhanceParams"),
    fspec!(tags::TIFFTAG_PROFILEGAINTABLEMAP, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "ProfileGainTableMap"),
    fspec!(tags::TIFFTAG_SEMANTICNAME, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "SemanticName"),
    fspec!(tags::TIFFTAG_SEMANTICINSTANCEID, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "SemanticInstanceID"),
    fspec!(tags::TIFFTAG_CALIBRATIONILLUMINANT3, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "CalibrationIlluminant3"),
    fspec!(tags::TIFFTAG_CAMERACALIBRATION3, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "CameraCalibration3"),
    fspec!(tags::TIFFTAG_COLORMATRIX3, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ColorMatrix3"),
    fspec!(tags::TIFFTAG_FORWARDMATRIX3, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ForwardMatrix3"),
    fspec!(tags::TIFFTAG_ILLUMINANTDATA1, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "IlluminantData1"),
    fspec!(tags::TIFFTAG_ILLUMINANTDATA2, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "IlluminantData2"),
    fspec!(tags::TIFFTAG_MASKSUBAREA, 4, 4, DT::Long, SG::C0Uint32, FIELD_CUSTOM, true, false, "MaskSubArea"),
    fspec!(tags::TIFFTAG_PROFILEHUESATMAPDATA3, -1, -1, DT::Float, SG::C16Float, FIELD_CUSTOM, true, true, "ProfileHueSatMapData3"),
    fspec!(tags::TIFFTAG_REDUCTIONMATRIX3, -1, -1, DT::Srational, SG::C16Float, FIELD_CUSTOM, true, true, "ReductionMatrix3"),
    fspec!(tags::TIFFTAG_RGBTABLES, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "RGBTables"),
    fspec!(tags::TIFFTAG_ILLUMINANTDATA3, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CUSTOM, true, true, "IlluminantData3"),
];

const CODEC_AND_PSEUDO_SPECS: &[FieldSpec] = &[
    fspec!(tags::TIFFTAG_GROUP3OPTIONS, 1, 1, DT::Long, SG::Uint32, 73, false, false, "Group3Options"),
    fspec!(tags::TIFFTAG_GROUP4OPTIONS, 1, 1, DT::Long, SG::Uint32, 73, false, false, "Group4Options"),
    fspec!(tags::TIFFTAG_PREDICTOR, 1, 1, DT::Short, SG::Uint16, FIELD_CODEC, false, false, "Predictor"),
    fspec!(tags::TIFFTAG_BADFAXLINES, 1, 1, DT::Long, SG::Uint32, FIELD_CODEC, true, false, "BadFaxLines"),
    fspec!(tags::TIFFTAG_CLEANFAXDATA, 1, 1, DT::Short, SG::Uint16, 67, true, false, "CleanFaxData"),
    fspec!(tags::TIFFTAG_CONSECUTIVEBADFAXLINES, 1, 1, DT::Long, SG::Uint32, 68, true, false, "ConsecutiveBadFaxLines"),
    fspec!(tags::TIFFTAG_JPEGTABLES, -3, -3, DT::Undefined, SG::C32Uint8, FIELD_CODEC, false, true, "JPEGTables"),
    fspec!(tags::TIFFTAG_JPEGPROC, 1, 1, DT::Short, SG::Uint16, 71, false, false, "JpegProc"),
    fspec!(tags::TIFFTAG_JPEGIFOFFSET, 1, 1, DT::Long8, SG::Uint64, FIELD_CODEC, true, false, "JpegInterchangeFormat"),
    fspec!(tags::TIFFTAG_JPEGIFBYTECOUNT, 1, 1, DT::Long8, SG::Uint64, 67, true, false, "JpegInterchangeFormatLength"),
    fspec!(tags::TIFFTAG_JPEGRESTARTINTERVAL, 1, 1, DT::Short, SG::Uint16, 72, false, false, "JpegRestartInterval"),
    fspec!(tags::TIFFTAG_JPEGLOSSLESSPREDICTORS, -1, -1, DT::Short, SG::C16Uint16, 68, false, true, "JpegLosslessPredictors"),
    fspec!(tags::TIFFTAG_JPEGPOINTTRANSFORM, -1, -1, DT::Short, SG::C16Uint16, 69, false, true, "JpegPointTransform"),
    fspec!(tags::TIFFTAG_JPEGQTABLES, -3, -3, DT::Long8, SG::C32Uint64, 68, false, true, "JpegQTables"),
    fspec!(tags::TIFFTAG_JPEGDCTABLES, -3, -3, DT::Long8, SG::C32Uint64, 69, false, true, "JpegDcTables"),
    fspec!(tags::TIFFTAG_JPEGACTABLES, -3, -3, DT::Long8, SG::C32Uint64, 70, false, true, "JpegAcTables"),
    fspec!(tags::TIFFTAG_LERC_PARAMETERS, -3, -3, DT::Long, SG::C32Uint32, FIELD_CUSTOM, false, true, "LercParameters"),
    fspec!(tags::TIFFTAG_FAXMODE, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, false, false, "FaxMode"),
    fspec!(tags::TIFFTAG_JPEGQUALITY, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, true, false, "JpegQuality"),
    fspec!(tags::TIFFTAG_JPEGCOLORMODE, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, false, false, "JpegColorMode"),
    fspec!(tags::TIFFTAG_JPEGTABLESMODE, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, false, false, "JpegTablesMode"),
    fspec!(tags::TIFFTAG_FAXFILLFUNC, 0, 0, DT::Notype, SG::Other, FIELD_PSEUDO, false, false, "FaxFillFunc"),
    fspec!(tags::TIFFTAG_PIXARLOGDATAFMT, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, false, false, "PixarLogDataFmt"),
    fspec!(tags::TIFFTAG_ZIPQUALITY, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, true, false, "ZipQuality"),
    fspec!(tags::TIFFTAG_PIXARLOGQUALITY, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, false, false, "PixarLogQuality"),
    fspec!(tags::TIFFTAG_SGILOGDATAFMT, 0, 0, DT::Short, SG::Int, FIELD_PSEUDO, true, false, "SGILogDataFmt"),
    fspec!(tags::TIFFTAG_SGILOGENCODE, 0, 0, DT::Short, SG::Int, FIELD_PSEUDO, true, false, "SGILogEncode"),
    fspec!(tags::TIFFTAG_LZMAPRESET, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, true, false, "LZMA2 Compression Preset"),
    fspec!(tags::TIFFTAG_ZSTD_LEVEL, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, true, false, "ZSTD compression_level"),
    fspec!(tags::TIFFTAG_LERC_VERSION, 0, 0, DT::Notype, SG::Uint32, FIELD_PSEUDO, false, false, "LercVersion"),
    fspec!(tags::TIFFTAG_LERC_ADD_COMPRESSION, 0, 0, DT::Notype, SG::Uint32, FIELD_PSEUDO, false, false, "LercAdditionalCompression"),
    fspec!(tags::TIFFTAG_LERC_MAXZERROR, 0, 0, DT::Notype, SG::Double, FIELD_PSEUDO, true, false, "LercMaximumError"),
    fspec!(tags::TIFFTAG_WEBP_LEVEL, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, true, false, "WEBP quality"),
    fspec!(tags::TIFFTAG_WEBP_LOSSLESS, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, true, false, "WEBP lossless/lossy"),
    fspec!(tags::TIFFTAG_DEFLATE_SUBCODEC, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, true, false, "DeflateSubCodec"),
    fspec!(tags::TIFFTAG_WEBP_LOSSLESS_EXACT, 0, 0, DT::Notype, SG::Int, FIELD_PSEUDO, true, false, "WEBP exact lossless"),
];

const EXIF_SPECS: &[FieldSpec] = &[
    fspec!(tags::EXIFTAG_EXPOSURETIME, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "ExposureTime"),
    fspec!(tags::EXIFTAG_FNUMBER, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "FNumber"),
    fspec!(tags::EXIFTAG_EXPOSUREPROGRAM, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "ExposureProgram"),
    fspec!(tags::EXIFTAG_SPECTRALSENSITIVITY, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "SpectralSensitivity"),
    fspec!(tags::EXIFTAG_ISOSPEEDRATINGS, -1, -1, DT::Short, SG::C16Uint16, FIELD_CUSTOM, true, true, "ISOSpeedRatings"),
    fspec!(tags::EXIFTAG_OECF, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "OptoelectricConversionFactor"),
    fspec!(tags::EXIFTAG_SENSITIVITYTYPE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "SensitivityType"),
    fspec!(tags::EXIFTAG_STANDARDOUTPUTSENSITIVITY, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "StandardOutputSensitivity"),
    fspec!(tags::EXIFTAG_RECOMMENDEDEXPOSUREINDEX, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "RecommendedExposureIndex"),
    fspec!(tags::EXIFTAG_ISOSPEED, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ISOSpeed"),
    fspec!(tags::EXIFTAG_ISOSPEEDLATITUDEYYY, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ISOSpeedLatitudeyyy"),
    fspec!(tags::EXIFTAG_ISOSPEEDLATITUDEZZZ, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "ISOSpeedLatitudezzz"),
    fspec!(tags::EXIFTAG_EXIFVERSION, 4, 4, DT::Undefined, SG::C0Uint8, FIELD_CUSTOM, true, false, "ExifVersion"),
    fspec!(tags::EXIFTAG_DATETIMEORIGINAL, 20, 20, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DateTimeOriginal"),
    fspec!(tags::EXIFTAG_DATETIMEDIGITIZED, 20, 20, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DateTimeDigitized"),
    fspec!(tags::EXIFTAG_OFFSETTIME, 7, 7, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "OffsetTime"),
    fspec!(tags::EXIFTAG_OFFSETTIMEORIGINAL, 7, 7, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "OffsetTimeOriginal"),
    fspec!(tags::EXIFTAG_OFFSETTIMEDIGITIZED, 7, 7, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "OffsetTimeDigitized"),
    fspec!(tags::EXIFTAG_COMPONENTSCONFIGURATION, 4, 4, DT::Undefined, SG::C0Uint8, FIELD_CUSTOM, true, false, "ComponentsConfiguration"),
    fspec!(tags::EXIFTAG_COMPRESSEDBITSPERPIXEL, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "CompressedBitsPerPixel"),
    fspec!(tags::EXIFTAG_SHUTTERSPEEDVALUE, 1, 1, DT::Srational, SG::Float, FIELD_CUSTOM, true, false, "ShutterSpeedValue"),
    fspec!(tags::EXIFTAG_APERTUREVALUE, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "ApertureValue"),
    fspec!(tags::EXIFTAG_BRIGHTNESSVALUE, 1, 1, DT::Srational, SG::Float, FIELD_CUSTOM, true, false, "BrightnessValue"),
    fspec!(tags::EXIFTAG_EXPOSUREBIASVALUE, 1, 1, DT::Srational, SG::Float, FIELD_CUSTOM, true, false, "ExposureBiasValue"),
    fspec!(tags::EXIFTAG_MAXAPERTUREVALUE, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "MaxApertureValue"),
    fspec!(tags::EXIFTAG_SUBJECTDISTANCE, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "SubjectDistance"),
    fspec!(tags::EXIFTAG_METERINGMODE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "MeteringMode"),
    fspec!(tags::EXIFTAG_LIGHTSOURCE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "LightSource"),
    fspec!(tags::EXIFTAG_FLASH, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "Flash"),
    fspec!(tags::EXIFTAG_FOCALLENGTH, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "FocalLength"),
    fspec!(tags::EXIFTAG_SUBJECTAREA, -1, -1, DT::Short, SG::C16Uint16, FIELD_CUSTOM, true, true, "SubjectArea"),
    fspec!(tags::EXIFTAG_MAKERNOTE, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "MakerNote"),
    fspec!(tags::EXIFTAG_USERCOMMENT, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "UserComment"),
    fspec!(tags::EXIFTAG_SUBSECTIME, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "SubSecTime"),
    fspec!(tags::EXIFTAG_SUBSECTIMEORIGINAL, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "SubSecTimeOriginal"),
    fspec!(tags::EXIFTAG_SUBSECTIMEDIGITIZED, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "SubSecTimeDigitized"),
    fspec!(tags::EXIFTAG_TEMPERATURE, 1, 1, DT::Srational, SG::Float, FIELD_CUSTOM, true, false, "Temperature"),
    fspec!(tags::EXIFTAG_HUMIDITY, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "Humidity"),
    fspec!(tags::EXIFTAG_PRESSURE, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "Pressure"),
    fspec!(tags::EXIFTAG_WATERDEPTH, 1, 1, DT::Srational, SG::Float, FIELD_CUSTOM, true, false, "WaterDepth"),
    fspec!(tags::EXIFTAG_ACCELERATION, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "Acceleration"),
    fspec!(tags::EXIFTAG_CAMERAELEVATIONANGLE, 1, 1, DT::Srational, SG::Float, FIELD_CUSTOM, true, false, "CameraElevationAngle"),
    fspec!(tags::EXIFTAG_FLASHPIXVERSION, 4, 4, DT::Undefined, SG::C0Uint8, FIELD_CUSTOM, true, false, "FlashpixVersion"),
    fspec!(tags::EXIFTAG_COLORSPACE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "ColorSpace"),
    fspec!(tags::EXIFTAG_PIXELXDIMENSION, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "PixelXDimension"),
    fspec!(tags::EXIFTAG_PIXELYDIMENSION, 1, 1, DT::Long, SG::Uint32, FIELD_CUSTOM, true, false, "PixelYDimension"),
    fspec!(tags::EXIFTAG_RELATEDSOUNDFILE, 13, 13, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "RelatedSoundFile"),
    fspec!(tags::EXIFTAG_FLASHENERGY, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "FlashEnergy"),
    fspec!(tags::EXIFTAG_SPATIALFREQUENCYRESPONSE, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "SpatialFrequencyResponse"),
    fspec!(tags::EXIFTAG_FOCALPLANEXRESOLUTION, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "FocalPlaneXResolution"),
    fspec!(tags::EXIFTAG_FOCALPLANEYRESOLUTION, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "FocalPlaneYResolution"),
    fspec!(tags::EXIFTAG_FOCALPLANERESOLUTIONUNIT, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "FocalPlaneResolutionUnit"),
    fspec!(tags::EXIFTAG_SUBJECTLOCATION, 2, 2, DT::Short, SG::C0Uint16, FIELD_CUSTOM, true, false, "SubjectLocation"),
    fspec!(tags::EXIFTAG_EXPOSUREINDEX, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "ExposureIndex"),
    fspec!(tags::EXIFTAG_SENSINGMETHOD, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "SensingMethod"),
    fspec!(tags::EXIFTAG_FILESOURCE, 1, 1, DT::Undefined, SG::Uint8, FIELD_CUSTOM, true, false, "FileSource"),
    fspec!(tags::EXIFTAG_SCENETYPE, 1, 1, DT::Undefined, SG::Uint8, FIELD_CUSTOM, true, false, "SceneType"),
    fspec!(tags::EXIFTAG_CFAPATTERN, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "CFAPattern"),
    fspec!(tags::EXIFTAG_CUSTOMRENDERED, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "CustomRendered"),
    fspec!(tags::EXIFTAG_EXPOSUREMODE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "ExposureMode"),
    fspec!(tags::EXIFTAG_WHITEBALANCE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "WhiteBalance"),
    fspec!(tags::EXIFTAG_DIGITALZOOMRATIO, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "DigitalZoomRatio"),
    fspec!(tags::EXIFTAG_FOCALLENGTHIN35MMFILM, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "FocalLengthIn35mmFilm"),
    fspec!(tags::EXIFTAG_SCENECAPTURETYPE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "SceneCaptureType"),
    fspec!(tags::EXIFTAG_GAINCONTROL, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "GainControl"),
    fspec!(tags::EXIFTAG_CONTRAST, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "Contrast"),
    fspec!(tags::EXIFTAG_SATURATION, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "Saturation"),
    fspec!(tags::EXIFTAG_SHARPNESS, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "Sharpness"),
    fspec!(tags::EXIFTAG_DEVICESETTINGDESCRIPTION, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "DeviceSettingDescription"),
    fspec!(tags::EXIFTAG_SUBJECTDISTANCERANGE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "SubjectDistanceRange"),
    fspec!(tags::EXIFTAG_IMAGEUNIQUEID, 33, 33, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "ImageUniqueID"),
    fspec!(tags::EXIFTAG_CAMERAOWNERNAME, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "CameraOwnerName"),
    fspec!(tags::EXIFTAG_BODYSERIALNUMBER, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "BodySerialNumber"),
    fspec!(tags::EXIFTAG_LENSSPECIFICATION, 4, 4, DT::Rational, SG::C0Float, FIELD_CUSTOM, true, false, "LensSpecification"),
    fspec!(tags::EXIFTAG_LENSMAKE, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "LensMake"),
    fspec!(tags::EXIFTAG_LENSMODEL, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "LensModel"),
    fspec!(tags::EXIFTAG_LENSSERIALNUMBER, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "LensSerialNumber"),
    fspec!(tags::EXIFTAG_GAMMA, 1, 1, DT::Rational, SG::Float, FIELD_CUSTOM, true, false, "Gamma"),
    fspec!(tags::EXIFTAG_COMPOSITEIMAGE, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "CompositeImage"),
    fspec!(tags::EXIFTAG_SOURCEIMAGENUMBEROFCOMPOSITEIMAGE, 2, 2, DT::Short, SG::C0Uint16, FIELD_CUSTOM, true, false, "SourceImageNumberOfCompositeImage"),
    fspec!(tags::EXIFTAG_SOURCEEXPOSURETIMESOFCOMPOSITEIMAGE, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "SourceExposureTimesOfCompositeImage"),
];

const GPS_SPECS: &[FieldSpec] = &[
    fspec!(tags::GPSTAG_VERSIONID, 4, 4, DT::Byte, SG::C0Uint8, FIELD_CUSTOM, true, false, "VersionID"),
    fspec!(tags::GPSTAG_LATITUDEREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "LatitudeRef"),
    fspec!(tags::GPSTAG_LATITUDE, 3, 3, DT::Rational, SG::C0Double, FIELD_CUSTOM, true, false, "Latitude"),
    fspec!(tags::GPSTAG_LONGITUDEREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "LongitudeRef"),
    fspec!(tags::GPSTAG_LONGITUDE, 3, 3, DT::Rational, SG::C0Double, FIELD_CUSTOM, true, false, "Longitude"),
    fspec!(tags::GPSTAG_ALTITUDEREF, 1, 1, DT::Byte, SG::Uint8, FIELD_CUSTOM, true, false, "AltitudeRef"),
    fspec!(tags::GPSTAG_ALTITUDE, 1, 1, DT::Rational, SG::Double, FIELD_CUSTOM, true, false, "Altitude"),
    fspec!(tags::GPSTAG_TIMESTAMP, 3, 3, DT::Rational, SG::C0Double, FIELD_CUSTOM, true, false, "TimeStamp"),
    fspec!(tags::GPSTAG_SATELLITES, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "Satellites"),
    fspec!(tags::GPSTAG_STATUS, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "Status"),
    fspec!(tags::GPSTAG_MEASUREMODE, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "MeasureMode"),
    fspec!(tags::GPSTAG_DOP, 1, 1, DT::Rational, SG::Double, FIELD_CUSTOM, true, false, "DOP"),
    fspec!(tags::GPSTAG_SPEEDREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "SpeedRef"),
    fspec!(tags::GPSTAG_SPEED, 1, 1, DT::Rational, SG::Double, FIELD_CUSTOM, true, false, "Speed"),
    fspec!(tags::GPSTAG_TRACKREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "TrackRef"),
    fspec!(tags::GPSTAG_TRACK, 1, 1, DT::Rational, SG::Double, FIELD_CUSTOM, true, false, "Track"),
    fspec!(tags::GPSTAG_IMGDIRECTIONREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "ImgDirectionRef"),
    fspec!(tags::GPSTAG_IMGDIRECTION, 1, 1, DT::Rational, SG::Double, FIELD_CUSTOM, true, false, "ImgDirection"),
    fspec!(tags::GPSTAG_MAPDATUM, -1, -1, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "MapDatum"),
    fspec!(tags::GPSTAG_DESTLATITUDEREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DestLatitudeRef"),
    fspec!(tags::GPSTAG_DESTLATITUDE, 3, 3, DT::Rational, SG::C0Double, FIELD_CUSTOM, true, false, "DestLatitude"),
    fspec!(tags::GPSTAG_DESTLONGITUDEREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DestLongitudeRef"),
    fspec!(tags::GPSTAG_DESTLONGITUDE, 3, 3, DT::Rational, SG::C0Double, FIELD_CUSTOM, true, false, "DestLongitude"),
    fspec!(tags::GPSTAG_DESTBEARINGREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DestBearingRef"),
    fspec!(tags::GPSTAG_DESTBEARING, 1, 1, DT::Rational, SG::Double, FIELD_CUSTOM, true, false, "DestBearing"),
    fspec!(tags::GPSTAG_DESTDISTANCEREF, 2, 2, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DestDistanceRef"),
    fspec!(tags::GPSTAG_DESTDISTANCE, 1, 1, DT::Rational, SG::Double, FIELD_CUSTOM, true, false, "DestDistance"),
    fspec!(tags::GPSTAG_PROCESSINGMETHOD, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "ProcessingMethod"),
    fspec!(tags::GPSTAG_AREAINFORMATION, -1, -1, DT::Undefined, SG::C16Uint8, FIELD_CUSTOM, true, true, "AreaInformation"),
    fspec!(tags::GPSTAG_DATESTAMP, 11, 11, DT::Ascii, SG::Ascii, FIELD_CUSTOM, true, false, "DateStamp"),
    fspec!(tags::GPSTAG_DIFFERENTIAL, 1, 1, DT::Short, SG::Uint16, FIELD_CUSTOM, true, false, "Differential"),
    fspec!(tags::GPSTAG_GPSHPOSITIONINGERROR, 1, 1, DT::Rational, SG::Double, FIELD_CUSTOM, true, false, "HorizontalPositioningError"),
];

fn cached_core_tiff_arc() -> &'static Arc<Vec<FieldDescriptor>> {
    static CACHE: OnceLock<Arc<Vec<FieldDescriptor>>> = OnceLock::new();
    CACHE.get_or_init(|| build_sorted_unique(&[CORE_TIFF_SPECS]))
}

fn cached_exif_arc() -> &'static Arc<Vec<FieldDescriptor>> {
    static CACHE: OnceLock<Arc<Vec<FieldDescriptor>>> = OnceLock::new();
    CACHE.get_or_init(|| build_sorted_unique(&[EXIF_SPECS]))
}

fn cached_gps_arc() -> &'static Arc<Vec<FieldDescriptor>> {
    static CACHE: OnceLock<Arc<Vec<FieldDescriptor>>> = OnceLock::new();
    CACHE.get_or_init(|| build_sorted_unique(&[GPS_SPECS]))
}

fn cached_geotiff_gdal_arc() -> &'static Arc<Vec<FieldDescriptor>> {
    static CACHE: OnceLock<Arc<Vec<FieldDescriptor>>> = OnceLock::new();
    CACHE.get_or_init(|| build_sorted_unique(&[GEOTIFF_GDAL_SPECS]))
}

fn cached_with_extensions_arc() -> &'static Arc<Vec<FieldDescriptor>> {
    static CACHE: OnceLock<Arc<Vec<FieldDescriptor>>> = OnceLock::new();
    CACHE.get_or_init(|| {
        build_sorted_unique(&[
            CORE_TIFF_SPECS,
            GEOTIFF_GDAL_SPECS,
            EXTENDED_DNG_AND_SPEC_SPECS,
            CODEC_AND_PSEUDO_SPECS,
        ])
    })
}

fn codec_descriptors_by_tags(tags_list: &[u32]) -> Vec<FieldDescriptor> {
    let mut out = Vec::with_capacity(tags_list.len());
    for &t in tags_list {
        if let Some(spec) = CODEC_AND_PSEUDO_SPECS.iter().find(|s| s.tag == t) {
            out.push(spec_to_descriptor(spec));
        }
    }
    out.sort_by_key(|d| d.tag);
    out
}

/// Returns `true` when `tag` belongs to the built-in LibTIFF core baseline field table (`CORE_TIFF_SPECS`).
pub fn is_known_core_tag(tag: u32) -> bool {
    CORE_TIFF_SPECS.iter().any(|spec| spec.tag == tag)
}

/// Returns `true` when `tag` belongs to the built-in compression codec or pseudo tag table
/// (`CODEC_AND_PSEUDO_SPECS`).
pub fn is_known_codec_or_pseudo_tag(tag: u32) -> bool {
    CODEC_AND_PSEUDO_SPECS.iter().any(|spec| spec.tag == tag)
}

/// Returns `true` when `tag` is an on-disk (`< 65536`) compression codec tag in
/// `CODEC_AND_PSEUDO_SPECS`.
pub fn is_known_disk_codec_tag(tag: u32) -> bool {
    tag < 65_536 && is_known_codec_or_pseudo_tag(tag)
}

/// Returns the 153 built-in LibTIFF 4.7.2 `tiffFields` descriptors.
pub fn core_tiff_fields() -> Vec<FieldDescriptor> {
    cached_core_tiff_arc().as_ref().clone()
}

/// Returns the 81 EXIF private directory field descriptors (`_TIFFGetExifFields`).
pub fn exif_fields() -> Vec<FieldDescriptor> {
    cached_exif_arc().as_ref().clone()
}

/// Returns the 32 GPS private directory field descriptors (`_TIFFGetGpsFields`).
pub fn gps_fields() -> Vec<FieldDescriptor> {
    cached_gps_arc().as_ref().clone()
}

/// Returns GeoTIFF (`33550..34737`) and GDAL (`42112`, `42113`, `50844`) descriptors as a
/// cached static slice.
pub fn geotiff_and_gdal_fields() -> &'static [FieldDescriptor] {
    cached_geotiff_gdal_arc().as_slice()
}

/// Returns GeoTIFF (`33550..34737`) and GDAL (`42112`, `42113`, `50844`) descriptors.
pub fn geotiff_gdal_fields() -> Vec<FieldDescriptor> {
    geotiff_and_gdal_fields().to_vec()
}

/// Returns codec-specific field descriptors (tags + pseudo-tags) registered when compression
/// `scheme` is activated, matching LibTIFF 4.7.2 `TIFFInit*` codec tables.
pub fn codec_fields_for_scheme(scheme: u16) -> &'static [FieldDescriptor] {
    static CCITT_RLE: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static CCITT_FAX3: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static CCITT_FAX4: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static LZW: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static OJPEG: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static JPEG: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static DEFLATE: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static PIXARLOG: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static SGILOG: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static LERC: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static LZMA: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static ZSTD: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();
    static WEBP: OnceLock<Vec<FieldDescriptor>> = OnceLock::new();

    match scheme {
        COMPRESSION_CCITTRLE | COMPRESSION_CCITTRLEW => CCITT_RLE
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_BADFAXLINES,
                    tags::TIFFTAG_CLEANFAXDATA,
                    tags::TIFFTAG_CONSECUTIVEBADFAXLINES,
                    tags::TIFFTAG_FAXMODE,
                    tags::TIFFTAG_FAXFILLFUNC,
                ])
            })
            .as_slice(),
        COMPRESSION_CCITTFAX3 => CCITT_FAX3
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_GROUP3OPTIONS,
                    tags::TIFFTAG_BADFAXLINES,
                    tags::TIFFTAG_CLEANFAXDATA,
                    tags::TIFFTAG_CONSECUTIVEBADFAXLINES,
                    tags::TIFFTAG_FAXMODE,
                    tags::TIFFTAG_FAXFILLFUNC,
                ])
            })
            .as_slice(),
        COMPRESSION_CCITTFAX4 => CCITT_FAX4
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_GROUP4OPTIONS,
                    tags::TIFFTAG_BADFAXLINES,
                    tags::TIFFTAG_CLEANFAXDATA,
                    tags::TIFFTAG_CONSECUTIVEBADFAXLINES,
                    tags::TIFFTAG_FAXMODE,
                    tags::TIFFTAG_FAXFILLFUNC,
                ])
            })
            .as_slice(),
        COMPRESSION_LZW => LZW
            .get_or_init(|| codec_descriptors_by_tags(&[tags::TIFFTAG_PREDICTOR]))
            .as_slice(),
        COMPRESSION_OJPEG => OJPEG
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_JPEGPROC,
                    tags::TIFFTAG_JPEGIFOFFSET,
                    tags::TIFFTAG_JPEGIFBYTECOUNT,
                    tags::TIFFTAG_JPEGRESTARTINTERVAL,
                    tags::TIFFTAG_JPEGQTABLES,
                    tags::TIFFTAG_JPEGDCTABLES,
                    tags::TIFFTAG_JPEGACTABLES,
                ])
            })
            .as_slice(),
        COMPRESSION_JPEG => JPEG
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_JPEGTABLES,
                    tags::TIFFTAG_JPEGQUALITY,
                    tags::TIFFTAG_JPEGCOLORMODE,
                    tags::TIFFTAG_JPEGTABLESMODE,
                ])
            })
            .as_slice(),
        COMPRESSION_ADOBE_DEFLATE | COMPRESSION_DEFLATE => DEFLATE
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_PREDICTOR,
                    tags::TIFFTAG_ZIPQUALITY,
                    tags::TIFFTAG_DEFLATE_SUBCODEC,
                ])
            })
            .as_slice(),
        COMPRESSION_PIXARLOG => PIXARLOG
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_PREDICTOR,
                    tags::TIFFTAG_PIXARLOGDATAFMT,
                    tags::TIFFTAG_PIXARLOGQUALITY,
                ])
            })
            .as_slice(),
        COMPRESSION_SGILOG | COMPRESSION_SGILOG24 => SGILOG
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_SGILOGDATAFMT,
                    tags::TIFFTAG_SGILOGENCODE,
                ])
            })
            .as_slice(),
        COMPRESSION_LERC => LERC
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_LERC_PARAMETERS,
                    tags::TIFFTAG_ZIPQUALITY,
                    tags::TIFFTAG_ZSTD_LEVEL,
                    tags::TIFFTAG_LERC_VERSION,
                    tags::TIFFTAG_LERC_ADD_COMPRESSION,
                    tags::TIFFTAG_LERC_MAXZERROR,
                ])
            })
            .as_slice(),
        COMPRESSION_LZMA => LZMA
            .get_or_init(|| {
                codec_descriptors_by_tags(&[tags::TIFFTAG_PREDICTOR, tags::TIFFTAG_LZMAPRESET])
            })
            .as_slice(),
        COMPRESSION_ZSTD => ZSTD
            .get_or_init(|| {
                codec_descriptors_by_tags(&[tags::TIFFTAG_PREDICTOR, tags::TIFFTAG_ZSTD_LEVEL])
            })
            .as_slice(),
        COMPRESSION_WEBP => WEBP
            .get_or_init(|| {
                codec_descriptors_by_tags(&[
                    tags::TIFFTAG_WEBP_LEVEL,
                    tags::TIFFTAG_WEBP_LOSSLESS,
                    tags::TIFFTAG_WEBP_LOSSLESS_EXACT,
                ])
            })
            .as_slice(),
        _ => &[],
    }
}

/// Returns the complete extended descriptor table (core TIFF + GeoTIFF/GDAL + extended DNG +
/// codec/pseudo tags), sorted by `tag`.
pub fn standard_fields() -> Vec<FieldDescriptor> {
    cached_with_extensions_arc().as_ref().clone()
}

const COMPRESSION_NAMES: &[(u16, &str)] = &[
    (COMPRESSION_NONE, "None"),
    (COMPRESSION_CCITTRLE, "CCITT RLE"),
    (COMPRESSION_CCITTFAX3, "CCITT Group 3"),
    (COMPRESSION_CCITTFAX4, "CCITT Group 4"),
    (COMPRESSION_LZW, "LZW"),
    (COMPRESSION_OJPEG, "Old-style JPEG"),
    (COMPRESSION_JPEG, "JPEG"),
    (COMPRESSION_ADOBE_DEFLATE, "Adobe Deflate"),
    (COMPRESSION_NEXT, "NeXT 2-bit RLE"),
    (COMPRESSION_CCITTRLEW, "CCITT RLEW"),
    (COMPRESSION_PACKBITS, "PackBits"),
    (COMPRESSION_THUNDERSCAN, "ThunderScan"),
    (COMPRESSION_PIXARLOG, "PixarLog"),
    (COMPRESSION_DEFLATE, "Deflate"),
    (COMPRESSION_JBIG, "JBIG"),
    (COMPRESSION_SGILOG, "SGILog"),
    (COMPRESSION_SGILOG24, "SGILog24"),
    (COMPRESSION_LERC, "LERC"),
    (COMPRESSION_LZMA, "LZMA"),
    (COMPRESSION_ZSTD, "ZSTD"),
    (COMPRESSION_WEBP, "WEBP"),
];

const PHOTOMETRIC_NAMES: &[(u16, &str)] = &[
    (PHOTOMETRIC_MINISWHITE, "min-is-white"),
    (PHOTOMETRIC_MINISBLACK, "min-is-black"),
    (PHOTOMETRIC_RGB, "RGB color"),
    (PHOTOMETRIC_PALETTE, "palette color (RGB from colormap)"),
    (PHOTOMETRIC_MASK, "transparency mask"),
    (PHOTOMETRIC_SEPARATED, "separated"),
    (PHOTOMETRIC_YCBCR, "YCbCr"),
    (PHOTOMETRIC_CIELAB, "CIE L*a*b*"),
    (PHOTOMETRIC_ICCLAB, "ICC L*a*b*"),
    (PHOTOMETRIC_ITULAB, "ITU L*a*b*"),
    (PHOTOMETRIC_CFA, "CFA"),
    (PHOTOMETRIC_LOGL, "CIE Log2(L)"),
    (PHOTOMETRIC_LOGLUV, "CIE Log2(L) (u',v')"),
];

const ORIENTATION_NAMES: &[(u16, &str)] = &[
    (ORIENTATION_TOPLEFT, "row 0 top, col 0 lhs"),
    (ORIENTATION_TOPRIGHT, "row 0 top, col 0 rhs"),
    (ORIENTATION_BOTRIGHT, "row 0 bottom, col 0 rhs"),
    (ORIENTATION_BOTLEFT, "row 0 bottom, col 0 lhs"),
    (ORIENTATION_LEFTTOP, "row 0 lhs, col 0 top"),
    (ORIENTATION_RIGHTTOP, "row 0 rhs, col 0 top"),
    (ORIENTATION_RIGHTBOT, "row 0 rhs, col 0 bottom"),
    (ORIENTATION_LEFTBOT, "row 0 lhs, col 0 bottom"),
];

const SAMPLE_FORMAT_NAMES: &[(u16, &str)] = &[
    (SAMPLEFORMAT_UINT, "unsigned integer"),
    (SAMPLEFORMAT_INT, "signed integer"),
    (SAMPLEFORMAT_IEEEFP, "IEEE floating point"),
    (SAMPLEFORMAT_VOID, "void"),
    (SAMPLEFORMAT_COMPLEXINT, "complex signed integer"),
    (SAMPLEFORMAT_COMPLEXIEEEFP, "complex IEEE floating point"),
];

const THRESH_NAMES: &[(u16, &str)] = &[
    (THRESHHOLD_BILEVEL, "bilevel art scan"),
    (THRESHHOLD_HALFTONE, "halftone or dithered scan"),
    (THRESHHOLD_ERRORDIFFUSE, "error diffused"),
];

const FILLORDER_NAMES: &[(u16, &str)] = &[
    (FILLORDER_MSB2LSB, "msb-to-lsb"),
    (FILLORDER_LSB2MSB, "lsb-to-msb"),
];

const PLANAR_NAMES: &[(u16, &str)] = &[
    (PLANARCONFIG_CONTIG, "single image plane"),
    (PLANARCONFIG_SEPARATE, "separate image planes"),
];

const EXTRASAMPLE_NAMES: &[(u16, &str)] = &[
    (EXTRASAMPLE_UNSPECIFIED, "unspecified"),
    (EXTRASAMPLE_ASSOCALPHA, "assoc-alpha"),
    (EXTRASAMPLE_UNASSALPHA, "unassoc-alpha"),
];

const PREDICTOR_NAMES: &[(u16, &str)] = &[
    (PREDICTOR_NONE, "none"),
    (PREDICTOR_HORIZONTAL, "horizontal differencing"),
    (PREDICTOR_FLOATINGPOINT, "floating point predictor"),
];

const RESUNIT_NAMES: &[(u16, &str)] = &[
    (RESUNIT_NONE, " (unitless)"),
    (RESUNIT_INCH, " pixels/inch"),
    (RESUNIT_CENTIMETER, " pixels/cm"),
];

const YCBCR_POS_NAMES: &[(u16, &str)] = &[
    (YCBCR_POS_CENTERED, "centered"),
    (YCBCR_POS_COSITED, "cosited"),
];

const YCBCR_POS_CENTERED: u16 = tags::YCBCRPOSITION_CENTERED;
const YCBCR_POS_COSITED: u16 = tags::YCBCRPOSITION_COSITED;

fn lookup_name<'a>(table: &[(u16, &'a str)], key: u16) -> Option<&'a str> {
    table.iter().find(|&&(k, _)| k == key).map(|&(_, v)| v)
}

fn format_subfile_type(out: &mut dyn fmt::Write, val: u32) -> fmt::Result {
    let mut parts = Vec::new();
    if val & FILETYPE_REDUCEDIMAGE != 0 {
        parts.push("reduced-resolution image");
    }
    if val & FILETYPE_PAGE != 0 {
        parts.push("multi-page document");
    }
    if val & FILETYPE_MASK != 0 {
        parts.push("transparency mask");
    }
    if parts.is_empty() {
        writeln!(out, "  Subfile Type: ({val} = 0x{val:x})")
    } else {
        writeln!(out, "  Subfile Type: {} ({val} = 0x{val:x})", parts.join("/"))
    }
}

fn value_as_u64_vec(val: &TagValue) -> Vec<u64> {
    match val {
        TagValue::Short(v) => v.iter().map(|&x| u64::from(x)).collect(),
        TagValue::Long(v) | TagValue::Ifd(v) => v.iter().map(|&x| u64::from(x)).collect(),
        TagValue::Long8(v) | TagValue::Ifd8(v) => v.clone(),
        _ => Vec::new(),
    }
}

fn value_as_f64_vec(val: &TagValue) -> Option<Vec<f64>> {
    match val {
        TagValue::Rational(v) => Some(
            v.iter()
                .map(|&(n, d)| if d == 0 { 0.0 } else { f64::from(n) / f64::from(d) })
                .collect(),
        ),
        TagValue::Float(v) => Some(v.iter().map(|&x| f64::from(x)).collect()),
        TagValue::Double(v) => Some(v.clone()),
        _ => None,
    }
}

fn format_striles(
    out: &mut dyn fmt::Write,
    label: &str,
    offsets: &TagValue,
    counts: Option<&TagValue>,
) -> fmt::Result {
    let offs = value_as_u64_vec(offsets);
    let cnts = counts.map(value_as_u64_vec).unwrap_or_default();
    writeln!(out, "  {} {label}:", offs.len())?;
    for (i, off) in offs.iter().enumerate() {
        let len = cnts.get(i).copied().unwrap_or(0);
        writeln!(out, "    {i:3}: [{off:8}, {len:8}]")?;
    }
    Ok(())
}

fn format_tag_value_to_string(val: &TagValue) -> String {
    match val {
        TagValue::Ascii(bytes) => val
            .as_str_list()
            .map(|parts| parts.join("|"))
            .unwrap_or_else(|| format!("<{} invalid UTF-8 bytes>", bytes.len())),
        TagValue::Byte(v) => join_fmt(v, |x| x.to_string()),
        TagValue::SByte(v) => join_fmt(v, |x| x.to_string()),
        TagValue::Short(v) => join_fmt(v, |x| x.to_string()),
        TagValue::SShort(v) => join_fmt(v, |x| x.to_string()),
        TagValue::Long(v) => join_fmt(v, |x| x.to_string()),
        TagValue::SLong(v) => join_fmt(v, |x| x.to_string()),
        TagValue::Long8(v) => join_fmt(v, |x| x.to_string()),
        TagValue::SLong8(v) => join_fmt(v, |x| x.to_string()),
        TagValue::Ifd(v) => join_fmt(v, |x| format!("0x{x:x}")),
        TagValue::Ifd8(v) => join_fmt(v, |x| format!("0x{x:x}")),
        TagValue::Undefined(v) => join_fmt(v, |x| format!("0x{x:x}")),
        TagValue::Float(v) => join_fmt(v, |x| format!("{x:.6}")),
        TagValue::Double(v) => join_fmt(v, |x| format!("{x:.6}")),
        TagValue::Rational(v) => join_fmt(v, |&(n, d)| {
            let f = if d == 0 { 0.0 } else { f64::from(n) / f64::from(d) };
            format!("{f:.6}")
        }),
        TagValue::SRational(v) => join_fmt(v, |&(n, d)| {
            let f = if d == 0 { 0.0 } else { f64::from(n) / f64::from(d) };
            format!("{f:.6}")
        }),
    }
}

fn join_fmt<T>(items: &[T], mut fmt_one: impl FnMut(&T) -> String) -> String {
    let mut out = String::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&fmt_one(item));
    }
    out
}

fn format_enum_line(
    out: &mut dyn fmt::Write,
    label: &str,
    code: u16,
    table: &[(u16, &str)],
) -> fmt::Result {
    if let Some(name) = lookup_name(table, code) {
        writeln!(out, "  {label}: {name}")
    } else {
        writeln!(out, "  {label}: {code} (0x{code:x})")
    }
}

fn format_named_inline(out: &mut dyn fmt::Write, name: &str, val: &TagValue) -> fmt::Result {
    writeln!(out, "  {name}: {}", format_tag_value_to_string(val))
}

fn format_pair_tag(
    out: &mut dyn fmt::Write,
    val: &TagValue,
    fmt_pair: impl FnOnce(u16, u16) -> String,
) -> fmt::Result {
    if let Some(s) = val.as_u16_slice() {
        if s.len() >= 2 {
            writeln!(out, "  {}", fmt_pair(s[0], s[1]))?;
        }
    }
    Ok(())
}

fn format_dims_line(
    out: &mut dyn fmt::Write,
    kind: &str,
    w: u32,
    l_val: Option<&TagValue>,
    d_val: Option<&TagValue>,
) -> fmt::Result {
    let mut line = format!("  {kind} Width: {w}");
    if let Some(l) = l_val.and_then(TagValue::as_u32) {
        line.push_str(&format!(" {kind} Length: {l}"));
    }
    if let Some(d) = d_val.and_then(TagValue::as_u32) {
        line.push_str(&format!(" {kind} Depth: {d}"));
    }
    writeln!(out, "{line}")
}

fn format_collapsed_u16_or_list(
    out: &mut dyn fmt::Write,
    label: &str,
    val: &TagValue,
) -> fmt::Result {
    if let Some(s) = val.as_u16_slice() {
        if s.is_empty() {
            return Ok(());
        }
        if s.iter().all(|&x| x == s[0]) {
            return writeln!(out, "  {label}: {}", s[0]);
        }
        return writeln!(out, "  {label}: {}", join_fmt(s, |x| x.to_string()));
    }
    if let Some(v) = val.as_u16() {
        writeln!(out, "  {label}: {v}")?;
    }
    Ok(())
}

fn format_sample_format(out: &mut dyn fmt::Write, val: &TagValue) -> fmt::Result {
    if let Some(s) = val.as_u16_slice() {
        if s.is_empty() {
            return Ok(());
        }
        if s.iter().all(|&c| c == s[0]) {
            return format_enum_line(out, "Sample Format", s[0], SAMPLE_FORMAT_NAMES);
        }
        let formatted = join_fmt(s, |&code| {
            lookup_name(SAMPLE_FORMAT_NAMES, code)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{code} (0x{code:x})"))
        });
        return writeln!(out, "  Sample Format: {formatted}");
    }
    if let Some(code) = val.as_u16() {
        format_enum_line(out, "Sample Format", code, SAMPLE_FORMAT_NAMES)?;
    }
    Ok(())
}

fn format_present_bytes(out: &mut dyn fmt::Write, label: &str, val: &TagValue) -> fmt::Result {
    if let Some(bytes) = val.as_bytes() {
        writeln!(out, "  {label}: <present>, {} bytes", bytes.len())?;
    }
    Ok(())
}

fn is_fixed_or_strile_tag(tag: u32) -> bool {
    matches!(
        tag,
        tags::TIFFTAG_SUBFILETYPE
            | tags::TIFFTAG_IMAGEWIDTH
            | tags::TIFFTAG_IMAGELENGTH
            | tags::TIFFTAG_IMAGEDEPTH
            | tags::TIFFTAG_TILEWIDTH
            | tags::TIFFTAG_TILELENGTH
            | tags::TIFFTAG_TILEDEPTH
            | tags::TIFFTAG_XRESOLUTION
            | tags::TIFFTAG_YRESOLUTION
            | tags::TIFFTAG_RESOLUTIONUNIT
            | tags::TIFFTAG_XPOSITION
            | tags::TIFFTAG_YPOSITION
            | tags::TIFFTAG_BITSPERSAMPLE
            | tags::TIFFTAG_SAMPLEFORMAT
            | tags::TIFFTAG_COMPRESSION
            | tags::TIFFTAG_PHOTOMETRIC
            | tags::TIFFTAG_EXTRASAMPLES
            | tags::TIFFTAG_INKNAMES
            | tags::TIFFTAG_NUMBEROFINKS
            | tags::TIFFTAG_THRESHHOLDING
            | tags::TIFFTAG_FILLORDER
            | tags::TIFFTAG_HALFTONEHINTS
            | tags::TIFFTAG_YCBCRSUBSAMPLING
            | tags::TIFFTAG_YCBCRPOSITIONING
            | tags::TIFFTAG_ORIENTATION
            | tags::TIFFTAG_SAMPLESPERPIXEL
            | tags::TIFFTAG_ROWSPERSTRIP
            | tags::TIFFTAG_MINSAMPLEVALUE
            | tags::TIFFTAG_MAXSAMPLEVALUE
            | tags::TIFFTAG_SMINSAMPLEVALUE
            | tags::TIFFTAG_SMAXSAMPLEVALUE
            | tags::TIFFTAG_PLANARCONFIG
            | tags::TIFFTAG_PAGENUMBER
            | tags::TIFFTAG_COLORMAP
            | tags::TIFFTAG_REFERENCEBLACKWHITE
            | tags::TIFFTAG_TRANSFERFUNCTION
            | tags::TIFFTAG_GRAYRESPONSECURVE
            | tags::TIFFTAG_SUBIFD
            | tags::TIFFTAG_STRIPOFFSETS
            | tags::TIFFTAG_STRIPBYTECOUNTS
            | tags::TIFFTAG_TILEOFFSETS
            | tags::TIFFTAG_TILEBYTECOUNTS
    )
}

/// Formats directory fields into `out` in `TIFFPrintDirectory`-compatible layout controlled by
/// `flags` (`TIFFPRINT_*`).
pub fn format_directory_fields<'a, I>(
    out: &mut dyn fmt::Write,
    fields: I,
    flags: u32,
) -> fmt::Result
where
    I: IntoIterator<Item = (&'a FieldDescriptor, &'a TagValue)>,
{
    let mut list: Vec<(&FieldDescriptor, &TagValue)> = fields.into_iter().collect();
    format_directory_fields_slice(out, &mut list, flags)
}

fn format_directory_fields_slice(
    out: &mut dyn fmt::Write,
    list: &mut [(&FieldDescriptor, &TagValue)],
    flags: u32,
) -> fmt::Result {
    list.sort_by_key(|(d, _)| d.tag);
    let by_tag: HashMap<u32, &TagValue> = list.iter().map(|(d, v)| (d.tag, *v)).collect();

    // Fixed LibTIFF 4.7.2 core section order (`tif_print.c`).
    if let Some(v) = by_tag.get(&tags::TIFFTAG_SUBFILETYPE).and_then(|v| v.as_u32()) {
        format_subfile_type(out, v)?;
    }
    if let Some(w) = by_tag.get(&tags::TIFFTAG_IMAGEWIDTH).and_then(|v| v.as_u32()) {
        format_dims_line(
            out,
            "Image",
            w,
            by_tag.get(&tags::TIFFTAG_IMAGELENGTH).copied(),
            by_tag.get(&tags::TIFFTAG_IMAGEDEPTH).copied(),
        )?;
    }
    if let Some(w) = by_tag.get(&tags::TIFFTAG_TILEWIDTH).and_then(|v| v.as_u32()) {
        format_dims_line(
            out,
            "Tile",
            w,
            by_tag.get(&tags::TIFFTAG_TILELENGTH).copied(),
            by_tag.get(&tags::TIFFTAG_TILEDEPTH).copied(),
        )?;
    }
    if let Some(xr) = by_tag.get(&tags::TIFFTAG_XRESOLUTION).and_then(|v| v.as_f64()) {
        let yr = by_tag
            .get(&tags::TIFFTAG_YRESOLUTION)
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let unit = match by_tag.get(&tags::TIFFTAG_RESOLUTIONUNIT).and_then(|v| v.as_u16()) {
            Some(u) => lookup_name(RESUNIT_NAMES, u)
                .map(Cow::Borrowed)
                .unwrap_or_else(|| Cow::Owned(format!(" (unit {u} = 0x{u:x})"))),
            None => Cow::Borrowed(""),
        };
        writeln!(out, "  Resolution: {xr}, {yr}{unit}")?;
    }
    if let Some(xp) = by_tag.get(&tags::TIFFTAG_XPOSITION).and_then(|v| v.as_f64()) {
        let yp = by_tag
            .get(&tags::TIFFTAG_YPOSITION)
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        writeln!(out, "  Position: {xp}, {yp}")?;
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_BITSPERSAMPLE) {
        format_collapsed_u16_or_list(out, "Bits/Sample", val)?;
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_SAMPLEFORMAT) {
        format_sample_format(out, val)?;
    }
    if let Some(code) = by_tag.get(&tags::TIFFTAG_COMPRESSION).and_then(|v| v.as_u16()) {
        format_enum_line(out, "Compression Scheme", code, COMPRESSION_NAMES)?;
    }
    if let Some(code) = by_tag.get(&tags::TIFFTAG_PHOTOMETRIC).and_then(|v| v.as_u16()) {
        format_enum_line(out, "Photometric Interpretation", code, PHOTOMETRIC_NAMES)?;
    }
    if let Some(s) = by_tag.get(&tags::TIFFTAG_EXTRASAMPLES).and_then(|v| v.as_u16_slice()) {
        let labels = join_fmt(s, |&code| {
            lookup_name(EXTRASAMPLE_NAMES, code)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{code}"))
        });
        writeln!(out, "  Extra Samples: {}<{labels}>", s.len())?;
    }
    if let Some(parts) = by_tag.get(&tags::TIFFTAG_INKNAMES).and_then(|v| v.as_str_list()) {
        writeln!(out, "  Ink Names: {}", parts.join(", "))?;
    }
    if let Some(n) = by_tag.get(&tags::TIFFTAG_NUMBEROFINKS).and_then(|v| v.as_u16()) {
        writeln!(out, "  NumberOfInks: {n}")?;
    }
    if let Some(code) = by_tag.get(&tags::TIFFTAG_THRESHHOLDING).and_then(|v| v.as_u16()) {
        format_enum_line(out, "Thresholding", code, THRESH_NAMES)?;
    }
    if let Some(code) = by_tag.get(&tags::TIFFTAG_FILLORDER).and_then(|v| v.as_u16()) {
        format_enum_line(out, "FillOrder", code, FILLORDER_NAMES)?;
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_HALFTONEHINTS) {
        format_pair_tag(out, val, |a, b| format!("Halftone Hints: light {a} dark {b}"))?;
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_YCBCRSUBSAMPLING) {
        format_pair_tag(out, val, |a, b| format!("YCbCr Subsampling: {a}, {b}"))?;
    }
    if let Some(code) = by_tag
        .get(&tags::TIFFTAG_YCBCRPOSITIONING)
        .and_then(|v| v.as_u16())
    {
        format_enum_line(out, "YCbCr Positioning", code, YCBCR_POS_NAMES)?;
    }
    if let Some(code) = by_tag.get(&tags::TIFFTAG_ORIENTATION).and_then(|v| v.as_u16()) {
        format_enum_line(out, "Orientation", code, ORIENTATION_NAMES)?;
    }
    if let Some(spp) = by_tag
        .get(&tags::TIFFTAG_SAMPLESPERPIXEL)
        .and_then(|v| v.as_u16())
    {
        writeln!(out, "  Samples/Pixel: {spp}")?;
    }
    if let Some(rps) = by_tag.get(&tags::TIFFTAG_ROWSPERSTRIP).and_then(|v| v.as_u32()) {
        if rps == u32::MAX {
            writeln!(out, "  Rows/Strip: (infinite)")?;
        } else {
            writeln!(out, "  Rows/Strip: {rps}")?;
        }
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_MINSAMPLEVALUE) {
        format_collapsed_u16_or_list(out, "Min Sample Value", val)?;
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_MAXSAMPLEVALUE) {
        format_collapsed_u16_or_list(out, "Max Sample Value", val)?;
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_SMINSAMPLEVALUE) {
        if let Some(v) = val.as_f64() {
            writeln!(out, "  SMin Sample Value: {v}")?;
        }
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_SMAXSAMPLEVALUE) {
        if let Some(v) = val.as_f64() {
            writeln!(out, "  SMax Sample Value: {v}")?;
        }
    }
    if let Some(code) = by_tag.get(&tags::TIFFTAG_PLANARCONFIG).and_then(|v| v.as_u16()) {
        format_enum_line(out, "Planar Configuration", code, PLANAR_NAMES)?;
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_PAGENUMBER) {
        format_pair_tag(out, val, |a, b| format!("Page Number: {a}-{b}"))?;
    }
    if let Some(s) = by_tag.get(&tags::TIFFTAG_COLORMAP).and_then(|v| v.as_u16_slice()) {
        if flags & (TIFFPRINT_COLORMAP as u32) == 0 {
            writeln!(out, "  Color Map: (present)")?;
        } else {
            let n = s.len() / 3;
            writeln!(out, "  Color Map:")?;
            for i in 0..n {
                writeln!(out, "  {i:6}: {:5} {:5} {:5}", s[i], s[i + n], s[i + 2 * n])?;
            }
        }
    }
    if let Some(vals) = by_tag
        .get(&tags::TIFFTAG_REFERENCEBLACKWHITE)
        .and_then(|v| value_as_f64_vec(v))
    {
        if vals.len() >= 2 {
            writeln!(out, "  Reference Black/White:")?;
            for (i, pair) in vals.chunks_exact(2).enumerate() {
                let a = format!("{}", pair[0]);
                let b = format!("{}", pair[1]);
                writeln!(out, "    {i:2}: {a:>5} {b:>5}")?;
            }
        }
    }
    for (tag, heading) in [
        (tags::TIFFTAG_TRANSFERFUNCTION, "Transfer Function"),
        (tags::TIFFTAG_GRAYRESPONSECURVE, "Gray Response Curve"),
    ] {
        if let Some(s) = by_tag.get(&tag).and_then(|v| v.as_u16_slice()) {
            if flags & (TIFFPRINT_CURVES as u32) == 0 {
                writeln!(out, "  {heading}: (present)")?;
            } else {
                writeln!(out, "  {heading}:")?;
                for (i, v) in s.iter().enumerate() {
                    writeln!(out, "    {i:2}: {v:5}")?;
                }
            }
        }
    }
    if let Some(val) = by_tag.get(&tags::TIFFTAG_SUBIFD) {
        let offs = value_as_u64_vec(val);
        if !offs.is_empty() {
            write!(out, "  SubIFD Offsets:")?;
            for off in offs {
                write!(out, " {off:5}")?;
            }
            writeln!(out)?;
        }
    }

    // Remaining tags (standard ASCII/chromaticity metadata, custom/EXIF/GPS/GeoTIFF, JPEG tables)
    // in sorted ascending tag order.
    for (desc, val) in list.iter() {
        if is_fixed_or_strile_tag(desc.tag) {
            continue;
        }
        match desc.tag {
            tags::TIFFTAG_WHITEPOINT => {
                if let Some(v) = value_as_f64_vec(val) {
                    if v.len() >= 2 {
                        writeln!(out, "  White Point: {}-{}", v[0], v[1])?;
                    }
                }
            }
            tags::TIFFTAG_DOTRANGE => {
                format_pair_tag(out, val, |a, b| format!("Dot Range: {a}-{b}"))?;
            }
            tags::TIFFTAG_XMLPACKET => {
                if let Some(bytes) = val.as_bytes() {
                    let trimmed = match bytes.iter().rposition(|&b| b != 0) {
                        Some(end) => &bytes[..=end],
                        None => &[],
                    };
                    if let Ok(text) = std::str::from_utf8(trimmed) {
                        writeln!(out, "  XMLPacket (XMP Metadata):")?;
                        writeln!(out, "{text}")?;
                    } else {
                        writeln!(
                            out,
                            "  XMLPacket (XMP Metadata): <present>, {} bytes",
                            bytes.len()
                        )?;
                    }
                }
            }
            tags::TIFFTAG_RICHTIFFIPTC => format_present_bytes(out, "RichTIFFIPTC Data", val)?,
            tags::TIFFTAG_PHOTOSHOP => format_present_bytes(out, "Photoshop Data", val)?,
            tags::TIFFTAG_ICCPROFILE => format_present_bytes(out, "ICC Profile", val)?,
            tags::TIFFTAG_STONITS => {
                if let Some(v) = val.as_f64() {
                    writeln!(out, "  Sample to Nits conversion factor: {v}")?;
                }
            }
            tags::TIFFTAG_PREDICTOR => {
                if let Some(code) = val.as_u16() {
                    let label = lookup_name(PREDICTOR_NAMES, code).unwrap_or("unknown");
                    writeln!(out, "  Predictor: {label} {code} (0x{code:x})")?;
                }
            }
            tags::TIFFTAG_JPEGQTABLES => {
                if flags & (TIFFPRINT_JPEGQTABLES as u32) != 0 {
                    format_named_inline(out, &desc.name, val)?;
                }
            }
            tags::TIFFTAG_JPEGDCTABLES | tags::TIFFTAG_JPEGACTABLES => {
                if flags & (TIFFPRINT_JPEGACTABLES as u32) != 0 {
                    format_named_inline(out, &desc.name, val)?;
                }
            }
            tags::TIFFTAG_JPEGTABLES => {
                if desc.is_anonymous {
                    format_named_inline(out, &desc.name, val)?;
                }
            }
            _ => format_named_inline(out, &desc.name, val)?,
        }
    }

    // Strips and Tiles are printed last when `TIFFPRINT_STRIPS` is enabled.
    if flags & (TIFFPRINT_STRIPS as u32) != 0 {
        if let Some(offs) = by_tag.get(&tags::TIFFTAG_STRIPOFFSETS) {
            format_striles(
                out,
                "Strips",
                offs,
                by_tag.get(&tags::TIFFTAG_STRIPBYTECOUNTS).copied(),
            )?;
        }
        if let Some(offs) = by_tag.get(&tags::TIFFTAG_TILEOFFSETS) {
            format_striles(
                out,
                "Tiles",
                offs,
                by_tag.get(&tags::TIFFTAG_TILEBYTECOUNTS).copied(),
            )?;
        }
    }
    Ok(())
}

/// Alias for [`format_directory_fields`] formatting directory tags into `out`.
pub fn print_directory_tags<'a, I>(
    out: &mut dyn fmt::Write,
    fields: I,
    flags: u32,
) -> fmt::Result
where
    I: IntoIterator<Item = (&'a FieldDescriptor, &'a TagValue)>,
{
    let mut list: Vec<(&FieldDescriptor, &TagValue)> = fields.into_iter().collect();
    format_directory_fields_slice(out, &mut list, flags)
}

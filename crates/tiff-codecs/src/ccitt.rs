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

//! ITU-T T.4 (CCITT Group 3 1D/2D, `CCITTRLE`, `CCITTRLEW`) and ITU-T T.6 (CCITT Group 4 2D MMR)
//! bilevel encoders and decoders matching upstream LibTIFF `tif_fax3.c`.

#![deny(unsafe_code)]

use std::fmt;
use std::sync::OnceLock;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::swab::BIT_REV_TABLE;
use tiff_core::tags::{
    CLEANFAXDATA_CLEAN, CLEANFAXDATA_REGENERATED, CLEANFAXDATA_UNCLEAN, COMPRESSION_CCITTFAX3,
    COMPRESSION_CCITTFAX4, COMPRESSION_CCITTRLE, COMPRESSION_CCITTRLEW, FAXMODE_BYTEALIGN,
    FAXMODE_CLASSF, FAXMODE_NOEOL, FAXMODE_NORTC, FAXMODE_WORDALIGN, FILLORDER_LSB2MSB,
    FILLORDER_MSB2LSB, GROUP3OPT_2DENCODING, GROUP3OPT_FILLBITS, GROUP3OPT_UNCOMPRESSED,
    GROUP4OPT_UNCOMPRESSED, PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_MINISWHITE, TIFFTAG_BADFAXLINES,
    TIFFTAG_CLEANFAXDATA, TIFFTAG_CONSECUTIVEBADFAXLINES, TIFFTAG_FAXMODE, TIFFTAG_GROUP3OPTIONS,
    TIFFTAG_GROUP4OPTIONS,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{apply_tracked_field, check_out_capacity, ChunkInfo, CompressionCodec};

#[cfg(test)]
#[path = "ccitt_tests.rs"]
mod ccitt_tests;

/// Codec configuration and fax line-error state for CCITT Group 3, Group 4, and RLE/RLEW.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CcittConfig {
    /// Compression scheme (`CCITTRLE`, `CCITTFAX3`, `CCITTFAX4`, or `CCITTRLEW`).
    pub scheme: u16,
    /// `TIFFTAG_GROUP3OPTIONS` bitmask (`2DENCODING`, `UNCOMPRESSED`, `FILLBITS`).
    pub group3_options: u32,
    /// `TIFFTAG_GROUP4OPTIONS` bitmask (`UNCOMPRESSED`).
    pub group4_options: u32,
    /// `TIFFTAG_FAXMODE` pseudo-tag bitmask (`CLASSIC`, `NORTC`, `NOEOL`, `BYTEALIGN`, `WORDALIGN`).
    pub fax_mode: i32,
    /// Bit ordering inside compressed bytes (`FILLORDER_MSB2LSB` or `FILLORDER_LSB2MSB`).
    pub fill_order: u16,
    /// `PhotometricInterpretation` (`MINISWHITE` or `MINISBLACK`).
    pub photometric: u16,
    /// Total bad fax lines detected during decoding (`TIFFTAG_BADFAXLINES`).
    pub bad_fax_lines: u32,
    /// Clean-fax status updated during decoding (`TIFFTAG_CLEANFAXDATA`).
    pub clean_fax_data: u16,
    /// Maximum consecutive bad fax lines observed (`TIFFTAG_CONSECUTIVEBADFAXLINES`).
    pub consecutive_bad_fax_lines: u32,
    /// G3 2D K-parameter: emit a 1D reference row every `g3_2d_k` rows (`>= 1`, default `2`).
    pub g3_2d_k: u32,
}

impl CcittConfig {
    /// Creates a [`CcittConfig`] with upstream LibTIFF defaults for `scheme`.
    pub const fn new(scheme: u16) -> Self {
        let fax_mode = match scheme {
            COMPRESSION_CCITTRLE => FAXMODE_NORTC | FAXMODE_NOEOL | FAXMODE_BYTEALIGN,
            COMPRESSION_CCITTRLEW => FAXMODE_NORTC | FAXMODE_NOEOL | FAXMODE_WORDALIGN,
            _ => FAXMODE_CLASSF,
        };
        Self {
            scheme,
            group3_options: 0,
            group4_options: 0,
            fax_mode,
            fill_order: FILLORDER_MSB2LSB,
            photometric: PHOTOMETRIC_MINISWHITE,
            bad_fax_lines: 0,
            clean_fax_data: CLEANFAXDATA_CLEAN,
            consecutive_bad_fax_lines: 0,
            g3_2d_k: 2,
        }
    }

    /// Builder setter for [`Self::group3_options`].
    pub const fn with_group3_options(mut self, opts: u32) -> Self {
        self.group3_options = opts;
        self
    }

    /// Builder setter for [`Self::group4_options`].
    pub const fn with_group4_options(mut self, opts: u32) -> Self {
        self.group4_options = opts;
        self
    }

    /// Builder setter for [`Self::fax_mode`].
    pub const fn with_fax_mode(mut self, mode: i32) -> Self {
        self.fax_mode = mode;
        self
    }

    /// Builder setter for [`Self::fill_order`].
    pub const fn with_fill_order(mut self, fill_order: u16) -> Self {
        self.fill_order = fill_order;
        self
    }

    /// Builder setter for [`Self::photometric`].
    pub const fn with_photometric(mut self, photometric: u16) -> Self {
        self.photometric = photometric;
        self
    }

    /// Builder setter for [`Self::g3_2d_k`].
    pub const fn with_g3_2d_k(mut self, k: u32) -> Self {
        self.g3_2d_k = if k == 0 { 1 } else { k };
        self
    }

    /// Sets [`Self::g3_2d_k`] from vertical resolution in DPI (`4` when `> 150.0`, else `2`).
    pub const fn with_y_resolution(mut self, y_resolution_dpi: f64) -> Self {
        self.g3_2d_k = if y_resolution_dpi > 150.0 { 4 } else { 2 };
        self
    }

    /// Updates CCITT tags and pseudo-tags (`GROUP3OPTIONS`, `GROUP4OPTIONS`, `FAXMODE`,
    /// `BADFAXLINES`, `CLEANFAXDATA`, `CONSECUTIVEBADFAXLINES`).
    pub fn vset_field(&mut self, tag: u32, val: &CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_GROUP3OPTIONS => {
                self.group3_options = val
                    .as_u32()
                    .ok_or_else(|| ccitt_err(self.scheme, "Group3Options requires u32"))?;
                Ok(true)
            }
            TIFFTAG_GROUP4OPTIONS => {
                self.group4_options = val
                    .as_u32()
                    .ok_or_else(|| ccitt_err(self.scheme, "Group4Options requires u32"))?;
                Ok(true)
            }
            TIFFTAG_FAXMODE => {
                self.fax_mode = val
                    .as_i32()
                    .ok_or_else(|| ccitt_err(self.scheme, "FaxMode requires i32"))?;
                Ok(true)
            }
            TIFFTAG_BADFAXLINES => {
                self.bad_fax_lines = val
                    .as_u32()
                    .ok_or_else(|| ccitt_err(self.scheme, "BadFaxLines requires u32"))?;
                Ok(true)
            }
            TIFFTAG_CLEANFAXDATA => {
                self.clean_fax_data = val
                    .as_u16()
                    .ok_or_else(|| ccitt_err(self.scheme, "CleanFaxData requires u16"))?;
                Ok(true)
            }
            TIFFTAG_CONSECUTIVEBADFAXLINES => {
                self.consecutive_bad_fax_lines = val
                    .as_u32()
                    .ok_or_else(|| ccitt_err(self.scheme, "ConsecutiveBadFaxLines requires u32"))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Reads CCITT tags and pseudo-tags.
    pub fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_GROUP3OPTIONS => Some(CodecFieldVal::U32(self.group3_options)),
            TIFFTAG_GROUP4OPTIONS => Some(CodecFieldVal::U32(self.group4_options)),
            TIFFTAG_FAXMODE => Some(CodecFieldVal::I32(self.fax_mode)),
            TIFFTAG_BADFAXLINES => Some(CodecFieldVal::U32(self.bad_fax_lines)),
            TIFFTAG_CLEANFAXDATA => Some(CodecFieldVal::U16(self.clean_fax_data)),
            TIFFTAG_CONSECUTIVEBADFAXLINES => {
                Some(CodecFieldVal::U32(self.consecutive_bad_fax_lines))
            }
            _ => None,
        }
    }

    fn validate(&self) -> TiffResult<()> {
        if !matches!(
            self.scheme,
            COMPRESSION_CCITTRLE
                | COMPRESSION_CCITTFAX3
                | COMPRESSION_CCITTFAX4
                | COMPRESSION_CCITTRLEW
        ) {
            return Err(ccitt_err(
                self.scheme,
                format!("unsupported CCITT scheme {}", self.scheme),
            ));
        }
        if !matches!(self.fill_order, FILLORDER_MSB2LSB | FILLORDER_LSB2MSB) {
            return Err(ccitt_err(
                self.scheme,
                format!("unsupported FillOrder {}", self.fill_order),
            ));
        }
        if !matches!(
            self.photometric,
            PHOTOMETRIC_MINISWHITE | PHOTOMETRIC_MINISBLACK
        ) {
            return Err(ccitt_err(
                self.scheme,
                format!("unsupported CCITT PhotometricInterpretation {}", self.photometric),
            ));
        }
        Ok(())
    }

    const fn is_g3_2d(&self) -> bool {
        self.scheme == COMPRESSION_CCITTFAX3 && (self.group3_options & GROUP3OPT_2DENCODING) != 0
    }

    const fn uncompressed_allowed(&self) -> bool {
        match self.scheme {
            COMPRESSION_CCITTFAX3 => (self.group3_options & GROUP3OPT_UNCOMPRESSED) != 0,
            COMPRESSION_CCITTFAX4 => (self.group4_options & GROUP4OPT_UNCOMPRESSED) != 0,
            _ => false,
        }
    }

    const fn has_eol(&self) -> bool {
        matches!(self.scheme, COMPRESSION_CCITTFAX3) && (self.fax_mode & FAXMODE_NOEOL) == 0
    }

    const fn fill_bits(&self) -> bool {
        self.scheme == COMPRESSION_CCITTFAX3 && (self.group3_options & GROUP3OPT_FILLBITS) != 0
    }

    const fn row_alignment(&self) -> usize {
        if self.scheme == COMPRESSION_CCITTFAX4 || self.is_g3_2d() {
            0
        } else if self.scheme == COMPRESSION_CCITTRLEW || (self.fax_mode & FAXMODE_WORDALIGN) != 0 {
            2
        } else if self.scheme == COMPRESSION_CCITTRLE || (self.fax_mode & FAXMODE_BYTEALIGN) != 0 {
            1
        } else {
            0
        }
    }
}

fn ccitt_err(scheme: u16, msg: impl Into<String>) -> TiffError {
    TiffError::Codec {
        scheme,
        message: msg.into(),
    }
}

// =============================================================================
// ITU-T T.4 & T.6 Huffman tables
// =============================================================================

#[derive(Clone, Copy)]
struct HuffCode {
    bits: u16,
    len: u8,
}

const WHITE_TERM: [HuffCode; 64] = [
    HuffCode { bits: 0x35, len: 8 }, // 0
    HuffCode { bits: 0x07, len: 6 }, // 1
    HuffCode { bits: 0x07, len: 4 }, // 2
    HuffCode { bits: 0x08, len: 4 }, // 3
    HuffCode { bits: 0x0b, len: 4 }, // 4
    HuffCode { bits: 0x0c, len: 4 }, // 5
    HuffCode { bits: 0x0e, len: 4 }, // 6
    HuffCode { bits: 0x0f, len: 4 }, // 7
    HuffCode { bits: 0x13, len: 5 }, // 8
    HuffCode { bits: 0x14, len: 5 }, // 9
    HuffCode { bits: 0x07, len: 5 }, // 10
    HuffCode { bits: 0x08, len: 5 }, // 11
    HuffCode { bits: 0x08, len: 6 }, // 12
    HuffCode { bits: 0x03, len: 6 }, // 13
    HuffCode { bits: 0x34, len: 6 }, // 14
    HuffCode { bits: 0x35, len: 6 }, // 15
    HuffCode { bits: 0x2a, len: 6 }, // 16
    HuffCode { bits: 0x2b, len: 6 }, // 17
    HuffCode { bits: 0x27, len: 7 }, // 18
    HuffCode { bits: 0x0c, len: 7 }, // 19
    HuffCode { bits: 0x08, len: 7 }, // 20
    HuffCode { bits: 0x17, len: 7 }, // 21
    HuffCode { bits: 0x03, len: 7 }, // 22
    HuffCode { bits: 0x04, len: 7 }, // 23
    HuffCode { bits: 0x28, len: 7 }, // 24
    HuffCode { bits: 0x2b, len: 7 }, // 25
    HuffCode { bits: 0x13, len: 7 }, // 26
    HuffCode { bits: 0x24, len: 7 }, // 27
    HuffCode { bits: 0x18, len: 7 }, // 28
    HuffCode { bits: 0x02, len: 8 }, // 29
    HuffCode { bits: 0x03, len: 8 }, // 30
    HuffCode { bits: 0x1a, len: 8 }, // 31
    HuffCode { bits: 0x1b, len: 8 }, // 32
    HuffCode { bits: 0x12, len: 8 }, // 33
    HuffCode { bits: 0x13, len: 8 }, // 34
    HuffCode { bits: 0x14, len: 8 }, // 35
    HuffCode { bits: 0x15, len: 8 }, // 36
    HuffCode { bits: 0x16, len: 8 }, // 37
    HuffCode { bits: 0x17, len: 8 }, // 38
    HuffCode { bits: 0x28, len: 8 }, // 39
    HuffCode { bits: 0x29, len: 8 }, // 40
    HuffCode { bits: 0x2a, len: 8 }, // 41
    HuffCode { bits: 0x2b, len: 8 }, // 42
    HuffCode { bits: 0x2c, len: 8 }, // 43
    HuffCode { bits: 0x2d, len: 8 }, // 44
    HuffCode { bits: 0x04, len: 8 }, // 45
    HuffCode { bits: 0x05, len: 8 }, // 46
    HuffCode { bits: 0x0a, len: 8 }, // 47
    HuffCode { bits: 0x0b, len: 8 }, // 48
    HuffCode { bits: 0x52, len: 8 }, // 49
    HuffCode { bits: 0x53, len: 8 }, // 50
    HuffCode { bits: 0x54, len: 8 }, // 51
    HuffCode { bits: 0x55, len: 8 }, // 52
    HuffCode { bits: 0x24, len: 8 }, // 53
    HuffCode { bits: 0x25, len: 8 }, // 54
    HuffCode { bits: 0x58, len: 8 }, // 55
    HuffCode { bits: 0x59, len: 8 }, // 56
    HuffCode { bits: 0x5a, len: 8 }, // 57
    HuffCode { bits: 0x5b, len: 8 }, // 58
    HuffCode { bits: 0x4a, len: 8 }, // 59
    HuffCode { bits: 0x4b, len: 8 }, // 60
    HuffCode { bits: 0x32, len: 8 }, // 61
    HuffCode { bits: 0x33, len: 8 }, // 62
    HuffCode { bits: 0x34, len: 8 }, // 63
];

const WHITE_MAKEUP: [HuffCode; 27] = [
    HuffCode { bits: 0x1b, len: 5 },  // 64
    HuffCode { bits: 0x12, len: 5 },  // 128
    HuffCode { bits: 0x17, len: 6 },  // 192
    HuffCode { bits: 0x37, len: 7 },  // 256
    HuffCode { bits: 0x36, len: 8 },  // 320
    HuffCode { bits: 0x37, len: 8 },  // 384
    HuffCode { bits: 0x64, len: 8 },  // 448
    HuffCode { bits: 0x65, len: 8 },  // 512
    HuffCode { bits: 0x68, len: 8 },  // 576
    HuffCode { bits: 0x67, len: 8 },  // 640
    HuffCode { bits: 0xcc, len: 9 },  // 704
    HuffCode { bits: 0xcd, len: 9 },  // 768
    HuffCode { bits: 0xd2, len: 9 },  // 832
    HuffCode { bits: 0xd3, len: 9 },  // 896
    HuffCode { bits: 0xd4, len: 9 },  // 960
    HuffCode { bits: 0xd5, len: 9 },  // 1024
    HuffCode { bits: 0xd6, len: 9 },  // 1088
    HuffCode { bits: 0xd7, len: 9 },  // 1152
    HuffCode { bits: 0xd8, len: 9 },  // 1216
    HuffCode { bits: 0xd9, len: 9 },  // 1280
    HuffCode { bits: 0xda, len: 9 },  // 1344
    HuffCode { bits: 0xdb, len: 9 },  // 1408
    HuffCode { bits: 0x98, len: 9 },  // 1472
    HuffCode { bits: 0x99, len: 9 },  // 1536
    HuffCode { bits: 0x9a, len: 9 },  // 1600
    HuffCode { bits: 0x18, len: 6 },  // 1664
    HuffCode { bits: 0x9b, len: 9 },  // 1728
];

const BLACK_TERM: [HuffCode; 64] = [
    HuffCode { bits: 0x37, len: 10 }, // 0
    HuffCode { bits: 0x02, len: 3 },  // 1
    HuffCode { bits: 0x03, len: 2 },  // 2
    HuffCode { bits: 0x02, len: 2 },  // 3
    HuffCode { bits: 0x03, len: 3 },  // 4
    HuffCode { bits: 0x03, len: 4 },  // 5
    HuffCode { bits: 0x02, len: 4 },  // 6
    HuffCode { bits: 0x03, len: 5 },  // 7
    HuffCode { bits: 0x05, len: 6 },  // 8
    HuffCode { bits: 0x04, len: 6 },  // 9
    HuffCode { bits: 0x04, len: 7 },  // 10
    HuffCode { bits: 0x05, len: 7 },  // 11
    HuffCode { bits: 0x07, len: 7 },  // 12
    HuffCode { bits: 0x04, len: 8 },  // 13
    HuffCode { bits: 0x07, len: 8 },  // 14
    HuffCode { bits: 0x18, len: 9 },  // 15
    HuffCode { bits: 0x17, len: 10 }, // 16
    HuffCode { bits: 0x18, len: 10 }, // 17
    HuffCode { bits: 0x08, len: 10 }, // 18
    HuffCode { bits: 0x67, len: 11 }, // 19
    HuffCode { bits: 0x68, len: 11 }, // 20
    HuffCode { bits: 0x6c, len: 11 }, // 21
    HuffCode { bits: 0x37, len: 11 }, // 22
    HuffCode { bits: 0x28, len: 11 }, // 23
    HuffCode { bits: 0x17, len: 11 }, // 24
    HuffCode { bits: 0x18, len: 11 }, // 25
    HuffCode { bits: 0xca, len: 12 }, // 26
    HuffCode { bits: 0xcb, len: 12 }, // 27
    HuffCode { bits: 0xcc, len: 12 }, // 28
    HuffCode { bits: 0xcd, len: 12 }, // 29
    HuffCode { bits: 0x68, len: 12 }, // 30
    HuffCode { bits: 0x69, len: 12 }, // 31
    HuffCode { bits: 0x6a, len: 12 }, // 32
    HuffCode { bits: 0x6b, len: 12 }, // 33
    HuffCode { bits: 0xd2, len: 12 }, // 34
    HuffCode { bits: 0xd3, len: 12 }, // 35
    HuffCode { bits: 0xd4, len: 12 }, // 36
    HuffCode { bits: 0xd5, len: 12 }, // 37
    HuffCode { bits: 0xd6, len: 12 }, // 38
    HuffCode { bits: 0xd7, len: 12 }, // 39
    HuffCode { bits: 0x6c, len: 12 }, // 40
    HuffCode { bits: 0x6d, len: 12 }, // 41
    HuffCode { bits: 0xda, len: 12 }, // 42
    HuffCode { bits: 0xdb, len: 12 }, // 43
    HuffCode { bits: 0x54, len: 12 }, // 44
    HuffCode { bits: 0x55, len: 12 }, // 45
    HuffCode { bits: 0x56, len: 12 }, // 46
    HuffCode { bits: 0x57, len: 12 }, // 47
    HuffCode { bits: 0x64, len: 12 }, // 48
    HuffCode { bits: 0x65, len: 12 }, // 49
    HuffCode { bits: 0x52, len: 12 }, // 50
    HuffCode { bits: 0x53, len: 12 }, // 51
    HuffCode { bits: 0x24, len: 12 }, // 52
    HuffCode { bits: 0x37, len: 12 }, // 53
    HuffCode { bits: 0x38, len: 12 }, // 54
    HuffCode { bits: 0x27, len: 12 }, // 55
    HuffCode { bits: 0x28, len: 12 }, // 56
    HuffCode { bits: 0x58, len: 12 }, // 57
    HuffCode { bits: 0x59, len: 12 }, // 58
    HuffCode { bits: 0x2b, len: 12 }, // 59
    HuffCode { bits: 0x2c, len: 12 }, // 60
    HuffCode { bits: 0x5a, len: 12 }, // 61
    HuffCode { bits: 0x66, len: 12 }, // 62
    HuffCode { bits: 0x67, len: 12 }, // 63
];

const BLACK_MAKEUP: [HuffCode; 27] = [
    HuffCode { bits: 0x0f, len: 10 }, // 64
    HuffCode { bits: 0xc8, len: 12 }, // 128
    HuffCode { bits: 0xc9, len: 12 }, // 192
    HuffCode { bits: 0x5b, len: 12 }, // 256
    HuffCode { bits: 0x33, len: 12 }, // 320
    HuffCode { bits: 0x34, len: 12 }, // 384
    HuffCode { bits: 0x35, len: 12 }, // 448
    HuffCode { bits: 0x6c, len: 13 }, // 512
    HuffCode { bits: 0x6d, len: 13 }, // 576
    HuffCode { bits: 0x4a, len: 13 }, // 640
    HuffCode { bits: 0x4b, len: 13 }, // 704
    HuffCode { bits: 0x4c, len: 13 }, // 768
    HuffCode { bits: 0x4d, len: 13 }, // 832
    HuffCode { bits: 0x72, len: 13 }, // 896
    HuffCode { bits: 0x73, len: 13 }, // 960
    HuffCode { bits: 0x74, len: 13 }, // 1024
    HuffCode { bits: 0x75, len: 13 }, // 1088
    HuffCode { bits: 0x76, len: 13 }, // 1152
    HuffCode { bits: 0x77, len: 13 }, // 1216
    HuffCode { bits: 0x52, len: 13 }, // 1280
    HuffCode { bits: 0x53, len: 13 }, // 1344
    HuffCode { bits: 0x54, len: 13 }, // 1408
    HuffCode { bits: 0x55, len: 13 }, // 1472
    HuffCode { bits: 0x5a, len: 13 }, // 1536
    HuffCode { bits: 0x5b, len: 13 }, // 1600
    HuffCode { bits: 0x64, len: 13 }, // 1664
    HuffCode { bits: 0x65, len: 13 }, // 1728
];

const EXT_MAKEUP: [HuffCode; 13] = [
    HuffCode { bits: 0x08, len: 11 }, // 1792
    HuffCode { bits: 0x0c, len: 11 }, // 1856
    HuffCode { bits: 0x0d, len: 11 }, // 1920
    HuffCode { bits: 0x12, len: 12 }, // 1984
    HuffCode { bits: 0x13, len: 12 }, // 2048
    HuffCode { bits: 0x14, len: 12 }, // 2112
    HuffCode { bits: 0x15, len: 12 }, // 2176
    HuffCode { bits: 0x16, len: 12 }, // 2240
    HuffCode { bits: 0x17, len: 12 }, // 2304
    HuffCode { bits: 0x1c, len: 12 }, // 2368
    HuffCode { bits: 0x1d, len: 12 }, // 2432
    HuffCode { bits: 0x1e, len: 12 }, // 2496
    HuffCode { bits: 0x1f, len: 12 }, // 2560
];

#[derive(Clone, Copy)]
enum LutAction {
    Invalid,
    Sym { len: u8, run: u16, is_makeup: bool },
    Sub { base: u16 },
}

enum HuffResult {
    Sym { len: u16, is_makeup: bool },
    Eol,
    PrematureEof,
    InvalidCode,
}

struct HuffLut {
    primary: [LutAction; 512],
    sub: Vec<LutAction>,
}

impl HuffLut {
    fn build(term: &[HuffCode; 64], makeup: &[HuffCode; 27]) -> Self {
        let mut primary = [LutAction::Invalid; 512];
        let mut sub = Vec::new();
        let mut sub_map = [u16::MAX; 512];

        let mut entries: Vec<(HuffCode, u16, bool)> =
            Vec::with_capacity(term.len() + makeup.len() + EXT_MAKEUP.len());
        for (i, &c) in term.iter().enumerate() {
            entries.push((c, i as u16, false));
        }
        for (i, &c) in makeup.iter().enumerate() {
            entries.push((c, ((i + 1) * 64) as u16, true));
        }
        for (i, &c) in EXT_MAKEUP.iter().enumerate() {
            entries.push((c, (1792 + i * 64) as u16, true));
        }

        for (c, run, is_makeup) in entries {
            let act = LutAction::Sym {
                len: c.len,
                run,
                is_makeup,
            };
            if c.len <= 9 {
                let shift = 9 - c.len;
                let base = usize::from(c.bits) << shift;
                let count = 1_usize << shift;
                for slot in &mut primary[base..base + count] {
                    *slot = act;
                }
            } else {
                let extra = c.len - 9;
                let p9 = usize::from(c.bits >> extra);
                let sub_base = if sub_map[p9] == u16::MAX {
                    let b = sub.len() as u16;
                    sub.resize(sub.len() + 16, LutAction::Invalid);
                    sub_map[p9] = b;
                    primary[p9] = LutAction::Sub { base: b };
                    b
                } else {
                    sub_map[p9]
                };
                let low = usize::from(c.bits) & ((1_usize << extra) - 1);
                let shift = 4 - extra;
                let idx = usize::from(sub_base) + (low << shift);
                let count = 1_usize << shift;
                for slot in &mut sub[idx..idx + count] {
                    *slot = act;
                }
            }
        }

        Self { primary, sub }
    }

    #[inline]
    fn decode_sym(&self, br: &mut BitReader<'_>) -> HuffResult {
        if br.bits_rem == 0 {
            br.fill();
            if br.bits_rem == 0 {
                return HuffResult::PrematureEof;
            }
        }
        if br.bits_rem < 13 {
            br.fill();
        }
        let bits13 = br.peek_u13();
        if (bits13 >> 5) == 0 {
            return br.finish_eol_after_zeros();
        }
        let act = match self.primary[usize::from(bits13 >> 4)] {
            LutAction::Sub { base } => self.sub[usize::from(base) + usize::from(bits13 & 0x0f)],
            other => other,
        };
        match act {
            LutAction::Sym {
                len,
                run,
                is_makeup,
            } => {
                if br.bits_rem < len {
                    return HuffResult::PrematureEof;
                }
                br.consume(len);
                HuffResult::Sym {
                    len: run,
                    is_makeup,
                }
            }
            LutAction::Invalid | LutAction::Sub { .. } => HuffResult::InvalidCode,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode2D {
    Pass,
    Horizontal,
    Vert(i8),
    Uncompressed,
    Eol,
}

#[derive(Clone, Copy)]
enum Mode2DAction {
    Emit(Mode2D, u8),
    UncompOrInvalid,
    EolOrInvalid,
}

enum Mode2DResult {
    Ok(Mode2D),
    Eof,
    Invalid,
}

const MODE2D_LUT: [Mode2DAction; 128] = {
    let mut tbl = [Mode2DAction::EolOrInvalid; 128];
    let mut i = 0_usize;
    while i < 128 {
        tbl[i] = if (i & 0x40) != 0 {
            Mode2DAction::Emit(Mode2D::Vert(0), 1)
        } else if (i & 0x20) != 0 {
            if (i & 0x10) != 0 {
                Mode2DAction::Emit(Mode2D::Vert(1), 3)
            } else {
                Mode2DAction::Emit(Mode2D::Vert(-1), 3)
            }
        } else if (i & 0x10) != 0 {
            Mode2DAction::Emit(Mode2D::Horizontal, 3)
        } else if (i & 0x08) != 0 {
            Mode2DAction::Emit(Mode2D::Pass, 4)
        } else if (i & 0x04) != 0 {
            if (i & 0x02) != 0 {
                Mode2DAction::Emit(Mode2D::Vert(2), 6)
            } else {
                Mode2DAction::Emit(Mode2D::Vert(-2), 6)
            }
        } else if (i & 0x02) != 0 {
            if (i & 0x01) != 0 {
                Mode2DAction::Emit(Mode2D::Vert(3), 7)
            } else {
                Mode2DAction::Emit(Mode2D::Vert(-3), 7)
            }
        } else if (i & 0x01) != 0 {
            Mode2DAction::UncompOrInvalid
        } else {
            Mode2DAction::EolOrInvalid
        };
        i += 1;
    }
    tbl
};

fn white_lut() -> &'static HuffLut {
    static WHITE: OnceLock<HuffLut> = OnceLock::new();
    WHITE.get_or_init(|| HuffLut::build(&WHITE_TERM, &WHITE_MAKEUP))
}

fn black_lut() -> &'static HuffLut {
    static BLACK: OnceLock<HuffLut> = OnceLock::new();
    BLACK.get_or_init(|| HuffLut::build(&BLACK_TERM, &BLACK_MAKEUP))
}

#[inline]
fn decode_2d_mode(br: &mut BitReader<'_>) -> Mode2DResult {
    if br.bits_rem == 0 {
        br.fill();
        if br.bits_rem == 0 {
            return Mode2DResult::Eof;
        }
    }
    if br.bits_rem < 7 {
        br.fill();
    }
    let bits7 = br.peek_u7();
    match MODE2D_LUT[usize::from(bits7)] {
        Mode2DAction::Emit(mode, len) => {
            if br.bits_rem < len {
                return Mode2DResult::Eof;
            }
            br.consume(len);
            Mode2DResult::Ok(mode)
        }
        Mode2DAction::UncompOrInvalid => {
            br.consume(7);
            for _ in 0..3 {
                let Some(b) = br.read_bit() else {
                    return Mode2DResult::Eof;
                };
                if b == 0 {
                    return Mode2DResult::Invalid;
                }
            }
            Mode2DResult::Ok(Mode2D::Uncompressed)
        }
        Mode2DAction::EolOrInvalid => {
            if br.bits_rem < 7 {
                return Mode2DResult::Eof;
            }
            br.consume(7);
            let mut zeros = 7_u32;
            loop {
                let Some(b) = br.read_bit() else {
                    return Mode2DResult::Eof;
                };
                if b == 0 {
                    zeros = zeros.saturating_add(1);
                } else if zeros >= 11 {
                    return Mode2DResult::Ok(Mode2D::Eol);
                } else {
                    return Mode2DResult::Invalid;
                }
            }
        }
    }
}

// =============================================================================
// Bitstream reader & writer
// =============================================================================

struct BitReader<'a> {
    data: &'a [u8],
    byte_idx: usize,
    acc: u64,
    bits_rem: u8,
    lsb_first: bool,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8], lsb_first: bool) -> Self {
        Self {
            data,
            byte_idx: 0,
            acc: 0,
            bits_rem: 0,
            lsb_first,
        }
    }

    #[inline]
    fn fill(&mut self) {
        if self.bits_rem <= 32 && self.data.len() - self.byte_idx >= 4 {
            let p = self.byte_idx;
            let chunk = if self.lsb_first {
                u32::from_le_bytes([
                    self.data[p],
                    self.data[p + 1],
                    self.data[p + 2],
                    self.data[p + 3],
                ])
                .reverse_bits()
            } else {
                u32::from_be_bytes([
                    self.data[p],
                    self.data[p + 1],
                    self.data[p + 2],
                    self.data[p + 3],
                ])
            };
            self.acc |= u64::from(chunk) << (32 - self.bits_rem);
            self.byte_idx = p + 4;
            self.bits_rem += 32;
        }
        while self.bits_rem <= 56 && self.byte_idx < self.data.len() {
            let raw = self.data[self.byte_idx];
            self.byte_idx += 1;
            let b = if self.lsb_first {
                BIT_REV_TABLE[usize::from(raw)]
            } else {
                raw
            };
            self.acc |= u64::from(b) << (56 - self.bits_rem);
            self.bits_rem += 8;
        }
    }

    #[inline]
    fn peek_u13(&self) -> u16 {
        (self.acc >> 51) as u16
    }

    #[inline]
    fn peek_u7(&self) -> u8 {
        (self.acc >> 57) as u8
    }

    #[inline]
    fn consume(&mut self, n: u8) {
        self.acc <<= n;
        self.bits_rem -= n;
    }

    #[inline]
    fn read_bit(&mut self) -> Option<u8> {
        if self.bits_rem == 0 {
            self.fill();
            if self.bits_rem == 0 {
                return None;
            }
        }
        let bit = (self.acc >> 63) as u8;
        self.acc <<= 1;
        self.bits_rem -= 1;
        Some(bit)
    }

    #[cold]
    fn finish_eol_after_zeros(&mut self) -> HuffResult {
        let mut zeros = 0_u32;
        loop {
            if self.bits_rem == 0 {
                self.fill();
                if self.bits_rem == 0 {
                    return HuffResult::PrematureEof;
                }
            }
            let lz = self.acc.leading_zeros().min(u32::from(self.bits_rem));
            if lz == u32::from(self.bits_rem) {
                zeros = zeros.saturating_add(lz);
                self.acc = 0;
                self.bits_rem = 0;
            } else {
                let total_zeros = zeros.saturating_add(lz);
                let step = (lz + 1) as u8;
                self.bits_rem -= step;
                self.acc = if step == 64 { 0 } else { self.acc << step };
                return if total_zeros >= 11 {
                    HuffResult::Eol
                } else {
                    HuffResult::InvalidCode
                };
            }
        }
    }

    fn align_to_bytes(&mut self, align: usize) {
        let unconsumed_bytes = usize::from(self.bits_rem >> 3);
        self.byte_idx -= unconsumed_bytes;
        self.acc = 0;
        self.bits_rem = 0;
        if align == 2 && (self.byte_idx & 1) != 0 && self.byte_idx < self.data.len() {
            self.byte_idx += 1;
        }
    }

    /// Attempts to consume an EOL (`>= 11` zero bits followed by a `1` bit) right at the current
    /// position. Returns `Ok(true)` if cleanly synchronized, `Ok(false)` if non-zero bits were
    /// skipped before finding a resync EOL, or `Err(())` if EOF was reached before any EOL.
    fn sync_eol(&mut self) -> Result<bool, ()> {
        let mut zeros = 0_u32;
        let mut clean = true;
        loop {
            if self.bits_rem == 0 {
                self.fill();
                if self.bits_rem == 0 {
                    return Err(());
                }
            }
            let lz = self.acc.leading_zeros().min(u32::from(self.bits_rem));
            if lz == u32::from(self.bits_rem) {
                zeros = zeros.saturating_add(lz);
                self.acc = 0;
                self.bits_rem = 0;
            } else {
                let total_zeros = zeros.saturating_add(lz);
                let step = (lz + 1) as u8;
                self.bits_rem -= step;
                self.acc = if step == 64 { 0 } else { self.acc << step };
                if total_zeros >= 11 {
                    return Ok(clean);
                }
                clean = false;
                zeros = 0;
            }
        }
    }
}

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    tracker: &'a mut AllocTracker,
    acc: u64,
    bits_used: u8,
    start_len: usize,
    max_hint: usize,
}

impl<'a> BitWriter<'a> {
    fn new(out: &'a mut Vec<u8>, max_hint: usize, tracker: &'a mut AllocTracker) -> Self {
        let start_len = out.len();
        if max_hint > 0 && out.capacity() - start_len < max_hint {
            let _ = tracker.try_reserve_vec(out, max_hint, "ccitt_encode");
        }
        Self {
            out,
            tracker,
            acc: 0,
            bits_used: 0,
            start_len,
            max_hint,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8]) -> TiffResult<()> {
        const MOD: &str = "ccitt_encode";
        if self.out.capacity() - self.out.len() < bytes.len() {
            let step = self.out.len().max(64).min(self.max_hint.max(bytes.len()));
            if step <= bytes.len() || self.tracker.try_reserve_vec(self.out, step, MOD).is_err() {
                self.tracker.try_reserve_vec(self.out, bytes.len(), MOD)?;
            }
        }
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    #[inline]
    fn write_bits(&mut self, bits: u16, len: u8) -> TiffResult<()> {
        self.acc = (self.acc << len) | u64::from(bits);
        self.bits_used += len;
        if self.bits_used >= 32 {
            self.bits_used -= 32;
            let bytes = ((self.acc >> self.bits_used) as u32).to_be_bytes();
            if self.out.len() + 4 <= self.out.capacity() {
                self.out.extend_from_slice(&bytes);
            } else {
                self.push_bytes(&bytes)?;
            }
        }
        Ok(())
    }

    #[inline]
    fn write_eol(&mut self, fill_bits: bool) -> TiffResult<()> {
        if fill_bits {
            let rem = (usize::from(self.bits_used) + 12) & 7;
            if rem != 0 {
                self.write_bits(0, (8 - rem) as u8)?;
            }
        }
        self.write_bits(0x01, 12)
    }

    fn flush_align(&mut self, align: usize) -> TiffResult<()> {
        let mut buf = [0_u8; 9];
        let mut n = 0_usize;
        while self.bits_used >= 8 {
            self.bits_used -= 8;
            buf[n] = (self.acc >> self.bits_used) as u8;
            n += 1;
        }
        if self.bits_used > 0 {
            let pad = 8 - self.bits_used;
            buf[n] = (self.acc << pad) as u8;
            n += 1;
            self.bits_used = 0;
        }
        self.acc = 0;
        if align == 2 && ((self.out.len() + n - self.start_len) & 1) != 0 {
            buf[n] = 0;
            n += 1;
        }
        if n > 0 {
            self.push_bytes(&buf[..n])?;
        }
        Ok(())
    }

    fn finish(mut self, lsb_first: bool) -> TiffResult<()> {
        self.flush_align(1)?;
        if lsb_first {
            tiff_core::swab::reverse_bits(&mut self.out[self.start_len..]);
        }
        Ok(())
    }
}

// =============================================================================
// Scanline bit-buffer helpers
// =============================================================================

#[inline]
fn get_pixel(row: &[u8], x: usize) -> bool {
    ((row[x >> 3] >> (7 - (x & 7))) & 1) != 0
}

fn fill_run(row: &mut [u8], start: usize, end: usize, black: bool) {
    if start >= end {
        return;
    }
    let val = if black { 0xff_u8 } else { 0x00_u8 };
    let first_byte = start >> 3;
    let last_byte = (end - 1) >> 3;
    let start_bit = start & 7;
    let end_bit = ((end - 1) & 7) + 1;

    if first_byte == last_byte {
        let mask = (0xff_u8 >> start_bit) & (0xff_u8 << (8 - end_bit));
        if black {
            row[first_byte] |= mask;
        } else {
            row[first_byte] &= !mask;
        }
        return;
    }

    if start_bit == 0 {
        row[first_byte] = val;
    } else {
        let mask = 0xff_u8 >> start_bit;
        if black {
            row[first_byte] |= mask;
        } else {
            row[first_byte] &= !mask;
        }
    }

    if last_byte > first_byte + 1 {
        row[first_byte + 1..last_byte].fill(val);
    }

    if end_bit == 8 {
        row[last_byte] = val;
    } else {
        let mask = 0xff_u8 << (8 - end_bit);
        if black {
            row[last_byte] |= mask;
        } else {
            row[last_byte] &= !mask;
        }
    }
}

#[inline]
fn find_run_end(row: &[u8], start: usize, width: usize, color: bool) -> usize {
    if start >= width {
        return width;
    }
    let xor_byte = if color { 0xff_u8 } else { 0x00_u8 };
    let xor_word = if color { u64::MAX } else { 0_u64 };

    let mut byte_idx = start >> 3;
    let bit_in_byte = start & 7;
    if bit_in_byte != 0 {
        let v = (row[byte_idx] ^ xor_byte) & (0xff_u8 >> bit_in_byte);
        if v != 0 {
            return (byte_idx * 8 + (v.leading_zeros() as usize)).min(width);
        }
        byte_idx += 1;
    }

    let full_bytes = width >> 3;
    while byte_idx + 8 <= full_bytes {
        let word = u64::from_be_bytes([
            row[byte_idx],
            row[byte_idx + 1],
            row[byte_idx + 2],
            row[byte_idx + 3],
            row[byte_idx + 4],
            row[byte_idx + 5],
            row[byte_idx + 6],
            row[byte_idx + 7],
        ]) ^ xor_word;
        if word != 0 {
            return byte_idx * 8 + (word.leading_zeros() as usize);
        }
        byte_idx += 8;
    }

    while (byte_idx << 3) < width {
        let v = row[byte_idx] ^ xor_byte;
        if v != 0 {
            return (byte_idx * 8 + (v.leading_zeros() as usize)).min(width);
        }
        byte_idx += 1;
    }
    width
}

/// Finds `b1`: the first changing pixel on `ref_row` strictly to the right of `a0` whose color
/// is opposite to `a0`'s color (`!cur_color`). Returns `width` if none exists.
#[inline]
fn find_b1(ref_row: &[u8], a0: isize, width: usize, cur_color: bool) -> usize {
    let target = !cur_color;
    let mut x = if a0 < 0 { 0 } else { (a0 + 1) as usize };
    if x >= width {
        return width;
    }
    let prev = if x == 0 { false } else { get_pixel(ref_row, x - 1) };
    let cur = get_pixel(ref_row, x);
    if prev != target && cur == target {
        return x;
    }
    if cur == target {
        x = find_run_end(ref_row, x, width, target);
    }
    find_run_end(ref_row, x, width, !target)
}

// =============================================================================
// 1D & 2D Encode
// =============================================================================

fn encode_run(bw: &mut BitWriter<'_>, mut run: usize, black: bool) -> TiffResult<()> {
    let (term, makeup) = if black {
        (&BLACK_TERM, &BLACK_MAKEUP)
    } else {
        (&WHITE_TERM, &WHITE_MAKEUP)
    };
    while run >= 2560 {
        let ext = EXT_MAKEUP[EXT_MAKEUP.len() - 1];
        bw.write_bits(ext.bits, ext.len)?;
        run -= 2560;
    }
    if run >= 64 {
        let code = if run < 1792 {
            makeup[(run / 64) - 1]
        } else {
            EXT_MAKEUP[(run - 1792) / 64]
        };
        bw.write_bits(code.bits, code.len)?;
        run &= 63;
    }
    let t = term[run];
    bw.write_bits(t.bits, t.len)
}

fn encode_1d_row(bw: &mut BitWriter<'_>, row: &[u8], width: usize) -> TiffResult<()> {
    let mut x = 0_usize;
    let mut black = false;
    while x < width {
        let end = find_run_end(row, x, width, black);
        encode_run(bw, end - x, black)?;
        x = end;
        black = !black;
    }
    Ok(())
}

fn encode_2d_row(
    bw: &mut BitWriter<'_>,
    row: &[u8],
    ref_row: &[u8],
    width: usize,
) -> TiffResult<()> {
    let mut a0: isize = -1;
    let mut cur_color = false; // starts white

    while a0 < width as isize {
        let search_a1 = if a0 < 0 { 0 } else { a0 as usize };
        let a1 = find_run_end(row, search_a1, width, cur_color);
        let b1 = find_b1(ref_row, a0, width, cur_color);
        let b2 = if b1 < width {
            find_run_end(ref_row, b1, width, !cur_color)
        } else {
            width
        };

        if b2 < a1 {
            // Pass mode: `0001`
            bw.write_bits(0x01, 4)?;
            a0 = b2 as isize;
        } else {
            let diff = (a1 as isize) - (b1 as isize);
            if (-3..=3).contains(&diff) {
                let (bits, len) = match diff {
                    0 => (0x01, 1),
                    1 => (0x03, 3),
                    -1 => (0x02, 3),
                    2 => (0x03, 6),
                    -2 => (0x02, 6),
                    3 => (0x03, 7),
                    _ => (0x02, 7), // -3
                };
                bw.write_bits(bits, len)?;
                a0 = a1 as isize;
                cur_color = !cur_color;
            } else {
                // Horizontal mode: `001` + run(cur_color) + run(!cur_color)
                let a2 = if a1 < width {
                    find_run_end(row, a1, width, !cur_color)
                } else {
                    width
                };
                bw.write_bits(0x01, 3)?;
                encode_run(bw, a1 - search_a1, cur_color)?;
                encode_run(bw, a2 - a1, !cur_color)?;
                a0 = a2 as isize;
            }
        }
    }
    Ok(())
}

#[inline]
fn checked_mul_err(a: usize, b: usize, scheme: u16) -> TiffResult<usize> {
    a.checked_mul(b)
        .ok_or_else(|| ccitt_err(scheme, "CCITT byte size overflow"))
}

#[inline]
fn checked_ccitt_total(width: u32, rows: u32, scheme: u16) -> TiffResult<(usize, usize, usize)> {
    if width == 0 {
        return Err(ccitt_err(scheme, "CCITT image width must be non-zero"));
    }
    let w = width as usize;
    let row_bytes = w.div_ceil(8);
    let total_bytes = checked_mul_err(row_bytes, rows as usize, scheme)?;
    Ok((w, row_bytes, total_bytes))
}

/// Encodes `rows` scanlines (`width` pixels per row, packed MSB-first 1 bit per pixel) using the
/// configured CCITT scheme, appending compressed bytes onto `out` and emitting RTC/EOFB only when
/// `emit_rtc` is true.
pub fn encode_ccitt_strip(
    input: &[u8],
    out: &mut Vec<u8>,
    width: u32,
    rows: u32,
    cfg: &CcittConfig,
    emit_rtc: bool,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    cfg.validate()?;
    let (w, row_bytes, total_bytes) = checked_ccitt_total(width, rows, cfg.scheme)?;
    if input.len() < total_bytes {
        return Err(ccitt_err(
            cfg.scheme,
            format!(
                "CCITT input buffer too small: need {total_bytes} bytes, got {}",
                input.len()
            ),
        ));
    }
    if rows == 0 {
        return Ok(());
    }

    let white_ref = if cfg.scheme == COMPRESSION_CCITTFAX4 {
        tracker.alloc_bytes(row_bytes as isize, "encode_ccitt")?
    } else {
        Vec::new()
    };

    let res = (|| -> TiffResult<()> {
        let has_eol = cfg.has_eol();
        let fill_bits = cfg.fill_bits();
        let align = cfg.row_alignment();
        let lsb_first = cfg.fill_order == FILLORDER_LSB2MSB;
        let is_g3_2d = cfg.is_g3_2d();
        let k = cfg.g3_2d_k.max(1);

        let hint = (total_bytes / 2).max(32) + (rows as usize) * 2;
        let mut bw = BitWriter::new(out, hint, tracker);

        for r in 0..(rows as usize) {
            let cur_row = &input[r * row_bytes..(r + 1) * row_bytes];
            if has_eol {
                bw.write_eol(fill_bits)?;
            }
            if cfg.scheme == COMPRESSION_CCITTFAX4 {
                let ref_row = if r == 0 {
                    &white_ref
                } else {
                    &input[(r - 1) * row_bytes..r * row_bytes]
                };
                encode_2d_row(&mut bw, cur_row, ref_row, w)?;
            } else if is_g3_2d {
                #[allow(clippy::manual_is_multiple_of)]
                let is_1d = (r as u32) % k == 0;
                bw.write_bits(u16::from(is_1d), 1)?;
                if is_1d {
                    encode_1d_row(&mut bw, cur_row, w)?;
                } else {
                    let ref_row = &input[(r - 1) * row_bytes..r * row_bytes];
                    encode_2d_row(&mut bw, cur_row, ref_row, w)?;
                }
            } else {
                encode_1d_row(&mut bw, cur_row, w)?;
            }

            if align > 0 {
                bw.flush_align(align)?;
            }
        }

        if emit_rtc {
            if cfg.scheme == COMPRESSION_CCITTFAX4 {
                bw.write_eol(false)?;
                bw.write_eol(false)?;
            } else if cfg.scheme == COMPRESSION_CCITTFAX3 && (cfg.fax_mode & FAXMODE_NORTC) == 0 {
                bw.flush_align(1)?;
                if is_g3_2d {
                    for _ in 0..6 {
                        bw.write_bits(0x03, 13)?;
                    }
                    bw.flush_align(1)?;
                } else {
                    for _ in 0..6 {
                        bw.write_bits(0x01, 12)?;
                    }
                    bw.write_bits(0, 8)?;
                }
            }
        }

        bw.finish(lsb_first)
    })();

    tracker.free_vec_bytes(white_ref);
    res
}

/// Encodes `rows` scanlines (`width` pixels per row, packed MSB-first 1 bit per pixel) using the
/// configured CCITT scheme, appending compressed bytes onto `out`.
pub fn encode_ccitt(
    input: &[u8],
    out: &mut Vec<u8>,
    width: u32,
    rows: u32,
    cfg: &CcittConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    encode_ccitt_strip(input, out, width, rows, cfg, true, tracker)
}

// =============================================================================
// 1D, 2D & Uncompressed Decode with LibTIFF 4.7.2 recovery semantics
// =============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowDecodeOutcome {
    Ok,
    PrematureEol,
    Eof,
    BadCode,
}

fn decode_uncompressed_segment(
    br: &mut BitReader<'_>,
    row: &mut [u8],
    x: &mut usize,
    width: usize,
    next_color: &mut bool,
) -> RowDecodeOutcome {
    let mut zeros = 0_u32;
    while *x < width {
        let Some(bit) = br.read_bit() else {
            return RowDecodeOutcome::Eof;
        };
        if bit == 0 {
            zeros = zeros.saturating_add(1);
            if zeros > 11 {
                while let Some(b) = br.read_bit() {
                    if b == 1 {
                        return RowDecodeOutcome::PrematureEol;
                    }
                }
                return RowDecodeOutcome::Eof;
            }
        } else if zeros <= 4 {
            let white_n = (zeros as usize).min(width - *x);
            fill_run(row, *x, *x + white_n, false);
            *x += white_n;
            if *x < width {
                fill_run(row, *x, *x + 1, true);
                *x += 1;
            }
            zeros = 0;
        } else if zeros == 5 {
            let white_n = 5_usize.min(width - *x);
            fill_run(row, *x, *x + white_n, false);
            *x += white_n;
            zeros = 0;
        } else if zeros <= 10 {
            let trailing_white = ((zeros - 6) as usize).min(width - *x);
            fill_run(row, *x, *x + trailing_white, false);
            *x += trailing_white;
            let Some(t) = br.read_bit() else {
                return RowDecodeOutcome::Eof;
            };
            *next_color = t != 0;
            return RowDecodeOutcome::Ok;
        } else {
            return RowDecodeOutcome::PrematureEol;
        }
    }
    RowDecodeOutcome::Ok
}

fn decode_huff_run(
    br: &mut BitReader<'_>,
    black: bool,
    row: &mut [u8],
    x: &mut usize,
    width: usize,
) -> RowDecodeOutcome {
    let lut = if black { black_lut() } else { white_lut() };
    let mut total = 0_usize;
    loop {
        match lut.decode_sym(br) {
            HuffResult::Eol => return RowDecodeOutcome::PrematureEol,
            HuffResult::PrematureEof => return RowDecodeOutcome::Eof,
            HuffResult::InvalidCode => return RowDecodeOutcome::BadCode,
            HuffResult::Sym { len, is_makeup } => {
                total = total.saturating_add(usize::from(len));
                if total > width - *x {
                    return RowDecodeOutcome::BadCode;
                }
                if !is_makeup {
                    fill_run(row, *x, *x + total, black);
                    *x += total;
                    return RowDecodeOutcome::Ok;
                }
            }
        }
    }
}

fn decode_1d_row(br: &mut BitReader<'_>, row: &mut [u8], width: usize) -> RowDecodeOutcome {
    let mut x = 0_usize;
    let mut black = false;
    while x < width {
        let res = decode_huff_run(br, black, row, &mut x, width);
        if res != RowDecodeOutcome::Ok {
            return res;
        }
        black = !black;
    }
    RowDecodeOutcome::Ok
}

fn decode_2d_row(
    br: &mut BitReader<'_>,
    row: &mut [u8],
    ref_row: &[u8],
    width: usize,
    uncomp_allowed: bool,
) -> RowDecodeOutcome {
    let mut a0: isize = -1;
    let mut x = 0_usize;
    let mut cur_color = false;

    while x < width {
        let mode = match decode_2d_mode(br) {
            Mode2DResult::Ok(m) => m,
            Mode2DResult::Eof => return RowDecodeOutcome::Eof,
            Mode2DResult::Invalid => return RowDecodeOutcome::BadCode,
        };
        match mode {
            Mode2D::Eol => return RowDecodeOutcome::PrematureEol,
            Mode2D::Pass => {
                let b1 = find_b1(ref_row, a0, width, cur_color);
                let b2 = if b1 < width {
                    find_run_end(ref_row, b1, width, !cur_color)
                } else {
                    width
                };
                fill_run(row, x, b2, cur_color);
                x = b2;
                a0 = b2 as isize;
            }
            Mode2D::Vert(delta) => {
                let b1 = find_b1(ref_row, a0, width, cur_color);
                let Some(a1) = b1.checked_add_signed(isize::from(delta)) else {
                    return RowDecodeOutcome::BadCode;
                };
                if a1 < x || a1 > width {
                    return RowDecodeOutcome::BadCode;
                }
                fill_run(row, x, a1, cur_color);
                x = a1;
                a0 = a1 as isize;
                cur_color = !cur_color;
            }
            Mode2D::Horizontal => {
                let r1 = decode_huff_run(br, cur_color, row, &mut x, width);
                if r1 != RowDecodeOutcome::Ok {
                    return r1;
                }
                let r2 = decode_huff_run(br, !cur_color, row, &mut x, width);
                if r2 != RowDecodeOutcome::Ok {
                    return r2;
                }
                a0 = x as isize;
            }
            Mode2D::Uncompressed => {
                if !uncomp_allowed {
                    return RowDecodeOutcome::BadCode;
                }
                let res = decode_uncompressed_segment(br, row, &mut x, width, &mut cur_color);
                if res != RowDecodeOutcome::Ok {
                    return res;
                }
                a0 = if x == 0 { -1 } else { x as isize };
            }
        }
    }
    RowDecodeOutcome::Ok
}

struct FaxLineStats<'a>(&'a mut CcittConfig, u32);

impl FaxLineStats<'_> {
    fn record_bad(&mut self, has_eol: bool) {
        self.0.bad_fax_lines = self.0.bad_fax_lines.saturating_add(1);
        self.1 = self.1.saturating_add(1);
        self.0.consecutive_bad_fax_lines = self.0.consecutive_bad_fax_lines.max(self.1);
        self.0.clean_fax_data = if has_eol {
            CLEANFAXDATA_REGENERATED
        } else {
            CLEANFAXDATA_UNCLEAN
        };
    }

    fn record_good(&mut self) {
        self.1 = 0;
    }
}

fn decode_ccitt_core(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
    cfg: &CcittConfig,
    tracker: &mut AllocTracker,
    mut stats: Option<&mut FaxLineStats<'_>>,
) -> TiffResult<usize> {
    cfg.validate()?;
    let (w, row_bytes, total_bytes) = checked_ccitt_total(width, rows, cfg.scheme)?;
    if out.len() < total_bytes {
        return Err(ccitt_err(
            cfg.scheme,
            format!(
                "CCITT output buffer too small: need {total_bytes} bytes, got {}",
                out.len()
            ),
        ));
    }
    if rows == 0 {
        return Ok(0);
    }

    let has_eol = cfg.has_eol();
    let align = cfg.row_alignment();
    let lsb_first = cfg.fill_order == FILLORDER_LSB2MSB;
    let is_g3_2d = cfg.is_g3_2d();
    let is_g4 = cfg.scheme == COMPRESSION_CCITTFAX4;
    let uncomp_allowed = cfg.uncompressed_allowed();

    let white_ref = if is_g4 || is_g3_2d {
        tracker.alloc_bytes(row_bytes as isize, "decode_ccitt")?
    } else {
        Vec::new()
    };

    let res = (|| -> TiffResult<usize> {
        let mut br = BitReader::new(input, lsb_first);
        let mut eol_consumed = false;

        for r in 0..(rows as usize) {
            let (prev_rows, tail_rows) = out.split_at_mut(r * row_bytes);
            let cur_row = &mut tail_rows[..row_bytes];
            cur_row.fill(0);

            if has_eol {
                if eol_consumed {
                    eol_consumed = false;
                } else if br.sync_eol().is_err() {
                    if is_g3_2d {
                        return Err(ccitt_err(cfg.scheme, "Fax3Decode2D: Premature EOF"));
                    }
                    // G3-1D EOF: zero remaining rows, record stats if tracked, return Ok.
                    tail_rows[row_bytes..total_bytes - r * row_bytes].fill(0);
                    if let Some(st) = stats.as_deref_mut() {
                        for _ in r..(rows as usize) {
                            st.record_bad(true);
                        }
                    }
                    return Ok(total_bytes);
                }
            }

            let ref_row: &[u8] = if r == 0 {
                &white_ref
            } else if is_g4 || is_g3_2d {
                &prev_rows[(r - 1) * row_bytes..r * row_bytes]
            } else {
                &[]
            };

            let outcome = if is_g4 {
                decode_2d_row(&mut br, cur_row, ref_row, w, uncomp_allowed)
            } else if is_g3_2d {
                match br.read_bit() {
                    Some(1) => decode_1d_row(&mut br, cur_row, w),
                    Some(_) => decode_2d_row(&mut br, cur_row, ref_row, w, uncomp_allowed),
                    None => RowDecodeOutcome::Eof,
                }
            } else {
                decode_1d_row(&mut br, cur_row, w)
            };

            match outcome {
                RowDecodeOutcome::Ok => {
                    if let Some(st) = stats.as_deref_mut() {
                        st.record_good();
                    }
                }
                RowDecodeOutcome::PrematureEol => {
                    if is_g4 {
                        if r == 0 {
                            return Err(ccitt_err(cfg.scheme, "Fax4Decode: Premature EOL/EOFB"));
                        }
                        return Ok(total_bytes);
                    }
                    eol_consumed = true;
                    if let Some(st) = stats.as_deref_mut() {
                        st.record_bad(has_eol);
                    }
                }
                RowDecodeOutcome::Eof => {
                    if is_g4 {
                        if r == 0 {
                            return Err(ccitt_err(cfg.scheme, "Fax4Decode: Premature EOF"));
                        }
                        return Ok(total_bytes);
                    }
                    if !has_eol || is_g3_2d {
                        return Err(ccitt_err(cfg.scheme, "CCITT premature EOF"));
                    }
                    // G3-1D EOF: preserve partial cur_row, zero remaining rows, return Ok.
                    tail_rows[row_bytes..total_bytes - r * row_bytes].fill(0);
                    if let Some(st) = stats.as_deref_mut() {
                        for _ in r..(rows as usize) {
                            st.record_bad(true);
                        }
                    }
                    return Ok(total_bytes);
                }
                RowDecodeOutcome::BadCode => {
                    if is_g4 {
                        if r == 0 {
                            return Err(ccitt_err(cfg.scheme, "Fax4Decode: Bad code word"));
                        }
                        return Ok(total_bytes);
                    }
                    if let Some(st) = stats.as_deref_mut() {
                        st.record_bad(has_eol);
                    }
                }
            }

            if align > 0 {
                br.align_to_bytes(align);
            }
        }

        Ok(total_bytes)
    })();

    tracker.free_vec_bytes(white_ref);
    res
}

/// Decodes `rows` scanlines (`width` pixels per row) of CCITT compressed bilevel data into `out`
/// with LibTIFF 4.7.2 `Fax3`/`Fax4` semantics, without mutating `cfg` error-count fields.
pub fn decode_ccitt_tracked(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
    cfg: &CcittConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    decode_ccitt_core(input, out, width, rows, cfg, tracker, None)
}

/// Compatibility shim around [`decode_ccitt_tracked`] that also populates `cfg.bad_fax_lines`,
/// `cfg.clean_fax_data`, and `cfg.consecutive_bad_fax_lines` for existing `CcittCodec` callers.
pub fn decode_ccitt(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
    cfg: &mut CcittConfig,
) -> TiffResult<usize> {
    let snapshot = cfg.clone();
    let mut tracker = AllocTracker::default();
    let mut stats = FaxLineStats(cfg, 0);
    decode_ccitt_core(input, out, width, rows, &snapshot, &mut tracker, Some(&mut stats))
}

/// [`CompressionCodec`] implementation wrapping ITU-T T.4/T.6 CCITT schemes
/// (`CCITTRLE`, `CCITTFAX3`, `CCITTFAX4`, `CCITTRLEW`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CcittCodec {
    config: CcittConfig,
    has_group3_options: bool,
    has_group4_options: bool,
    has_bad_fax_lines: bool,
    has_clean_fax_data: bool,
    has_consecutive_bad_fax_lines: bool,
}

impl CcittCodec {
    fn with_scheme(scheme: u16) -> Self {
        Self {
            config: CcittConfig::new(scheme),
            has_group3_options: false,
            has_group4_options: false,
            has_bad_fax_lines: false,
            has_clean_fax_data: false,
            has_consecutive_bad_fax_lines: false,
        }
    }

    /// Creates a [`CcittCodec`] for `scheme` (`CCITTRLE`, `CCITTFAX3`, `CCITTFAX4`, `CCITTRLEW`).
    pub fn new(scheme: u16) -> TiffResult<Self> {
        if !matches!(
            scheme,
            COMPRESSION_CCITTRLE
                | COMPRESSION_CCITTFAX3
                | COMPRESSION_CCITTFAX4
                | COMPRESSION_CCITTRLEW
        ) {
            return Err(TiffError::Codec {
                scheme,
                message: format!("Unsupported CCITT compression scheme {scheme}"),
            });
        }
        Ok(Self::with_scheme(scheme))
    }

    /// Creates a `COMPRESSION_CCITTRLE` codec.
    pub fn rle() -> Self {
        Self::with_scheme(COMPRESSION_CCITTRLE)
    }

    /// Creates a `COMPRESSION_CCITTFAX3` codec.
    pub fn fax3() -> Self {
        Self::with_scheme(COMPRESSION_CCITTFAX3)
    }

    /// Creates a `COMPRESSION_CCITTFAX4` codec.
    pub fn fax4() -> Self {
        Self::with_scheme(COMPRESSION_CCITTFAX4)
    }

    /// Creates a `COMPRESSION_CCITTRLEW` codec.
    pub fn rlew() -> Self {
        Self::with_scheme(COMPRESSION_CCITTRLEW)
    }

    /// Returns a shared reference to the underlying [`CcittConfig`].
    pub const fn config(&self) -> &CcittConfig {
        &self.config
    }

    fn sync_from_dir(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        if dir.bits_per_sample != 1 {
            return Err(TiffError::Codec {
                scheme: self.config.scheme,
                message: format!(
                    "BitsPerSample must be 1 for {}, got {}",
                    self.name(),
                    dir.bits_per_sample
                ),
            });
        }
        if !matches!(dir.fill_order, FILLORDER_MSB2LSB | FILLORDER_LSB2MSB) {
            return Err(TiffError::Codec {
                scheme: self.config.scheme,
                message: format!("Unsupported FillOrder {}", dir.fill_order),
            });
        }
        self.config.fill_order = dir.fill_order;
        self.config.photometric = if matches!(
            dir.photometric,
            PHOTOMETRIC_MINISWHITE | PHOTOMETRIC_MINISBLACK
        ) {
            dir.photometric
        } else {
            return Err(TiffError::Codec {
                scheme: self.config.scheme,
                message: format!(
                    "Unsupported PhotometricInterpretation {} for {}",
                    dir.photometric,
                    self.name()
                ),
            });
        };
        Ok(())
    }
}

impl CompressionCodec for CcittCodec {
    fn scheme(&self) -> u16 {
        self.config.scheme
    }

    fn name(&self) -> &str {
        match self.config.scheme {
            COMPRESSION_CCITTRLE => "CCITT RLE",
            COMPRESSION_CCITTFAX3 => "CCITT Group 3",
            COMPRESSION_CCITTFAX4 => "CCITT Group 4",
            _ => "CCITT RLE/W",
        }
    }

    fn handles_fill_order(&self) -> bool {
        true
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(self.config.scheme)
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.sync_from_dir(dir)
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.sync_from_dir(dir)
    }

    fn pre_decode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.sync_from_dir(dir)
    }

    fn pre_encode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.sync_from_dir(dir)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_GROUP3OPTIONS => {
                if self.config.scheme != COMPRESSION_CCITTFAX3 {
                    return Ok(false);
                }
                apply_tracked_field(&mut self.has_group3_options, self.config.vset_field(tag, &val))
            }
            TIFFTAG_GROUP4OPTIONS => {
                if self.config.scheme != COMPRESSION_CCITTFAX4 {
                    return Ok(false);
                }
                apply_tracked_field(&mut self.has_group4_options, self.config.vset_field(tag, &val))
            }
            TIFFTAG_BADFAXLINES => apply_tracked_field(
                &mut self.has_bad_fax_lines,
                self.config.vset_field(tag, &val),
            ),
            TIFFTAG_CLEANFAXDATA => apply_tracked_field(
                &mut self.has_clean_fax_data,
                self.config.vset_field(tag, &val),
            ),
            TIFFTAG_CONSECUTIVEBADFAXLINES => apply_tracked_field(
                &mut self.has_consecutive_bad_fax_lines,
                self.config.vset_field(tag, &val),
            ),
            TIFFTAG_FAXMODE => self.config.vset_field(tag, &val),
            _ => Ok(false),
        }
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_GROUP3OPTIONS if self.has_group3_options => self.config.vget_field(tag),
            TIFFTAG_GROUP4OPTIONS if self.has_group4_options => self.config.vget_field(tag),
            TIFFTAG_BADFAXLINES if self.has_bad_fax_lines => self.config.vget_field(tag),
            TIFFTAG_CLEANFAXDATA if self.has_clean_fax_data => self.config.vget_field(tag),
            TIFFTAG_CONSECUTIVEBADFAXLINES if self.has_consecutive_bad_fax_lines => {
                self.config.vget_field(tag)
            }
            TIFFTAG_FAXMODE => self.config.vget_field(tag),
            _ => None,
        }
    }

    fn print_dir(&self, out: &mut dyn fmt::Write, _flags: u32) -> fmt::Result {
        if self.has_group3_options && self.config.scheme == COMPRESSION_CCITTFAX3 {
            let opts = self.config.group3_options;
            write!(out, "  Group 3 Options:")?;
            let mut sep = " ";
            for (bit, label) in [
                (GROUP3OPT_2DENCODING, "2-d encoding"),
                (GROUP3OPT_FILLBITS, "EOL padding"),
                (GROUP3OPT_UNCOMPRESSED, "uncompressed data"),
            ] {
                if (opts & bit) != 0 {
                    write!(out, "{sep}{label}")?;
                    sep = "+";
                }
            }
            writeln!(out, " ({opts} = 0x{opts:x})")?;
        }
        if self.has_group4_options && self.config.scheme == COMPRESSION_CCITTFAX4 {
            let opts = self.config.group4_options;
            let extra = if (opts & GROUP4OPT_UNCOMPRESSED) != 0 {
                " uncompressed data"
            } else {
                ""
            };
            writeln!(out, "  Group 4 Options:{extra} ({opts} = 0x{opts:x})")?;
        }
        if self.has_clean_fax_data {
            let val = self.config.clean_fax_data;
            let desc = match val {
                CLEANFAXDATA_CLEAN => "clean",
                CLEANFAXDATA_REGENERATED => "receiver regenerated",
                CLEANFAXDATA_UNCLEAN => "uncorrected errors",
                _ => "unknown",
            };
            writeln!(out, "  Fax Data: {desc} ({val} = 0x{val:x})")?;
        }
        if self.has_bad_fax_lines {
            writeln!(out, "  Bad Fax Lines: {}", self.config.bad_fax_lines)?;
        }
        if self.has_consecutive_bad_fax_lines {
            writeln!(
                out,
                "  Consecutive Bad Fax Lines: {}",
                self.config.consecutive_bad_fax_lines
            )?;
        }
        Ok(())
    }

    fn cleanup(&mut self) {
        self.config = CcittConfig::new(self.config.scheme);
        self.has_group3_options = false;
        self.has_group4_options = false;
        self.has_bad_fax_lines = false;
        self.has_clean_fax_data = false;
        self.has_consecutive_bad_fax_lines = false;
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        if chunk.bits_per_sample != 1 {
            return Err(TiffError::Codec {
                scheme: self.config.scheme,
                message: format!(
                    "{}: expected 1 bit per sample, got {}",
                    self.name(),
                    chunk.bits_per_sample
                ),
            });
        }
        check_out_capacity(
            self.config.scheme,
            self.name(),
            out.len(),
            chunk.expected_decoded_bytes,
        )?;
        self.config.fill_order = chunk.fill_order;
        self.config.photometric = chunk.photometric;
        decode_ccitt_tracked(input, out, chunk.width, chunk.rows, &self.config, tracker)
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        if chunk.bits_per_sample != 1 {
            return Err(TiffError::Codec {
                scheme: self.config.scheme,
                message: format!(
                    "{}: expected 1 bit per sample, got {}",
                    self.name(),
                    chunk.bits_per_sample
                ),
            });
        }
        self.config.fill_order = chunk.fill_order;
        self.config.photometric = chunk.photometric;
        encode_ccitt_strip(input, out, chunk.width, chunk.rows, &self.config, true, tracker)
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

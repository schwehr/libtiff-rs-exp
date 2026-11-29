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
use tiff_io::codec_hooks::CodecFieldVal;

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
            COMPRESSION_CCITTRLE => FAXMODE_NOEOL | FAXMODE_BYTEALIGN,
            COMPRESSION_CCITTRLEW => FAXMODE_NOEOL | FAXMODE_WORDALIGN,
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
        if self.scheme == COMPRESSION_CCITTRLEW || (self.fax_mode & FAXMODE_WORDALIGN) != 0 {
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
enum Sym {
    Run { len: u16, is_makeup: bool },
    Eol,
}

#[derive(Clone, Copy)]
struct TrieNode {
    child: [u16; 2],
    sym: Option<Sym>,
}

impl TrieNode {
    const fn empty() -> Self {
        Self {
            child: [0, 0],
            sym: None,
        }
    }
}

struct HuffTrie {
    nodes: Vec<TrieNode>,
}

impl HuffTrie {
    fn build(term: &[HuffCode; 64], makeup: &[HuffCode; 27]) -> Self {
        let mut nodes = vec![TrieNode::empty()];
        let insert = |nodes: &mut Vec<TrieNode>, code: HuffCode, sym: Sym| {
            let mut cur = 0_usize;
            for shift in (0..code.len).rev() {
                let bit = ((code.bits >> shift) & 1) as usize;
                let mut next = nodes[cur].child[bit] as usize;
                if next == 0 {
                    next = nodes.len();
                    nodes.push(TrieNode::empty());
                    nodes[cur].child[bit] = next as u16;
                }
                cur = next;
            }
            nodes[cur].sym = Some(sym);
        };

        for (i, &c) in term.iter().enumerate() {
            insert(
                &mut nodes,
                c,
                Sym::Run {
                    len: i as u16,
                    is_makeup: false,
                },
            );
        }
        for (i, &c) in makeup.iter().enumerate() {
            insert(
                &mut nodes,
                c,
                Sym::Run {
                    len: ((i + 1) * 64) as u16,
                    is_makeup: true,
                },
            );
        }
        for (i, &c) in EXT_MAKEUP.iter().enumerate() {
            insert(
                &mut nodes,
                c,
                Sym::Run {
                    len: (1792 + i * 64) as u16,
                    is_makeup: true,
                },
            );
        }
        insert(&mut nodes, HuffCode { bits: 0x01, len: 12 }, Sym::Eol);
        Self { nodes }
    }

    fn decode_sym(&self, br: &mut BitReader<'_>) -> Option<Sym> {
        let mut cur = 0_usize;
        loop {
            let bit = br.read_bit()? as usize;
            let next = self.nodes[cur].child[bit] as usize;
            if next == 0 {
                return None;
            }
            cur = next;
            if let Some(sym) = self.nodes[cur].sym {
                return Some(sym);
            }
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

fn white_trie() -> &'static HuffTrie {
    static WHITE: OnceLock<HuffTrie> = OnceLock::new();
    WHITE.get_or_init(|| HuffTrie::build(&WHITE_TERM, &WHITE_MAKEUP))
}

fn black_trie() -> &'static HuffTrie {
    static BLACK: OnceLock<HuffTrie> = OnceLock::new();
    BLACK.get_or_init(|| HuffTrie::build(&BLACK_TERM, &BLACK_MAKEUP))
}

fn decode_2d_mode(br: &mut BitReader<'_>) -> Option<Mode2D> {
    if br.read_bit()? == 1 {
        return Some(Mode2D::Vert(0));
    }
    if br.read_bit()? == 1 {
        return Some(if br.read_bit()? == 1 {
            Mode2D::Vert(1)
        } else {
            Mode2D::Vert(-1)
        });
    }
    if br.read_bit()? == 1 {
        return Some(Mode2D::Horizontal);
    }
    if br.read_bit()? == 1 {
        return Some(Mode2D::Pass);
    }
    if br.read_bit()? == 1 {
        return Some(if br.read_bit()? == 1 {
            Mode2D::Vert(2)
        } else {
            Mode2D::Vert(-2)
        });
    }
    if br.read_bit()? == 1 {
        return Some(if br.read_bit()? == 1 {
            Mode2D::Vert(3)
        } else {
            Mode2D::Vert(-3)
        });
    }
    // At least 6 zeros seen (`000000`).
    if br.read_bit()? == 1 {
        // `0000001`: uncompressed escape is `0000001111`.
        let b1 = br.read_bit()?;
        let b2 = br.read_bit()?;
        let b3 = br.read_bit()?;
        return if b1 == 1 && b2 == 1 && b3 == 1 {
            Some(Mode2D::Uncompressed)
        } else {
            None
        };
    }
    // 7+ zeros: consume remaining zeros up to `1` to recognize EOL (`>= 11` zeros + `1`).
    let mut zeros = 7_u32;
    loop {
        let b = br.read_bit()?;
        if b == 0 {
            zeros = zeros.saturating_add(1);
        } else {
            return if zeros >= 11 {
                Some(Mode2D::Eol)
            } else {
                None
            };
        }
    }
}

// =============================================================================
// Bitstream reader & writer
// =============================================================================

struct BitReader<'a> {
    data: &'a [u8],
    byte_idx: usize,
    bit_pos: u8, // 0..8 bits remaining in `cur_byte`, shifted MSB-first
    cur_byte: u8,
    lsb_first: bool,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8], lsb_first: bool) -> Self {
        Self {
            data,
            byte_idx: 0,
            bit_pos: 0,
            cur_byte: 0,
            lsb_first,
        }
    }

    #[inline]
    fn read_bit(&mut self) -> Option<u8> {
        if self.bit_pos == 0 {
            let raw = *self.data.get(self.byte_idx)?;
            self.byte_idx += 1;
            self.cur_byte = if self.lsb_first {
                BIT_REV_TABLE[usize::from(raw)]
            } else {
                raw
            };
            self.bit_pos = 8;
        }
        self.bit_pos -= 1;
        Some((self.cur_byte >> self.bit_pos) & 1)
    }

    fn align_to_bytes(&mut self, align: usize) {
        self.bit_pos = 0;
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
            let Some(b) = self.read_bit() else {
                return Err(());
            };
            if b == 0 {
                zeros = zeros.saturating_add(1);
            } else if zeros >= 11 {
                return Ok(clean);
            } else {
                clean = false;
                zeros = 0;
            }
        }
    }
}

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    tracker: &'a mut AllocTracker,
    acc: u8,
    bits_used: u8,
    start_len: usize,
}

impl<'a> BitWriter<'a> {
    fn new(out: &'a mut Vec<u8>, tracker: &'a mut AllocTracker) -> Self {
        let start_len = out.len();
        Self {
            out,
            tracker,
            acc: 0,
            bits_used: 0,
            start_len,
        }
    }

    fn write_bits(&mut self, bits: u16, len: u8) -> TiffResult<()> {
        const MOD: &str = "ccitt_encode";
        for shift in (0..len).rev() {
            let bit = ((bits >> shift) & 1) as u8;
            self.acc = (self.acc << 1) | bit;
            self.bits_used += 1;
            if self.bits_used == 8 {
                self.tracker.try_reserve_vec(self.out, 1, MOD)?;
                self.out.push(self.acc);
                self.acc = 0;
                self.bits_used = 0;
            }
        }
        Ok(())
    }

    fn write_eol(&mut self, fill_bits: bool) -> TiffResult<()> {
        if fill_bits {
            // Pad with 0 bits so the 12-bit EOL ends on a byte boundary.
            let rem = (usize::from(self.bits_used) + 12) & 7;
            if rem != 0 {
                self.write_bits(0, (8 - rem) as u8)?;
            }
        }
        self.write_bits(0x01, 12)
    }

    fn flush_align(&mut self, align: usize) -> TiffResult<()> {
        const MOD: &str = "ccitt_encode";
        if self.bits_used > 0 {
            let pad = 8 - self.bits_used;
            self.acc <<= pad;
            self.tracker.try_reserve_vec(self.out, 1, MOD)?;
            self.out.push(self.acc);
            self.acc = 0;
            self.bits_used = 0;
        }
        if align == 2 && ((self.out.len() - self.start_len) & 1) != 0 {
            self.tracker.try_reserve_vec(self.out, 1, MOD)?;
            self.out.push(0);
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

fn find_run_end(row: &[u8], start: usize, width: usize, color: bool) -> usize {
    let mut x = start;
    while x < width && get_pixel(row, x) == color {
        x += 1;
    }
    x
}

/// Finds `b1`: the first changing pixel on `ref_row` strictly to the right of `a0` whose color
/// is opposite to `a0`'s color (`!cur_color`). Returns `width` if none exists.
fn find_b1(ref_row: &[u8], a0: isize, width: usize, cur_color: bool) -> usize {
    let target = !cur_color;
    let mut x = if a0 < 0 { 0 } else { (a0 + 1) as usize };
    if x >= width {
        return width;
    }
    // Check if `x` itself is a changing pixel (from pixel `x-1`, where `x=0` is preceded by white `false`).
    let prev = if x == 0 { false } else { get_pixel(ref_row, x - 1) };
    if prev != target && get_pixel(ref_row, x) == target {
        return x;
    }
    // Advance past any run of `target` first so we land on a true transition to `target`.
    if get_pixel(ref_row, x) == target {
        while x < width && get_pixel(ref_row, x) == target {
            x += 1;
        }
    }
    while x < width && get_pixel(ref_row, x) != target {
        x += 1;
    }
    x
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
        let code = if run <= 1728 {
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
    cfg.validate()?;
    if width == 0 {
        return Err(ccitt_err(cfg.scheme, "CCITT image width must be non-zero"));
    }
    let w = width as usize;
    let row_bytes = w.div_ceil(8);
    let total_u64 = (row_bytes as u64) * u64::from(rows);
    if (input.len() as u64) < total_u64 {
        return Err(ccitt_err(
            cfg.scheme,
            format!(
                "CCITT input buffer too small: need {total_u64} bytes, got {}",
                input.len()
            ),
        ));
    }
    if rows == 0 {
        return Ok(());
    }

    let white_ref = vec![0_u8; row_bytes];
    let has_eol = cfg.has_eol();
    let fill_bits = cfg.fill_bits();
    let align = cfg.row_alignment();
    let lsb_first = cfg.fill_order == FILLORDER_LSB2MSB;
    let is_g3_2d = cfg.is_g3_2d();
    let k = cfg.g3_2d_k.max(1);

    let mut bw = BitWriter::new(out, tracker);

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

    if cfg.scheme == COMPRESSION_CCITTFAX4 {
        // EOFB: 2 consecutive EOLs
        bw.write_eol(false)?;
        bw.write_eol(false)?;
    } else if cfg.scheme == COMPRESSION_CCITTFAX3 && (cfg.fax_mode & FAXMODE_NORTC) == 0 {
        // Match upstream LibTIFF (`Fax3PostEncode` + `Fax3Close`): flush partial scanline byte,
        // then write 6 RTC EOLs (13-bit EOL+1 in G3-2D, or 12-bit EOL + 0x00 flush byte in 1D).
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

    bw.finish(lsb_first)
}

// =============================================================================
// 1D, 2D & Uncompressed Decode with graceful error recovery
// =============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowDecodeOutcome {
    Ok,
    PrematureEol,
    Error,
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
            return RowDecodeOutcome::Error;
        };
        if bit == 0 {
            zeros = zeros.saturating_add(1);
            if zeros > 11 {
                return RowDecodeOutcome::PrematureEol;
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
                return RowDecodeOutcome::Error;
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
    let trie = if black { black_trie() } else { white_trie() };
    let mut total = 0_usize;
    loop {
        let Some(sym) = trie.decode_sym(br) else {
            return RowDecodeOutcome::Error;
        };
        match sym {
            Sym::Eol => return RowDecodeOutcome::PrematureEol,
            Sym::Run { len, is_makeup } => {
                total = total.saturating_add(usize::from(len));
                if *x + total > width {
                    return RowDecodeOutcome::Error;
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
        let Some(mode) = decode_2d_mode(br) else {
            return RowDecodeOutcome::Error;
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
                let target = (b1 as isize) + isize::from(delta);
                if target < (x as isize) || target > (width as isize) {
                    return RowDecodeOutcome::Error;
                }
                let a1 = target as usize;
                fill_run(row, x, a1, cur_color);
                x = a1;
                a0 = a1 as isize;
                cur_color = !cur_color;
            }
            Mode2D::Horizontal => {
                if decode_huff_run(br, cur_color, row, &mut x, width) != RowDecodeOutcome::Ok {
                    return RowDecodeOutcome::Error;
                }
                if decode_huff_run(br, !cur_color, row, &mut x, width) != RowDecodeOutcome::Ok {
                    return RowDecodeOutcome::Error;
                }
                a0 = x as isize;
            }
            Mode2D::Uncompressed => {
                if !uncomp_allowed {
                    return RowDecodeOutcome::Error;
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

/// Decodes `rows` scanlines (`width` pixels per row) of CCITT compressed bilevel data into `out`,
/// updating `cfg.bad_fax_lines`, `cfg.clean_fax_data`, and `cfg.consecutive_bad_fax_lines` on
/// noisy or truncated fax lines without panicking or indexing out of bounds.
pub fn decode_ccitt(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
    cfg: &mut CcittConfig,
) -> TiffResult<usize> {
    cfg.validate()?;
    if width == 0 {
        return Err(ccitt_err(cfg.scheme, "CCITT image width must be non-zero"));
    }
    let w = width as usize;
    let row_bytes = w.div_ceil(8);
    let total_u64 = (row_bytes as u64) * u64::from(rows);
    if (out.len() as u64) < total_u64 {
        return Err(ccitt_err(
            cfg.scheme,
            format!(
                "CCITT output buffer too small: need {total_u64} bytes, got {}",
                out.len()
            ),
        ));
    }
    let total_bytes = total_u64 as usize;

    cfg.bad_fax_lines = 0;
    cfg.consecutive_bad_fax_lines = 0;
    cfg.clean_fax_data = CLEANFAXDATA_CLEAN;
    if rows == 0 {
        return Ok(0);
    }

    let has_eol = cfg.has_eol();
    let align = cfg.row_alignment();
    let lsb_first = cfg.fill_order == FILLORDER_LSB2MSB;
    let is_g3_2d = cfg.is_g3_2d();
    let is_g4 = cfg.scheme == COMPRESSION_CCITTFAX4;
    let uncomp_allowed = cfg.uncompressed_allowed();

    let mut br = BitReader::new(input, lsb_first);
    let mut prev_row = vec![0_u8; row_bytes];
    let mut cur_consecutive = 0_u32;

    for r in 0..(rows as usize) {
        let cur_row = &mut out[r * row_bytes..(r + 1) * row_bytes];
        cur_row.fill(0);

        let mut line_ok = true;
        if has_eol {
            match br.sync_eol() {
                Ok(clean) => {
                    if !clean && r == 0 {
                        // Skipped non-zero garbage before initial EOL.
                        line_ok = false;
                    }
                }
                Err(()) => {
                    // Stream exhausted before EOL for this row: regenerate from previous row.
                    cur_row.copy_from_slice(&prev_row);
                    cfg.bad_fax_lines = cfg.bad_fax_lines.saturating_add(1);
                    cur_consecutive = cur_consecutive.saturating_add(1);
                    cfg.consecutive_bad_fax_lines =
                        cfg.consecutive_bad_fax_lines.max(cur_consecutive);
                    cfg.clean_fax_data = CLEANFAXDATA_REGENERATED;
                    continue;
                }
            }
        }

        let outcome = if is_g4 {
            decode_2d_row(&mut br, cur_row, &prev_row, w, uncomp_allowed)
        } else if is_g3_2d {
            match br.read_bit() {
                Some(1) => decode_1d_row(&mut br, cur_row, w),
                Some(_) => decode_2d_row(&mut br, cur_row, &prev_row, w, uncomp_allowed),
                None => RowDecodeOutcome::Error,
            }
        } else {
            decode_1d_row(&mut br, cur_row, w)
        };

        if outcome != RowDecodeOutcome::Ok {
            line_ok = false;
        }

        if !line_ok {
            cur_row.copy_from_slice(&prev_row);
            cfg.bad_fax_lines = cfg.bad_fax_lines.saturating_add(1);
            cur_consecutive = cur_consecutive.saturating_add(1);
            cfg.consecutive_bad_fax_lines = cfg.consecutive_bad_fax_lines.max(cur_consecutive);
            cfg.clean_fax_data = if has_eol {
                CLEANFAXDATA_REGENERATED
            } else {
                CLEANFAXDATA_UNCLEAN
            };
        } else {
            cur_consecutive = 0;
            prev_row.copy_from_slice(cur_row);
        }

        if align > 0 {
            br.align_to_bytes(align);
        }
    }

    Ok(total_bytes)
}

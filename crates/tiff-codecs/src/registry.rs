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

//! Codec trait wrappers for Wave 3A compression schemes and the thread-safe
//! [`CodecRegistry`] (`TIFFRegisterCODEC` / `TIFFFindCODEC` / `TIFFGetConfiguredCODECs`).

#![deny(unsafe_code)]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    CLEANFAXDATA_CLEAN, CLEANFAXDATA_REGENERATED, CLEANFAXDATA_UNCLEAN, COMPRESSION_CCITTFAX3,
    COMPRESSION_CCITTFAX4, COMPRESSION_CCITTRLE, COMPRESSION_CCITTRLEW, COMPRESSION_LZW,
    COMPRESSION_NEXT, COMPRESSION_NONE, COMPRESSION_PACKBITS, COMPRESSION_PIXARLOG,
    COMPRESSION_SGILOG, COMPRESSION_SGILOG24, COMPRESSION_THUNDERSCAN, FILLORDER_LSB2MSB,
    FILLORDER_MSB2LSB, GROUP3OPT_2DENCODING, GROUP3OPT_FILLBITS, GROUP3OPT_UNCOMPRESSED,
    GROUP4OPT_UNCOMPRESSED, PHOTOMETRIC_LOGL, PHOTOMETRIC_LOGLUV, PHOTOMETRIC_MINISBLACK,
    PHOTOMETRIC_MINISWHITE, PLANARCONFIG_CONTIG, PREDICTOR_HORIZONTAL, PREDICTOR_NONE,
    SAMPLEFORMAT_IEEEFP, SAMPLEFORMAT_INT, SAMPLEFORMAT_UINT, TIFFTAG_BADFAXLINES,
    TIFFTAG_CLEANFAXDATA, TIFFTAG_CONSECUTIVEBADFAXLINES, TIFFTAG_FAXMODE, TIFFTAG_GROUP3OPTIONS,
    TIFFTAG_GROUP4OPTIONS, TIFFTAG_PIXARLOGDATAFMT, TIFFTAG_PIXARLOGQUALITY, TIFFTAG_PREDICTOR,
    TIFFTAG_SGILOGDATAFMT, TIFFTAG_SGILOGENCODE, TIFFTAG_ZIPQUALITY,
};
use tiff_io::codec_hooks::{
    CodecDirSnapshot, CodecFactory, CodecFieldVal, CodecHooks, CodecInfo, CodecIoContext,
};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::ccitt::{decode_ccitt, encode_ccitt, CcittConfig};
use crate::codec::{ChunkInfo, CodecHooksAdapter, CompressionCodec};
use crate::dump::DumpCodec;
use crate::logluv::{decode_sgilog, encode_sgilog, SgiLogConfig, SgiLogDataFmt};
use crate::lzw::LzwCodec;
use crate::next::decode_next;
use crate::packbits::PackBitsCodec;
use crate::pixarlog::{decode_pixarlog, encode_pixarlog, PixarLogConfig, PixarLogDataFmt};
use crate::thunderscan::decode_thunderscan;

#[cfg(test)]
#[path = "registry_tests.rs"]
mod registry_tests;

const fn host_is_big_endian() -> bool {
    cfg!(target_endian = "big")
}

fn apply_tracked_field(flag: &mut bool, res: TiffResult<bool>) -> TiffResult<bool> {
    let handled = res?;
    if handled {
        *flag = true;
    }
    Ok(handled)
}

fn check_out_capacity(
    scheme: u16,
    label: &str,
    out_len: usize,
    expected_decoded_bytes: usize,
) -> TiffResult<()> {
    if expected_decoded_bytes > 0 && out_len < expected_decoded_bytes {
        return Err(TiffError::Codec {
            scheme,
            message: format!(
                "{label}: Output buffer {out_len} smaller than expected {expected_decoded_bytes} bytes"
            ),
        });
    }
    Ok(())
}

// =============================================================================
// CCITT Group 3 / Group 4 / RLE / RLEW Wrapper
// =============================================================================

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
            let mut desc = String::from("  Group 3 Options:");
            if (opts & GROUP3OPT_2DENCODING) != 0 {
                desc.push_str(" 2-d encoding");
            }
            if (opts & GROUP3OPT_UNCOMPRESSED) != 0 {
                desc.push_str(" uncompressed data");
            }
            if (opts & GROUP3OPT_FILLBITS) != 0 {
                desc.push_str(" EOL padding");
            }
            writeln!(out, "{desc} ({opts} = 0x{opts:x})")?;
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
            let desc = match self.config.clean_fax_data {
                CLEANFAXDATA_CLEAN => "clean",
                CLEANFAXDATA_REGENERATED => "regenerated",
                CLEANFAXDATA_UNCLEAN => "unclean",
                _ => "unknown",
            };
            writeln!(
                out,
                "  Clean Fax Data: {desc} ({})",
                self.config.clean_fax_data
            )?;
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
        _tracker: &mut AllocTracker,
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
        let n = decode_ccitt(input, out, chunk.width, chunk.rows, &mut self.config)?;
        if self.config.bad_fax_lines > 0 || self.config.clean_fax_data != CLEANFAXDATA_CLEAN {
            self.has_bad_fax_lines = true;
            self.has_clean_fax_data = true;
            self.has_consecutive_bad_fax_lines = true;
        }
        Ok(n)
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
        encode_ccitt(input, out, chunk.width, chunk.rows, &self.config, tracker)
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

// =============================================================================
// ThunderScan & NeXT Decode-Only Wrappers
// =============================================================================

/// [`CompressionCodec`] implementation wrapping the ThunderScan 4-bit grayscale decoder
/// (`COMPRESSION_THUNDERSCAN = 32809`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThunderScanCodec;

impl CompressionCodec for ThunderScanCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_THUNDERSCAN
    }

    fn name(&self) -> &str {
        "ThunderScan"
    }

    fn can_encode(&self) -> bool {
        false
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        if dir.bits_per_sample != 4 {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_THUNDERSCAN,
                message: format!(
                    "ThunderScan requires 4 bits per sample, got {}",
                    dir.bits_per_sample
                ),
            });
        }
        Ok(())
    }

    fn setup_encode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Err(TiffError::Unsupported(
            "ThunderScan encoding is not supported".into(),
        ))
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        if chunk.bits_per_sample != 4 {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_THUNDERSCAN,
                message: format!(
                    "ThunderScan requires 4 bits per sample, got {}",
                    chunk.bits_per_sample
                ),
            });
        }
        check_out_capacity(
            COMPRESSION_THUNDERSCAN,
            "ThunderScan",
            out.len(),
            chunk.expected_decoded_bytes,
        )?;
        decode_thunderscan(input, out, chunk.width, chunk.rows)
    }

    fn encode_chunk(
        &mut self,
        _input: &[u8],
        _out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        Err(TiffError::Unsupported(
            "ThunderScan encoding is not supported".into(),
        ))
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(*self)
    }
}

/// [`CompressionCodec`] implementation wrapping the NeXT 2-bit grayscale decoder
/// (`COMPRESSION_NEXT = 32766`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NextCodec;

impl CompressionCodec for NextCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_NEXT
    }

    fn name(&self) -> &str {
        "NeXT"
    }

    fn can_encode(&self) -> bool {
        false
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        if dir.bits_per_sample != 2 {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_NEXT,
                message: format!(
                    "NeXT requires 2 bits per sample, got {}",
                    dir.bits_per_sample
                ),
            });
        }
        Ok(())
    }

    fn setup_encode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Err(TiffError::Unsupported(
            "NeXT encoding is not supported".into(),
        ))
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        if chunk.bits_per_sample != 2 {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_NEXT,
                message: format!(
                    "NeXT requires 2 bits per sample, got {}",
                    chunk.bits_per_sample
                ),
            });
        }
        check_out_capacity(
            COMPRESSION_NEXT,
            "NeXT",
            out.len(),
            chunk.expected_decoded_bytes,
        )?;
        decode_next(input, out, chunk.width, chunk.rows)
    }

    fn encode_chunk(
        &mut self,
        _input: &[u8],
        _out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        Err(TiffError::Unsupported(
            "NeXT encoding is not supported".into(),
        ))
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(*self)
    }
}

// =============================================================================
// SGI LogL / LogLuv Wrapper
// =============================================================================

/// [`CompressionCodec`] implementation wrapping SGI LogL / LogLuv (`COMPRESSION_SGILOG` and
/// `COMPRESSION_SGILOG24`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SgiLogCodec {
    config: SgiLogConfig,
    data_fmt_explicit: bool,
    encode_mode_explicit: bool,
}

impl SgiLogCodec {
    /// Creates an [`SgiLogCodec`] for `COMPRESSION_SGILOG` or `COMPRESSION_SGILOG24`.
    pub fn new(scheme: u16) -> TiffResult<Self> {
        if !matches!(scheme, COMPRESSION_SGILOG | COMPRESSION_SGILOG24) {
            return Err(TiffError::Codec {
                scheme,
                message: format!("Unsupported SGILog compression scheme {scheme}"),
            });
        }
        Ok(Self {
            config: SgiLogConfig::new(scheme, PHOTOMETRIC_LOGLUV)
                .with_big_endian(host_is_big_endian()),
            data_fmt_explicit: false,
            encode_mode_explicit: false,
        })
    }

    /// Creates a `COMPRESSION_SGILOG` (32-bit RLE) codec.
    pub fn log32() -> Self {
        Self {
            config: SgiLogConfig::new(COMPRESSION_SGILOG, PHOTOMETRIC_LOGLUV)
                .with_big_endian(host_is_big_endian()),
            data_fmt_explicit: false,
            encode_mode_explicit: false,
        }
    }

    /// Creates a `COMPRESSION_SGILOG24` (24-bit packed) codec.
    pub fn log24() -> Self {
        Self {
            config: SgiLogConfig::new(COMPRESSION_SGILOG24, PHOTOMETRIC_LOGLUV)
                .with_big_endian(host_is_big_endian()),
            data_fmt_explicit: false,
            encode_mode_explicit: false,
        }
    }

    /// Returns a shared reference to the underlying [`SgiLogConfig`].
    pub const fn config(&self) -> &SgiLogConfig {
        &self.config
    }

    fn infer_data_fmt_from_dir(dir: &CodecDirSnapshot) -> SgiLogDataFmt {
        if dir.sample_format == SAMPLEFORMAT_IEEEFP {
            SgiLogDataFmt::Float
        } else if dir.bits_per_sample == 32 && dir.sample_format == SAMPLEFORMAT_UINT {
            SgiLogDataFmt::Raw
        } else if dir.bits_per_sample == 32 {
            SgiLogDataFmt::Float
        } else if dir.bits_per_sample == 8 {
            SgiLogDataFmt::Bit8
        } else {
            // SGILog IFD tags on disk store 16-bit signed data by default (`SGILOGDATAFMT_16BIT`).
            SgiLogDataFmt::Bit16
        }
    }

    fn validate_dir(&mut self, dir: &CodecDirSnapshot, is_encode: bool) -> TiffResult<()> {
        if !matches!(dir.photometric, PHOTOMETRIC_LOGL | PHOTOMETRIC_LOGLUV) {
            return Err(TiffError::Codec {
                scheme: self.config.scheme,
                message: format!(
                    "Inappropriate PhotometricInterpretation {} for {}",
                    dir.photometric,
                    self.name()
                ),
            });
        }
        if dir.planar_config != PLANARCONFIG_CONTIG {
            return Err(TiffError::Codec {
                scheme: self.config.scheme,
                message: "SGILog requires PlanarConfig = CONTIG".into(),
            });
        }
        let expected_spp = if dir.photometric == PHOTOMETRIC_LOGL {
            1
        } else {
            3
        };
        if dir.samples_per_pixel != expected_spp {
            return Err(TiffError::Codec {
                scheme: self.config.scheme,
                message: format!(
                    "SGILog expected SamplesPerPixel = {expected_spp} for photometric {}, got {}",
                    dir.photometric, dir.samples_per_pixel
                ),
            });
        }
        self.config.photometric = dir.photometric;
        if !self.data_fmt_explicit {
            self.config.data_fmt = Self::infer_data_fmt_from_dir(dir);
        }
        self.config.user_bytes_per_pixel(is_encode)?;
        Ok(())
    }
}

impl CompressionCodec for SgiLogCodec {
    fn scheme(&self) -> u16 {
        self.config.scheme
    }

    fn name(&self) -> &str {
        if self.config.scheme == COMPRESSION_SGILOG24 {
            "SGILog24"
        } else {
            "SGILog"
        }
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(self.config.scheme)
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.validate_dir(dir, false)
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir, true)
    }

    fn fixup_tags(
        &mut self,
        dir: &mut CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        if dir.read_mode {
            if !self.data_fmt_explicit {
                self.config.data_fmt = Self::infer_data_fmt_from_dir(dir);
            }
            if matches!(dir.photometric, PHOTOMETRIC_LOGL | PHOTOMETRIC_LOGLUV) {
                self.config.photometric = dir.photometric;
            }
        } else {
            // Canonical LibTIFF on-disk representation for SGILog/SGILog24 is 16-bit signed integer.
            dir.bits_per_sample = 16;
            dir.sample_format = SAMPLEFORMAT_INT;
        }
        Ok(())
    }

    fn pre_decode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir, false)
    }

    fn pre_encode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir, true)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_SGILOGDATAFMT => apply_tracked_field(
                &mut self.data_fmt_explicit,
                self.config.vset_field(tag, &val),
            ),
            TIFFTAG_SGILOGENCODE => apply_tracked_field(
                &mut self.encode_mode_explicit,
                self.config.vset_field(tag, &val),
            ),
            _ => Ok(false),
        }
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        self.config.vget_field(tag)
    }

    fn print_dir(&self, out: &mut dyn fmt::Write, _flags: u32) -> fmt::Result {
        if self.data_fmt_explicit {
            writeln!(out, "  SGILog Data Format: {:?}", self.config.data_fmt)?;
        }
        if self.encode_mode_explicit {
            writeln!(out, "  SGILog Encode Mode: {:?}", self.config.encode_mode)?;
        }
        Ok(())
    }

    fn cleanup(&mut self) {
        self.config = SgiLogConfig::new(self.config.scheme, PHOTOMETRIC_LOGLUV)
            .with_big_endian(host_is_big_endian());
        self.data_fmt_explicit = false;
        self.encode_mode_explicit = false;
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        check_out_capacity(
            self.config.scheme,
            self.name(),
            out.len(),
            chunk.expected_decoded_bytes,
        )?;
        self.config.photometric = chunk.photometric;
        decode_sgilog(input, out, chunk.width, chunk.rows, &self.config, tracker)
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        self.config.photometric = chunk.photometric;
        encode_sgilog(input, out, chunk.width, chunk.rows, &self.config, tracker)
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

// =============================================================================
// PixarLog Wrapper
// =============================================================================

/// [`CompressionCodec`] implementation wrapping Pixar companded 11-bit logarithmic compression
/// (`COMPRESSION_PIXARLOG = 32909`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PixarLogCodec {
    config: PixarLogConfig,
    data_fmt_explicit: bool,
    predictor_explicit: bool,
}

impl PixarLogCodec {
    /// Creates a [`PixarLogCodec`] configured for host endianness.
    pub fn new() -> Self {
        Self {
            config: PixarLogConfig::new().with_big_endian(host_is_big_endian()),
            data_fmt_explicit: false,
            predictor_explicit: false,
        }
    }

    /// Returns a shared reference to the underlying [`PixarLogConfig`].
    pub const fn config(&self) -> &PixarLogConfig {
        &self.config
    }

    fn infer_data_fmt_from_dir(dir: &CodecDirSnapshot) -> PixarLogDataFmt {
        if dir.sample_format == SAMPLEFORMAT_IEEEFP || dir.bits_per_sample == 32 {
            PixarLogDataFmt::Float
        } else if dir.bits_per_sample == 16 {
            PixarLogDataFmt::Bit16
        } else {
            PixarLogDataFmt::Bit8
        }
    }

    fn validate_dir(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        if !self.predictor_explicit {
            if !matches!(dir.predictor, PREDICTOR_NONE | PREDICTOR_HORIZONTAL) {
                return Err(TiffError::Codec {
                    scheme: COMPRESSION_PIXARLOG,
                    message: format!(
                        "Unsupported PixarLog Predictor {} (expected 1 or 2)",
                        dir.predictor
                    ),
                });
            }
            self.config.predictor = dir.predictor;
        }
        if !self.data_fmt_explicit {
            self.config.data_fmt = Self::infer_data_fmt_from_dir(dir);
        }
        Ok(())
    }
}

impl CompressionCodec for PixarLogCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_PIXARLOG
    }

    fn name(&self) -> &str {
        "PixarLog"
    }

    fn supports_predictor(&self) -> bool {
        true
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_PIXARLOG)
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.validate_dir(dir)
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir)
    }

    fn fixup_tags(
        &mut self,
        dir: &mut CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        if !dir.read_mode {
            // Match upstream LibTIFF `tif_pixarlog.c`: IFD stores 8-bit uint representation.
            dir.bits_per_sample = 8;
            dir.sample_format = SAMPLEFORMAT_UINT;
        }
        Ok(())
    }

    fn pre_decode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir)
    }

    fn pre_encode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir(dir)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_PIXARLOGDATAFMT => apply_tracked_field(
                &mut self.data_fmt_explicit,
                self.config.vset_field(tag, &val),
            ),
            TIFFTAG_ZIPQUALITY | TIFFTAG_PIXARLOGQUALITY => self.config.vset_field(tag, &val),
            TIFFTAG_PREDICTOR => {
                let norm = match val {
                    CodecFieldVal::U32(v) => {
                        let v16 = u16::try_from(v).map_err(|_| TiffError::InvalidTagValue {
                            tag,
                            message: format!("Predictor value {v} out of u16 range"),
                        })?;
                        CodecFieldVal::U16(v16)
                    }
                    other => other,
                };
                apply_tracked_field(
                    &mut self.predictor_explicit,
                    self.config.vset_field(tag, &norm),
                )
            }
            _ => Ok(false),
        }
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_PREDICTOR if !self.predictor_explicit => None,
            _ => self.config.vget_field(tag),
        }
    }

    fn print_dir(&self, out: &mut dyn fmt::Write, _flags: u32) -> fmt::Result {
        if self.data_fmt_explicit {
            writeln!(out, "  PixarLog Data Format: {:?}", self.config.data_fmt)?;
        }
        Ok(())
    }

    fn cleanup(&mut self) {
        self.config = PixarLogConfig::new().with_big_endian(host_is_big_endian());
        self.data_fmt_explicit = false;
        self.predictor_explicit = false;
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        check_out_capacity(
            COMPRESSION_PIXARLOG,
            "PixarLog",
            out.len(),
            chunk.expected_decoded_bytes,
        )?;
        let stride = chunk.effective_stride() as u16;
        decode_pixarlog(
            input,
            out,
            chunk.width,
            chunk.rows,
            stride,
            &self.config,
            tracker,
        )
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let stride = chunk.effective_stride() as u16;
        encode_pixarlog(
            input,
            out,
            chunk.width,
            chunk.rows,
            stride,
            &self.config,
            tracker,
        )
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

// =============================================================================
// CodecRegistry & CodecFactory
// =============================================================================

type CodecBuilder = Arc<dyn Fn() -> Box<dyn CompressionCodec> + Send + Sync>;

#[derive(Clone)]
struct RegistryEntry {
    info: CodecInfo,
    builder: Option<CodecBuilder>,
}

/// Shared, thread-safe registry mapping TIFF `COMPRESSION_*` schemes to [`CompressionCodec`]
/// constructors and [`CodecHooks`] factories.
///
/// Cloning [`CodecRegistry`] yields a shared handle backed by the same underlying table
/// (see [`RegistryRef`]), enabling dynamic codec registration (`TIFFRegisterCODEC`) across both
/// `tiff-io` [`TiffDocument`](tiff_io::directory::TiffDocument) instances and [`TiffPipeline`](crate::pipeline::TiffPipeline).
#[derive(Clone)]
pub struct CodecRegistry {
    inner: Arc<RwLock<BTreeMap<u16, RegistryEntry>>>,
}

/// Shared handle alias for [`CodecRegistry`] reflecting reference-counted thread-safe cloning.
pub type RegistryRef = CodecRegistry;

impl fmt::Debug for CodecRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let codecs = self.configured_codecs();
        f.debug_struct("CodecRegistry")
            .field("configured_count", &codecs.len())
            .finish()
    }
}

impl Default for CodecRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CodecRegistry {
    /// Creates an independent [`CodecRegistry`] pre-populated with all built-in LibTIFF codecs.
    pub fn new() -> Self {
        let reg = Self::empty();
        reg.register_builtins();
        reg
    }

    /// Creates an independent empty [`CodecRegistry`] with zero registered schemes.
    pub fn empty() -> Self {
        Self {
            inner: Arc::new(RwLock::new(BTreeMap::new())),
        }
    }

    /// Returns a reference to the process-wide default [`CodecRegistry`] initialized with all
    /// built-in codecs (`OnceLock`).
    pub fn default_registry() -> &'static CodecRegistry {
        static DEFAULT_REG: OnceLock<CodecRegistry> = OnceLock::new();
        DEFAULT_REG.get_or_init(Self::new)
    }

    /// Clones a shared [`RegistryRef`] handle pointing at the same underlying registry table.
    pub fn clone_ref(&self) -> RegistryRef {
        self.clone()
    }

    /// Boxes this registry handle as a [`CodecFactory`] trait object for `tiff-io`.
    pub fn as_factory(&self) -> Arc<dyn CodecFactory> {
        Arc::new(self.clone())
    }

    fn register_builtins(&self) {
        self.register_builder(COMPRESSION_NONE, "None", || Box::new(DumpCodec));
        self.register_builder(COMPRESSION_CCITTRLE, "CCITT RLE", || {
            Box::new(CcittCodec::rle())
        });
        self.register_builder(COMPRESSION_CCITTFAX3, "CCITT Group 3", || {
            Box::new(CcittCodec::fax3())
        });
        self.register_builder(COMPRESSION_CCITTFAX4, "CCITT Group 4", || {
            Box::new(CcittCodec::fax4())
        });
        self.register_builder(COMPRESSION_LZW, "LZW", || Box::new(LzwCodec::new()));
        self.register_builder(COMPRESSION_NEXT, "NeXT", || Box::new(NextCodec));
        self.register_builder(COMPRESSION_CCITTRLEW, "CCITT RLE/W", || {
            Box::new(CcittCodec::rlew())
        });
        self.register_builder(COMPRESSION_PACKBITS, "PackBits", || Box::new(PackBitsCodec));
        self.register_builder(COMPRESSION_THUNDERSCAN, "ThunderScan", || {
            Box::new(ThunderScanCodec)
        });
        self.register_builder(COMPRESSION_PIXARLOG, "PixarLog", || {
            Box::new(PixarLogCodec::new())
        });
        self.register_builder(COMPRESSION_SGILOG, "SGILog", || {
            Box::new(SgiLogCodec::log32())
        });
        self.register_builder(COMPRESSION_SGILOG24, "SGILog24", || {
            Box::new(SgiLogCodec::log24())
        });
    }

    /// Registers an active codec prototype instance (`TIFFRegisterCODEC`), returning any prior
    /// entry metadata replaced at the same scheme ID.
    pub fn register_codec(&self, codec: Box<dyn CompressionCodec>) -> Option<CodecInfo> {
        let scheme = codec.scheme();
        let name: Cow<'static, str> = Cow::Owned(codec.name().to_owned());
        let proto = Mutex::new(codec);
        self.register_builder(scheme, name, move || {
            let guard = proto.lock().unwrap_or_else(PoisonError::into_inner);
            guard.clone_codec()
        })
    }

    /// Registers a lock-free constructor closure for `scheme` and `name`.
    pub fn register_builder<F>(
        &self,
        scheme: u16,
        name: impl Into<Cow<'static, str>>,
        builder: F,
    ) -> Option<CodecInfo>
    where
        F: Fn() -> Box<dyn CompressionCodec> + Send + Sync + 'static,
    {
        let entry = RegistryEntry {
            info: CodecInfo {
                name: name.into(),
                scheme,
                is_configured: true,
            },
            builder: Some(Arc::new(builder)),
        };
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        map.insert(scheme, entry).map(|old| old.info)
    }

    /// Registers an unconfigured codec entry (`is_configured == false`) for scheme discovery.
    pub fn register_unconfigured(
        &self,
        scheme: u16,
        name: impl Into<Cow<'static, str>>,
    ) -> Option<CodecInfo> {
        let entry = RegistryEntry {
            info: CodecInfo {
                name: name.into(),
                scheme,
                is_configured: false,
            },
            builder: None,
        };
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        map.insert(scheme, entry).map(|old| old.info)
    }

    /// Removes `scheme` from the registry (`TIFFUnRegisterCODEC`), returning the removed metadata.
    pub fn unregister_codec(&self, scheme: u16) -> Option<CodecInfo> {
        let mut map = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        map.remove(&scheme).map(|old| old.info)
    }

    /// Lists all actively configured codecs in ascending scheme order (`TIFFGetConfiguredCODECs`).
    pub fn configured_codecs(&self) -> Vec<CodecInfo> {
        let map = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        map.values()
            .filter(|e| e.info.is_configured)
            .map(|e| e.info.clone())
            .collect()
    }

    /// Instantiates a fresh [`CompressionCodec`] for `scheme`, returning `None` if unregistered or
    /// unconfigured.
    pub fn create_codec(&self, scheme: u16) -> Option<Box<dyn CompressionCodec>> {
        let builder = {
            let map = self.inner.read().unwrap_or_else(PoisonError::into_inner);
            map.get(&scheme)
                .filter(|e| e.info.is_configured)
                .and_then(|e| e.builder.clone())
        };
        builder.map(|f| f())
    }
}

impl CodecFactory for CodecRegistry {
    fn create_hooks(&self, scheme: u16) -> Option<Box<dyn CodecHooks>> {
        self.create_codec(scheme)
            .map(|codec| Box::new(CodecHooksAdapter::new(codec)) as Box<dyn CodecHooks>)
    }

    fn find_codec(&self, scheme: u16) -> Option<CodecInfo> {
        let map = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        map.get(&scheme).map(|e| e.info.clone())
    }
}

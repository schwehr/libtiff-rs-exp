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

//! ThunderScan 4-bit grayscale RLE decoder (`COMPRESSION_THUNDERSCAN = 32809`), matching
//! upstream LibTIFF `tif_thunder.c`.

#![deny(unsafe_code)]

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::COMPRESSION_THUNDERSCAN;
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecIoContext};

use crate::codec::{check_out_capacity, ChunkInfo, CompressionCodec};

#[cfg(test)]
#[path = "thunderscan_tests.rs"]
mod thunderscan_tests;

const THUNDER_DATA: u8 = 0x3f;
const THUNDER_CODE: u8 = 0xc0;
const THUNDER_RUN: u8 = 0x00;
const THUNDER_2BITDELTAS: u8 = 0x40;
const THUNDER_3BITDELTAS: u8 = 0x80;

const DELTA2_SKIP: u8 = 2;
const DELTA3_SKIP: u8 = 4;

const TWO_BIT_DELTAS: [i8; 4] = [0, 1, 0, -1];
const THREE_BIT_DELTAS: [i8; 8] = [0, 1, 2, 3, 0, -3, -2, -1];

fn thunder_err(msg: String) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_THUNDERSCAN,
        message: msg,
    }
}

/// Decodes `rows` scanlines of ThunderScan 4-bit compressed grayscale pixels (`width` pixels per
/// row, 2 pixels per byte MSB-nibble-first) into `out`, returning total bytes written.
pub fn decode_thunderscan(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
) -> TiffResult<usize> {
    if width == 0 {
        return Err(thunder_err("ThunderScan image width must be non-zero".to_owned()));
    }
    if rows == 0 {
        return Ok(0);
    }
    let row_bytes = (width as usize).div_ceil(2);
    let total_u64 = (row_bytes as u64) * u64::from(rows);
    if (out.len() as u64) < total_u64 {
        return Err(thunder_err(format!(
            "ThunderScan output buffer too small: need {total_u64} bytes, got {}",
            out.len()
        )));
    }
    let total_bytes = total_u64 as usize;

    let mut pos = 0usize;
    for r in 0..(rows as usize) {
        let start = r * row_bytes;
        decode_thunderscan_row(input, &mut pos, &mut out[start..start + row_bytes], width)?;
    }
    Ok(total_bytes)
}

/// Decodes a single scanline of `width` 4-bit pixels from `input[*pos..]` into `out_row`,
/// resetting odd-nibble byte packing cleanly at row end.
pub fn decode_thunderscan_row(
    input: &[u8],
    pos: &mut usize,
    out_row: &mut [u8],
    width: u32,
) -> TiffResult<()> {
    if width == 0 {
        return Err(thunder_err("ThunderScan row width must be non-zero".to_owned()));
    }
    let max_pixels = width as usize;
    let row_bytes = max_pixels.div_ceil(2);
    if out_row.len() < row_bytes {
        return Err(thunder_err(format!(
            "ThunderScan row buffer too small: need {row_bytes} bytes, got {}",
            out_row.len()
        )));
    }

    let mut state = RowPacker::new(out_row);

    while state.npixels < max_pixels {
        let b = *input.get(*pos).ok_or_else(|| {
            thunder_err(format!(
                "ThunderScan truncated input: decoded {} of {max_pixels} pixels",
                state.npixels
            ))
        })?;
        *pos += 1;

        match b & THUNDER_CODE {
            THUNDER_RUN => {
                let run = usize::from(b & THUNDER_DATA);
                if run > max_pixels - state.npixels {
                    return Err(thunder_err(format!(
                        "ThunderScan run overrun: {} > {max_pixels} pixels",
                        state.npixels.saturating_add(run)
                    )));
                }
                for _ in 0..run {
                    state.emit(state.last_pixel);
                }
            }
            THUNDER_2BITDELTAS => {
                for shift in [4_u8, 2, 0] {
                    let code = (b >> shift) & 0x03;
                    if code != DELTA2_SKIP && state.npixels < max_pixels {
                        let next = state
                            .last_pixel
                            .wrapping_add_signed(TWO_BIT_DELTAS[code as usize]);
                        state.emit(next);
                    }
                }
            }
            THUNDER_3BITDELTAS => {
                for shift in [3_u8, 0] {
                    let code = (b >> shift) & 0x07;
                    if code != DELTA3_SKIP && state.npixels < max_pixels {
                        let next = state
                            .last_pixel
                            .wrapping_add_signed(THREE_BIT_DELTAS[code as usize]);
                        state.emit(next);
                    }
                }
            }
            _ => {
                // THUNDER_RAW (0xc0): literal 4-bit sample in low nibble.
                state.emit(b & 0x0f);
            }
        }
    }

    state.finish_odd_nibble();
    Ok(())
}

struct RowPacker<'a> {
    out_row: &'a mut [u8],
    last_pixel: u8,
    pixel_acc: u8,
    npixels: usize,
}

impl<'a> RowPacker<'a> {
    fn new(out_row: &'a mut [u8]) -> Self {
        Self {
            out_row,
            last_pixel: 0,
            pixel_acc: 0,
            npixels: 0,
        }
    }

    fn emit(&mut self, val: u8) {
        self.last_pixel = val & 0x0f;
        if (self.npixels & 1) != 0 {
            self.out_row[self.npixels >> 1] = self.pixel_acc | self.last_pixel;
        } else {
            self.pixel_acc = self.last_pixel << 4;
        }
        self.npixels += 1;
    }

    fn finish_odd_nibble(&mut self) {
        if (self.npixels & 1) != 0 {
            self.out_row[self.npixels >> 1] = self.pixel_acc;
        }
    }
}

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
            return Err(thunder_err(format!(
                "ThunderScan requires 4 bits per sample, got {}",
                dir.bits_per_sample
            )));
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
            return Err(thunder_err(format!(
                "ThunderScan requires 4 bits per sample, got {}",
                chunk.bits_per_sample
            )));
        }
        check_out_capacity(
            COMPRESSION_THUNDERSCAN,
            self.name(),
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

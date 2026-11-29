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

//! NeXT 2-bit-per-pixel grayscale RLE decoder (`COMPRESSION_NEXT = 32766`), matching upstream
//! LibTIFF `tif_next.c` (`NeXTDecode`).

#![deny(unsafe_code)]

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::COMPRESSION_NEXT;
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecIoContext};

use crate::codec::{check_out_capacity, ChunkInfo, CompressionCodec};

#[cfg(test)]
#[path = "next_tests.rs"]
mod next_tests;

const NEXT_LITERAL_ROW: u8 = 0x00;
const NEXT_LITERAL_SPAN: u8 = 0x40;

fn next_err(msg: String) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_NEXT,
        message: msg,
    }
}

fn next_row_bytes(width: u32) -> TiffResult<usize> {
    if width == 0 {
        return Err(next_err("NeXT image width must be non-zero".to_owned()));
    }
    Ok((width as usize).div_ceil(4))
}

/// Decodes `rows` scanlines of NeXT 2-bit-per-pixel compressed data (`width` pixels per row,
/// 4 pixels per byte MSB-first) into `out`, returning total bytes written.
pub fn decode_next(input: &[u8], out: &mut [u8], width: u32, rows: u32) -> TiffResult<usize> {
    let row_bytes = next_row_bytes(width)?;
    if rows == 0 {
        return Ok(0);
    }
    let total_u64 = (row_bytes as u64) * u64::from(rows);
    if (out.len() as u64) < total_u64 {
        return Err(next_err(format!(
            "NeXT output buffer too small: need {total_u64} bytes, got {}",
            out.len()
        )));
    }
    let total_bytes = total_u64 as usize;

    let mut pos = 0usize;
    for r in 0..(rows as usize) {
        let start = r * row_bytes;
        if pos >= input.len() {
            out[start..total_bytes].fill(0xff);
            break;
        }
        decode_next_row(input, &mut pos, &mut out[start..start + row_bytes], width)?;
    }
    Ok(total_bytes)
}

/// Decodes a single scanline of `width` 2-bit NeXT pixels from `input[*pos..]` into `out_row`.
pub fn decode_next_row(
    input: &[u8],
    pos: &mut usize,
    out_row: &mut [u8],
    width: u32,
) -> TiffResult<()> {
    let row_bytes = next_row_bytes(width)?;
    if out_row.len() < row_bytes {
        return Err(next_err(format!(
            "NeXT row buffer too small: need {row_bytes} bytes, got {}",
            out_row.len()
        )));
    }

    let read_byte = |pos: &mut usize| -> TiffResult<u8> {
        let b = *input
            .get(*pos)
            .ok_or_else(|| next_err("NeXT truncated input: not enough data for scanline".to_owned()))?;
        *pos += 1;
        Ok(b)
    };

    let op = read_byte(pos)?;
    match op {
        NEXT_LITERAL_ROW => {
            if input.len() - *pos < row_bytes {
                return Err(next_err(
                    "NeXT truncated input in literal row".to_owned(),
                ));
            }
            out_row[..row_bytes].copy_from_slice(&input[*pos..*pos + row_bytes]);
            *pos += row_bytes;
        }
        NEXT_LITERAL_SPAN => {
            if input.len() - *pos < 4 {
                return Err(next_err(
                    "NeXT truncated input in literal span header".to_owned(),
                ));
            }
            let off = u16::from_be_bytes([input[*pos], input[*pos + 1]]) as usize;
            let len = u16::from_be_bytes([input[*pos + 2], input[*pos + 3]]) as usize;
            *pos += 4;
            let end = off
                .checked_add(len)
                .filter(|&end| end <= row_bytes)
                .ok_or_else(|| {
                    next_err(format!(
                        "NeXT literal span out of bounds: off={off} len={len} row_bytes={row_bytes}"
                    ))
                })?;
            if input.len() - *pos < len {
                return Err(next_err(
                    "NeXT truncated input in literal span payload".to_owned(),
                ));
            }
            out_row[..row_bytes].fill(0xff);
            out_row[off..end].copy_from_slice(&input[*pos..*pos + len]);
            *pos += len;
        }
        mut rle_byte => {
            let max_pixels = width as usize;
            let row = &mut out_row[..row_bytes];
            row.fill(0x00);
            let mut npixels = 0_usize;
            loop {
                let grey = (rle_byte >> 6) & 0x03;
                let count = usize::from(rle_byte & 0x3f);
                let take = count.min(max_pixels - npixels);
                for _ in 0..take {
                    let shift = (3 - (npixels & 3)) * 2;
                    row[npixels >> 2] |= grey << shift;
                    npixels += 1;
                }
                if npixels >= max_pixels {
                    break;
                }
                rle_byte = read_byte(pos)?;
            }
        }
    }
    Ok(())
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
            return Err(next_err(format!(
                "NeXT requires 2 bits per sample, got {}",
                dir.bits_per_sample
            )));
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
            return Err(next_err(format!(
                "NeXT requires 2 bits per sample, got {}",
                chunk.bits_per_sample
            )));
        }
        check_out_capacity(
            COMPRESSION_NEXT,
            self.name(),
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

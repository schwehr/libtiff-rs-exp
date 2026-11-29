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

//! Uncompressed TIFF dump-mode codec (`COMPRESSION_NONE = 1`, `tif_dumpmode.c`).

#![deny(unsafe_code)]

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::swab::reverse_bits;
use tiff_core::tags::{
    COMPRESSION_NONE, FILLORDER_LSB2MSB, FILLORDER_MSB2LSB, TIFFTAG_FILLORDER,
};

use crate::codec::{ChunkInfo, CompressionCodec};

#[cfg(test)]
#[path = "dump_tests.rs"]
mod dump_tests;

const DUMP_MODULE: &str = "DumpMode";

fn validate_fill_order(fill_order: u16) -> TiffResult<()> {
    match fill_order {
        FILLORDER_MSB2LSB | FILLORDER_LSB2MSB => Ok(()),
        other => Err(TiffError::InvalidTagValue {
            tag: TIFFTAG_FILLORDER,
            message: format!("Invalid FillOrder {other} (expected 1 or 2)"),
        }),
    }
}

/// Decodes uncompressed `COMPRESSION_NONE` bytes into caller-owned `out` without allocation,
/// reversing bit order per byte when `fill_order == FILLORDER_LSB2MSB`.
pub fn decode_dump(input: &[u8], out: &mut [u8], fill_order: u16) -> TiffResult<usize> {
    validate_fill_order(fill_order)?;
    let needed = out.len();
    if input.len() < needed {
        return Err(TiffError::Codec {
            scheme: COMPRESSION_NONE,
            message: format!(
                "DumpModeDecode: Not enough data ({} bytes available, {needed} expected)",
                input.len()
            ),
        });
    }
    out.copy_from_slice(&input[..needed]);
    if fill_order == FILLORDER_LSB2MSB {
        reverse_bits(out);
    }
    Ok(needed)
}

/// Encodes uncompressed `COMPRESSION_NONE` bytes into `out`, tracking capacity reservation via
/// `tracker` and reversing bit order when `fill_order == FILLORDER_LSB2MSB`.
pub fn encode_dump(
    input: &[u8],
    out: &mut Vec<u8>,
    fill_order: u16,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    validate_fill_order(fill_order)?;
    tracker.try_reserve_vec(out, input.len(), DUMP_MODULE)?;
    let start = out.len();
    out.extend_from_slice(input);
    if fill_order == FILLORDER_LSB2MSB {
        reverse_bits(&mut out[start..]);
    }
    Ok(())
}

/// Codec implementation for `COMPRESSION_NONE` (`DumpMode`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DumpCodec;

impl CompressionCodec for DumpCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_NONE
    }

    fn name(&self) -> &str {
        "None"
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        let target = if chunk.expected_decoded_bytes > 0 {
            if out.len() < chunk.expected_decoded_bytes {
                return Err(TiffError::Codec {
                    scheme: COMPRESSION_NONE,
                    message: format!(
                        "DumpModeDecode: Output buffer {} smaller than expected {} bytes",
                        out.len(),
                        chunk.expected_decoded_bytes
                    ),
                });
            }
            chunk.expected_decoded_bytes
        } else {
            out.len()
        };
        decode_dump(input, &mut out[..target], chunk.fill_order)
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        encode_dump(input, out, chunk.fill_order, tracker)
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(*self)
    }
}

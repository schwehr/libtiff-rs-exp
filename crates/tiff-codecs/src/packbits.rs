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

//! TIFF 6.0 Section 9 Macintosh PackBits bytewise RLE codec (`COMPRESSION_PACKBITS = 32773`,
//! `tif_packbits.c`).

#![deny(unsafe_code)]

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::COMPRESSION_PACKBITS;

use crate::codec::{ChunkInfo, CompressionCodec};

#[cfg(test)]
#[path = "packbits_tests.rs"]
mod packbits_tests;

const PB_MODULE: &str = "PackBits";

/// Decodes a TIFF PackBits (`COMPRESSION_PACKBITS`) stream into `out`.
///
/// Control byte `n` (`i8`):
/// - `0..=127`: copy `n + 1` literal bytes
/// - `-127..=-1`: repeat next byte `1 - n` times
/// - `-128`: no-op
///
/// Truncated streams return [`TiffError::Codec`]; trailing bytes that would overflow `out` are
/// clamped and discarded safely matching LibTIFF `PackBitsDecode`.
pub fn decode_packbits(input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
    let mut in_pos = 0_usize;
    let mut out_pos = 0_usize;
    let out_len = out.len();

    while out_pos < out_len {
        let Some(&ctrl) = input.get(in_pos) else {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_PACKBITS,
                message: format!(
                    "PackBitsDecode: Not enough data ({out_pos} of {out_len} bytes decoded)"
                ),
            });
        };
        in_pos += 1;
        let n = ctrl as i8;

        if n == -128 {
            continue;
        }
        let rem = out_len - out_pos;
        if n < 0 {
            let Some(&val) = input.get(in_pos) else {
                return Err(TiffError::Codec {
                    scheme: COMPRESSION_PACKBITS,
                    message: "PackBitsDecode: Truncated replicate run".into(),
                });
            };
            in_pos += 1;
            let run_len = (1_i32 - i32::from(n)) as usize;
            let copy_len = run_len.min(rem);
            out[out_pos..out_pos + copy_len].fill(val);
            out_pos += copy_len;
        } else {
            let lit_len = (n as usize) + 1;
            let copy_len = lit_len.min(rem);
            if input.len() - in_pos < copy_len {
                return Err(TiffError::Codec {
                    scheme: COMPRESSION_PACKBITS,
                    message: "PackBitsDecode: Truncated literal run".into(),
                });
            }
            out[out_pos..out_pos + copy_len].copy_from_slice(&input[in_pos..in_pos + copy_len]);
            in_pos += copy_len;
            out_pos += copy_len;
        }
    }

    Ok(out_pos)
}

fn encode_packbits_reserved(input: &[u8], out: &mut Vec<u8>) {
    let n = input.len();
    let mut i = 0_usize;
    while i < n {
        let first = input[i];
        if i + 1 < n && input[i + 1] == first {
            let run_limit = (i + 128).min(n);
            let mut end = i + 2;
            while end < run_limit && input[end] == first {
                end += 1;
            }
            let run_len = end - i;
            out.push((1_i32 - (run_len as i32)) as i8 as u8);
            out.push(first);
            i = end;
            continue;
        }

        let max_end = (i + 128).min(n);
        let mut j = i + 1;
        while j < max_end {
            // Only a 3-byte repeat starting strictly before the 128th byte splits a literal span;
            // a 2-byte repeat stays embedded, matching LibTIFF `PackBitsEncode`.
            if j + 1 < max_end && j + 2 < n && input[j] == input[j + 1] && input[j] == input[j + 2]
            {
                break;
            }
            j += 1;
        }
        let lit_len = j - i;
        out.push((lit_len - 1) as u8);
        out.extend_from_slice(&input[i..j]);
        i = j;
    }
}

/// Encodes a single contiguous byte slice using TIFF 6.0 PackBits RLE (`PackBitsEncode`),
/// appending compressed bytes into `out` while bounding reservations via `tracker`.
pub fn encode_packbits(
    input: &[u8],
    out: &mut Vec<u8>,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    if input.is_empty() {
        return Ok(());
    }
    let worst_case = input.len().saturating_add(input.len().div_ceil(128));
    tracker.try_reserve_vec(out, worst_case, PB_MODULE)?;
    encode_packbits_reserved(input, out);
    Ok(())
}

/// Encodes a multi-row strip or tile row-by-row (`PackBitsEncodeChunk`), preventing PackBits
/// replicate runs from spanning across scanline boundaries.
pub fn encode_packbits_chunk(
    input: &[u8],
    out: &mut Vec<u8>,
    row_bytes: usize,
    rows: usize,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    let expected = rows
        .checked_mul(row_bytes)
        .ok_or_else(|| TiffError::integer_overflow(PB_MODULE))?;
    if input.len() != expected {
        return Err(TiffError::Codec {
            scheme: COMPRESSION_PACKBITS,
            message: format!(
                "PackBitsEncodeChunk: input length {} does not match {rows} rows * {row_bytes} bytes",
                input.len()
            ),
        });
    }
    if expected == 0 {
        return Ok(());
    }
    let per_row_worst = row_bytes.saturating_add(row_bytes.div_ceil(128));
    let total_worst = rows
        .checked_mul(per_row_worst)
        .ok_or_else(|| TiffError::integer_overflow(PB_MODULE))?;
    tracker.try_reserve_vec(out, total_worst, PB_MODULE)?;
    for row in input.chunks_exact(row_bytes) {
        encode_packbits_reserved(row, out);
    }
    Ok(())
}

/// Codec implementation for `COMPRESSION_PACKBITS` (32773).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackBitsCodec;

impl CompressionCodec for PackBitsCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_PACKBITS
    }

    fn name(&self) -> &str {
        "PackBits"
    }

    fn supports_partial_decode(&self) -> bool {
        true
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
                    scheme: COMPRESSION_PACKBITS,
                    message: format!(
                        "PackBitsDecode: Output buffer {} smaller than expected {} bytes",
                        out.len(),
                        chunk.expected_decoded_bytes
                    ),
                });
            }
            chunk.expected_decoded_bytes
        } else {
            out.len()
        };
        decode_packbits(input, &mut out[..target])
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        if chunk.rows > 0 && chunk.row_bytes > 0 {
            let row_bytes = usize::try_from(chunk.row_bytes)
                .map_err(|_| TiffError::integer_overflow(PB_MODULE))?;
            encode_packbits_chunk(input, out, row_bytes, chunk.rows as usize, tracker)
        } else {
            encode_packbits(input, out, tracker)
        }
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(*self)
    }
}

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

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::COMPRESSION_PACKBITS;

use crate::codec::{ChunkInfo, CompressionCodec};

#[cfg(test)]
#[path = "packbits_tests.rs"]
mod packbits_tests;

const PB_MODULE: &str = "PackBits";

#[derive(Clone, Copy)]
enum PbState {
    Base,
    Literal { ctrl_idx: usize, last: u8 },
    LiteralRun { ctrl_idx: usize, last: u8 },
    Run { ctrl_idx: usize, val: u8, len: u8 },
}

/// Decodes a TIFF PackBits (`COMPRESSION_PACKBITS`) stream into `out`.
///
/// Control byte `n` (`i8`):
/// - `0..=127`: copy `n + 1` literal bytes
/// - `-127..=-1`: repeat next byte `1 - n` times
/// - `-128`: no-op
///
/// Truncated streams return [`TiffError::Codec`]; trailing bytes that would overflow `out` are
/// discarded safely matching LibTIFF `PackBitsDecode`.
pub fn decode_packbits(input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
    let mut in_pos = 0_usize;
    let mut out_pos = 0_usize;

    while out_pos < out.len() {
        if in_pos >= input.len() {
            return Err(TiffError::Codec {
                scheme: COMPRESSION_PACKBITS,
                message: format!(
                    "PackBitsDecode: Not enough data ({out_pos} of {} bytes decoded)",
                    out.len()
                ),
            });
        }
        let n = input[in_pos] as i8;
        in_pos += 1;

        if n == -128 {
            continue;
        }
        if n < 0 {
            if in_pos >= input.len() {
                return Err(TiffError::Codec {
                    scheme: COMPRESSION_PACKBITS,
                    message: "PackBitsDecode: Truncated replicate run".into(),
                });
            }
            let val = input[in_pos];
            in_pos += 1;
            let run_len = (1_i32 - i32::from(n)) as usize;
            let copy_len = run_len.min(out.len() - out_pos);
            out[out_pos..out_pos + copy_len].fill(val);
            out_pos += copy_len;
        } else {
            let lit_len = (n as usize) + 1;
            if input.len() - in_pos < lit_len {
                return Err(TiffError::Codec {
                    scheme: COMPRESSION_PACKBITS,
                    message: "PackBitsDecode: Truncated literal run".into(),
                });
            }
            let copy_len = lit_len.min(out.len() - out_pos);
            out[out_pos..out_pos + copy_len].copy_from_slice(&input[in_pos..in_pos + copy_len]);
            in_pos += lit_len;
            out_pos += copy_len;
        }
    }

    Ok(out_pos)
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

    let mut state = PbState::Base;
    for &b in input {
        match state {
            PbState::Base => {
                let ctrl_idx = out.len();
                out.push(0);
                out.push(b);
                state = PbState::Literal { ctrl_idx, last: b };
            }
            PbState::Literal { ctrl_idx, last } => {
                let lit_n = out[ctrl_idx];
                if b == last {
                    if lit_n == 0 {
                        out[ctrl_idx] = (-1_i8) as u8;
                        state = PbState::Run {
                            ctrl_idx,
                            val: b,
                            len: 2,
                        };
                    } else {
                        out[ctrl_idx] = lit_n + 1;
                        out.push(b);
                        state = PbState::LiteralRun { ctrl_idx, last: b };
                    }
                } else {
                    out[ctrl_idx] = lit_n + 1;
                    out.push(b);
                    state = if out[ctrl_idx] == 127 {
                        PbState::Base
                    } else {
                        PbState::Literal { ctrl_idx, last: b }
                    };
                }
            }
            PbState::LiteralRun { ctrl_idx, last } => {
                if b == last {
                    out.pop();
                    out.pop();
                    out[ctrl_idx] -= 2;
                    let run_idx = out.len();
                    out.push((-2_i8) as u8);
                    out.push(b);
                    state = PbState::Run {
                        ctrl_idx: run_idx,
                        val: b,
                        len: 3,
                    };
                } else if out[ctrl_idx] == 127 {
                    let new_idx = out.len();
                    out.push(0);
                    out.push(b);
                    state = PbState::Literal {
                        ctrl_idx: new_idx,
                        last: b,
                    };
                } else {
                    out[ctrl_idx] += 1;
                    out.push(b);
                    state = if out[ctrl_idx] == 127 {
                        PbState::Base
                    } else {
                        PbState::Literal { ctrl_idx, last: b }
                    };
                }
            }
            PbState::Run { ctrl_idx, val, len } => {
                if b == val && len < 128 {
                    let new_len = len + 1;
                    out[ctrl_idx] = (1_i16 - i16::from(new_len)) as i8 as u8;
                    state = PbState::Run {
                        ctrl_idx,
                        val,
                        len: new_len,
                    };
                } else {
                    let new_idx = out.len();
                    out.push(0);
                    out.push(b);
                    state = PbState::Literal {
                        ctrl_idx: new_idx,
                        last: b,
                    };
                }
            }
        }
    }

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
    for row in input.chunks_exact(row_bytes) {
        encode_packbits(row, out, tracker)?;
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
            let row_bytes = usize::try_from(chunk.row_bytes).unwrap_or(usize::MAX);
            encode_packbits_chunk(input, out, row_bytes, chunk.rows as usize, tracker)
        } else {
            encode_packbits(input, out, tracker)
        }
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(*self)
    }
}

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

//! TIFF 6.0 Section 13 LZW encoder and decoder (`COMPRESSION_LZW = 5`, `tif_lzw.c` parity),
//! including early-change MSB-first encoding/decoding and legacy LSB-first non-early-change
//! `LZWDecodeCompat` support with bounded, recursion-free 4096-entry dictionary validation.

#![deny(unsafe_code)]

use core::fmt;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{COMPRESSION_LZW, SAMPLEFORMAT_IEEEFP, TIFFTAG_PREDICTOR};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{ChunkInfo, CompressionCodec};
use crate::predictor::PredictorKind;

#[cfg(test)]
#[path = "lzw_tests.rs"]
mod lzw_tests;

const LZW_MODULE: &str = "LZW";
const CODE_CLEAR: u16 = 256;
const CODE_EOI: u16 = 257;
const CODE_FIRST: u16 = 258;
const MAX_CODE_TABLE: usize = 4096;
const ENCODE_RESET_THRESHOLD: u16 = 4094;
const MIN_BITS: u8 = 9;
const MAX_BITS: u8 = 12;
const HASH_SIZE: usize = 8192;
const HASH_MASK: usize = HASH_SIZE - 1;
const NO_PREFIX: u16 = u16::MAX;

trait LzwBitSource {
    fn next_code(&mut self, nbits: u8) -> Option<u16>;
}

struct MsbBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bitbuf: u64,
    bits: u8,
}

impl<'a> MsbBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bitbuf: 0,
            bits: 0,
        }
    }
}

impl LzwBitSource for MsbBitReader<'_> {
    #[inline]
    fn next_code(&mut self, nbits: u8) -> Option<u16> {
        if self.bits < nbits {
            if self.data.len() - self.pos >= 4 {
                let p = self.pos;
                let chunk = u32::from_be_bytes([
                    self.data[p],
                    self.data[p + 1],
                    self.data[p + 2],
                    self.data[p + 3],
                ]);
                self.bitbuf = (self.bitbuf << 32) | u64::from(chunk);
                self.pos = p + 4;
                self.bits += 32;
            } else {
                while self.bits < nbits {
                    let b = *self.data.get(self.pos)?;
                    self.pos += 1;
                    self.bitbuf = (self.bitbuf << 8) | u64::from(b);
                    self.bits += 8;
                }
            }
        }
        let shift = self.bits - nbits;
        let mask = (1_u64 << nbits) - 1;
        let code = ((self.bitbuf >> shift) & mask) as u16;
        self.bits = shift;
        Some(code)
    }
}

struct LsbBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bitbuf: u64,
    bits: u8,
}

impl<'a> LsbBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bitbuf: 0,
            bits: 0,
        }
    }
}

impl LzwBitSource for LsbBitReader<'_> {
    #[inline]
    fn next_code(&mut self, nbits: u8) -> Option<u16> {
        if self.bits < nbits {
            if self.data.len() - self.pos >= 4 {
                let p = self.pos;
                let chunk = u32::from_le_bytes([
                    self.data[p],
                    self.data[p + 1],
                    self.data[p + 2],
                    self.data[p + 3],
                ]);
                self.bitbuf |= u64::from(chunk) << self.bits;
                self.pos = p + 4;
                self.bits += 32;
            } else {
                while self.bits < nbits {
                    let b = *self.data.get(self.pos)?;
                    self.pos += 1;
                    self.bitbuf |= u64::from(b) << self.bits;
                    self.bits += 8;
                }
            }
        }
        let mask = (1_u64 << nbits) - 1;
        let code = (self.bitbuf & mask) as u16;
        self.bitbuf >>= nbits;
        self.bits -= nbits;
        Some(code)
    }
}

#[derive(Clone, Copy)]
struct LzwEntry {
    prefix: u16,
    first_byte: u8,
    last_byte: u8,
    len: u16,
}

impl LzwEntry {
    const EMPTY: Self = Self {
        prefix: NO_PREFIX,
        first_byte: 0,
        last_byte: 0,
        len: 0,
    };
}

fn lzw_err(msg: impl Into<String>) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_LZW,
        message: msg.into(),
    }
}

fn build_base_table() -> [LzwEntry; MAX_CODE_TABLE] {
    let mut table = [LzwEntry::EMPTY; MAX_CODE_TABLE];
    for (i, entry) in table.iter_mut().take(256).enumerate() {
        let byte = i as u8;
        *entry = LzwEntry {
            prefix: NO_PREFIX,
            first_byte: byte,
            last_byte: byte,
            len: 1,
        };
    }
    table
}

fn emit_chain(
    table: &[LzwEntry; MAX_CODE_TABLE],
    mut cur: u16,
    chain_len: usize,
    dst: &mut [u8],
) -> TiffResult<()> {
    let rem = dst.len();
    for pos in (0..chain_len).rev() {
        let idx = usize::from(cur);
        if idx >= MAX_CODE_TABLE {
            return Err(lzw_err("LZWDecode: Corrupted table index"));
        }
        let entry = table[idx];
        if entry.len == 0 {
            return Err(lzw_err("LZWDecode: Referenced uninitialized table entry"));
        }
        if cur >= 256 && entry.prefix >= cur {
            return Err(lzw_err("LZWDecode: Cycle or self-prefix in code table"));
        }
        if pos < rem {
            dst[pos] = entry.last_byte;
        }
        cur = entry.prefix;
    }
    Ok(())
}

#[inline]
fn bump_decode_width(early_change: bool, free_ent: u16, nbits: &mut u8, maxcode: &mut u16) {
    let should_bump = if early_change {
        free_ent >= *maxcode
    } else {
        free_ent > *maxcode
    };
    if should_bump && *nbits < MAX_BITS {
        *nbits += 1;
        *maxcode = (1_u16 << *nbits) - 1;
    }
}

fn decode_lzw_with_table<R: LzwBitSource>(
    reader: &mut R,
    early_change: bool,
    table: &mut [LzwEntry; MAX_CODE_TABLE],
    out: &mut [u8],
) -> TiffResult<usize> {
    let mut nbits = MIN_BITS;
    let mut maxcode = (1_u16 << MIN_BITS) - 1;
    let mut free_ent = CODE_FIRST;
    let mut old_code: Option<u16> = None;
    let mut seen_clear = false;
    let mut out_pos = 0_usize;

    while out_pos < out.len() {
        let Some(code) = reader.next_code(nbits) else {
            return Err(lzw_err("LZWDecode: Strip not terminated with EOI code"));
        };
        if code == CODE_EOI {
            break;
        }
        if code == CODE_CLEAR {
            free_ent = CODE_FIRST;
            nbits = MIN_BITS;
            maxcode = (1_u16 << MIN_BITS) - 1;
            old_code = None;
            seen_clear = true;
            continue;
        }
        if !seen_clear {
            return Err(lzw_err("LZWDecode: Missing initial CLEAR code"));
        }

        let Some(prev) = old_code else {
            if code >= 256 {
                return Err(lzw_err(format!(
                    "LZWDecode: Invalid code {code} immediately after CLEAR"
                )));
            }
            out[out_pos] = code as u8;
            out_pos += 1;
            old_code = Some(code);
            continue;
        };

        if code > free_ent || usize::from(code) >= MAX_CODE_TABLE {
            return Err(lzw_err(format!(
                "LZWDecode: Code {code} out of range (free_ent {free_ent})"
            )));
        }

        let prev_entry = table[usize::from(prev)];
        let new_first_byte = if code < 256 {
            let b = code as u8;
            out[out_pos] = b;
            out_pos += 1;
            b
        } else {
            let rem = out.len() - out_pos;
            if code < free_ent {
                let entry = table[usize::from(code)];
                let len = usize::from(entry.len);
                if len <= rem {
                    let mut cur = code;
                    for slot in out[out_pos..out_pos + len].iter_mut().rev() {
                        let e = table[usize::from(cur)];
                        *slot = e.last_byte;
                        cur = e.prefix;
                    }
                    out_pos += len;
                } else {
                    emit_chain(table, code, len, &mut out[out_pos..])?;
                    out_pos = out.len();
                }
                entry.first_byte
            } else {
                // KwKwK case: code == free_ent; prev string + first_byte(prev).
                let prev_len = usize::from(prev_entry.len);
                let total_len = prev_len + 1;
                let first = prev_entry.first_byte;
                if total_len <= rem {
                    out[out_pos + prev_len] = first;
                    let mut cur = prev;
                    for slot in out[out_pos..out_pos + prev_len].iter_mut().rev() {
                        let e = table[usize::from(cur)];
                        *slot = e.last_byte;
                        cur = e.prefix;
                    }
                    out_pos += total_len;
                } else {
                    if prev_len < rem {
                        out[out_pos + prev_len] = first;
                    }
                    emit_chain(table, prev, prev_len, &mut out[out_pos..])?;
                    out_pos = out.len();
                }
                first
            }
        };

        if usize::from(free_ent) < MAX_CODE_TABLE {
            table[usize::from(free_ent)] = LzwEntry {
                prefix: prev,
                first_byte: prev_entry.first_byte,
                last_byte: new_first_byte,
                len: prev_entry.len + 1,
            };
            free_ent += 1;
            bump_decode_width(early_change, free_ent, &mut nbits, &mut maxcode);
        }

        old_code = Some(code);
    }

    Ok(out_pos)
}

fn decode_lzw_core<R: LzwBitSource>(
    reader: &mut R,
    early_change: bool,
    out: &mut [u8],
) -> TiffResult<usize> {
    let mut table = build_base_table();
    decode_lzw_with_table(reader, early_change, &mut table, out)
}

/// Returns `true` if `input` starts with the legacy LibTIFF 3.x LSB-first non-early-change
/// `CLEAR (256)` signature (`input[0] == 0x00 && (input[1] & 0x01) != 0`).
pub fn is_legacy_lsb_lzw(input: &[u8]) -> bool {
    input.len() >= 2 && input[0] == 0x00 && (input[1] & 0x01) != 0
}

/// Decodes a standard MSB-first early-change TIFF 6.0 LZW stream into `out`.
pub fn decode_lzw_msb(input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
    if out.is_empty() {
        return Ok(0);
    }
    if input.is_empty() {
        return Err(lzw_err("LZWDecode: Empty compressed input"));
    }
    let mut reader = MsbBitReader::new(input);
    decode_lzw_core(&mut reader, true, out)
}

/// Decodes a legacy LibTIFF 3.x LSB-first non-early-change LZW stream (`LZWDecodeCompat`)
/// into `out`.
pub fn decode_lzw_compat(input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
    if out.is_empty() {
        return Ok(0);
    }
    if input.is_empty() {
        return Err(lzw_err("LZWDecodeCompat: Empty compressed input"));
    }
    let mut reader = LsbBitReader::new(input);
    decode_lzw_core(&mut reader, false, out)
}

fn decode_lzw_dispatch(
    input: &[u8],
    out: &mut [u8],
    table: &mut [LzwEntry; MAX_CODE_TABLE],
) -> TiffResult<(usize, bool)> {
    if out.is_empty() {
        return Ok((0, false));
    }
    if is_legacy_lsb_lzw(input) {
        let mut reader = LsbBitReader::new(input);
        let decoded = decode_lzw_with_table(&mut reader, false, table, out)?;
        Ok((decoded, true))
    } else {
        if input.is_empty() {
            return Err(lzw_err("LZWDecode: Empty compressed input"));
        }
        let mut reader = MsbBitReader::new(input);
        let decoded = decode_lzw_with_table(&mut reader, true, table, out)?;
        Ok((decoded, false))
    }
}

/// Decodes an LZW stream into `out`, auto-detecting normal MSB-first early-change TIFF LZW vs
/// legacy LSB-first non-early-change `LZWDecodeCompat`, returning `(decoded_bytes, is_legacy)`.
pub fn decode_lzw_with_diag(input: &[u8], out: &mut [u8]) -> TiffResult<(usize, bool)> {
    let mut table = build_base_table();
    decode_lzw_dispatch(input, out, &mut table)
}

/// Decodes an LZW stream into `out`, auto-detecting normal MSB-first early-change TIFF LZW vs
/// legacy LSB-first non-early-change `LZWDecodeCompat`.
pub fn decode_lzw(input: &[u8], out: &mut [u8]) -> TiffResult<usize> {
    decode_lzw_with_diag(input, out).map(|(n, _)| n)
}

struct MsbBitWriter<'a> {
    out: &'a mut Vec<u8>,
    bitbuf: u64,
    bits: u8,
    max_hint: usize,
}

impl<'a> MsbBitWriter<'a> {
    fn new(out: &'a mut Vec<u8>, max_hint: usize, tracker: &mut AllocTracker) -> Self {
        if max_hint > 0 && out.capacity() - out.len() < max_hint {
            let _ = tracker.try_reserve_vec(out, max_hint, LZW_MODULE);
        }
        Self {
            out,
            bitbuf: 0,
            bits: 0,
            max_hint,
        }
    }

    fn push_bytes(&mut self, bytes: &[u8], tracker: &mut AllocTracker) -> TiffResult<()> {
        if self.out.capacity() - self.out.len() < bytes.len() {
            let step = self.out.len().max(64).min(self.max_hint.max(bytes.len()));
            if step <= bytes.len() || tracker.try_reserve_vec(self.out, step, LZW_MODULE).is_err() {
                tracker.try_reserve_vec(self.out, bytes.len(), LZW_MODULE)?;
            }
        }
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    #[inline]
    fn write_code(&mut self, code: u16, nbits: u8, tracker: &mut AllocTracker) -> TiffResult<()> {
        self.bitbuf = (self.bitbuf << nbits) | u64::from(code);
        self.bits += nbits;
        if self.bits >= 32 {
            self.bits -= 32;
            let bytes = ((self.bitbuf >> self.bits) as u32).to_be_bytes();
            if self.out.len() + 4 <= self.out.capacity() {
                self.out.extend_from_slice(&bytes);
            } else {
                self.push_bytes(&bytes, tracker)?;
            }
        }
        Ok(())
    }

    fn flush(&mut self, tracker: &mut AllocTracker) -> TiffResult<()> {
        let mut tail = [0_u8; 8];
        let mut n = 0_usize;
        while self.bits >= 8 {
            self.bits -= 8;
            tail[n] = (self.bitbuf >> self.bits) as u8;
            n += 1;
        }
        if self.bits > 0 {
            tail[n] = (self.bitbuf << (8 - self.bits)) as u8;
            n += 1;
            self.bits = 0;
        }
        if n > 0 {
            self.push_bytes(&tail[..n], tracker)?;
        }
        Ok(())
    }
}

#[inline]
fn hash_slot(prefix: u16, byte: u8) -> usize {
    let key = (u32::from(prefix) << 8) | u32::from(byte);
    ((key.wrapping_mul(2_654_435_761) >> 19) as usize) & HASH_MASK
}

#[inline]
fn advance_hash_epoch(slots: &mut [u64; HASH_SIZE], epoch: &mut u32) {
    *epoch = epoch.wrapping_add(1);
    if *epoch == 0 {
        slots.fill(0);
        *epoch = 1;
    }
}

fn encode_lzw_with_table(
    input: &[u8],
    out: &mut Vec<u8>,
    slots: &mut [u64; HASH_SIZE],
    epoch: &mut u32,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    let worst_hint = input.len().saturating_mul(3) / 2 + 8;
    let mut writer = MsbBitWriter::new(out, worst_hint, tracker);

    writer.write_code(CODE_CLEAR, MIN_BITS, tracker)?;
    if input.is_empty() {
        writer.write_code(CODE_EOI, MIN_BITS, tracker)?;
        return writer.flush(tracker);
    }

    advance_hash_epoch(slots, epoch);
    let mut nbits = MIN_BITS;
    let mut maxcode = (1_u16 << MIN_BITS) - 1;
    let mut free_ent = CODE_FIRST;
    let mut ent = u16::from(input[0]);

    for &b in &input[1..] {
        let mut idx = hash_slot(ent, b);
        let cur_epoch = u64::from(*epoch);
        let tag_and_key = (cur_epoch << 32) | (u64::from(ent) << 20) | (u64::from(b) << 12);
        let mut found = None;
        loop {
            let slot = slots[idx];
            if (slot >> 32) != cur_epoch {
                break;
            }
            if (slot & !0xfff_u64) == tag_and_key {
                found = Some((slot & 0xfff) as u16);
                break;
            }
            idx = (idx + 1) & HASH_MASK;
        }

        if let Some(code) = found {
            ent = code;
            continue;
        }

        writer.write_code(ent, nbits, tracker)?;
        slots[idx] = tag_and_key | u64::from(free_ent);
        free_ent += 1;

        if free_ent >= ENCODE_RESET_THRESHOLD {
            writer.write_code(CODE_CLEAR, nbits, tracker)?;
            advance_hash_epoch(slots, epoch);
            free_ent = CODE_FIRST;
            nbits = MIN_BITS;
            maxcode = (1_u16 << MIN_BITS) - 1;
        } else if free_ent > maxcode && nbits < MAX_BITS {
            nbits += 1;
            maxcode = (1_u16 << nbits) - 1;
        }
        ent = u16::from(b);
    }

    writer.write_code(ent, nbits, tracker)?;
    // Match LibTIFF `LZWPostEncode`: advance `free_ent` / code width / CLEAR before emitting EOI.
    free_ent += 1;
    if free_ent >= ENCODE_RESET_THRESHOLD {
        writer.write_code(CODE_CLEAR, nbits, tracker)?;
        nbits = MIN_BITS;
    } else if free_ent > maxcode && nbits < MAX_BITS {
        nbits += 1;
    }
    writer.write_code(CODE_EOI, nbits, tracker)?;
    writer.flush(tracker)
}

/// Encodes `input` using TIFF 6.0 MSB-first early-change LZW compression (`LZWEncode`),
/// appending compressed bytes into `out` while bounding reservations via `tracker`.
pub fn encode_lzw(
    input: &[u8],
    out: &mut Vec<u8>,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    let mut slots = [0_u64; HASH_SIZE];
    let mut epoch = 0_u32;
    encode_lzw_with_table(input, out, &mut slots, &mut epoch, tracker)
}

/// Codec implementation for `COMPRESSION_LZW` (5).
#[derive(Default)]
pub struct LzwCodec {
    predictor: Option<u16>,
    last_decode_was_compat: bool,
    hash_slots: Option<Box<[u64; HASH_SIZE]>>,
    hash_epoch: u32,
    decode_table: Option<Box<[LzwEntry; MAX_CODE_TABLE]>>,
}

impl Clone for LzwCodec {
    fn clone(&self) -> Self {
        Self {
            predictor: self.predictor,
            last_decode_was_compat: self.last_decode_was_compat,
            hash_slots: None,
            hash_epoch: 0,
            decode_table: None,
        }
    }
}

impl PartialEq for LzwCodec {
    fn eq(&self, other: &Self) -> bool {
        self.predictor == other.predictor
            && self.last_decode_was_compat == other.last_decode_was_compat
    }
}

impl Eq for LzwCodec {}

impl fmt::Debug for LzwCodec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LzwCodec")
            .field("predictor", &self.predictor)
            .field("last_decode_was_compat", &self.last_decode_was_compat)
            .finish()
    }
}

impl LzwCodec {
    /// Creates a fresh [`LzwCodec`] with default state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if the most recent [`CompressionCodec::decode_chunk`] decoded a legacy
    /// LSB-first non-early-change `LZWDecodeCompat` stream.
    pub const fn last_decode_was_compat(&self) -> bool {
        self.last_decode_was_compat
    }

    fn validate_dir_predictor(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        let kind = PredictorKind::from_u16(dir.predictor)?;
        match kind {
            PredictorKind::None => {}
            PredictorKind::Horizontal => {
                if !matches!(dir.bits_per_sample, 8 | 16 | 32 | 64) {
                    return Err(TiffError::Unsupported(format!(
                        "Horizontal differencing Predictor not supported with {}-bit samples",
                        dir.bits_per_sample
                    )));
                }
            }
            PredictorKind::FloatingPoint => {
                if dir.sample_format != SAMPLEFORMAT_IEEEFP {
                    return Err(TiffError::Unsupported(format!(
                        "Floating point \"Predictor\" not supported with {} data format",
                        dir.sample_format
                    )));
                }
                if !matches!(dir.bits_per_sample, 16 | 24 | 32 | 64) {
                    return Err(TiffError::Unsupported(format!(
                        "Floating point Predictor not supported with {}-bit samples",
                        dir.bits_per_sample
                    )));
                }
            }
        }
        Ok(())
    }
}

impl CompressionCodec for LzwCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_LZW
    }

    fn name(&self) -> &str {
        "LZW"
    }

    fn supports_predictor(&self) -> bool {
        true
    }

    fn supports_partial_decode(&self) -> bool {
        true
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_LZW)
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.validate_dir_predictor(dir)?;
        let mut probe = [0_u8; 2];
        if let Ok(off) = io.strile_offset(0) {
            if let Ok(cnt) = io.strile_byte_count(0) {
                if cnt >= 2 && io.read_raw_at(off, &mut probe).is_ok_and(|n| n == 2) && is_legacy_lsb_lzw(&probe) {
                    io.emit_diagnostic(&Diagnostic::warning(
                        "LZWPreDecode",
                        "Old-style LZW codes, convert file",
                        Vec::<DiagArg>::new(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.validate_dir_predictor(dir)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        if tag != TIFFTAG_PREDICTOR {
            return Ok(false);
        }
        let pred = match val {
            CodecFieldVal::U16(v) => v,
            CodecFieldVal::U32(v) => u16::try_from(v).map_err(|_| TiffError::InvalidTagValue {
                tag,
                message: format!("Predictor value {v} out of u16 range"),
            })?,
            _ => {
                return Err(TiffError::InvalidTagValue {
                    tag,
                    message: "Predictor tag requires an integer value".into(),
                });
            }
        };
        self.predictor = Some(pred);
        Ok(true)
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        if tag == TIFFTAG_PREDICTOR {
            self.predictor.map(CodecFieldVal::U16)
        } else {
            None
        }
    }

    fn cleanup(&mut self) {
        self.predictor = None;
        self.last_decode_was_compat = false;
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
                return Err(lzw_err(format!(
                    "LZWDecode: Output buffer {} smaller than expected {} bytes",
                    out.len(),
                    chunk.expected_decoded_bytes
                )));
            }
            chunk.expected_decoded_bytes
        } else {
            out.len()
        };
        let table = self
            .decode_table
            .get_or_insert_with(|| Box::new(build_base_table()));
        let (decoded, is_compat) = decode_lzw_dispatch(input, &mut out[..target], table)?;
        self.last_decode_was_compat = is_compat;
        Ok(decoded)
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let slots = self.hash_slots.get_or_insert_with(|| Box::new([0_u64; HASH_SIZE]));
        encode_lzw_with_table(input, out, slots, &mut self.hash_epoch, tracker)
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

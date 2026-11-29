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

//! Old-style JPEG (`COMPRESSION_OJPEG = 6`, TIFF 6.0 §22) decode-only codec.
//!
//! Reconstructs valid baseline JPEG streams (`SOI + DQT + DHT + [DRI] + SOF0 + SOS + ECS + EOI`)
//! from either legacy `JPEGInterchangeFormat` streams or separate `JPEGQTables` / `JPEGDCTables`
//! / `JPEGACTables` arrays, normalizing restart markers (`RST0..RST7`) across strip/tile chunks
//! and delegating baseline decoding to the `c_shim/jpeg_bridge.c` C FFI bridge.

#![deny(unsafe_code)]

use std::borrow::Cow;
use std::fmt;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_OJPEG, JPEGPROC_BASELINE, JPEGPROC_LOSSLESS, PHOTOMETRIC_RGB, PHOTOMETRIC_SEPARATED,
    PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, TIFFTAG_BITSPERSAMPLE,
    TIFFTAG_IMAGELENGTH, TIFFTAG_JPEGACTABLES, TIFFTAG_JPEGDCTABLES, TIFFTAG_JPEGIFBYTECOUNT,
    TIFFTAG_JPEGIFOFFSET, TIFFTAG_JPEGPROC, TIFFTAG_JPEGQTABLES, TIFFTAG_JPEGRESTARTINTERVAL,
    TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_SAMPLESPERPIXEL, TIFFTAG_YCBCRSUBSAMPLING,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard, CompressionCodec, UserChunkLayout};
use crate::jpeg_codec::{
    checked_plane_bytes, effective_jpeg_max_mem, effective_jpeg_max_mem_with_override,
    jpeg_bridge_decode, jpeg_bridge_peek_header, validate_ycbcr_subsampling, ycbcr_packed_layout,
    JPEG_DECODE_MODE_NATIVE, JPEG_DECODE_MODE_RAW_YCBCR,
};

#[cfg(test)]
#[path = "ojpeg_codec_tests.rs"]
mod ojpeg_codec_tests;

const MAX_INTERCHANGE_PROBE: u64 = 65_536;
const DEFAULT_INTERCHANGE_PROBE: u64 = 4_096;
const MAX_OJPEG_TABLES: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
struct HuffTableData {
    bits: [u8; 16],
    values: Vec<u8>,
}

fn ojpeg_err(msg: impl Into<String>) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_OJPEG,
        message: msg.into(),
    }
}

fn parse_u16_field(tag: u32, val: &CodecFieldVal) -> TiffResult<u16> {
    match *val {
        CodecFieldVal::U16(v) => Ok(v),
        CodecFieldVal::U32(v) => u16::try_from(v).map_err(|_| TiffError::InvalidTagValue {
            tag,
            message: format!("tag {tag} value {v} out of u16 range"),
        }),
        CodecFieldVal::I32(v) => u16::try_from(v).map_err(|_| TiffError::InvalidTagValue {
            tag,
            message: format!("tag {tag} value {v} out of u16 range"),
        }),
        _ => Err(TiffError::InvalidTagValue {
            tag,
            message: format!("tag {tag} requires an unsigned 16-bit value"),
        }),
    }
}

fn parse_u64_field(tag: u32, val: &CodecFieldVal) -> TiffResult<u64> {
    match *val {
        CodecFieldVal::U64(v) => Ok(v),
        CodecFieldVal::U32(v) => Ok(u64::from(v)),
        CodecFieldVal::U16(v) => Ok(u64::from(v)),
        CodecFieldVal::I32(v) if v >= 0 => Ok(v as u64),
        _ => Err(TiffError::InvalidTagValue {
            tag,
            message: format!("tag {tag} requires a non-negative 64-bit integer value"),
        }),
    }
}

#[allow(clippy::manual_is_multiple_of)]
fn parse_u64_offsets(tag: u32, val: &CodecFieldVal) -> TiffResult<Vec<u64>> {
    let offs: Vec<u64> = match val {
        CodecFieldVal::U64Slice(v) => v.clone(),
        CodecFieldVal::U32Slice(v) => v.iter().map(|&x| u64::from(x)).collect(),
        CodecFieldVal::U16Slice(v) => v.iter().map(|&x| u64::from(x)).collect(),
        CodecFieldVal::U64(v) => vec![*v],
        CodecFieldVal::U32(v) => vec![u64::from(*v)],
        CodecFieldVal::U16(v) => vec![u64::from(*v)],
        CodecFieldVal::I32(v) if *v >= 0 => vec![*v as u64],
        CodecFieldVal::Bytes(b) if b.len() % 8 == 0 => b
            .chunks_exact(8)
            .map(|c| u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]))
            .collect(),
        _ => {
            return Err(TiffError::InvalidTagValue {
                tag,
                message: format!("tag {tag} requires an array of table offsets"),
            });
        }
    };
    if offs.is_empty() || offs.len() > MAX_OJPEG_TABLES {
        return Err(ojpeg_err(format!(
            "OJPEG tag {tag} count {} must be between 1 and {MAX_OJPEG_TABLES}",
            offs.len()
        )));
    }
    if offs.contains(&0) {
        return Err(ojpeg_err(format!("OJPEG tag {tag} contains zero file offset")));
    }
    Ok(offs)
}

fn encode_u64_offsets(offs: &[u64]) -> CodecFieldVal {
    if let Ok(u32s) = offs
        .iter()
        .map(|&v| u32::try_from(v))
        .collect::<Result<Vec<u32>, _>>()
    {
        CodecFieldVal::U32Slice(u32s)
    } else {
        let mut bytes = Vec::with_capacity(offs.len() * 8);
        for &v in offs {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        CodecFieldVal::Bytes(bytes)
    }
}

fn read_exact_at(
    io: &mut dyn CodecIoContext,
    offset: u64,
    buf: &mut [u8],
    what: &str,
) -> TiffResult<()> {
    let n = io.read_raw_at(offset, buf)?;
    if n < buf.len() {
        return Err(ojpeg_err(format!(
            "truncated {what} at offset {offset} (read {n} of {} bytes)",
            buf.len()
        )));
    }
    Ok(())
}

/// Marker classification across a JPEG header preamble.
#[derive(Debug, Clone, Copy, Default)]
struct JpegHeaderScan {
    sof_pos: Option<usize>,
    sos_pos: Option<usize>,
    saw_dqt: bool,
    saw_dht: bool,
    saw_dri: bool,
    dc_table_count: usize,
    ac_table_count: usize,
    header_end: usize,
}

fn count_dht_tables(body: &[u8], scan: &mut JpegHeaderScan) {
    let mut pos = 0_usize;
    while pos + 17 <= body.len() {
        let info = body[pos];
        let class = info >> 4;
        let id = usize::from(info & 0x0F);
        let cnt: usize = body[pos + 1..pos + 17]
            .iter()
            .map(|&b| usize::from(b))
            .sum();
        if class == 0 {
            scan.dc_table_count = scan.dc_table_count.max(id + 1);
        } else {
            scan.ac_table_count = scan.ac_table_count.max(id + 1);
        }
        let next = pos + 17 + cnt;
        if next > body.len() {
            break;
        }
        pos = next;
    }
}

fn scan_jpeg_markers(data: &[u8]) -> TiffResult<JpegHeaderScan> {
    if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err(ojpeg_err("OJPEG stream does not begin with SOI marker (0xFFD8)"));
    }
    let mut scan = JpegHeaderScan {
        header_end: 2,
        ..Default::default()
    };
    let mut i = 2_usize;
    while i + 1 < data.len() {
        while i < data.len() && data[i] != 0xFF {
            i += 1;
        }
        while i + 1 < data.len() && data[i + 1] == 0xFF {
            i += 1;
        }
        if i + 1 >= data.len() {
            break;
        }
        let m = data[i + 1];
        if m == 0x00 || (0xD0..=0xD8).contains(&m) {
            i += 2;
            scan.header_end = i;
            continue;
        }
        if m == 0xD9 {
            scan.header_end = i + 2;
            break;
        }
        if i + 3 >= data.len() {
            return Err(ojpeg_err("truncated JPEG marker segment length"));
        }
        let seg_len = usize::from(u16::from_be_bytes([data[i + 2], data[i + 3]]));
        if seg_len < 2 || i + 2 + seg_len > data.len() {
            return Err(ojpeg_err(format!("invalid JPEG marker 0xFF{m:02X} length {seg_len}")));
        }
        match m {
            0xDB => scan.saw_dqt = true,
            0xC4 => {
                scan.saw_dht = true;
                count_dht_tables(&data[i + 4..i + 2 + seg_len], &mut scan);
            }
            0xDD => scan.saw_dri = true,
            0xC0 | 0xC1 => {
                scan.sof_pos = Some(i);
            }
            0xC2..=0xCF if m != 0xC4 && m != 0xC8 && m != 0xCC => {
                return Err(TiffError::Unsupported(format!(
                    "OJPEG unsupported SOF marker 0xFF{m:02X}"
                )));
            }
            0xDA => {
                scan.sos_pos = Some(i);
                scan.header_end = i + 2 + seg_len;
                break;
            }
            _ => {}
        }
        i += 2 + seg_len;
        scan.header_end = i;
    }
    Ok(scan)
}

fn u16_dim(val: u32, label: &str) -> TiffResult<u16> {
    u16::try_from(val).map_err(|_| ojpeg_err(format!("OJPEG {label} {val} exceeds 65535")))
}

fn validate_sof_precision_and_patch(buf: &mut [u8], sof_pos: usize, w: u32, h: u32) -> TiffResult<()> {
    let seg_len = usize::from(u16::from_be_bytes([buf[sof_pos + 2], buf[sof_pos + 3]]));
    if seg_len < 8 || sof_pos + 2 + seg_len > buf.len() {
        return Err(ojpeg_err("truncated OJPEG SOF marker"));
    }
    let precision = buf[sof_pos + 4];
    if precision != 8 {
        return Err(TiffError::Unsupported(format!(
            "OJPEG only supports 8-bit sample precision, got {precision}"
        )));
    }
    let w16 = u16_dim(w, "chunk width")?;
    let h16 = u16_dim(h, "chunk rows")?;
    buf[sof_pos + 5..sof_pos + 7].copy_from_slice(&h16.to_be_bytes());
    buf[sof_pos + 7..sof_pos + 9].copy_from_slice(&w16.to_be_bytes());
    Ok(())
}

fn flush_pending_rsts(out: &mut Vec<u8>, pending_rsts: &mut usize, rst_idx: &mut u8) {
    for _ in 0..*pending_rsts {
        out.push(0xFF);
        out.push(0xD0 + (*rst_idx & 7));
        *rst_idx = rst_idx.wrapping_add(1);
    }
    *pending_rsts = 0;
}

/// Normalizes entropy-coded scan bytes (`ECS`) for a reconstructed JPEG segment in O(N) time:
/// - Strips leading/trailing `RST0..RST7` markers at strip boundaries.
/// - Renumbers internal `RST` markers sequentially starting from `RST0` (matching fresh `SOS`).
/// - Stops cleanly if `EOI` (`0xFFD9`) is encountered, always terminating with `EOI`.
fn append_normalized_ecs(out: &mut Vec<u8>, ecs: &[u8]) {
    let mut i = 0_usize;
    let mut rst_idx = 0_u8;
    let mut seen_data = false;
    let mut pending_rsts = 0_usize;

    while i < ecs.len() {
        if ecs[i] == 0xFF {
            if i + 1 >= ecs.len() {
                break;
            }
            let next = ecs[i + 1];
            if next == 0xFF {
                i += 1;
                continue;
            }
            if next == 0x00 {
                flush_pending_rsts(out, &mut pending_rsts, &mut rst_idx);
                out.extend_from_slice(&[0xFF, 0x00]);
                seen_data = true;
                i += 2;
                continue;
            }
            if (0xD0..=0xD7).contains(&next) {
                if seen_data {
                    pending_rsts += 1;
                }
                i += 2;
                continue;
            }
            if next == 0xD9 {
                break;
            }
        }
        flush_pending_rsts(out, &mut pending_rsts, &mut rst_idx);
        out.push(ecs[i]);
        seen_data = true;
        i += 1;
    }
    out.extend_from_slice(&[0xFF, 0xD9]);
}

/// [`CompressionCodec`] decode-only implementation for TIFF 6.0 §22 Old-style JPEG
/// (`COMPRESSION_OJPEG = 6`).
#[derive(Debug, Clone)]
pub struct OjpegCodec {
    jpeg_proc: Option<u16>,
    if_offset: Option<u64>,
    if_byte_count: Option<u64>,
    restart_interval: u16,
    restart_interval_set: bool,
    q_table_offsets: Vec<u64>,
    dc_table_offsets: Vec<u64>,
    ac_table_offsets: Vec<u64>,
    q_tables: Vec<[u8; 64]>,
    dc_tables: Vec<HuffTableData>,
    ac_tables: Vec<HuffTableData>,
    interchange_preamble: Option<Vec<u8>>,
    interchange_stream: Option<Vec<u8>>,
    photometric: u16,
    samples_per_pixel: u16,
    planar_config: u16,
    bits_per_sample: u16,
    ycbcr_subsampling: [u16; 2],
    image_length: u32,
    current_sample: u16,
    max_mem_bytes: i64,
    max_ratio: u64,
}

impl Default for OjpegCodec {
    fn default() -> Self {
        Self::new()
    }
}

impl OjpegCodec {
    /// Creates an [`OjpegCodec`] with empty OJPEG metadata state.
    pub fn new() -> Self {
        Self {
            jpeg_proc: None,
            if_offset: None,
            if_byte_count: None,
            restart_interval: 0,
            restart_interval_set: false,
            q_table_offsets: Vec::new(),
            dc_table_offsets: Vec::new(),
            ac_table_offsets: Vec::new(),
            q_tables: Vec::new(),
            dc_tables: Vec::new(),
            ac_tables: Vec::new(),
            interchange_preamble: None,
            interchange_stream: None,
            photometric: PHOTOMETRIC_YCBCR,
            samples_per_pixel: 3,
            planar_config: PLANARCONFIG_CONTIG,
            bits_per_sample: 8,
            ycbcr_subsampling: [2, 2],
            image_length: 0,
            current_sample: 0,
            max_mem_bytes: 0,
            max_ratio: 0,
        }
    }

    /// Returns the active YCbCr subsampling factors (`[h_samp, v_samp]`).
    pub const fn ycbcr_subsampling(&self) -> [u16; 2] {
        self.ycbcr_subsampling
    }

    fn sync_from_dir(&mut self, dir: &CodecDirSnapshot) {
        self.photometric = dir.photometric;
        self.samples_per_pixel = dir.samples_per_pixel;
        self.planar_config = dir.planar_config;
        self.bits_per_sample = dir.bits_per_sample;
        self.ycbcr_subsampling = dir.ycbcr_subsampling;
        self.image_length = dir.length;
    }

    fn validate_proc(&self) -> TiffResult<()> {
        match self.jpeg_proc {
            None | Some(JPEGPROC_BASELINE) => Ok(()),
            Some(JPEGPROC_LOSSLESS) => Err(TiffError::Unsupported(
                "OJPEG Lossless process (JPEGProc=14) is not supported".to_owned(),
            )),
            Some(other) => Err(TiffError::Unsupported(format!(
                "unsupported OJPEG JPEGProc={other}"
            ))),
        }
    }

    fn has_loaded_tables(&self) -> bool {
        !self.q_tables.is_empty() && !self.dc_tables.is_empty() && !self.ac_tables.is_empty()
    }

    fn has_any_table_offsets(&self) -> bool {
        !self.q_table_offsets.is_empty()
            || !self.dc_table_offsets.is_empty()
            || !self.ac_table_offsets.is_empty()
    }

    fn load_huff_table(
        io: &mut dyn CodecIoContext,
        offset: u64,
        kind: &str,
    ) -> TiffResult<HuffTableData> {
        let mut bits = [0_u8; 16];
        read_exact_at(io, offset, &mut bits, kind)?;
        let val_off = offset
            .checked_add(16)
            .ok_or_else(|| TiffError::integer_overflow("OJPEG"))?;
        let count: usize = bits.iter().map(|&b| usize::from(b)).sum();
        if count == 0 || count > 256 {
            return Err(ojpeg_err(format!(
                "invalid OJPEG {kind} symbol count {count} at offset {offset}"
            )));
        }
        let mut values = Vec::new();
        let tracked = io.tracker().try_reserve_vec(&mut values, count, "OJPEG")?;
        values.resize(count, 0);
        let read_res = read_exact_at(io, val_off, &mut values, kind);
        match read_res {
            Ok(()) => {
                io.tracker().record_free(tracked);
                Ok(HuffTableData { bits, values })
            }
            Err(e) => {
                drop(values);
                io.tracker().record_free(tracked);
                Err(e)
            }
        }
    }

    fn load_external_metadata(&mut self, io: &mut dyn CodecIoContext) -> TiffResult<()> {
        if self.has_any_table_offsets() {
            if self.q_table_offsets.is_empty()
                || self.dc_table_offsets.is_empty()
                || self.ac_table_offsets.is_empty()
            {
                return Err(ojpeg_err(
                    "incomplete OJPEG table tags: QTables, DCTables, and ACTables are all required",
                ));
            }
            if self.q_tables.len() != self.q_table_offsets.len() {
                let mut q = Vec::with_capacity(self.q_table_offsets.len());
                for &off in &self.q_table_offsets {
                    let mut tbl = [0_u8; 64];
                    read_exact_at(io, off, &mut tbl, "OJPEG QTable")?;
                    q.push(tbl);
                }
                self.q_tables = q;
            }
            if self.dc_tables.len() != self.dc_table_offsets.len() {
                let mut dc = Vec::with_capacity(self.dc_table_offsets.len());
                for &off in &self.dc_table_offsets {
                    dc.push(Self::load_huff_table(io, off, "DCTable")?);
                }
                self.dc_tables = dc;
            }
            if self.ac_tables.len() != self.ac_table_offsets.len() {
                let mut ac = Vec::with_capacity(self.ac_table_offsets.len());
                for &off in &self.ac_table_offsets {
                    ac.push(Self::load_huff_table(io, off, "ACTable")?);
                }
                self.ac_tables = ac;
            }
        }

        if let Some(if_off) = self.if_offset {
            if if_off > 0 {
                let has_strile0 = io.strile_count() > 0
                    && matches!(
                        (io.strile_offset(0), io.strile_byte_count(0)),
                        (Ok(off), Ok(cnt)) if off > 0 && cnt > 0
                    );
                let need_preamble = self.interchange_preamble.is_none();
                let need_stream = !has_strile0 && self.interchange_stream.is_none();
                if need_preamble || need_stream {
                    let read_len = if need_stream {
                        match self.if_byte_count.filter(|&c| c > 0) {
                            Some(c) => usize::try_from(c)
                                .map_err(|_| TiffError::integer_overflow("OJPEG"))?,
                            None => MAX_INTERCHANGE_PROBE as usize,
                        }
                    } else {
                        self.if_byte_count
                            .filter(|&c| c > 0)
                            .map_or(DEFAULT_INTERCHANGE_PROBE, |c| c.min(MAX_INTERCHANGE_PROBE))
                            as usize
                    };
                    let mut buf = Vec::new();
                    let tracked = io.tracker().try_reserve_vec(&mut buf, read_len, "OJPEG")?;
                    buf.resize(read_len, 0);
                    let n = match io.read_raw_at(if_off, &mut buf) {
                        Ok(n) => n,
                        Err(e) => {
                            drop(buf);
                            io.tracker().record_free(tracked);
                            return Err(e);
                        }
                    };
                    buf.truncate(n);
                    let scan = match scan_jpeg_markers(&buf) {
                        Ok(scan) => scan,
                        Err(e) => {
                            drop(buf);
                            io.tracker().record_free(tracked);
                            return Err(e);
                        }
                    };
                    if need_preamble {
                        self.interchange_preamble = Some(buf[..scan.header_end].to_vec());
                    }
                    if need_stream {
                        self.interchange_stream = Some(buf);
                    } else {
                        drop(buf);
                    }
                    io.tracker().record_free(tracked);
                }
            }
        }
        Ok(())
    }

    fn component_ids_and_samplings(
        &self,
        chunk: &ChunkInfo,
    ) -> TiffResult<Vec<(u8, u8, u8)>> {
        let is_sep = chunk.planar_config == PLANARCONFIG_SEPARATE;
        if is_sep || chunk.samples_per_pixel == 1 {
            return Ok(vec![(1, 1, 1)]);
        }
        match (chunk.samples_per_pixel, chunk.photometric) {
            (3, PHOTOMETRIC_YCBCR) => {
                let (h, v) = validate_ycbcr_subsampling(COMPRESSION_OJPEG, self.ycbcr_subsampling)?;
                Ok(vec![(1, h as u8, v as u8), (2, 1, 1), (3, 1, 1)])
            }
            (3, PHOTOMETRIC_RGB) => Ok(vec![(b'R', 1, 1), (b'G', 1, 1), (b'B', 1, 1)]),
            (4, PHOTOMETRIC_SEPARATED) => {
                Ok(vec![(b'C', 1, 1), (b'M', 1, 1), (b'Y', 1, 1), (b'K', 1, 1)])
            }
            (3, _) => Ok(vec![(1, 1, 1), (2, 1, 1), (3, 1, 1)]),
            (4, _) => Ok(vec![(1, 1, 1), (2, 1, 1), (3, 1, 1), (4, 1, 1)]),
            (other, _) => Err(TiffError::Unsupported(format!(
                "OJPEG unsupported SamplesPerPixel={other}"
            ))),
        }
    }

    fn encoded_tables_len(&self) -> usize {
        let q_len = self.q_tables.len() * 69;
        let dc_len: usize = self.dc_tables.iter().map(|t| 21 + t.values.len()).sum();
        let ac_len: usize = self.ac_tables.iter().map(|t| 21 + t.values.len()).sum();
        let dri_len = if self.restart_interval > 0 { 6 } else { 0 };
        q_len + dc_len + ac_len + dri_len
    }

    fn push_dqt_and_dht_segments(&self, out: &mut Vec<u8>) {
        for (id, q) in self.q_tables.iter().enumerate() {
            out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, id as u8]);
            out.extend_from_slice(q);
        }
        for (class, list) in [(0_u8, &self.dc_tables), (1_u8, &self.ac_tables)] {
            for (id, tbl) in list.iter().enumerate() {
                let seg_len = (3 + 16 + tbl.values.len()) as u16;
                out.extend_from_slice(&[0xFF, 0xC4]);
                out.extend_from_slice(&seg_len.to_be_bytes());
                out.push((class << 4) | (id as u8));
                out.extend_from_slice(&tbl.bits);
                out.extend_from_slice(&tbl.values);
            }
        }
        if self.restart_interval > 0 {
            out.extend_from_slice(&[0xFF, 0xDD, 0x00, 0x04]);
            out.extend_from_slice(&self.restart_interval.to_be_bytes());
        }
    }

    fn write_header_from_tables(
        &self,
        hdr: &mut Vec<u8>,
        chunk: &ChunkInfo,
        include_sos: bool,
    ) -> TiffResult<()> {
        let comps = self.component_ids_and_samplings(chunk)?;
        let n_comp = comps.len();
        let w16 = u16_dim(chunk.width, "width")?;
        let h16 = u16_dim(chunk.rows, "rows")?;

        hdr.extend_from_slice(&[0xFF, 0xD8]); // SOI
        self.push_dqt_and_dht_segments(hdr);

        // SOF0
        let sof_len = (8 + 3 * n_comp) as u16;
        hdr.extend_from_slice(&[0xFF, 0xC0]);
        hdr.extend_from_slice(&sof_len.to_be_bytes());
        hdr.push(8); // baseline 8-bit precision
        hdr.extend_from_slice(&h16.to_be_bytes());
        hdr.extend_from_slice(&w16.to_be_bytes());
        hdr.push(n_comp as u8);
        for (i, &(cid, h, v)) in comps.iter().enumerate() {
            let qt_id = i.min(self.q_tables.len() - 1) as u8;
            hdr.push(cid);
            hdr.push((h << 4) | v);
            hdr.push(qt_id);
        }

        if include_sos {
            Self::append_sos(hdr, &comps, self.dc_tables.len(), self.ac_tables.len());
        }
        Ok(())
    }

    fn append_sos(hdr: &mut Vec<u8>, comps: &[(u8, u8, u8)], dc_len: usize, ac_len: usize) {
        let n_comp = comps.len();
        let sos_len = (6 + 2 * n_comp) as u16;
        hdr.extend_from_slice(&[0xFF, 0xDA]);
        hdr.extend_from_slice(&sos_len.to_be_bytes());
        hdr.push(n_comp as u8);
        for (i, &(cid, _, _)) in comps.iter().enumerate() {
            let dc_id = i.min(dc_len.saturating_sub(1)) as u8;
            let ac_id = i.min(ac_len.saturating_sub(1)) as u8;
            hdr.push(cid);
            hdr.push((dc_id << 4) | ac_id);
        }
        hdr.extend_from_slice(&[0x00, 0x3F, 0x00]);
    }

    fn write_header_from_interchange(
        &self,
        hdr: &mut Vec<u8>,
        preamble: &[u8],
        chunk: &ChunkInfo,
        include_sos: bool,
    ) -> TiffResult<()> {
        let scan = scan_jpeg_markers(preamble)?;
        let sof_pos = scan
            .sof_pos
            .ok_or_else(|| ojpeg_err("JPEGInterchangeFormat header missing SOF marker"))?;
        let base_slice = if include_sos {
            preamble
        } else if let Some(sos) = scan.sos_pos {
            &preamble[..sos]
        } else {
            preamble
        };
        let base_idx = hdr.len();
        hdr.extend_from_slice(base_slice);
        validate_sof_precision_and_patch(&mut hdr[base_idx..], sof_pos, chunk.width, chunk.rows)?;
        if include_sos && scan.sos_pos.is_none() {
            let comps = self.component_ids_and_samplings(chunk)?;
            let dc_n = scan.dc_table_count.max(1);
            let ac_n = scan.ac_table_count.max(1);
            Self::append_sos(hdr, &comps, dc_n, ac_n);
        }
        if !scan.saw_dri && self.restart_interval > 0 {
            let dri = [
                0xFF,
                0xDD,
                0x00,
                0x04,
                (self.restart_interval >> 8) as u8,
                self.restart_interval as u8,
            ];
            hdr.splice(base_idx + 2..base_idx + 2, dri);
        }
        Ok(())
    }

    fn assemble_chunk_stream<'a>(
        &self,
        input: &'a [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<(Cow<'a, [u8]>, usize)> {
        if input.starts_with(&[0xFF, 0xD8]) {
            let scan = scan_jpeg_markers(input)?;
            if scan.sof_pos.is_none() || scan.sos_pos.is_none() {
                return Err(ojpeg_err("OJPEG stream starting with SOI is missing SOF or SOS"));
            }
            if !self.has_loaded_tables() || (scan.saw_dqt && scan.saw_dht) {
                return Ok((Cow::Borrowed(input), 0));
            }
            let max_needed = input
                .len()
                .checked_add(self.encoded_tables_len() + 2)
                .ok_or_else(|| TiffError::integer_overflow("OJPEG"))?;
            let mut rebuilt = Vec::new();
            let tracked = tracker.try_reserve_vec(&mut rebuilt, max_needed, "OJPEG")?;
            rebuilt.extend_from_slice(&input[..2]);
            self.push_dqt_and_dht_segments(&mut rebuilt);
            rebuilt.extend_from_slice(&input[2..scan.header_end]);
            append_normalized_ecs(&mut rebuilt, &input[scan.header_end..]);
            return Ok((Cow::Owned(rebuilt), tracked));
        }

        let (include_sos, sos_prefix_len, ecs_slice) =
            if input.starts_with(&[0xFF, 0xDA]) && input.len() >= 4 {
                let sos_len = usize::from(u16::from_be_bytes([input[2], input[3]]));
                if sos_len < 6 || 2 + sos_len > input.len() {
                    return Err(ojpeg_err("truncated SOS header in OJPEG chunk"));
                }
                (false, 2 + sos_len, &input[2 + sos_len..])
            } else {
                (true, 0, input)
            };

        let header_bound = if self.has_loaded_tables() {
            2 + self.encoded_tables_len() + 22 + 16
        } else if let Some(pre) = &self.interchange_preamble {
            pre.len() + 22
        } else {
            return Err(ojpeg_err(if include_sos {
                "OJPEG raw chunk missing JPEGQTables/DCTables/ACTables and JPEGInterchangeFormat"
            } else {
                "OJPEG SOS chunk missing tables and JPEGInterchangeFormat"
            }));
        };
        let max_needed = header_bound
            .checked_add(sos_prefix_len)
            .and_then(|n| n.checked_add(ecs_slice.len()))
            .and_then(|n| n.checked_add(2))
            .ok_or_else(|| TiffError::integer_overflow("OJPEG"))?;
        let mut out = Vec::new();
        let tracked = tracker.try_reserve_vec(&mut out, max_needed, "OJPEG")?;
        let hdr_res = if self.has_loaded_tables() {
            self.write_header_from_tables(&mut out, chunk, include_sos)
        } else if let Some(pre) = &self.interchange_preamble {
            self.write_header_from_interchange(&mut out, pre, chunk, include_sos)
        } else {
            unreachable!("checked header source above")
        };
        if let Err(e) = hdr_res {
            Self::release_owned_stream(out, tracked, tracker);
            return Err(e);
        }
        if sos_prefix_len > 0 {
            out.extend_from_slice(&input[..sos_prefix_len]);
        }
        append_normalized_ecs(&mut out, ecs_slice);
        Ok((Cow::Owned(out), tracked))
    }

    fn release_owned_stream(buf: Vec<u8>, tracked: usize, tracker: &mut AllocTracker) {
        let extra = tracked.saturating_sub(buf.len());
        tracker.free_vec_bytes(buf);
        tracker.record_free(extra);
    }

    fn decode_assembled_chunk(
        &self,
        assembled: &[u8],
        compressed_len: usize,
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        let is_separate = chunk.planar_config == PLANARCONFIG_SEPARATE;
        let expected_components = if is_separate {
            1_i32
        } else {
            i32::from(chunk.samples_per_pixel)
        };

        let (decode_mode, expected_bytes) = if !is_separate
            && chunk.photometric == PHOTOMETRIC_YCBCR
            && chunk.samples_per_pixel == 3
        {
            let max_mem = effective_jpeg_max_mem_with_override(tracker, self.max_mem_bytes);
            let hdr = jpeg_bridge_peek_header(COMPRESSION_OJPEG, None, Some(assembled), max_mem)?;
            let sub = [u16::from(hdr.h_samp[0]), u16::from(hdr.v_samp[0])];
            let (_, total) = ycbcr_packed_layout(COMPRESSION_OJPEG, chunk.width, chunk.rows, sub)?;
            (JPEG_DECODE_MODE_RAW_YCBCR, total)
        } else {
            let total = checked_plane_bytes(
                COMPRESSION_OJPEG,
                chunk.width,
                chunk.rows,
                expected_components as usize,
            )?;
            (JPEG_DECODE_MODE_NATIVE, total)
        };

        CompressionBombGuard::new(self.max_ratio, 0)
            .check_output(compressed_len, expected_bytes as u64)?;
        check_out_capacity(COMPRESSION_OJPEG, self.name(), out.len(), expected_bytes)?;
        tracker.check_limit(expected_bytes, "OJPEGDecode")?;

        let max_mem = effective_jpeg_max_mem_with_override(tracker, self.max_mem_bytes);
        let written = jpeg_bridge_decode(
            COMPRESSION_OJPEG,
            None,
            assembled,
            chunk.width,
            chunk.rows,
            expected_components,
            decode_mode,
            true,
            max_mem,
            out,
        )?;
        if written < expected_bytes {
            out[written..expected_bytes].fill(0);
            return Ok(expected_bytes);
        }
        Ok(written)
    }
}

impl CompressionCodec for OjpegCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_OJPEG
    }

    fn name(&self) -> &str {
        "Old-style JPEG"
    }

    fn can_decode(&self) -> bool {
        true
    }

    fn can_encode(&self) -> bool {
        false
    }

    fn handles_fill_order(&self) -> bool {
        true
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.max_ratio = max_ratio;
    }

    fn is_upsampled(&self) -> bool {
        false
    }

    fn user_layout(
        &self,
        dir: &CodecDirSnapshot,
        width: u32,
        rows: u32,
        _is_encode: bool,
    ) -> TiffResult<Option<UserChunkLayout>> {
        if dir.photometric == PHOTOMETRIC_YCBCR
            && dir.planar_config == PLANARCONFIG_CONTIG
            && dir.samples_per_pixel == 3
        {
            let (row_bytes, expected_decoded_bytes) =
                ycbcr_packed_layout(COMPRESSION_OJPEG, width, rows, dir.ycbcr_subsampling)?;
            return Ok(Some(UserChunkLayout {
                row_bytes,
                expected_decoded_bytes,
                bits_per_sample: dir.bits_per_sample,
                sample_format: dir.sample_format,
            }));
        }
        Ok(None)
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_OJPEG)
    }

    fn fixup_tags(
        &mut self,
        dir: &mut CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        self.validate_proc()?;
        self.max_mem_bytes = effective_jpeg_max_mem(io.tracker());
        self.sync_from_dir(dir);

        if self.if_offset.is_some() {
            self.load_external_metadata(io)?;
        }

        // Probe SOF from JPEGInterchangeFormat or strip 0 for YCbCrSubSampling consistency.
        let mut tracked_probe = 0_usize;
        let mut owned_probe: Option<Vec<u8>> = None;
        let mut probe_from_preamble = false;
        if self.interchange_preamble.is_some() {
            probe_from_preamble = true;
        } else if io.strile_count() > 0 {
            if let (Ok(off), Ok(cnt)) = (io.strile_offset(0), io.strile_byte_count(0)) {
                if off > 0 && cnt > 0 {
                    let len = (cnt.min(MAX_INTERCHANGE_PROBE)) as usize;
                    let mut buf = Vec::new();
                    let tracked = io.tracker().try_reserve_vec(&mut buf, len, "OJPEG")?;
                    buf.resize(len, 0);
                    match io.read_raw_at(off, &mut buf) {
                        Ok(n) => {
                            buf.truncate(n);
                            if buf.starts_with(&[0xFF, 0xD8]) {
                                owned_probe = Some(buf);
                                tracked_probe = tracked;
                            } else {
                                drop(buf);
                                io.tracker().record_free(tracked);
                            }
                        }
                        Err(e) => {
                            drop(buf);
                            io.tracker().record_free(tracked);
                            return Err(e);
                        }
                    }
                }
            }
        }

        let peek_res = if probe_from_preamble {
            self.interchange_preamble
                .as_deref()
                .map(|stream| jpeg_bridge_peek_header(COMPRESSION_OJPEG, None, Some(stream), self.max_mem_bytes))
        } else {
            owned_probe
                .as_deref()
                .map(|stream| jpeg_bridge_peek_header(COMPRESSION_OJPEG, None, Some(stream), self.max_mem_bytes))
        };
        drop(owned_probe);
        io.tracker().record_free(tracked_probe);

        if let Some(Ok(hdr)) = peek_res {
            if hdr.saw_sof != 0
                && dir.photometric == PHOTOMETRIC_YCBCR
                && dir.planar_config == PLANARCONFIG_CONTIG
                && dir.samples_per_pixel == 3
                && hdr.num_components == 3
                && hdr.h_samp[1] == 1
                && hdr.v_samp[1] == 1
                && hdr.h_samp[2] == 1
                && hdr.v_samp[2] == 1
            {
                let sub = [u16::from(hdr.h_samp[0]), u16::from(hdr.v_samp[0])];
                if matches!(sub[0], 1 | 2 | 4)
                    && matches!(sub[1], 1 | 2 | 4)
                    && sub != dir.ycbcr_subsampling
                {
                    io.emit_diagnostic(&Diagnostic::warning(
                        "OJPEGSubsampling",
                        "Subsampling tag is not set or wrong, using OJPEG sampling (%u, %u)",
                        vec![DiagArg::U32(u32::from(sub[0])), DiagArg::U32(u32::from(sub[1]))],
                    ));
                    dir.ycbcr_subsampling = sub;
                    self.ycbcr_subsampling = sub;
                }
            }
        }
        Ok(())
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        if dir.bits_per_sample != 8 {
            return Err(TiffError::Unsupported(format!(
                "OJPEG only supports 8-bit samples, got BitsPerSample={}",
                dir.bits_per_sample
            )));
        }
        self.validate_proc()?;
        if dir.samples_per_pixel == 0
            || (dir.planar_config == PLANARCONFIG_CONTIG && !matches!(dir.samples_per_pixel, 1 | 3 | 4))
        {
            return Err(TiffError::Unsupported(format!(
                "OJPEG unsupported SamplesPerPixel={}",
                dir.samples_per_pixel
            )));
        }
        if dir.photometric == PHOTOMETRIC_YCBCR && dir.planar_config == PLANARCONFIG_CONTIG {
            if dir.samples_per_pixel != 3 {
                return Err(ojpeg_err(format!(
                    "YCbCr OJPEG requires SamplesPerPixel=3, got {}",
                    dir.samples_per_pixel
                )));
            }
            validate_ycbcr_subsampling(COMPRESSION_OJPEG, dir.ycbcr_subsampling)?;
        }
        self.max_mem_bytes = effective_jpeg_max_mem(io.tracker());
        self.sync_from_dir(dir);
        self.load_external_metadata(io)?;
        if let Some(pre) = &self.interchange_preamble {
            if let Ok(hdr) = jpeg_bridge_peek_header(COMPRESSION_OJPEG, None, Some(pre), self.max_mem_bytes) {
                if hdr.saw_sof != 0 && hdr.data_precision != 8 {
                    return Err(TiffError::Unsupported(format!(
                        "OJPEG only supports 8-bit precision, got {}",
                        hdr.data_precision
                    )));
                }
            }
        }
        Ok(())
    }

    fn setup_encode(&mut self, _dir: &CodecDirSnapshot) -> TiffResult<()> {
        Err(TiffError::Unsupported(
            "Old-style JPEG encoding is not supported (use COMPRESSION_JPEG)".to_owned(),
        ))
    }

    fn pre_decode(&mut self, sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        self.current_sample = sample;
        self.sync_from_dir(dir);
        Ok(())
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_JPEGPROC => {
                let p = parse_u16_field(tag, &val)?;
                self.jpeg_proc = Some(p);
                Ok(true)
            }
            TIFFTAG_JPEGIFOFFSET => {
                let off = parse_u64_field(tag, &val)?;
                if self.if_offset != Some(off) {
                    self.interchange_preamble = None;
                    self.interchange_stream = None;
                }
                self.if_offset = Some(off);
                Ok(true)
            }
            TIFFTAG_JPEGIFBYTECOUNT => {
                let cnt = parse_u64_field(tag, &val)?;
                if self.if_byte_count != Some(cnt) {
                    self.interchange_stream = None;
                }
                self.if_byte_count = Some(cnt);
                Ok(true)
            }
            TIFFTAG_JPEGRESTARTINTERVAL => {
                self.restart_interval = parse_u16_field(tag, &val)?;
                self.restart_interval_set = true;
                Ok(true)
            }
            TIFFTAG_JPEGQTABLES => {
                self.q_table_offsets = parse_u64_offsets(tag, &val)?;
                self.q_tables.clear();
                Ok(true)
            }
            TIFFTAG_JPEGDCTABLES => {
                self.dc_table_offsets = parse_u64_offsets(tag, &val)?;
                self.dc_tables.clear();
                Ok(true)
            }
            TIFFTAG_JPEGACTABLES => {
                self.ac_table_offsets = parse_u64_offsets(tag, &val)?;
                self.ac_tables.clear();
                Ok(true)
            }
            TIFFTAG_PHOTOMETRIC => {
                if let Some(p) = val.as_u16() {
                    self.photometric = p;
                }
                Ok(false)
            }
            TIFFTAG_SAMPLESPERPIXEL => {
                if let Some(s) = val.as_u16() {
                    self.samples_per_pixel = s;
                }
                Ok(false)
            }
            TIFFTAG_PLANARCONFIG => {
                if let Some(pc) = val.as_u16() {
                    self.planar_config = pc;
                }
                Ok(false)
            }
            TIFFTAG_BITSPERSAMPLE => {
                if let Some(b) = val.as_u16() {
                    self.bits_per_sample = b;
                }
                Ok(false)
            }
            TIFFTAG_YCBCRSUBSAMPLING => {
                if let Some(sub) = val.as_u16_slice() {
                    if sub.len() >= 2 {
                        self.ycbcr_subsampling = [sub[0], sub[1]];
                    }
                }
                Ok(false)
            }
            TIFFTAG_IMAGELENGTH => {
                if let Some(len) = val.as_u32() {
                    self.image_length = len;
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_JPEGPROC => self.jpeg_proc.map(CodecFieldVal::U16),
            TIFFTAG_JPEGIFOFFSET => self.if_offset.map(CodecFieldVal::U64),
            TIFFTAG_JPEGIFBYTECOUNT => self.if_byte_count.map(CodecFieldVal::U64),
            TIFFTAG_JPEGRESTARTINTERVAL => {
                self.restart_interval_set.then_some(CodecFieldVal::U16(self.restart_interval))
            }
            TIFFTAG_JPEGQTABLES if !self.q_table_offsets.is_empty() => {
                Some(encode_u64_offsets(&self.q_table_offsets))
            }
            TIFFTAG_JPEGDCTABLES if !self.dc_table_offsets.is_empty() => {
                Some(encode_u64_offsets(&self.dc_table_offsets))
            }
            TIFFTAG_JPEGACTABLES if !self.ac_table_offsets.is_empty() => {
                Some(encode_u64_offsets(&self.ac_table_offsets))
            }
            _ => None,
        }
    }

    fn print_dir(&self, out: &mut dyn fmt::Write, _flags: u32) -> fmt::Result {
        if let Some(proc_val) = self.jpeg_proc {
            writeln!(out, "  JPEG Proc: {proc_val}")?;
        }
        if let Some(off) = self.if_offset {
            writeln!(
                out,
                "  JPEG Interchange Format: offset {off}, length {}",
                self.if_byte_count.unwrap_or(0)
            )?;
        }
        if self.restart_interval_set {
            writeln!(out, "  JPEG Restart Interval: {}", self.restart_interval)?;
        }
        if !self.q_table_offsets.is_empty() {
            writeln!(out, "  JPEG QTables: {} tables", self.q_table_offsets.len())?;
        }
        if !self.dc_table_offsets.is_empty() {
            writeln!(out, "  JPEG DC Tables: {} tables", self.dc_table_offsets.len())?;
        }
        if !self.ac_table_offsets.is_empty() {
            writeln!(out, "  JPEG AC Tables: {} tables", self.ac_table_offsets.len())?;
        }
        Ok(())
    }

    fn cleanup(&mut self) {
        *self = Self::new();
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        if chunk.bits_per_sample != 8 {
            return Err(TiffError::Unsupported(format!(
                "OJPEG only supports 8-bit samples, got BitsPerSample={}",
                chunk.bits_per_sample
            )));
        }
        self.validate_proc()?;
        if chunk.width == 0 || chunk.rows == 0 {
            return Err(ojpeg_err("OJPEG chunk width and rows must be non-zero"));
        }
        let effective_input = if input.is_empty() {
            let stream = self
                .interchange_stream
                .as_deref()
                .ok_or_else(|| ojpeg_err("empty OJPEG input chunk"))?;
            if chunk.index != 0 {
                return Err(ojpeg_err(
                    "OJPEG JPEGInterchangeFormat-only image supports single chunk 0",
                ));
            }
            stream
        } else {
            input
        };
        let (assembled, tracked) = self.assemble_chunk_stream(effective_input, chunk, tracker)?;
        let res = self.decode_assembled_chunk(
            assembled.as_ref(),
            effective_input.len(),
            out,
            chunk,
            tracker,
        );
        if let Cow::Owned(buf) = assembled {
            Self::release_owned_stream(buf, tracked, tracker);
        }
        res
    }

    fn encode_chunk(
        &mut self,
        _input: &[u8],
        _out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        Err(TiffError::Unsupported(
            "Old-style JPEG encoding is not supported (use COMPRESSION_JPEG)".to_owned(),
        ))
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

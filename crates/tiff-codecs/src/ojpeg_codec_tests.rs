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

use std::sync::Mutex;

use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{Diagnostic, TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_OJPEG, FILLORDER_LSB2MSB, JPEGPROC_BASELINE, JPEGPROC_LOSSLESS,
    PHOTOMETRIC_MINISBLACK, PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_RGB, PHOTOMETRIC_SEPARATED,
    PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG, PLANARCONFIG_SEPARATE, SAMPLEFORMAT_UINT,
    TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_FILLORDER, TIFFTAG_IMAGELENGTH,
    TIFFTAG_IMAGEWIDTH, TIFFTAG_JPEGACTABLES, TIFFTAG_JPEGDCTABLES, TIFFTAG_JPEGIFBYTECOUNT,
    TIFFTAG_JPEGIFOFFSET, TIFFTAG_JPEGPROC, TIFFTAG_JPEGQTABLES, TIFFTAG_JPEGRESTARTINTERVAL,
    TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLESPERPIXEL,
    TIFFTAG_TILELENGTH, TIFFTAG_TILEWIDTH, TIFFTAG_YCBCRSUBSAMPLING,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext, NoopCodecIoContext};
use tiff_io::directory::TiffDocument;
use tiff_io::stream::MemoryIo;
use tiff_io::tag_value::TagValue;

use super::*;
use crate::jpeg_codec::{
    jpeg_bridge_decode, jpeg_bridge_encode_image, JPEG_ENC_MODE_CMYK, JPEG_ENC_MODE_GRAY,
    JPEG_ENC_MODE_RGB, JPEG_ENC_MODE_UNKNOWN, JPEG_ENC_MODE_YCBCR_FROM_RGB,
};
use crate::pipeline::TiffPipeline;
use crate::registry::CodecRegistry;

fn default_ojpeg_dir(width: u32, length: u32, spp: u16, photometric: u16) -> CodecDirSnapshot {
    CodecDirSnapshot {
        width,
        length,
        rows_per_strip: length,
        bits_per_sample: 8,
        samples_per_pixel: spp,
        sample_format: SAMPLEFORMAT_UINT,
        planar_config: PLANARCONFIG_CONTIG,
        photometric,
        compression: COMPRESSION_OJPEG,
        ycbcr_subsampling: [2, 2],
        ..Default::default()
    }
}

fn make_chunk(width: u32, rows: u32, spp: u16, photometric: u16, planar: u16) -> ChunkInfo {
    ChunkInfo {
        index: 0,
        width,
        rows,
        bits_per_sample: 8,
        samples_per_pixel: spp,
        sample_format: SAMPLEFORMAT_UINT,
        planar_config: planar,
        photometric,
        ..ChunkInfo::default()
    }
}

fn assert_max_diff(a: &[u8], b: &[u8], max_tol: u8) {
    assert_eq!(a.len(), b.len(), "buffer length mismatch");
    let worst = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| x.abs_diff(y))
        .max()
        .unwrap_or(0);
    assert!(
        worst <= max_tol,
        "max pixel error {worst} exceeded tolerance {max_tol}"
    );
}

struct BufCodecIo {
    data: Vec<u8>,
    strip0: (u64, u64),
    tracker: AllocTracker,
    diags: Mutex<Vec<Diagnostic>>,
}

impl BufCodecIo {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            strip0: (0, 0),
            tracker: AllocTracker::default(),
            diags: Mutex::new(Vec::new()),
        }
    }
}

impl CodecIoContext for BufCodecIo {
    fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        let off = usize::try_from(offset).unwrap_or(usize::MAX);
        if off >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - off);
        buf[..n].copy_from_slice(&self.data[off..off + n]);
        Ok(n)
    }

    fn strile_offset(&mut self, _index: u64) -> TiffResult<u64> {
        Ok(self.strip0.0)
    }

    fn strile_count(&self) -> u64 {
        1
    }

    fn strile_byte_count(&mut self, _index: u64) -> TiffResult<u64> {
        Ok(self.strip0.1)
    }

    fn emit_diagnostic(&self, diag: &Diagnostic) {
        self.diags.lock().expect("lock diags").push(diag.clone());
    }

    fn tracker(&mut self) -> &mut AllocTracker {
        &mut self.tracker
    }
}

struct ParsedJpegParts {
    q_tables: Vec<[u8; 64]>,
    dc_tables: Vec<(u8, Vec<u8>)>,
    ac_tables: Vec<(u8, Vec<u8>)>,
    sos_and_ecs: Vec<u8>,
    ecs: Vec<u8>,
}

fn split_jpeg_stream(jpeg: &[u8]) -> ParsedJpegParts {
    let mut q_tables = Vec::new();
    let mut dc_tables = Vec::new();
    let mut ac_tables = Vec::new();
    let mut i = 2_usize;
    let mut sos_pos = 0_usize;
    let mut ecs_pos = 0_usize;
    while i + 3 < jpeg.len() {
        assert_eq!(jpeg[i], 0xFF);
        let m = jpeg[i + 1];
        let seg_len = usize::from(u16::from_be_bytes([jpeg[i + 2], jpeg[i + 3]]));
        let body = &jpeg[i + 4..i + 2 + seg_len];
        match m {
            0xDB => {
                let mut pos = 0_usize;
                while pos + 65 <= body.len() {
                    assert_eq!(body[pos] >> 4, 0);
                    let mut q = [0_u8; 64];
                    q.copy_from_slice(&body[pos + 1..pos + 65]);
                    q_tables.push(q);
                    pos += 65;
                }
            }
            0xC4 => {
                let mut pos = 0_usize;
                while pos + 17 <= body.len() {
                    let info = body[pos];
                    let class = info >> 4;
                    let bits = &body[pos + 1..pos + 17];
                    let cnt: usize = bits.iter().map(|&b| usize::from(b)).sum();
                    let raw = body[pos + 1..pos + 17 + cnt].to_vec();
                    if class == 0 {
                        dc_tables.push((info & 0x0F, raw));
                    } else {
                        ac_tables.push((info & 0x0F, raw));
                    }
                    pos += 17 + cnt;
                }
            }
            0xDA => {
                sos_pos = i;
                ecs_pos = i + 2 + seg_len;
                break;
            }
            _ => {}
        }
        i += 2 + seg_len;
    }
    let ecs_end = jpeg.len().saturating_sub(2);
    let ecs = if jpeg.ends_with(&[0xFF, 0xD9]) {
        jpeg[ecs_pos..ecs_end].to_vec()
    } else {
        jpeg[ecs_pos..].to_vec()
    };
    ParsedJpegParts {
        q_tables,
        dc_tables,
        ac_tables,
        sos_and_ecs: jpeg[sos_pos..].to_vec(),
        ecs,
    }
}

/// Builds a minimal classic little-endian TIFF container with a single `COMPRESSION_OJPEG` IFD
/// pointing to an embedded JFIF stream so we can test IFD parsing and end-to-end decoding.
fn build_ojpeg_tiff_file(width: u32, height: u32, spp: u16, phot: u16, jfif: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // TIFF header: II, 42, first IFD offset
    out.extend_from_slice(b"II\x2A\x00\x00\x00\x00\x00");

    // Place pixel JFIF payload right after header
    let data_offset = 16_u32;
    out.resize(data_offset as usize, 0);
    out.extend_from_slice(jfif);
    if out.len() % 2 != 0 {
        out.push(0);
    }

    let bps_offset = if spp > 1 {
        let off = out.len() as u32;
        for _ in 0..spp {
            out.extend_from_slice(&8_u16.to_le_bytes());
        }
        off
    } else {
        8_u32
    };

    let ifd_offset = out.len() as u32;
    out[4..8].copy_from_slice(&ifd_offset.to_le_bytes());

    let mut entries: Vec<(u16, u16, u32, u32)> = vec![
        (256, 4, 1, width),
        (257, 4, 1, height),
        (258, 3, u32::from(spp), bps_offset),
        (259, 3, 1, u32::from(COMPRESSION_OJPEG)),
        (262, 3, 1, u32::from(phot)),
        (273, 4, 1, data_offset),
        (277, 3, 1, u32::from(spp)),
        (278, 4, 1, height),
        (279, 4, 1, jfif.len() as u32),
        (284, 3, 1, u32::from(PLANARCONFIG_CONTIG)),
        (512, 3, 1, u32::from(JPEGPROC_BASELINE)),
        (513, 4, 1, data_offset),
        (514, 4, 1, jfif.len() as u32),
    ];
    if phot == PHOTOMETRIC_YCBCR {
        entries.push((530, 3, 2, (2_u32) | (2_u32 << 16)));
    }
    entries.sort_by_key(|e| e.0);

    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (tag, ty, cnt, val) in entries {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&cnt.to_le_bytes());
        out.extend_from_slice(&val.to_le_bytes());
    }
    out.extend_from_slice(&0_u32.to_le_bytes()); // next IFD = 0
    out
}

#[test]
fn test_ojpeg_basics_tags_decode_only_and_print_dir() {
    let mut codec = OjpegCodec::default();
    assert_eq!(codec.scheme(), COMPRESSION_OJPEG);
    assert_eq!(codec.name(), "Old-style JPEG");
    assert!(codec.can_decode());
    assert!(!codec.can_encode());
    assert!(!codec.is_upsampled());
    assert_eq!(codec.ycbcr_subsampling(), [2, 2]);
    assert!(codec.codec_fields().iter().any(|f| f.tag == TIFFTAG_JPEGPROC));
    assert!(codec.codec_fields().iter().any(|f| f.tag == TIFFTAG_JPEGQTABLES));
    assert!(codec.codec_fields().iter().any(|f| f.tag == TIFFTAG_JPEGDCTABLES));
    assert!(codec.codec_fields().iter().any(|f| f.tag == TIFFTAG_JPEGACTABLES));

    let dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    assert!(matches!(codec.setup_encode(&dir), Err(TiffError::Unsupported(_))));
    let chunk = make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
    assert!(matches!(
        codec.encode_chunk(&[0; 16], &mut Vec::new(), &chunk, &mut AllocTracker::default()),
        Err(TiffError::Unsupported(_))
    ));
    let mut wdir = dir.clone();
    wdir.read_mode = false;
    codec
        .fixup_tags(&mut wdir, &mut NoopCodecIoContext::default())
        .unwrap();
    assert!(codec.handles_fill_order());

    // user_layout: raw packed for contig YCbCr, None for RGB / Separate
    assert!(codec.user_layout(&dir, 16, 16, false).unwrap().is_some());
    let rgb_dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_RGB);
    assert!(codec.user_layout(&rgb_dir, 16, 16, false).unwrap().is_none());

    // Directory mirror tags
    assert!(!codec
        .vset_field(TIFFTAG_PHOTOMETRIC, CodecFieldVal::U16(PHOTOMETRIC_RGB))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_SAMPLESPERPIXEL, CodecFieldVal::U16(3))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_PLANARCONFIG, CodecFieldVal::U16(PLANARCONFIG_CONTIG))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_BITSPERSAMPLE, CodecFieldVal::U16(8))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_YCBCRSUBSAMPLING, CodecFieldVal::U16Slice(vec![2, 1]))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_YCBCRSUBSAMPLING, CodecFieldVal::U16Slice(vec![2]))
        .unwrap());
    assert_eq!(codec.ycbcr_subsampling(), [2, 1]);
    assert!(!codec
        .vset_field(TIFFTAG_IMAGELENGTH, CodecFieldVal::U32(32))
        .unwrap());
    assert!(!codec
        .vset_field(TIFFTAG_COMPRESSION, CodecFieldVal::U16(6))
        .unwrap());

    // OJPEG tag variants & validation errors
    assert!(codec
        .vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::U32(u32::from(JPEGPROC_BASELINE)))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGPROC),
        Some(CodecFieldVal::U16(JPEGPROC_BASELINE))
    );
    assert!(codec
        .vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::I32(i32::from(JPEGPROC_BASELINE)))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::U32(u32::from(u16::MAX) + 1))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::I32(-1))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::Bytes(vec![1]))
        .is_err());

    assert!(codec
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U32(100))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGIFOFFSET),
        Some(CodecFieldVal::U64(100))
    );
    assert!(codec
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(200))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGIFBYTECOUNT, CodecFieldVal::U16(512))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGIFBYTECOUNT, CodecFieldVal::I32(1024))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGIFBYTECOUNT),
        Some(CodecFieldVal::U64(1024))
    );
    assert!(codec
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::I32(-5))
        .is_err());

    assert!(codec
        .vset_field(TIFFTAG_JPEGRESTARTINTERVAL, CodecFieldVal::U16(4))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGRESTARTINTERVAL),
        Some(CodecFieldVal::U16(4))
    );

    assert!(codec
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![10, 20]))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGQTABLES),
        Some(CodecFieldVal::U32Slice(vec![10, 20]))
    );
    assert!(codec
        .vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U16Slice(vec![30]))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32(30))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U16(30))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::I32(30))
        .unwrap());
    assert!(codec
        .vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U64(40))
        .unwrap());
    let big_off = (u64::from(u32::MAX) + 7).to_le_bytes().to_vec();
    assert!(codec
        .vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::Bytes(big_off.clone()))
        .unwrap());
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGACTABLES),
        Some(CodecFieldVal::Bytes(big_off))
    );
    assert!(codec
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![]))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![1, 2, 3, 4]))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![1, 2, 3]))
        .is_ok());
    assert!(codec
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![0]))
        .is_err());
    assert!(codec
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::Bytes(vec![1, 2, 3]))
        .is_err());

    let mut printed = String::new();
    codec.print_dir(&mut printed, 0).unwrap();
    assert!(printed.contains("JPEG Proc: 1"));
    assert!(printed.contains("JPEG Interchange Format:"));
    assert!(printed.contains("JPEG Restart Interval: 4"));
    assert!(printed.contains("JPEG QTables:"));
    assert!(printed.contains("JPEG DC Tables:"));
    assert!(printed.contains("JPEG AC Tables:"));
    assert_eq!(codec.vget_field(TIFFTAG_COMPRESSION), None);

    let cloned = codec.clone_codec();
    assert_eq!(
        cloned.vget_field(TIFFTAG_JPEGRESTARTINTERVAL),
        Some(CodecFieldVal::U16(4))
    );

    codec.set_max_ratio(50);
    codec.cleanup();
    assert_eq!(codec.vget_field(TIFFTAG_JPEGPROC), None);
    let mut empty_print = String::new();
    codec.print_dir(&mut empty_print, 0).unwrap();
    assert!(empty_print.is_empty());
}

#[test]
fn test_ojpeg_multi_strip_reconstructed_tables_and_restart_markers() {
    // Construct two 16x16 RGB strips encoded with restart_interval = 2 (producing multiple RST markers)
    let (w, strip_h) = (16_u32, 16_u32);
    let rgb0: Vec<u8> = (0..(w * strip_h * 3))
        .map(|i| ((i * 11 + 20) % 210 + 20) as u8)
        .collect();
    let rgb1: Vec<u8> = (0..(w * strip_h * 3))
        .map(|i| ((i * 7 + 90) % 190 + 30) as u8)
        .collect();
    let j0 = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb0,
        w,
        strip_h,
        3,
        JPEG_ENC_MODE_RGB,
        95,
        0,
        1,
        1,
        2,
        -1,
        0,
    )
    .unwrap();
    let j1 = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb1,
        w,
        strip_h,
        3,
        JPEG_ENC_MODE_RGB,
        95,
        0,
        1,
        1,
        2,
        -1,
        0,
    )
    .unwrap();

    let p0 = split_jpeg_stream(j0.as_slice());
    let p1 = split_jpeg_stream(j1.as_slice());
    assert!(p0.ecs.windows(2).any(|w| w[0] == 0xFF && (0xD0..=0xD7).contains(&w[1])));

    // Place Q, DC, and AC raw TIFF 6.0 §22 tables in a synthetic file backing store.
    let mut file_buf = vec![0_u8; 32];
    let mut q_offs = Vec::new();
    for qt in &p0.q_tables {
        q_offs.push(file_buf.len() as u64);
        file_buf.extend_from_slice(qt);
    }
    let mut dc_offs = Vec::new();
    for (_, raw) in &p0.dc_tables {
        dc_offs.push(file_buf.len() as u64);
        file_buf.extend_from_slice(raw);
    }
    let mut ac_offs = Vec::new();
    for (_, raw) in &p0.ac_tables {
        ac_offs.push(file_buf.len() as u64);
        file_buf.extend_from_slice(raw);
    }

    // Mutate strip 1's raw ECS: add leading FF FF D3, renumber internal RST markers offset by 5,
    // and add trailing FF D7 (without EOI) to exercise append_normalized_ecs thoroughly.
    let mut ecs1_mutated = vec![0xFF, 0xFF, 0xD3];
    let mut src_idx = 0_usize;
    let mut fake_rst = 5_u8;
    while src_idx < p1.ecs.len() {
        if p1.ecs[src_idx] == 0xFF && src_idx + 1 < p1.ecs.len() && (0xD0..=0xD7).contains(&p1.ecs[src_idx + 1]) {
            ecs1_mutated.push(0xFF);
            ecs1_mutated.push(0xD0 + (fake_rst & 7));
            fake_rst = fake_rst.wrapping_add(1);
            src_idx += 2;
        } else {
            ecs1_mutated.push(p1.ecs[src_idx]);
            src_idx += 1;
        }
    }
    ecs1_mutated.extend_from_slice(&[0xFF, 0xD7]);

    let mut io = BufCodecIo::new(file_buf);
    let mut dec = OjpegCodec::new();
    let mut dir = default_ojpeg_dir(w, strip_h * 2, 3, PHOTOMETRIC_RGB);
    dir.rows_per_strip = strip_h;
    dec.vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::U16(JPEGPROC_BASELINE))
        .unwrap();
    dec.vset_field(TIFFTAG_JPEGRESTARTINTERVAL, CodecFieldVal::U16(2))
        .unwrap();
    dec.vset_field(
        TIFFTAG_JPEGQTABLES,
        CodecFieldVal::U32Slice(q_offs.iter().map(|&v| v as u32).collect()),
    )
    .unwrap();
    dec.vset_field(
        TIFFTAG_JPEGDCTABLES,
        CodecFieldVal::U32Slice(dc_offs.iter().map(|&v| v as u32).collect()),
    )
    .unwrap();
    dec.vset_field(
        TIFFTAG_JPEGACTABLES,
        CodecFieldVal::U32Slice(ac_offs.iter().map(|&v| v as u32).collect()),
    )
    .unwrap();

    dec.fixup_tags(&mut dir, &mut io).unwrap();
    dec.setup_decode(&dir, &mut io).unwrap();
    dec.pre_decode(0, &dir).unwrap();

    let mut tr = AllocTracker::default();
    let chunk = make_chunk(w, strip_h, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    let mut out0 = vec![0_u8; rgb0.len()];
    assert_eq!(dec.decode_chunk(&p0.ecs, &mut out0, &chunk, &mut tr).unwrap(), out0.len());
    assert_max_diff(&rgb0, &out0, 24);

    let mut out1 = vec![0_u8; rgb1.len()];
    assert_eq!(
        dec.decode_chunk(&ecs1_mutated, &mut out1, &chunk, &mut tr).unwrap(),
        out1.len()
    );
    assert_max_diff(&rgb1, &out1, 24);

    // Also verify SOS-prefixed chunk input (`0xFF 0xDA ...`) with loaded external tables
    let mut out_sos = vec![0_u8; rgb0.len()];
    assert_eq!(
        dec.decode_chunk(&p0.sos_and_ecs, &mut out_sos, &chunk, &mut tr).unwrap(),
        out_sos.len()
    );
    assert_max_diff(&rgb0, &out_sos, 24);

    // And verify SOI-prefixed chunk input stripped of its inline DQT/DHT (injects loaded tables!)
    let j0s = j0.as_slice();
    let sof_pos = j0s.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    let mut tableless_soi = vec![0xFF, 0xD8];
    tableless_soi.extend_from_slice(&j0s[sof_pos..j0s.len() - 2]); // omit EOI too -> covers no-EOI path
    let mut out_inj = vec![0_u8; rgb0.len()];
    assert_eq!(
        dec.decode_chunk(&tableless_soi, &mut out_inj, &chunk, &mut tr).unwrap(),
        out_inj.len()
    );
    assert_max_diff(&rgb0, &out_inj, 24);
}

#[test]
fn test_ojpeg_interchange_format_gray_ycbcr_cmyk_separate_and_pipeline() {
    let mut tr = AllocTracker::default();
    let (w, h) = (16_u32, 16_u32);

    // 1. Real TIFF file with OJPEG IFD parsed by TiffDocument + decoded through TiffPipeline.
    // Upstream tif_dirread.c coerces 3-spp PHOTOMETRIC_RGB in OJPEG to PHOTOMETRIC_YCBCR.
    let rgb: Vec<u8> = (0..(w * h * 3))
        .map(|i| ((i * 9 + 40) % 180 + 32) as u8)
        .collect();
    let expected_ycbcr: Vec<u8> = rgb
        .chunks_exact(3)
        .flat_map(|p| {
            let (r, g, b) = (f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
            [
                (0.299 * r + 0.587 * g + 0.114 * b).round().clamp(0.0, 255.0) as u8,
                (128.0 - 0.168736 * r - 0.331264 * g + 0.5 * b)
                    .round()
                    .clamp(0.0, 255.0) as u8,
                (128.0 + 0.5 * r - 0.418688 * g - 0.081312 * b)
                    .round()
                    .clamp(0.0, 255.0) as u8,
            ]
        })
        .collect();
    let full_ycbcr_jfif = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb,
        w,
        h,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        95,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let tiff_bytes = build_ojpeg_tiff_file(w, h, 3, PHOTOMETRIC_RGB, full_ycbcr_jfif.as_slice());

    let doc_check = TiffDocument::open_with_options(
        Box::new(MemoryIo::read_only(tiff_bytes.clone(), "ojpeg_ifd")),
        "r",
        OpenOptions::default(),
        std::sync::Arc::new(tiff_io::stream::NoopDiagnosticHandler),
        None,
    )
    .unwrap();
    assert_eq!(doc_check.codec_snapshot().compression, COMPRESSION_OJPEG);
    assert_eq!(doc_check.codec_snapshot().photometric, PHOTOMETRIC_YCBCR);

    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(OjpegCodec::new()));
    let mut pipe = TiffPipeline::open_with_options(
        Box::new(MemoryIo::read_only(tiff_bytes, "ojpeg_pipe")),
        "r",
        OpenOptions::default(),
        std::sync::Arc::new(tiff_io::stream::NoopDiagnosticHandler),
        reg,
    )
    .unwrap();
    assert_eq!(
        pipe.get_field(TIFFTAG_PHOTOMETRIC).and_then(|v| v.as_u16()),
        Some(PHOTOMETRIC_YCBCR)
    );
    let mut pipe_out = vec![0_u8; expected_ycbcr.len()];
    assert_eq!(
        pipe.read_encoded_strip(0, &mut pipe_out).unwrap(),
        expected_ycbcr.len()
    );
    assert_max_diff(&expected_ycbcr, &pipe_out, 24);

    // 2. JPEGInterchangeFormat preamble-only (with SOS omitted + patched height < full image length)
    let full_rgb_jfif = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb,
        w,
        h,
        3,
        JPEG_ENC_MODE_RGB,
        95,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let j_parts = split_jpeg_stream(full_rgb_jfif.as_slice());
    let sos_pos = full_rgb_jfif
        .as_slice()
        .windows(2)
        .position(|w| w == [0xFF, 0xDA])
        .unwrap();
    let mut buf = vec![0_u8; 16];
    let if_off = buf.len() as u64;
    // Patch SOF0 height to 32 (full image) while strip chunk requests height 16!
    let mut pre_no_sos = full_rgb_jfif.as_slice()[..sos_pos].to_vec();
    let sof_pos = pre_no_sos.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    pre_no_sos[sof_pos + 5..sof_pos + 7].copy_from_slice(&32_u16.to_be_bytes());
    let pre_len = pre_no_sos.len() as u64;
    buf.extend_from_slice(&pre_no_sos);

    let mut io = BufCodecIo::new(buf);
    let mut dec = OjpegCodec::new();
    let mut dir = default_ojpeg_dir(w, 32, 3, PHOTOMETRIC_RGB);
    dir.rows_per_strip = h;
    dec.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(if_off))
        .unwrap();
    dec.vset_field(TIFFTAG_JPEGIFBYTECOUNT, CodecFieldVal::U64(pre_len))
        .unwrap();
    dec.vset_field(TIFFTAG_JPEGRESTARTINTERVAL, CodecFieldVal::U16(0))
        .unwrap();
    dec.fixup_tags(&mut dir, &mut io).unwrap();
    dec.setup_decode(&dir, &mut io).unwrap();

    let chunk = make_chunk(w, h, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    let mut got_raw = vec![0_u8; rgb.len()];
    assert_eq!(dec.decode_chunk(&j_parts.ecs, &mut got_raw, &chunk, &mut tr).unwrap(), rgb.len());
    assert_max_diff(&rgb, &got_raw, 24);

    // Same preamble now using SOS-prefixed strip input & DRI injection when restart_interval > 0
    dec.vset_field(TIFFTAG_JPEGRESTARTINTERVAL, CodecFieldVal::U16(4))
        .unwrap();
    let j_ri = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb,
        w,
        h,
        3,
        JPEG_ENC_MODE_RGB,
        95,
        0,
        1,
        1,
        4,
        -1,
        0,
    )
    .unwrap();
    let p_ri = split_jpeg_stream(j_ri.as_slice());
    let mut got_ri = vec![0_u8; rgb.len()];
    assert_eq!(dec.decode_chunk(&p_ri.sos_and_ecs, &mut got_ri, &chunk, &mut tr).unwrap(), rgb.len());
    assert_max_diff(&rgb, &got_ri, 24);

    // 3. YCbCr [2,1] subsampling auto-fixup + raw YCbCr packed decode + Gray + CMYK + Unknown + Separate
    let ycbcr_21 = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb,
        w,
        h,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        95,
        0,
        2,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut buf21 = vec![0_u8; 16];
    buf21.extend_from_slice(ycbcr_21.as_slice());
    let mut io21 = BufCodecIo::new(buf21);
    io21.strip0 = (16, ycbcr_21.as_slice().len() as u64);
    let mut ydec = OjpegCodec::new();
    let mut ydir = default_ojpeg_dir(w, h, 3, PHOTOMETRIC_YCBCR);
    ydir.ycbcr_subsampling = [2, 2]; // intentionally mismatched to trigger OJPEGSubsampling warning
    ydec.fixup_tags(&mut ydir, &mut io21).unwrap();
    assert_eq!(ydir.ycbcr_subsampling, [2, 1]);
    assert!(io21
        .diags
        .lock()
        .expect("lock diags")
        .iter()
        .any(|d| d.is_warning && d.module == "OJPEGSubsampling"));
    ydec.setup_decode(&ydir, &mut io21).unwrap();
    let (_, yraw_len) = ycbcr_packed_layout(COMPRESSION_OJPEG, w, h, [2, 1]).unwrap();
    let mut yraw_out = vec![0_u8; yraw_len];
    let ychunk = make_chunk(w, h, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
    assert_eq!(
        ydec.decode_chunk(ycbcr_21.as_slice(), &mut yraw_out, &ychunk, &mut tr)
            .unwrap(),
        yraw_len
    );
    let mut yraw_ref = vec![0_u8; yraw_len];
    jpeg_bridge_decode(
        COMPRESSION_OJPEG,
        None,
        ycbcr_21.as_slice(),
        w,
        h,
        3,
        JPEG_DECODE_MODE_RAW_YCBCR,
        true,
        0,
        &mut yraw_ref,
    )
    .unwrap();
    assert_max_diff(&yraw_ref, &yraw_out, 0);

    // Table-reconstructed Grayscale, YCbCr [2,2], CMYK, Unknown 3/4-comp, and Separate planes
    for (spp, phot, planar, enc_mode, h_s, v_s) in [
        (1_u16, PHOTOMETRIC_MINISBLACK, PLANARCONFIG_CONTIG, JPEG_ENC_MODE_GRAY, 1_i32, 1_i32),
        (3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG, JPEG_ENC_MODE_YCBCR_FROM_RGB, 2, 2),
        (4, PHOTOMETRIC_SEPARATED, PLANARCONFIG_CONTIG, JPEG_ENC_MODE_CMYK, 1, 1),
        (3, PHOTOMETRIC_MINISWHITE, PLANARCONFIG_CONTIG, JPEG_ENC_MODE_UNKNOWN, 1, 1),
        (4, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG, JPEG_ENC_MODE_UNKNOWN, 1, 1),
        (3, PHOTOMETRIC_RGB, PLANARCONFIG_SEPARATE, JPEG_ENC_MODE_GRAY, 1, 1),
    ] {
        let ch_in = if planar == PLANARCONFIG_SEPARATE { 1 } else { spp };
        let inp: Vec<u8> = (0..(w * h * u32::from(ch_in)))
            .map(|i| ((i * 5 + 40) % 180 + 30) as u8)
            .collect();
        let encoded = jpeg_bridge_encode_image(
            COMPRESSION_OJPEG,
            &inp,
            w,
            h,
            i32::from(ch_in),
            enc_mode,
            95,
            0,
            h_s,
            v_s,
            0,
            -1,
            0,
        )
        .unwrap();
        let parts = split_jpeg_stream(encoded.as_slice());
        let mut tbuf = vec![0_u8; 16];
        let mut qo = Vec::new();
        for q in &parts.q_tables {
            qo.push(tbuf.len() as u32);
            tbuf.extend_from_slice(q);
        }
        let mut dco = Vec::new();
        for (_, r) in &parts.dc_tables {
            dco.push(tbuf.len() as u32);
            tbuf.extend_from_slice(r);
        }
        let mut aco = Vec::new();
        for (_, r) in &parts.ac_tables {
            aco.push(tbuf.len() as u32);
            tbuf.extend_from_slice(r);
        }
        let mut tio = BufCodecIo::new(tbuf);
        let mut d = default_ojpeg_dir(w, h, spp, phot);
        d.planar_config = planar;
        d.ycbcr_subsampling = [h_s as u16, v_s as u16];
        let mut cdec = OjpegCodec::new();
        cdec.vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(qo)).unwrap();
        cdec.vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(dco)).unwrap();
        cdec.vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(aco)).unwrap();
        cdec.setup_decode(&d, &mut tio).unwrap();
        cdec.pre_decode(0, &d).unwrap();
        let ck = make_chunk(w, h, spp, phot, planar);
        let out_sz = if planar == PLANARCONFIG_CONTIG && phot == PHOTOMETRIC_YCBCR && spp == 3 {
            ycbcr_packed_layout(COMPRESSION_OJPEG, w, h, d.ycbcr_subsampling)
                .unwrap()
                .1
        } else {
            inp.len()
        };
        let mut got = vec![0_u8; out_sz];
        assert_eq!(cdec.decode_chunk(&parts.ecs, &mut got, &ck, &mut tr).unwrap(), out_sz);
        if planar == PLANARCONFIG_CONTIG && phot == PHOTOMETRIC_YCBCR && spp == 3 {
            let mut ref_raw = vec![0_u8; out_sz];
            jpeg_bridge_decode(
                COMPRESSION_OJPEG,
                None,
                encoded.as_slice(),
                w,
                h,
                3,
                JPEG_DECODE_MODE_RAW_YCBCR,
                true,
                0,
                &mut ref_raw,
            )
            .unwrap();
            assert_max_diff(&ref_raw, &got, 0);
        } else {
            assert_max_diff(&inp, &got, 20);
        }
    }
}

#[test]
fn test_ojpeg_error_paths_and_malformed_inputs() {
    let mut codec = OjpegCodec::new();
    let mut tr = AllocTracker::default();
    let chunk = make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    let mut out = vec![0_u8; 16 * 16 * 3];

    // Lossless / unknown JPEGProc rejected cleanly
    codec
        .vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::U16(JPEGPROC_LOSSLESS))
        .unwrap();
    let dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_RGB);
    assert!(matches!(
        codec.fixup_tags(&mut dir.clone(), &mut NoopCodecIoContext::default()),
        Err(TiffError::Unsupported(_))
    ));
    assert!(matches!(
        codec.setup_decode(&dir, &mut NoopCodecIoContext::default()),
        Err(TiffError::Unsupported(_))
    ));
    assert!(matches!(
        codec.decode_chunk(&[0xFF, 0xD8, 0xFF, 0xD9], &mut out, &chunk, &mut tr),
        Err(TiffError::Unsupported(_))
    ));
    codec
        .vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::U16(99))
        .unwrap();
    assert!(matches!(
        codec.setup_decode(&dir, &mut NoopCodecIoContext::default()),
        Err(TiffError::Unsupported(_))
    ));
    codec.cleanup();

    // BitsPerSample != 8 passes metadata open (fixup_tags) and rejects cleanly in setup_decode
    let mut bad_dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_RGB);
    bad_dir.bits_per_sample = 16;
    codec
        .fixup_tags(&mut bad_dir, &mut NoopCodecIoContext::default())
        .unwrap();
    assert!(codec.setup_decode(&bad_dir, &mut NoopCodecIoContext::default()).is_err());
    bad_dir.bits_per_sample = 8;
    bad_dir.samples_per_pixel = 2;
    assert!(codec.setup_decode(&bad_dir, &mut NoopCodecIoContext::default()).is_err());
    bad_dir.samples_per_pixel = 1;
    bad_dir.photometric = PHOTOMETRIC_YCBCR;
    assert!(codec.setup_decode(&bad_dir, &mut NoopCodecIoContext::default()).is_err());

    let mut bad_chunk = chunk.clone();
    bad_chunk.bits_per_sample = 12;
    assert!(codec.decode_chunk(&[1], &mut out, &bad_chunk, &mut tr).is_err());
    bad_chunk.bits_per_sample = 8;
    bad_chunk.width = 0;
    assert!(codec.decode_chunk(&[1], &mut out, &bad_chunk, &mut tr).is_err());
    assert!(codec.decode_chunk(&[], &mut out, &chunk, &mut tr).is_err());

    // Raw / SOS chunk with missing tables/interchange
    assert!(codec.decode_chunk(&[0x00, 0x01], &mut out, &chunk, &mut tr).is_err());
    assert!(codec
        .decode_chunk(&[0xFF, 0xDA, 0x00, 0x0C, 3, 1, 0, 2, 0, 3, 0, 0, 0x3F, 0], &mut out, &chunk, &mut tr)
        .is_err());
    assert!(codec
        .decode_chunk(&[0xFF, 0xDA, 0x00, 0x02], &mut out, &chunk, &mut tr)
        .is_err());

    // Table loading errors: incomplete tags, truncated Q/DC/AC, invalid symbol counts (0 and >256)
    codec.vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![8])).unwrap();
    assert!(codec.setup_decode(&dir, &mut BufCodecIo::new(vec![0; 128])).is_err());
    codec.vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![80])).unwrap();
    codec.vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![110])).unwrap();
    assert!(codec.setup_decode(&dir, &mut BufCodecIo::new(vec![0; 32])).is_err());

    // Valid Q table, DC table with 0 symbols
    let mut bad_dc = vec![0_u8; 160];
    assert!(codec.setup_decode(&dir, &mut BufCodecIo::new(bad_dc.clone())).is_err());
    // DC table with sum = 257 (>256)
    bad_dc[80] = 255;
    bad_dc[81] = 2;
    assert!(codec.setup_decode(&dir, &mut BufCodecIo::new(bad_dc.clone())).is_err());
    // DC table valid 1 symbol, truncated values at offset + 16 (96)
    bad_dc[80] = 1;
    bad_dc[81] = 0;
    assert!(codec.setup_decode(&dir, &mut BufCodecIo::new(bad_dc[..96].to_vec())).is_err());

    // Marker scanner error paths on JPEGInterchangeFormat
    for bad_jfif in [
        vec![0x00, 0xD8],                                     // missing SOI
        vec![0xFF, 0xD8, 0xFF, 0xC0],                         // truncated marker len
        vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x01],             // len < 2
        vec![0xFF, 0xD8, 0xFF, 0xC2, 0x00, 0x08, 8, 0, 8, 0, 8, 1], // unsupported SOF2 progressive
    ] {
        let mut c2 = OjpegCodec::new();
        let mut io2 = BufCodecIo::new(bad_jfif.clone());
        c2.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(0)).unwrap();
        // Use non-zero offset so load_external_metadata probes it
        let mut padded = vec![0_u8; 8];
        padded.extend_from_slice(&bad_jfif);
        io2.data = padded;
        c2.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8)).unwrap();
        c2.vset_field(TIFFTAG_JPEGIFBYTECOUNT, CodecFieldVal::U64(bad_jfif.len() as u64)).unwrap();
        assert!(c2.setup_decode(&dir, &mut io2).is_err());
    }

    // Interchange missing SOF marker & 12-bit precision SOF rejected on fixup_tags / decode
    let mut padded_nosof = vec![0_u8; 8];
    padded_nosof.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xFE, 0x00, 0x04, b'A', b'B', 0xFF, 0xD9]);
    let mut io_nosof = BufCodecIo::new(padded_nosof);
    let mut c3 = OjpegCodec::new();
    c3.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8)).unwrap();
    c3.setup_decode(&dir, &mut io_nosof).unwrap();
    assert!(c3.decode_chunk(&[0x01, 0x02], &mut out, &chunk, &mut tr).is_err());

    let rgb = vec![100_u8; 16 * 16 * 3];
    let valid = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        75,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut hdr12 = vec![0_u8; 8];
    hdr12.extend_from_slice(valid.as_slice());
    let sof_idx = hdr12.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    hdr12[sof_idx + 4] = 12;
    let mut io12 = BufCodecIo::new(hdr12);
    let mut c12 = OjpegCodec::new();
    c12.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8)).unwrap();
    c12.fixup_tags(&mut dir.clone(), &mut io12).unwrap();
    assert!(matches!(
        c12.setup_decode(&dir, &mut io12),
        Err(TiffError::Unsupported(_))
    ));

    // Bomb guard, output buffer capacity, AllocTracker limit, width > 65535
    let mut c_ok = OjpegCodec::new();
    c_ok.set_max_ratio(1);
    assert!(c_ok.decode_chunk(valid.as_slice(), &mut out, &chunk, &mut tr).is_err());
    c_ok.set_max_ratio(0);
    assert!(c_ok.decode_chunk(valid.as_slice(), &mut out[..10], &chunk, &mut tr).is_err());
    let tight_opts = OpenOptions {
        max_single_mem_alloc: 64,
        ..Default::default()
    };
    let mut tight_tr = AllocTracker::new(&tight_opts);
    assert!(c_ok.decode_chunk(valid.as_slice(), &mut out, &chunk, &mut tight_tr).is_err());

    // Excess width (> 65535) in table header builder
    let mut q_ok = vec![0_u8; 8];
    let parts = split_jpeg_stream(valid.as_slice());
    let q0 = q_ok.len() as u32;
    q_ok.extend_from_slice(&parts.q_tables[0]);
    let dc0 = q_ok.len() as u32;
    q_ok.extend_from_slice(&parts.dc_tables[0].1);
    let ac0 = q_ok.len() as u32;
    q_ok.extend_from_slice(&parts.ac_tables[0].1);
    let mut c_wide = OjpegCodec::new();
    c_wide.vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![q0])).unwrap();
    c_wide.vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![dc0])).unwrap();
    c_wide.vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![ac0])).unwrap();
    c_wide.setup_decode(&dir, &mut BufCodecIo::new(q_ok)).unwrap();
    let wide_chunk = make_chunk(70_000, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    assert!(c_wide.decode_chunk(&[0x01, 0x02], &mut out, &wide_chunk, &mut tr).is_err());
}

#[test]
fn test_ojpeg_coverage_completion() {
    use std::fmt;

    struct FailWriter;
    impl fmt::Write for FailWriter {
        fn write_str(&mut self, _s: &str) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    // 1. print_dir failure propagation + non-matching mirror types + vget_field DCTABLES
    let mut codec = OjpegCodec::new();
    codec.vset_field(TIFFTAG_JPEGPROC, CodecFieldVal::U16(JPEGPROC_BASELINE)).unwrap();
    codec.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(16)).unwrap();
    codec.vset_field(TIFFTAG_JPEGRESTARTINTERVAL, CodecFieldVal::U16(2)).unwrap();
    codec.vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![32])).unwrap();
    codec.vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![96])).unwrap();
    codec.vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![128])).unwrap();
    assert_eq!(
        codec.vget_field(TIFFTAG_JPEGDCTABLES),
        Some(CodecFieldVal::U32Slice(vec![96]))
    );
    assert!(codec.print_dir(&mut FailWriter, 0).is_err());

    for tag in [
        TIFFTAG_PHOTOMETRIC,
        TIFFTAG_SAMPLESPERPIXEL,
        TIFFTAG_PLANARCONFIG,
        TIFFTAG_BITSPERSAMPLE,
        TIFFTAG_IMAGELENGTH,
    ] {
        assert!(!codec.vset_field(tag, CodecFieldVal::Bytes(vec![1])).unwrap());
    }

    // 2. scan_jpeg_markers & append_normalized_ecs edge bytes
    let stray = vec![
        0xFF, 0xD8, 0x00, 0xFF, 0xFF, 0x00, 0xFF, 0xD0, 0xFF, 0xFE, 0x00, 0x02, 0xFF, 0xD9,
    ];
    let scan = scan_jpeg_markers(&stray).unwrap();
    assert_eq!(scan.header_end, stray.len());

    let mut norm = Vec::new();
    let ecs_edges = vec![
        0x01, 0xFF, 0x00, 0xFF, 0xFF, 0x02, 0xFF, 0xD0, 0xFF, 0xD1, 0xFF, 0xFF, 0xD9,
    ];
    append_normalized_ecs(&mut norm, &ecs_edges);
    assert!(norm.ends_with(&[0xFF, 0xD9]));
    let mut norm_trailing_ff = Vec::new();
    append_normalized_ecs(&mut norm_trailing_ff, &[0x12, 0xFF]);
    assert_eq!(norm_trailing_ff, vec![0x12, 0xFF, 0xD9]);
    let mut norm_more = Vec::new();
    append_normalized_ecs(&mut norm_more, &[0x12, 0xFF, 0xD0, 0x34]);
    assert!(norm_more.contains(&0xD0));
    let mut norm_trail_ff = Vec::new();
    append_normalized_ecs(&mut norm_trail_ff, &[0x12, 0xFF, 0xD0, 0xFF, 0xFF]);
    assert_eq!(norm_trail_ff, vec![0x12, 0xFF, 0xD9]);
    let mut norm_trail_eoi = Vec::new();
    append_normalized_ecs(&mut norm_trail_eoi, &[0x12, 0xFF, 0xD0, 0xFF, 0xD9]);
    assert_eq!(norm_trail_eoi, vec![0x12, 0xFF, 0xD9]);

    // 3. validate_sof_precision_and_patch truncated SOF and 12-bit SOF in decode
    let mut short_sof = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x04, 8, 0, 0xFF, 0xD9];
    assert!(validate_sof_precision_and_patch(&mut short_sof, 2, 16, 16).is_err());

    let mut sof12_buf = vec![
        0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 12, 0, 16, 0, 16, 1, 1, 0x11, 0, 0xFF, 0xD9,
    ];
    assert!(matches!(
        validate_sof_precision_and_patch(&mut sof12_buf, 2, 16, 16),
        Err(TiffError::Unsupported(_))
    ));

    // 4. JPEGInterchangeFormat preamble that HAS SOS paired with an SOS-prefixed chunk (0xFF 0xDA)
    let rgb = vec![110_u8; 16 * 16 * 3];
    let full = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        90,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let parts = split_jpeg_stream(full.as_slice());
    let mut if_buf = vec![0_u8; 8];
    let off = if_buf.len() as u64;
    if_buf.extend_from_slice(full.as_slice());
    let mut io = BufCodecIo::new(if_buf);
    let mut dec = OjpegCodec::new();
    let dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_RGB);
    dec.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(off))
        .unwrap();
    dec.vset_field(TIFFTAG_JPEGIFBYTECOUNT, CodecFieldVal::U64(full.as_slice().len() as u64))
        .unwrap();
    dec.setup_decode(&dir, &mut io).unwrap();
    let chunk = make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    let mut out = vec![0_u8; rgb.len()];
    assert_eq!(
        dec.decode_chunk(&parts.sos_and_ecs, &mut out, &chunk, &mut AllocTracker::default())
            .unwrap(),
        rgb.len()
    );
    assert_max_diff(&rgb, &out, 10);

    // 5. SOI chunk missing SOF or SOS rejected cleanly
    assert!(dec
        .decode_chunk(
            &[0xFF, 0xD8, 0xFF, 0xD9],
            &mut out,
            &chunk,
            &mut AllocTracker::default()
        )
        .is_err());

    // 6. component_ids_and_samplings invalid spp = 5
    let mut c5 = OjpegCodec::new();
    let mut q_buf = vec![0_u8; 8];
    let q0 = q_buf.len() as u32;
    q_buf.extend_from_slice(&parts.q_tables[0]);
    let dc0 = q_buf.len() as u32;
    q_buf.extend_from_slice(&parts.dc_tables[0].1);
    let ac0 = q_buf.len() as u32;
    q_buf.extend_from_slice(&parts.ac_tables[0].1);
    c5.vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![q0]))
        .unwrap();
    c5.vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![dc0]))
        .unwrap();
    c5.vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![ac0]))
        .unwrap();
    c5.setup_decode(&dir, &mut BufCodecIo::new(q_buf)).unwrap();
    let chunk5 = make_chunk(16, 16, 5, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    assert!(c5
        .decode_chunk(&[0x01], &mut vec![0; 16 * 16 * 5], &chunk5, &mut AllocTracker::default())
        .is_err());

    // 7. fixup_tags non-SOI strip 0 + RGB photometric probe (skips YCbCrSubsampling fixup)
    let mut io_nonsoi = BufCodecIo::new(vec![0_u8; 32]);
    io_nonsoi.strip0 = (8, 8);
    let mut c_fix = OjpegCodec::new();
    c_fix.fixup_tags(&mut dir.clone(), &mut io_nonsoi).unwrap();

    let mut io_rgb = BufCodecIo::new(if_buf_from_full(full.as_slice()));
    io_rgb.strip0 = (8, full.as_slice().len() as u64);
    c_fix.fixup_tags(&mut dir.clone(), &mut io_rgb).unwrap();
}

fn if_buf_from_full(full: &[u8]) -> Vec<u8> {
    let mut b = vec![0_u8; 8];
    b.extend_from_slice(full);
    b
}

#[test]
fn test_ojpeg_region_completion() {
    use std::fmt;

    struct FailWriter;
    impl fmt::Write for FailWriter {
        fn write_str(&mut self, _s: &str) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    // 1. Individual print_dir failure lines & vset_field edge rejections
    for (tag, val) in [
        (TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(16)),
        (TIFFTAG_JPEGRESTARTINTERVAL, CodecFieldVal::U16(2)),
        (TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![32])),
        (TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![96])),
        (TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![128])),
    ] {
        let mut c = OjpegCodec::new();
        c.vset_field(tag, val).unwrap();
        assert!(c.print_dir(&mut FailWriter, 0).is_err());
    }

    let mut cv = OjpegCodec::new();
    cv.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(16))
        .unwrap();
    cv.vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(16))
        .unwrap();
    for tag in [
        TIFFTAG_JPEGIFBYTECOUNT,
        TIFFTAG_JPEGRESTARTINTERVAL,
        TIFFTAG_JPEGDCTABLES,
        TIFFTAG_JPEGACTABLES,
    ] {
        assert!(cv.vset_field(tag, CodecFieldVal::Bytes(vec![1])).is_err());
    }

    // 2. scan_jpeg_markers & ECS normalizer edge inputs
    let trunc_dht = [
        0xFF, 0xD8, 0xFF, 0xC4, 0x00, 0x14, 0x00, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0xFF, 0xD9,
    ];
    assert!(scan_jpeg_markers(&trunc_dht).is_ok());
    assert!(scan_jpeg_markers(&[0xFF, 0xD8, 0x01, 0xFF]).is_ok());
    let mut norm_lead = Vec::new();
    append_normalized_ecs(&mut norm_lead, &[0xFF, 0xD0, 0x05]);
    assert_eq!(norm_lead, vec![0x05, 0xFF, 0xD9]);

    // 3. I/O error & OOM error paths across read_exact_at / load_external_metadata / fixup_tags
    struct IoErrCtx(AllocTracker);
    impl CodecIoContext for IoErrCtx {
        fn read_raw_at(&mut self, _offset: u64, _buf: &mut [u8]) -> TiffResult<usize> {
            Err(TiffError::from(std::io::Error::other("io fail")))
        }
        fn strile_count(&self) -> u64 {
            1
        }
        fn strile_offset(&mut self, _index: u64) -> TiffResult<u64> {
            Ok(8)
        }
        fn strile_byte_count(&mut self, _index: u64) -> TiffResult<u64> {
            Ok(32)
        }
        fn emit_diagnostic(&self, _diag: &Diagnostic) {}
        fn tracker(&mut self) -> &mut AllocTracker {
            &mut self.0
        }
    }

    let dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_RGB);
    let mut c_io = OjpegCodec::new();
    c_io.vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![8]))
        .unwrap();
    c_io.vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![8]))
        .unwrap();
    c_io.vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![8]))
        .unwrap();
    assert!(c_io
        .setup_decode(&dir, &mut IoErrCtx(AllocTracker::default()))
        .is_err());

    let mut c_if_io = OjpegCodec::new();
    c_if_io
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8))
        .unwrap();
    assert!(c_if_io
        .setup_decode(&dir, &mut IoErrCtx(AllocTracker::default()))
        .is_err());
    assert!(OjpegCodec::new()
        .fixup_tags(&mut dir.clone(), &mut IoErrCtx(AllocTracker::default()))
        .is_err());

    let tight = OpenOptions {
        max_single_mem_alloc: 8,
        ..Default::default()
    };
    assert!(c_if_io
        .setup_decode(&dir, &mut IoErrCtx(AllocTracker::new(&tight)))
        .is_err());
    assert!(OjpegCodec::new()
        .fixup_tags(&mut dir.clone(), &mut IoErrCtx(AllocTracker::new(&tight)))
        .is_err());

    // Huff table OOM on value allocation + failing ACTable load + cached setup_decode re-entry
    let rgb = vec![100_u8; 16 * 16 * 3];
    let valid = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        85,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let parts = split_jpeg_stream(valid.as_slice());
    let mut tbl_buf = vec![0_u8; 8];
    let q0 = tbl_buf.len() as u32;
    tbl_buf.extend_from_slice(&parts.q_tables[0]);
    let dc0 = tbl_buf.len() as u32;
    tbl_buf.extend_from_slice(&parts.dc_tables[0].1);
    let ac0 = tbl_buf.len() as u32;
    tbl_buf.extend_from_slice(&parts.ac_tables[0].1);

    let mut oom_huff_io = BufCodecIo::new(tbl_buf.clone());
    oom_huff_io.tracker = AllocTracker::new(&tight);
    assert!(c_io.setup_decode(&dir, &mut oom_huff_io).is_err());

    // Valid Q & DC, truncated AC offset
    let mut bad_ac = OjpegCodec::new();
    bad_ac
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![q0]))
        .unwrap();
    bad_ac
        .vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![dc0]))
        .unwrap();
    bad_ac
        .vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![9999]))
        .unwrap();
    assert!(bad_ac
        .setup_decode(&dir, &mut BufCodecIo::new(tbl_buf.clone()))
        .is_err());

    // Re-running setup_decode after tables cached takes cached fast path (`self.q_tables.len() == offsets.len()`)
    let mut c_cached = OjpegCodec::new();
    c_cached
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![q0]))
        .unwrap();
    c_cached
        .vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![dc0]))
        .unwrap();
    c_cached
        .vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![ac0]))
        .unwrap();
    let mut bio = BufCodecIo::new(tbl_buf.clone());
    c_cached.setup_decode(&dir, &mut bio).unwrap();
    c_cached.setup_decode(&dir, &mut bio).unwrap();

    // 4. Interchange / table errors in decode_chunk (12-bit, width/rows>65535, spp=5 on SOS, bad preamble)
    let mut c_bad_if = OjpegCodec::new();
    let mut bad_if_buf = vec![0_u8; 8];
    bad_if_buf.extend_from_slice(&[0x00, 0x01]); // bad SOI
    c_bad_if
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8))
        .unwrap();
    assert!(c_bad_if
        .fixup_tags(&mut dir.clone(), &mut BufCodecIo::new(bad_if_buf))
        .is_err());

    let mut c_nosof_if = OjpegCodec::new();
    let mut nosof_buf = vec![0_u8; 8];
    nosof_buf.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xD9]);
    c_nosof_if
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8))
        .unwrap();
    c_nosof_if
        .setup_decode(&dir, &mut BufCodecIo::new(nosof_buf))
        .unwrap();
    let sos_chunk = [0xFF_u8, 0xDA, 0x00, 0x0C, 3, 1, 0, 2, 0, 3, 0, 0, 0x3F, 0];
    let chunk = make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    assert!(c_nosof_if
        .decode_chunk(&sos_chunk, &mut vec![0; 16 * 16 * 3], &chunk, &mut AllocTracker::default())
        .is_err());

    // Interchange with valid SOF paired with spp=5 SOS & bad preamble corruption
    let mut valid_if_buf = vec![0_u8; 8];
    valid_if_buf.extend_from_slice(valid.as_slice());
    let mut c_if5 = OjpegCodec::new();
    c_if5
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8))
        .unwrap();
    c_if5
        .setup_decode(&dir, &mut BufCodecIo::new(valid_if_buf.clone()))
        .unwrap();
    c_if5.interchange_preamble = Some(vec![0x00]); // corrupt cached preamble -> scan_jpeg_markers fails in L650
    assert!(c_if5
        .decode_chunk(&[0x01], &mut vec![0; 16 * 16 * 3], &chunk, &mut AllocTracker::default())
        .is_err());
    c_if5.interchange_preamble = Some(valid.as_slice()[..valid.as_slice().windows(2).position(|w| w == [0xFF, 0xDA]).unwrap()].to_vec());
    let chunk5 = make_chunk(16, 16, 5, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    assert!(c_if5
        .decode_chunk(&[0x01], &mut vec![0; 16 * 16 * 5], &chunk5, &mut AllocTracker::default())
        .is_err());

    // Height > 65535 on table header builder + spp=5 on SOS-prefixed chunk
    let tall_chunk = make_chunk(16, 70_000, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    assert!(c_cached
        .decode_chunk(&[0x01], &mut [0; 16], &tall_chunk, &mut AllocTracker::default())
        .is_err());
    assert!(c_cached
        .decode_chunk(&sos_chunk, &mut vec![0; 16 * 16 * 5], &chunk5, &mut AllocTracker::default())
        .is_err());

    // Non-8-bit precision interchange inside decode_chunk
    let mut j12 = valid.as_slice().to_vec();
    let sof12 = j12.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    j12[sof12 + 4] = 12;
    c_if5.interchange_preamble = Some(j12);
    assert!(matches!(
        c_if5.decode_chunk(&[0x01], &mut vec![0; 16 * 16 * 3], &chunk, &mut AllocTracker::default()),
        Err(TiffError::Unsupported(_))
    ));

    // 5. YCbCr [3,1] invalid subsampling & fixup_tags [2,2]/[3,2]/[1,3] paths
    let mut bad_ydir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    bad_ydir.ycbcr_subsampling = [3, 1];
    assert!(OjpegCodec::new().user_layout(&bad_ydir, 16, 16, false).is_err());
    assert!(OjpegCodec::new()
        .setup_decode(&bad_ydir, &mut NoopCodecIoContext::default())
        .is_err());

    let y_in = vec![128_u8; 16 * 16 * 3];
    let y22 = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &y_in,
        16,
        16,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        75,
        0,
        2,
        2,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut y22_io = BufCodecIo::new(if_buf_from_full(y22.as_slice()));
    y22_io.strip0 = (8, y22.as_slice().len() as u64);
    let mut y_dir_match = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_YCBCR);
    OjpegCodec::new().fixup_tags(&mut y_dir_match, &mut y22_io).unwrap();

    let mut y32 = y22.as_slice().to_vec();
    let s32 = y32.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    y32[s32 + 11] = 0x32;
    let mut y32_io = BufCodecIo::new(if_buf_from_full(&y32));
    y32_io.strip0 = (8, y32.len() as u64);
    OjpegCodec::new().fixup_tags(&mut y_dir_match, &mut y32_io).unwrap();

    let ychunk = make_chunk(16, 16, 3, PHOTOMETRIC_YCBCR, PLANARCONFIG_CONTIG);
    assert!(OjpegCodec::new()
        .decode_chunk(&y32, &mut vec![0; 512], &ychunk, &mut AllocTracker::default())
        .is_err());

    let mut y13 = y22.as_slice().to_vec();
    let s13 = y13.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
    y13[s13 + 11] = 0x13;
    let mut y13_io = BufCodecIo::new(if_buf_from_full(&y13));
    y13_io.strip0 = (8, y13.len() as u64);
    OjpegCodec::new().fixup_tags(&mut y_dir_match, &mut y13_io).unwrap();

    // Corrupt assembled JPEG inside YCbCr decode_chunk triggers L1081 peek error
    assert!(OjpegCodec::new()
        .decode_chunk(
            &[0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 8, 0, 16, 0, 16, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 0xFF, 0xDA, 0x00, 0x0C, 3, 1, 0, 2, 0, 3, 0, 0, 0x3F, 0],
            &mut vec![0; 1024],
            &ychunk,
            &mut AllocTracker::default(),
        )
        .is_err());
    assert!(OjpegCodec::new()
        .decode_chunk(
            &[0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x11, 8, 0, 16, 0, 16, 3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 0xFF, 0xDA, 0x00, 0x05, 0x00],
            &mut vec![0; 1024],
            &ychunk,
            &mut AllocTracker::default(),
        )
        .is_err());
}

#[test]
fn test_ojpeg_wave4d_edge_cases_and_r_plus() {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;
    use tiff_io::stream::NoopDiagnosticHandler;

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    struct TempFileGuard(PathBuf);
    impl Drop for TempFileGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    // 1. 0xFF 0x00 at byte 0 of strip and immediately after RST, plus O(N) RST storm
    let mut n_byte0 = Vec::new();
    append_normalized_ecs(&mut n_byte0, &[0xFF, 0x00, 0x11]);
    assert_eq!(n_byte0, vec![0xFF, 0x00, 0x11, 0xFF, 0xD9]);

    let mut n_lead_rst_stuff = Vec::new();
    append_normalized_ecs(&mut n_lead_rst_stuff, &[0xFF, 0xD5, 0xFF, 0x00, 0x11]);
    assert_eq!(n_lead_rst_stuff, vec![0xFF, 0x00, 0x11, 0xFF, 0xD9]);

    let mut n_mid_rst_stuff = Vec::new();
    append_normalized_ecs(&mut n_mid_rst_stuff, &[0x11, 0xFF, 0xD4, 0xFF, 0x00, 0x22]);
    assert_eq!(
        n_mid_rst_stuff,
        vec![0x11, 0xFF, 0xD0, 0xFF, 0x00, 0x22, 0xFF, 0xD9]
    );

    let mut storm = Vec::with_capacity(200_002);
    storm.push(0x11);
    for k in 0..100_000_usize {
        storm.push(0xFF);
        storm.push(0xD0 + ((k & 7) as u8));
    }
    storm.push(0x22);
    let t0 = Instant::now();
    let mut norm_storm = Vec::new();
    append_normalized_ecs(&mut norm_storm, &storm);
    assert!(t0.elapsed().as_secs() < 2);
    assert_eq!(norm_storm.len(), 200_004);
    assert_eq!(norm_storm[0], 0x11);
    assert_eq!(&norm_storm[norm_storm.len() - 3..], &[0x22, 0xFF, 0xD9]);

    // 2. SOI-prefixed chunk with inline DQT + DHT and loaded external tables (borrowed fast path)
    let rgb = vec![140_u8; 16 * 16 * 3];
    let full = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &rgb,
        16,
        16,
        3,
        JPEG_ENC_MODE_RGB,
        95,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let parts = split_jpeg_stream(full.as_slice());
    let mut fbuf = vec![0_u8; 8];
    let qo = fbuf.len() as u32;
    fbuf.extend_from_slice(&parts.q_tables[0]);
    let dco = fbuf.len() as u32;
    fbuf.extend_from_slice(&parts.dc_tables[0].1);
    let aco = fbuf.len() as u32;
    fbuf.extend_from_slice(&parts.ac_tables[0].1);
    let mut tio = BufCodecIo::new(fbuf);
    let dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_RGB);
    let mut cdec = OjpegCodec::new();
    cdec.vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U32Slice(vec![qo]))
        .unwrap();
    cdec.vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U32Slice(vec![dco]))
        .unwrap();
    cdec.vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U32Slice(vec![aco]))
        .unwrap();
    cdec.setup_decode(&dir, &mut tio).unwrap();

    let mut tr = AllocTracker::default();
    let chunk = make_chunk(16, 16, 3, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG);
    let mut got_inline = vec![0_u8; rgb.len()];
    assert_eq!(
        cdec.decode_chunk(full.as_slice(), &mut got_inline, &chunk, &mut tr)
            .unwrap(),
        rgb.len()
    );
    assert_max_diff(&rgb, &got_inline, 12);

    // 3. AllocTracker OOM in assemble_chunk_stream & zero cumulated-byte leak on success/error
    let mut balance_tr = AllocTracker::default();
    let mut out_ecs = vec![0_u8; rgb.len()];
    assert_eq!(
        cdec.decode_chunk(&parts.ecs, &mut out_ecs, &chunk, &mut balance_tr)
            .unwrap(),
        rgb.len()
    );
    assert_eq!(balance_tr.current_cumulated(), 0);

    let oom_opts = OpenOptions {
        max_single_mem_alloc: 64,
        ..Default::default()
    };
    let mut oom_tr = AllocTracker::new(&oom_opts);
    assert!(cdec.decode_chunk(&parts.ecs, &mut out_ecs, &chunk, &mut oom_tr).is_err());
    assert_eq!(oom_tr.current_cumulated(), 0);

    // 4. BigTIFF u64::MAX - 8 Huffman table offset overflow does not panic
    let mut ov_codec = OjpegCodec::new();
    assert!(ov_codec
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U64(0))
        .is_err());
    ov_codec
        .vset_field(TIFFTAG_JPEGQTABLES, CodecFieldVal::U64(8))
        .unwrap();
    ov_codec
        .vset_field(TIFFTAG_JPEGDCTABLES, CodecFieldVal::U64(u64::MAX - 8))
        .unwrap();
    ov_codec
        .vset_field(TIFFTAG_JPEGACTABLES, CodecFieldVal::U64(8))
        .unwrap();
    struct HugeHuffIo(AllocTracker);
    impl CodecIoContext for HugeHuffIo {
        fn strile_count(&self) -> u64 {
            1
        }
        fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            if offset == u64::MAX - 8 {
                buf.fill(0);
                if !buf.is_empty() {
                    buf[0] = 1;
                }
                return Ok(buf.len());
            }
            buf.fill(1);
            Ok(buf.len())
        }
        fn strile_offset(&mut self, _index: u64) -> TiffResult<u64> {
            Ok(0)
        }
        fn strile_byte_count(&mut self, _index: u64) -> TiffResult<u64> {
            Ok(0)
        }
        fn emit_diagnostic(&self, _diag: &Diagnostic) {}
        fn tracker(&mut self) -> &mut AllocTracker {
            &mut self.0
        }
    }
    assert!(ov_codec
        .setup_decode(&dir, &mut HugeHuffIo(AllocTracker::default()))
        .is_err());

    // 5. JPEGInterchangeFormat-only decode when StripOffsets is absent/zero (empty input)
    let mut if_buf = vec![0_u8; 8];
    if_buf.extend_from_slice(full.as_slice());
    let mut if_only_io = BufCodecIo::new(if_buf);
    let mut if_only_dec = OjpegCodec::new();
    if_only_dec
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8))
        .unwrap();
    if_only_dec
        .vset_field(
            TIFFTAG_JPEGIFBYTECOUNT,
            CodecFieldVal::U64(full.as_slice().len() as u64),
        )
        .unwrap();
    let mut if_dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_RGB);
    if_only_dec.fixup_tags(&mut if_dir, &mut if_only_io).unwrap();
    if_only_dec.setup_decode(&if_dir, &mut if_only_io).unwrap();
    let mut if_out = vec![0_u8; rgb.len()];
    assert_eq!(
        if_only_dec
            .decode_chunk(&[], &mut if_out, &chunk, &mut tr)
            .unwrap(),
        rgb.len()
    );
    assert_max_diff(&rgb, &if_out, 12);
    let mut c1 = chunk.clone();
    c1.index = 1;
    assert!(if_only_dec.decode_chunk(&[], &mut if_out, &c1, &mut tr).is_err());

    // Also test JPEGInterchangeFormat-only with unknown bytecount (None -> bounded probe)
    let mut if_none_dec = OjpegCodec::new();
    if_none_dec
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8))
        .unwrap();
    let mut if_only_io2 = BufCodecIo::new({
        let mut b = vec![0_u8; 8];
        b.extend_from_slice(full.as_slice());
        b
    });
    if_none_dec.setup_decode(&if_dir, &mut if_only_io2).unwrap();
    let mut if_out2 = vec![0_u8; rgb.len()];
    assert_eq!(
        if_none_dec
            .decode_chunk(&[], &mut if_out2, &chunk, &mut tr)
            .unwrap(),
        rgb.len()
    );
    assert_max_diff(&rgb, &if_out2, 12);

    // 6. Tiled OJPEG + FillOrder=2 OJPEG + r+ open/write rejection via TiffPipeline
    let reg = CodecRegistry::new();
    reg.register_codec(Box::new(OjpegCodec::new()));

    // (a) Tiled OJPEG (2x2 tiles of 16x16 on 32x32 image)
    let mem_tiled = Box::new(MemoryIo::new("ojpeg_tiled"));
    let mut wt = TiffPipeline::create_with_registry(mem_tiled, "wl", reg.clone()).unwrap();
    wt.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![32])).unwrap();
    wt.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![32])).unwrap();
    wt.set_field(TIFFTAG_TILEWIDTH, TagValue::Long(vec![16])).unwrap();
    wt.set_field(TIFFTAG_TILELENGTH, TagValue::Long(vec![16])).unwrap();
    wt.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
    wt.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
    wt.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG])).unwrap();
    wt.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB])).unwrap();
    wt.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_OJPEG])).unwrap();
    let tile_rgb: Vec<u8> = (0..(16 * 16 * 3)).map(|i| ((i * 3 + 20) % 200 + 20) as u8).collect();
    let tile_j = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &tile_rgb,
        16,
        16,
        3,
        JPEG_ENC_MODE_YCBCR_FROM_RGB,
        95,
        0,
        2,
        2,
        0,
        -1,
        0,
    )
    .unwrap();
    for t in 0..4_u32 {
        wt.write_raw_tile(t, tile_j.as_slice()).unwrap();
    }
    wt.write_directory().unwrap();
    let mut tdoc = wt.into_document().unwrap();
    let tlen = tdoc.io_size().unwrap() as usize;
    let mut tbytes = vec![0_u8; tlen];
    tdoc.read_raw_at(0, &mut tbytes).unwrap();
    let mut rt = TiffPipeline::open_with_options(
        Box::new(MemoryIo::read_only(tbytes, "ojpeg_tiled")),
        "r",
        OpenOptions::default(),
        std::sync::Arc::new(NoopDiagnosticHandler),
        reg.clone(),
    )
    .unwrap();
    let (_, raw_tile_len) = ycbcr_packed_layout(COMPRESSION_OJPEG, 16, 16, [2, 2]).unwrap();
    let mut tile_ref = vec![0_u8; raw_tile_len];
    jpeg_bridge_decode(
        COMPRESSION_OJPEG,
        None,
        tile_j.as_slice(),
        16,
        16,
        3,
        JPEG_DECODE_MODE_RAW_YCBCR,
        true,
        0,
        &mut tile_ref,
    )
    .unwrap();
    for t in 0..4_u32 {
        let mut got_t = vec![0_u8; raw_tile_len];
        assert_eq!(rt.read_encoded_tile(t, &mut got_t).unwrap(), raw_tile_len);
        assert_max_diff(&tile_ref, &got_t, 0);
    }

    // (b) FillOrder=2 stripped OJPEG + r+ file open
    let tmp_path = std::env::temp_dir().join(format!(
        "libtiff_rs_ojpeg_rplus_{}_{}.tif",
        std::process::id(),
        TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _guard = TempFileGuard(tmp_path.clone());
    {
        let fio_w = tiff_io::stream::FileIo::open(&tmp_path, tiff_io::stream::OpenAccess::WriteTruncate)
            .unwrap();
        let mut wf = TiffPipeline::create_with_registry(Box::new(fio_w), "wl", reg.clone()).unwrap();
        wf.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![16])).unwrap();
        wf.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![16])).unwrap();
        wf.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![8])).unwrap();
        wf.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![3])).unwrap();
        wf.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG])).unwrap();
        wf.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![PHOTOMETRIC_RGB])).unwrap();
        wf.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![COMPRESSION_OJPEG])).unwrap();
        wf.set_field(TIFFTAG_FILLORDER, TagValue::Short(vec![FILLORDER_LSB2MSB])).unwrap();
        wf.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![16])).unwrap();
        wf.write_raw_strip(0, tile_j.as_slice()).unwrap();
        wf.write_directory().unwrap();
    }
    let fio_rp = tiff_io::stream::FileIo::open(&tmp_path, tiff_io::stream::OpenAccess::ReadWrite)
        .unwrap();
    let mut rplus = TiffPipeline::open_with_options(
        Box::new(fio_rp),
        "r+",
        OpenOptions::default(),
        std::sync::Arc::new(NoopDiagnosticHandler),
        reg,
    )
    .unwrap();
    let mut rplus_got = vec![0_u8; raw_tile_len];
    assert_eq!(rplus.read_encoded_strip(0, &mut rplus_got).unwrap(), raw_tile_len);
    assert_max_diff(&tile_ref, &rplus_got, 0);
    // Writing back in r+ on OJPEG fails cleanly since can_encode() == false
    assert!(rplus.write_encoded_strip(0, &tile_ref).is_err());

    // 7. Short-height OJPEG strip zero-pads trailing rows cleanly
    let short_rgb = vec![150_u8; 16 * 8 * 3];
    let short_j = jpeg_bridge_encode_image(
        COMPRESSION_OJPEG,
        &short_rgb,
        16,
        8,
        3,
        JPEG_ENC_MODE_RGB,
        95,
        0,
        1,
        1,
        0,
        -1,
        0,
    )
    .unwrap();
    let mut short_dec = OjpegCodec::new();
    short_dec.setup_decode(&dir, &mut NoopCodecIoContext::default()).unwrap();
    let mut short_out = vec![0xCC_u8; 16 * 16 * 3];
    assert_eq!(
        short_dec
            .decode_chunk(short_j.as_slice(), &mut short_out, &chunk, &mut tr)
            .unwrap(),
        16 * 16 * 3
    );
    assert!(short_out[16 * 8 * 3..].iter().all(|&b| b == 0));

    // 8. Deferred/unset zero-count striles (`strile_count() == 0`) must never probe strile 0.
    struct ZeroStrileIo {
        data: Vec<u8>,
        tracker: AllocTracker,
    }
    impl CodecIoContext for ZeroStrileIo {
        fn read_raw_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
            let off = usize::try_from(offset).unwrap_or(usize::MAX);
            if off >= self.data.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.data.len() - off);
            buf[..n].copy_from_slice(&self.data[off..off + n]);
            Ok(n)
        }
        fn strile_count(&self) -> u64 {
            0
        }
        fn strile_offset(&mut self, index: u64) -> TiffResult<u64> {
            panic!("strile_offset({index}) called when strile_count() == 0");
        }
        fn strile_byte_count(&mut self, index: u64) -> TiffResult<u64> {
            panic!("strile_byte_count({index}) called when strile_count() == 0");
        }
        fn emit_diagnostic(&self, _diag: &Diagnostic) {}
        fn tracker(&mut self) -> &mut AllocTracker {
            &mut self.tracker
        }
    }

    let mut z_if_buf = vec![0_u8; 8];
    z_if_buf.extend_from_slice(full.as_slice());
    let mut z_io = ZeroStrileIo {
        data: z_if_buf,
        tracker: AllocTracker::default(),
    };
    let mut z_dec = OjpegCodec::new();
    z_dec
        .vset_field(TIFFTAG_JPEGIFOFFSET, CodecFieldVal::U64(8))
        .unwrap();
    let mut z_dir = default_ojpeg_dir(16, 16, 3, PHOTOMETRIC_RGB);
    z_dec.fixup_tags(&mut z_dir, &mut z_io).unwrap();
    z_dec.setup_decode(&z_dir, &mut z_io).unwrap();

    // Also verify `fixup_tags` without `if_offset` when `strile_count() == 0`.
    let mut z_no_if_io = ZeroStrileIo {
        data: Vec::new(),
        tracker: AllocTracker::default(),
    };
    let mut z_no_if_dec = OjpegCodec::new();
    z_no_if_dec.fixup_tags(&mut z_dir, &mut z_no_if_io).unwrap();
}

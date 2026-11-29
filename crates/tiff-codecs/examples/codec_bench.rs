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

//! Release throughput benchmark harness for `TiffPipeline` codecs (`None`, `PackBits`, `LZW`,
//! `CCITT G4`, `Predictor 2`, `Predictor 3`, `Deflate`, `Zstd`, `LZMA`, `LERC`, `WebP`, `JPEG`)
//! with reusable in-place `MemBuf`-style I/O.

use std::hint::black_box;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tiff_codecs::TiffPipeline;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_ADOBE_DEFLATE, COMPRESSION_CCITTFAX4, COMPRESSION_JPEG, COMPRESSION_LERC,
    COMPRESSION_LZMA, COMPRESSION_LZW, COMPRESSION_NONE, COMPRESSION_PACKBITS, COMPRESSION_WEBP,
    COMPRESSION_ZSTD, PHOTOMETRIC_MINISWHITE, PHOTOMETRIC_RGB, PLANARCONFIG_CONTIG,
    PREDICTOR_FLOATINGPOINT, PREDICTOR_HORIZONTAL, PREDICTOR_NONE, SAMPLEFORMAT_IEEEFP,
    SAMPLEFORMAT_UINT, TIFFTAG_BITSPERSAMPLE, TIFFTAG_COMPRESSION, TIFFTAG_IMAGELENGTH,
    TIFFTAG_IMAGEWIDTH, TIFFTAG_JPEGQUALITY, TIFFTAG_PHOTOMETRIC, TIFFTAG_PLANARCONFIG,
    TIFFTAG_PREDICTOR, TIFFTAG_ROWSPERSTRIP, TIFFTAG_SAMPLEFORMAT, TIFFTAG_SAMPLESPERPIXEL,
    TIFFTAG_WEBP_LOSSLESS,
};
use tiff_io::stream::TiffIo;
use tiff_io::tag_value::TagValue;

/// Shared reusable in-memory buffer stream matching C `MemBuf` behavior (zero copy between
/// iterations, retaining heap capacity across `clear()`).
struct SharedMemIo {
    buf: Arc<Mutex<Vec<u8>>>,
    writable: bool,
}

impl SharedMemIo {
    fn read_write(buf: Arc<Mutex<Vec<u8>>>) -> Self {
        Self {
            buf,
            writable: true,
        }
    }

    fn read_only(buf: Arc<Mutex<Vec<u8>>>) -> Self {
        Self {
            buf,
            writable: false,
        }
    }
}

impl TiffIo for SharedMemIo {
    fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> TiffResult<usize> {
        let data = self.buf.lock().expect("shared mem lock");
        let off = usize::try_from(offset).unwrap_or(usize::MAX);
        if off >= data.len() {
            return Ok(0);
        }
        let avail = (data.len() - off).min(dst.len());
        dst[..avail].copy_from_slice(&data[off..off + avail]);
        Ok(avail)
    }

    fn write_at(&mut self, offset: u64, src: &[u8]) -> TiffResult<usize> {
        if !self.writable {
            return Err(TiffError::Io {
                kind: io::ErrorKind::PermissionDenied,
                message: "read-only SharedMemIo".into(),
            });
        }
        let mut data = self.buf.lock().expect("shared mem lock");
        let off = usize::try_from(offset).map_err(|_| TiffError::integer_overflow("SharedMemIo"))?;
        let end = off
            .checked_add(src.len())
            .ok_or_else(|| TiffError::integer_overflow("SharedMemIo"))?;
        if off == data.len() {
            data.extend_from_slice(src);
        } else {
            if end > data.len() {
                data.resize(end, 0);
            }
            data[off..end].copy_from_slice(src);
        }
        Ok(src.len())
    }

    fn size(&mut self) -> TiffResult<u64> {
        Ok(self.buf.lock().expect("shared mem lock").len() as u64)
    }

    fn flush(&mut self) -> TiffResult<()> {
        Ok(())
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        self.size()
    }
}

fn gen_rgb8(w: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            let block = ((x / 8) + (y / 4)) & 0xFF;
            let smooth = ((x * 2 + y * 3) / 4) & 0xFF;
            out.push(if (x & 3) < 2 { block as u8 } else { smooth as u8 });
            out.push(((smooth.wrapping_add(x / 16)) & 0xFF) as u8);
            out.push(((block ^ (y / 8)) & 0xFF) as u8);
        }
    }
    out
}

fn gen_bilevel(w: usize, h: usize) -> Vec<u8> {
    let rb = w.div_ceil(8);
    let mut out = Vec::with_capacity(rb * h);
    for y in 0..h {
        for xb in 0..rb {
            let mut b = 0_u8;
            for bit in 0..8 {
                let x = xb * 8 + bit;
                if x < w && (((x / 17) + (y / 11)) % 5 == 0 || ((x / 5) ^ (y / 7)) & 7 == 0) {
                    b |= 0x80 >> bit;
                }
            }
            out.push(b);
        }
    }
    out
}

fn gen_rgb_f32(w: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 3 * 4);
    for y in 0..h {
        for x in 0..w {
            let fx = (x as f32) * 0.0125 + 1.0;
            let fy = (y as f32) * 0.025 + 0.5;
            out.extend_from_slice(&(fx + fy * 0.5).to_ne_bytes());
            out.extend_from_slice(&(fx * 0.75 + fy).to_ne_bytes());
            out.extend_from_slice(&(fy * 1.25 - fx * 0.1).to_ne_bytes());
        }
    }
    out
}

struct BenchSpec<'a> {
    label: &'a str,
    w: u32,
    h: u32,
    bps: u16,
    spp: u16,
    photo: u16,
    sf: u16,
    comp: u16,
    pred: u16,
    rps: u32,
    iters: usize,
    extra_slong_tag: Option<(u32, i32)>,
    lossy: bool,
    pixels: Vec<u8>,
}

fn encode_once(spec: &BenchSpec<'_>, mem: &Arc<Mutex<Vec<u8>>>) {
    mem.lock().expect("shared mem lock").clear();
    let io = Box::new(SharedMemIo::read_write(mem.clone()));
    let mut pipe = TiffPipeline::create(io, "wl").expect("create bench pipe");
    pipe.set_field(TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![spec.w])).unwrap();
    pipe.set_field(TIFFTAG_IMAGELENGTH, TagValue::Long(vec![spec.h])).unwrap();
    pipe.set_field(TIFFTAG_BITSPERSAMPLE, TagValue::Short(vec![spec.bps])).unwrap();
    pipe.set_field(TIFFTAG_SAMPLESPERPIXEL, TagValue::Short(vec![spec.spp])).unwrap();
    pipe.set_field(TIFFTAG_PHOTOMETRIC, TagValue::Short(vec![spec.photo])).unwrap();
    pipe.set_field(TIFFTAG_SAMPLEFORMAT, TagValue::Short(vec![spec.sf])).unwrap();
    pipe.set_field(TIFFTAG_PLANARCONFIG, TagValue::Short(vec![PLANARCONFIG_CONTIG])).unwrap();
    pipe.set_field(TIFFTAG_COMPRESSION, TagValue::Short(vec![spec.comp])).unwrap();
    if spec.pred != PREDICTOR_NONE {
        pipe.set_field(TIFFTAG_PREDICTOR, TagValue::Short(vec![spec.pred])).unwrap();
    }
    if let Some((tag, val)) = spec.extra_slong_tag {
        pipe.set_field(tag, TagValue::SLong(vec![val])).unwrap();
    }
    pipe.set_field(TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![spec.rps])).unwrap();

    let n_strips = pipe.number_of_strips().unwrap();
    let strip_bytes = pipe.strip_size64().unwrap() as usize;
    for s in 0..n_strips {
        let start = (s as usize) * strip_bytes;
        let end = (start + strip_bytes).min(spec.pixels.len());
        pipe.write_encoded_strip(s, &spec.pixels[start..end]).unwrap();
    }
    pipe.write_directory().unwrap();
    let _ = pipe.into_document().unwrap();
}

fn decode_once(mem: &Arc<Mutex<Vec<u8>>>, decode_buf: &mut [u8]) {
    let io = Box::new(SharedMemIo::read_only(mem.clone()));
    let mut pipe = TiffPipeline::open(io, "r").expect("open bench pipe");
    let n_strips = pipe.number_of_strips().unwrap();
    let strip_bytes = pipe.strip_size64().unwrap() as usize;
    for s in 0..n_strips {
        let start = (s as usize) * strip_bytes;
        let end = (start + strip_bytes).min(decode_buf.len());
        let n = pipe.read_encoded_strip(s, &mut decode_buf[start..end]).unwrap();
        black_box(n);
    }
}

fn run_bench(spec: &BenchSpec<'_>) {
    let mem = Arc::new(Mutex::new(Vec::with_capacity(spec.pixels.len() + 4096)));
    let mut dec_buf = vec![0_u8; spec.pixels.len()];

    // Warmup + parity validation
    encode_once(spec, &mem);
    let encoded_len = mem.lock().expect("shared mem lock").len();
    decode_once(&mem, &mut dec_buf);
    if spec.lossy {
        let mse: f64 = dec_buf
            .iter()
            .zip(spec.pixels.iter())
            .map(|(&a, &b)| {
                let d = f64::from(a) - f64::from(b);
                d * d
            })
            .sum::<f64>()
            / (spec.pixels.len().max(1) as f64);
        let rmse = mse.sqrt();
        assert!(rmse <= 20.0, "lossy RMSE {rmse:.2} too high for {}", spec.label);
    } else {
        assert_eq!(dec_buf, spec.pixels, "parity failure for {}", spec.label);
    }

    let total_mb = (spec.pixels.len() as f64 * spec.iters as f64) / (1024.0 * 1024.0);

    let t0 = Instant::now();
    for _ in 0..spec.iters {
        encode_once(spec, &mem);
    }
    let enc_s = t0.elapsed().as_secs_f64();

    let t1 = Instant::now();
    for _ in 0..spec.iters {
        decode_once(&mem, &mut dec_buf);
    }
    let dec_s = t1.elapsed().as_secs_f64();

    println!(
        "{}|{:.2}|{:.2}|{}",
        spec.label,
        total_mb / enc_s,
        total_mb / dec_s,
        encoded_len
    );
}

fn main() {
    let rgb = gen_rgb8(1024, 512);
    let bw = gen_bilevel(2048, 1024);
    let f32s = gen_rgb_f32(512, 512);

    let specs = [
        BenchSpec {
            label: "None",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_NONE,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 30,
            extra_slong_tag: None,
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "PackBits",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_PACKBITS,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 30,
            extra_slong_tag: None,
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "LZW",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_LZW,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 20,
            extra_slong_tag: None,
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "CCITT G4",
            w: 2048,
            h: 1024,
            bps: 1,
            spp: 1,
            photo: PHOTOMETRIC_MINISWHITE,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_CCITTFAX4,
            pred: PREDICTOR_NONE,
            rps: 128,
            iters: 40,
            extra_slong_tag: None,
            lossy: false,
            pixels: bw,
        },
        BenchSpec {
            label: "Predictor 2 (LZW)",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_LZW,
            pred: PREDICTOR_HORIZONTAL,
            rps: 64,
            iters: 20,
            extra_slong_tag: None,
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "Predictor 3 (LZW f32)",
            w: 512,
            h: 512,
            bps: 32,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_IEEEFP,
            comp: COMPRESSION_LZW,
            pred: PREDICTOR_FLOATINGPOINT,
            rps: 64,
            iters: 15,
            extra_slong_tag: None,
            lossy: false,
            pixels: f32s,
        },
        BenchSpec {
            label: "Deflate",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_ADOBE_DEFLATE,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 15,
            extra_slong_tag: None,
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "Zstd",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_ZSTD,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 15,
            extra_slong_tag: None,
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "LZMA",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_LZMA,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 5,
            extra_slong_tag: None,
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "LERC",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_LERC,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 15,
            extra_slong_tag: None,
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "WebP",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_WEBP,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 10,
            extra_slong_tag: Some((TIFFTAG_WEBP_LOSSLESS, 1)),
            lossy: false,
            pixels: rgb.clone(),
        },
        BenchSpec {
            label: "JPEG",
            w: 1024,
            h: 512,
            bps: 8,
            spp: 3,
            photo: PHOTOMETRIC_RGB,
            sf: SAMPLEFORMAT_UINT,
            comp: COMPRESSION_JPEG,
            pred: PREDICTOR_NONE,
            rps: 64,
            iters: 20,
            extra_slong_tag: Some((TIFFTAG_JPEGQUALITY, 90)),
            lossy: true,
            pixels: rgb,
        },
    ];

    for spec in &specs {
        run_bench(spec);
    }
}

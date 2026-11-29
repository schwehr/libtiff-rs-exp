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

//! Minimal safe FFI wrapper around system `zlib` (`-lz`) for TIFF Deflate and PixarLog codecs.

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr};
use std::mem::size_of;
use std::ptr;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::COMPRESSION_ADOBE_DEFLATE;

#[cfg(test)]
#[path = "zlib_raw_tests.rs"]
mod zlib_raw_tests;

/// `Z_DEFAULT_COMPRESSION` (`-1`) matching `<zlib.h>`.
pub const ZLIB_DEFAULT_COMPRESSION: i32 = -1;
/// `Z_NO_COMPRESSION` (`0`) matching `<zlib.h>`.
pub const ZLIB_NO_COMPRESSION: i32 = 0;
/// `Z_BEST_SPEED` (`1`) matching `<zlib.h>`.
pub const ZLIB_BEST_SPEED: i32 = 1;
/// `Z_BEST_COMPRESSION` (`9`) matching `<zlib.h>`.
pub const ZLIB_BEST_COMPRESSION: i32 = 9;

const Z_NO_FLUSH: c_int = 0;
const Z_FINISH: c_int = 4;

const Z_OK: c_int = 0;
const Z_STREAM_END: c_int = 1;
const Z_BUF_ERROR: c_int = -5;

const ZLIB_VERSION_CSTR: &CStr = c"1.3.2";
const DEFLATE_CHUNK_CAP: usize = u32::MAX as usize;

#[repr(C)]
pub(crate) struct ZStream {
    pub(crate) next_in: *const u8,
    pub(crate) avail_in: c_uint,
    pub(crate) total_in: c_ulong,
    pub(crate) next_out: *mut u8,
    pub(crate) avail_out: c_uint,
    pub(crate) total_out: c_ulong,
    pub(crate) msg: *const c_char,
    pub(crate) state: *mut c_void,
    pub(crate) zalloc: *mut c_void,
    pub(crate) zfree: *mut c_void,
    pub(crate) opaque: *mut c_void,
    pub(crate) data_type: c_int,
    pub(crate) adler: c_ulong,
    pub(crate) reserved: c_ulong,
}

impl Default for ZStream {
    fn default() -> Self {
        Self {
            next_in: ptr::null(),
            avail_in: 0,
            total_in: 0,
            next_out: ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: ptr::null(),
            state: ptr::null_mut(),
            zalloc: ptr::null_mut(),
            zfree: ptr::null_mut(),
            opaque: ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        }
    }
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
const _: () = {
    assert!(size_of::<ZStream>() == 112);
    assert!(std::mem::offset_of!(ZStream, next_in) == 0);
    assert!(std::mem::offset_of!(ZStream, avail_in) == 8);
    assert!(std::mem::offset_of!(ZStream, total_in) == 16);
    assert!(std::mem::offset_of!(ZStream, next_out) == 24);
    assert!(std::mem::offset_of!(ZStream, avail_out) == 32);
    assert!(std::mem::offset_of!(ZStream, total_out) == 40);
    assert!(std::mem::offset_of!(ZStream, msg) == 48);
    assert!(std::mem::offset_of!(ZStream, state) == 56);
    assert!(std::mem::offset_of!(ZStream, zalloc) == 64);
    assert!(std::mem::offset_of!(ZStream, zfree) == 72);
    assert!(std::mem::offset_of!(ZStream, opaque) == 80);
    assert!(std::mem::offset_of!(ZStream, data_type) == 88);
    assert!(std::mem::offset_of!(ZStream, adler) == 96);
    assert!(std::mem::offset_of!(ZStream, reserved) == 104);
};

extern "C" {
    fn zlibVersion() -> *const c_char;
    fn deflateInit_(
        strm: *mut ZStream,
        level: c_int,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    fn deflate(strm: *mut ZStream, flush: c_int) -> c_int;
    fn deflateBound(strm: *mut ZStream, source_len: c_ulong) -> c_ulong;
    fn deflateReset(strm: *mut ZStream) -> c_int;
    fn deflateEnd(strm: *mut ZStream) -> c_int;
    fn inflateInit_(
        strm: *mut ZStream,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    fn inflate(strm: *mut ZStream, flush: c_int) -> c_int;
    fn inflateReset(strm: *mut ZStream) -> c_int;
    fn inflateEnd(strm: *mut ZStream) -> c_int;
}

fn codec_err(msg: String) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_ADOBE_DEFLATE,
        message: msg,
    }
}

fn stream_err_message(stream: &ZStream, rc: c_int) -> String {
    if !stream.msg.is_null() {
        // SAFETY: zlib guarantees `stream.msg` points to a static NUL-terminated ASCII string
        // when non-null.
        let msg = unsafe { CStr::from_ptr(stream.msg) };
        msg.to_string_lossy().into_owned()
    } else {
        format!("zlib error {rc}")
    }
}

fn z_err(stream: &ZStream, op: &str, rc: c_int) -> TiffError {
    codec_err(format!("{op} failed: {}", stream_err_message(stream, rc)))
}

fn check_z_ok(stream: &ZStream, op: &str, rc: c_int) -> TiffResult<()> {
    if rc == Z_OK {
        Ok(())
    } else {
        Err(z_err(stream, op, rc))
    }
}

fn clear_stream_io(stream: &mut ZStream) {
    stream.next_in = ptr::null();
    stream.avail_in = 0;
    stream.next_out = ptr::null_mut();
    stream.avail_out = 0;
}

struct StreamIoGuard<'a>(&'a mut ZStream);

impl Drop for StreamIoGuard<'_> {
    fn drop(&mut self) {
        clear_stream_io(self.0);
    }
}

/// Returns the runtime system `libz` version string reported by `zlibVersion()`.
pub fn libz_version() -> &'static str {
    // SAFETY: `zlibVersion()` takes no arguments and returns a static NUL-terminated C string.
    let cstr = unsafe { CStr::from_ptr(zlibVersion()) };
    cstr.to_str().unwrap_or("unknown")
}

/// RAII wrapper around an initialized `zlib` deflate stream (`deflateInit_` / `deflateEnd`).
///
/// The underlying `z_stream_s` is heap-pinned in a `Box` before initialization because `zlib`'s
/// internal state retains a pointer to the `z_stream` address.
pub struct DeflateEncoder {
    stream: Box<ZStream>,
    needs_reset: bool,
}

// SAFETY: `DeflateEncoder` owns its `ZStream` and internal zlib heap allocations exclusively,
// and zlib state uses no thread-local storage.
unsafe impl Send for DeflateEncoder {}

impl DeflateEncoder {
    /// Creates a new `zlib` deflate encoder at `level` (`-1` for default or `0..=9`).
    pub fn new(level: i32) -> TiffResult<Self> {
        let mut stream = Box::new(ZStream::default());
        // SAFETY: `stream` is heap-allocated and initialized, `ZLIB_VERSION_CSTR` is a static
        // NUL-terminated string, and `size_of::<ZStream>()` matches `z_stream` in `<zlib.h>`.
        let rc = unsafe {
            deflateInit_(
                &mut *stream,
                level as c_int,
                ZLIB_VERSION_CSTR.as_ptr(),
                size_of::<ZStream>() as c_int,
            )
        };
        check_z_ok(&stream, &format!("deflateInit_ (level={level})"), rc)?;
        Ok(Self {
            stream,
            needs_reset: false,
        })
    }

    /// Resets the deflate stream so it can compress a new independent payload without reallocating.
    pub fn reset(&mut self) -> TiffResult<()> {
        // SAFETY: `self.stream` was successfully initialized by `deflateInit_`.
        let rc = unsafe { deflateReset(&mut *self.stream) };
        check_z_ok(&self.stream, "deflateReset", rc).inspect(|()| {
            self.needs_reset = false;
        })
    }

    /// Returns the worst-case compressed byte bound for `in_len` input bytes.
    fn stream_compress_bound(stream: &mut ZStream, in_len: usize) -> usize {
        let clamped = in_len.min(c_ulong::MAX as usize) as c_ulong;
        // SAFETY: `stream` was successfully initialized by `deflateInit_`.
        let bound = unsafe { deflateBound(stream, clamped) };
        usize::try_from(bound).unwrap_or(usize::MAX)
    }

    /// Compresses `input` directly into `out`'s spare capacity, tracking all newly reserved
    /// output capacity in `tracker` and truncating `out` back to its prior length on error.
    pub fn compress_into(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        self.compress_into_inner(input, out, tracker, DEFLATE_CHUNK_CAP, DEFLATE_CHUNK_CAP)
    }

    #[cfg(test)]
    pub(crate) fn compress_into_with_caps(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        tracker: &mut AllocTracker,
        in_chunk_cap: usize,
        out_chunk_cap: usize,
    ) -> TiffResult<()> {
        self.compress_into_inner(input, out, tracker, in_chunk_cap, out_chunk_cap)
    }

    fn compress_into_inner(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        tracker: &mut AllocTracker,
        in_chunk_cap: usize,
        out_chunk_cap: usize,
    ) -> TiffResult<()> {
        const MOD: &str = "zlib_compress";
        if self.needs_reset {
            self.reset()?;
        }
        self.needs_reset = true;

        let start = out.len();
        let cap = in_chunk_cap.clamp(1, DEFLATE_CHUNK_CAP);
        let out_cap = out_chunk_cap.clamp(1, DEFLATE_CHUNK_CAP);

        let res = (|| -> TiffResult<()> {
            let bound = Self::stream_compress_bound(&mut self.stream, input.len());
            let init_need = bound.min(out_cap);
            tracker.try_reserve_vec(out, init_need, MOD)?;

            let mut in_off = 0usize;
            let guard = StreamIoGuard(&mut self.stream);

            loop {
                if out.spare_capacity_mut().is_empty() {
                    let rem_bound =
                        Self::stream_compress_bound(guard.0, input.len() - in_off);
                    let grow = rem_bound.max(1).min(out_cap);
                    tracker.try_reserve_vec(out, grow, MOD)?;
                }

                let spare = out.spare_capacity_mut();
                let out_avail = spare.len().min(out_cap);
                let in_take = (input.len() - in_off).min(cap);
                let is_last = in_off + in_take == input.len();
                let flush = if is_last { Z_FINISH } else { Z_NO_FLUSH };

                guard.0.next_in = input[in_off..].as_ptr();
                guard.0.avail_in = in_take as c_uint;
                guard.0.next_out = spare.as_mut_ptr().cast::<u8>();
                guard.0.avail_out = out_avail as c_uint;

                // SAFETY: `guard.0` is initialized; `next_in` points to `in_take` readable bytes
                // and `next_out` points to `out_avail` writable bytes within `out`'s spare capacity.
                let rc = unsafe { deflate(&mut *guard.0, flush) };
                let consumed = in_take - (guard.0.avail_in as usize);
                let produced = out_avail - (guard.0.avail_out as usize);
                in_off += consumed;

                if produced > 0 {
                    let new_len = out.len() + produced;
                    // SAFETY: `deflate` wrote `produced <= out_avail <= spare.len()` initialized
                    // bytes immediately following `out[..out.len()]`.
                    unsafe {
                        out.set_len(new_len);
                    }
                }

                match rc {
                    Z_STREAM_END => return Ok(()),
                    Z_OK => {}
                    _ => return Err(z_err(guard.0, "deflate", rc)),
                }
            }
        })();

        if res.is_err() {
            out.truncate(start);
        }
        res
    }
}

impl Drop for DeflateEncoder {
    fn drop(&mut self) {
        // SAFETY: `self.stream` was initialized by `deflateInit_` and is freed exactly once.
        unsafe {
            let _ = deflateEnd(&mut *self.stream);
        }
    }
}

/// RAII wrapper around an initialized `zlib` inflate stream (`inflateInit_` / `inflateEnd`).
///
/// The underlying `z_stream_s` is heap-pinned in a `Box` before initialization so `zlib`'s
/// internal state retains a stable pointer across Rust moves.
pub struct InflateDecoder {
    stream: Box<ZStream>,
    needs_reset: bool,
}

// SAFETY: `InflateDecoder` owns its `ZStream` and internal zlib heap allocations exclusively,
// and zlib state uses no thread-local storage.
unsafe impl Send for InflateDecoder {}

impl InflateDecoder {
    /// Creates a new `zlib` inflate decoder.
    pub fn new() -> TiffResult<Self> {
        let mut stream = Box::new(ZStream::default());
        // SAFETY: `stream` is heap-allocated and initialized, `ZLIB_VERSION_CSTR` is static, and
        // `size_of::<ZStream>()` matches `z_stream` in `<zlib.h>`.
        let rc = unsafe {
            inflateInit_(
                &mut *stream,
                ZLIB_VERSION_CSTR.as_ptr(),
                size_of::<ZStream>() as c_int,
            )
        };
        check_z_ok(&stream, "inflateInit_", rc).map(|()| Self {
            stream,
            needs_reset: false,
        })
    }

    /// Resets the inflate stream so it can decode another independent payload without reallocating.
    pub fn reset(&mut self) -> TiffResult<()> {
        // SAFETY: `self.stream` was successfully initialized by `inflateInit_`.
        let rc = unsafe { inflateReset(&mut *self.stream) };
        check_z_ok(&self.stream, "inflateReset", rc).inspect(|()| {
            self.needs_reset = false;
        })
    }

    /// Decompresses `input` directly into `out`, rejecting outputs exceeding `out.len()` or
    /// `input.len() * max_ratio` (when `max_ratio > 0`) without allocating unbounded buffers.
    pub fn decompress_bounded(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        max_ratio: u64,
    ) -> TiffResult<usize> {
        self.decompress_bounded_inner(input, out, max_ratio, DEFLATE_CHUNK_CAP, false)
    }

    /// Decompresses `input` directly into `out`, stopping cleanly as soon as the first complete
    /// `zlib` stream finishes or `out` is completely filled (`out.len() > 0`), while still
    /// enforcing `max_ratio` (`CompressionBomb`) and failing closed on truncated/corrupt streams.
    pub(crate) fn decompress_prefix_bounded(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        max_ratio: u64,
    ) -> TiffResult<usize> {
        self.decompress_bounded_inner(input, out, max_ratio, DEFLATE_CHUNK_CAP, true)
    }

    #[cfg(test)]
    pub(crate) fn decompress_bounded_with_cap(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        max_ratio: u64,
        in_chunk_cap: usize,
    ) -> TiffResult<usize> {
        self.decompress_bounded_inner(input, out, max_ratio, in_chunk_cap, false)
    }

    fn decompress_bounded_inner(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        max_ratio: u64,
        in_chunk_cap: usize,
        allow_overlong: bool,
    ) -> TiffResult<usize> {
        if self.needs_reset {
            self.reset()?;
        }
        self.needs_reset = true;

        let ratio_limit = if max_ratio > 0 {
            Some((input.len() as u64).saturating_mul(max_ratio))
        } else {
            None
        };
        let effective_cap = match ratio_limit {
            Some(lim) => out.len().min(usize::try_from(lim).unwrap_or(usize::MAX)),
            None => out.len(),
        };

        let cap = in_chunk_cap.clamp(1, DEFLATE_CHUNK_CAP);
        let mut in_off = 0usize;
        let mut out_off = 0usize;
        let guard = StreamIoGuard(&mut self.stream);

        loop {
            let in_take = (input.len() - in_off).min(cap);
            let flush = Z_NO_FLUSH;
            let out_avail = (effective_cap - out_off).min(DEFLATE_CHUNK_CAP);

            guard.0.next_in = input[in_off..].as_ptr();
            guard.0.avail_in = in_take as c_uint;

            let rc = if out_avail > 0 {
                guard.0.next_out = out[out_off..].as_mut_ptr();
                guard.0.avail_out = out_avail as c_uint;
                // SAFETY: `guard.0` is initialized; `next_in` covers `in_take` bytes and
                // `next_out` covers `out_avail` mutable bytes within `out`.
                let rc = unsafe { inflate(&mut *guard.0, flush) };
                out_off += out_avail - (guard.0.avail_out as usize);
                rc
            } else {
                let mut probe = [0_u8; 1];
                guard.0.next_out = probe.as_mut_ptr();
                guard.0.avail_out = 1;
                // SAFETY: `guard.0` is initialized; `next_in` covers `in_take` bytes and
                // `next_out` points to the 1-byte `probe` buffer.
                let rc = unsafe { inflate(&mut *guard.0, flush) };
                if guard.0.avail_out == 0 {
                    if allow_overlong && out_off == out.len() && out_off > 0 {
                        return Ok(out_off);
                    }
                    let decoded = (out_off as u64).saturating_add(1);
                    return Err(match ratio_limit {
                        Some(lim) if decoded > lim => {
                            TiffError::CompressionBomb { decoded, limit: lim }
                        }
                        _ => codec_err(format!(
                            "decompressed zlib output exceeds destination buffer ({} bytes)",
                            out.len()
                        )),
                    });
                }
                rc
            };

            in_off += in_take - (guard.0.avail_in as usize);

            match rc {
                Z_STREAM_END => return Ok(out_off),
                Z_OK => {
                    if in_off == input.len() && guard.0.avail_out > 0 {
                        return Err(codec_err("truncated zlib stream".to_owned()));
                    }
                }
                Z_BUF_ERROR => {
                    return Err(codec_err("incomplete or truncated zlib stream".to_owned()));
                }
                _ => return Err(z_err(guard.0, "inflate", rc)),
            }
        }
    }
}

impl Drop for InflateDecoder {
    fn drop(&mut self) {
        // SAFETY: `self.stream` was initialized by `inflateInit_` and is freed exactly once.
        unsafe {
            let _ = inflateEnd(&mut *self.stream);
        }
    }
}

/// Compresses `input` into a freshly allocated `Vec<u8>` using system `zlib` at `level`
/// (`-1` for default or `0..=9`), enforcing `tracker` memory limits.
pub fn zlib_compress(
    input: &[u8],
    level: i32,
    tracker: &mut AllocTracker,
) -> TiffResult<Vec<u8>> {
    let before = tracker.current_cumulated();
    let mut out = Vec::new();
    if let Err(err) = zlib_compress_into(input, level, &mut out, tracker) {
        let delta = tracker.current_cumulated().saturating_sub(before);
        tracker.record_free(delta);
        return Err(err);
    }
    Ok(out)
}

/// Appends `zlib`-compressed bytes of `input` at `level` (`-1` or `0..=9`) onto `out`, tracking
/// output growth in `tracker`.
pub fn zlib_compress_into(
    input: &[u8],
    level: i32,
    out: &mut Vec<u8>,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    let mut enc = DeflateEncoder::new(level)?;
    enc.compress_into(input, out, tracker)
}

/// Decompresses `zlib`-wrapped `input` directly into `out`, returning the number of bytes written.
///
/// Rejects streams whose output exceeds `out.len()` or `input.len() * max_ratio` (when
/// `max_ratio > 0`) with [`TiffError::CompressionBomb`] or [`TiffError::Codec`] without
/// allocating unbounded memory.
pub fn zlib_decompress_bounded(
    input: &[u8],
    out: &mut [u8],
    max_ratio: u64,
) -> TiffResult<usize> {
    let mut dec = InflateDecoder::new()?;
    dec.decompress_bounded(input, out, max_ratio)
}

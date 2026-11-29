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

//! WebP compression codec (`COMPRESSION_WEBP = 50001`), backed by system `libwebp`.

use std::ffi::{c_float, c_int, c_void};
use std::mem::MaybeUninit;
use std::ptr;

use tiff_core::alloc::AllocTracker;
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags::{
    COMPRESSION_WEBP, PLANARCONFIG_CONTIG, SAMPLEFORMAT_UINT, TIFFTAG_WEBP_LEVEL,
    TIFFTAG_WEBP_LOSSLESS, TIFFTAG_WEBP_LOSSLESS_EXACT,
};
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecFieldVal, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard, CompressionCodec};

#[cfg(test)]
#[path = "webp_codec_tests.rs"]
mod webp_codec_tests;

const WEBP_MODULE: &str = "WEBP";
const WEBP_MAX_DIMENSION: u32 = 16_383;
const WEBP_DEFAULT_LEVEL: i32 = 75;
const WEBP_ENCODER_ABI_VERSION: c_int = 0x0210;
const WEBP_PRESET_DEFAULT: c_int = 0;

#[repr(C)]
struct WebPConfig {
    lossless: c_int,
    quality: c_float,
    method: c_int,
    image_hint: c_int,
    target_size: c_int,
    target_psnr: c_float,
    segments: c_int,
    sns_strength: c_int,
    filter_strength: c_int,
    filter_sharpness: c_int,
    filter_type: c_int,
    autofilter: c_int,
    alpha_compression: c_int,
    alpha_filtering: c_int,
    alpha_quality: c_int,
    pass: c_int,
    show_compressed: c_int,
    preprocessing: c_int,
    partitions: c_int,
    partition_limit: c_int,
    emulate_jpeg_size: c_int,
    thread_level: c_int,
    low_memory: c_int,
    near_lossless: c_int,
    exact: c_int,
    use_delta_palette: c_int,
    use_sharp_yuv: c_int,
    qmin: c_int,
    qmax: c_int,
}

type WebPWriterFunction =
    Option<unsafe extern "C" fn(data: *const u8, data_size: usize, picture: *const WebPPicture) -> c_int>;

#[repr(C)]
struct WebPPicture {
    use_argb: c_int,
    colorspace: c_int,
    width: c_int,
    height: c_int,
    y: *mut u8,
    u: *mut u8,
    v: *mut u8,
    y_stride: c_int,
    uv_stride: c_int,
    a: *mut u8,
    a_stride: c_int,
    pad1: [u32; 2],
    argb: *mut u32,
    argb_stride: c_int,
    pad2: [u32; 3],
    writer: WebPWriterFunction,
    custom_ptr: *mut c_void,
    extra_info_type: c_int,
    extra_info: *mut u8,
    stats: *mut c_void,
    error_code: c_int,
    progress_hook: *const c_void,
    user_data: *mut c_void,
    pad3: [u32; 3],
    pad4: *mut u8,
    pad5: *mut u8,
    pad6: [u32; 8],
    memory_: *mut c_void,
    memory_argb_: *mut c_void,
    pad7: [*mut c_void; 2],
}

#[repr(C)]
struct WebPMemoryWriter {
    mem: *mut u8,
    size: usize,
    max_size: usize,
    pad: [u32; 1],
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
const _: () = {
    use std::mem::{offset_of, size_of};
    assert!(size_of::<WebPConfig>() == 116);
    assert!(offset_of!(WebPConfig, lossless) == 0);
    assert!(offset_of!(WebPConfig, quality) == 4);
    assert!(offset_of!(WebPConfig, method) == 8);
    assert!(offset_of!(WebPConfig, exact) == 96);
    assert!(offset_of!(WebPConfig, qmax) == 112);

    assert!(size_of::<WebPPicture>() == 256);
    assert!(offset_of!(WebPPicture, use_argb) == 0);
    assert!(offset_of!(WebPPicture, width) == 8);
    assert!(offset_of!(WebPPicture, height) == 12);
    assert!(offset_of!(WebPPicture, writer) == 96);
    assert!(offset_of!(WebPPicture, custom_ptr) == 104);
    assert!(offset_of!(WebPPicture, error_code) == 136);
    assert!(offset_of!(WebPPicture, memory_) == 224);

    assert!(size_of::<WebPMemoryWriter>() == 32);
};

extern "C" {
    fn WebPGetEncoderVersion() -> c_int;
    fn WebPGetDecoderVersion() -> c_int;
    fn WebPEncodeRGB(
        rgb: *const u8,
        width: c_int,
        height: c_int,
        stride: c_int,
        quality_factor: c_float,
        output: *mut *mut u8,
    ) -> usize;
    fn WebPEncodeRGBA(
        rgba: *const u8,
        width: c_int,
        height: c_int,
        stride: c_int,
        quality_factor: c_float,
        output: *mut *mut u8,
    ) -> usize;
    fn WebPEncodeLosslessRGB(
        rgb: *const u8,
        width: c_int,
        height: c_int,
        stride: c_int,
        output: *mut *mut u8,
    ) -> usize;
    fn WebPEncodeLosslessRGBA(
        rgba: *const u8,
        width: c_int,
        height: c_int,
        stride: c_int,
        output: *mut *mut u8,
    ) -> usize;
    fn WebPConfigInitInternal(
        config: *mut WebPConfig,
        preset: c_int,
        quality: c_float,
        version: c_int,
    ) -> c_int;
    fn WebPValidateConfig(config: *const WebPConfig) -> c_int;
    fn WebPPictureInitInternal(picture: *mut WebPPicture, version: c_int) -> c_int;
    fn WebPPictureImportRGBA(picture: *mut WebPPicture, rgba: *const u8, rgba_stride: c_int) -> c_int;
    fn WebPPictureFree(picture: *mut WebPPicture);
    fn WebPMemoryWriterInit(writer: *mut WebPMemoryWriter);
    fn WebPMemoryWriterClear(writer: *mut WebPMemoryWriter);
    fn WebPMemoryWrite(data: *const u8, data_size: usize, picture: *const WebPPicture) -> c_int;
    fn WebPEncode(config: *const WebPConfig, picture: *mut WebPPicture) -> c_int;
    fn WebPGetInfo(
        data: *const u8,
        data_size: usize,
        width: *mut c_int,
        height: *mut c_int,
    ) -> c_int;
    fn WebPDecodeRGBInto(
        data: *const u8,
        data_size: usize,
        output_buffer: *mut u8,
        output_buffer_size: usize,
        output_stride: c_int,
    ) -> *mut u8;
    fn WebPDecodeRGBAInto(
        data: *const u8,
        data_size: usize,
        output_buffer: *mut u8,
        output_buffer_size: usize,
        output_stride: c_int,
    ) -> *mut u8;
    fn WebPFree(ptr: *mut c_void);
}

struct WebpFreeGuard(*mut u8);

impl Drop for WebpFreeGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `libwebp` (`WebPEncode*`) and is freed once.
            unsafe {
                WebPFree(self.0.cast::<c_void>());
            }
        }
    }
}

struct WebpPictureGuard(WebPPicture);

impl Drop for WebpPictureGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized by `WebPPictureInitInternal` and is freed once.
        unsafe {
            WebPPictureFree(&mut self.0);
        }
    }
}

struct WebpMemoryWriterGuard(WebPMemoryWriter);

impl Drop for WebpMemoryWriterGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized by `WebPMemoryWriterInit` and is cleared once.
        unsafe {
            WebPMemoryWriterClear(&mut self.0);
        }
    }
}

fn webp_err(message: impl Into<String>) -> TiffError {
    TiffError::Codec {
        scheme: COMPRESSION_WEBP,
        message: message.into(),
    }
}

fn check_webp_ok(ok: c_int, op: &str) -> TiffResult<()> {
    if ok == 0 {
        Err(webp_err(format!("{op} failed")))
    } else {
        Ok(())
    }
}

fn effective_bomb_guard(cfg: &WebpConfig, tracker: &AllocTracker) -> CompressionBombGuard {
    let max_decoded = match (cfg.max_decoded_bytes, tracker.max_single()) {
        (0, 0) => 0,
        (a, 0) => a,
        (0, b) => b,
        (a, b) => a.min(b),
    };
    CompressionBombGuard::new(cfg.max_ratio, max_decoded)
}

fn validate_webp_dims(
    width: u32,
    rows: u32,
    samples_per_pixel: u16,
) -> TiffResult<(c_int, c_int, c_int, usize)> {
    if width == 0 || rows == 0 || width > WEBP_MAX_DIMENSION || rows > WEBP_MAX_DIMENSION {
        return Err(webp_err(format!(
            "WEBP dimensions {width}x{rows} out of supported range 1..={WEBP_MAX_DIMENSION}"
        )));
    }
    if !matches!(samples_per_pixel, 3 | 4) {
        return Err(webp_err(format!(
            "WEBP driver only supports 3 (RGB) or 4 (RGBA) samples per pixel, got {samples_per_pixel}"
        )));
    }
    let stride = (width as c_int) * c_int::from(samples_per_pixel);
    let total_bytes = (width as usize) * (rows as usize) * usize::from(samples_per_pixel);
    Ok((width as c_int, rows as c_int, stride, total_bytes))
}

fn validate_dir_geometry(dir: &CodecDirSnapshot) -> TiffResult<()> {
    if dir.bits_per_sample != 8 {
        return Err(webp_err(format!(
            "WEBP requires 8-bit samples, got BitsPerSample={}",
            dir.bits_per_sample
        )));
    }
    if dir.sample_format != SAMPLEFORMAT_UINT {
        return Err(webp_err(format!(
            "WEBP requires unsigned integer SampleFormat (1), got {}",
            dir.sample_format
        )));
    }
    if dir.planar_config != PLANARCONFIG_CONTIG {
        return Err(webp_err(format!(
            "WEBP requires PlanarConfig = CONTIG (1), got {}",
            dir.planar_config
        )));
    }
    if !matches!(dir.samples_per_pixel, 3 | 4) {
        return Err(webp_err(format!(
            "WEBP requires 3 (RGB) or 4 (RGBA) SamplesPerPixel, got {}",
            dir.samples_per_pixel
        )));
    }
    Ok(())
}

fn validate_chunk_geometry(chunk: &ChunkInfo) -> TiffResult<(c_int, c_int, c_int, usize)> {
    if chunk.bits_per_sample != 8 {
        return Err(webp_err(format!(
            "WEBP requires 8-bit samples, got BitsPerSample={}",
            chunk.bits_per_sample
        )));
    }
    if chunk.sample_format != SAMPLEFORMAT_UINT {
        return Err(webp_err(format!(
            "WEBP requires unsigned integer SampleFormat (1), got {}",
            chunk.sample_format
        )));
    }
    if chunk.planar_config != PLANARCONFIG_CONTIG {
        return Err(webp_err(format!(
            "WEBP requires PlanarConfig = CONTIG (1), got {}",
            chunk.planar_config
        )));
    }
    validate_webp_dims(chunk.width, chunk.rows, chunk.samples_per_pixel)
}

fn parse_bool_flag(tag: u32, val: &CodecFieldVal, name: &str) -> TiffResult<bool> {
    let raw = match *val {
        CodecFieldVal::I32(v) => v,
        CodecFieldVal::U32(v) => i32::try_from(v).unwrap_or(-1),
        _ => {
            return Err(TiffError::InvalidTagValue {
                tag,
                message: format!("{name} requires an integer value (0 or 1)"),
            });
        }
    };
    match raw {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(TiffError::InvalidTagValue {
            tag,
            message: format!("Invalid {name} value {raw} (expected 0 or 1)"),
        }),
    }
}

/// Returns the runtime `(encoder_version, decoder_version)` packed integers reported by `libwebp`.
pub fn libwebp_versions() -> (i32, i32) {
    // SAFETY: Version query functions take no arguments and return packed ABI/version integers.
    unsafe { (WebPGetEncoderVersion(), WebPGetDecoderVersion()) }
}

/// Configuration for [`WebpCodec`] (`COMPRESSION_WEBP = 50001`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebpConfig {
    /// Compression quality/effort (`TIFFTAG_WEBP_LEVEL = 65568`, `0..=100`, default `75`).
    pub level: i32,
    /// Lossless mode (`TIFFTAG_WEBP_LOSSLESS = 65569`, default `false`).
    pub lossless: bool,
    /// Preserve exact RGB values beneath zero-alpha pixels in lossless RGBA mode
    /// (`TIFFTAG_WEBP_LOSSLESS_EXACT = 65571`, default `true`).
    pub lossless_exact: bool,
    /// Optional compression-bomb ratio guard (`0` = disabled).
    pub max_ratio: u64,
    /// Optional compression-bomb absolute decoded-byte limit (`0` = disabled).
    pub max_decoded_bytes: usize,
}

impl Default for WebpConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl WebpConfig {
    /// Creates a [`WebpConfig`] with LibTIFF defaults (`level = 75`, `lossless = false`,
    /// `lossless_exact = true`).
    pub const fn new() -> Self {
        Self {
            level: WEBP_DEFAULT_LEVEL,
            lossless: false,
            lossless_exact: true,
            max_ratio: 0,
            max_decoded_bytes: 0,
        }
    }

    /// Builder setter for [`Self::level`].
    pub const fn with_level(mut self, level: i32) -> Self {
        self.level = level;
        self
    }

    /// Builder setter for [`Self::lossless`].
    pub const fn with_lossless(mut self, lossless: bool) -> Self {
        self.lossless = lossless;
        self
    }

    /// Builder setter for [`Self::lossless_exact`].
    pub const fn with_lossless_exact(mut self, lossless_exact: bool) -> Self {
        self.lossless_exact = lossless_exact;
        self
    }

    /// Builder setter for [`Self::max_ratio`].
    pub const fn with_max_ratio(mut self, max_ratio: u64) -> Self {
        self.max_ratio = max_ratio;
        self
    }

    /// Builder setter for [`Self::max_decoded_bytes`].
    pub const fn with_max_decoded_bytes(mut self, max_decoded_bytes: usize) -> Self {
        self.max_decoded_bytes = max_decoded_bytes;
        self
    }

    /// Validates quality level bounds (`0..=100`).
    pub fn validate(&self) -> TiffResult<()> {
        if !(0..=100).contains(&self.level) {
            return Err(TiffError::InvalidTagValue {
                tag: TIFFTAG_WEBP_LEVEL,
                message: format!("Invalid WEBP quality level {} (expected 0..=100)", self.level),
            });
        }
        Ok(())
    }

    /// Handles `TIFFTAG_WEBP_LEVEL`, `TIFFTAG_WEBP_LOSSLESS`, and `TIFFTAG_WEBP_LOSSLESS_EXACT`.
    pub fn vset_field(&mut self, tag: u32, val: &CodecFieldVal) -> TiffResult<bool> {
        match tag {
            TIFFTAG_WEBP_LEVEL => {
                let lvl = match *val {
                    CodecFieldVal::I32(v) => v,
                    CodecFieldVal::U32(v) => i32::try_from(v).unwrap_or(-1),
                    _ => {
                        return Err(TiffError::InvalidTagValue {
                            tag,
                            message: "WEBP_LEVEL requires an integer value (0..=100)".into(),
                        });
                    }
                };
                if !(0..=100).contains(&lvl) {
                    return Err(TiffError::InvalidTagValue {
                        tag,
                        message: format!("Invalid WEBP_LEVEL {lvl} (expected 0..=100)"),
                    });
                }
                self.level = lvl;
                Ok(true)
            }
            TIFFTAG_WEBP_LOSSLESS => {
                self.lossless = parse_bool_flag(tag, val, "WEBP_LOSSLESS")?;
                Ok(true)
            }
            TIFFTAG_WEBP_LOSSLESS_EXACT => {
                self.lossless_exact = parse_bool_flag(tag, val, "WEBP_LOSSLESS_EXACT")?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Retrieves `TIFFTAG_WEBP_LEVEL`, `TIFFTAG_WEBP_LOSSLESS`, or `TIFFTAG_WEBP_LOSSLESS_EXACT`.
    pub fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        match tag {
            TIFFTAG_WEBP_LEVEL => Some(CodecFieldVal::I32(self.level)),
            TIFFTAG_WEBP_LOSSLESS => Some(CodecFieldVal::I32(i32::from(self.lossless))),
            TIFFTAG_WEBP_LOSSLESS_EXACT => {
                Some(CodecFieldVal::I32(i32::from(self.lossless_exact)))
            }
            _ => None,
        }
    }
}

fn encode_lossless_exact_rgba(
    input: &[u8],
    out: &mut Vec<u8>,
    w: c_int,
    h: c_int,
    stride: c_int,
    level: i32,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    let mut cfg_uninit = MaybeUninit::<WebPConfig>::zeroed();
    // SAFETY: `cfg_uninit` is writable memory for `WebPConfig`; `WEBP_ENCODER_ABI_VERSION` matches
    // the linked `libwebp` header ABI.
    let cfg_ok = unsafe {
        WebPConfigInitInternal(
            cfg_uninit.as_mut_ptr(),
            WEBP_PRESET_DEFAULT,
            level as c_float,
            WEBP_ENCODER_ABI_VERSION,
        )
    };
    check_webp_ok(cfg_ok, "WebPConfigInitInternal")?;
    // SAFETY: `WebPConfigInitInternal` succeeded and fully initialized `cfg_uninit`.
    let mut webp_cfg = unsafe { cfg_uninit.assume_init() };
    webp_cfg.lossless = 1;
    webp_cfg.quality = level as c_float;
    webp_cfg.exact = 1;

    // SAFETY: `webp_cfg` is fully initialized.
    check_webp_ok(unsafe { WebPValidateConfig(&webp_cfg) }, "WebPValidateConfig")?;

    let mut pic_uninit = MaybeUninit::<WebPPicture>::zeroed();
    // SAFETY: `pic_uninit` is writable memory for `WebPPicture`.
    let pic_ok = unsafe { WebPPictureInitInternal(pic_uninit.as_mut_ptr(), WEBP_ENCODER_ABI_VERSION) };
    check_webp_ok(pic_ok, "WebPPictureInitInternal")?;
    // SAFETY: `WebPPictureInitInternal` succeeded; `WebpPictureGuard` guarantees `WebPPictureFree`.
    let mut pic_guard = WebpPictureGuard(unsafe { pic_uninit.assume_init() });
    pic_guard.0.use_argb = 1;
    pic_guard.0.width = w;
    pic_guard.0.height = h;

    let mut writer_uninit = MaybeUninit::<WebPMemoryWriter>::zeroed();
    // SAFETY: `writer_uninit` is writable memory for `WebPMemoryWriter`.
    unsafe {
        WebPMemoryWriterInit(writer_uninit.as_mut_ptr());
    }
    // SAFETY: `WebPMemoryWriterInit` initialized `writer_uninit`; `WebpMemoryWriterGuard` frees it.
    let mut writer_guard = WebpMemoryWriterGuard(unsafe { writer_uninit.assume_init() });
    pic_guard.0.writer = Some(WebPMemoryWrite);
    pic_guard.0.custom_ptr = (&mut writer_guard.0 as *mut WebPMemoryWriter).cast::<c_void>();

    // SAFETY: `pic_guard.0` has valid `width`/`height`; `input` holds at least `rows * stride` bytes.
    let import_ok = unsafe { WebPPictureImportRGBA(&mut pic_guard.0, input.as_ptr(), stride) };
    check_webp_ok(import_ok, "WebPPictureImportRGBA")?;

    // SAFETY: `webp_cfg` and `pic_guard.0` are initialized; `writer_guard.0` remains alive for the
    // duration of `WebPEncode`.
    let enc_ok = unsafe { WebPEncode(&webp_cfg, &mut pic_guard.0) };
    check_webp_ok(enc_ok, "WebPEncode lossless exact")?;

    // SAFETY: `WebPEncode` succeeded, so `writer_guard.0.mem` points to `writer_guard.0.size` bytes.
    let encoded = unsafe { std::slice::from_raw_parts(writer_guard.0.mem, writer_guard.0.size) };
    tracker.try_reserve_vec(out, encoded.len(), WEBP_MODULE)?;
    out.extend_from_slice(encoded);
    Ok(())
}

/// Encodes 8-bit `RGB` (`samples_per_pixel = 3`) or `RGBA` (`samples_per_pixel = 4`) pixel data
/// using `libwebp`, appending the WebP bitstream onto `out` while tracking capacity in `tracker`.
pub fn encode_webp(
    input: &[u8],
    out: &mut Vec<u8>,
    width: u32,
    rows: u32,
    samples_per_pixel: u16,
    cfg: &WebpConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    cfg.validate()?;
    let (w, h, stride, expected_bytes) = validate_webp_dims(width, rows, samples_per_pixel)?;
    if input.len() < expected_bytes {
        return Err(webp_err(format!(
            "WEBP input buffer too small: need {expected_bytes} bytes, got {}",
            input.len()
        )));
    }

    if cfg.lossless && samples_per_pixel == 4 && cfg.lossless_exact {
        return encode_lossless_exact_rgba(
            &input[..expected_bytes],
            out,
            w,
            h,
            stride,
            cfg.level,
            tracker,
        );
    }

    let mut raw_ptr: *mut u8 = ptr::null_mut();
    let quality = cfg.level as c_float;
    // SAFETY: `input` contains at least `expected_bytes = rows * stride` readable bytes,
    // `w`/`h`/`stride` are positive `c_int`s, and `raw_ptr` receives the `libwebp`-allocated buffer.
    let encoded_len = unsafe {
        match (cfg.lossless, samples_per_pixel) {
            (false, 3) => WebPEncodeRGB(input.as_ptr(), w, h, stride, quality, &mut raw_ptr),
            (false, _) => WebPEncodeRGBA(input.as_ptr(), w, h, stride, quality, &mut raw_ptr),
            (true, 3) => WebPEncodeLosslessRGB(input.as_ptr(), w, h, stride, &mut raw_ptr),
            (true, _) => WebPEncodeLosslessRGBA(input.as_ptr(), w, h, stride, &mut raw_ptr),
        }
    };
    let guard = WebpFreeGuard(raw_ptr);
    check_webp_ok(c_int::from(encoded_len > 0 && !guard.0.is_null()), "libwebp encode")?;

    // SAFETY: `libwebp` returned non-zero `encoded_len` and non-null `guard.0`, valid until `guard` drops.
    let encoded = unsafe { std::slice::from_raw_parts(guard.0, encoded_len) };
    tracker.try_reserve_vec(out, encoded.len(), WEBP_MODULE)?;
    out.extend_from_slice(encoded);
    Ok(())
}

/// Decodes a WebP bitstream `input` directly into `out`, validating header dimensions via
/// `WebPGetInfo` and enforcing [`CompressionBombGuard`] + [`AllocTracker`] caps before decoding.
pub fn decode_webp(
    input: &[u8],
    out: &mut [u8],
    width: u32,
    rows: u32,
    samples_per_pixel: u16,
    cfg: &WebpConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    let (_, _, stride, expected_bytes) = validate_webp_dims(width, rows, samples_per_pixel)?;
    if out.len() < expected_bytes {
        return Err(webp_err(format!(
            "WEBP output buffer too small: need {expected_bytes} bytes, got {}",
            out.len()
        )));
    }
    if input.is_empty() {
        return Err(webp_err("Empty WEBP payload"));
    }

    let mut info_w: c_int = 0;
    let mut info_h: c_int = 0;
    // SAFETY: `input` is a valid non-empty byte slice and `info_w`/`info_h` are valid out-pointers.
    let info_ok = unsafe { WebPGetInfo(input.as_ptr(), input.len(), &mut info_w, &mut info_h) };
    check_webp_ok(
        c_int::from(info_ok != 0 && info_w > 0 && info_h > 0),
        "WebPGetInfo",
    )?;
    if info_w as u32 != width || info_h as u32 != rows {
        return Err(webp_err(format!(
            "WEBP dimension mismatch: stream is {info_w}x{info_h}, expected {width}x{rows}"
        )));
    }

    let guard = effective_bomb_guard(cfg, tracker);
    guard.check_output(input.len(), expected_bytes as u64)?;
    tracker.check_limit(expected_bytes, WEBP_MODULE)?;

    // SAFETY: `input` has `input.len()` readable bytes, `out` has `expected_bytes` writable bytes
    // matching `(info_w, info_h)` and `stride = width * samples_per_pixel`.
    let dec_ptr = unsafe {
        if samples_per_pixel == 3 {
            WebPDecodeRGBInto(
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
                expected_bytes,
                stride,
            )
        } else {
            WebPDecodeRGBAInto(
                input.as_ptr(),
                input.len(),
                out.as_mut_ptr(),
                expected_bytes,
                stride,
            )
        }
    };
    check_webp_ok(c_int::from(!dec_ptr.is_null()), "WebPDecodeInto")?;
    Ok(expected_bytes)
}

/// [`CompressionCodec`] implementation for `COMPRESSION_WEBP` (`50001`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebpCodec {
    config: WebpConfig,
}

impl WebpCodec {
    /// Creates a new [`WebpCodec`] with default settings (`level = 75`, `lossless = false`,
    /// `lossless_exact = true`).
    pub const fn new() -> Self {
        Self {
            config: WebpConfig::new(),
        }
    }

    /// Creates a [`WebpCodec`] from an explicit [`WebpConfig`].
    pub const fn with_config(config: WebpConfig) -> Self {
        Self { config }
    }

    /// Returns a shared reference to the underlying [`WebpConfig`].
    pub const fn config(&self) -> &WebpConfig {
        &self.config
    }
}

impl CompressionCodec for WebpCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_WEBP
    }

    fn name(&self) -> &str {
        "WEBP"
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.config.max_ratio = max_ratio;
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_WEBP)
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        validate_dir_geometry(dir)
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_geometry(dir)
    }

    fn pre_decode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_geometry(dir)
    }

    fn pre_encode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_geometry(dir)
    }

    fn vset_field(&mut self, tag: u32, val: CodecFieldVal) -> TiffResult<bool> {
        self.config.vset_field(tag, &val)
    }

    fn vget_field(&self, tag: u32) -> Option<CodecFieldVal> {
        self.config.vget_field(tag)
    }

    fn cleanup(&mut self) {
        let max_ratio = self.config.max_ratio;
        let max_decoded_bytes = self.config.max_decoded_bytes;
        self.config = WebpConfig::new()
            .with_max_ratio(max_ratio)
            .with_max_decoded_bytes(max_decoded_bytes);
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        check_out_capacity(
            COMPRESSION_WEBP,
            self.name(),
            out.len(),
            chunk.expected_decoded_bytes,
        )?;
        let (_, _, _, total_bytes) = validate_chunk_geometry(chunk)?;
        if chunk.expected_decoded_bytes > 0 && chunk.expected_decoded_bytes != total_bytes {
            return Err(webp_err(format!(
                "WEBP expected_decoded_bytes mismatch: got {}, expected {total_bytes}",
                chunk.expected_decoded_bytes
            )));
        }
        decode_webp(
            input,
            out,
            chunk.width,
            chunk.rows,
            chunk.samples_per_pixel,
            &self.config,
            tracker,
        )
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let _ = validate_chunk_geometry(chunk)?;
        encode_webp(
            input,
            out,
            chunk.width,
            chunk.rows,
            chunk.samples_per_pixel,
            &self.config,
            tracker,
        )
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

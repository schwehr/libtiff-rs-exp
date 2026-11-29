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
const WEBP_DECODER_ABI_VERSION: c_int = 0x0209;
const WEBP_PRESET_DEFAULT: c_int = 0;
const VP8_STATUS_OK: c_int = 0;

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
struct WebPBitstreamFeatures {
    width: c_int,
    height: c_int,
    has_alpha: c_int,
    has_animation: c_int,
    format: c_int,
    pad: [u32; 5],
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

    assert!(size_of::<WebPBitstreamFeatures>() == 40);
    assert!(offset_of!(WebPBitstreamFeatures, width) == 0);
    assert!(offset_of!(WebPBitstreamFeatures, height) == 4);
    assert!(offset_of!(WebPBitstreamFeatures, has_alpha) == 8);
    assert!(offset_of!(WebPBitstreamFeatures, has_animation) == 12);
    assert!(offset_of!(WebPBitstreamFeatures, format) == 16);
};

extern "C" {
    fn WebPGetEncoderVersion() -> c_int;
    fn WebPGetDecoderVersion() -> c_int;
    fn WebPConfigInitInternal(
        config: *mut WebPConfig,
        preset: c_int,
        quality: c_float,
        version: c_int,
    ) -> c_int;
    fn WebPValidateConfig(config: *const WebPConfig) -> c_int;
    fn WebPPictureInitInternal(picture: *mut WebPPicture, version: c_int) -> c_int;
    fn WebPPictureImportRGB(picture: *mut WebPPicture, rgb: *const u8, rgb_stride: c_int) -> c_int;
    fn WebPPictureImportRGBA(picture: *mut WebPPicture, rgba: *const u8, rgba_stride: c_int) -> c_int;
    fn WebPPictureFree(picture: *mut WebPPicture);
    fn WebPEncode(config: *const WebPConfig, picture: *mut WebPPicture) -> c_int;
    fn WebPGetFeaturesInternal(
        data: *const u8,
        data_size: usize,
        features: *mut WebPBitstreamFeatures,
        version: c_int,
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

struct WebpVecWriter<'a> {
    out: &'a mut Vec<u8>,
    tracker: &'a mut AllocTracker,
    reserved_bytes: usize,
    err: Option<TiffError>,
}

unsafe extern "C" fn webp_vec_writer(
    data: *const u8,
    data_size: usize,
    picture: *const WebPPicture,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if picture.is_null() {
            return 0;
        }
        // SAFETY: `picture` was verified non-null and stays live for the duration of `WebPEncode`.
        let custom_ptr = unsafe { (*picture).custom_ptr };
        if custom_ptr.is_null() {
            return 0;
        }
        // SAFETY: `custom_ptr` points to a live `WebpVecWriter` outliving `WebpPictureGuard`.
        let ctx = unsafe { &mut *custom_ptr.cast::<WebpVecWriter<'_>>() };
        if ctx.err.is_some() {
            return 0;
        }
        if data_size == 0 {
            return 1;
        }
        if data.is_null() {
            ctx.err = Some(webp_err("libwebp writer received null data pointer"));
            return 0;
        }
        match ctx.tracker.try_reserve_vec(ctx.out, data_size, WEBP_MODULE) {
            Ok(delta) => ctx.reserved_bytes += delta,
            Err(e) => {
                ctx.err = Some(e);
                return 0;
            }
        }
        // SAFETY: `data` is non-null and valid for `data_size` readable bytes from `libwebp`.
        let slice = unsafe { std::slice::from_raw_parts(data, data_size) };
        ctx.out.extend_from_slice(slice);
        1
    }))
    .unwrap_or(0)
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

    let mut cfg_uninit = MaybeUninit::<WebPConfig>::zeroed();
    // SAFETY: `cfg_uninit` is writable memory for `WebPConfig`; `WEBP_ENCODER_ABI_VERSION` matches
    // the linked `libwebp` header ABI.
    let cfg_ok = unsafe {
        WebPConfigInitInternal(
            cfg_uninit.as_mut_ptr(),
            WEBP_PRESET_DEFAULT,
            cfg.level as c_float,
            WEBP_ENCODER_ABI_VERSION,
        )
    };
    check_webp_ok(cfg_ok, "WebPConfigInitInternal")?;
    // SAFETY: `WebPConfigInitInternal` succeeded and fully initialized `cfg_uninit`.
    let mut webp_cfg = unsafe { cfg_uninit.assume_init() };
    webp_cfg.lossless = c_int::from(cfg.lossless);
    webp_cfg.quality = cfg.level as c_float;
    webp_cfg.exact = c_int::from(cfg.lossless && cfg.lossless_exact);

    // SAFETY: `webp_cfg` is fully initialized.
    check_webp_ok(unsafe { WebPValidateConfig(&webp_cfg) }, "WebPValidateConfig")?;

    let out_start = out.len();
    let mut writer_ctx = WebpVecWriter {
        out,
        tracker,
        reserved_bytes: 0,
        err: None,
    };

    let (enc_ok, import_ok) = {
        let mut pic_uninit = MaybeUninit::<WebPPicture>::zeroed();
        // SAFETY: `pic_uninit` is writable memory for `WebPPicture`.
        let pic_ok =
            unsafe { WebPPictureInitInternal(pic_uninit.as_mut_ptr(), WEBP_ENCODER_ABI_VERSION) };
        check_webp_ok(pic_ok, "WebPPictureInitInternal")?;
        // SAFETY: `WebPPictureInitInternal` succeeded; `WebpPictureGuard` guarantees `WebPPictureFree`.
        let mut pic_guard = WebpPictureGuard(unsafe { pic_uninit.assume_init() });
        pic_guard.0.use_argb = c_int::from(cfg.lossless);
        pic_guard.0.width = w;
        pic_guard.0.height = h;
        pic_guard.0.writer = Some(webp_vec_writer);
        pic_guard.0.custom_ptr = (&mut writer_ctx as *mut WebpVecWriter<'_>).cast::<c_void>();

        // SAFETY: `pic_guard.0` has valid `width`/`height`; `input` holds at least `rows * stride`
        // readable bytes.
        let import_ok = unsafe {
            if samples_per_pixel == 3 {
                WebPPictureImportRGB(&mut pic_guard.0, input.as_ptr(), stride)
            } else {
                WebPPictureImportRGBA(&mut pic_guard.0, input.as_ptr(), stride)
            }
        };
        let enc_ok = if import_ok != 0 {
            // SAFETY: `webp_cfg` and `pic_guard.0` are initialized; `writer_ctx` outlives `pic_guard`.
            unsafe { WebPEncode(&webp_cfg, &mut pic_guard.0) }
        } else {
            0
        };
        (enc_ok, import_ok)
    };
    check_webp_ok(import_ok, "WebPPictureImportRGB(A)")?;

    let res = match writer_ctx.err.take() {
        Some(err) => Err(err),
        None => check_webp_ok(enc_ok, "WebPEncode"),
    };
    if res.is_err() {
        let reserved = writer_ctx.reserved_bytes;
        tracker.record_free(reserved);
        out.truncate(out_start);
        if out_start == 0 {
            out.shrink_to_fit();
        }
    }
    res
}

/// Decodes a WebP bitstream `input` directly into `out`, validating header features via
/// `WebPGetFeaturesInternal` and enforcing [`CompressionBombGuard`] + [`AllocTracker`] caps.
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

    let mut features_uninit = MaybeUninit::<WebPBitstreamFeatures>::zeroed();
    // SAFETY: `input` is a valid non-empty byte slice and `features_uninit` is writable.
    let feat_rc = unsafe {
        WebPGetFeaturesInternal(
            input.as_ptr(),
            input.len(),
            features_uninit.as_mut_ptr(),
            WEBP_DECODER_ABI_VERSION,
        )
    };
    // SAFETY: `WebPGetFeaturesInternal` zero-initializes or populates `features_uninit`.
    let features = unsafe { features_uninit.assume_init() };
    check_webp_ok(
        c_int::from(feat_rc == VP8_STATUS_OK && features.width > 0 && features.height > 0),
        "WebPGetFeaturesInternal",
    )?;
    if features.width as u32 != width || features.height as u32 != rows {
        return Err(webp_err(format!(
            "WEBP dimension mismatch: stream is {}x{}, expected {width}x{rows}",
            features.width, features.height
        )));
    }
    if samples_per_pixel == 3 && features.has_alpha != 0 {
        return Err(webp_err(
            "WEBP stream contains alpha channel, cannot decode into 3-sample target",
        ));
    }

    let guard = effective_bomb_guard(cfg, tracker);
    guard.check_output(input.len(), expected_bytes as u64)?;
    tracker.check_limit(expected_bytes, WEBP_MODULE)?;

    // SAFETY: `input` has `input.len()` readable bytes, `out` has `expected_bytes` writable bytes
    // matching `(features.width, features.height)` and `stride = width * samples_per_pixel`.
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

    /// Returns the maximum expected expansion ratio matching upstream `tif_webp.c`
    /// (`104_194` for 4-spp RGBA, `78_146` for 3-spp RGB).
    pub(crate) fn max_compression_ratio(&self, dir: &CodecDirSnapshot) -> u64 {
        if dir.samples_per_pixel == 4 {
            104_194
        } else {
            78_146
        }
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

    fn max_compression_ratio(&self, dir: &CodecDirSnapshot) -> u64 {
        WebpCodec::max_compression_ratio(self, dir)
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

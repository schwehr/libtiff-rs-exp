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

//! ISO JBIG bilevel compression codec (`COMPRESSION_JBIG = 34661`), backed by system `libjbig`
//! when the `jbig` Cargo feature is enabled.

use tiff_core::alloc::AllocTracker;
use tiff_core::error::TiffResult;
use tiff_core::tags::COMPRESSION_JBIG;
use tiff_io::codec_hooks::{CodecDirSnapshot, CodecIoContext};
use tiff_io::field::{codec_fields_for_scheme, FieldDescriptor};

use crate::codec::{ChunkInfo, CompressionCodec};

#[cfg(test)]
#[path = "jbig_codec_tests.rs"]
mod jbig_codec_tests;

/// Security and memory configuration for [`JbigCodec`] (`COMPRESSION_JBIG = 34661`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JbigConfig {
    /// Optional compression-bomb ratio guard (`0` = disabled).
    pub max_ratio: u64,
    /// Optional compression-bomb absolute decoded-byte limit (`0` = disabled).
    pub max_decoded_bytes: usize,
}

impl JbigConfig {
    /// Creates a [`JbigConfig`] with bomb guards disabled (`0`).
    pub const fn new() -> Self {
        Self {
            max_ratio: 0,
            max_decoded_bytes: 0,
        }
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
}

#[cfg(feature = "jbig")]
mod imp {
    use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr};
    use std::mem::{align_of, offset_of, size_of, MaybeUninit};

    use tiff_core::alloc::AllocTracker;
    use tiff_core::error::{TiffError, TiffResult};
    use tiff_core::swab::reverse_bits;
    use tiff_core::tags::{
        COMPRESSION_JBIG, FILLORDER_LSB2MSB, FILLORDER_MSB2LSB, PLANARCONFIG_CONTIG,
        PLANARCONFIG_SEPARATE,
    };
    use tiff_io::codec_hooks::CodecDirSnapshot;

    use super::JbigConfig;
    use crate::codec::{check_out_capacity, ChunkInfo, CompressionBombGuard};

    const JBIG_MODULE: &str = "JBIG";
    const JBIG_BIH_LEN: usize = 20;
    const JBG_EOK: c_int = 0;
    const JBG_ATMOVES_MAX: usize = 64;
    const JBIG_MAX_LAYERS: u8 = 20;

    type JbgDataOutFn = unsafe extern "C" fn(*mut u8, usize, *mut c_void);

    #[repr(C)]
    pub(super) struct JbgEncState {
        d: c_int,
        xd: c_ulong,
        yd: c_ulong,
        pub(super) yd1: c_ulong,
        planes: c_int,
        dl: c_int,
        dh: c_int,
        l0: c_ulong,
        stripes: c_ulong,
        lhp: [*mut *mut u8; 2],
        highres: *mut c_int,
        order: c_int,
        options: c_int,
        mx: c_uint,
        my: c_uint,
        tx: *mut c_int,
        dppriv: *mut c_char,
        res_tab: *mut c_char,
        sde: *mut c_void,
        s: *mut c_void,
        free_list: *mut c_void,
        data_out: Option<JbgDataOutFn>,
        file: *mut c_void,
        tp: *mut c_char,
        comment: *mut u8,
        comment_len: c_ulong,
    }

    #[repr(C)]
    struct JbgDecState {
        d: c_int,
        dl: c_int,
        xd: c_ulong,
        yd: c_ulong,
        planes: c_int,
        l0: c_ulong,
        stripes: c_ulong,
        order: c_int,
        options: c_int,
        mx: c_int,
        my: c_int,
        dppriv: *mut c_char,
        ii: [c_ulong; 3],
        lhp: [*mut *mut u8; 2],
        tx: *mut *mut c_int,
        ty: *mut *mut c_int,
        s: *mut *mut c_void,
        reset: *mut *mut c_int,
        bie_len: c_ulong,
        buffer: [u8; 20],
        buf_len: c_int,
        comment_skip: c_ulong,
        x: c_ulong,
        i: c_ulong,
        at_moves: c_int,
        at_line: [c_ulong; JBG_ATMOVES_MAX],
        at_tx: [c_int; JBG_ATMOVES_MAX],
        at_ty: [c_int; JBG_ATMOVES_MAX],
        line_h1: c_ulong,
        line_h2: c_ulong,
        line_h3: c_ulong,
        line_l1: c_ulong,
        line_l2: c_ulong,
        line_l3: c_ulong,
        pseudo: c_int,
        lntp: *mut *mut c_int,
        xmax: c_ulong,
        ymax: c_ulong,
        dmax: c_int,
        // Present in patched libjbig builds; unused padding for older builds.
        maxmem: usize,
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    const _: () = {
        assert!(size_of::<JbgEncState>() == 192);
        assert!(align_of::<JbgEncState>() == 8);
        assert!(offset_of!(JbgEncState, planes) == 32);
        assert!(offset_of!(JbgEncState, data_out) == 152);
        assert!(offset_of!(JbgEncState, file) == 160);
        assert!(offset_of!(JbgEncState, comment_len) == 184);

        assert!(size_of::<JbgDecState>() == 1328);
        assert!(align_of::<JbgDecState>() == 8);
        assert!(offset_of!(JbgDecState, planes) == 24);
        assert!(offset_of!(JbgDecState, xmax) == 1296);
        assert!(offset_of!(JbgDecState, ymax) == 1304);
        assert!(offset_of!(JbgDecState, dmax) == 1312);
        assert!(offset_of!(JbgDecState, maxmem) == 1320);
    };

    extern "C" {
        pub(super) fn jbg_enc_init(
            s: *mut JbgEncState,
            x: c_ulong,
            y: c_ulong,
            planes: c_int,
            p: *mut *mut u8,
            data_out: JbgDataOutFn,
            file: *mut c_void,
        );
        pub(super) fn jbg_enc_out(s: *mut JbgEncState);
        fn jbg_enc_free(s: *mut JbgEncState);

        fn jbg_dec_init(s: *mut JbgDecState);
        fn jbg_dec_maxsize(s: *mut JbgDecState, xmax: c_ulong, ymax: c_ulong);
        fn jbg_dec_in(s: *mut JbgDecState, data: *mut u8, len: usize, cnt: *mut usize) -> c_int;
        fn jbg_dec_getwidth(s: *const JbgDecState) -> c_ulong;
        fn jbg_dec_getheight(s: *const JbgDecState) -> c_ulong;
        fn jbg_dec_getimage(s: *const JbgDecState, plane: c_int) -> *mut u8;
        fn jbg_dec_getsize(s: *const JbgDecState) -> c_ulong;
        fn jbg_dec_free(s: *mut JbgDecState);
        fn jbg_strerror(errnum: c_int) -> *const c_char;
        fn jbg_newlen(bie: *mut u8, len: usize) -> c_int;
    }

    #[cfg(test)]
    #[test]
    fn decoder_init_does_not_overwrite_adjacent_memory() {
        #[repr(C)]
        struct GuardedState {
            state: JbgDecState,
            guard: [u8; 32],
        }

        // SAFETY: All-zero storage is valid for the C state prior to initialization.
        let state = unsafe { MaybeUninit::<JbgDecState>::zeroed().assume_init() };
        let mut guarded = GuardedState {
            state,
            guard: [0xa5; 32],
        };
        // SAFETY: The decoder state is initialized and freed exactly once.
        unsafe {
            jbg_dec_init(&mut guarded.state);
            jbg_dec_free(&mut guarded.state);
        }
        assert_eq!(guarded.guard, [0xa5; 32]);
    }

    pub(super) struct JbgEncGuard {
        pub(super) state: Box<JbgEncState>,
        pub(super) initialized: bool,
    }

    impl JbgEncGuard {
        pub(super) fn new_uninit() -> Self {
            // SAFETY: `JbgEncState` is an all-zero-valid C POD struct before `jbg_enc_init`.
            let state = Box::new(unsafe { MaybeUninit::<JbgEncState>::zeroed().assume_init() });
            Self {
                state,
                initialized: false,
            }
        }
    }

    impl Drop for JbgEncGuard {
        fn drop(&mut self) {
            if self.initialized {
                // SAFETY: `self.state` was initialized by `jbg_enc_init` and is freed once.
                unsafe {
                    jbg_enc_free(&mut *self.state);
                }
            }
        }
    }

    struct JbgDecGuard {
        state: Box<JbgDecState>,
    }

    impl JbgDecGuard {
        fn init() -> Self {
            // SAFETY: `JbgDecState` is a C POD struct immediately initialized by `jbg_dec_init`.
            let mut state = Box::new(unsafe { MaybeUninit::<JbgDecState>::zeroed().assume_init() });
            // SAFETY: `state` points to valid writable `JbgDecState` storage.
            unsafe {
                jbg_dec_init(&mut *state);
            }
            Self { state }
        }
    }

    impl Drop for JbgDecGuard {
        fn drop(&mut self) {
            // SAFETY: `self.state` was initialized by `jbg_dec_init` and is freed once.
            unsafe {
                jbg_dec_free(&mut *self.state);
            }
        }
    }

    pub(super) struct JbgEncOutCtx<'a> {
        pub(super) out: &'a mut Vec<u8>,
        pub(super) tracker: &'a mut AllocTracker,
        pub(super) reserved_bytes: usize,
        pub(super) err: Option<TiffError>,
    }

    pub(super) unsafe extern "C" fn jbig_data_out_cb(
        start: *mut u8,
        len: usize,
        file: *mut c_void,
    ) {
        if file.is_null() || start.is_null() || len == 0 {
            return;
        }
        // SAFETY: `file` was passed as `&mut JbgEncOutCtx` for the duration of `jbg_enc_out`.
        let ctx = unsafe { &mut *file.cast::<JbgEncOutCtx<'_>>() };
        if ctx.err.is_some() {
            return;
        }
        match ctx.tracker.try_reserve_vec(ctx.out, len, JBIG_MODULE) {
            Ok(delta) => ctx.reserved_bytes += delta,
            Err(e) => {
                ctx.err = Some(e);
                return;
            }
        }
        // SAFETY: `start` is valid for `len` readable bytes provided by `libjbig`.
        let slice = unsafe { std::slice::from_raw_parts(start, len) };
        ctx.out.extend_from_slice(slice);
    }

    pub(crate) fn jbig_err(message: impl Into<String>) -> TiffError {
        TiffError::Codec {
            scheme: COMPRESSION_JBIG,
            message: message.into(),
        }
    }

    fn jbg_err_str(rc: c_int) -> String {
        // SAFETY: `jbg_strerror` returns a static NUL-terminated C string for any `int`.
        let cstr = unsafe { CStr::from_ptr(jbg_strerror(rc)) };
        cstr.to_string_lossy().into_owned()
    }

    pub(super) fn effective_bomb_guard(
        cfg: &JbigConfig,
        tracker: &AllocTracker,
    ) -> CompressionBombGuard {
        let max_decoded = match (cfg.max_decoded_bytes, tracker.max_single()) {
            (0, 0) => 0,
            (a, 0) => a,
            (0, b) => b,
            (a, b) => a.min(b),
        };
        CompressionBombGuard::new(cfg.max_ratio, max_decoded)
    }

    pub(crate) fn validate_dir_layout(dir: &CodecDirSnapshot) -> TiffResult<()> {
        if dir.bits_per_sample != 1 || dir.samples_per_pixel != 1 {
            return Err(jbig_err(format!(
                "JBIG supports only 1-bit single-sample images (got BitsPerSample={}, SamplesPerPixel={})",
                dir.bits_per_sample, dir.samples_per_pixel
            )));
        }
        if !matches!(
            dir.planar_config,
            PLANARCONFIG_CONTIG | PLANARCONFIG_SEPARATE
        ) {
            return Err(jbig_err(format!(
                "Unsupported JBIG PlanarConfig {}",
                dir.planar_config
            )));
        }
        Ok(())
    }

    pub(crate) fn validate_encode_dir(dir: &CodecDirSnapshot) -> TiffResult<()> {
        validate_dir_layout(dir)?;
        if dir.is_tiled {
            return Err(jbig_err("Tiles not supported in JBIG"));
        }
        if dir.rows_per_strip < dir.length {
            return Err(jbig_err("Multistrip images not supported"));
        }
        Ok(())
    }

    pub(crate) fn validate_chunk_layout(chunk: &ChunkInfo) -> TiffResult<(c_ulong, c_ulong, usize)> {
        if chunk.width == 0 || chunk.rows == 0 {
            return Err(jbig_err("JBIG width and rows must be non-zero"));
        }
        if chunk.bits_per_sample != 1 || chunk.samples_per_pixel != 1 {
            return Err(jbig_err(format!(
                "JBIG supports only 1-bit single-sample chunks (got BitsPerSample={}, SamplesPerPixel={})",
                chunk.bits_per_sample, chunk.samples_per_pixel
            )));
        }
        if !matches!(
            chunk.planar_config,
            PLANARCONFIG_CONTIG | PLANARCONFIG_SEPARATE
        ) {
            return Err(jbig_err(format!(
                "Unsupported JBIG PlanarConfig {}",
                chunk.planar_config
            )));
        }
        if !matches!(chunk.fill_order, FILLORDER_MSB2LSB | FILLORDER_LSB2MSB) {
            return Err(jbig_err(format!(
                "Unsupported JBIG FillOrder {}",
                chunk.fill_order
            )));
        }
        let x = c_ulong::from(chunk.width);
        let y = c_ulong::from(chunk.rows);
        let row_bytes = (chunk.width as usize).div_ceil(8);
        let expected_bytes = row_bytes
            .checked_mul(chunk.rows as usize)
            .ok_or_else(|| jbig_err("JBIG decoded byte size overflow"))?;
        Ok((x, y, expected_bytes))
    }

    fn validate_bih_header(bih: &[u8], chunk: &ChunkInfo) -> TiffResult<()> {
        let dl = bih[0];
        let d = bih[1];
        let planes = bih[2];
        let xd = u32::from_be_bytes([bih[4], bih[5], bih[6], bih[7]]);
        let yd = u32::from_be_bytes([bih[8], bih[9], bih[10], bih[11]]);
        let l0 = u32::from_be_bytes([bih[12], bih[13], bih[14], bih[15]]);

        if planes != 1 || dl > d || d > JBIG_MAX_LAYERS || l0 == 0 {
            return Err(jbig_err(format!(
                "Invalid JBIG BIH header: dl={dl}, d={d}, planes={planes}, l0={l0}"
            )));
        }
        if xd != chunk.width || yd == 0 || yd > chunk.rows {
            return Err(jbig_err(format!(
                "JBIG BIH dimension mismatch: stream is {xd}x{yd}, expected {}x{}",
                chunk.width, chunk.rows
            )));
        }
        Ok(())
    }

    pub(crate) fn encode_jbig_impl(
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        let (x, y, expected_bytes) = validate_chunk_layout(chunk)?;
        if input.len() < expected_bytes {
            return Err(jbig_err(format!(
                "JBIG input buffer too small: need {expected_bytes} bytes, got {}",
                input.len()
            )));
        }

        // Copy into an owned mutable buffer tracked by `AllocTracker` because `jbg_enc_init`
        // accepts non-const `unsigned char **p`.
        let mut src_buf = tracker.alloc_bytes(expected_bytes as isize, JBIG_MODULE)?;
        src_buf.copy_from_slice(&input[..expected_bytes]);
        let mut plane_ptr: *mut u8 = src_buf.as_mut_ptr();

        let out_start = out.len();
        let (cb_err, reserved_bytes) = {
            let mut ctx = JbgEncOutCtx {
                out,
                tracker,
                reserved_bytes: 0,
                err: None,
            };
            let mut enc = JbgEncGuard::new_uninit();
            // SAFETY: `enc.state`, `plane_ptr` (`expected_bytes` valid bytes matching `x*y`), and
            // `ctx` remain valid and pinned until `enc` is dropped before `ctx`/`plane_ptr` leave scope.
            unsafe {
                jbg_enc_init(
                    &mut *enc.state,
                    x,
                    y,
                    1,
                    &mut plane_ptr,
                    jbig_data_out_cb,
                    (&mut ctx as *mut JbgEncOutCtx<'_>).cast::<c_void>(),
                );
                enc.initialized = true;
                jbg_enc_out(&mut *enc.state);
            }
            drop(enc);
            (ctx.err, ctx.reserved_bytes)
        };
        tracker.free_vec_bytes(src_buf);

        if let Some(err) = cb_err {
            tracker.record_free(reserved_bytes);
            out.truncate(out_start);
            return Err(err);
        }

        if chunk.fill_order == FILLORDER_MSB2LSB {
            // `tif_jbig.c` stores MSB2LSB TIFF chunks bit-reversed on disk (`TIFFReverseBits`).
            reverse_bits(&mut out[out_start..]);
        }
        Ok(())
    }

    pub(crate) fn decode_jbig_impl(
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        cfg: &JbigConfig,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        let (x, y, expected_bytes) = validate_chunk_layout(chunk)?;
        if chunk.expected_decoded_bytes > 0 && chunk.expected_decoded_bytes != expected_bytes {
            return Err(jbig_err(format!(
                "JBIG expected_decoded_bytes mismatch: got {}, expected {expected_bytes}",
                chunk.expected_decoded_bytes
            )));
        }
        check_out_capacity(
            COMPRESSION_JBIG,
            "ISO JBIG",
            out.len(),
            expected_bytes,
        )?;

        let guard = effective_bomb_guard(cfg, tracker);
        guard.check_output(input.len(), expected_bytes as u64)?;
        tracker.check_limit(expected_bytes, JBIG_MODULE)?;

        if input.len() < JBIG_BIH_LEN {
            return Err(jbig_err(format!(
                "Truncated JBIG BIH header: need at least {JBIG_BIH_LEN} bytes, got {}",
                input.len()
            )));
        }

        let mut work = tracker.alloc_bytes(input.len() as isize, JBIG_MODULE)?;
        work.copy_from_slice(input);
        if chunk.fill_order == FILLORDER_MSB2LSB {
            reverse_bits(&mut work);
        }

        // Update BIH height in-place for T.85 `JBG_VLENGTH` + `NEWLEN` streams (`tif_jbig.c` parity)
        // before running BIH bounds validation.
        // SAFETY: `work` holds at least `JBIG_BIH_LEN` valid mutable bytes.
        unsafe {
            let _ = jbg_newlen(work.as_mut_ptr(), work.len());
        }

        if let Err(err) = validate_bih_header(&work[..JBIG_BIH_LEN], chunk) {
            tracker.free_vec_bytes(work);
            return Err(err);
        }

        let mut dec = JbgDecGuard::init();
        // SAFETY: `dec.state` was initialized by `jbg_dec_init`.
        unsafe {
            jbg_dec_maxsize(&mut *dec.state, x, y);
        }

        let mut cnt: usize = 0;
        // SAFETY: `dec.state` is initialized and `work` is writable for `work.len()` bytes.
        let rc = unsafe { jbg_dec_in(&mut *dec.state, work.as_mut_ptr(), work.len(), &mut cnt) };
        tracker.free_vec_bytes(work);

        if rc != JBG_EOK {
            return Err(jbig_err(format!(
                "JBIG decode failed (rc={rc}): {}",
                jbg_err_str(rc)
            )));
        }

        // SAFETY: `dec.state` completed `JBG_EOK` decoding, so getters query finalized image state.
        let (actual_w, actual_h, actual_size, img_ptr) = unsafe {
            (
                jbg_dec_getwidth(&*dec.state),
                jbg_dec_getheight(&*dec.state),
                jbg_dec_getsize(&*dec.state) as usize,
                jbg_dec_getimage(&*dec.state, 0),
            )
        };
        if actual_w != x || actual_h > y || actual_size > expected_bytes || img_ptr.is_null() {
            return Err(jbig_err(format!(
                "JBIG decoded image size mismatch: got {actual_w}x{actual_h} ({actual_size} bytes), expected at most {x}x{y} ({expected_bytes} bytes)"
            )));
        }

        // SAFETY: `img_ptr` is non-null and holds `actual_size <= expected_bytes` decoded bytes
        // inside `dec.state` until `dec` is dropped.
        let decoded = unsafe { std::slice::from_raw_parts(img_ptr, actual_size) };
        out[..actual_size].copy_from_slice(decoded);
        if actual_size < expected_bytes {
            // `tif_jbig.c` parity: zero-fill remainder for valid shorter `JBG_EOK` images.
            out[actual_size..expected_bytes].fill(0);
        }
        Ok(expected_bytes)
    }
}

#[cfg(not(feature = "jbig"))]
mod imp {
    use tiff_core::alloc::AllocTracker;
    use tiff_core::error::{TiffError, TiffResult};
    use tiff_io::codec_hooks::CodecDirSnapshot;

    use super::JbigConfig;
    use crate::codec::ChunkInfo;

    #[inline]
    pub(crate) fn jbig_unsupported() -> TiffError {
        TiffError::Unsupported("ISO JBIG compression support is not configured".to_owned())
    }

    pub(crate) fn validate_dir_layout(_dir: &CodecDirSnapshot) -> TiffResult<()> {
        Err(jbig_unsupported())
    }

    pub(crate) fn validate_encode_dir(_dir: &CodecDirSnapshot) -> TiffResult<()> {
        Err(jbig_unsupported())
    }

    pub(crate) fn encode_jbig_impl(
        _input: &[u8],
        _out: &mut Vec<u8>,
        _chunk: &ChunkInfo,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        Err(jbig_unsupported())
    }

    pub(crate) fn decode_jbig_impl(
        _input: &[u8],
        _out: &mut [u8],
        _chunk: &ChunkInfo,
        _cfg: &JbigConfig,
        _tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        Err(jbig_unsupported())
    }
}

/// Encodes a 1-bit bilevel TIFF chunk into a JBIG BIE stream appended to `out`, respecting
/// `chunk.fill_order` (`tif_jbig.c` parity) and accounting allocations in `tracker`.
pub fn encode_jbig(
    input: &[u8],
    out: &mut Vec<u8>,
    chunk: &ChunkInfo,
    tracker: &mut AllocTracker,
) -> TiffResult<()> {
    imp::encode_jbig_impl(input, out, chunk, tracker)
}

/// Decodes a JBIG BIE stream `input` into `out`, enforcing BIH validation, `jbg_dec_maxsize`,
/// [`crate::codec::CompressionBombGuard`], [`AllocTracker`], and `chunk.fill_order`.
pub fn decode_jbig(
    input: &[u8],
    out: &mut [u8],
    chunk: &ChunkInfo,
    cfg: &JbigConfig,
    tracker: &mut AllocTracker,
) -> TiffResult<usize> {
    imp::decode_jbig_impl(input, out, chunk, cfg, tracker)
}

/// [`CompressionCodec`] implementation for `COMPRESSION_JBIG` (`34661`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JbigCodec {
    config: JbigConfig,
}

impl JbigCodec {
    /// Creates a new [`JbigCodec`] with default [`JbigConfig`].
    pub const fn new() -> Self {
        Self {
            config: JbigConfig::new(),
        }
    }

    /// Creates a [`JbigCodec`] with an explicit [`JbigConfig`].
    pub const fn with_config(config: JbigConfig) -> Self {
        Self { config }
    }

    /// Returns a shared reference to the underlying [`JbigConfig`].
    pub const fn config(&self) -> &JbigConfig {
        &self.config
    }
}

impl CompressionCodec for JbigCodec {
    fn scheme(&self) -> u16 {
        COMPRESSION_JBIG
    }

    fn name(&self) -> &str {
        "ISO JBIG"
    }

    fn can_encode(&self) -> bool {
        cfg!(feature = "jbig")
    }

    fn can_decode(&self) -> bool {
        cfg!(feature = "jbig")
    }

    fn handles_fill_order(&self) -> bool {
        cfg!(feature = "jbig")
    }

    fn set_max_ratio(&mut self, max_ratio: u64) {
        self.config.max_ratio = max_ratio;
    }

    fn codec_fields(&self) -> &'static [FieldDescriptor] {
        codec_fields_for_scheme(COMPRESSION_JBIG)
    }

    fn setup_decode(
        &mut self,
        dir: &CodecDirSnapshot,
        _io: &mut dyn CodecIoContext,
    ) -> TiffResult<()> {
        imp::validate_dir_layout(dir)
    }

    fn setup_encode(&mut self, dir: &CodecDirSnapshot) -> TiffResult<()> {
        imp::validate_encode_dir(dir)
    }

    fn pre_decode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        imp::validate_dir_layout(dir)
    }

    fn pre_encode(&mut self, _sample: u16, dir: &CodecDirSnapshot) -> TiffResult<()> {
        imp::validate_dir_layout(dir)
    }

    fn decode_chunk(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<usize> {
        decode_jbig(input, out, chunk, &self.config, tracker)
    }

    fn encode_chunk(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        chunk: &ChunkInfo,
        tracker: &mut AllocTracker,
    ) -> TiffResult<()> {
        encode_jbig(input, out, chunk, tracker)
    }

    fn clone_codec(&self) -> Box<dyn CompressionCodec> {
        Box::new(self.clone())
    }
}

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

//! LibTIFF C ABI `TIFFRGBAImage` state machine and convenience RGBA readers (`tif_getimage.c`).

use std::cell::{RefCell, RefMut};
use std::collections::BTreeMap;
use std::ffi::{c_char, c_int};
use std::mem::{align_of, size_of, ManuallyDrop, MaybeUninit};
use std::ptr::{addr_of_mut, null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tiff_codecs::TiffPipeline;
use tiff_core::color::YCbCrToRgb;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags;
use tiff_rgba::{
    put_contig_default, put_separate_default, rgba_image_ok, CustomPutHook, OrientFlip,
    Orientation, PutContext, PutHookSource, PutRect, RgbaImage, RgbaImageMeta, RgbaLuts,
    SeparatePlanes,
};

use crate::handle::{
    emit_diagnostic_for_handle, ffi_guard_int, ffi_guard_val, ffi_guard_void, CTiffCieLabToRgb,
    CTiffRgbaImage, CTiffRgbaPutUnion, CTiffYCbCrToRgb, TiffHandle,
};

#[cfg(test)]
#[path = "rgba_ffi_tests.rs"]
mod rgba_ffi_tests;

const EMSG_BUF_SIZE: usize = 1024;
const _: () = assert!(size_of::<c_int>() == size_of::<i32>());

struct RawBox<T: ?Sized>(*mut T);

// SAFETY: `RawBox<T>` uniquely owns its heap allocation and is only transferred across threads
// under `STATE_REGISTRY` synchronization.
unsafe impl<T: ?Sized> Send for RawBox<T> {}

impl<T: ?Sized> RawBox<T> {
    fn from_box(val: Box<T>) -> Self {
        Self(Box::into_raw(val))
    }

    fn as_ptr(&self) -> *mut T {
        self.0
    }
}

impl<T: ?Sized> Drop for RawBox<T> {
    fn drop(&mut self) {
        // SAFETY: Pointer always originates from `Box::into_raw` and is dropped once here.
        unsafe { drop(Box::from_raw(self.0)) };
    }
}

struct RowTableU32 {
    ptrs: RawBox<[*mut u32]>,
    _data: RawBox<[u32]>,
}

impl RowTableU32 {
    fn from_flat(flat: &[u32]) -> Option<Self> {
        if flat.is_empty() || !flat.len().is_multiple_of(256) {
            return None;
        }
        let nsamples = flat.len() / 256;
        let data = RawBox::from_box(flat.to_vec().into_boxed_slice());
        let base_ptr = data.as_ptr() as *mut u32;
        let mut ptrs_vec = Vec::with_capacity(256);
        for i in 0..256 {
            // SAFETY: `i * nsamples < flat.len()`, strictly inside `data`'s heap allocation.
            ptrs_vec.push(unsafe { base_ptr.add(i * nsamples) });
        }
        let ptrs = RawBox::from_box(ptrs_vec.into_boxed_slice());
        Some(Self { ptrs, _data: data })
    }

    fn as_mut_ptr(&self) -> *mut *mut u32 {
        self.ptrs.as_ptr() as *mut *mut u32
    }
}

#[repr(C)]
struct YCbCrCBuffer {
    header: CTiffYCbCrToRgb,
    clamp: [u8; 1024],
    cr_r: [c_int; 256],
    cb_b: [c_int; 256],
    cr_g: [i32; 256],
    cb_g: [i32; 256],
    y: [i32; 256],
}

fn alloc_ycbcr_c_buffer(src: &YCbCrToRgb) -> RawBox<YCbCrCBuffer> {
    let raw = Box::into_raw(Box::new(YCbCrCBuffer {
        header: CTiffYCbCrToRgb {
            clamptab: null_mut(),
            cr_r_tab: null_mut(),
            cb_b_tab: null_mut(),
            cr_g_tab: null_mut(),
            cb_g_tab: null_mut(),
            y_tab: null_mut(),
        },
        clamp: *src.clamp_buffer(),
        cr_r: *src.cr_r_tab(),
        cb_b: *src.cb_b_tab(),
        cr_g: *src.cr_g_tab(),
        cb_g: *src.cb_g_tab(),
        y: *src.y_tab(),
    }));
    // SAFETY: `raw` is uniquely owned; field pointers target trailing arrays within the same
    // heap block whose address remains stable for the lifetime of `RawBox<YCbCrCBuffer>`.
    unsafe {
        let clamp_ptr = addr_of_mut!((*raw).clamp)
            .cast::<u8>()
            .add(YCbCrToRgb::CLAMP_OFFSET);
        let cr_r_ptr = addr_of_mut!((*raw).cr_r).cast::<c_int>();
        let cb_b_ptr = addr_of_mut!((*raw).cb_b).cast::<c_int>();
        let cr_g_ptr = addr_of_mut!((*raw).cr_g).cast::<i32>();
        let cb_g_ptr = addr_of_mut!((*raw).cb_g).cast::<i32>();
        let y_ptr = addr_of_mut!((*raw).y).cast::<i32>();
        addr_of_mut!((*raw).header).write(CTiffYCbCrToRgb {
            clamptab: clamp_ptr,
            cr_r_tab: cr_r_ptr,
            cb_b_tab: cb_b_ptr,
            cr_g_tab: cr_g_ptr,
            cb_g_tab: cb_g_ptr,
            y_tab: y_ptr,
        });
    }
    RawBox(raw)
}

fn clone_cielab_heap(src: &CTiffCieLabToRgb) -> RawBox<CTiffCieLabToRgb> {
    let mut uninit = Box::new(MaybeUninit::<CTiffCieLabToRgb>::uninit());
    // SAFETY: `src` is a valid `CTiffCieLabToRgb` and `uninit` owns writable heap storage
    // for one `CTiffCieLabToRgb`, avoiding an 18 KB stack temporary.
    unsafe {
        std::ptr::copy_nonoverlapping(src as *const CTiffCieLabToRgb, uninit.as_mut_ptr(), 1);
        RawBox(Box::into_raw(uninit) as *mut CTiffCieLabToRgb)
    }
}

fn alloc_cmap_channel(c8: Option<&Vec<u8>>) -> (Option<RawBox<[u16]>>, *mut u16) {
    match c8 {
        Some(v8) => {
            let slice = v8
                .iter()
                .map(|&v| u16::from(v))
                .collect::<Vec<u16>>()
                .into_boxed_slice();
            let b = RawBox::from_box(slice);
            let p = b.as_ptr() as *mut u16;
            (Some(b), p)
        }
        None => (None, null_mut()),
    }
}

fn alloc_u8_lut(src: Option<&[u8]>) -> (Option<RawBox<[u8]>>, *mut u8) {
    match src {
        Some(slice) => {
            let b = RawBox::from_box(slice.to_vec().into_boxed_slice());
            let p = b.as_ptr() as *mut u8;
            (Some(b), p)
        }
        None => (None, null_mut()),
    }
}

struct RgbaCBacking {
    _redcmap: Option<RawBox<[u16]>>,
    _greencmap: Option<RawBox<[u16]>>,
    _bluecmap: Option<RawBox<[u16]>>,
    _map: Option<RawBox<[u8]>>,
    _bwmap: Option<RowTableU32>,
    _palmap: Option<RowTableU32>,
    _ycbcr: Option<RawBox<YCbCrCBuffer>>,
    _cielab: Option<RawBox<CTiffCieLabToRgb>>,
    _ua_to_aa: Option<RawBox<[u8]>>,
    _bitdepth16_to_8: Option<RawBox<[u8]>>,
}

struct BackingPointers {
    redcmap: *mut u16,
    greencmap: *mut u16,
    bluecmap: *mut u16,
    map: *mut u8,
    bwmap: *mut *mut u32,
    palmap: *mut *mut u32,
    ycbcr: *mut CTiffYCbCrToRgb,
    cielab: *mut CTiffCieLabToRgb,
    ua_to_aa: *mut u8,
    bitdepth16_to_8: *mut u8,
}

struct RgbaCState {
    rust_img: RgbaImage,
    tif_ptr_slot: Arc<AtomicUsize>,
    _backing: RgbaCBacking,
}

#[derive(Default)]
struct StateRegistry {
    entries: BTreeMap<usize, Box<RgbaCState>>,
    end_requested: BTreeMap<usize, bool>,
}

static STATE_REGISTRY: Mutex<StateRegistry> = Mutex::new(StateRegistry {
    entries: BTreeMap::new(),
    end_requested: BTreeMap::new(),
});

fn lock_registry() -> MutexGuard<'static, StateRegistry> {
    STATE_REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

fn registry_take_for_get(key: usize) -> Option<Box<RgbaCState>> {
    let mut guard = lock_registry();
    let state = guard.entries.remove(&key)?;
    guard.end_requested.insert(key, false);
    Some(state)
}

struct StateRestorer {
    key: usize,
    state: ManuallyDrop<Box<RgbaCState>>,
}

impl StateRestorer {
    fn new(key: usize, state: Box<RgbaCState>) -> Self {
        Self {
            key,
            state: ManuallyDrop::new(state),
        }
    }

    fn state_ref(&self) -> &RgbaCState {
        &self.state
    }

    fn state_mut(&mut self) -> &mut RgbaCState {
        &mut self.state
    }
}

impl Drop for StateRestorer {
    fn drop(&mut self) {
        // SAFETY: `self.state` is initialized in `new` and taken exactly once here in `drop`.
        let state = unsafe { ManuallyDrop::take(&mut self.state) };
        {
            let mut guard = lock_registry();
            if !guard.end_requested.remove(&self.key).unwrap_or(false) {
                guard.entries.insert(self.key, state);
                return;
            }
        }
        finalize_rgba_state(state);
        // SAFETY: Deferred `TIFFRGBAImageEnd` inside `put` clears `img`'s dangling table pointers
        // once `rust_img.end(pipe)` completes.
        unsafe { clear_c_img_buffers(self.key as *mut CTiffRgbaImage) };
    }
}

fn finalize_rgba_state(state: Box<RgbaCState>) {
    let tif_raw = state.tif_ptr_slot.load(Ordering::Acquire) as *mut TiffHandle;
    if !tif_raw.is_null() {
        // SAFETY: `tif_ptr_slot` is non-zero only while `TiffHandle` is alive and not yet dropped.
        let handle = unsafe { &*tif_raw };
        if let Ok(mut pipe_guard) = handle.pipe.try_borrow_mut() {
            if let Some(ref mut pipe) = *pipe_guard {
                state.rust_img.end(pipe);
            }
        }
    }
}

struct ActivePutFrame {
    img_ptr: usize,
    meta: RgbaImageMeta,
    luts_ptr: *const RgbaLuts,
    src_offset_bytes: usize,
    src_bit_offset: u8,
    src_mcu_offset: [u8; 2],
    source_row: u32,
    raster_row: u32,
    effective_photometric: u16,
    effective_bps: u16,
    effective_spp: u16,
    flip: OrientFlip,
    raster_ptr: *mut u32,
    raster_len: usize,
    contig_ptr: *const u8,
    contig_len: usize,
    planes_ptr: [*const u8; 4],
    planes_len: [usize; 4],
    chained_err: Option<TiffError>,
}

impl ActivePutFrame {
    fn put_context<'a>(&'a self, luts: &'a RgbaLuts) -> PutContext<'a> {
        PutContext {
            meta: &self.meta,
            luts,
            src_offset_bytes: self.src_offset_bytes,
            src_bit_offset: self.src_bit_offset,
            src_mcu_offset: self.src_mcu_offset,
            source_row: self.source_row,
            raster_row: self.raster_row,
            effective_photometric: self.effective_photometric,
            effective_bps: self.effective_bps,
            effective_spp: self.effective_spp,
            flip: self.flip,
        }
    }
}

thread_local! {
    static ACTIVE_PUT_STACK: RefCell<Vec<ActivePutFrame>> = const { RefCell::new(Vec::new()) };
}

struct PutFrameGuard {
    expected_len: usize,
}

impl PutFrameGuard {
    fn push(frame: ActivePutFrame) -> Self {
        let expected_len = ACTIVE_PUT_STACK.with(|stack| {
            let mut s = stack.borrow_mut();
            s.push(frame);
            s.len()
        });
        Self { expected_len }
    }

    fn take_err(&self) -> Option<TiffError> {
        ACTIVE_PUT_STACK.with(|stack| {
            let mut s = stack.borrow_mut();
            s.get_mut(self.expected_len.saturating_sub(1))
                .and_then(|f| f.chained_err.take())
        })
    }
}

impl Drop for PutFrameGuard {
    fn drop(&mut self) {
        ACTIVE_PUT_STACK.with(|stack| {
            let mut s = stack.borrow_mut();
            debug_assert_eq!(s.len(), self.expected_len);
            let _ = s.pop();
        });
    }
}

unsafe fn write_emsg(emsg: *mut c_char, msg: &str) {
    if emsg.is_null() {
        return;
    }
    let clean: String = msg.chars().filter(|&c| c != '\0').collect();
    let max_len = EMSG_BUF_SIZE - 1;
    let copy_len = if clean.len() <= max_len {
        clean.len()
    } else {
        let mut cut = max_len;
        while cut > 0 && !clean.is_char_boundary(cut) {
            cut -= 1;
        }
        cut
    };
    // SAFETY: Caller supplies a writable `char[1024]` buffer (`emsg`); `copy_len + 1 <= 1024`
    // and both pointers are non-null, valid for `copy_len` `u8` elements.
    unsafe {
        std::ptr::copy_nonoverlapping(clean.as_ptr(), emsg as *mut u8, copy_len);
        *emsg.add(copy_len) = 0;
    }
}

fn err_to_emsg(err: &TiffError) -> String {
    match err {
        TiffError::Unsupported(msg) => msg.clone(),
        other => other.to_diagnostic().format_message(),
    }
}

fn emit_raw_error(tif: *mut TiffHandle, module: &'static str, msg: &str) {
    let diag = Diagnostic::error(module, "%s", vec![DiagArg::Str(msg.to_owned())]);
    // SAFETY: `emit_diagnostic_for_handle` accepts null `tif` and requires non-null `tif` to be valid.
    unsafe { emit_diagnostic_for_handle(tif, &diag) };
}

fn emit_handle_tiff_err(tif: *mut TiffHandle, module: &'static str, err: &TiffError) {
    if tif.is_null() {
        let diag = err.to_diagnostic();
        // SAFETY: Passing `null_mut()` emits through global error handlers.
        unsafe { emit_diagnostic_for_handle(null_mut(), &diag) };
        return;
    }
    // SAFETY: Caller guarantees non-null `tif` points to a valid `TiffHandle`.
    let handle = unsafe { &*tif };
    if let TiffError::Unsupported(msg) = err {
        let diag = Diagnostic::error(module, "%s", vec![DiagArg::Str(msg.clone())]);
        handle.emit_diag(&diag);
    } else {
        handle.emit_error(module, err);
    }
}

enum RgbaDiag {
    Err(*mut TiffHandle, TiffError),
    Raw(*mut TiffHandle, &'static str),
}

enum RgbaOutcome {
    Bool(bool),
    Diag(RgbaDiag),
    Panic,
}

fn dispatch_rgba_diag(module: &'static str, diag: RgbaDiag) {
    match diag {
        RgbaDiag::Err(tif, err) => emit_handle_tiff_err(tif, module, &err),
        RgbaDiag::Raw(tif, msg) => emit_raw_error(tif, module, msg),
    }
}

fn rgba_guard_bool(module: &'static str, f: impl FnOnce() -> RgbaOutcome) -> c_int {
    match ffi_guard_val(RgbaOutcome::Panic, f) {
        RgbaOutcome::Bool(ok) => c_int::from(ok),
        RgbaOutcome::Diag(diag) => {
            dispatch_rgba_diag(module, diag);
            0
        }
        RgbaOutcome::Panic => 0,
    }
}

fn finish_rgba_outcome(tif: *mut TiffHandle, res: TiffResult<bool>) -> RgbaOutcome {
    match res {
        Ok(ok) => RgbaOutcome::Bool(ok),
        Err(e) => RgbaOutcome::Diag(RgbaDiag::Err(tif, e)),
    }
}

unsafe fn borrow_handle_pipe_mut<'a>(
    tif: *mut TiffHandle,
    module: &'static str,
) -> Result<(&'a TiffHandle, RefMut<'a, Option<TiffPipeline>>), TiffError> {
    if tif.is_null() {
        return Err(TiffError::invalid_argument(
            module,
            "Invalid NULL TIFF handle in %s",
        ));
    }
    // SAFETY: Caller guarantees non-null `tif` points to a valid `TiffHandle`.
    let handle = unsafe { &*tif };
    let guard = handle.pipe.try_borrow_mut().map_err(|_| {
        TiffError::invalid_argument(module, "TIFF handle already mutably borrowed in %s")
    })?;
    if guard.is_none() {
        return Err(TiffError::invalid_argument(
            module,
            "TIFF handle is closed in %s",
        ));
    }
    Ok((handle, guard))
}

fn checked_raster_slice<'a>(
    raster: *mut u32,
    w: u32,
    h: u32,
    module: &'static str,
) -> TiffResult<&'a mut [u32]> {
    let pixels_u128 = u128::from(w) * u128::from(h);
    let bytes_u128 = pixels_u128 * (size_of::<u32>() as u128);
    let Ok(bytes) = usize::try_from(bytes_u128) else {
        return Err(TiffError::integer_overflow(module));
    };
    if isize::try_from(bytes).is_err() {
        return Err(TiffError::integer_overflow(module));
    }
    let pixels = pixels_u128 as usize;
    if pixels == 0 {
        return Ok(&mut []);
    }
    if raster.is_null() {
        return Err(TiffError::invalid_argument(
            module,
            "NULL raster buffer passed to %s",
        ));
    }
    // SAFETY: Caller guarantees non-null `raster` has room for `w * h` `u32` elements and
    // `bytes <= isize::MAX`.
    Ok(unsafe { std::slice::from_raw_parts_mut(raster, pixels) })
}

fn resolve_target_orientation(raw_orient: i32, default_orient: Orientation) -> Orientation {
    u16::try_from(raw_orient)
        .ok()
        .and_then(Orientation::from_u16)
        .unwrap_or(default_orient)
}

unsafe fn clear_c_img_buffers(img: *mut CTiffRgbaImage) {
    if img.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `img` is non-null and writable.
    unsafe {
        (*img).redcmap = null_mut();
        (*img).greencmap = null_mut();
        (*img).bluecmap = null_mut();
        (*img).map = null_mut();
        (*img).bwmap = null_mut();
        (*img).palmap = null_mut();
        (*img).ycbcr = null_mut();
        (*img).cielab = null_mut();
        (*img).ua_to_aa = null_mut();
        (*img).bitdepth16_to_8 = null_mut();
    }
}

fn cleanup_existing_img_state(key: usize) {
    let removed = {
        let mut guard = lock_registry();
        if guard.end_requested.contains_key(&key) {
            guard.end_requested.insert(key, true);
        }
        guard.entries.remove(&key)
    };
    if let Some(state) = removed {
        finalize_rgba_state(state);
        // SAFETY: Deferred `TIFFRGBAImageEnd` inside `put` clears `img`'s dangling table pointers
        // once `rust_img.end(pipe)` completes.
        unsafe { clear_c_img_buffers(key as *mut CTiffRgbaImage) };
    }
}

fn build_c_backing(rust_img: &RgbaImage) -> (RgbaCBacking, BackingPointers) {
    let luts = rust_img.luts();
    let (red_box, redcmap) = alloc_cmap_channel(luts.red_cmap.as_ref());
    let (green_box, greencmap) = alloc_cmap_channel(luts.green_cmap.as_ref());
    let (blue_box, bluecmap) = alloc_cmap_channel(luts.blue_cmap.as_ref());
    let (map_box, map) = alloc_u8_lut(luts.map.as_deref());
    let (ua_box, ua_to_aa) = alloc_u8_lut(luts.ua_to_aa.as_deref());
    let (b16_box, bitdepth16_to_8) = alloc_u8_lut(luts.bitdepth_16_to_8.as_deref());

    let (bw_tbl, bwmap) = match luts.bw_map.as_deref().and_then(RowTableU32::from_flat) {
        Some(tbl) => {
            let p = tbl.as_mut_ptr();
            (Some(tbl), p)
        }
        None => (None, null_mut()),
    };

    let (pal_tbl, palmap) = match luts.pal_map.as_deref().and_then(RowTableU32::from_flat) {
        Some(tbl) => {
            let p = tbl.as_mut_ptr();
            (Some(tbl), p)
        }
        None => (None, null_mut()),
    };

    let (ycbcr_box, ycbcr) = match luts.ycbcr_to_rgb {
        Some(ref conv) => {
            let b = alloc_ycbcr_c_buffer(conv);
            let p = b.as_ptr().cast::<CTiffYCbCrToRgb>();
            (Some(b), p)
        }
        None => (None, null_mut()),
    };

    let (cielab_box, cielab) = match luts.cielab_to_rgb {
        Some(ref conv) => {
            let b = clone_cielab_heap(conv);
            let p = b.as_ptr();
            (Some(b), p)
        }
        None => (None, null_mut()),
    };

    let backing = RgbaCBacking {
        _redcmap: red_box,
        _greencmap: green_box,
        _bluecmap: blue_box,
        _map: map_box,
        _bwmap: bw_tbl,
        _palmap: pal_tbl,
        _ycbcr: ycbcr_box,
        _cielab: cielab_box,
        _ua_to_aa: ua_box,
        _bitdepth16_to_8: b16_box,
    };
    let ptrs = BackingPointers {
        redcmap,
        greencmap,
        bluecmap,
        map,
        bwmap,
        palmap,
        ycbcr,
        cielab,
        ua_to_aa,
        bitdepth16_to_8,
    };
    (backing, ptrs)
}

fn expected_contig_bytes(ctx: &PutContext<'_>, w: u32, h: u32, fromskew: i32) -> Option<usize> {
    if w == 0 || h == 0 {
        return Some(0);
    }
    let stride_i64 = i64::from(w) + i64::from(fromskew);
    if stride_i64 < 0 {
        return None;
    }
    let w128 = u128::from(w);
    let h128 = u128::from(h);
    let stride = stride_i64 as u128;
    let total = if ctx.effective_photometric == tags::PHOTOMETRIC_YCBCR {
        let hs = u128::from(ctx.meta.ycbcr_subsampling[0].max(1));
        let vs = u128::from(ctx.meta.ycbcr_subsampling[1].max(1));
        let x_off = u128::from(ctx.src_mcu_offset[0]);
        let y_off = u128::from(ctx.src_mcu_offset[1]);
        let mcu_bytes = hs * vs + 2;
        let mcus_across = stride.div_ceil(hs);
        let band_bytes = mcus_across * mcu_bytes;
        let max_band = (y_off + h128 - 1) / vs;
        let max_mcu = (x_off + w128 - 1) / hs;
        max_band * band_bytes + (max_mcu + 1) * mcu_bytes
    } else {
        let px_bits = u128::from(ctx.effective_bps) * u128::from(ctx.effective_spp);
        let row_bytes = (stride * px_bits).div_ceil(8);
        let active_bytes = (u128::from(ctx.src_bit_offset) + w128 * px_bits).div_ceil(8);
        (h128 - 1) * row_bytes + active_bytes
    };
    isize::try_from(total).ok().map(|n| n as usize)
}

fn expected_separate_bytes(
    ctx: &PutContext<'_>,
    plane_idx: usize,
    w: u32,
    h: u32,
    fromskew: i32,
) -> Option<usize> {
    if w == 0 || h == 0 {
        return Some(0);
    }
    let stride_i64 = i64::from(w) + i64::from(fromskew);
    if stride_i64 < 0 {
        return None;
    }
    let w128 = u128::from(w);
    let h128 = u128::from(h);
    let stride = stride_i64 as u128;
    let total = if ctx.effective_photometric == tags::PHOTOMETRIC_YCBCR && plane_idx > 0 {
        if plane_idx >= 3 {
            return Some(0);
        }
        let hs = u128::from(ctx.meta.ycbcr_subsampling[0].max(1));
        let vs = u128::from(ctx.meta.ycbcr_subsampling[1].max(1));
        let x_off = u128::from(ctx.src_mcu_offset[0]);
        let y_off = u128::from(ctx.src_mcu_offset[1]);
        let c_stride = stride.div_ceil(hs);
        let max_cy = (y_off + h128 - 1) / vs;
        let max_cx = (x_off + w128 - 1) / hs;
        max_cy * c_stride + (max_cx + 1)
    } else {
        let bps = u128::from(ctx.effective_bps);
        let row_bytes = (stride * bps).div_ceil(8);
        let active_bytes = (u128::from(ctx.src_bit_offset) + w128 * bps).div_ceil(8);
        (h128 - 1) * row_bytes + active_bytes
    };
    isize::try_from(total).ok().map(|n| n as usize)
}

fn checked_raster_span(w: u32, h: u32, toskew: i32) -> Option<(usize, usize, isize)> {
    let row_step = i128::from(w) + i128::from(toskew);
    let last_start = i128::from(h - 1) * row_step;
    let min_off = 0_i128.min(last_start);
    let max_off = i128::from(w).max(last_start + i128::from(w));
    let span_elems = usize::try_from(max_off - min_off).ok()?;
    let bytes = span_elems.checked_mul(size_of::<u32>())?;
    isize::try_from(bytes).ok()?;
    // Since `0 <= -min_off <= span_elems <= isize::MAX / 4`, both casts are exact.
    Some((span_elems, (-min_off) as usize, min_off as isize))
}

#[allow(clippy::too_many_arguments)]
unsafe fn resolve_dst_raster<'a>(
    c_cp: *mut u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    fromskew: i32,
    toskew: i32,
    known_raster: Option<(*mut u32, usize)>,
) -> TiffResult<(&'a mut [u32], PutRect)> {
    const MOD: &str = "TIFFRGBAImagePut";
    if w == 0 || h == 0 {
        return Ok((
            &mut [],
            PutRect {
                x,
                y,
                w,
                h,
                fromskew: i64::from(fromskew),
                toskew: i64::from(toskew),
                base_index: 0,
            },
        ));
    }
    if c_cp.is_null() {
        return Err(TiffError::invalid_argument(
            MOD,
            "NULL destination raster pointer in %s",
        ));
    }

    if let Some((r_ptr, r_len)) = known_raster {
        let r_start = r_ptr as usize;
        let r_end = r_start.saturating_add(r_len.saturating_mul(size_of::<u32>()));
        let c_addr = c_cp as usize;
        if c_addr >= r_start
            && c_addr < r_end
            && (c_addr - r_start).is_multiple_of(align_of::<u32>())
        {
            let base_index = (c_addr - r_start) / size_of::<u32>();
            // SAFETY: `r_ptr` covers `r_len` valid `u32` elements from the active `Get` raster.
            let slice = unsafe { std::slice::from_raw_parts_mut(r_ptr, r_len) };
            return Ok((
                slice,
                PutRect {
                    x,
                    y,
                    w,
                    h,
                    fromskew: i64::from(fromskew),
                    toskew: i64::from(toskew),
                    base_index,
                },
            ));
        }
    }

    let Some((span_elems, base_index, min_isize)) = checked_raster_span(w, h, toskew) else {
        return Err(TiffError::integer_overflow(MOD));
    };
    // SAFETY: Caller supplies a destination buffer valid over the entire `(w, h, toskew)` span.
    let slice = unsafe { std::slice::from_raw_parts_mut(c_cp.offset(min_isize), span_elems) };
    Ok((
        slice,
        PutRect {
            x,
            y,
            w,
            h,
            fromskew: i64::from(fromskew),
            toskew: i64::from(toskew),
            base_index,
        },
    ))
}

unsafe fn resolve_src_slice<'a>(
    ptr: *const u8,
    known: Option<(*const u8, usize)>,
    fallback_len: Option<usize>,
) -> &'a [u8] {
    if ptr.is_null() {
        return &[];
    }
    if let Some((k_ptr, k_len)) = known {
        let k_start = k_ptr as usize;
        let k_end = k_start.saturating_add(k_len);
        let p_addr = ptr as usize;
        if !k_ptr.is_null() && p_addr >= k_start && p_addr <= k_end {
            let rem = k_len - (p_addr - k_start);
            if rem == 0 || rem > isize::MAX as usize {
                return &[];
            }
            // SAFETY: `ptr` lies within `[k_ptr, k_ptr + k_len]` and `rem <= isize::MAX`.
            return unsafe { std::slice::from_raw_parts(ptr, rem) };
        }
    }
    let len = fallback_len.unwrap_or(0);
    if len == 0 || len > isize::MAX as usize {
        return &[];
    }
    // SAFETY: Caller guarantees `ptr` has at least `len` readable bytes (`len <= isize::MAX`).
    unsafe { std::slice::from_raw_parts(ptr, len) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn invoke_default_put_contig_from_frame(
    frame: &mut ActivePutFrame,
    cp: *mut u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    fromskew: i32,
    toskew: i32,
    pp: *mut u8,
) {
    // SAFETY: `frame.luts_ptr` remains valid for the duration of the active `Get` call.
    let luts = unsafe { &*frame.luts_ptr };
    let ctx = frame.put_context(luts);
    let res = (|| -> TiffResult<()> {
        // SAFETY: `frame.raster_ptr..frame.raster_ptr + frame.raster_len` is valid for active `Get`.
        let (raster_slice, rect) = unsafe {
            resolve_dst_raster(
                cp,
                x,
                y,
                w,
                h,
                fromskew,
                toskew,
                Some((frame.raster_ptr, frame.raster_len)),
            )?
        };
        let fallback_len = expected_contig_bytes(&ctx, w, h, fromskew);
        // SAFETY: `pp` points into `frame.contig_ptr` or a valid caller-supplied buffer.
        let src_slice = unsafe {
            resolve_src_slice(pp, Some((frame.contig_ptr, frame.contig_len)), fallback_len)
        };
        put_contig_default(&ctx, raster_slice, rect, src_slice)
    })();
    if let Err(e) = res {
        frame.chained_err = Some(e);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn invoke_default_put_separate_from_frame(
    frame: &mut ActivePutFrame,
    cp: *mut u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    fromskew: i32,
    toskew: i32,
    r: *mut u8,
    g: *mut u8,
    b: *mut u8,
    a: *mut u8,
) {
    // SAFETY: `frame.luts_ptr` remains valid for the duration of the active `Get` call.
    let luts = unsafe { &*frame.luts_ptr };
    let ctx = frame.put_context(luts);
    let res = (|| -> TiffResult<()> {
        // SAFETY: `frame.raster_ptr..frame.raster_ptr + frame.raster_len` is valid for active `Get`.
        let (raster_slice, rect) = unsafe {
            resolve_dst_raster(
                cp,
                x,
                y,
                w,
                h,
                fromskew,
                toskew,
                Some((frame.raster_ptr, frame.raster_len)),
            )?
        };
        // SAFETY: `r/g/b/a` point into `frame.planes_ptr` or valid caller-supplied plane buffers.
        let planes = unsafe {
            SeparatePlanes {
                p0: resolve_src_slice(
                    r,
                    Some((frame.planes_ptr[0], frame.planes_len[0])),
                    expected_separate_bytes(&ctx, 0, w, h, fromskew),
                ),
                p1: resolve_src_slice(
                    g,
                    Some((frame.planes_ptr[1], frame.planes_len[1])),
                    expected_separate_bytes(&ctx, 1, w, h, fromskew),
                ),
                p2: resolve_src_slice(
                    b,
                    Some((frame.planes_ptr[2], frame.planes_len[2])),
                    expected_separate_bytes(&ctx, 2, w, h, fromskew),
                ),
                p3: resolve_src_slice(
                    a,
                    Some((frame.planes_ptr[3], frame.planes_len[3])),
                    expected_separate_bytes(&ctx, 3, w, h, fromskew),
                ),
            }
        };
        put_separate_default(&ctx, raster_slice, rect, planes)
    })();
    if let Err(e) = res {
        frame.chained_err = Some(e);
    }
}

fn with_fallback_put_ctx<F>(img_key: usize, y: u32, f: F) -> Option<(*mut TiffHandle, TiffError)>
where
    F: FnOnce(&PutContext<'_>) -> TiffResult<()>,
{
    let state_box = registry_take_for_get(img_key)?;
    let restorer = StateRestorer::new(img_key, state_box);
    let state = restorer.state_ref();
    let tif_ptr = state.tif_ptr_slot.load(Ordering::Acquire) as *mut TiffHandle;
    let meta = *state.rust_img.meta();
    let ctx = PutContext {
        meta: &meta,
        luts: state.rust_img.luts(),
        src_offset_bytes: 0,
        src_bit_offset: 0,
        src_mcu_offset: [0, 0],
        source_row: y,
        raster_row: y,
        effective_photometric: state.rust_img.effective_photometric(),
        effective_bps: meta.bitspersample,
        effective_spp: meta.samplesperpixel,
        flip: OrientFlip::default(),
    };
    f(&ctx).err().map(|e| (tif_ptr, e))
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C-unwind" fn c_default_put_contig(
    img: *mut CTiffRgbaImage,
    cp: *mut u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    fromskew: i32,
    toskew: i32,
    pp: *mut u8,
) {
    let pending_err = ffi_guard_val(None, || {
        if img.is_null() {
            return None;
        }
        let img_key = img as usize;
        let handled = ACTIVE_PUT_STACK.with(|stack| {
            let mut s = stack.borrow_mut();
            if let Some(frame) = s.iter_mut().rev().find(|f| f.img_ptr == img_key) {
                // SAFETY: Frame pointers stay valid across the active `CustomPutHook` call.
                unsafe {
                    invoke_default_put_contig_from_frame(frame, cp, x, y, w, h, fromskew, toskew, pp)
                };
                true
            } else {
                false
            }
        });
        if handled {
            return None;
        }
        with_fallback_put_ctx(img_key, y, |ctx| {
            // SAFETY: Direct C caller outside `CustomPutHook` provides valid `cp` and `pp` spans.
            let (raster_slice, rect) =
                unsafe { resolve_dst_raster(cp, x, y, w, h, fromskew, toskew, None)? };
            let fallback_len = expected_contig_bytes(ctx, w, h, fromskew);
            // SAFETY: Direct C caller provides `pp` covering `fallback_len` bytes.
            let src_slice = unsafe { resolve_src_slice(pp, None, fallback_len) };
            put_contig_default(ctx, raster_slice, rect, src_slice)
        })
    });
    if let Some((tif_ptr, err)) = pending_err {
        emit_handle_tiff_err(tif_ptr, "c_default_put_contig", &err);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C-unwind" fn c_default_put_separate(
    img: *mut CTiffRgbaImage,
    cp: *mut u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    fromskew: i32,
    toskew: i32,
    r: *mut u8,
    g: *mut u8,
    b: *mut u8,
    a: *mut u8,
) {
    let pending_err = ffi_guard_val(None, || {
        if img.is_null() {
            return None;
        }
        let img_key = img as usize;
        let handled = ACTIVE_PUT_STACK.with(|stack| {
            let mut s = stack.borrow_mut();
            if let Some(frame) = s.iter_mut().rev().find(|f| f.img_ptr == img_key) {
                // SAFETY: Frame pointers stay valid across the active `CustomPutHook` call.
                unsafe {
                    invoke_default_put_separate_from_frame(
                        frame, cp, x, y, w, h, fromskew, toskew, r, g, b, a,
                    )
                };
                true
            } else {
                false
            }
        });
        if handled {
            return None;
        }
        with_fallback_put_ctx(img_key, y, |ctx| {
            // SAFETY: Direct C caller provides valid `cp` and `r/g/b/a` buffers.
            let (raster_slice, rect) =
                unsafe { resolve_dst_raster(cp, x, y, w, h, fromskew, toskew, None)? };
            // SAFETY: Direct C caller provides `r/g/b/a` covering expected plane sizes.
            let planes = unsafe {
                SeparatePlanes {
                    p0: resolve_src_slice(r, None, expected_separate_bytes(ctx, 0, w, h, fromskew)),
                    p1: resolve_src_slice(g, None, expected_separate_bytes(ctx, 1, w, h, fromskew)),
                    p2: resolve_src_slice(b, None, expected_separate_bytes(ctx, 2, w, h, fromskew)),
                    p3: resolve_src_slice(a, None, expected_separate_bytes(ctx, 3, w, h, fromskew)),
                }
            };
            put_separate_default(ctx, raster_slice, rect, planes)
        })
    });
    if let Some((tif_ptr, err)) = pending_err {
        emit_handle_tiff_err(tif_ptr, "c_default_put_separate", &err);
    }
}

type ContigFn = unsafe extern "C-unwind" fn(
    *mut CTiffRgbaImage,
    *mut u32,
    u32,
    u32,
    u32,
    u32,
    i32,
    i32,
    *mut u8,
);
type SeparateFn = unsafe extern "C-unwind" fn(
    *mut CTiffRgbaImage,
    *mut u32,
    u32,
    u32,
    u32,
    u32,
    i32,
    i32,
    *mut u8,
    *mut u8,
    *mut u8,
    *mut u8,
);

enum CustomPutFn {
    Contig(ContigFn),
    Separate(SeparateFn),
}

fn slice_ptr_or_null(s: &[u8]) -> *const u8 {
    if s.is_empty() {
        null()
    } else {
        s.as_ptr()
    }
}

fn dispatch_c_put_hook(
    img_ptr: *mut CTiffRgbaImage,
    put_fn: &CustomPutFn,
    ctx: &PutContext<'_>,
    raster: &mut [u32],
    rect: PutRect,
    src: PutHookSource<'_>,
) -> TiffResult<()> {
    let raster_len = raster.len();
    if rect.base_index >= raster_len {
        return Err(TiffError::invalid_argument(
            "TIFFRGBAImageGet",
            "Raster base index out of bounds in %s",
        ));
    }
    let (Ok(fromskew_i32), Ok(toskew_i32)) =
        (i32::try_from(rect.fromskew), i32::try_from(rect.toskew))
    else {
        return Err(TiffError::integer_overflow("TIFFRGBAImageGet"));
    };

    let raster_ptr = raster.as_mut_ptr();
    // SAFETY: `rect.base_index < raster_len`, strictly inside `raster`.
    let cp_out = unsafe { raster_ptr.add(rect.base_index) };

    match (put_fn, src) {
        (CustomPutFn::Contig(f), PutHookSource::Contig(cp)) => {
            let contig_len = cp.len();
            let contig_ptr = slice_ptr_or_null(cp);
            let frame = ActivePutFrame {
                img_ptr: img_ptr as usize,
                meta: *ctx.meta,
                luts_ptr: ctx.luts as *const RgbaLuts,
                src_offset_bytes: ctx.src_offset_bytes,
                src_bit_offset: ctx.src_bit_offset,
                src_mcu_offset: ctx.src_mcu_offset,
                source_row: ctx.source_row,
                raster_row: ctx.raster_row,
                effective_photometric: ctx.effective_photometric,
                effective_bps: ctx.effective_bps,
                effective_spp: ctx.effective_spp,
                flip: ctx.flip,
                raster_ptr,
                raster_len,
                contig_ptr,
                contig_len,
                planes_ptr: [null(); 4],
                planes_len: [0; 4],
                chained_err: None,
            };
            let guard = PutFrameGuard::push(frame);
            // SAFETY: `img_ptr`, `cp_out`, and `contig_ptr` stay valid across C `put.contig` call.
            unsafe {
                f(
                    img_ptr,
                    cp_out,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    fromskew_i32,
                    toskew_i32,
                    contig_ptr as *mut u8,
                );
            }
            if let Some(e) = guard.take_err() {
                return Err(e);
            }
            Ok(())
        }
        (CustomPutFn::Separate(f), PutHookSource::Separate(planes)) => {
            let p_lens = [
                planes.p0.len(),
                planes.p1.len(),
                planes.p2.len(),
                planes.p3.len(),
            ];
            let p_ptrs = [
                slice_ptr_or_null(planes.p0),
                slice_ptr_or_null(planes.p1),
                slice_ptr_or_null(planes.p2),
                slice_ptr_or_null(planes.p3),
            ];
            let frame = ActivePutFrame {
                img_ptr: img_ptr as usize,
                meta: *ctx.meta,
                luts_ptr: ctx.luts as *const RgbaLuts,
                src_offset_bytes: ctx.src_offset_bytes,
                src_bit_offset: ctx.src_bit_offset,
                src_mcu_offset: ctx.src_mcu_offset,
                source_row: ctx.source_row,
                raster_row: ctx.raster_row,
                effective_photometric: ctx.effective_photometric,
                effective_bps: ctx.effective_bps,
                effective_spp: ctx.effective_spp,
                flip: ctx.flip,
                raster_ptr,
                raster_len,
                contig_ptr: null(),
                contig_len: 0,
                planes_ptr: p_ptrs,
                planes_len: p_lens,
                chained_err: None,
            };
            let guard = PutFrameGuard::push(frame);
            // SAFETY: `img_ptr`, `cp_out`, and non-null plane pointers stay valid across `put.separate`.
            unsafe {
                f(
                    img_ptr,
                    cp_out,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    fromskew_i32,
                    toskew_i32,
                    p_ptrs[0] as *mut u8,
                    p_ptrs[1] as *mut u8,
                    p_ptrs[2] as *mut u8,
                    p_ptrs[3] as *mut u8,
                );
            }
            if let Some(e) = guard.take_err() {
                return Err(e);
            }
            Ok(())
        }
        _ => unreachable!("CustomPutFn matches ChunkReader contig/separate invariant"),
    }
}

unsafe extern "C-unwind" fn c_default_rgba_get(
    img: *mut CTiffRgbaImage,
    raster: *mut u32,
    w: u32,
    h: u32,
) -> c_int {
    rgba_guard_bool("TIFFRGBAImageGet", || {
        if img.is_null() {
            return RgbaOutcome::Bool(false);
        }
        let key = img as usize;
        let Some(state_box) = registry_take_for_get(key) else {
            return RgbaOutcome::Diag(RgbaDiag::Raw(
                null_mut(),
                "TIFFRGBAImage state not initialized",
            ));
        };
        let mut restorer = StateRestorer::new(key, state_box);

        // SAFETY: `img` is non-null and initialized; read caller-mutable fields before running `get`.
        let (stoponerr, req_orient_raw, row_offset, col_offset, put_contig, put_separate) = unsafe {
            let r = &*img;
            (
                r.stoponerr != 0,
                r.req_orientation,
                r.row_offset,
                r.col_offset,
                r.put.contig,
                r.put.separate,
            )
        };

        let tif_raw = restorer.state_ref().tif_ptr_slot.load(Ordering::Acquire) as *mut TiffHandle;
        if tif_raw.is_null() {
            return RgbaOutcome::Diag(RgbaDiag::Raw(
                null_mut(),
                "TIFF handle was closed before TIFFRGBAImageGet",
            ));
        }

        // SAFETY: `tif_raw` is verified non-null via live `tif_ptr_slot`.
        let (_handle, mut pipe_guard) =
            match unsafe { borrow_handle_pipe_mut(tif_raw, "TIFFRGBAImageGet") } {
                Ok(v) => v,
                Err(e) => return RgbaOutcome::Diag(RgbaDiag::Err(tif_raw, e)),
            };
        let pipe = pipe_guard
            .as_mut()
            .expect("borrow_handle_pipe_mut checks pipe.is_some()");

        let rust_img = &mut restorer.state_mut().rust_img;
        rust_img.set_stop_on_error(stoponerr);
        let target_orient =
            Orientation::from_u16(req_orient_raw).unwrap_or(rust_img.meta().orientation);
        rust_img.set_req_orientation(target_orient);
        rust_img.set_row_offset(row_offset);
        rust_img.set_col_offset(col_offset);

        let raster_slice = match checked_raster_slice(raster, w, h, "TIFFRGBAImageGet") {
            Ok(s) => s,
            Err(e) => return RgbaOutcome::Diag(RgbaDiag::Err(tif_raw, e)),
        };

        let custom_put = if rust_img.meta().is_contig {
            match put_contig {
                Some(f) if (f as usize) != (c_default_put_contig as *const () as usize) => {
                    Some(CustomPutFn::Contig(f))
                }
                Some(_) => None,
                None => {
                    return RgbaOutcome::Diag(RgbaDiag::Raw(
                        tif_raw,
                        "No \"put\" routine setup; probably can not handle image format",
                    ));
                }
            }
        } else {
            match put_separate {
                Some(f) if (f as usize) != (c_default_put_separate as *const () as usize) => {
                    Some(CustomPutFn::Separate(f))
                }
                Some(_) => None,
                None => {
                    return RgbaOutcome::Diag(RgbaDiag::Raw(
                        tif_raw,
                        "No \"put\" routine setup; probably can not handle image format",
                    ));
                }
            }
        };

        let res = match custom_put {
            None => rust_img.get(pipe, raster_slice, w, h),
            Some(ref put_fn) => {
                let mut hook = CustomPutHook::new(|ctx, dst_raster, rect, src| {
                    dispatch_c_put_hook(img, put_fn, ctx, dst_raster, rect, src)
                });
                rust_img.get_with_sink(pipe, raster_slice, w, h, &mut hook)
            }
        };

        finish_rgba_outcome(tif_raw, res)
    })
}

/// C ABI `TIFFRGBAImageOK`: validates whether `tif`'s current directory can be decoded to RGBA.
///
/// Returns `1` if supported, or `0` on failure with a NUL-terminated reason copied into up to
/// 1024 bytes of `emsg` (if non-null).
///
/// # Safety
///
/// Non-null `tif` must point to a valid [`TiffHandle`]. Non-null `emsg` must point to at least
/// 1024 writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFRGBAImageOK(tif: *mut TiffHandle, emsg: *mut c_char) -> c_int {
    ffi_guard_int(|| {
        if tif.is_null() {
            // SAFETY: `write_emsg` guards `emsg.is_null()` and writes at most 1024 bytes.
            unsafe { write_emsg(emsg, "Invalid NULL TIFF handle") };
            return 0;
        }
        // SAFETY: Caller guarantees non-null `tif` points to a valid `TiffHandle`.
        let handle = unsafe { &*tif };
        let Ok(pipe_guard) = handle.pipe.try_borrow() else {
            // SAFETY: `write_emsg` guards `emsg.is_null()` and writes at most 1024 bytes.
            unsafe { write_emsg(emsg, "TIFF handle is mutably borrowed") };
            return 0;
        };
        let Some(ref pipe) = *pipe_guard else {
            // SAFETY: `write_emsg` guards `emsg.is_null()` and writes at most 1024 bytes.
            unsafe { write_emsg(emsg, "TIFF handle is closed") };
            return 0;
        };
        match rgba_image_ok(pipe) {
            Ok(()) => 1,
            Err(msg) => {
                // SAFETY: `write_emsg` guards `emsg.is_null()` and writes at most 1024 bytes.
                unsafe { write_emsg(emsg, &msg) };
                0
            }
        }
    })
}

/// C ABI `TIFFRGBAImageBegin`: initializes `img` and backing lookup tables for RGBA decoding.
///
/// Returns `1` on success, or `0` on failure with a NUL-terminated reason in `emsg`.
///
/// # Safety
///
/// Non-null `img` must point to writable storage for [`CTiffRgbaImage`]. Non-null `tif` must point
/// to a valid [`TiffHandle`]. Non-null `emsg` must point to at least 1024 writable bytes.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFRGBAImageBegin(
    img: *mut CTiffRgbaImage,
    tif: *mut TiffHandle,
    stop: c_int,
    emsg: *mut c_char,
) -> c_int {
    ffi_guard_int(|| {
        if img.is_null() {
            // SAFETY: `write_emsg` guards `emsg.is_null()`.
            unsafe { write_emsg(emsg, "Invalid NULL TIFFRGBAImage pointer") };
            return 0;
        }
        let key = img as usize;
        cleanup_existing_img_state(key);

        // SAFETY: Caller guarantees non-null `tif` points to a valid `TiffHandle`.
        let (handle, mut pipe_guard) =
            match unsafe { borrow_handle_pipe_mut(tif, "TIFFRGBAImageBegin") } {
                Ok(v) => v,
                Err(e) => {
                    // SAFETY: `img` and `emsg` pointers checked/guarded cleanly.
                    unsafe {
                        std::ptr::write_bytes(img, 0, 1);
                        write_emsg(emsg, &err_to_emsg(&e));
                    }
                    return 0;
                }
            };
        let pipe = pipe_guard
            .as_mut()
            .expect("borrow_handle_pipe_mut checks pipe.is_some()");

        let rust_img = match RgbaImage::begin(pipe, stop != 0) {
            Ok(v) => v,
            Err(e) => {
                // SAFETY: `img` and `emsg` pointers checked/guarded cleanly.
                unsafe {
                    std::ptr::write_bytes(img, 0, 1);
                    write_emsg(emsg, &err_to_emsg(&e));
                }
                return 0;
            }
        };

        let meta = *rust_img.meta();
        let (backing, ptrs) = build_c_backing(&rust_img);
        let put_union = if meta.is_contig {
            CTiffRgbaPutUnion {
                contig: Some(c_default_put_contig),
            }
        } else {
            CTiffRgbaPutUnion {
                separate: Some(c_default_put_separate),
            }
        };

        let c_img = CTiffRgbaImage {
            tif,
            stoponerr: stop,
            is_contig: c_int::from(meta.is_contig),
            alpha: c_int::from(meta.alpha.as_u16()),
            width: meta.width,
            height: meta.height,
            bitspersample: meta.bitspersample,
            samplesperpixel: meta.samplesperpixel,
            orientation: meta.orientation.as_u16(),
            req_orientation: meta.req_orientation.as_u16(),
            photometric: meta.photometric,
            redcmap: ptrs.redcmap,
            greencmap: ptrs.greencmap,
            bluecmap: ptrs.bluecmap,
            get: Some(c_default_rgba_get),
            put: put_union,
            map: ptrs.map,
            bwmap: ptrs.bwmap,
            palmap: ptrs.palmap,
            ycbcr: ptrs.ycbcr,
            cielab: ptrs.cielab,
            ua_to_aa: ptrs.ua_to_aa,
            bitdepth16_to_8: ptrs.bitdepth16_to_8,
            row_offset: meta.row_offset,
            col_offset: meta.col_offset,
        };

        let state = Box::new(RgbaCState {
            rust_img,
            tif_ptr_slot: Arc::clone(&handle.tif_ptr_slot),
            _backing: backing,
        });

        {
            let mut guard = lock_registry();
            guard.entries.insert(key, state);
        }

        // SAFETY: `img` is non-null and writable; `std::ptr::write` avoids reading uninitialized memory.
        unsafe { std::ptr::write(img, c_img) };
        1
    })
}

/// C ABI `TIFFRGBAImageGet`: decodes RGBA pixels into caller `raster` (`w * h` pixels).
///
/// Honors caller mutations to `stoponerr`, `req_orientation`, `row_offset`, `col_offset`, `get`,
/// and `put`. Returns `1` on success (including non-fatal chunk errors when `stoponerr == 0`), or
/// `0` on fatal error.
///
/// # Safety
///
/// Non-null `img` must point to an initialized [`CTiffRgbaImage`]. When `w > 0 && h > 0`, `raster`
/// must be non-null and point to at least `w * h` writable `u32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFRGBAImageGet(
    img: *mut CTiffRgbaImage,
    raster: *mut u32,
    w: u32,
    h: u32,
) -> c_int {
    enum GetPrep {
        Run(crate::handle::RgbaGetRoutine),
        Diag(RgbaDiag),
        Panic,
    }
    let prep = ffi_guard_val(GetPrep::Panic, || {
        if img.is_null() {
            return GetPrep::Run(None);
        }
        // SAFETY: `img` is checked non-null and points to an initialized `CTiffRgbaImage`.
        let (get_fn, put_any) = unsafe { ((*img).get, (*img).put.any) };
        let live_tif = {
            let guard = lock_registry();
            if let Some(state) = guard.entries.get(&(img as usize)) {
                state.tif_ptr_slot.load(Ordering::Acquire) as *mut TiffHandle
            } else {
                null_mut()
            }
        };

        let Some(get_routine) = get_fn else {
            return GetPrep::Diag(RgbaDiag::Raw(live_tif, "No \"get\" routine setup"));
        };
        if put_any.is_none() {
            return GetPrep::Diag(RgbaDiag::Raw(
                live_tif,
                "No \"put\" routine setup; probably can not handle image format",
            ));
        }
        GetPrep::Run(Some(get_routine))
    });
    match prep {
        GetPrep::Run(None) | GetPrep::Panic => 0,
        GetPrep::Diag(diag) => {
            dispatch_rgba_diag("TIFFRGBAImageGet", diag);
            0
        }
        GetPrep::Run(Some(get_routine)) => {
            if (get_routine as usize) == (c_default_rgba_get as *const () as usize) {
                // SAFETY: Default routine validates `img`, `raster`, and dimensions safely.
                unsafe { c_default_rgba_get(img, raster, w, h) }
            } else {
                // SAFETY: Invokes caller-supplied `get` routine without holding Rust Mutex or `pipe` locks.
                unsafe { get_routine(img, raster, w, h) }
            }
        }
    }
}

/// C ABI `TIFFRGBAImageEnd`: releases `img` backing buffers and restores `TiffPipeline` state if
/// the associated `TiffHandle` is still open. Idempotent and safe on null or closed-handle `img`.
///
/// # Safety
///
/// If non-null, `img` must point to a [`CTiffRgbaImage`].
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFRGBAImageEnd(img: *mut CTiffRgbaImage) {
    ffi_guard_void(|| {
        if img.is_null() {
            return;
        }
        let key = img as usize;
        let removed = {
            let mut guard = lock_registry();
            if guard.end_requested.contains_key(&key) {
                guard.end_requested.insert(key, true);
            }
            guard.entries.remove(&key)
        };
        if let Some(state) = removed {
            finalize_rgba_state(state);
            // SAFETY: `img` is non-null and initialized (`state` existed in `STATE_REGISTRY`).
            unsafe { clear_c_img_buffers(img) };
        }
    });
}

/// C ABI `TIFFReadRGBAImageOriented`: convenience one-shot RGBA reader targeting `orientation`.
///
/// Returns `1` on success or `0` on failure.
///
/// # Safety
///
/// Non-null `tif` must point to a valid [`TiffHandle`]. When `rwidth > 0 && rheight > 0`, `raster`
/// must point to at least `rwidth * rheight` writable `u32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadRGBAImageOriented(
    tif: *mut TiffHandle,
    rwidth: u32,
    rheight: u32,
    raster: *mut u32,
    orientation: c_int,
    stop: c_int,
) -> c_int {
    const MOD: &str = "TIFFReadRGBAImageOriented";
    rgba_guard_bool(MOD, || {
        // SAFETY: Caller guarantees non-null `tif` points to a valid `TiffHandle`.
        let (_handle, mut pipe_guard) = match unsafe { borrow_handle_pipe_mut(tif, MOD) } {
            Ok(v) => v,
            Err(e) => return RgbaOutcome::Diag(RgbaDiag::Err(tif, e)),
        };
        let pipe = pipe_guard
            .as_mut()
            .expect("borrow_handle_pipe_mut checks pipe.is_some()");

        let mut img = match RgbaImage::begin(pipe, stop != 0) {
            Ok(v) => v,
            Err(e) => return RgbaOutcome::Diag(RgbaDiag::Err(tif, e)),
        };
        let raster_slice = match checked_raster_slice(raster, rwidth, rheight, MOD) {
            Ok(s) => s,
            Err(e) => {
                img.end(pipe);
                return RgbaOutcome::Diag(RgbaDiag::Err(tif, e));
            }
        };
        let target_orient = resolve_target_orientation(orientation, img.meta().orientation);
        img.set_req_orientation(target_orient);
        let res = img.get(pipe, raster_slice, rwidth, rheight);
        img.end(pipe);

        finish_rgba_outcome(tif, res)
    })
}

/// C ABI `TIFFReadRGBAImage`: convenience one-shot RGBA reader using `ORIENTATION_BOTLEFT`.
///
/// # Safety
///
/// Non-null `tif` must point to a valid [`TiffHandle`]. When `rwidth > 0 && rheight > 0`, `raster`
/// must point to at least `rwidth * rheight` writable `u32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadRGBAImage(
    tif: *mut TiffHandle,
    rwidth: u32,
    rheight: u32,
    raster: *mut u32,
    stop: c_int,
) -> c_int {
    // SAFETY: Delegates verbatim to `TIFFReadRGBAImageOriented` with `ORIENTATION_BOTLEFT`.
    unsafe {
        TIFFReadRGBAImageOriented(
            tif,
            rwidth,
            rheight,
            raster,
            c_int::from(tags::ORIENTATION_BOTLEFT),
            stop,
        )
    }
}

/// C ABI `TIFFReadRGBAStripExt`: decodes a single strip starting at `row` into `raster`.
///
/// Returns `1` on success or `0` on failure.
///
/// # Safety
///
/// Non-null `tif` must point to a valid [`TiffHandle`], and `raster` must point to at least
/// `width * rows_in_strip` writable `u32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadRGBAStripExt(
    tif: *mut TiffHandle,
    row: u32,
    raster: *mut u32,
    stop_on_error: c_int,
) -> c_int {
    const MOD: &str = "TIFFReadRGBAStripExt";
    rgba_guard_bool(MOD, || {
        // SAFETY: Caller guarantees non-null `tif` points to a valid `TiffHandle`.
        let (_handle, mut pipe_guard) = match unsafe { borrow_handle_pipe_mut(tif, MOD) } {
            Ok(v) => v,
            Err(e) => return RgbaOutcome::Diag(RgbaDiag::Err(tif, e)),
        };
        let pipe = pipe_guard
            .as_mut()
            .expect("borrow_handle_pipe_mut checks pipe.is_some()");

        if pipe.doc().is_tiled() {
            return RgbaOutcome::Diag(RgbaDiag::Raw(
                tif,
                "Can't use TIFFReadRGBAStrip() with tiled file.",
            ));
        }

        let mut img = match RgbaImage::begin(pipe, stop_on_error != 0) {
            Ok(v) => v,
            Err(e) => return RgbaOutcome::Diag(RgbaDiag::Err(tif, e)),
        };

        let res = (|| -> TiffResult<bool> {
            let Ok(row_off) = i32::try_from(row) else {
                return Err(TiffError::integer_overflow(MOD));
            };
            let rows_to_read = img.strip_rows(pipe, row)?;
            let width = img.meta().width;
            let raster_slice = checked_raster_slice(raster, width, rows_to_read, MOD)?;
            img.set_row_offset(row_off);
            img.get(pipe, raster_slice, width, rows_to_read)
        })();
        img.end(pipe);

        finish_rgba_outcome(tif, res)
    })
}

/// C ABI `TIFFReadRGBAStrip`: decodes a single strip starting at `row` with `stop_on_error = 0`.
///
/// # Safety
///
/// Non-null `tif` must point to a valid [`TiffHandle`], and `raster` must point to at least
/// `width * rows_in_strip` writable `u32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadRGBAStrip(
    tif: *mut TiffHandle,
    row: u32,
    raster: *mut u32,
) -> c_int {
    // SAFETY: Delegates verbatim to `TIFFReadRGBAStripExt` with `stop_on_error = 0`.
    unsafe { TIFFReadRGBAStripExt(tif, row, raster, 0) }
}

/// C ABI `TIFFReadRGBATileExt`: decodes a single tile at `(col, row)` into `raster`.
///
/// Returns `1` on success or `0` on failure.
///
/// # Safety
///
/// Non-null `tif` must point to a valid [`TiffHandle`], and `raster` must point to at least
/// `tile_width * tile_length` writable `u32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadRGBATileExt(
    tif: *mut TiffHandle,
    col: u32,
    row: u32,
    raster: *mut u32,
    stop_on_error: c_int,
) -> c_int {
    const MOD: &str = "TIFFReadRGBATileExt";
    rgba_guard_bool(MOD, || {
        // SAFETY: Caller guarantees non-null `tif` points to a valid `TiffHandle`.
        let (_handle, mut pipe_guard) = match unsafe { borrow_handle_pipe_mut(tif, MOD) } {
            Ok(v) => v,
            Err(e) => return RgbaOutcome::Diag(RgbaDiag::Err(tif, e)),
        };
        let pipe = pipe_guard
            .as_mut()
            .expect("borrow_handle_pipe_mut checks pipe.is_some()");

        if !pipe.doc().is_tiled() {
            return RgbaOutcome::Diag(RgbaDiag::Raw(
                tif,
                "Can't use TIFFReadRGBATile() with stripped file.",
            ));
        }

        let mut img = match RgbaImage::begin(pipe, stop_on_error != 0) {
            Ok(v) => v,
            Err(e) => return RgbaOutcome::Diag(RgbaDiag::Err(tif, e)),
        };

        let res = (|| -> TiffResult<bool> {
            let (Ok(col_off), Ok(row_off)) = (i32::try_from(col), i32::try_from(row)) else {
                return Err(TiffError::integer_overflow(MOD));
            };
            let _ = img.tile_extent(pipe, col, row)?;
            let (tw, tl) = img.tile_size();
            let raster_slice = checked_raster_slice(raster, tw, tl, MOD)?;
            raster_slice.fill(0);
            img.set_col_offset(col_off);
            img.set_row_offset(row_off);
            img.get(pipe, raster_slice, tw, tl)
        })();
        img.end(pipe);

        finish_rgba_outcome(tif, res)
    })
}

/// C ABI `TIFFReadRGBATile`: decodes a single tile at `(col, row)` with `stop_on_error = 0`.
///
/// # Safety
///
/// Non-null `tif` must point to a valid [`TiffHandle`], and `raster` must point to at least
/// `tile_width * tile_length` writable `u32` elements.
#[no_mangle]
pub unsafe extern "C-unwind" fn TIFFReadRGBATile(
    tif: *mut TiffHandle,
    col: u32,
    row: u32,
    raster: *mut u32,
) -> c_int {
    // SAFETY: Delegates verbatim to `TIFFReadRGBATileExt` with `stop_on_error = 0`.
    unsafe { TIFFReadRGBATileExt(tif, col, row, raster, 0) }
}

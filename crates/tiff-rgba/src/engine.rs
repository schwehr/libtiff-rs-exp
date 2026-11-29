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

//! High-level `TIFFRGBAImage` state machine and strip/tile RGBA readers.

use tiff_codecs::TiffPipeline;
use tiff_core::alloc::AllocTracker;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags;

use crate::types::{
    orient_flip, DefaultAbgrPut, OrientFlip, Orientation, PutContext, PutRect, RgbaDecodeMode,
    RgbaImageMeta, RgbaLuts, RgbaPutSink, SeparatePlanes,
};
use crate::validate::setup_rgba_image;

/// Stateful RGBA decoder mirroring LibTIFF's `TIFFRGBAImage`.
#[derive(Debug, Clone)]
pub struct RgbaImage {
    meta: RgbaImageMeta,
    luts: RgbaLuts,
    effective_photometric: u16,
    missing_colormap: bool,
    rows_per_strip: u32,
    tile_width: u32,
    tile_length: u32,
    is_tiled: bool,
}

#[derive(Debug, Clone, Copy)]
struct WindowGeom {
    col_start: u32,
    row_start: u32,
    valid_w: u32,
    valid_h: u32,
    raster_w: u32,
    raster_h: u32,
    flip: OrientFlip,
}

impl WindowGeom {
    fn compute(
        meta: &RgbaImageMeta,
        raster: &[u32],
        raster_w: u32,
        raster_h: u32,
    ) -> TiffResult<Option<Self>> {
        let need_pixels = (raster_w as usize)
            .checked_mul(raster_h as usize)
            .ok_or(TiffError::integer_overflow("TIFFRGBAImageGet"))?;
        if raster.len() < need_pixels {
            return Err(TiffError::invalid_argument(
                "TIFFRGBAImageGet",
                "Raster buffer length smaller than width * height",
            ));
        }
        if meta.row_offset < 0 || meta.col_offset < 0 {
            return Err(TiffError::invalid_argument(
                "TIFFRGBAImageGet",
                "row_offset and col_offset must be non-negative",
            ));
        }
        let col_start = meta.col_offset as u32;
        let row_start = meta.row_offset as u32;
        if raster_w == 0 || raster_h == 0 || col_start >= meta.width || row_start >= meta.height {
            return Ok(None);
        }
        let valid_w = raster_w.min(meta.width - col_start);
        let valid_h = raster_h.min(meta.height - row_start);
        let flip = orient_flip(meta.orientation, meta.req_orientation);
        Ok(Some(Self {
            col_start,
            row_start,
            valid_w,
            valid_h,
            raster_w,
            raster_h,
            flip,
        }))
    }

    fn make_rect(&self, dy: u32, dst_col: u32, w: u32, h: u32, fromskew: i32) -> PutRect {
        let dst_row = if self.flip.flip_vertically {
            self.raster_h - 1 - dy
        } else {
            (self.raster_h - self.valid_h) + dy
        };
        let toskew = if self.flip.flip_vertically {
            -((w as i32) + (self.raster_w as i32))
        } else {
            (self.raster_w as i32) - (w as i32)
        };
        let base_index = (dst_row as usize) * (self.raster_w as usize) + (dst_col as usize);
        PutRect {
            x: dst_col,
            y: dy,
            w,
            h,
            fromskew,
            toskew,
            base_index,
        }
    }

    fn flip_horizontal(&self, raster: &mut [u32]) {
        if !self.flip.flip_horizontally || raster.is_empty() {
            return;
        }
        let rw = self.raster_w as usize;
        let vw = self.valid_w as usize;
        for dy in 0..self.valid_h {
            let dst_row = if self.flip.flip_vertically {
                self.raster_h - 1 - dy
            } else {
                (self.raster_h - self.valid_h) + dy
            };
            let start = (dst_row as usize) * rw;
            raster[start..start + vw].reverse();
        }
    }
}

fn alloc_tracked(tracker: &mut AllocTracker, size: u64, context: &'static str) -> TiffResult<Vec<u8>> {
    let bytes = isize::try_from(size).unwrap_or(isize::MAX);
    tracker.alloc_bytes(bytes, context)
}

fn release_tracked_all(tracker: &mut AllocTracker, bufs: Vec<Vec<u8>>) {
    for buf in bufs {
        tracker.free_vec_bytes(buf);
    }
}

fn emit_chunk_warning(pipe: &TiffPipeline, label: &str, chunk_idx: u32, err: &TiffError) {
    pipe.doc().diagnostic_handler().emit(&Diagnostic::warning(
        "TIFFRGBAImageGet",
        "Failed to read {} {}: {}",
        vec![
            DiagArg::Str(label.to_string()),
            DiagArg::Str(chunk_idx.to_string()),
            DiagArg::Str(err.to_string()),
        ],
    ));
}

impl RgbaImage {
    /// Initializes an [`RgbaImage`] with strict LibTIFF 4.7.2 validation (`TIFFRGBAImageBegin`).
    pub fn begin(pipe: &mut TiffPipeline, stop_on_error: bool) -> Result<Self, String> {
        Self::begin_with_mode(pipe, stop_on_error, RgbaDecodeMode::LibTiff)
    }

    /// Initializes an [`RgbaImage`] under the selected [`RgbaDecodeMode`].
    pub fn begin_with_mode(
        pipe: &mut TiffPipeline,
        stop_on_error: bool,
        mode: RgbaDecodeMode,
    ) -> Result<Self, String> {
        let setup = setup_rgba_image(pipe, stop_on_error, mode)?;
        let is_tiled = pipe.doc().is_tiled();
        let rows_per_strip = if is_tiled {
            0
        } else {
            pipe.get_field_defaulted(tags::TIFFTAG_ROWSPERSTRIP)
                .and_then(|v| v.as_u32())
                .unwrap_or(setup.meta.height)
                .min(setup.meta.height)
                .max(1)
        };
        let (tile_width, tile_length) = if is_tiled {
            (
                pipe.get_field(tags::TIFFTAG_TILEWIDTH)
                    .and_then(|v| v.as_u32())
                    .unwrap_or(0),
                pipe.get_field(tags::TIFFTAG_TILELENGTH)
                    .and_then(|v| v.as_u32())
                    .unwrap_or(0),
            )
        } else {
            (0, 0)
        };

        Ok(Self {
            meta: setup.meta,
            luts: setup.luts,
            effective_photometric: setup.effective_photometric,
            missing_colormap: setup.missing_colormap,
            rows_per_strip,
            tile_width,
            tile_length,
            is_tiled,
        })
    }

    /// Returns metadata describing this configured RGBA state.
    #[must_use]
    pub fn meta(&self) -> &RgbaImageMeta {
        &self.meta
    }

    /// Returns inspectable lookup tables (`Map`, `BWmap`, `PALmap`, `UaToAa`, `Bitdepth16To8`, color converters).
    #[must_use]
    pub fn luts(&self) -> &RgbaLuts {
        &self.luts
    }

    /// Returns mutable access to lookup tables (useful for testing or Stage 6 hydration).
    pub fn luts_mut(&mut self) -> &mut RgbaLuts {
        &mut self.luts
    }

    /// Returns `row_offset` (`TIFFRGBAImage.row_offset`).
    #[must_use]
    pub fn row_offset(&self) -> i32 {
        self.meta.row_offset
    }

    /// Sets `row_offset` (`TIFFRGBAImage.row_offset`).
    pub fn set_row_offset(&mut self, offset: i32) {
        self.meta.row_offset = offset;
    }

    /// Returns `col_offset` (`TIFFRGBAImage.col_offset`).
    #[must_use]
    pub fn col_offset(&self) -> i32 {
        self.meta.col_offset
    }

    /// Sets `col_offset` (`TIFFRGBAImage.col_offset`).
    pub fn set_col_offset(&mut self, offset: i32) {
        self.meta.col_offset = offset;
    }

    /// Returns the requested destination orientation.
    #[must_use]
    pub fn req_orientation(&self) -> Orientation {
        self.meta.req_orientation
    }

    /// Sets the requested destination orientation (default [`Orientation::BotLeft`]).
    pub fn set_req_orientation(&mut self, orientation: Orientation) {
        self.meta.req_orientation = orientation;
    }

    /// Returns `stop_on_error`.
    #[must_use]
    pub fn stop_on_error(&self) -> bool {
        self.meta.stop_on_error
    }

    /// Sets `stop_on_error`.
    pub fn set_stop_on_error(&mut self, stop: bool) {
        self.meta.stop_on_error = stop;
    }

    /// Returns the computed flip flags between source and requested orientations.
    #[must_use]
    pub fn orientation_flip(&self) -> OrientFlip {
        orient_flip(self.meta.orientation, self.meta.req_orientation)
    }

    /// Returns `true` when the backing TIFF image uses tiles rather than strips.
    #[must_use]
    pub fn is_tiled(&self) -> bool {
        self.is_tiled
    }

    /// Returns the effective photometric dispatch ID (e.g. `RGB` for JPEG-upsampled YCbCr).
    #[must_use]
    pub fn effective_photometric(&self) -> u16 {
        self.effective_photometric
    }

    /// Decodes RGBA pixels into `raster` using [`DefaultAbgrPut`] (`TIFFRGBAImageGet`).
    ///
    /// Returns `Ok(true)` when all chunks decoded cleanly, `Ok(false)` when
    /// `stop_on_error == false` encountered at least one corrupt strip/tile warning
    /// and continued filling the rest of `raster`, or `Err` on fatal error.
    pub fn get(
        &mut self,
        pipe: &mut TiffPipeline,
        raster: &mut [u32],
        width: u32,
        height: u32,
    ) -> TiffResult<bool> {
        let mut sink = DefaultAbgrPut;
        self.get_with_sink(pipe, raster, width, height, &mut sink)
    }

    /// Decodes RGBA pixels into `raster` dispatching through a custom [`RgbaPutSink`].
    pub fn get_with_sink(
        &mut self,
        pipe: &mut TiffPipeline,
        raster: &mut [u32],
        width: u32,
        height: u32,
        sink: &mut dyn RgbaPutSink,
    ) -> TiffResult<bool> {
        let Some(win) = WindowGeom::compute(&self.meta, raster, width, height)? else {
            return Ok(true);
        };

        let opts = pipe.doc().options();
        let mut tracker = AllocTracker::new(opts);
        let ok = if self.is_tiled {
            if self.meta.is_contig {
                self.read_tiled_contig(pipe, &mut tracker, raster, win, sink)?
            } else {
                self.read_tiled_separate(pipe, &mut tracker, raster, win, sink)?
            }
        } else if self.meta.is_contig {
            self.read_stripped_contig(pipe, &mut tracker, raster, win, sink)?
        } else {
            self.read_stripped_separate(pipe, &mut tracker, raster, win, sink)?
        };

        win.flip_horizontal(raster);
        Ok(ok)
    }

    /// Consumes `self`, mirroring `TIFFRGBAImageEnd`.
    pub fn end(self) {}

    fn put_context(&self, src_stride_pixels: u32, src_x: u32, src_y: u32, flip: OrientFlip) -> PutContext<'_> {
        PutContext {
            meta: &self.meta,
            luts: &self.luts,
            src_stride_pixels,
            src_x,
            src_y,
            effective_photometric: self.effective_photometric,
            effective_bps: self.meta.bitspersample,
            effective_spp: self.meta.samplesperpixel,
            flip,
            missing_colormap: self.missing_colormap,
        }
    }

    fn used_planes(&self) -> usize {
        if matches!(
            self.effective_photometric,
            tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK
        ) {
            (self.meta.samplesperpixel as usize).min(2)
        } else {
            (self.meta.samplesperpixel as usize).min(4)
        }
    }

    fn is_ycbcr_raw(&self) -> bool {
        self.effective_photometric == tags::PHOTOMETRIC_YCBCR
            && self.meta.compression == tags::COMPRESSION_NONE
            && (self.meta.ycbcr_subsampling[0] > 1 || self.meta.ycbcr_subsampling[1] > 1)
    }

    fn handle_chunk_err(
        &self,
        pipe: &TiffPipeline,
        label: &str,
        chunk_idx: u32,
        err: TiffError,
        had_error: &mut bool,
    ) -> TiffResult<()> {
        if self.meta.stop_on_error {
            return Err(err);
        }
        emit_chunk_warning(pipe, label, chunk_idx, &err);
        *had_error = true;
        Ok(())
    }

    fn alloc_plane_bufs(
        tracker: &mut AllocTracker,
        chunk_size: u64,
        n_planes: usize,
    ) -> TiffResult<Vec<Vec<u8>>> {
        let mut bufs = Vec::with_capacity(n_planes);
        for _ in 0..n_planes {
            match alloc_tracked(tracker, chunk_size, "TIFFRGBAImageGet") {
                Ok(b) => bufs.push(b),
                Err(e) => {
                    release_tracked_all(tracker, bufs);
                    return Err(e);
                }
            }
        }
        Ok(bufs)
    }

    fn read_separate_chunk(
        pipe: &mut TiffPipeline,
        is_tiled: bool,
        base_idx: u32,
        plane_stride: u32,
        ycbcr_raw: bool,
        bufs: &mut [Vec<u8>],
        lens: &mut [usize; 4],
    ) -> TiffResult<()> {
        for (p, buf) in bufs.iter_mut().enumerate() {
            let id = base_idx + (p as u32) * plane_stride;
            lens[p] = if is_tiled {
                if ycbcr_raw && p > 0 {
                    pipe.read_raw_tile(id, buf)?
                } else {
                    pipe.read_encoded_tile(id, buf)?
                }
            } else if ycbcr_raw && p > 0 {
                pipe.read_raw_strip(id, buf)?
            } else {
                pipe.read_encoded_strip(id, buf)?
            };
        }
        Ok(())
    }

    fn read_stripped_contig(
        &self,
        pipe: &mut TiffPipeline,
        tracker: &mut AllocTracker,
        raster: &mut [u32],
        win: WindowGeom,
        sink: &mut dyn RgbaPutSink,
    ) -> TiffResult<bool> {
        let strip_size = pipe.strip_size64()?;
        let mut buf = alloc_tracked(tracker, strip_size, "TIFFRGBAImageGet")?;
        let rps = self.rows_per_strip;
        let first_strip = win.row_start / rps;
        let last_strip = (win.row_start + win.valid_h - 1) / rps;
        let fromskew = (self.meta.width - win.valid_w) as i32;
        let mut had_error = false;

        let res = (|| -> TiffResult<()> {
            let ycbcr_raw = self.is_ycbcr_raw();
            for strip_idx in first_strip..=last_strip {
                let strip_res = if ycbcr_raw {
                    pipe.read_raw_strip(strip_idx, &mut buf)
                } else {
                    pipe.read_encoded_strip(strip_idx, &mut buf)
                };
                let nbytes = match strip_res {
                    Ok(n) => n,
                    Err(e) => {
                        self.handle_chunk_err(pipe, "strip", strip_idx, e, &mut had_error)?;
                        continue;
                    }
                };
                let strip_r0 = strip_idx * rps;
                let strip_r1 = (strip_r0 + rps).min(self.meta.height);
                let r0 = strip_r0.max(win.row_start);
                let r1 = strip_r1.min(win.row_start + win.valid_h);
                let rect = win.make_rect(r0 - win.row_start, 0, win.valid_w, r1 - r0, fromskew);
                let ctx = self.put_context(self.meta.width, win.col_start, r0 - strip_r0, win.flip);
                if let Err(e) = sink.put_contig(&ctx, raster, rect, &buf[..nbytes]) {
                    self.handle_chunk_err(pipe, "strip", strip_idx, e, &mut had_error)?;
                }
            }
            Ok(())
        })();

        release_tracked_all(tracker, vec![buf]);
        res?;
        Ok(!had_error)
    }

    fn read_stripped_separate(
        &self,
        pipe: &mut TiffPipeline,
        tracker: &mut AllocTracker,
        raster: &mut [u32],
        win: WindowGeom,
        sink: &mut dyn RgbaPutSink,
    ) -> TiffResult<bool> {
        let strip_size = pipe.strip_size64()?;
        let mut bufs = Self::alloc_plane_bufs(tracker, strip_size, self.used_planes())?;
        let rps = self.rows_per_strip;
        let strips_per_plane = self.meta.height.div_ceil(rps);
        let first_strip = win.row_start / rps;
        let last_strip = (win.row_start + win.valid_h - 1) / rps;
        let fromskew = (self.meta.width - win.valid_w) as i32;
        let mut lens = [0usize; 4];
        let mut had_error = false;

        let res = (|| -> TiffResult<()> {
            let ycbcr_raw = self.is_ycbcr_raw();
            for strip_idx in first_strip..=last_strip {
                if let Err(e) = Self::read_separate_chunk(
                    pipe,
                    false,
                    strip_idx,
                    strips_per_plane,
                    ycbcr_raw,
                    &mut bufs,
                    &mut lens,
                ) {
                    self.handle_chunk_err(pipe, "strip", strip_idx, e, &mut had_error)?;
                    continue;
                }
                let strip_r0 = strip_idx * rps;
                let strip_r1 = (strip_r0 + rps).min(self.meta.height);
                let r0 = strip_r0.max(win.row_start);
                let r1 = strip_r1.min(win.row_start + win.valid_h);
                let rect = win.make_rect(r0 - win.row_start, 0, win.valid_w, r1 - r0, fromskew);
                let ctx = self.put_context(self.meta.width, win.col_start, r0 - strip_r0, win.flip);
                let planes = make_separate_planes(&bufs, &lens);
                if let Err(e) = sink.put_separate(&ctx, raster, rect, planes) {
                    self.handle_chunk_err(pipe, "strip", strip_idx, e, &mut had_error)?;
                }
            }
            Ok(())
        })();

        release_tracked_all(tracker, bufs);
        res?;
        Ok(!had_error)
    }

    fn read_tiled_contig(
        &self,
        pipe: &mut TiffPipeline,
        tracker: &mut AllocTracker,
        raster: &mut [u32],
        win: WindowGeom,
        sink: &mut dyn RgbaPutSink,
    ) -> TiffResult<bool> {
        let tile_size = pipe.tile_size64()?;
        let mut buf = alloc_tracked(tracker, tile_size, "TIFFRGBAImageGet")?;
        let tw = self.tile_width;
        let tl = self.tile_length;
        let tiles_across = self.meta.width.div_ceil(tw);
        let tx_start = win.col_start / tw;
        let tx_end = (win.col_start + win.valid_w - 1) / tw;
        let ty_start = win.row_start / tl;
        let ty_end = (win.row_start + win.valid_h - 1) / tl;
        let mut had_error = false;

        let res = (|| -> TiffResult<()> {
            let ycbcr_raw = self.is_ycbcr_raw();
            for ty in ty_start..=ty_end {
                let tile_r0 = ty * tl;
                let r0 = tile_r0.max(win.row_start);
                let r1 = (tile_r0 + tl).min(win.row_start + win.valid_h);
                for tx in tx_start..=tx_end {
                    let tile_idx = ty * tiles_across + tx;
                    let tile_res = if ycbcr_raw {
                        pipe.read_raw_tile(tile_idx, &mut buf)
                    } else {
                        pipe.read_encoded_tile(tile_idx, &mut buf)
                    };
                    let nbytes = match tile_res {
                        Ok(n) => n,
                        Err(e) => {
                            self.handle_chunk_err(pipe, "tile", tile_idx, e, &mut had_error)?;
                            continue;
                        }
                    };
                    let tile_c0 = tx * tw;
                    let c0 = tile_c0.max(win.col_start);
                    let c1 = (tile_c0 + tw).min(win.col_start + win.valid_w);
                    let w = c1 - c0;
                    let fromskew = (tw - w) as i32;
                    let rect = win.make_rect(r0 - win.row_start, c0 - win.col_start, w, r1 - r0, fromskew);
                    let ctx = self.put_context(tw, c0 - tile_c0, r0 - tile_r0, win.flip);
                    if let Err(e) = sink.put_contig(&ctx, raster, rect, &buf[..nbytes]) {
                        self.handle_chunk_err(pipe, "tile", tile_idx, e, &mut had_error)?;
                    }
                }
            }
            Ok(())
        })();

        release_tracked_all(tracker, vec![buf]);
        res?;
        Ok(!had_error)
    }

    fn read_tiled_separate(
        &self,
        pipe: &mut TiffPipeline,
        tracker: &mut AllocTracker,
        raster: &mut [u32],
        win: WindowGeom,
        sink: &mut dyn RgbaPutSink,
    ) -> TiffResult<bool> {
        let tile_size = pipe.tile_size64()?;
        let mut bufs = Self::alloc_plane_bufs(tracker, tile_size, self.used_planes())?;
        let tw = self.tile_width;
        let tl = self.tile_length;
        let tiles_across = self.meta.width.div_ceil(tw);
        let tiles_down = self.meta.height.div_ceil(tl);
        let tiles_per_plane = tiles_across * tiles_down;
        let tx_start = win.col_start / tw;
        let tx_end = (win.col_start + win.valid_w - 1) / tw;
        let ty_start = win.row_start / tl;
        let ty_end = (win.row_start + win.valid_h - 1) / tl;
        let mut lens = [0usize; 4];
        let mut had_error = false;

        let res = (|| -> TiffResult<()> {
            let ycbcr_raw = self.is_ycbcr_raw();
            for ty in ty_start..=ty_end {
                let tile_r0 = ty * tl;
                let r0 = tile_r0.max(win.row_start);
                let r1 = (tile_r0 + tl).min(win.row_start + win.valid_h);
                for tx in tx_start..=tx_end {
                    let tile_base = ty * tiles_across + tx;
                    if let Err(e) = Self::read_separate_chunk(
                        pipe,
                        true,
                        tile_base,
                        tiles_per_plane,
                        ycbcr_raw,
                        &mut bufs,
                        &mut lens,
                    ) {
                        self.handle_chunk_err(pipe, "tile", tile_base, e, &mut had_error)?;
                        continue;
                    }
                    let tile_c0 = tx * tw;
                    let c0 = tile_c0.max(win.col_start);
                    let c1 = (tile_c0 + tw).min(win.col_start + win.valid_w);
                    let w = c1 - c0;
                    let fromskew = (tw - w) as i32;
                    let rect = win.make_rect(r0 - win.row_start, c0 - win.col_start, w, r1 - r0, fromskew);
                    let ctx = self.put_context(tw, c0 - tile_c0, r0 - tile_r0, win.flip);
                    let planes = make_separate_planes(&bufs, &lens);
                    if let Err(e) = sink.put_separate(&ctx, raster, rect, planes) {
                        self.handle_chunk_err(pipe, "tile", tile_base, e, &mut had_error)?;
                    }
                }
            }
            Ok(())
        })();

        release_tracked_all(tracker, bufs);
        res?;
        Ok(!had_error)
    }
}

fn make_separate_planes<'a>(bufs: &'a [Vec<u8>], lens: &[usize; 4]) -> SeparatePlanes<'a> {
    SeparatePlanes {
        p0: bufs.first().map_or(&[], |b| &b[..lens[0]]),
        p1: bufs.get(1).map_or(&[], |b| &b[..lens[1]]),
        p2: bufs.get(2).map_or(&[], |b| &b[..lens[2]]),
        p3: bufs.get(3).map_or(&[], |b| &b[..lens[3]]),
    }
}

/// Decodes the full image into `raster` with default bottom-left orientation (`TIFFReadRGBAImage`).
pub fn read_rgba_image(
    pipe: &mut TiffPipeline,
    width: u32,
    height: u32,
    raster: &mut [u32],
    stop_on_error: bool,
) -> TiffResult<bool> {
    read_rgba_image_oriented(pipe, width, height, raster, Orientation::BotLeft, stop_on_error)
}

/// Decodes the full image into `raster` with the requested `orientation` (`TIFFReadRGBAImageOriented`).
pub fn read_rgba_image_oriented(
    pipe: &mut TiffPipeline,
    width: u32,
    height: u32,
    raster: &mut [u32],
    orientation: Orientation,
    stop_on_error: bool,
) -> TiffResult<bool> {
    let mut img = RgbaImage::begin(pipe, stop_on_error).map_err(TiffError::Unsupported)?;
    img.set_req_orientation(orientation);
    let ok = img.get(pipe, raster, width, height)?;
    img.end();
    Ok(ok)
}

/// Decodes a single strip starting at `row` with `stop_on_error = false` (`TIFFReadRGBAStrip`).
pub fn read_rgba_strip(
    pipe: &mut TiffPipeline,
    row: u32,
    raster: &mut [u32],
) -> TiffResult<bool> {
    read_rgba_strip_ext(pipe, row, raster, false)
}

/// Decodes a single strip starting at `row` (`TIFFReadRGBAStripExt`).
pub fn read_rgba_strip_ext(
    pipe: &mut TiffPipeline,
    row: u32,
    raster: &mut [u32],
    stop_on_error: bool,
) -> TiffResult<bool> {
    if pipe.doc().is_tiled() {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBAStripExt",
            "Can't use read_rgba_strip with tiled file",
        ));
    }
    let mut img = RgbaImage::begin(pipe, stop_on_error).map_err(TiffError::Unsupported)?;
    let width = img.meta.width;
    let height = img.meta.height;
    let rps = img.rows_per_strip;
    if row >= height {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBAStripExt",
            "Strip row out of range",
        ));
    }
    if !row.is_multiple_of(rps) {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBAStripExt",
            "Row passed to read_rgba_strip must be first in a strip",
        ));
    }
    let rows_to_read = rps.min(height - row);
    img.set_row_offset(row as i32);
    let ok = img.get(pipe, raster, width, rows_to_read)?;
    img.end();
    Ok(ok)
}

/// Decodes a single tile at `(col, row)` with `stop_on_error = false` (`TIFFReadRGBATile`).
pub fn read_rgba_tile(
    pipe: &mut TiffPipeline,
    col: u32,
    row: u32,
    raster: &mut [u32],
) -> TiffResult<bool> {
    read_rgba_tile_ext(pipe, col, row, raster, false)
}

/// Decodes a single tile at `(col, row)` (`TIFFReadRGBATileExt`).
pub fn read_rgba_tile_ext(
    pipe: &mut TiffPipeline,
    col: u32,
    row: u32,
    raster: &mut [u32],
    stop_on_error: bool,
) -> TiffResult<bool> {
    if !pipe.doc().is_tiled() {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBATileExt",
            "Can't use read_rgba_tile with stripped file",
        ));
    }
    let mut img = RgbaImage::begin(pipe, stop_on_error).map_err(TiffError::Unsupported)?;
    let width = img.meta.width;
    let height = img.meta.height;
    let tw = img.tile_width;
    let tl = img.tile_length;
    if col >= width || row >= height {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBATileExt",
            "Tile coordinate out of range",
        ));
    }
    if !col.is_multiple_of(tw) || !row.is_multiple_of(tl) {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBATileExt",
            "Tile coordinate must be a multiple of tile size",
        ));
    }
    let tile_pixels = (tw as usize)
        .checked_mul(tl as usize)
        .ok_or(TiffError::integer_overflow("TIFFReadRGBATileExt"))?;
    if raster.len() < tile_pixels {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBATileExt",
            "Raster buffer length smaller than tile dimensions",
        ));
    }
    raster[..tile_pixels].fill(0);
    img.set_col_offset(col as i32);
    img.set_row_offset(row as i32);
    let ok = img.get(pipe, raster, tw, tl)?;
    img.end();
    Ok(ok)
}

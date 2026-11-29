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
use tiff_core::swab::reverse_bits;
use tiff_core::tags;

use crate::types::{
    orient_flip, AlphaKind, DefaultAbgrPut, OrientFlip, Orientation, PutContext, PutRect,
    RgbaDecodeMode, RgbaImageMeta, RgbaLuts, RgbaPutSink, SeparatePlanes,
};
use crate::validate::{setup_rgba_image, PipeRestoreState};

/// Stateful RGBA decoder mirroring LibTIFF's `TIFFRGBAImage`.
#[derive(Debug, Clone)]
pub struct RgbaImage {
    meta: RgbaImageMeta,
    luts: RgbaLuts,
    rows_per_strip: u32,
    tile_width: u32,
    tile_length: u32,
    is_tiled: bool,
    fill_order: u16,
    tracked_lut_bytes: usize,
    restore: PipeRestoreState,
    had_nonfatal_error: bool,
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

#[inline]
pub(crate) fn checked_u32_mul(a: u32, b: u32) -> TiffResult<u32> {
    match a.checked_mul(b) {
        Some(v) => Ok(v),
        None => Err(TiffError::integer_overflow("TIFFRGBAImageGet")),
    }
}

#[inline]
pub(crate) fn checked_u32_add(a: u32, b: u32) -> TiffResult<u32> {
    match a.checked_add(b) {
        Some(v) => Ok(v),
        None => Err(TiffError::integer_overflow("TIFFRGBAImageGet")),
    }
}

#[inline]
pub(crate) fn checked_usize_mul(a: usize, b: usize, ctx: &'static str) -> TiffResult<usize> {
    match a.checked_mul(b) {
        Some(v) => Ok(v),
        None => Err(TiffError::integer_overflow(ctx)),
    }
}

#[inline]
pub(crate) fn checked_i32_offset(val: u32, ctx: &'static str) -> TiffResult<i32> {
    match i32::try_from(val) {
        Ok(v) => Ok(v),
        Err(_) => Err(TiffError::integer_overflow(ctx)),
    }
}

impl WindowGeom {
    fn compute(
        meta: &RgbaImageMeta,
        raster: &[u32],
        raster_w: u32,
        raster_h: u32,
    ) -> TiffResult<Option<Self>> {
        let need_pixels = checked_usize_mul(raster_w as usize, raster_h as usize, "TIFFRGBAImageGet")?;
        if raster.len() < need_pixels {
            return Err(TiffError::invalid_argument(
                "TIFFRGBAImageGet",
                "Raster buffer length smaller than width * height",
            ));
        }
        if meta.row_offset < 0 || (meta.row_offset as u32) >= meta.height {
            return Err(TiffError::invalid_argument(
                "TIFFRGBAImageGet",
                "Row offset exceeds image height",
            ));
        }
        if meta.col_offset < 0 || (meta.col_offset as u32) >= meta.width {
            return Err(TiffError::invalid_argument(
                "TIFFRGBAImageGet",
                "Column offset exceeds image width",
            ));
        }
        if raster_w == 0 || raster_h == 0 {
            return Ok(None);
        }
        let col_start = meta.col_offset as u32;
        let row_start = meta.row_offset as u32;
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

    fn make_rect_and_rows(&self, dy: u32, dst_col: u32, w: u32, h: u32, fromskew: i64) -> (PutRect, u32, u32) {
        let dst_row = if self.flip.flip_vertically {
            self.raster_h - 1 - dy
        } else {
            (self.raster_h - self.valid_h) + dy
        };
        let put_y = if self.flip.flip_vertically {
            self.valid_h - 1 - dy
        } else {
            dy
        };
        let toskew = if self.flip.flip_vertically {
            -(i64::from(w) + i64::from(self.raster_w))
        } else {
            i64::from(self.raster_w) - i64::from(w)
        };
        let base_index = (dst_row as usize) * (self.raster_w as usize) + (dst_col as usize);
        let rect = PutRect {
            x: dst_col,
            y: put_y,
            w,
            h,
            fromskew,
            toskew,
            base_index,
        };
        (rect, dy, dst_row)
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

#[derive(Debug, Clone, Copy)]
struct ChunkGrid {
    is_tiled: bool,
    chunk_w: u32,
    chunk_h: u32,
    chunks_across: u32,
    chunks_per_plane: u32,
    cx_start: u32,
    cx_end: u32,
    cy_start: u32,
    cy_end: u32,
}

impl ChunkGrid {
    fn new(img: &RgbaImage, win: WindowGeom) -> TiffResult<Self> {
        let (chunk_w, chunk_h) = if img.is_tiled {
            (img.tile_width, img.tile_length)
        } else {
            (img.meta.width, img.rows_per_strip)
        };
        debug_assert!(chunk_w > 0 && chunk_h > 0);
        let chunks_across = img.meta.width.div_ceil(chunk_w);
        let chunks_down = img.meta.height.div_ceil(chunk_h);
        let chunks_per_plane = checked_u32_mul(chunks_across, chunks_down)?;
        let col_end_incl = checked_u32_add(win.col_start, win.valid_w - 1)?;
        let row_end_incl = checked_u32_add(win.row_start, win.valid_h - 1)?;

        Ok(Self {
            is_tiled: img.is_tiled,
            chunk_w,
            chunk_h,
            chunks_across,
            chunks_per_plane,
            cx_start: win.col_start / chunk_w,
            cx_end: col_end_incl / chunk_w,
            cy_start: win.row_start / chunk_h,
            cy_end: row_end_incl / chunk_h,
        })
    }

    fn chunk_label(&self) -> &'static str {
        if self.is_tiled {
            "tile"
        } else {
            "strip"
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct SourceSliceSpec {
    src_offset_bytes: usize,
    chroma_offset_bytes: usize,
    src_bit_offset: u8,
    src_mcu_offset: [u8; 2],
}

enum ChunkReader {
    Contig {
        buf: Vec<u8>,
        len: usize,
    },
    Separate {
        bufs: Vec<Vec<u8>>,
        lens: [usize; 4],
    },
}

impl ChunkReader {
    fn new(
        tracker: &mut AllocTracker,
        chunk_size: u64,
        is_contig: bool,
        used_planes: usize,
    ) -> TiffResult<Self> {
        if is_contig {
            let buf = alloc_tracked(tracker, chunk_size, "TIFFRGBAImageGet")?;
            Ok(Self::Contig { buf, len: 0 })
        } else {
            let mut bufs = Vec::with_capacity(used_planes);
            for _ in 0..used_planes {
                match alloc_tracked(tracker, chunk_size, "TIFFRGBAImageGet") {
                    Ok(b) => bufs.push(b),
                    Err(e) => {
                        release_tracked_all(tracker, bufs);
                        return Err(e);
                    }
                }
            }
            Ok(Self::Separate {
                bufs,
                lens: [0; 4],
            })
        }
    }

    fn release(self, tracker: &mut AllocTracker) {
        match self {
            Self::Contig { buf, .. } => tracker.free_vec_bytes(buf),
            Self::Separate { bufs, .. } => release_tracked_all(tracker, bufs),
        }
    }

    fn read_single_plane(
        pipe: &mut TiffPipeline,
        is_tiled: bool,
        id: u32,
        use_raw: bool,
        fill_order: u16,
        buf: &mut [u8],
    ) -> TiffResult<usize> {
        let nbytes = match (is_tiled, use_raw) {
            (true, true) => pipe.read_raw_tile(id, buf)?,
            (true, false) => pipe.read_encoded_tile(id, buf)?,
            (false, true) => pipe.read_raw_strip(id, buf)?,
            (false, false) => pipe.read_encoded_strip(id, buf)?,
        };
        if use_raw && fill_order == tags::FILLORDER_LSB2MSB {
            reverse_bits(&mut buf[..nbytes]);
        }
        Ok(nbytes)
    }

    fn read_chunk(
        &mut self,
        pipe: &mut TiffPipeline,
        grid: ChunkGrid,
        chunk_idx: u32,
        ycbcr_raw: bool,
        fill_order: u16,
    ) -> TiffResult<()> {
        match self {
            Self::Contig { buf, len } => {
                match Self::read_single_plane(pipe, grid.is_tiled, chunk_idx, ycbcr_raw, fill_order, buf) {
                    Ok(n) => {
                        *len = n;
                        Ok(())
                    }
                    Err(e) => {
                        buf.fill(0);
                        *len = buf.len();
                        Err(e)
                    }
                }
            }
            Self::Separate { bufs, lens } => {
                let mut first_err: Option<TiffError> = None;
                for (p, buf) in bufs.iter_mut().enumerate() {
                    let plane_off = checked_u32_mul(p as u32, grid.chunks_per_plane)?;
                    let id = checked_u32_add(chunk_idx, plane_off)?;
                    let use_raw = ycbcr_raw && p > 0;
                    match Self::read_single_plane(pipe, grid.is_tiled, id, use_raw, fill_order, buf) {
                        Ok(n) => lens[p] = n,
                        Err(e) => {
                            buf.fill(0);
                            lens[p] = buf.len();
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                if let Some(e) = first_err {
                    Err(e)
                } else {
                    Ok(())
                }
            }
        }
    }
}

pub(crate) fn alloc_tracked(tracker: &mut AllocTracker, size: u64, context: &'static str) -> TiffResult<Vec<u8>> {
    let Ok(bytes) = isize::try_from(size) else {
        return Err(TiffError::integer_overflow(context));
    };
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

fn slice_from(buf: &[u8], len: usize, offset: usize) -> &[u8] {
    let end = len.min(buf.len());
    if offset >= end {
        &[]
    } else {
        &buf[offset..end]
    }
}

fn checked_usize_from_u128(val: u128) -> TiffResult<usize> {
    match usize::try_from(val) {
        Ok(v) => Ok(v),
        Err(_) => Err(TiffError::integer_overflow("TIFFRGBAImageGet")),
    }
}

impl RgbaImage {
    /// Initializes an [`RgbaImage`] with strict LibTIFF 4.7.2 validation (`TIFFRGBAImageBegin`).
    pub fn begin(pipe: &mut TiffPipeline, stop_on_error: bool) -> TiffResult<Self> {
        Self::begin_with_mode(pipe, stop_on_error, RgbaDecodeMode::LibTiff)
    }

    /// Initializes an [`RgbaImage`] under the selected [`RgbaDecodeMode`].
    pub fn begin_with_mode(
        pipe: &mut TiffPipeline,
        stop_on_error: bool,
        mode: RgbaDecodeMode,
    ) -> TiffResult<Self> {
        let setup = setup_rgba_image(pipe, stop_on_error, mode)?;
        Ok(Self {
            meta: setup.meta,
            luts: setup.luts,
            rows_per_strip: setup.rows_per_strip,
            tile_width: setup.tile_width,
            tile_length: setup.tile_length,
            is_tiled: setup.is_tiled,
            fill_order: setup.fill_order,
            tracked_lut_bytes: setup.tracked_lut_bytes,
            restore: setup.restore,
            had_nonfatal_error: false,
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

    /// Returns mutable access to lookup tables for internal testing.
    #[cfg(test)]
    pub(crate) fn luts_mut(&mut self) -> &mut RgbaLuts {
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

    /// Returns `true` if the most recent [`Self::get`] / [`Self::get_with_sink`] call
    /// recovered from at least one non-fatal chunk error (`stop_on_error == false`).
    #[must_use]
    pub fn had_nonfatal_error(&self) -> bool {
        self.had_nonfatal_error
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

    /// Returns `RowsPerStrip` (clamped to image height) for stripped images, or `0` when tiled.
    #[must_use]
    pub fn rows_per_strip(&self) -> u32 {
        self.rows_per_strip
    }

    /// Returns `(tile_width, tile_length)` for tiled images, or `(0, 0)` when stripped.
    #[must_use]
    pub fn tile_size(&self) -> (u32, u32) {
        (self.tile_width, self.tile_length)
    }

    /// Validates a strip starting row `row` and returns the clamped row count in that strip.
    pub fn strip_rows(&self, pipe: &TiffPipeline, row: u32) -> TiffResult<u32> {
        if self.is_tiled || pipe.doc().is_tiled() {
            return Err(TiffError::invalid_argument(
                "TIFFReadRGBAStripExt",
                "Can't use read_rgba_strip with tiled file",
            ));
        }
        if row >= self.meta.height {
            return Err(TiffError::invalid_argument(
                "TIFFReadRGBAStripExt",
                "Strip row out of range",
            ));
        }
        if !row.is_multiple_of(self.rows_per_strip) {
            return Err(TiffError::invalid_argument(
                "TIFFReadRGBAStripExt",
                "Row passed to read_rgba_strip must be first in a strip",
            ));
        }
        Ok(self.rows_per_strip.min(self.meta.height - row))
    }

    /// Validates a tile coordinate `(col, row)` and returns its clamped `(valid_w, valid_h)` extent.
    pub fn tile_extent(&self, pipe: &TiffPipeline, col: u32, row: u32) -> TiffResult<(u32, u32)> {
        if !self.is_tiled || !pipe.doc().is_tiled() {
            return Err(TiffError::invalid_argument(
                "TIFFReadRGBATileExt",
                "Can't use read_rgba_tile with stripped file",
            ));
        }
        if col >= self.meta.width || row >= self.meta.height {
            return Err(TiffError::invalid_argument(
                "TIFFReadRGBATileExt",
                "Tile coordinate out of range",
            ));
        }
        if !col.is_multiple_of(self.tile_width) || !row.is_multiple_of(self.tile_length) {
            return Err(TiffError::invalid_argument(
                "TIFFReadRGBATileExt",
                "Tile coordinate must be a multiple of tile size",
            ));
        }
        Ok((
            self.tile_width.min(self.meta.width - col),
            self.tile_length.min(self.meta.height - row),
        ))
    }

    /// Returns the effective photometric dispatch ID (e.g. `RGB` for JPEG-upsampled YCbCr).
    #[must_use]
    pub fn effective_photometric(&self) -> u16 {
        self.meta.effective_photometric
    }

    /// Decodes RGBA pixels into `raster` using [`DefaultAbgrPut`] (`TIFFRGBAImageGet`).
    ///
    /// Matches LibTIFF `TIFFRGBAImageGet`: returns `Ok(true)` on full success and
    /// also when `stop_on_error == false` recovers from corrupt chunks (check
    /// [`Self::had_nonfatal_error`] to inspect whether non-fatal warnings occurred),
    /// or `Err` on fatal error.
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
        self.had_nonfatal_error = false;
        let Some(win) = WindowGeom::compute(&self.meta, raster, width, height)? else {
            return Ok(true);
        };

        let grid = ChunkGrid::new(self, win)?;
        let chunk_size = if self.is_tiled {
            pipe.tile_size64()?
        } else {
            pipe.strip_size64()?
        };
        let mut reader = ChunkReader::new(
            pipe.tracker_mut(),
            chunk_size,
            self.meta.is_contig,
            self.used_planes(),
        )?;
        let res = self.decode_chunk_grid(pipe, &mut reader, grid, win, raster, sink);
        reader.release(pipe.tracker_mut());
        res?;
        win.flip_horizontal(raster);
        Ok(true)
    }

    /// Restores any temporary codec pseudo-tags mutated during [`Self::begin`] and releases
    /// LUT budget tracked on `pipe`, mirroring `TIFFRGBAImageEnd`.
    pub fn end(mut self, pipe: &mut TiffPipeline) {
        self.restore.restore(pipe);
        if self.tracked_lut_bytes > 0 {
            pipe.tracker_mut().record_free(self.tracked_lut_bytes);
            self.tracked_lut_bytes = 0;
        }
    }

    fn used_planes(&self) -> usize {
        match self.meta.effective_photometric {
            tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK => {
                if self.meta.samplesperpixel >= 2 && self.meta.alpha != AlphaKind::None {
                    2
                } else {
                    1
                }
            }
            tags::PHOTOMETRIC_SEPARATED => 4,
            tags::PHOTOMETRIC_RGB
                if self.meta.samplesperpixel >= 4 && self.meta.alpha != AlphaKind::None =>
            {
                4
            }
            _ => 3,
        }
    }

    fn is_ycbcr_raw(&self) -> bool {
        self.meta.effective_photometric == tags::PHOTOMETRIC_YCBCR
            && self.meta.compression == tags::COMPRESSION_NONE
            && (self.meta.ycbcr_subsampling[0] > 1 || self.meta.ycbcr_subsampling[1] > 1)
    }

    pub(crate) fn compute_source_slice(
        &self,
        chunk_w: u32,
        src_x: u32,
        src_y: u32,
    ) -> TiffResult<SourceSliceSpec> {
        let bps = self.meta.bitspersample as u128;
        let spp = self.meta.samplesperpixel as u128;
        let cw = chunk_w as u128;
        let sx = src_x as u128;
        let sy = src_y as u128;

        if self.meta.effective_photometric == tags::PHOTOMETRIC_YCBCR {
            let hs = self.meta.ycbcr_subsampling[0].max(1) as u128;
            let vs = self.meta.ycbcr_subsampling[1].max(1) as u128;
            let mcu_x_off = (sx % hs) as u8;
            let mcu_y_off = (sy % vs) as u8;
            if self.meta.is_contig {
                let mcu_bytes = hs * vs + 2;
                let mcus_across = cw.div_ceil(hs);
                let band_bytes = mcus_across * mcu_bytes;
                let pos = checked_usize_from_u128((sy / vs) * band_bytes + (sx / hs) * mcu_bytes)?;
                return Ok(SourceSliceSpec {
                    src_offset_bytes: pos,
                    chroma_offset_bytes: 0,
                    src_bit_offset: 0,
                    src_mcu_offset: [mcu_x_off, mcu_y_off],
                });
            }
            let pos_y = checked_usize_from_u128(sy * cw + sx)?;
            let c_stride = cw.div_ceil(hs);
            let pos_c = checked_usize_from_u128((sy / vs) * c_stride + sx / hs)?;
            return Ok(SourceSliceSpec {
                src_offset_bytes: pos_y,
                chroma_offset_bytes: pos_c,
                src_bit_offset: 0,
                src_mcu_offset: [mcu_x_off, mcu_y_off],
            });
        }

        let chan_per_plane = if self.meta.is_contig { spp } else { 1 };
        if bps < 8 {
            let row_bits = cw * bps * chan_per_plane;
            let row_bytes = row_bits.div_ceil(8);
            let x_bits = sx * bps * chan_per_plane;
            let pos = checked_usize_from_u128(sy * row_bytes + x_bits / 8)?;
            return Ok(SourceSliceSpec {
                src_offset_bytes: pos,
                chroma_offset_bytes: 0,
                src_bit_offset: (x_bits % 8) as u8,
                src_mcu_offset: [0, 0],
            });
        }

        let pixel_bytes = chan_per_plane * (bps / 8);
        let row_bytes = cw * pixel_bytes;
        let pos = checked_usize_from_u128(sy * row_bytes + sx * pixel_bytes)?;
        Ok(SourceSliceSpec {
            src_offset_bytes: pos,
            chroma_offset_bytes: 0,
            src_bit_offset: 0,
            src_mcu_offset: [0, 0],
        })
    }

    fn handle_chunk_err(
        &mut self,
        pipe: &TiffPipeline,
        label: &str,
        chunk_idx: u32,
        err: TiffError,
    ) -> TiffResult<()> {
        if self.meta.stop_on_error {
            return Err(err);
        }
        emit_chunk_warning(pipe, label, chunk_idx, &err);
        self.had_nonfatal_error = true;
        Ok(())
    }

    fn dispatch_put(
        &self,
        reader: &ChunkReader,
        raster: &mut [u32],
        rect: PutRect,
        win_ctx: (u32, u32, SourceSliceSpec, OrientFlip),
        sink: &mut dyn RgbaPutSink,
    ) -> TiffResult<()> {
        let (source_row, raster_row, spec, flip) = win_ctx;
        let ctx = PutContext {
            meta: &self.meta,
            luts: &self.luts,
            src_offset_bytes: spec.src_offset_bytes,
            src_bit_offset: spec.src_bit_offset,
            src_mcu_offset: spec.src_mcu_offset,
            source_row,
            raster_row,
            effective_photometric: self.meta.effective_photometric,
            effective_bps: self.meta.bitspersample,
            effective_spp: self.meta.samplesperpixel,
            flip,
        };
        match reader {
            ChunkReader::Contig { buf, len } => {
                let cp = slice_from(buf, *len, spec.src_offset_bytes);
                sink.put_contig(&ctx, raster, rect, cp)
            }
            ChunkReader::Separate { bufs, lens } => {
                let planes = match self.meta.effective_photometric {
                    tags::PHOTOMETRIC_MINISWHITE | tags::PHOTOMETRIC_MINISBLACK => {
                        let p0 = slice_from(&bufs[0], lens[0], spec.src_offset_bytes);
                        let pa = if bufs.len() >= 2 && self.meta.alpha != AlphaKind::None {
                            slice_from(&bufs[1], lens[1], spec.src_offset_bytes)
                        } else {
                            &[]
                        };
                        SeparatePlanes {
                            p0,
                            p1: p0,
                            p2: p0,
                            p3: pa,
                        }
                    }
                    tags::PHOTOMETRIC_YCBCR => {
                        let p0 = slice_from(&bufs[0], lens[0], spec.src_offset_bytes);
                        let p1 = bufs
                            .get(1)
                            .map_or(&[][..], |b| slice_from(b, lens[1], spec.chroma_offset_bytes));
                        let p2 = bufs
                            .get(2)
                            .map_or(&[][..], |b| slice_from(b, lens[2], spec.chroma_offset_bytes));
                        SeparatePlanes {
                            p0,
                            p1,
                            p2,
                            p3: &[],
                        }
                    }
                    _ => SeparatePlanes {
                        p0: bufs
                            .first()
                            .map_or(&[][..], |b| slice_from(b, lens[0], spec.src_offset_bytes)),
                        p1: bufs
                            .get(1)
                            .map_or(&[][..], |b| slice_from(b, lens[1], spec.src_offset_bytes)),
                        p2: bufs
                            .get(2)
                            .map_or(&[][..], |b| slice_from(b, lens[2], spec.src_offset_bytes)),
                        p3: bufs
                            .get(3)
                            .map_or(&[][..], |b| slice_from(b, lens[3], spec.src_offset_bytes)),
                    },
                };
                sink.put_separate(&ctx, raster, rect, planes)
            }
        }
    }

    fn decode_chunk_grid(
        &mut self,
        pipe: &mut TiffPipeline,
        reader: &mut ChunkReader,
        grid: ChunkGrid,
        win: WindowGeom,
        raster: &mut [u32],
        sink: &mut dyn RgbaPutSink,
    ) -> TiffResult<()> {
        let ycbcr_raw = self.is_ycbcr_raw();
        let label = grid.chunk_label();
        let win_r_end = win.row_start + win.valid_h;
        let win_c_end = win.col_start + win.valid_w;

        for cy in grid.cy_start..=grid.cy_end {
            let chunk_r0 = checked_u32_mul(cy, grid.chunk_h)?;
            let r0 = chunk_r0.max(win.row_start);
            let r1 = chunk_r0.saturating_add(grid.chunk_h).min(win_r_end);
            let h = r1 - r0;
            let src_y = r0 - chunk_r0;
            let dy = r0 - win.row_start;
            let row_base_idx = checked_u32_mul(cy, grid.chunks_across)?;

            for cx in grid.cx_start..=grid.cx_end {
                let chunk_idx = checked_u32_add(row_base_idx, cx)?;
                if let Err(e) = reader.read_chunk(pipe, grid, chunk_idx, ycbcr_raw, self.fill_order) {
                    self.handle_chunk_err(pipe, label, chunk_idx, e)?;
                }

                let chunk_c0 = checked_u32_mul(cx, grid.chunk_w)?;
                let c0 = chunk_c0.max(win.col_start);
                let c1 = chunk_c0.saturating_add(grid.chunk_w).min(win_c_end);
                let w = c1 - c0;
                let src_x = c0 - chunk_c0;
                let fromskew = i64::from(grid.chunk_w) - i64::from(w);
                let (rect, source_row, raster_row) =
                    win.make_rect_and_rows(dy, c0 - win.col_start, w, h, fromskew);
                let spec = self.compute_source_slice(grid.chunk_w, src_x, src_y)?;
                if let Err(e) = self.dispatch_put(
                    reader,
                    raster,
                    rect,
                    (source_row, raster_row, spec, win.flip),
                    sink,
                ) {
                    self.handle_chunk_err(pipe, label, chunk_idx, e)?;
                }
            }
        }
        Ok(())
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
    let mut img = RgbaImage::begin(pipe, stop_on_error)?;
    img.set_req_orientation(orientation);
    let res = img.get(pipe, raster, width, height);
    img.end(pipe);
    res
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
    read_rgba_strip_oriented(pipe, row, raster, Orientation::BotLeft, stop_on_error)
}

/// Decodes a single strip starting at `row` with a custom target [`Orientation`].
pub fn read_rgba_strip_oriented(
    pipe: &mut TiffPipeline,
    row: u32,
    raster: &mut [u32],
    orientation: Orientation,
    stop_on_error: bool,
) -> TiffResult<bool> {
    if pipe.doc().is_tiled() {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBAStripExt",
            "Can't use read_rgba_strip with tiled file",
        ));
    }
    let mut img = RgbaImage::begin(pipe, stop_on_error)?;
    let width = img.meta.width;
    let res = (|| -> TiffResult<bool> {
        let rows_to_read = img.strip_rows(pipe, row)?;
        let row_off = checked_i32_offset(row, "TIFFReadRGBAStripExt")?;
        img.set_req_orientation(orientation);
        img.set_row_offset(row_off);
        img.get(pipe, raster, width, rows_to_read)
    })();
    img.end(pipe);
    res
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
    read_rgba_tile_oriented(pipe, col, row, raster, Orientation::BotLeft, stop_on_error)
}

/// Decodes a single tile at `(col, row)` with a custom target [`Orientation`].
pub fn read_rgba_tile_oriented(
    pipe: &mut TiffPipeline,
    col: u32,
    row: u32,
    raster: &mut [u32],
    orientation: Orientation,
    stop_on_error: bool,
) -> TiffResult<bool> {
    if !pipe.doc().is_tiled() {
        return Err(TiffError::invalid_argument(
            "TIFFReadRGBATileExt",
            "Can't use read_rgba_tile with stripped file",
        ));
    }
    let mut img = RgbaImage::begin(pipe, stop_on_error)?;
    let res = (|| -> TiffResult<bool> {
        let _ = img.tile_extent(pipe, col, row)?;
        let (tw, tl) = img.tile_size();
        let tile_pixels = checked_usize_mul(tw as usize, tl as usize, "TIFFReadRGBATileExt")?;
        if raster.len() < tile_pixels {
            return Err(TiffError::invalid_argument(
                "TIFFReadRGBATileExt",
                "Raster buffer length smaller than tile dimensions",
            ));
        }
        let col_off = checked_i32_offset(col, "TIFFReadRGBATileExt")?;
        let row_off = checked_i32_offset(row, "TIFFReadRGBATileExt")?;
        raster[..tile_pixels].fill(0);
        img.set_req_orientation(orientation);
        img.set_col_offset(col_off);
        img.set_row_offset(row_off);
        img.get(pipe, raster, tw, tl)
    })();
    img.end(pipe);
    res
}

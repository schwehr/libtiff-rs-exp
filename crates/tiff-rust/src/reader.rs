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

//! High-level safe TIFF reader ([`TiffReader`] / [`TiffDecoder`]).

use std::borrow::Cow;
use std::path::Path;

use tiff_codecs::TiffPipeline;
use tiff_core::alloc::{AllocTracker, OpenOptions};
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags;
use tiff_io::field::FieldRegistry;
use tiff_io::geometry::ImageGeometry;
use tiff_io::header::Endian;
use tiff_io::stream::{FileIo, MemoryIo, OpenAccess, TiffIo};
use tiff_io::tag_value::TagValue;
use tiff_rgba::{
    read_rgba_strip_ext, read_rgba_tile_ext, rgba_image_ok, rgba_image_ok_with_mode, Orientation,
    RgbaDecodeMode, RgbaImage,
};

use crate::metadata::{
    extract_subifd_offsets, first_u16_defaulted, ContigImageLayout, DirectoryInfo, GeoTiffTags,
};
use crate::types::{
    open_pipeline, Compression, Photometric, PlanarConfig, Predictor, RgbaBuffer, SampleFormat,
    TiffFormat, TiffOpenConfig,
};

#[cfg(test)]
#[path = "reader_tests.rs"]
mod reader_tests;

/// Ergonomic safe reader for TIFF, BigTIFF, and GeoTIFF files and streams.
///
/// # Example
///
/// ```rust
/// use tiff_rust::{TiffReader, TiffWriter};
///
/// let mut w = TiffWriter::to_memory()?;
/// w.configure_image(2, 2, 8, 1)?;
/// w.write_image_bytes(&[10, 20, 30, 40])?;
/// let bytes = w.finish_into_bytes()?;
///
/// let mut r = TiffReader::from_vec(bytes)?;
/// assert_eq!(r.read_image_bytes()?, vec![10, 20, 30, 40]);
/// # Ok::<(), tiff_rust::TiffError>(())
/// ```
pub struct TiffReader {
    pipe: TiffPipeline,
    stop_on_error: bool,
}

/// Alias for [`TiffReader`].
pub type TiffDecoder = TiffReader;

fn alloc_tracked_bytes(options: &OpenOptions, len: usize, module: &str) -> TiffResult<Vec<u8>> {
    let signed =
        isize::try_from(len).map_err(|_| TiffError::integer_overflow(module.to_owned()))?;
    let mut tracker = AllocTracker::new(options);
    tracker.alloc_bytes(signed, module)
}

fn alloc_u32_raster(
    options: &OpenOptions,
    width: u32,
    height: u32,
    module: &str,
) -> TiffResult<Vec<u32>> {
    let pixels = (width as usize) * (height as usize);
    let byte_len = pixels
        .checked_mul(std::mem::size_of::<u32>())
        .ok_or_else(|| TiffError::integer_overflow(module.to_owned()))?;
    let mut tracker = AllocTracker::new(options);
    tracker.check_limit(byte_len, module)?;
    let mut out = Vec::new();
    tracker.try_reserve_vec(&mut out, pixels, module)?;
    out.resize(pixels, 0);
    Ok(out)
}

impl TiffReader {
    /// Opens a TIFF file at `path` with default [`TiffOpenConfig`].
    pub fn open(path: impl AsRef<Path>) -> TiffResult<Self> {
        Self::open_with(path, TiffOpenConfig::default())
    }

    /// Opens a TIFF file at `path` with an explicit [`TiffOpenConfig`].
    pub fn open_with(
        path: impl AsRef<Path>,
        config: impl AsRef<TiffOpenConfig>,
    ) -> TiffResult<Self> {
        Self::open_with_inner(path.as_ref(), config.as_ref())
    }

    fn open_with_inner(path_ref: &Path, cfg: &TiffOpenConfig) -> TiffResult<Self> {
        let io = FileIo::open(path_ref, OpenAccess::Read)?;
        let name = path_ref.to_string_lossy();
        let mode = cfg.mode_string("r");
        let pipe = open_pipeline(Box::new(io), &name, &mode, cfg)?;
        Ok(Self {
            pipe,
            stop_on_error: cfg.stop_on_error(),
        })
    }

    /// Opens a TIFF stream from an in-memory byte slice (copied into a read-only buffer).
    pub fn from_bytes(bytes: &[u8]) -> TiffResult<Self> {
        Self::from_bytes_with(bytes, TiffOpenConfig::default())
    }

    /// Opens a TIFF stream from an in-memory byte slice using `config`.
    pub fn from_bytes_with(bytes: &[u8], config: impl AsRef<TiffOpenConfig>) -> TiffResult<Self> {
        Self::from_vec_with_inner(bytes.to_vec(), config.as_ref())
    }

    /// Opens a TIFF stream from an owned `Vec<u8>` without copying.
    pub fn from_vec(bytes: Vec<u8>) -> TiffResult<Self> {
        Self::from_vec_with(bytes, TiffOpenConfig::default())
    }

    /// Opens a TIFF stream from an owned `Vec<u8>` using `config`.
    pub fn from_vec_with(bytes: Vec<u8>, config: impl AsRef<TiffOpenConfig>) -> TiffResult<Self> {
        Self::from_vec_with_inner(bytes, config.as_ref())
    }

    fn from_vec_with_inner(bytes: Vec<u8>, cfg: &TiffOpenConfig) -> TiffResult<Self> {
        let io = MemoryIo::read_only(bytes, "<memory>");
        Self::from_io_with_inner(Box::new(io), cfg)
    }

    /// Opens a TIFF stream from a boxed [`TiffIo`] implementation.
    pub fn from_io(io: Box<dyn TiffIo>) -> TiffResult<Self> {
        Self::from_io_with(io, TiffOpenConfig::default())
    }

    /// Opens a TIFF stream from a boxed [`TiffIo`] implementation using `config`.
    pub fn from_io_with(
        io: Box<dyn TiffIo>,
        config: impl AsRef<TiffOpenConfig>,
    ) -> TiffResult<Self> {
        Self::from_io_with_inner(io, config.as_ref())
    }

    fn from_io_with_inner(io: Box<dyn TiffIo>, cfg: &TiffOpenConfig) -> TiffResult<Self> {
        let mode = cfg.mode_string("r");
        let pipe = open_pipeline(io, "<stream>", &mode, cfg)?;
        Ok(Self {
            pipe,
            stop_on_error: cfg.stop_on_error(),
        })
    }

    /// Returns whether RGBA decoding aborts on the first corrupt strip or tile.
    #[must_use]
    pub const fn stop_on_error(&self) -> bool {
        self.stop_on_error
    }

    /// Configures whether RGBA decoding aborts on the first corrupt strip or tile.
    pub fn set_stop_on_error(&mut self, stop: bool) {
        self.stop_on_error = stop;
    }

    /// Builder-style setter for [`Self::set_stop_on_error`].
    #[must_use]
    pub fn with_stop_on_error(mut self, stop: bool) -> Self {
        self.stop_on_error = stop;
        self
    }

    /// Returns a shared reference to the underlying [`TiffPipeline`].
    #[must_use]
    pub const fn pipeline(&self) -> &TiffPipeline {
        &self.pipe
    }

    /// Returns a mutable reference to the underlying [`TiffPipeline`].
    pub fn pipeline_mut(&mut self) -> &mut TiffPipeline {
        &mut self.pipe
    }

    /// Returns the container format ([`TiffFormat::Classic`] or [`TiffFormat::BigTiff`]).
    #[must_use]
    pub const fn format(&self) -> TiffFormat {
        if self.pipe.doc().is_big_tiff() {
            TiffFormat::BigTiff
        } else {
            TiffFormat::Classic
        }
    }

    /// Returns the stream byte order ([`Endian::Little`] or [`Endian::Big`]).
    #[must_use]
    pub const fn endian(&self) -> Endian {
        self.pipe.doc().header().endian
    }

    /// Returns `true` if the stream uses 64-bit BigTIFF offsets.
    #[must_use]
    pub const fn is_big_tiff(&self) -> bool {
        self.pipe.doc().is_big_tiff()
    }

    /// Returns `true` if the stream is big-endian (`MM`).
    #[must_use]
    pub const fn is_big_endian(&self) -> bool {
        self.pipe.doc().is_big_endian()
    }

    /// Returns the total number of directories in the main IFD chain.
    pub fn directory_count(&mut self) -> TiffResult<u32> {
        self.pipe.doc_mut()?.number_of_directories()
    }

    /// Returns the zero-based index of the current directory (or `u32::MAX` for custom IFDs).
    #[must_use]
    pub const fn current_directory(&self) -> u32 {
        self.pipe.doc().current_directory()
    }

    /// Returns the file byte offset of the current directory.
    #[must_use]
    pub const fn current_dir_offset(&self) -> u64 {
        self.pipe.doc().current_dir_offset()
    }

    /// Returns `true` if the current directory has no subsequent sibling IFD.
    #[must_use]
    pub const fn last_directory(&self) -> bool {
        self.pipe.doc().last_directory()
    }

    /// Advances to the next directory in the active chain, returning `false` at the end.
    pub fn next_directory(&mut self) -> TiffResult<bool> {
        self.pipe.read_directory()
    }

    /// Jumps to zero-based main-chain directory `idx`, returning `false` if out of range.
    pub fn seek_directory(&mut self, idx: u32) -> TiffResult<bool> {
        self.pipe.set_directory(idx)
    }

    /// Reads an EXIF private directory at byte `offset`.
    pub fn read_exif_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.pipe.doc_mut()?.read_exif_directory(offset)
    }

    /// Reads a GPS private directory at byte `offset`.
    pub fn read_gps_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.pipe.doc_mut()?.read_gps_directory(offset)
    }

    /// Reads a custom private directory at byte `offset` using `registry`.
    pub fn read_custom_directory(
        &mut self,
        offset: u64,
        registry: &FieldRegistry,
    ) -> TiffResult<()> {
        self.pipe.doc_mut()?.read_custom_directory(offset, registry)
    }

    /// Loads an arbitrary IFD or `SubIFD` at byte `offset`.
    pub fn set_sub_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.pipe.set_sub_directory(offset)
    }

    /// Returns child `SubIFD` offsets listed in `TIFFTAG_SUBIFD` of the current directory.
    #[must_use]
    pub fn subifd_offsets(&self) -> Vec<u64> {
        extract_subifd_offsets(&self.pipe)
    }

    /// Returns the linked EXIF IFD offset (`TIFFTAG_EXIFIFD`), if present.
    #[must_use]
    pub fn exif_ifd_offset(&self) -> Option<u64> {
        self.tag(tags::TIFFTAG_EXIFIFD).and_then(|v| v.as_u64())
    }

    /// Returns the linked GPS IFD offset (`TIFFTAG_GPSIFD`), if present.
    #[must_use]
    pub fn gps_ifd_offset(&self) -> Option<u64> {
        self.tag(tags::TIFFTAG_GPSIFD).and_then(|v| v.as_u64())
    }

    /// Returns the image width in pixels (`ImageWidth`, tag 256).
    pub fn width(&self) -> TiffResult<u32> {
        self.tag(tags::TIFFTAG_IMAGEWIDTH)
            .and_then(|v| v.as_u32())
            .ok_or(TiffError::MissingTag {
                tag: tags::TIFFTAG_IMAGEWIDTH,
                name: "ImageWidth".into(),
            })
    }

    /// Returns the image height in pixels (`ImageLength`, tag 257).
    pub fn height(&self) -> TiffResult<u32> {
        self.tag(tags::TIFFTAG_IMAGELENGTH)
            .and_then(|v| v.as_u32())
            .ok_or(TiffError::MissingTag {
                tag: tags::TIFFTAG_IMAGELENGTH,
                name: "ImageLength".into(),
            })
    }

    /// Returns bits per sample (`BitsPerSample`, defaulting to `1`).
    #[must_use]
    pub fn bits_per_sample(&self) -> u16 {
        first_u16_defaulted(&self.pipe, tags::TIFFTAG_BITSPERSAMPLE, 1)
    }

    /// Returns samples per pixel (`SamplesPerPixel`, defaulting to `1`).
    #[must_use]
    pub fn samples_per_pixel(&self) -> u16 {
        first_u16_defaulted(&self.pipe, tags::TIFFTAG_SAMPLESPERPIXEL, 1)
    }

    /// Returns the active [`Compression`] scheme (defaulting to [`Compression::None`]).
    #[must_use]
    pub fn compression(&self) -> Compression {
        Compression::from_u16(first_u16_defaulted(
            &self.pipe,
            tags::TIFFTAG_COMPRESSION,
            tags::COMPRESSION_NONE,
        ))
    }

    /// Returns the [`Photometric`] interpretation (`PhotometricInterpretation`, tag 262).
    pub fn photometric(&self) -> TiffResult<Photometric> {
        self.tag(tags::TIFFTAG_PHOTOMETRIC)
            .and_then(|v| v.as_u16())
            .map(Photometric::from_u16)
            .ok_or(TiffError::MissingTag {
                tag: tags::TIFFTAG_PHOTOMETRIC,
                name: "PhotometricInterpretation".into(),
            })
    }

    /// Returns the [`PlanarConfig`] (defaulting to [`PlanarConfig::Contig`]).
    pub fn planar_config(&self) -> TiffResult<PlanarConfig> {
        PlanarConfig::try_from(first_u16_defaulted(
            &self.pipe,
            tags::TIFFTAG_PLANARCONFIG,
            tags::PLANARCONFIG_CONTIG,
        ))
    }

    /// Returns the [`SampleFormat`] (defaulting to [`SampleFormat::Uint`]).
    #[must_use]
    pub fn sample_format(&self) -> SampleFormat {
        SampleFormat::from_u16(first_u16_defaulted(
            &self.pipe,
            tags::TIFFTAG_SAMPLEFORMAT,
            tags::SAMPLEFORMAT_UINT,
        ))
    }

    /// Returns the [`Predictor`] (defaulting to [`Predictor::None`]).
    pub fn predictor(&self) -> TiffResult<Predictor> {
        Predictor::try_from(first_u16_defaulted(
            &self.pipe,
            tags::TIFFTAG_PREDICTOR,
            tags::PREDICTOR_NONE,
        ))
    }

    /// Returns the [`Orientation`] (defaulting to [`Orientation::TopLeft`]).
    pub fn orientation(&self) -> TiffResult<Orientation> {
        let raw = first_u16_defaulted(
            &self.pipe,
            tags::TIFFTAG_ORIENTATION,
            tags::ORIENTATION_TOPLEFT,
        );
        Orientation::from_u16(raw).ok_or_else(|| TiffError::InvalidTagValue {
            tag: tags::TIFFTAG_ORIENTATION,
            message: format!("Invalid Orientation {raw}"),
        })
    }

    /// Returns `true` if the current directory uses tiled storage.
    #[must_use]
    pub const fn is_tiled(&self) -> bool {
        self.pipe.doc().is_tiled()
    }

    /// Returns `(tile_width, tile_length)` if the current directory is tiled.
    #[must_use]
    pub fn tile_size(&self) -> Option<(u32, u32)> {
        if !self.is_tiled() {
            return None;
        }
        match (
            self.tag(tags::TIFFTAG_TILEWIDTH).and_then(|v| v.as_u32()),
            self.tag(tags::TIFFTAG_TILELENGTH).and_then(|v| v.as_u32()),
        ) {
            (Some(tw), Some(tl)) => Some((tw, tl)),
            _ => None,
        }
    }

    /// Returns `RowsPerStrip` (defaulting to `u32::MAX`).
    #[must_use]
    pub fn rows_per_strip(&self) -> u32 {
        self.tag_defaulted(tags::TIFFTAG_ROWSPERSTRIP)
            .and_then(|v| v.as_u32())
            .unwrap_or(u32::MAX)
    }

    /// Returns total strip count in the current directory.
    pub fn number_of_strips(&self) -> TiffResult<u32> {
        self.pipe.number_of_strips()
    }

    /// Returns total tile count in the current directory.
    pub fn number_of_tiles(&self) -> TiffResult<u32> {
        self.pipe.number_of_tiles()
    }

    /// Returns uncompressed scanline byte size.
    pub fn scanline_size(&self) -> TiffResult<u64> {
        self.pipe.scanline_size64()
    }

    /// Returns uncompressed nominal strip byte size.
    pub fn strip_size(&self) -> TiffResult<u64> {
        self.pipe.strip_size64()
    }

    /// Returns uncompressed tile byte size.
    pub fn tile_size_bytes(&self) -> TiffResult<u64> {
        self.pipe.tile_size64()
    }

    /// Returns the raw [`TagValue`] for `id` if explicitly present in the current directory.
    #[must_use]
    pub fn tag(&self, id: u32) -> Option<Cow<'_, TagValue>> {
        self.pipe.get_field(id)
    }

    /// Returns the [`TagValue`] for `id` or its TIFF specification default.
    #[must_use]
    pub fn tag_defaulted(&self, id: u32) -> Option<Cow<'_, TagValue>> {
        self.pipe.get_field_defaulted(id)
    }

    /// Computes [`ImageGeometry`] for the current directory.
    pub fn geometry(&self) -> TiffResult<ImageGeometry> {
        self.pipe.doc().geometry()
    }

    /// Captures a [`DirectoryInfo`] snapshot of the current directory.
    pub fn directory_info(&self) -> TiffResult<DirectoryInfo> {
        DirectoryInfo::from_pipeline(&self.pipe)
    }

    /// Extracts all GeoTIFF and GDAL tags present in the current directory.
    #[must_use]
    pub fn geotiff_tags(&self) -> GeoTiffTags {
        GeoTiffTags::from_pipeline(&self.pipe)
    }

    /// Reads and decodes scanline `(row, sample)` into `buf`, returning bytes written.
    pub fn read_scanline(&mut self, row: u32, sample: u16, buf: &mut [u8]) -> TiffResult<usize> {
        self.pipe.read_scanline(row, sample, buf)
    }

    /// Reads and decodes strip `strip` into `buf`, returning bytes written.
    pub fn read_strip(&mut self, strip: u32, buf: &mut [u8]) -> TiffResult<usize> {
        self.pipe.read_encoded_strip(strip, buf)
    }

    /// Reads and decodes linear tile `tile` into `buf`, returning bytes written.
    pub fn read_tile(&mut self, tile: u32, buf: &mut [u8]) -> TiffResult<usize> {
        self.pipe.read_encoded_tile(tile, buf)
    }

    /// Reads and decodes the tile covering spatial pixel `(x, y, z, sample)` into `buf`.
    pub fn read_tile_at(
        &mut self,
        x: u32,
        y: u32,
        z: u32,
        sample: u16,
        buf: &mut [u8],
    ) -> TiffResult<usize> {
        self.pipe.read_tile(x, y, z, sample, buf)
    }

    /// Reads raw compressed bytes of strip `strip` into `buf`.
    pub fn read_raw_strip(&mut self, strip: u32, buf: &mut [u8]) -> TiffResult<usize> {
        self.pipe.read_raw_strip(strip, buf)
    }

    /// Reads raw compressed bytes of tile `tile` into `buf`.
    pub fn read_raw_tile(&mut self, tile: u32, buf: &mut [u8]) -> TiffResult<usize> {
        self.pipe.read_raw_tile(tile, buf)
    }

    /// Decodes the entire contiguous or single-plane image of the current directory into a tight
    /// top-to-bottom row-major `Vec<u8>`.
    pub fn read_image_bytes(&mut self) -> TiffResult<Vec<u8>> {
        const MOD: &str = "TiffReader::read_image_bytes";
        let layout = ContigImageLayout::from_pipeline(&self.pipe, MOD)?;
        let opts = self.pipe.doc().options().clone();
        let mut out = alloc_tracked_bytes(&opts, layout.total_bytes, MOD)?;

        if !layout.is_tiled {
            let n_strips = self.pipe.number_of_strips()?;
            let mut pos = 0usize;
            for strip in 0..n_strips {
                let n = self.pipe.read_encoded_strip(strip, &mut out[pos..])?;
                pos += n;
            }
            return Ok(out);
        }

        let (tiles_across, tiles_down) = layout.tile_grid();
        let mut tile_buf = alloc_tracked_bytes(&opts, layout.tile_total_bytes, MOD)?;
        for ty in 0..tiles_down {
            for tx in 0..tiles_across {
                let tile = ty * tiles_across + tx;
                self.pipe.read_encoded_tile(tile, &mut tile_buf)?;
                let (img_col_byte, valid_row_bytes, y0, valid_h) = layout.tile_copy_bounds(tx, ty);
                for r in 0..valid_h {
                    let src_off = r * layout.tile_row_bytes;
                    let dst_off = (y0 + r) * layout.row_bytes + img_col_byte;
                    out[dst_off..dst_off + valid_row_bytes]
                        .copy_from_slice(&tile_buf[src_off..src_off + valid_row_bytes]);
                }
            }
        }
        Ok(out)
    }

    /// Checks whether the current directory can be decoded to RGBA under strict LibTIFF rules.
    pub fn rgba_ok(&self) -> TiffResult<()> {
        rgba_image_ok(&self.pipe).map_err(TiffError::Unsupported)
    }

    /// Checks whether the current directory can be decoded to RGBA under `mode`.
    pub fn rgba_ok_with_mode(&self, mode: RgbaDecodeMode) -> TiffResult<()> {
        rgba_image_ok_with_mode(&self.pipe, mode).map_err(TiffError::Unsupported)
    }

    fn read_rgba_inner(
        &mut self,
        orientation: Orientation,
        mode: RgbaDecodeMode,
    ) -> TiffResult<(RgbaBuffer, bool)> {
        let mut img = RgbaImage::begin_with_mode(&mut self.pipe, self.stop_on_error, mode)?;
        let width = img.meta().width;
        let height = img.meta().height;
        let mut pixels = match alloc_u32_raster(
            self.pipe.doc().options(),
            width,
            height,
            "TiffReader::read_rgba",
        ) {
            Ok(p) => p,
            Err(e) => {
                img.end(&mut self.pipe);
                return Err(e);
            }
        };
        img.set_req_orientation(orientation);
        let res = img.get(&mut self.pipe, &mut pixels, width, height);
        let clean = !img.had_nonfatal_error();
        img.end(&mut self.pipe);
        res?;
        Ok((
            RgbaBuffer {
                width,
                height,
                pixels,
            },
            clean,
        ))
    }

    /// Decodes the current directory into an [`RgbaBuffer`] in [`Orientation::TopLeft`] visual
    /// order, honoring [`Self::stop_on_error`].
    pub fn read_rgba(&mut self) -> TiffResult<RgbaBuffer> {
        self.read_rgba_oriented(Orientation::TopLeft)
    }

    /// Decodes the current directory into an [`RgbaBuffer`] using the requested destination
    /// [`Orientation`], honoring [`Self::stop_on_error`].
    pub fn read_rgba_oriented(&mut self, orientation: Orientation) -> TiffResult<RgbaBuffer> {
        self.read_rgba_inner(orientation, RgbaDecodeMode::LibTiff)
            .map(|(buf, _)| buf)
    }

    /// Decodes the current directory into an [`RgbaBuffer`] using explicit [`Orientation`] and
    /// [`RgbaDecodeMode`].
    pub fn read_rgba_with_mode(
        &mut self,
        orientation: Orientation,
        mode: RgbaDecodeMode,
    ) -> TiffResult<RgbaBuffer> {
        self.read_rgba_inner(orientation, mode).map(|(buf, _)| buf)
    }

    /// Decodes the current directory into `(RgbaBuffer, clean)` where `clean` is `false` if
    /// `stop_on_error == false` and a corrupt chunk warning occurred.
    pub fn read_rgba_status(&mut self, orientation: Orientation) -> TiffResult<(RgbaBuffer, bool)> {
        self.read_rgba_inner(orientation, RgbaDecodeMode::LibTiff)
    }

    /// Decodes the single RGBA strip starting at `row`, honoring [`Self::stop_on_error`].
    pub fn read_rgba_strip(&mut self, row: u32) -> TiffResult<RgbaBuffer> {
        const MOD: &str = "TiffReader::read_rgba_strip";
        if self.is_tiled() {
            return Err(TiffError::invalid_argument(
                MOD,
                "Can't use read_rgba_strip with tiled file in %s",
            ));
        }
        let width = self.width()?;
        let height = self.height()?;
        if row >= height {
            return Err(TiffError::invalid_argument(
                MOD,
                "Strip row out of range in %s",
            ));
        }
        let rps = self.rows_per_strip().min(height).max(1);
        let rows_to_read = rps.min(height - row);
        let mut pixels = alloc_u32_raster(self.pipe.doc().options(), width, rows_to_read, MOD)?;
        read_rgba_strip_ext(&mut self.pipe, row, &mut pixels, self.stop_on_error)?;
        Ok(RgbaBuffer {
            width,
            height: rows_to_read,
            pixels,
        })
    }

    /// Decodes the single RGBA tile at pixel origin `(col, row)`, honoring [`Self::stop_on_error`].
    pub fn read_rgba_tile(&mut self, col: u32, row: u32) -> TiffResult<RgbaBuffer> {
        const MOD: &str = "TiffReader::read_rgba_tile";
        let Some((tw, tl)) = self.tile_size() else {
            return Err(TiffError::invalid_argument(
                MOD,
                "Can't use read_rgba_tile with stripped file in %s",
            ));
        };
        let mut pixels = alloc_u32_raster(self.pipe.doc().options(), tw, tl, MOD)?;
        read_rgba_tile_ext(&mut self.pipe, col, row, &mut pixels, self.stop_on_error)?;
        Ok(RgbaBuffer {
            width: tw,
            height: tl,
            pixels,
        })
    }
}

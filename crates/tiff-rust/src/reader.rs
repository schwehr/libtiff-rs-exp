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
use tiff_core::error::{TiffError, TiffResult};
use tiff_core::tags;
use tiff_io::field::FieldRegistry;
use tiff_io::geometry::ImageGeometry;
use tiff_io::header::Endian;
use tiff_io::stream::{FileIo, MemoryIo, OpenAccess, TiffIo};
use tiff_io::tag_value::TagValue;
use tiff_rgba::{rgba_image_ok, rgba_image_ok_with_mode, Orientation, RgbaDecodeMode, RgbaImage};

use crate::metadata::{
    decode_bits_per_sample, decode_compression, decode_exif_offset, decode_format,
    decode_gps_offset, decode_height, decode_orientation, decode_photometric, decode_planar_config,
    decode_predictor, decode_rows_per_strip, decode_sample_format, decode_samples_per_pixel,
    decode_tile_size, decode_width, extract_subifd_offsets, DirectoryInfo, GeoTiffTags,
    ImageByteLayout,
};
use crate::types::{
    checked_usize, open_pipeline, with_tracked_buf, with_tracked_scratch, Compression, Photometric,
    PlanarConfig, Predictor, RgbaBuffer, SampleFormat, TiffFormat, TiffOpenConfig,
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

enum RgbaRegion {
    Full,
    Strip { row: u32 },
    Tile { col: u32, row: u32 },
}

fn checked_i32_coord(val: u32, module: &str) -> TiffResult<i32> {
    i32::try_from(val).map_err(|_| TiffError::integer_overflow(module.to_owned()))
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
        decode_format(&self.pipe)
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
        decode_exif_offset(&self.pipe)
    }

    /// Returns the linked GPS IFD offset (`TIFFTAG_GPSIFD`), if present.
    #[must_use]
    pub fn gps_ifd_offset(&self) -> Option<u64> {
        decode_gps_offset(&self.pipe)
    }

    /// Returns the image width in pixels (`ImageWidth`, tag 256).
    pub fn width(&self) -> TiffResult<u32> {
        decode_width(&self.pipe).ok_or(TiffError::MissingTag {
            tag: tags::TIFFTAG_IMAGEWIDTH,
            name: "ImageWidth".into(),
        })
    }

    /// Returns the image height in pixels (`ImageLength`, tag 257).
    pub fn height(&self) -> TiffResult<u32> {
        decode_height(&self.pipe).ok_or(TiffError::MissingTag {
            tag: tags::TIFFTAG_IMAGELENGTH,
            name: "ImageLength".into(),
        })
    }

    /// Returns bits per sample (`BitsPerSample`, defaulting to `1`).
    #[must_use]
    pub fn bits_per_sample(&self) -> u16 {
        decode_bits_per_sample(&self.pipe)
    }

    /// Returns samples per pixel (`SamplesPerPixel`, defaulting to `1`).
    #[must_use]
    pub fn samples_per_pixel(&self) -> u16 {
        decode_samples_per_pixel(&self.pipe)
    }

    /// Returns the active [`Compression`] scheme (defaulting to [`Compression::None`]).
    #[must_use]
    pub fn compression(&self) -> Compression {
        decode_compression(&self.pipe)
    }

    /// Returns the [`Photometric`] interpretation (`PhotometricInterpretation`, tag 262).
    pub fn photometric(&self) -> TiffResult<Photometric> {
        decode_photometric(&self.pipe).ok_or(TiffError::MissingTag {
            tag: tags::TIFFTAG_PHOTOMETRIC,
            name: "PhotometricInterpretation".into(),
        })
    }

    /// Returns the [`PlanarConfig`] (defaulting to [`PlanarConfig::Contig`]).
    #[must_use]
    pub fn planar_config(&self) -> PlanarConfig {
        decode_planar_config(&self.pipe)
    }

    /// Returns the [`SampleFormat`] (defaulting to [`SampleFormat::Uint`]).
    #[must_use]
    pub fn sample_format(&self) -> SampleFormat {
        decode_sample_format(&self.pipe)
    }

    /// Returns the [`Predictor`] (defaulting to [`Predictor::None`]).
    #[must_use]
    pub fn predictor(&self) -> Predictor {
        decode_predictor(&self.pipe)
    }

    /// Returns the [`Orientation`] (defaulting to [`Orientation::TopLeft`]).
    pub fn orientation(&self) -> TiffResult<Orientation> {
        decode_orientation(&self.pipe)
    }

    /// Returns `true` if the current directory uses tiled storage.
    #[must_use]
    pub const fn is_tiled(&self) -> bool {
        self.pipe.doc().is_tiled()
    }

    /// Returns `(tile_width, tile_length)` if the current directory is tiled.
    #[must_use]
    pub fn tile_size(&self) -> Option<(u32, u32)> {
        decode_tile_size(&self.pipe)
    }

    /// Returns `RowsPerStrip` (defaulting to `u32::MAX`).
    #[must_use]
    pub fn rows_per_strip(&self) -> u32 {
        decode_rows_per_strip(&self.pipe)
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

    /// Decodes the entire image of the current directory into a top-to-bottom row-major `Vec<u8>`.
    ///
    /// For [`PlanarConfig::Contig`] images, bytes are tightly packed in `row_bytes * height` order.
    /// For [`PlanarConfig::Separate`] images, planes are concatenated in plane-major order
    /// (`plane0 | plane1 | ...`).
    pub fn read_image_bytes(&mut self) -> TiffResult<Vec<u8>> {
        const MOD: &str = "TiffReader::read_image_bytes";
        let layout = ImageByteLayout::from_pipeline(&self.pipe, MOD)?;
        let (out, ()) = with_tracked_buf(&mut self.pipe, layout.total_bytes, MOD, |pipe, out| {
            if !layout.is_tiled {
                for plane in 0..layout.planes {
                    for strip_in_plane in 0..layout.strips_per_plane {
                        let (strip, pos, chunk_len) = layout.strip_params(plane, strip_in_plane);
                        pipe.read_encoded_strip(strip, &mut out[pos..pos + chunk_len])?;
                    }
                }
                return Ok(());
            }

            with_tracked_scratch(pipe, layout.tile_total_bytes, MOD, |pipe, tile_buf| {
                for plane in 0..layout.planes {
                    let plane_off = layout.plane_offset(plane);
                    for ty in 0..layout.tiles_down {
                        for tx in 0..layout.tiles_across {
                            let tile = layout.tile_index(plane, tx, ty);
                            pipe.read_encoded_tile(tile, tile_buf)?;
                            let bounds = layout.tile_copy_bounds(tx, ty);
                            for r in 0..bounds.valid_h {
                                let src_off = r * layout.tile_row_bytes;
                                let dst_off = plane_off
                                    + (bounds.y0 + r) * layout.row_bytes
                                    + bounds.img_col_byte;
                                out[dst_off..dst_off + bounds.valid_row_bytes].copy_from_slice(
                                    &tile_buf[src_off..src_off + bounds.valid_row_bytes],
                                );
                            }
                        }
                    }
                }
                Ok(())
            })
        })?;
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

    fn read_rgba_region(
        &mut self,
        region: RgbaRegion,
        orientation: Orientation,
        mode: RgbaDecodeMode,
        module: &'static str,
    ) -> TiffResult<RgbaBuffer> {
        match region {
            RgbaRegion::Strip { .. } if self.is_tiled() => {
                return Err(TiffError::invalid_argument(
                    module,
                    "Can't use read_rgba_strip with a tiled file",
                ));
            }
            RgbaRegion::Tile { .. } if !self.is_tiled() => {
                return Err(TiffError::invalid_argument(
                    module,
                    "Can't use read_rgba_tile with a stripped file",
                ));
            }
            _ => {}
        }

        let mut img = RgbaImage::begin_with_mode(&mut self.pipe, self.stop_on_error, mode)?;
        let res = (|| -> TiffResult<RgbaBuffer> {
            let (col_off, row_off, width, height) = match region {
                RgbaRegion::Full => (0i32, 0i32, img.meta().width, img.meta().height),
                RgbaRegion::Strip { row } => {
                    let rows = img.strip_rows(&self.pipe, row)?;
                    (0, checked_i32_coord(row, module)?, img.meta().width, rows)
                }
                RgbaRegion::Tile { col, row } => {
                    let (valid_w, valid_h) = img.tile_extent(&self.pipe, col, row)?;
                    (
                        checked_i32_coord(col, module)?,
                        checked_i32_coord(row, module)?,
                        valid_w,
                        valid_h,
                    )
                }
            };
            let pixel_count = checked_usize(u64::from(width) * u64::from(height), module)?;
            img.set_req_orientation(orientation);
            img.set_col_offset(col_off);
            img.set_row_offset(row_off);
            let (pixels, _) =
                with_tracked_buf(&mut self.pipe, pixel_count, module, |pipe, buf| {
                    img.get(pipe, buf, width, height)
                })?;
            Ok(RgbaBuffer {
                width,
                height,
                valid_width: width,
                valid_height: height,
                orientation,
                clean: !img.had_nonfatal_error(),
                pixels,
            })
        })();
        img.end(&mut self.pipe);
        res
    }

    /// Decodes the current directory into an [`RgbaBuffer`] in [`Orientation::TopLeft`] visual
    /// order, honoring [`Self::stop_on_error`].
    pub fn read_rgba(&mut self) -> TiffResult<RgbaBuffer> {
        self.read_rgba_oriented(Orientation::TopLeft)
    }

    /// Decodes the current directory into an [`RgbaBuffer`] using the requested destination
    /// [`Orientation`], honoring [`Self::stop_on_error`].
    pub fn read_rgba_oriented(&mut self, orientation: Orientation) -> TiffResult<RgbaBuffer> {
        self.read_rgba_region(
            RgbaRegion::Full,
            orientation,
            RgbaDecodeMode::LibTiff,
            "TiffReader::read_rgba_oriented",
        )
    }

    /// Decodes the current directory into an [`RgbaBuffer`] using explicit [`Orientation`] and
    /// [`RgbaDecodeMode`].
    pub fn read_rgba_with_mode(
        &mut self,
        orientation: Orientation,
        mode: RgbaDecodeMode,
    ) -> TiffResult<RgbaBuffer> {
        self.read_rgba_region(
            RgbaRegion::Full,
            orientation,
            mode,
            "TiffReader::read_rgba_with_mode",
        )
    }

    /// Decodes the current directory into `(RgbaBuffer, clean)` where `clean` is `false` if
    /// `stop_on_error == false` and a corrupt chunk warning occurred.
    pub fn read_rgba_status(&mut self, orientation: Orientation) -> TiffResult<(RgbaBuffer, bool)> {
        let buf = self.read_rgba_region(
            RgbaRegion::Full,
            orientation,
            RgbaDecodeMode::LibTiff,
            "TiffReader::read_rgba_status",
        )?;
        let clean = buf.clean;
        Ok((buf, clean))
    }

    /// Decodes the single RGBA strip starting at `row` in [`Orientation::TopLeft`] order,
    /// cropped strictly to `(width x valid_rows)` on edge strips and honoring [`Self::stop_on_error`].
    pub fn read_rgba_strip(&mut self, row: u32) -> TiffResult<RgbaBuffer> {
        self.read_rgba_strip_oriented(row, Orientation::TopLeft)
    }

    /// Decodes the single RGBA strip starting at `row` with the requested target [`Orientation`],
    /// cropped strictly to `(width x valid_rows)`.
    pub fn read_rgba_strip_oriented(
        &mut self,
        row: u32,
        orientation: Orientation,
    ) -> TiffResult<RgbaBuffer> {
        self.read_rgba_region(
            RgbaRegion::Strip { row },
            orientation,
            RgbaDecodeMode::LibTiff,
            "TiffReader::read_rgba_strip",
        )
    }

    /// Decodes the single RGBA tile at pixel origin `(col, row)` in [`Orientation::TopLeft`]
    /// order, cropped strictly to `(valid_w x valid_h)` on edge tiles and honoring
    /// [`Self::stop_on_error`].
    pub fn read_rgba_tile(&mut self, col: u32, row: u32) -> TiffResult<RgbaBuffer> {
        self.read_rgba_tile_oriented(col, row, Orientation::TopLeft)
    }

    /// Decodes the single RGBA tile at pixel origin `(col, row)` with the requested target
    /// [`Orientation`], cropped strictly to `(valid_w x valid_h)`.
    pub fn read_rgba_tile_oriented(
        &mut self,
        col: u32,
        row: u32,
        orientation: Orientation,
    ) -> TiffResult<RgbaBuffer> {
        self.read_rgba_region(
            RgbaRegion::Tile { col, row },
            orientation,
            RgbaDecodeMode::LibTiff,
            "TiffReader::read_rgba_tile",
        )
    }
}

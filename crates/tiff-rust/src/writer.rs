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

//! High-level safe TIFF writer ([`TiffWriter`] / [`TiffEncoder`]).

use std::borrow::Cow;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use tiff_codecs::TiffPipeline;
use tiff_core::error::{DiagArg, Diagnostic, TiffError, TiffResult};
use tiff_core::tags;
use tiff_io::directory::TiffDocument;
use tiff_io::field::FieldRegistry;
use tiff_io::stream::{FileIo, MemoryIo, OpenAccess, TiffIo};
use tiff_io::tag_value::TagValue;
use tiff_rgba::Orientation;

use crate::metadata::{ContigImageLayout, GeoTiffTags};
use crate::types::{
    open_pipeline, Compression, Photometric, PlanarConfig, Predictor, SampleFormat, TiffFormat,
    TiffOpenConfig,
};

#[cfg(test)]
#[path = "writer_tests.rs"]
mod writer_tests;

#[derive(Clone)]
struct SharedMemoryIo(Arc<Mutex<MemoryIo>>);

impl SharedMemoryIo {
    fn new() -> (Self, Arc<Mutex<MemoryIo>>) {
        let inner = Arc::new(Mutex::new(MemoryIo::new("<memory>")));
        (Self(Arc::clone(&inner)), inner)
    }
}

impl TiffIo for SharedMemoryIo {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> TiffResult<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read_at(offset, buf)
    }

    fn write_at(&mut self, offset: u64, buf: &[u8]) -> TiffResult<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_at(offset, buf)
    }

    fn size(&mut self) -> TiffResult<u64> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).size()
    }

    fn flush(&mut self) -> TiffResult<()> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .flush()
    }

    fn seek_end(&mut self) -> TiffResult<u64> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .seek_end()
    }
}

/// Ergonomic safe writer for TIFF, BigTIFF, COG, and GeoTIFF files and streams.
///
/// # Example
///
/// ```rust
/// use tiff_rust::{Compression, TiffReader, TiffWriter};
///
/// let mut w = TiffWriter::to_memory()?;
/// w.configure_image(2, 2, 8, 1)?
///     .set_compression(Compression::PackBits)?;
/// w.write_image_bytes(&[1, 2, 3, 4])?;
/// let bytes = w.finish_into_bytes()?;
///
/// let mut r = TiffReader::from_vec(bytes)?;
/// assert_eq!(r.compression(), Compression::PackBits);
/// assert_eq!(r.read_image_bytes()?, vec![1, 2, 3, 4]);
/// # Ok::<(), tiff_rust::TiffError>(())
/// ```
pub struct TiffWriter {
    pipe: TiffPipeline,
    memory_sink: Option<Arc<Mutex<MemoryIo>>>,
}

/// Alias for [`TiffWriter`].
pub type TiffEncoder = TiffWriter;

impl TiffWriter {
    /// Creates or truncates a Classic TIFF file at `path`.
    pub fn create(path: impl AsRef<Path>) -> TiffResult<Self> {
        Self::create_with(path, TiffOpenConfig::default())
    }

    /// Creates or truncates a BigTIFF file at `path`.
    pub fn create_bigtiff(path: impl AsRef<Path>) -> TiffResult<Self> {
        Self::create_with(path, TiffOpenConfig::new().with_format(TiffFormat::BigTiff))
    }

    /// Opens an existing TIFF file at `path` for read-write/in-place modification (`"r+"`).
    pub fn open_rw(path: impl AsRef<Path>) -> TiffResult<Self> {
        Self::open_rw_with(path, TiffOpenConfig::default())
    }

    /// Opens an existing TIFF file at `path` in `"r+"` mode with explicit [`TiffOpenConfig`].
    pub fn open_rw_with(
        path: impl AsRef<Path>,
        config: impl AsRef<TiffOpenConfig>,
    ) -> TiffResult<Self> {
        Self::open_file_with(path.as_ref(), OpenAccess::ReadWrite, "r+", config.as_ref())
    }

    /// Creates or truncates a TIFF file at `path` using [`TiffOpenConfig`].
    pub fn create_with(
        path: impl AsRef<Path>,
        config: impl AsRef<TiffOpenConfig>,
    ) -> TiffResult<Self> {
        Self::open_file_with(
            path.as_ref(),
            OpenAccess::WriteTruncate,
            "w",
            config.as_ref(),
        )
    }

    fn open_file_with(
        path_ref: &Path,
        access: OpenAccess,
        base_mode: &str,
        cfg: &TiffOpenConfig,
    ) -> TiffResult<Self> {
        let io = FileIo::open(path_ref, access)?;
        let name = path_ref.to_string_lossy();
        let mode = cfg.mode_string(base_mode);
        let pipe = open_pipeline(Box::new(io), &name, &mode, cfg)?;
        Ok(Self {
            pipe,
            memory_sink: None,
        })
    }

    /// Creates an in-memory Classic TIFF writer whose bytes can be extracted via
    /// [`Self::finish_into_bytes`].
    pub fn to_memory() -> TiffResult<Self> {
        Self::to_memory_with(TiffOpenConfig::default())
    }

    /// Creates an in-memory BigTIFF writer whose bytes can be extracted via
    /// [`Self::finish_into_bytes`].
    pub fn to_memory_bigtiff() -> TiffResult<Self> {
        Self::to_memory_with(TiffOpenConfig::new().with_format(TiffFormat::BigTiff))
    }

    /// Creates an in-memory TIFF writer configured with [`TiffOpenConfig`].
    pub fn to_memory_with(config: impl AsRef<TiffOpenConfig>) -> TiffResult<Self> {
        Self::to_memory_with_inner(config.as_ref())
    }

    fn to_memory_with_inner(cfg: &TiffOpenConfig) -> TiffResult<Self> {
        let (shared, sink) = SharedMemoryIo::new();
        let mode = cfg.mode_string("w");
        let pipe = open_pipeline(Box::new(shared), "<memory>", &mode, cfg)?;
        Ok(Self {
            pipe,
            memory_sink: Some(sink),
        })
    }

    /// Creates or opens a TIFF writer over a boxed [`TiffIo`] stream with an explicit LibTIFF
    /// `mode` string (such as `"w"`, `"w8l"`, `"wl"`, `"wb"`, `"r+"`, or `"a"`).
    pub fn from_io(io: Box<dyn TiffIo>, mode: &str) -> TiffResult<Self> {
        Self::from_io_with(io, mode, TiffOpenConfig::default())
    }

    /// Creates or opens a TIFF writer over a boxed [`TiffIo`] stream with `mode` and
    /// [`TiffOpenConfig`].
    pub fn from_io_with(
        io: Box<dyn TiffIo>,
        mode: &str,
        config: impl AsRef<TiffOpenConfig>,
    ) -> TiffResult<Self> {
        Self::from_io_with_inner(io, mode, config.as_ref())
    }

    fn from_io_with_inner(
        io: Box<dyn TiffIo>,
        mode: &str,
        cfg: &TiffOpenConfig,
    ) -> TiffResult<Self> {
        let pipe = open_pipeline(io, "<stream>", mode, cfg)?;
        Ok(Self {
            pipe,
            memory_sink: None,
        })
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

    fn set_fields(&mut self, fields: [(u32, TagValue); 5]) -> TiffResult<()> {
        for (tag, val) in fields {
            self.pipe.set_field(tag, val)?;
        }
        Ok(())
    }

    /// Configures core image dimensions, sample bit depth, sample count, and default
    /// [`Photometric`] (`MinIsBlack` for 1 channel, `Rgb` for 3+ channels) + [`PlanarConfig::Contig`].
    pub fn configure_image(
        &mut self,
        width: u32,
        height: u32,
        bits_per_sample: u16,
        samples_per_pixel: u16,
    ) -> TiffResult<&mut Self> {
        if width == 0 || height == 0 || bits_per_sample == 0 || samples_per_pixel == 0 {
            return Err(TiffError::invalid_argument(
                "TiffWriter::configure_image",
                "Image dimensions, bit depth, and samples per pixel must be non-zero in %s",
            ));
        }
        self.set_fields([
            (tags::TIFFTAG_IMAGEWIDTH, TagValue::Long(vec![width])),
            (tags::TIFFTAG_IMAGELENGTH, TagValue::Long(vec![height])),
            (
                tags::TIFFTAG_BITSPERSAMPLE,
                TagValue::Short(vec![bits_per_sample]),
            ),
            (
                tags::TIFFTAG_SAMPLESPERPIXEL,
                TagValue::Short(vec![samples_per_pixel]),
            ),
            (
                tags::TIFFTAG_PLANARCONFIG,
                TagValue::Short(vec![tags::PLANARCONFIG_CONTIG]),
            ),
        ])?;
        let default_photo = if samples_per_pixel >= 3 {
            Photometric::Rgb
        } else {
            Photometric::MinIsBlack
        };
        self.set_photometric(default_photo)
    }

    /// Sets [`Compression`] (`TIFFTAG_COMPRESSION`). Call before codec-specific tags such as
    /// [`Self::set_predictor`].
    pub fn set_compression(&mut self, compression: Compression) -> TiffResult<&mut Self> {
        self.pipe.set_field(
            tags::TIFFTAG_COMPRESSION,
            TagValue::Short(vec![compression.as_u16()]),
        )?;
        Ok(self)
    }

    /// Sets [`Photometric`] interpretation (`TIFFTAG_PHOTOMETRIC`).
    pub fn set_photometric(&mut self, photometric: Photometric) -> TiffResult<&mut Self> {
        self.pipe.set_field(
            tags::TIFFTAG_PHOTOMETRIC,
            TagValue::Short(vec![photometric.as_u16()]),
        )?;
        Ok(self)
    }

    /// Sets [`PlanarConfig`] (`TIFFTAG_PLANARCONFIG`).
    pub fn set_planar_config(&mut self, planar: PlanarConfig) -> TiffResult<&mut Self> {
        self.pipe.set_field(
            tags::TIFFTAG_PLANARCONFIG,
            TagValue::Short(vec![planar.as_u16()]),
        )?;
        Ok(self)
    }

    /// Sets [`Predictor`] (`TIFFTAG_PREDICTOR`). Note that a predictor-capable [`Compression`]
    /// must be selected first.
    pub fn set_predictor(&mut self, predictor: Predictor) -> TiffResult<&mut Self> {
        self.pipe.set_field(
            tags::TIFFTAG_PREDICTOR,
            TagValue::Short(vec![predictor.as_u16()]),
        )?;
        Ok(self)
    }

    /// Sets [`SampleFormat`] (`TIFFTAG_SAMPLEFORMAT`).
    pub fn set_sample_format(&mut self, format: SampleFormat) -> TiffResult<&mut Self> {
        self.pipe.set_field(
            tags::TIFFTAG_SAMPLEFORMAT,
            TagValue::Short(vec![format.as_u16()]),
        )?;
        Ok(self)
    }

    /// Sets `RowsPerStrip` (`TIFFTAG_ROWSPERSTRIP`), clearing any prior tile dimensions.
    pub fn set_rows_per_strip(&mut self, rows: u32) -> TiffResult<&mut Self> {
        if rows == 0 {
            return Err(TiffError::invalid_argument(
                "TiffWriter::set_rows_per_strip",
                "RowsPerStrip must be non-zero in %s",
            ));
        }
        let _ = self.pipe.unset_field(tags::TIFFTAG_TILEWIDTH);
        let _ = self.pipe.unset_field(tags::TIFFTAG_TILELENGTH);
        self.pipe
            .set_field(tags::TIFFTAG_ROWSPERSTRIP, TagValue::Long(vec![rows]))?;
        Ok(self)
    }

    /// Sets tile width and length (`TileWidth`, `TileLength`), clearing any prior `RowsPerStrip`.
    pub fn set_tile_dimensions(&mut self, width: u32, length: u32) -> TiffResult<&mut Self> {
        if width == 0 || length == 0 {
            return Err(TiffError::invalid_argument(
                "TiffWriter::set_tile_dimensions",
                "Tile dimensions must be non-zero in %s",
            ));
        }
        let _ = self.pipe.unset_field(tags::TIFFTAG_ROWSPERSTRIP);
        for (tag, val) in [
            (tags::TIFFTAG_TILEWIDTH, width),
            (tags::TIFFTAG_TILELENGTH, length),
        ] {
            self.pipe.set_field(tag, TagValue::Long(vec![val]))?;
        }
        Ok(self)
    }

    /// Sets [`Orientation`] (`TIFFTAG_ORIENTATION`).
    pub fn set_orientation(&mut self, orientation: Orientation) -> TiffResult<&mut Self> {
        self.pipe.set_field(
            tags::TIFFTAG_ORIENTATION,
            TagValue::Short(vec![orientation.as_u16()]),
        )?;
        Ok(self)
    }

    /// Writes all populated GeoTIFF and GDAL tags from `tags` into the current directory.
    pub fn set_geotiff_tags(&mut self, geo_tags: &GeoTiffTags) -> TiffResult<&mut Self> {
        geo_tags.apply_to_pipeline(&mut self.pipe)?;
        Ok(self)
    }

    /// Sets an arbitrary TIFF tag or codec pseudo-tag on the current directory.
    pub fn set_tag(&mut self, tag: u32, val: TagValue) -> TiffResult<&mut Self> {
        self.pipe.set_field(tag, val)?;
        Ok(self)
    }

    /// Removes `tag` from the current directory, returning `true` if it was present.
    pub fn unset_tag(&mut self, tag: u32) -> bool {
        self.pipe.unset_field(tag)
    }

    /// Reserves `count` child `SubIFD` slots on the current directory (`TIFFTAG_SUBIFD`).
    ///
    /// After writing the parent directory via [`Self::write_directory`], the next `count`
    /// `write_directory()` calls automatically emit child SubIFDs and patch their offsets into
    /// this parent directory before resuming the main IFD chain.
    pub fn create_subifds(&mut self, count: u16) -> TiffResult<&mut Self> {
        if count == 0 {
            return Err(TiffError::invalid_argument(
                "TiffWriter::create_subifds",
                "SubIFD count must be non-zero in %s",
            ));
        }
        self.pipe.set_field(
            tags::TIFFTAG_SUBIFD,
            TagValue::Ifd8(vec![0; usize::from(count)]),
        )?;
        Ok(self)
    }

    /// Links an EXIF private IFD byte offset via `TIFFTAG_EXIFIFD`.
    pub fn set_exif_ifd_offset(&mut self, offset: u64) -> TiffResult<&mut Self> {
        self.set_tag(tags::TIFFTAG_EXIFIFD, TagValue::Long8(vec![offset]))
    }

    /// Links a GPS private IFD byte offset via `TIFFTAG_GPSIFD`.
    pub fn set_gps_ifd_offset(&mut self, offset: u64) -> TiffResult<&mut Self> {
        self.set_tag(tags::TIFFTAG_GPSIFD, TagValue::Long8(vec![offset]))
    }

    /// Flushes data and writes the active IFD (`TIFFWriteDirectory`), resetting state for the next IFD.
    pub fn write_directory(&mut self) -> TiffResult<()> {
        self.pipe.write_directory()
    }

    /// Flushes data and writes/updates the active IFD without clearing it (`TIFFCheckpointDirectory`).
    pub fn checkpoint_directory(&mut self) -> TiffResult<()> {
        self.pipe.checkpoint_directory()
    }

    /// Flushes data and rewrites the active main-chain IFD (`TIFFRewriteDirectory`).
    pub fn rewrite_directory(&mut self) -> TiffResult<()> {
        self.pipe.rewrite_directory()
    }

    /// Rewrites a single existing tag on disk for the current directory (`_TIFFRewriteField`).
    pub fn rewrite_field(&mut self, tag: u32, val: TagValue) -> TiffResult<()> {
        self.pipe.doc_mut()?.rewrite_field(tag, val)
    }

    /// Unlinks the 1-based directory `dirnum` from the main IFD chain (`TIFFUnlinkDirectory`).
    pub fn unlink_directory(&mut self, dirnum: u32) -> TiffResult<()> {
        self.pipe.doc_mut()?.unlink_directory(dirnum)
    }

    fn with_doc_reset(
        &mut self,
        f: impl FnOnce(&mut TiffDocument) -> TiffResult<()>,
    ) -> TiffResult<&mut Self> {
        let doc = self.pipe.doc_mut()?;
        f(doc)?;
        Ok(self)
    }

    /// Resets the active directory to a fresh blank main directory (`TIFFCreateDirectory`).
    pub fn create_directory(&mut self) -> TiffResult<&mut Self> {
        self.with_doc_reset(TiffDocument::create_directory)
    }

    /// Initializes a blank EXIF private directory for writing (`TIFFCreateEXIFDirectory`).
    pub fn create_exif_directory(&mut self) -> TiffResult<&mut Self> {
        self.with_doc_reset(TiffDocument::create_exif_directory)
    }

    /// Initializes a blank GPS private directory for writing (`TIFFCreateGPSDirectory`).
    pub fn create_gps_directory(&mut self) -> TiffResult<&mut Self> {
        self.with_doc_reset(TiffDocument::create_gps_directory)
    }

    /// Initializes a blank custom private directory backed by `registry`.
    pub fn create_custom_directory(&mut self, registry: &FieldRegistry) -> TiffResult<&mut Self> {
        self.with_doc_reset(|doc| doc.create_custom_directory(registry))
    }

    /// Serializes the active EXIF/GPS/custom directory at EOF, returning its byte offset.
    pub fn write_custom_directory(&mut self) -> TiffResult<u64> {
        self.pipe.doc_mut()?.write_custom_directory()
    }

    /// Enables COG deferred strile placeholder writing on the current directory.
    pub fn defer_strile_array_writing(&mut self) -> TiffResult<&mut Self> {
        self.pipe.defer_strile_array_writing()?;
        Ok(self)
    }

    /// Flushes buffered data and writes/patches deferred strile arrays onto disk.
    pub fn force_strile_array_writing(&mut self) -> TiffResult<()> {
        self.pipe.force_strile_array_writing()
    }

    /// Jumps to zero-based main-chain directory `idx` (useful in `"r+"` read-write mode).
    pub fn seek_directory(&mut self, idx: u32) -> TiffResult<bool> {
        self.pipe.set_directory(idx)
    }

    /// Advances to the next directory in `"r+"` read-write mode.
    pub fn next_directory(&mut self) -> TiffResult<bool> {
        self.pipe.read_directory()
    }

    /// Loads an arbitrary IFD or `SubIFD` at `offset` in `"r+"` mode.
    pub fn set_sub_directory(&mut self, offset: u64) -> TiffResult<()> {
        self.pipe.set_sub_directory(offset)
    }

    /// Returns total directory count in the main IFD chain.
    pub fn directory_count(&mut self) -> TiffResult<u32> {
        self.pipe.doc_mut()?.number_of_directories()
    }

    /// Returns the zero-based current directory index.
    #[must_use]
    pub const fn current_directory(&self) -> u32 {
        self.pipe.doc().current_directory()
    }

    /// Returns the current directory byte offset (`0` if not yet written).
    #[must_use]
    pub const fn current_dir_offset(&self) -> u64 {
        self.pipe.doc().current_dir_offset()
    }

    /// Retrieves an explicitly set tag value from the current directory.
    #[must_use]
    pub fn tag(&self, id: u32) -> Option<Cow<'_, TagValue>> {
        self.pipe.get_field(id)
    }

    /// Retrieves a tag value or its TIFF default from the current directory.
    #[must_use]
    pub fn tag_defaulted(&self, id: u32) -> Option<Cow<'_, TagValue>> {
        self.pipe.get_field_defaulted(id)
    }

    /// Encodes and writes one scanline `(row, sample)`.
    pub fn write_scanline(&mut self, row: u32, sample: u16, buf: &[u8]) -> TiffResult<()> {
        self.pipe.write_scanline(row, sample, buf)
    }

    /// Encodes and writes strip `strip`.
    pub fn write_strip(&mut self, strip: u32, buf: &[u8]) -> TiffResult<()> {
        self.pipe.write_encoded_strip(strip, buf)
    }

    /// Encodes and writes linear tile `tile`.
    pub fn write_tile(&mut self, tile: u32, buf: &[u8]) -> TiffResult<()> {
        self.pipe.write_encoded_tile(tile, buf)
    }

    /// Encodes and writes the tile covering spatial pixel `(x, y, z, sample)`.
    pub fn write_tile_at(
        &mut self,
        x: u32,
        y: u32,
        z: u32,
        sample: u16,
        buf: &[u8],
    ) -> TiffResult<()> {
        self.pipe.write_tile(x, y, z, sample, buf)
    }

    /// Writes pre-compressed raw bytes directly for strip `strip`.
    pub fn write_raw_strip(&mut self, strip: u32, data: &[u8]) -> TiffResult<()> {
        self.pipe.write_raw_strip(strip, data)
    }

    /// Writes pre-compressed raw bytes directly for tile `tile`.
    pub fn write_raw_tile(&mut self, tile: u32, data: &[u8]) -> TiffResult<()> {
        self.pipe.write_raw_tile(tile, data)
    }

    /// Splits a contiguous or single-plane row-major image buffer `buf` into strips or tiles and
    /// writes every chunk for the current directory.
    pub fn write_image_bytes(&mut self, buf: &[u8]) -> TiffResult<()> {
        const MOD: &str = "TiffWriter::write_image_bytes";
        let layout = ContigImageLayout::from_pipeline(&self.pipe, MOD)?;
        if buf.len() != layout.total_bytes {
            return Err(TiffError::Diagnostic(Diagnostic::error(
                MOD,
                "Buffer size %lu does not match expected %lu bytes",
                vec![
                    DiagArg::U64(buf.len() as u64),
                    DiagArg::U64(layout.total_bytes as u64),
                ],
            )));
        }

        if !layout.is_tiled {
            let n_strips = self.pipe.number_of_strips()?;
            let mut pos = 0usize;
            for strip in 0..n_strips {
                let start_row = strip.saturating_mul(layout.rows_per_strip);
                let rows = layout
                    .height
                    .saturating_sub(start_row)
                    .min(layout.rows_per_strip);
                let chunk_len = (rows as usize) * layout.row_bytes;
                self.pipe
                    .write_encoded_strip(strip, &buf[pos..pos + chunk_len])?;
                pos += chunk_len;
            }
            return Ok(());
        }

        let (tiles_across, tiles_down) = layout.tile_grid();
        let mut tile_buf = vec![0u8; layout.tile_total_bytes];
        for ty in 0..tiles_down {
            for tx in 0..tiles_across {
                let tile = ty * tiles_across + tx;
                tile_buf.fill(0);
                let (img_col_byte, valid_row_bytes, y0, valid_h) = layout.tile_copy_bounds(tx, ty);
                for r in 0..valid_h {
                    let src_off = (y0 + r) * layout.row_bytes + img_col_byte;
                    let dst_off = r * layout.tile_row_bytes;
                    tile_buf[dst_off..dst_off + valid_row_bytes]
                        .copy_from_slice(&buf[src_off..src_off + valid_row_bytes]);
                }
                self.pipe.write_encoded_tile(tile, &tile_buf)?;
            }
        }
        Ok(())
    }

    /// Flushes any dirty directory metadata and underlying I/O buffers and finishes writing.
    pub fn finish(mut self) -> TiffResult<()> {
        self.pipe.flush()
    }

    /// Flushes all pending directories/data and extracts the encoded TIFF bytes from an in-memory
    /// writer created with [`Self::to_memory`], [`Self::to_memory_bigtiff`], or
    /// [`Self::to_memory_with`].
    pub fn finish_into_bytes(mut self) -> TiffResult<Vec<u8>> {
        let Some(sink) = self.memory_sink.take() else {
            return Err(TiffError::invalid_argument(
                "TiffWriter::finish_into_bytes",
                "Writer was not created with TiffWriter::to_memory in %s",
            ));
        };
        self.pipe.flush()?;
        drop(self.pipe);
        let mem = std::mem::replace(
            &mut *sink.lock().unwrap_or_else(PoisonError::into_inner),
            MemoryIo::new(""),
        );
        Ok(mem.into_vec())
    }
}

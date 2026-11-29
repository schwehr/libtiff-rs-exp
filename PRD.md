# Product Requirements Document (PRD): `libtiff-rs`

## 1. Purpose and Scope
`libtiff-rs` is a clean-room, memory-safe Rust implementation of the Tagged Image File Format (TIFF) library designed to serve as a full **API and ABI drop-in replacement** for upstream LibTIFF 4.7.2 (`libtiff.so.6`, `libtiff.a`, `libtiffxx.so.6`, and C/C++ headers `tiff.h`, `tiffconf.h`, `tiffio.h`, `tiffio.hxx`, `tiffvers.h`) while also exposing an idiomatic, safe Rust API (`tiff-rust`).

## 2. Licensing Requirements
- **License**: Exact LibTIFF permissive license (Sam Leffler / Silicon Graphics, Inc.), stored verbatim in [`LICENSE`](LICENSE).
- **Header & Source Hygiene**: All C/C++ headers, Rust source files, and documentation carry compatible copyright/license notices.
- **Dependencies**:
  - Core Rust library uses Rust `std` only (zero external crates.io dependencies) to preserve license clarity and deterministic offline builds.
  - External C/C++ libraries are used **only** for compression codecs and parsers not maintained inside upstream `libtiff`'s core repository (as permitted): `zlib`, `libdeflate`, `libjpeg`, `liblzma`, `libzstd`, `libwebp`, `libLerc`, and `libjbig`.

## 3. Target Standards and Format Compliance
1. **TIFF Revision 6.0**: Classic 32-bit offsets (`magic = 42`), little-endian (`II`) and big-endian (`MM`), strips and tiles, chunky (`PLANARCONFIG_CONTIG`) and planar (`PLANARCONFIG_SEPARATE`), all bit depths (1, 2, 4, 8, 12, 16, 24, 32, 64), `FILLORDER_MSB2LSB` / `LSB2MSB`, all `SampleFormat` values (uint, int, IEEE float including 16/24/32/64-bit, void, complex).
2. **TIFF Supplements & Technical Notes**:
   - PageMaker 6.0 Supplement 1 (`SubIFD` tag 330, `ClipPath` 343–345, `Indexed` 346, `ICCLab`/`ITULab`, `OPI`).
   - Draft TIFF Technical Note #2 (`COMPRESSION_JPEG = 7`, `JPEGTables` tag 347, YCbCr subsampling handling).
   - Photoshop Supplement 2 (`COMPRESSION_ADOBE_DEFLATE = 8`, `ImageSourceData` 37724, CIELab/ICCLab).
   - Adobe Technical Note 3 (`Predictor = 3` IEEE floating-point byte shuffling + horizontal differencing, 16-bit and 24-bit IEEE float samples).
3. **BigTIFF**: 64-bit offsets (`magic = 43`, `offsetsize = 8`), 20-byte IFD entries, `TIFF_LONG8`/`TIFF_SLONG8`/`TIFF_IFD8`, seamless >4 GiB file arithmetic and read/write.
4. **Microsoft MDI**: Recognition of `MDI_LITTLEENDIAN` (`0x5045`) and `MDI_BIGENDIAN` (`0x4550`) magic numbers.
5. **Private & Geospatial Extensions**:
   - EXIF (`TIFFReadEXIFDirectory`, `TIFFCreateEXIFDirectory`, `_TIFFGetExifFields`).
   - GPS (`TIFFReadGPSDirectory`, `TIFFCreateGPSDirectory`, `_TIFFGetGpsFields`).
   - Custom directories (`TIFFCreateCustomDirectory`, `TIFFReadCustomDirectory`, `TIFFWriteCustomDirectory`).
   - GeoTIFF tags (`ModelTiepointTag` 33922, `ModelPixelScaleTag` 33550, `ModelTransformationTag` 34264, `GeoKeyDirectoryTag` 34735, `GeoDoubleParamsTag` 34736, `GeoAsciiParamsTag` 34737), GDAL tags (`GDAL_METADATA` 42112, `GDAL_NODATA` 42113, `RPCCOEFFICIENT` 50844), DNG tags, and arbitrary dynamic tag registration via `TIFFMergeFieldInfo` + `TIFFSetTagExtender` + `TIFFAccessTagMethods`.
   - Cloud Optimized GeoTIFF (COG) features: deferred/forced strile array writing, `TIFFSetWriteOffset`, `TIFFRewriteDirectory`, `TIFFReadFromUserBuffer`, `TIFFGetStrileOffset*`, `TIFFGetStrileByteCount*`, ghost headers, internal tiling, SubIFD/linear pyramids.

## 4. Compression Codecs & Predictors
- **Pure Rust Built-in Codecs**:
  - `COMPRESSION_NONE` (1)
  - `COMPRESSION_CCITTRLE` (2), `COMPRESSION_CCITTFAX3` / `T4` (3), `COMPRESSION_CCITTFAX4` / `T6` (4), `COMPRESSION_CCITTRLEW` (32771)
  - `COMPRESSION_LZW` (5) (including TIFF early-change bit-width rules)
  - `COMPRESSION_NEXT` (32766)
  - `COMPRESSION_PACKBITS` (32773)
  - `COMPRESSION_THUNDERSCAN` (32809)
  - `COMPRESSION_SGILOG` (34676) & `COMPRESSION_SGILOG24` (34677)
- **System C Library Backed Codecs**:
  - `COMPRESSION_DEFLATE` (32946) & `COMPRESSION_ADOBE_DEFLATE` (8) via `libdeflate` and `zlib` (`TIFFTAG_DEFLATE_SUBCODEC`, `TIFFTAG_ZIPQUALITY`)
  - `COMPRESSION_PIXARLOG` (32909) via `zlib`
  - `COMPRESSION_JPEG` (7) & decode-compat `COMPRESSION_OJPEG` (6) via `libjpeg` (with `setjmp`/`longjmp` strictly isolated inside C)
  - `COMPRESSION_LZMA` (34925) via `liblzma`
  - `COMPRESSION_ZSTD` (50000) via `libzstd`
  - `COMPRESSION_WEBP` (50001) via `libwebp`
  - `COMPRESSION_LERC` (34887) via `libLerc` (including additional Deflate/Zstd compression)
  - `COMPRESSION_JBIG` (34661) via `libjbig`
- **Predictors**: `PREDICTOR_NONE` (1), `PREDICTOR_HORIZONTAL` (2), `PREDICTOR_FLOATINGPOINT` (3).
- **Dynamic Custom Codecs**: `TIFFRegisterCODEC`, `TIFFUnRegisterCODEC`, `TIFFFindCODEC`, `TIFFIsCODECConfigured`, `TIFFGetConfiguredCODECs`, `TIFFSetCompressionScheme`.

## 5. C / C++ ABI Drop-In Requirements
1. **Shared & Static Artifacts**:
   - `libtiff.so.6` (`SONAME=libtiff.so.6`) exporting **all 204 symbols** present in `/usr/lib/x86_64-linux-gnu/libtiff.so.6` under the exact GNU symbol version tags (`LIBTIFF_4.0`, `LIBTIFF_4.1`, `LIBTIFF_4.2`, `LIBTIFF_4.3`, `LIBTIFF_4.4`, `LIBTIFF_4.5`, `LIBTIFF_4.6.1`, `LIBTIFF_4.7.1`, `LIBTIFF_4.7.2`), plus `_TIFFcalloc` and the public `LogLuv*`/`LogL*`/`uv_*`/`XYZtoRGB24` helpers declared in `tiffio.h` (`LIBTIFF_4.0`).
   - `libtiff.a` static archive.
   - `libtiffxx.so.6` (`LIBTIFFXX_4.0`) exporting `TIFFStreamOpen(const char*, std::istream*)` and `TIFFStreamOpen(const char*, std::ostream*)`.
   - `libtiff-4.pc` pkg-config metadata and `include/*.h` / `include/tiffio.hxx`.
2. **FFI Safety**:
   - No Rust panics may unwind across `extern "C"` boundaries (`std::panic::catch_unwind` at every entry point).
   - No C `longjmp` may unwind across Rust stack frames (`jpeg_bridge.c` contains all `setjmp`/`longjmp`).
   - C variadics (`TIFFGetField`, `TIFFSetField`, `TIFFError*`, `TIFFWarning*`, `TIFFPrintDirectory`) handled safely in `c_shim/variadic_shim.c` and forwarded to Rust `va_list` / typed bridges.
3. **Version Identification**:
   - `TIFFGetVersion()` preserves upstream compatibility prefix `"LIBTIFF, Version 4.7.2 (libtiff-rs)\nCopyright (c) 1988-1996 Sam Leffler\nCopyright (c) 1991-1996 Silicon Graphics, Inc."`.

## 6. Downstream Consumer Compatibility Requirements
Must work cleanly as a drop-in replacement for all 7 target consumers:
1. **ImageMagick 7.1.2** (`magick`/`convert`/`identify`/`compare`, `coders/tiff.so`): Tested directly against system binaries via `LD_LIBRARY_PATH` / `LD_PRELOAD` (verified via `LD_DEBUG=libs`). Uses `TIFFOpen`, `TIFFClientOpen`, `TIFFGetField*`, `TIFFSetField`, `TIFFReadEncodedStrip`, `TIFFReadScanline`, `TIFFReadTile`, `TIFFReadRGBAImage`, `TIFFWriteScanline`, `TIFFWriteTile`, `TIFFWriteRawStrip`, `TIFFReadEXIFDirectory`, `TIFFReadGPSDirectory`, `TIFFPrintDirectory`, `TIFFSetTagExtender`, `TIFFSetErrorHandler`, `TIFFSetWarningHandler`, `TIFFSwabArrayOfLong`.
2. **libgeotiff 1.7.4** (`libgeotiff.so.5`): Tested by compiling & running a real C test suite linked with `-lgeotiff` and our `libtiff.so.6`. Uses `TIFFSetTagExtender`, `TIFFMergeFieldInfo`, `TIFFOpen*`, `TIFFFdOpen*`, `TIFFClientOpen*`, `TIFFGetField`, `TIFFSetField`, `_TIFFmalloc`/`calloc`/`realloc`/`free`/`memset`/`memcpy`.
3. **GDAL 3.13.2** (`gdalinfo`, `gdal_translate`, `python3 -m osgeo.gdal`): Tested directly against system binaries/Python bindings via `LD_LIBRARY_PATH` / `LD_PRELOAD`. Uses `TIFFOpenOptions*`, `TIFFClientOpenExt`, `TIFFIsBigTIFF`, `TIFFDeferStrileArrayWriting`, `TIFFForceStrileArrayWriting`, `TIFFSetWriteOffset`, `TIFFRewriteDirectory`, `TIFFReadFromUserBuffer`, `TIFFGetStrileOffset*`, `TIFFGetStrileByteCount*`, `TIFFReadRGBAStripExt`, `TIFFReadRGBATileExt`, `TIFFUnsetField`, `TIFFUnlinkDirectory`, `TIFFCreateDirectory`, `TIFFReadEncodedStrip/Tile`, `TIFFWriteEncodedStrip/Tile`, `TIFFWriteRawStrip/Tile`, plus all predictors & codecs (LZW, Deflate, ZSTD, LZMA, JPEG, WebP, LERC, PackBits).
4. **Pillow 13.0.0** (`PIL._imaging`): Tested directly via Python 3 with `LD_PRELOAD`. Verifies `PIL.features.version_codec("libtiff")` reports `(libtiff-rs)`. Uses `TIFFCleanup`, `TIFFClientOpen`, `TIFFFdOpen`, `TIFFFieldDataType/PassCount/WriteCount`, `TIFFFindField`, `TIFFMergeFieldInfo`, `TIFFVSetField`, `TIFFReadEncodedStrip`, `TIFFReadTile`, `TIFFRGBAImageBegin/Get/End/OK`, `TIFFWriteScanline`, `TIFFSetSubDirectory`.
5. **OpenCV (`grfmt_tiff.cpp`)**: Tested via a faithful C++ consumer harness mirroring OpenCV's `TiffDecoder`/`TiffEncoder` symbol usage and workflows (`TIFFOpen`, `TIFFClientOpen`, `TIFFReadEncodedStrip`, `TIFFReadRGBAStrip`, `TIFFReadTile`, `TIFFWriteScanline`, 8U/16U/32F/64F, multi-page, BigTIFF/compression tags).
6. **VisionWorkbench (`DiskImageResourceTIFF.cc`)**: Tested via a faithful C++ consumer harness mirroring tile/strip random-access block I/O, chunky/separate planar configs, predictors 1/2/3, uint8/int16/uint16/int32/float32/float64, BigTIFF, and scoped error handlers.
7. **Leptonica (`src/tiffio.c`)**: Tested via a faithful C consumer harness mirroring `FILE*` and memory-stream `TIFFClientOpen`, 1bpp CCITT Group 3/4/RLE, 2/4/8bpp gray & palette, 24/32bpp RGB/RGBA, multi-page append `"a"`, `TIFFReadScanline`, `TIFFReadRGBAImageOriented`, `TIFFWriteScanline`, resolution tags.
8. **Bonus (`libtiff-tools`)**: `tiffinfo` & `tiffcp` verified with `LD_LIBRARY_PATH`.

## 7. Security, Reliability & Quality Requirements
1. **Memory & Resource Safety**: Enforce `TIFFOpenOptionsSetMaxSingleMemAlloc`, `TIFFOpenOptionsSetMaxCumulatedMemAlloc`, `TIFFGetMaxCompressionRatio` bomb checks, IFD cycle detection, and checked integer arithmetic everywhere. No buffer overflows, OOB reads, or unguarded panics.
2. **Test Coverage Target**: **>= 98.0% line and region coverage** across all library crates (`crates/*/src/**/*.rs`) and C shims (`c_shim/*.c`), gated automatically by [`scripts/coverage.sh`](scripts/coverage.sh).
3. **Bug Tracking**: Every bug, spec gap, ABI mismatch, coverage gap, and review finding is recorded in [`BUGS.md`](BUGS.md) with root cause, fix commit, and regression test verification.
4. **Multi-Model Review Gate**: Every stage (0 through 7) undergoes 4 independent code reviews using:
   - `fable-5.2-high` (Spec Conformance, C ABI/FFI Contract & Downstream Compatibility)
   - `gemini-4-neon-high` (Memory Safety, Security, Integer Overflow, UB & Hardening)
   - `opus-5.5-high` (Architecture, Rust Idioms, Logic Correctness & Edge Cases)
   - `auto` / Gemini Pro Next (Test Coverage >= 98%, Regression Completeness, Performance & License Hygiene)
   *(Note: User approved `opus-5.5-high` as the 4th reviewer because `Gemini Carbon` is unavailable in the environment model list.)*

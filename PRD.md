# Product Requirements Document (PRD): `libtiff-rs`

## 1. Purpose and Scope
`libtiff-rs` is a clean-room, memory-safe Rust implementation of the Tagged Image File Format (TIFF) library designed to serve as a full **API and ABI drop-in replacement** for upstream LibTIFF 4.7.2 (`libtiff.so.6`, `libtiff.a`, `libtiffxx.so.6`, and C/C++ headers `tiff.h`, `tiffconf.h`, `tiffio.h`, `tiffio.hxx`, `tiffvers.h`) while also exposing an idiomatic, safe Rust API (`tiff-rust`).

## 2. Licensing Requirements
- **License**: Exact LibTIFF permissive license (Sam Leffler / Silicon Graphics, Inc.), stored verbatim in [`LICENSE`](LICENSE).
- **Header & Source Hygiene**: All C/C++ headers, C/C++ shims, and Rust source files carry the full 3-paragraph Sam Leffler / SGI copyright and license notice.
- **Dependencies**:
  - Core Rust library uses Rust `std` only (zero external `crates.io` dependencies across all crates, dev-dependencies, and tests).
  - External C/C++ libraries are used **only** for compression codecs and parsers not maintained inside upstream `libtiff`'s core repository (as permitted): `zlib`, `libdeflate`, `libjpeg`, `liblzma`, `libzstd`, `libwebp`, `libLerc`, and (feature-gated `jbig`) `libjbig`.
  - **GPL-2+ Notice (`libjbig`)**: System `libjbig` (`jbigkit`) is licensed under GPL-2+. `libjbig` support is gated behind the `jbig` Cargo feature (enabled by default for full parity with Debian's `/usr/lib/x86_64-linux-gnu/libtiff.so.6`, and cleanly disabled via `--no-default-features` for pure permissive-only builds).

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
  - `COMPRESSION_JPEG` (7) (8-bit, matching system libtiff) & decode-compat `COMPRESSION_OJPEG` (6) via `libjpeg` (with `setjmp`/`longjmp` and `src`/`dest`/`error` managers strictly isolated inside C)
  - `COMPRESSION_LZMA` (34925) via `liblzma`
  - `COMPRESSION_ZSTD` (50000) via `libzstd`
  - `COMPRESSION_WEBP` (50001) via `libwebp`
  - `COMPRESSION_LERC` (34887) via `libLerc` (including additional Deflate/Zstd compression)
  - `COMPRESSION_JBIG` (34661) via `libjbig` (feature-gated `jbig`, enabled by default)
- **Predictors**: `PREDICTOR_NONE` (1), `PREDICTOR_HORIZONTAL` (2), `PREDICTOR_FLOATINGPOINT` (3).
- **Dynamic Custom Codecs**: `TIFFRegisterCODEC`, `TIFFUnRegisterCODEC`, `TIFFFindCODEC`, `TIFFIsCODECConfigured`, `TIFFGetConfiguredCODECs`, `TIFFSetCompressionScheme` (registry bookkeeping; external C `TIFFInitMethod` callbacks cannot access internal Rust private structs).

## 5. C / C++ ABI Drop-In Requirements
1. **Shared & Static Artifacts**:
   - `libtiff.so.6` (`SONAME=libtiff.so.6`) exporting the **exact 204 symbols** present in `/usr/lib/x86_64-linux-gnu/libtiff.so.6` under the exact GNU symbol version tags (`LIBTIFF_4.0`..`LIBTIFF_4.7.2`, including weak `LIBTIFF_4.3`), hardened with Full RELRO (`BIND_NOW`), non-executable stack, and `--no-undefined` (`-Wl,-z,defs`).
   - `libtiff.a` static archive with non-API Rust symbols localized (`objcopy --keep-global-symbols=c_shim/libtiff_static.syms`), exporting the 204 ABI symbols plus the 12 header-declared static helpers (`_TIFFcalloc` and `LogL*`/`LogLuv*`/`uv_*`/`XYZtoRGB24`).
   - `libtiffxx.so.6` (`LIBTIFFXX_4.0`) exporting `TIFFStreamOpen(const char*, std::istream*)` and `TIFFStreamOpen(const char*, std::ostream*)` (using `libstdc++` ABI).
   - `libtiff-4.pc` pkg-config metadata and `include/*.h` / `include/tiffio.hxx` byte-identical to LibTIFF 4.7.2.
2. **FFI Safety & Callback Semantics**:
   - `[profile.release]` uses `panic = "unwind"` (with `rust-version = "1.81"`), and every `extern "C"` Rust entry point uses `std::panic::catch_unwind` plus pointer null-checks so no panic ever unwinds across C frames or aborts host processes.
   - No C `longjmp` may unwind across Rust stack frames (`c_shim/jpeg_bridge.c` contains all `setjmp`/`longjmp`).
   - No C++ exception may unwind across Rust frames (`c_shim/tiffxx.cpp` wraps all `std::istream`/`std::ostream` calls in `try { ... } catch (...)`).
   - Rust never receives a C `va_list` by value: all C variadics (`TIFFGetField`, `TIFFGetFieldDefaulted`, `TIFFSetField`, `TIFFError*`, `TIFFWarning*`, `TIFFPrintDirectory`) and `va_list` dispatchers (`TIFFVGetField*`, `TIFFVSetField`) use `c_shim/variadic_shim.c` with fresh `va_start`/`va_copy`/`va_end` per handler.
   - **GDAL Format-String Compatibility**: Rust errors/warnings emit structured `(module, upstream_fmt_template, args)` through `c_shim/variadic_shim.c` so C handlers receive upstream-compatible `fmt` strings (e.g. `"Unknown field..."`, `"Maximum TIFF file size exceeded"`) rather than `fmt = "%s"`.
   - **Allocator Contract**: `_TIFFmalloc`, `_TIFFcalloc`, `_TIFFrealloc`, `_TIFFfree` delegate to `libc` `malloc`/`calloc`/`realloc`/`free` (`_TIFFmalloc(0)` returns `NULL`); library buffers handed to callers (`TIFFGetConfiguredCODECs`) are `libc`-allocated.
3. **Version Identification**:
   - `TIFFGetVersion()` matches upstream `TIFFLIB_VERSION_STR` (`"LIBTIFF, Version 4.7.2\nCopyright (c) 1988-1996 Sam Leffler\nCopyright (c) 1991-1996 Silicon Graphics, Inc."`) with exact 3-line parity so strict version parsers (including Pillow's `version.split("\n")[0]`) see `"4.7.2"` while drop-in replacement is verified directly via `LD_DEBUG=libs,bindings`.

## 6. Downstream Consumer Compatibility Requirements
Must work cleanly as a drop-in replacement for all 7 target consumers:
1. **ImageMagick 7.1.2** (`magick`/`convert`/`identify`/`compare`, `coders/tiff.so`, 45 versioned imports): Verified directly via `LD_LIBRARY_PATH` / `LD_PRELOAD` and `LD_DEBUG=libs`.
2. **libgeotiff 1.7.4** (`libgeotiff.so.5`, 16 versioned imports): Verified by compiling & running a C suite linked against `-lgeotiff` and our `libtiff.so.6`.
3. **GDAL 3.13.2** (`gdalinfo`, `gdal_translate`, `python3 -m osgeo.gdal`, `libgdal.so.39`, 65 versioned imports): Verified directly via `LD_LIBRARY_PATH` / `LD_PRELOAD` (including GTiff, BigTIFF, COG, GeoKeys, `GDAL_METADATA`, `GDAL_NODATA`, warning suppression, and all codecs/predictors).
4. **Pillow 13.0.0** (`PIL._imaging`, 34 versioned imports): Verified directly via Python 3 with `LD_PRELOAD` and `LD_DEBUG=libs,bindings`, asserting `PIL.features.version("libtiff") == "4.7.2"` and exact 3-line `TIFFLIB_VERSION_STR` (`Image.core.libtiff_version`) parity.
5. **OpenCV (`grfmt_tiff.cpp`)**: Verified via a faithful C++ consumer harness exercising `TiffDecoder`/`TiffEncoder` symbols and workflows against our `libtiff.so.6`.
6. **VisionWorkbench (`DiskImageResourceTIFF.cc`)**: Verified via a faithful C++ consumer harness exercising tile/strip block random-access I/O, chunky/separate, predictors 1–3, float32/64, BigTIFF, and scoped error handlers.
7. **Leptonica (`src/tiffio.c`)**: Verified via a faithful C consumer harness exercising `FILE*` and memory-stream `TIFFClientOpen`, CCITT G3/G4/RLE, 1/2/4/8/24/32 bpp, multi-page append, `TIFFReadRGBAImageOriented`, and resolution tags.
8. **Bonus (`libtiff-tools`)**: `tiffinfo` (39 imports) and `tiffcp` (43 imports) verified directly via `LD_LIBRARY_PATH`.

## 7. Security, Reliability, Performance & Quality Requirements
1. **Memory & Resource Safety**: Enforce `TIFFOpenOptionsSetMaxSingleMemAlloc`, `TIFFOpenOptionsSetMaxCumulatedMemAlloc`, C codec memory caps (`lzma_stream_decoder`, `ZSTD_d_windowLogMax`, `jpeg_mem_mgr.max_memory_to_use`, `jbg_dec_maxsize`, LERC bounds), streaming decompression-bomb caps (`TIFFGetMaxCompressionRatio`), IFD cycle & depth caps, `Vec::try_reserve_exact` on data-driven allocations, and checked integer arithmetic everywhere.
2. **Test Coverage Target**: **>= 98.0% line and region coverage** across all production source files (`crates/*/src/**/*.rs` excluding `*_tests.rs`/`tests/`, plus `c_shim/*.c` and `c_shim/*.cpp`), gated automatically by [`scripts/coverage.sh`](scripts/coverage.sh).
3. **Sanitizers & Performance Benchmarks**: Verify `c_shim/*` and `tests/c_abi/` cleanly under ASan/UBSan and track head-to-head performance benchmarks (`scripts/bench.sh`) vs system `/usr/lib/x86_64-linux-gnu/libtiff.so.6`.
4. **Bug Tracking**: Every bug, spec gap, ABI mismatch, coverage gap, and review finding is recorded in [`BUGS.md`](BUGS.md) with root cause, fix commit, and regression verification.
5. **Multi-Model Review Gate**: Every stage (0 through 7) undergoes 4 independent code reviews using:
   - `fable-5.2-high` (Claude Fable 5.2 — Spec Conformance, C ABI/FFI Contract & Downstream Compatibility)
   - `gemini-4-neon-high` (Gemini 4 Neon — Memory Safety, Security, Integer Overflow, UB & Hardening)
   - `opus-5.5-high` (Claude Opus 5.5 — Architecture, Rust Idioms, Logic Correctness & Edge Cases)
   - `auto` (Gemini Pro Next — Test Coverage >= 98%, Regression Completeness, Performance & License Hygiene)
   *(User approved `opus-5.5-high` as the 4th model replacing unavailable `Gemini Carbon`.)*

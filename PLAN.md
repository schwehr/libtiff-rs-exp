# Architecture & Implementation Plan (`libtiff-rs`)

## 1. Crate & Component Architecture
`libtiff-rs` is structured as a 6-crate Cargo workspace plus C/C++ ABI shims:

| Layer | Crate / Module | Responsibilities |
|---|---|---|
| Core | `crates/tiff-core` | Tag/EXIF/GPS/pseudo-tag constants, `TIFFDataType`, `TiffError`, checked arithmetic (`_TIFFMultiply*`, `_TIFFAdd*`, `_TIFFCast*`), byte-swapping (`TIFFSwab*`) & bit reversal, color conversions (YCbCr->RGB, CIELab->XYZ->RGB, LogLuv math), allocation tracking & `OpenOptions`. |
| I/O & IFD | `crates/tiff-io` | `TiffIo` abstraction (`FileIo`, `FdIo`, `MemoryIo`, `ClientCallbackIo`, mmap), mode parser, Classic/BigTIFF/MDI headers, strip/tile geometry (`TIFFScanlineSize64`, `TIFFComputeTile`, etc.), extensible field registry (`TIFFMergeFieldInfo`, `TIFFSetTagExtender`, EXIF/GPS tables), typed tag values & `TIFFPrintDirectory`, IFD parser/serializer with cycle/bounds protection, multi-directory navigation, deferred strile writing & lazy strile lookup. |
| Codecs | `crates/tiff-codecs` | `Codec` trait & registry (`TIFFRegisterCODEC`, `TIFFGetConfiguredCODECs`, compression bomb check), predictors (None=1, Horizontal=2, FloatingPoint=3), pure-Rust codecs (`Dump`, `PackBits`, `LZW`, `CCITT RLE/RLEW/G3/G4`, `ThunderScan`, `NeXT`, `SGILog`/`24`, `PixarLog`), system C codec FFI (`Deflate/libdeflate/zlib`, `Zstd`, `LZMA`, `JPEG`/`OJPEG` via `c_shim/jpeg_bridge.c`, `WebP`, `LERC`, `JBIG`), strip/tile/scanline read-write pipeline. |
| RGBA | `crates/tiff-rgba` | Complete `RgbaImage` / `TIFFRGBAImage` state machine: `OK`, `Begin`, `Get`, `End`, `ReadRGBAImage[Oriented]`, `ReadRGBAStrip[Ext]`, `ReadRGBATile[Ext]`, all 8 orientations, contig/separate, 1..32-bit, MinIsWhite/MinIsBlack/Palette/RGB/RGBA/CMYK/YCbCr/CIELab/ICCLab/ITULab/LogL/LogLuv, associated/unassociated alpha, custom `put.contig`/`put.separate` hooks. |
| Rust API | `crates/tiff-rust` | Ergonomic, safe Rust public API (`TiffFile`, `TiffReader`, `TiffWriter`, `Directory`, `ImageLayout`, `RgbaBuffer`, `GeoTiffTags`). |
| C / C++ ABI | `crates/tiff-capi` + `c_shim/` | `cdylib` (`libtiff.so.6`) + `staticlib` (`libtiff.a`) exporting all 204 system symbols + `_TIFFcalloc` + LogLuv public functions across GNU symbol version nodes `LIBTIFF_4.0`..`4.7.2`, plus `c_shim/variadic_shim.c`, `c_shim/jpeg_bridge.c`, and `c_shim/tiffxx.cpp` (`libtiffxx.so.6`). |

## 2. FFI & Safety Boundaries
1. **No Rust `c_variadic` dependency**: `rustc 1.96.1` rejects `c_variadic` (`E0658`). All C variadic functions (`TIFFGetField`, `TIFFGetFieldDefaulted`, `TIFFSetField`, `TIFFError*`, `TIFFWarning*`, `TIFFPrintDirectory`) reside in `c_shim/variadic_shim.c`, preserve genuine `va_list` compatibility for `TIFFAccessTagMethods` overrides (`vgetfield`/`vsetfield`/`printdir`), and dispatch typed single/multi-arg calls into Rust.
2. **`setjmp`/`longjmp` containment**: `libjpeg` reports errors via `longjmp`. All `libjpeg` setup, execution, and `setjmp` recovery lives inside `c_shim/jpeg_bridge.c`, returning integer status codes and error messages to Rust.
3. **Panic containment**: Every `extern "C"` Rust entry point uses `std::panic::catch_unwind` and checks pointers for null before dereferencing.
4. **Symbol versioning**: `c_shim/libtiff.map` assigns every exported symbol to its exact `LIBTIFF_4.x` version node matching `/usr/lib/x86_64-linux-gnu/libtiff.so.6`, verified by `scripts/verify_abi.sh`.

## 3. Staged Delivery & Swarm Workflow
- **Stage 0**: Repo init, `LICENSE`, `PRD.md`, `PLAN.md`, `TASKS.md`, `BUGS.md`, workspace skeleton, `include/`, `c_shim/*.map`, tooling scripts (`coverage.sh`, `verify_abi.sh`, `build_release_libs.sh`).
- **Stage 1**: `tiff-core` (parallel swarm: `core-types-math`, `core-swab-color`).
- **Stage 2**: `tiff-io` (parallel swarm: `io-stream-header`, `io-fields-tags`, `io-ifd-dir`).
- **Stage 3**: `tiff-codecs` Part 1 (parallel swarm: `codecs-core-pred-lzw-pb`, `codecs-ccitt-legacy-logluv`, `codecs-pipeline`).
- **Stage 4**: `tiff-codecs` Part 2 (parallel swarm: `codecs-zip-zstd-lzma`, `codecs-jpeg-ojpeg`, `codecs-webp-lerc-jbig` + system libtiff differential codec tests).
- **Stage 5**: `tiff-rgba` & `tiff-rust` (parallel swarm: `rgba-engine`, `rust-idiomatic-api` + differential RGBA tests vs system libtiff).
- **Stage 6**: `tiff-capi` & `c_shim` (parallel swarm: `capi-variadic-tags`, `capi-io-dir-codec-rgba`, `capi-tests` + `verify_abi.sh`).
- **Stage 7**: Downstream drop-in verification & fuzzing (parallel swarm: `downstream-installed` for ImageMagick/libgeotiff/GDAL/Pillow/tiff-tools, `downstream-harnesses-fuzz` for OpenCV/Leptonica/VisionWorkbench + differential fuzzing).

### Per-Stage Gate
1. Merge stage author branches cleanly into main workspace.
2. Run `cargo test --workspace` (100% pass) and `./scripts/coverage.sh` (>= 98.0% line and region coverage on all crates and C shims).
3. Launch 4 parallel `/swarm` reviewers (`workspace: "inherit"`):
   - `fable-5.2-high`: Spec Conformance, C ABI/FFI Contract & Downstream Compatibility
   - `gemini-4-neon-high`: Memory Safety, Security, Integer Overflow, UB & Fuzz Hardening
   - `opus-5.5-high`: Architecture, Rust Idioms, Logic Correctness & Edge Cases
   - `auto`: Test Coverage (>=98%), Regression Completeness, Performance & License Hygiene
4. Record all findings in `BUGS.md`, resolve all P0/P1/P2 bugs, re-verify tests + coverage + ABI, update `TASKS.md` and `BUGS.md`, and commit `stage-<N>-complete`.

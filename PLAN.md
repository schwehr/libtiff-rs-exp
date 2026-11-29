# Architecture & Implementation Plan (`libtiff-rs`)

## 1. Crate & Component Architecture
`libtiff-rs` is structured as a 6-crate Cargo workspace plus C/C++ ABI shims:

| Layer | Crate / Module | Responsibilities |
|---|---|---|
| Core | `crates/tiff-core` (`#![forbid(unsafe_code)]`) | Tag/EXIF/GPS/pseudo-tag constants, `TiffDataType`, `TiffError` + structured `Diagnostic` (preserving upstream `fmt` templates), checked arithmetic (`_TIFFMultiply*`, `_TIFFAdd*`, `_TIFFCast*`, `_TIFFCompute*`), unaligned-safe byte-swapping (`TIFFSwab*`) & bit reversal, color conversions (YCbCr->RGB, CIELab->XYZ->RGB, LogLuv math), `OpenOptions` & `AllocTracker`. |
| I/O & IFD | `crates/tiff-io` (`#![forbid(unsafe_code)]`) | `TiffIo` abstraction (`FileIo` via `pread`/seek/read, `FdIo`, `MemoryIo`, `ClientCallbackIo`), mode parser, Classic/BigTIFF/MDI headers, strip/tile geometry (`TIFFScanlineSize64`, `TIFFComputeTile`, etc.), **`CodecHooks`/`CodecFactory` trait** (avoids `io`<->`codecs` cycle), extensible field registry (`TIFFMergeFieldInfo`, `TIFFSetTagExtender`, EXIF/GPS tables), typed tag values & `TIFFPrintDirectory`, IFD parser/serializer with cycle/depth/bounds protection, multi-directory navigation, deferred/forced strile arrays, lazy strile lookups, strip chopping. |
| Codecs | `crates/tiff-codecs` | `Codec` trait & registry (`TIFFRegisterCODEC`, `TIFFGetConfiguredCODECs`, streaming compression-bomb checks), implements `CodecHooks` for `tiff-io`, predictors (1/2/3), pure-Rust codecs (`Dump`, `PackBits`, `LZW`, `CCITT RLE/RLEW/G3/G4`, `ThunderScan`, `NeXT`, `SGILog`/`24`, `PixarLog`), system C codec FFI with `OpenOptions` memory caps (`Deflate/libdeflate/zlib`, `Zstd`, `LZMA`, `JPEG`/`OJPEG` via `c_shim/jpeg_bridge.c`, `WebP`, `LERC`, feature-gated `JBIG`), strip/tile/scanline read-write pipeline. |
| RGBA | `crates/tiff-rgba` (`#![forbid(unsafe_code)]`) | Complete `RgbaImage` / `TIFFRGBAImage` state machine: `OK`, `Begin`, `Get`, `End`, `ReadRGBAImage[Oriented]`, `ReadRGBAStrip[Ext]`, `ReadRGBATile[Ext]`, all 8 orientations, contig/separate, 1..32-bit, MinIsWhite/MinIsBlack/Palette/RGB/RGBA/CMYK/YCbCr/CIELab/ICCLab/ITULab/LogL/LogLuv, associated/unassociated alpha, custom `put` hook adapter. |
| Rust API | `crates/tiff-rust` (`#![forbid(unsafe_code)]`) | Ergonomic, safe Rust public API (`TiffFile`, `TiffReader`, `TiffWriter`, `Directory`, `ImageLayout`, `RgbaBuffer`, `GeoTiffTags`). |
| C / C++ ABI | `crates/tiff-capi` + `c_shim/` | `staticlib` + `rlib` linked by `scripts/build_release_libs.sh` into hardened `libtiff.so.6` (`SONAME=libtiff.so.6`, exact 204 symbols via `c_shim/libtiff.map`) + localized `libtiff.a` + `libtiffxx.so.6` (`c_shim/tiffxx.cpp`). `c_shim/variadic_shim.c` handles C variadics, `va_copy`, `TIFFAccessTagMethods`, and `fmt`-preserving error dispatch. |

## 2. FFI, Re-entrancy & Safety Boundaries
1. **No Rust `c_variadic` dependency**: `rustc 1.96.1` rejects `c_variadic` (`E0658`). All C variadic functions and `va_list` consumers live in `c_shim/variadic_shim.c` with fresh `va_start`/`va_copy`/`va_end` per handler; Rust receives typed values or opaque handles.
2. **Panic & Exception Containment**: `[profile.release]` uses `panic = "unwind"` (`rust-version = "1.81"`). Every `extern "C"` Rust entry point uses `std::panic::catch_unwind` + null checks. `c_shim/tiffxx.cpp` guards every `std::istream`/`std::ostream` call with `try { ... } catch (...)`.
3. **`setjmp`/`longjmp` Containment**: All `libjpeg` setup, `src`/`dest`/`error` managers, and `setjmp` recovery live strictly inside `c_shim/jpeg_bridge.c` operating over Rust-owned buffers, with zero Rust stack frames between `setjmp` and `longjmp`.
4. **No `&mut` Aliasing Across Callbacks**: Release all Rust `&`/`&mut` borrows of `TIFF` handle state and registry locks before invoking ANY C callback (`ClientOpen` I/O procs, `TIFFExtendProc`, error/warning handlers, `TIFFAccessTagMethods` overrides, `TIFFRGBAImage::put` hooks). Store borrowed tag arrays at stable addresses.
5. **Allocator & Public Struct Layout Contract**: `_TIFFmalloc`/`_TIFFcalloc`/`_TIFFrealloc`/`_TIFFfree` delegate directly to `libc`. Public structs (`TIFFRGBAImage`, `TIFFYCbCrToRGB`, `TIFFCIELabToRGB`, `TIFFDisplay`, `TIFFCodec`, `TIFFTagMethods`, `TIFFFieldInfo`) are verified with C `_Static_assert(sizeof/offsetof)`.
6. **Coverage & Hygiene Rules**: Unit tests live in separate `*_tests.rs` files excluded from `scripts/coverage.sh` so >= 98.0% applies strictly to production lines and regions across all crates and `c_shim/*.{c,cpp}`. `scripts/check_hygiene.sh` enforces zero `crates.io` deps and 3-paragraph LibTIFF headers on every source file.

## 3. Staged Delivery & Swarm Workflow
- **Stage 0**: Repo init, `LICENSE`, `PRD.md`, `PLAN.md`, `TASKS.md`, `BUGS.md`, workspace skeleton, `include/`, `c_shim/*`, tooling scripts (`coverage.sh`, `verify_abi.sh`, `build_release_libs.sh`, `check_hygiene.sh`).
- **Stage 1**: `tiff-core` (parallel swarm: `core-types-math`, `core-swab-color`).
- **Stage 2**: `tiff-io` (parallel swarm: `io-stream-header`, `io-fields-tags`, `io-ifd-dir`).
- **Stage 3**: `tiff-codecs` Part 1 (parallel swarm: `codecs-core-pred-lzw-pb`, `codecs-ccitt-legacy-logluv`, `codecs-pipeline`).
- **Stage 4**: `tiff-codecs` Part 2 (parallel swarm: `codecs-zip-zstd-lzma`, `codecs-jpeg-ojpeg`, `codecs-webp-lerc-jbig` + system libtiff differential codec tests + synthetic OJPEG fixtures).
- **Stage 5**: `tiff-rgba` & `tiff-rust` (parallel swarm: `rgba-engine`, `rust-idiomatic-api` + differential RGBA tests vs system libtiff).
- **Stage 6**: `tiff-capi` & `libtiffxx` (parallel swarm: `capi-variadic-tags`, `capi-io-dir-codec-rgba`, `capi-tests` + `_Static_assert` layout gate + `libtiff.a` static test + ASan/UBSan + `verify_abi.sh`).
- **Stage 7**: Downstream drop-in verification, benchmarks & fuzzing (parallel swarm: `downstream-installed` for ImageMagick/libgeotiff/GDAL/Pillow/tiff-tools, `downstream-harnesses-fuzz` for OpenCV/Leptonica/VisionWorkbench + differential fuzzing + `scripts/bench.sh`).

### Per-Stage Gate
1. Merge stage author branches cleanly into main workspace.
2. Run `cargo test --workspace`, `./scripts/check_hygiene.sh`, and `./scripts/coverage.sh` (>= 98.0% production line and region coverage on all crates and `c_shim` files).
3. Launch 4 parallel `/swarm` reviewers (`workspace: "inherit"`):
   - `fable-5.2-high`: Spec Conformance, C ABI/FFI Contract & Downstream Compatibility
   - `gemini-4-neon-high`: Memory Safety, Security, Integer Overflow, UB & Hardening
   - `opus-5.5-high`: Architecture, Rust Idioms, Logic Correctness & Edge Cases
   - `auto`: Test Coverage (>=98%), Regression Completeness, Performance & License Hygiene
4. Record all findings in `BUGS.md`, resolve all P0/P1/P2 bugs, re-verify tests + coverage + hygiene + ABI, update `TASKS.md` and `BUGS.md`, and commit `stage-<N>-complete`.

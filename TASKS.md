# Tasks & Stage Checklist (`libtiff-rs`)

## Stage 0: Repository Setup, Docs & Tooling
- [x] Initialize git repository and commit `TIFF-NOTES.md`, `.gitignore`, and `LICENSE` (exact LibTIFF license)
- [x] Create `PRD.md`, `PLAN.md`, `TASKS.md`, `BUGS.md`
- [x] Populate `include/` headers (`tiff.h`, `tiffconf.h`, `tiffio.h`, `tiffio.hxx`, `tiffvers.h`) and `pkg-config/libtiff-4.pc.in`
- [x] Create workspace `Cargo.toml` (`panic = "unwind"`, `rust-version = "1.81"`, `[workspace.lints]`) and 6 crate skeletons
- [x] Create `c_shim/libtiff.map` (exact 204 symbols), `c_shim/libtiff_static.syms` (216 symbols), `c_shim/libtiffxx.map`, `c_shim/tiffiop_abi.h`, and hardened `c_shim` stubs (`variadic_shim.c`, `jpeg_bridge.c`, `tiffxx.cpp`)
- [x] Create `scripts/coverage.sh` (isolated `CARGO_TARGET_DIR`, LLVM-22 unified Rust+C+C++ coverage excluding `*_tests.rs`), `scripts/verify_abi.sh`, `scripts/build_release_libs.sh`, and `scripts/check_hygiene.sh`
- [x] Pass `cargo check --workspace`, `./scripts/check_hygiene.sh`, `./scripts/coverage.sh` (100%), and Stage 0 hardened build
- [x] Pass Stage 0 4-model code review (`fable-5.2-high`, `gemini-4-neon-high`, `opus-5.5-high`, `auto`) and resolve all findings in `BUGS.md`

## Stage 1: `tiff-core` (`#![forbid(unsafe_code)]`, tests in `*_tests.rs`)
- [x] Implement `tags.rs`: all TIFF/EXIF/GPS/pseudo tags, compression/photometric/sample/predictor/orientation/fax constants, `TiffDataType` & `data_width`
- [x] Implement `error.rs`, `math.rs`, `alloc.rs`: `TiffError`, structured `Diagnostic` (preserving upstream `fmt` templates), exact LibTIFF 4.7.2 checked math (`multiply_*`, `add_*`, `cast_*`, `compute_*`, `clamp_*`), `OpenOptions` & `AllocTracker` with `try_reserve_exact`
- [x] Implement `swab.rs`: endian swap helpers (`u16`, `u32`, `u64`, `f32`, `f64`, `triples`, arrays) & `BitRevTable` / `reverse_bits`
- [x] Implement `color.rs`: `YCbCrToRgb`, `CieLabToRgb`, and SGI LogL/LogLuv/uv/XYZ math (verified vs upstream formulas & edge inputs)
- [x] Pass `cargo test -p tiff-core`, `./scripts/check_hygiene.sh`, and `./scripts/coverage.sh -p tiff-core` (>= 98% production lines & regions)
- [x] Pass Stage 1 4-model code review and close all findings in `BUGS.md`

## Stage 2: `tiff-io` (`#![forbid(unsafe_code)]`, tests in `*_tests.rs`)
- [x] Implement `stream.rs` & `header.rs`: `TiffIo` backends (`FileIo` via `pread`, `FdIo`, `MemoryIo`, `ClientCallbackIo`), mode parser (`r/w/a/+/4/8/m/D/O/...`), Classic/BigTIFF/MDI headers
- [x] Implement `geometry.rs`: strip & tile size/offset/index calculations and strip chopping (including big-strip chopping)
- [x] Implement `codec_hooks.rs`, `field.rs`, `tag_value.rs`: `CodecHooks`/`CodecFactory` trait (eliminating `io`<->`codecs` cycle), built-in TIFF/EXIF/GPS/DNG/GDAL/GeoTIFF field descriptors, `TIFFMergeFieldInfo`, `TIFFSetTagExtender`, anonymous tags, defaults, `TIFFPrintDirectory`
- [x] Implement `ifd.rs` & `directory.rs`: Classic & BigTIFF IFD reader/writer with cycle, depth (`TIFF_MAX_DIR_COUNT`), & bounds checks; SubIFD write (`TIFF_INSUBIFD`/`nsubifd` patching), EXIF/GPS/Custom directories; checkpoint/rewrite/unlink/append; deferred (`TIFFDeferStrileArrayWriting`) & forced (`TIFFForceStrileArrayWriting`) strile arrays; `'D'`/`'O'` lazy strile lookups (`TIFFGetStrileOffsetWithErr`/`ByteCountWithErr`)
- [x] Pass `cargo test --workspace`, `./scripts/check_hygiene.sh`, and >= 98% coverage across Stage 1–2 crates
- [x] Pass Stage 2 4-model code review and close all findings in `BUGS.md`

## Stage 3: `tiff-codecs` (Part 1 — Pure Rust & Pipeline, tests in `*_tests.rs`)
- [x] Implement `registry.rs` & `predictor.rs`: codec registry, streaming compression bomb checks (`MaxCompressionRatio`), predictors 1/2/3 (including TechNote 3 Float16/24/32/64 byte-shuffling)
- [x] Implement pure-Rust codecs: `dump` (None), `packbits`, `lzw` (early-change + MSB/LSB), `ccitt` (RLE, RLEW, G3 1D/2D, G4), `thunderscan`, `next`, `logluv` (SGILog/SGILog24), `pixarlog`
- [x] Implement `pipeline.rs`: scanline, strip, and tile encoded/raw read & write pipeline integrated with `tiff-io` `CodecHooks`
- [x] Pass `cargo test --workspace`, `./scripts/check_hygiene.sh`, >= 98% coverage across Stage 1–3 crates, and initial codec microbenchmarks
- [x] Pass Stage 3 4-model code review and close all findings in `BUGS.md`

## Stage 4: `tiff-codecs` (Part 2 — System C Library Codecs, tests in `*_tests.rs`)
- [x] Implement `deflate` (`libdeflate` + `zlib`), `zstd_codec` (`libzstd` + `ZSTD_d_windowLogMax`), and `lzma_codec` (`liblzma` + memlimit)
- [x] Implement `c_shim/jpeg_bridge.c` (`setjmp`/`longjmp` + `src`/`dest`/`error` managers strictly in C, `jpeg_mem_mgr.max_memory_to_use`) + `jpeg_codec` (TechNote #2, 8-bit, `JPEGTables`, `JPEGCOLORMODE` upsampling, subsampling peek) + `ojpeg_codec` (decode compat with synthetic OJPEG fixtures)
- [x] Implement `webp_codec` (`libwebp`), `lerc_codec` (`libLerc`), and feature-gated `jbig_codec` (`libjbig` + `jbg_dec_maxsize`)
- [x] Verify round-trip, BigTIFF >4 GiB, cross-endian `II`/`MM`, memory limits, and cross-compatibility vs system `tiffinfo` / `tiffcp`
- [x] Pass `cargo test --workspace`, `./scripts/check_hygiene.sh`, and >= 98% coverage across Stage 1–4 crates & `c_shim`
- [x] Pass Stage 4 4-model code review and close all findings in `BUGS.md`

## Stage 5: `tiff-rgba` (`#![forbid(unsafe_code)]`) & `tiff-rust` (`#![forbid(unsafe_code)]`)
- [x] Implement full `tiff-rgba` pipeline (all photometrics, bit depths, planar configs, all 8 orientations, associated/unassociated alpha, YCbCr/CIELab/LogLuv, custom `put` hook adapter)
- [x] Implement safe idiomatic `tiff-rust` public API + doc tests
- [x] Verify differential pixel-exact RGBA tests vs system `libtiff.so.6`
- [x] Pass `cargo test --workspace`, `./scripts/check_hygiene.sh`, and >= 98% coverage across Stage 1–5 crates
- [x] Pass Stage 5 4-model code review and close all findings in `BUGS.md`

## Stage 6: `tiff-capi` & `libtiffxx`
- [x] Implement `c_shim/variadic_shim.c` (real `va_copy`, `TIFFAccessTagMethods` chaining, `fmt`-preserving error/warning emission) and Rust `tag_ffi`, `error_ffi`, `options_ffi`, `alloc_ffi` (`libc` malloc/calloc/realloc/free)
- [x] Implement all 204 `libtiff.so.6` symbols + 12 static helpers (`_TIFFcalloc`, LogLuv) + `c_shim/tiffxx.cpp` (`TIFFStreamOpen` with `try/catch (...)` & `"rm"`/`"wm"` padding) + `build_release_libs.sh` (with `LOCALIZE_STATIC=1` & `LINK_CODECS=1`)
- [x] Verify `_Static_assert` C/Rust struct layout parity (`TIFFRGBAImage`, `TIFFYCbCrToRGB`, `TIFFCIELabToRGB`, `TIFFDisplay`, `TIFFCodec`, `TIFFTagMethods`, `TIFFFieldInfo`)
- [x] Compile & pass `tests/c_abi/` suite (with both `gcc` and `clang`, testing `libtiff.so.6`, `libtiff.a` via `libtiff-4.pc`, `libtiffxx.so.6`, multi-threaded error isolation, and ASan/UBSan leak checks)
- [x] Pass `./scripts/verify_abi.sh` (exact 204 symbols, RELRO/NX, headers, downstream closure)
- [x] Pass `cargo test --workspace`, `./scripts/check_hygiene.sh`, and >= 98% coverage across ALL crates & C/C++ shims
- [x] Pass Stage 6 4-model code review and close all findings in `BUGS.md`

## Stage 7: Downstream Verification, Benchmarks, Fuzzing & Release Audit
- [x] Pass `tests/downstream/test_imagemagick.sh` (real ImageMagick 7.1.2 drop-in, `LD_DEBUG=libs` verified)
- [x] Pass `tests/downstream/test_libgeotiff.sh` (real `libgeotiff.so.5` drop-in, `LD_DEBUG=libs` verified)
- [x] Pass `tests/downstream/test_gdal.sh` (real GDAL 3.13.2 GTiff/BigTIFF/COG/GeoKey/warning-suppression/all-codecs drop-in)
- [x] Pass `tests/downstream/test_pillow.sh` (real Pillow 13.0.0 drop-in, exact 3-line `TIFFLIB_VERSION_STR` parity & `LD_DEBUG=libs,bindings` verified)
- [x] Pass `tests/downstream/test_tiff_tools.sh` (real `tiffinfo` & `tiffcp` drop-in)
- [x] Pass `tests/downstream/run_harnesses.sh` (`opencv_harness.cpp`, `leptonica_harness.c`, `vw_harness.cpp`)
- [x] Pass `tests/fuzz/` deterministic malformed-input & differential fuzzing suite and `scripts/bench.sh` vs system `libtiff.so.6`
- [x] Pass final `./scripts/coverage.sh` (>= 98.0% production lines & regions), `./scripts/verify_abi.sh`, and `./scripts/check_hygiene.sh`
- [x] Pass Stage 7 4-model final review and ensure all entries in `BUGS.md` are resolved/accounted for

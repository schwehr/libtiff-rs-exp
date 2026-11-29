# Tasks & Stage Checklist (`libtiff-rs`)

## Stage 0: Repository Setup, Docs & Tooling
- [x] Initialize git repository and commit `TIFF-NOTES.md`, `.gitignore`, and `LICENSE` (exact LibTIFF license)
- [x] Create `PRD.md`
- [x] Create `PLAN.md`
- [x] Create `TASKS.md`
- [x] Create `BUGS.md`
- [x] Populate `include/` headers (`tiff.h`, `tiffconf.h`, `tiffio.h`, `tiffio.hxx`, `tiffvers.h`) and `pkg-config/libtiff-4.pc.in`
- [x] Create workspace `Cargo.toml` and 6 crate skeletons (`tiff-core`, `tiff-io`, `tiff-codecs`, `tiff-rgba`, `tiff-rust`, `tiff-capi`)
- [x] Create `c_shim/libtiff.map`, `c_shim/libtiffxx.map`, and initial `c_shim` stubs (`variadic_shim.c`, `jpeg_bridge.c`, `tiffxx.cpp`)
- [x] Create `scripts/coverage.sh`, `scripts/verify_abi.sh`, and `scripts/build_release_libs.sh`
- [x] Verify `cargo check --workspace` and `./scripts/coverage.sh`
- [ ] Pass Stage 0 4-model code review (`fable-5.2-high`, `gemini-4-neon-high`, `opus-5.5-high`, `auto`) and resolve all findings in `BUGS.md`

## Stage 1: `tiff-core`
- [ ] Implement `tags.rs`: all TIFF/EXIF/GPS/pseudo tags, compression/photometric/sample/predictor/orientation/fax constants, `TiffDataType` & `data_width`
- [ ] Implement `math.rs` & `error.rs` & `alloc.rs`: checked arithmetic matching LibTIFF 4.7.2, `AllocTracker` limits, `OpenOptions`
- [ ] Implement `swab.rs`: endian swap helpers (`short`, `long`, `long8`, `float`, `double`, `triples`, arrays) & `BitRevTable` / `reverse_bits`
- [ ] Implement `color.rs`: `YCbCrToRgb`, `CieLabToRgb`, and SGI LogL/LogLuv/uv/XYZ math
- [ ] Pass `cargo test -p tiff-core` and >= 98% coverage on `tiff-core`
- [ ] Pass Stage 1 4-model code review and close all findings in `BUGS.md`

## Stage 2: `tiff-io`
- [ ] Implement `stream.rs` & `header.rs`: `TiffIo` backends (`FileIo`, `FdIo`, `MemoryIo`, `ClientCallbackIo`, mmap), mode parser, Classic/BigTIFF/MDI headers
- [ ] Implement `geometry.rs`: strip & tile size/offset/index calculations and strip chopping
- [ ] Implement `field.rs` & `tag_value.rs`: built-in TIFF/EXIF/GPS/DNG/GDAL/GeoTIFF field descriptors, `TIFFMergeFieldInfo`, `TIFFSetTagExtender`, anonymous tags, defaults, `TIFFPrintDirectory`
- [ ] Implement `ifd.rs` & `directory.rs`: Classic & BigTIFF IFD reader/writer with cycle & bounds checks, SubIFD/EXIF/GPS/Custom directories, checkpoint/rewrite/unlink, deferred/forced strile arrays, lazy strile lookups
- [ ] Pass `cargo test --workspace` and >= 98% coverage across Stage 1–2 crates
- [ ] Pass Stage 2 4-model code review and close all findings in `BUGS.md`

## Stage 3: `tiff-codecs` (Part 1 — Pure Rust & Pipeline)
- [ ] Implement `registry.rs` & `predictor.rs`: codec registry, compression bomb check, predictors 1/2/3 (including TechNote 3 float predictor)
- [ ] Implement pure-Rust codecs: `dump` (None), `packbits`, `lzw` (early-change + MSB/LSB), `ccitt` (RLE, RLEW, G3 1D/2D, G4), `thunderscan`, `next`, `logluv` (SGILog/SGILog24), `pixarlog`
- [ ] Implement `pipeline.rs`: scanline, strip, and tile encoded/raw read & write pipeline integrated with `tiff-io`
- [ ] Pass `cargo test --workspace` and >= 98% coverage across Stage 1–3 crates
- [ ] Pass Stage 3 4-model code review and close all findings in `BUGS.md`

## Stage 4: `tiff-codecs` (Part 2 — System C Library Codecs)
- [ ] Implement `deflate` (`libdeflate` + `zlib`), `zstd_codec` (`libzstd`), and `lzma_codec` (`liblzma`)
- [ ] Implement `c_shim/jpeg_bridge.c` (`setjmp`/`longjmp` isolated) + `jpeg_codec` (TechNote #2) + `ojpeg_codec` (Old JPEG decode compat)
- [ ] Implement `webp_codec` (`libwebp`), `lerc_codec` (`libLerc`), and `jbig_codec` (`libjbig`)
- [ ] Verify round-trip & cross-compatibility against system `tiffinfo` / `tiffcp` for every codec
- [ ] Pass `cargo test --workspace` and >= 98% coverage across Stage 1–4 crates and `c_shim`
- [ ] Pass Stage 4 4-model code review and close all findings in `BUGS.md`

## Stage 5: `tiff-rgba` & `tiff-rust`
- [ ] Implement full `tiff-rgba` pipeline (all photometrics, bit depths, planar configs, orientations, alpha modes, YCbCr/CIELab/LogLuv, custom `put` hooks)
- [ ] Implement safe idiomatic `tiff-rust` public API + doc tests
- [ ] Verify differential pixel-exact RGBA tests vs system `libtiff.so.6`
- [ ] Pass `cargo test --workspace` and >= 98% coverage across Stage 1–5 crates
- [ ] Pass Stage 5 4-model code review and close all findings in `BUGS.md`

## Stage 6: `tiff-capi` & `libtiffxx`
- [ ] Implement `c_shim/variadic_shim.c` and Rust `tag_ffi`, `error_ffi`, `options_ffi`, `alloc_ffi` (including `TIFFAccessTagMethods` chaining)
- [ ] Implement all 204 system `libtiff.so.6` symbols + `_TIFFcalloc` + LogLuv public functions + `c_shim/tiffxx.cpp` (`libtiffxx.so.6`) + `build_release_libs.sh`
- [ ] Compile & pass `tests/c_abi/` suite with both `gcc` and `clang`
- [ ] Pass `./scripts/verify_abi.sh` (0 missing symbols, exact version tags & SONAMEs)
- [ ] Pass `cargo test --workspace` and >= 98% coverage across ALL crates & C shims
- [ ] Pass Stage 6 4-model code review and close all findings in `BUGS.md`

## Stage 7: Downstream Verification, Fuzzing & Release Audit
- [ ] Pass `tests/downstream/test_imagemagick.sh` (real ImageMagick 7.1.2 drop-in, `LD_DEBUG=libs` verified)
- [ ] Pass `tests/downstream/test_libgeotiff.sh` (real `libgeotiff.so.5` drop-in, `LD_DEBUG=libs` verified)
- [ ] Pass `tests/downstream/test_gdal.sh` (real GDAL 3.13.2 GTiff/BigTIFF/COG/GeoKey/all-codecs drop-in)
- [ ] Pass `tests/downstream/test_pillow.sh` (real Pillow 13.0.0 drop-in, `version_codec` verified)
- [ ] Pass `tests/downstream/test_tiff_tools.sh` (real `tiffinfo` & `tiffcp` drop-in)
- [ ] Pass `tests/downstream/run_harnesses.sh` (`opencv_harness.cpp`, `leptonica_harness.c`, `vw_harness.cpp`)
- [ ] Pass `tests/fuzz/` malformed input & differential fuzzing suite
- [ ] Pass final `./scripts/coverage.sh` (>= 98.0% total and per-crate/shim) & `./scripts/verify_abi.sh`
- [ ] Pass Stage 7 4-model final review and ensure all entries in `BUGS.md` are resolved/accounted for

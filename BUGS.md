# Bugs, Discrepancies, and Review Findings (`BUGS.md`)

All bugs, specification discrepancies, ABI/FFI mismatches, security issues, coverage gaps, and code review findings discovered during development and testing are tracked below.

| ID | Stage | Source / Reviewer | Severity | Summary | Status | Resolution / Commit |
|---|---|---|---|---|---|---|
| BUG-001 | Stage 0 | Build Verification | P1 | `rustc` `cdylib` passes an anonymous `--version-script` conflicting with `c_shim/libtiff.map` | Resolved | Built `tiff-capi` as `staticlib`+`rlib` and linked `libtiff.so.6` via `clang -shared` |
| BUG-002 | Stage 0 | ABI Verification | P1 | `c_shim/libtiffxx.map` `extern "C++"` signature missed Itanium mangled `TIFFStreamOpen` symbols | Resolved | Updated `c_shim/libtiffxx.map` to `_Z14TIFFStreamOpenPKcPSi` and `_Z14TIFFStreamOpenPKcPSo` |
| BUG-003 | Stage 0 | `rev-sec-s0`, `rev-arch-s0`, `rev-cov-s0`, `rev-abi-s0` | P0 | `[profile.release]` had `panic = "abort"`, making `catch_unwind` a no-op in release builds | Resolved | Changed `[profile.release]` to `panic = "unwind"`, `codegen-units = 1`, bumped `rust-version = "1.81"` |
| BUG-004 | Stage 0 | `rev-cov-s0`, `rev-arch-s0` | P0 | `c_shim/tiffxx.cpp` was uninstrumented and unmeasured (0%) while `coverage.sh` reported 100% | Resolved | `coverage.sh` builds instrumented `libtiffxx.so.6`, tests it, passes `--object` to `llvm-cov`, and fails on missing/0-count files |
| BUG-005 | Stage 0 | `rev-cov-s0` | P0 | Inline `#[cfg(test)]` code in `src/*.rs` inflated production coverage denominator | Resolved | Moved tests to `*_tests.rs` excluded by `coverage.sh` (`--ignore-filename-regex`) |
| BUG-006 | Stage 0 | `rev-cov-s0`, `rev-sec-s0`, `rev-arch-s0` | P0 | `coverage.sh` used `\|\| true` for C ABI tests, omitted `+whole-archive`, mixed LLVM 21/22, and broke `-p` runs | Resolved | Removed `\|\| true`, added `+whole-archive`, pinned LLVM-22 `clang`/`clang++`, isolated `CARGO_TARGET_DIR`, fixed `-p` scoping |
| BUG-007 | Stage 0 | `rev-arch-s0` | P1 | Hidden `tiff-io` <-> `tiff-codecs` cyclic call graph in PLAN (codec init, tag fixup, upsampled size) | Resolved | Designed `CodecHooks`/`CodecFactory` trait in `tiff-io` (`PLAN.md`, `TASKS.md` Stage 2–3) |
| BUG-008 | Stage 0 | `rev-arch-s0` | P1 | `c_shim/jpeg_bridge.c` was compiled only in `tiff-capi`, unavailable to `tiff-codecs`/`tiff-rgba`/`tiff-rust` | Resolved | Moved `jpeg_bridge.c` compilation into `crates/tiff-codecs/build.rs` with `+whole-archive` |
| BUG-009 | Stage 0 | `rev-abi-s0` | P1 | GDAL inspects raw error/warning `fmt` strings; calling handlers with `"%s"` breaks GDAL warning suppression | Resolved (Design) | Updated `PRD.md`/`PLAN.md`/`TASKS.md` (Stages 1 & 6) to preserve upstream `fmt` templates via `c_shim/variadic_shim.c` |
| BUG-010 | Stage 0 | `rev-abi-s0` | P1 | 17 private `_TIFF*` ABI symbols lacked prototypes and 4 `tiffiop_abi.h` prototypes had wrong arity | Resolved | Verified x86_64 disassembly of `/usr/lib/x86_64-linux-gnu/libtiff.so.6` and wrote exact prototypes in `c_shim/tiffiop_abi.h` |
| BUG-011 | Stage 0 | `rev-sec-s0`, `rev-arch-s0`, `rev-cov-s0` | P1 | Missing ELF hardening (`BIND_NOW`, NX stack, `-z defs`), C hardening flags, and `libtiff.a` symbol leakage | Resolved | Added hardening flags in `build.rs` & `build_release_libs.sh`, added `LOCALIZE_STATIC=1` + `c_shim/libtiff_static.syms`, stripped release debug info |
| BUG-012 | Stage 0 | `rev-cov-s0` | P1 | Truncated 3-paragraph LibTIFF license headers in `c_shim/*` and missing headers in `*.rs`; unconditional `libjbig` (GPL-2+) | Resolved | Restored full 3-paragraph headers everywhere, added `scripts/check_hygiene.sh`, gated `libjbig` behind `jbig` feature |
| BUG-013 | Stage 0 | `rev-abi-s0`, `rev-sec-s0`, `rev-arch-s0`, `rev-cov-s0` | P2 | `verify_abi.sh` tolerated extra/unversioned symbols, missing `libtiffxx.so.6`, and `\|\| true` on version defs | Resolved | Tightened `verify_abi.sh` to enforce exact 204-symbol parity, all 9 version nodes, Full RELRO/NX, headers, `libtiffxx`, and consumer imports |
| BUG-014 | Stage 0 | `rev-abi-s0` | P2 | `TIFFGetVersion()` line 1 included `(libtiff-rs)`, breaking Pillow's `version.split("\n")[0].split("Version ")[1]` | Resolved | Restored exact line 1 `"LIBTIFF, Version 4.7.2"` in `crates/tiff-capi/src/lib.rs` with `Implementation: libtiff-rs` on line 4 |
| BUG-015 | Stage 0 | `rev-sec-s0`, `rev-arch-s0` | P2 | Re-entrancy `&mut` aliasing across C callbacks, `va_list` `va_copy`, `mmap` UB, `libc` allocator, public struct `_Static_assert`, C codec mem limits | Resolved (Design) | Documented mandatory invariants in `PRD.md`, `PLAN.md`, and `TASKS.md` across Stages 1–6 (using safe `pread` instead of `mmap` slices) |
| BUG-016 | Stage 0 | `rev-cov-s0`, `rev-arch-s0` | P2 | Missing `[workspace.lints]` / `#![forbid(unsafe_code)]`, `rerun-if-changed` per header, ASan/UBSan & benchmark gates | Resolved | Added `[workspace.lints]`, `#![forbid(unsafe_code)]` on pure-Rust crates, per-header tracking, and Stage 3/6/7 tasks in `TASKS.md` |
| BUG-017 | Stage 1 | `rev-sec-s1` | P0 | UTF-8 char-boundary panic in `format_printf` on multi-byte non-ASCII specifier | Resolved | Advanced char boundaries safely via `char::len_utf8` in `crates/tiff-core/src/error.rs` and added UTF-8 tests |
| BUG-018 | Stage 1 | `rev-sec-s1` | P1 | Unbounded `width`/`precision` OOM process abort in `format_printf` | Resolved | Capped parsed `width` and `precision` to `MAX_PRINTF_WIDTH` (1024) in `crates/tiff-core/src/error.rs` |
| BUG-019 | Stage 1 | `rev-sec-s1` | P1 | `AllocTracker::try_reserve_vec` and `record_realloc` limit bypass / spare-capacity accounting drift | Resolved | Enforced total capacity limits & net delta in `try_reserve_vec` and always checked `max_cumulated` in `record_realloc`/`realloc_bytes` |
| BUG-020 | Stage 1 | `rev-abi-s1` | P1 | `YCbCrToRgb::init` & `CieLabToRgb::init` rejected valid upstream degenerate/zero-RBW-span inputs | Resolved | Added lenient `init_lenient` (substituting `1.0` for zero RBW spans) matching upstream while keeping strict `init` validator |
| BUG-021 | Stage 1 | `rev-cov-s1` | P1 | Hot-loop perf in `swab.rs` byte-group helpers and `color.rs` LUTs/clamping | Resolved | Replaced byte-wise reversal with typed `swap_bytes` chunks and added `logl10_lut` & `clamp` fast paths |
| BUG-022 | Stage 1 | `rev-abi-s1`, `rev-arch-s1` | P2 | Fixed `'static` modules, swapped cumulated-limit arg order, and exact upstream `fmt` templates (`error.rs`/`math.rs`/`alloc.rs`) | Resolved | Switched `module` to `Cow<'static, str>`, aligned arg order `(current, requested, limit)` and upstream `fmt` strings (`%u` unknown tag, IFD loop warning, missing field) |
| BUG-023 | Stage 1 | `rev-abi-s1` | P2 | `CieLabToRgb` needed `#[repr(C)]` 18124-byte layout & split-table `ycbcr_to_rgb_with_tables` helper for C ABI | Resolved | Applied `#[repr(C)]` with `i32` `range` + layout assert (`18124` bytes) and added `ycbcr_to_rgb_with_tables`; kept `OpenOptions` pure `Eq` data (handlers in `tiff-io`/Stage 6) |
| BUG-024 | Stage 1 | `rev-abi-s1`, `rev-cov-s1` | P3 | Missing `TIFFPRINT_*` flags, u16 truncation on `data_width`, and missed regions in `alloc.rs`/`math.rs`/`swab.rs` | Resolved | Added `TIFFPRINT_*`, `data_width_from_u32`, `From<ColorError> for TiffError`, and tests/refactors raising `tiff-core` to 99.58% lines / 99.19% regions |

---

## Detailed Entries

### BUG-001: `rustc` `cdylib` anonymous version script conflict with GNU `ld.bfd`
- **Stage**: Stage 0 | **Severity**: P1 | **Status**: Resolved
- **Root Cause**: `rustc 1.96.1` unconditionally passes an internal anonymous `--version-script` for `cdylib` targets, which GNU `ld.bfd 2.47` refuses to combine with `c_shim/libtiff.map`.
- **Resolution**: Built `tiff-capi` as `["staticlib", "rlib"]` and linked `dist/lib/libtiff.so.6.3.0` via `clang -shared` with `c_shim/libtiff.map`.

### BUG-002: `c_shim/libtiffxx.map` did not export `TIFFStreamOpen` symbols
- **Stage**: Stage 0 | **Severity**: P1 | **Status**: Resolved
- **Root Cause**: GNU `ld` `extern "C++"` pattern did not match Itanium ABI shorthand `PSi`/`PSo`.
- **Resolution**: Exported exact mangled symbols `_Z14TIFFStreamOpenPKcPSi` and `_Z14TIFFStreamOpenPKcPSo` under `LIBTIFFXX_4.0`.

### BUG-003: `[profile.release]` `panic = "abort"` disabled `catch_unwind` FFI protection
- **Stage**: Stage 0 | **Reviewers**: `rev-sec-s0`, `rev-arch-s0`, `rev-cov-s0`, `rev-abi-s0` | **Severity**: P0 | **Status**: Resolved
- **Root Cause**: Setting `panic = "abort"` in `Cargo.toml` turned `std::panic::catch_unwind` into a no-op in shipped release shared libraries while debug tests ran with `panic = "unwind"`.
- **Resolution**: Switched `[profile.release]` in `Cargo.toml` to `panic = "unwind"` with `rust-version = "1.81"` (so uncaught panics across `extern "C"` still safely abort rather than invoking UB).

### BUG-004 / BUG-005 / BUG-006: `scripts/coverage.sh` measurement blind spots and test inflation
- **Stage**: Stage 0 | **Reviewers**: `rev-cov-s0`, `rev-sec-s0`, `rev-arch-s0` | **Severity**: P0 | **Status**: Resolved
- **Root Cause**: `c_shim/tiffxx.cpp` was unbuilt/untested in coverage runs; inline `#[cfg(test)]` lines inflated Rust crate coverage; `coverage.sh` used `|| true` on C ABI tests, omitted `+whole-archive`, mixed LLVM 21 clang with LLVM 22 `llvm-cov`, clobbered `target/debug`, and failed partial `-p` runs.
- **Resolution**: Separated tests into `*_tests.rs` excluded via `--ignore-filename-regex`; updated `coverage.sh` to isolate `CARGO_TARGET_DIR`, pin `/usr/lib/llvm-22/bin/clang{,++}`, build & test instrumented `libtiff.so.6` + `libtiffxx.so.6`, remove `|| true`, scope `-p` runs cleanly, and fail on missing/0-count production files.

### BUG-007 / BUG-008: Crate boundary & `jpeg_bridge.c` build placement
- **Stage**: Stage 0 | **Reviewer**: `rev-arch-s0` | **Severity**: P1 | **Status**: Resolved
- **Root Cause**: Upstream `tiff-io` tag/directory operations call codec hooks (`CodecState`), creating a hidden `io` <-> `codecs` cycle; `jpeg_bridge.c` was compiled only by `tiff-capi`.
- **Resolution**: Added `CodecHooks`/`CodecFactory` trait design to `tiff-io` (`PLAN.md`, `TASKS.md`) and moved `jpeg_bridge.c` compilation into `crates/tiff-codecs/build.rs`.

### BUG-009 / BUG-010: Error `fmt` preservation for GDAL and private `_TIFF*` ABI prototypes
- **Stage**: Stage 0 | **Reviewer**: `rev-abi-s0` | **Severity**: P1 | **Status**: Resolved
- **Root Cause**: GDAL inspects raw error/warning `fmt` strings (`"Unknown field..."`, etc.), and 17 exported `_TIFF*` functions lacked headers in `include/`. Disassembly of `/usr/lib/x86_64-linux-gnu/libtiff.so.6` showed `_TIFFAdd64`, `_TIFFComputeRowOffset`, `_TIFFComputeBitOffset`, and `_TIFFComputeRowSize64` each take `TIFF*` and `const char* module`.
- **Resolution**: Added verified prototypes to `c_shim/tiffiop_abi.h` and designed structured `Diagnostic` (`fmt` template + typed args) flowing through `c_shim/variadic_shim.c`.

### BUG-011 / BUG-012 / BUG-013 / BUG-014 / BUG-015 / BUG-016: Hardening, licensing, ABI gate, version string, and architectural invariants
- **Stage**: Stage 0 | **Reviewers**: All 4 reviewers | **Severity**: P1–P2 | **Status**: Resolved
- **Resolution**: Added Full RELRO/NX/`-z defs` and compiler hardening flags; added `libtiff.a` symbol localization (`c_shim/libtiff_static.syms`); restricted `c_shim/libtiff.map` to exact 204 system symbols; restored 3-paragraph headers + `scripts/check_hygiene.sh`; gated `libjbig` behind `jbig` feature; fixed `TIFFGetVersion()` line 1; hardened `scripts/verify_abi.sh`; documented callback borrowing, `va_copy`, `libc` allocator, `pread` I/O, C codec memory caps, `_Static_assert` layout verification, ASan/UBSan, and benchmark gates in `PRD.md`, `PLAN.md`, and `TASKS.md`.

### BUG-017 / BUG-018: `format_printf` UTF-8 char-boundary panic and unbounded width/precision OOM
- **Stage**: Stage 1 | **Reviewer**: `rev-sec-s1` | **Severity**: P0–P1 | **Status**: Resolved
- **Root Cause**: `format_printf` in `crates/tiff-core/src/error.rs` indexed single bytes after `%`, panicking on multi-byte UTF-8 specifiers, and passed unbounded decimal `width`/`precision` directly into `format!`/`String::repeat`.
- **Resolution**: Advanced past multi-byte UTF-8 characters via `char::len_utf8`, capped `width` and `precision` at `MAX_PRINTF_WIDTH = 1024`, added regression tests, and simplified diagnostic formatting branches.

### BUG-019: `AllocTracker::try_reserve_vec` and `record_realloc` budget bypasses and drift
- **Stage**: Stage 1 | **Reviewer**: `rev-sec-s1` | **Severity**: P1 | **Status**: Resolved
- **Root Cause**: `try_reserve_vec` checked `additional * size_of::<T>()` rather than total resulting capacity (`vec.len() + additional`) and overcharged existing spare capacity; `record_realloc` skipped `max_cumulated` checks when `old_bytes > current_cumulated`.
- **Resolution**: Enforced `max_single` on `new_bytes` and `max_cumulated` on net delta in `try_reserve_vec`, unified `plan_alloc`/`plan_realloc` limit enforcement across `record_realloc` and `realloc_bytes`, and added bypass regression tests.

### BUG-020 / BUG-021 / BUG-022 / BUG-023 / BUG-024: Stage 1 ABI parity, `init_lenient`, hot-path perf, and 99%+ coverage
- **Stage**: Stage 1 | **Reviewers**: `rev-abi-s1`, `rev-arch-s1`, `rev-cov-s1` | **Severity**: P1–P3 | **Status**: Resolved
- **Resolution**: Switched `module` parameters to `Cow<'static, str>`; aligned diagnostic arg order `(current, requested, limit)` and exact upstream `fmt` templates; implemented `YCbCrToRgb::init_lenient` & `CieLabToRgb::init_lenient` (substituting `1.0` on degenerate spans) plus `#[repr(C)]` 18124-byte `CieLabToRgb` and split-table `ycbcr_to_rgb_with_tables`; added `TIFFPRINT_*`, `data_width_from_u32`, `From<ColorError> for TiffError`, and `logl10_lut`; optimized `swab` chunked byte-swaps and added tests bringing `tiff-core` to 99.58% lines / 99.19% regions (with `OpenOptions` kept pure `Eq` and runtime `DiagnosticHandler` callbacks assigned to `tiff-io`/Stage 6).

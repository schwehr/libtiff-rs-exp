# Bugs, Discrepancies, and Review Findings (`BUGS.md`)

All bugs, specification discrepancies, ABI/FFI mismatches, security issues, coverage gaps, and code review findings discovered during development and testing are tracked below.

| ID | Stage | Source / Reviewer | Severity | Summary | Status | Resolution / Commit |
|---|---|---|---|---|---|---|
| BUG-001 | Stage 0 | Build / Toolchain Verification | P1 | `rustc` `cdylib` passes an anonymous `--version-script` that GNU `ld.bfd` rejects when combined with `c_shim/libtiff.map` | Resolved | Build `tiff-capi` as `staticlib`+`rlib` and link `libtiff.so.6` via `clang -shared` with `c_shim/libtiff.map` |
| BUG-002 | Stage 0 | ABI Verification (`nm -D`) | P1 | `c_shim/libtiffxx.map` `extern "C++"` signature did not match Itanium ABI mangled `TIFFStreamOpen` symbols (`_Z14TIFFStreamOpenPKcPSi`, `_Z14TIFFStreamOpenPKcPSo`) | Resolved | Updated `c_shim/libtiffxx.map` to export exact mangled symbols `_Z14TIFFStreamOpenPKcPSi` and `_Z14TIFFStreamOpenPKcPSo` |

---

## Detailed Entries

### BUG-001: `rustc` `cdylib` anonymous version script conflict with GNU `ld.bfd`
- **Stage**: Stage 0
- **Source**: Local build test (`cargo build -p tiff-capi`)
- **Severity**: P1 (Blocks building `libtiff.so.6` with GNU symbol versioning)
- **Root Cause**: `rustc 1.96.1` unconditionally passes an internal anonymous `--version-script=.../list` when linking `cdylib` targets. Passing `-Wl,--version-script=c_shim/libtiff.map` via `cargo:rustc-cdylib-link-arg` causes GNU `ld.bfd 2.47` to fail with `anonymous version tag cannot be combined with other version tags`.
- **Affected Files**: `crates/tiff-capi/Cargo.toml`, `crates/tiff-capi/build.rs`, `scripts/build_release_libs.sh`
- **Fix**: Configured `tiff-capi` as `crate-type = ["staticlib", "rlib"]` and linked `dist/lib/libtiff.so.6.3.0` cleanly using `clang -shared -Wl,-soname,libtiff.so.6 -Wl,--version-script=c_shim/libtiff.map -Wl,--whole-archive target/.../libtiff.a -Wl,--no-whole-archive`.
- **Verification**: `./scripts/build_release_libs.sh debug` produced `dist/lib/libtiff.so.6` with `SONAME=libtiff.so.6` and version nodes `LIBTIFF_4.0`..`LIBTIFF_4.7.2`.

### BUG-002: `c_shim/libtiffxx.map` did not export `TIFFStreamOpen` symbols
- **Stage**: Stage 0
- **Source**: ABI inspection (`nm -D --defined-only dist/lib/libtiffxx.so.6`)
- **Severity**: P1 (C++ stream API `TIFFStreamOpen` missing from dynamic symbol table)
- **Root Cause**: GNU `ld` version script `extern "C++"` pattern `"TIFFStreamOpen(char const*, std::basic_ostream<char, std::char_traits<char> >*)"` did not match the demangled shorthand `std::ostream*` / `std::istream*`, causing `local: *;` to hide both symbols.
- **Affected Files**: `c_shim/libtiffxx.map`
- **Fix**: Switched `c_shim/libtiffxx.map` to the exact mangled symbol names `_Z14TIFFStreamOpenPKcPSi` and `_Z14TIFFStreamOpenPKcPSo` observed in `/usr/lib/x86_64-linux-gnu/libtiffxx.so.6`.
- **Verification**: Re-ran `build_release_libs.sh` and verified via `nm -D` that both `TIFFStreamOpen` overloads are exported under `LIBTIFFXX_4.0`.

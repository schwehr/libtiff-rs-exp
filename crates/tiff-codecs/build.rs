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

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap().to_path_buf();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let include_dir = workspace_root.join("include");
    let c_shim_dir = workspace_root.join("c_shim");
    let jpeg_bridge_c = c_shim_dir.join("jpeg_bridge.c");

    println!("cargo:rerun-if-changed={}", jpeg_bridge_c.display());
    for hdr in ["tiff.h", "tiffconf.h", "tiffio.h", "tiffvers.h"] {
        println!("cargo:rerun-if-changed={}", include_dir.join(hdr).display());
    }
    println!("cargo:rerun-if-env-changed=LIBTIFF_RS_C_COVERAGE");
    println!("cargo:rerun-if-env-changed=LIBTIFF_RS_CC");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=AR");
    println!("cargo:rerun-if-env-changed=CFLAGS");

    let target = env::var("TARGET").unwrap_or_default();
    let target_u = target.replace(['-', '.'], "_");
    let target_upper = target_u.to_ascii_uppercase();
    if !target.is_empty() {
        for prefix in ["CC", "AR", "CFLAGS"] {
            println!("cargo:rerun-if-env-changed={prefix}_{target_u}");
            println!("cargo:rerun-if-env-changed={prefix}_{target_upper}");
            println!("cargo:rerun-if-env-changed={prefix}_{target}");
        }
    }

    let env_for_target = |prefix: &str| -> Option<String> {
        if target.is_empty() {
            return None;
        }
        env::var(format!("{prefix}_{target_u}"))
            .or_else(|_| env::var(format!("{prefix}_{target_upper}")))
            .or_else(|_| env::var(format!("{prefix}_{target}")))
            .ok()
    };

    let cc = env_for_target("CC")
        .or_else(|| env::var("LIBTIFF_RS_CC").ok())
        .or_else(|| env::var("CC").ok())
        .unwrap_or_else(|| "clang".to_string());
    let ar = env_for_target("AR")
        .or_else(|| env::var("AR").ok())
        .unwrap_or_else(|| "ar".to_string());
    let c_coverage = env::var("LIBTIFF_RS_C_COVERAGE").ok().as_deref() == Some("1");
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());

    let obj_path = out_dir.join("jpeg_bridge.o");
    let mut cmd = Command::new(&cc);
    cmd.arg("-c")
        .arg("-fPIC")
        .arg("-std=c99")
        .arg("-Wall")
        .arg("-Wextra")
        .arg("-Wformat=2")
        .arg("-Werror=format-security")
        .arg("-Werror=implicit-function-declaration")
        .arg("-fstack-protector-strong")
        .arg("-fvisibility=hidden")
        .arg("-ffunction-sections")
        .arg("-fdata-sections")
        .arg("-I")
        .arg(&include_dir);

    if c_coverage {
        cmd.arg("-O0")
            .arg("-g")
            .arg("-fprofile-instr-generate")
            .arg("-fcoverage-mapping");
    } else if profile == "release" {
        cmd.arg("-O3");
    } else {
        cmd.arg("-O2");
    }

    let mut has_o0 = false;
    if let Some(extra_cflags) = env_for_target("CFLAGS").or_else(|| env::var("CFLAGS").ok()) {
        for flag in extra_cflags.split_whitespace() {
            if flag == "-flto"
                || flag.starts_with("-flto=")
                || flag.starts_with("-flto-partition=")
            {
                continue;
            }
            if flag == "-O0" {
                has_o0 = true;
            }
            cmd.arg(flag);
        }
    }

    if !c_coverage && !has_o0 {
        cmd.arg("-U_FORTIFY_SOURCE").arg("-D_FORTIFY_SOURCE=2");
    }
    cmd.arg("-fno-lto");

    cmd.arg(&jpeg_bridge_c).arg("-o").arg(&obj_path);
    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke C compiler `{cc}`: {e}"));
    assert!(
        status.success(),
        "C compiler `{cc}` failed compiling {}",
        jpeg_bridge_c.display()
    );

    let archive_path = out_dir.join("libtiff_jpeg_bridge.a");
    if archive_path.exists() {
        let _ = std::fs::remove_file(&archive_path);
    }
    let ar_status = Command::new(&ar)
        .arg("crs")
        .arg(&archive_path)
        .arg(&obj_path)
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke `{ar}`: {e}"));
    assert!(ar_status.success(), "`{ar}` failed building libtiff_jpeg_bridge.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static:+whole-archive=tiff_jpeg_bridge");
    println!("cargo:rustc-link-lib=z");
    println!("cargo:rustc-link-lib=deflate");
    println!("cargo:rustc-link-lib=zstd");
    println!("cargo:rustc-link-lib=lzma");
    println!("cargo:rustc-link-lib=jpeg");
    println!("cargo:rustc-link-lib=webp");
    println!("cargo:rustc-link-lib=Lerc");
    if env::var_os("CARGO_FEATURE_JBIG").is_some() {
        println!("cargo:rustc-link-lib=jbig");
    }
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_JBIG");
}

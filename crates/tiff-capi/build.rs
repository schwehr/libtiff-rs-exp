use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap().to_path_buf();
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());

    let include_dir = workspace_root.join("include");
    let c_shim_dir = workspace_root.join("c_shim");

    let variadic_c = c_shim_dir.join("variadic_shim.c");
    let jpeg_bridge_c = c_shim_dir.join("jpeg_bridge.c");

    println!("cargo:rerun-if-changed={}", variadic_c.display());
    println!("cargo:rerun-if-changed={}", jpeg_bridge_c.display());
    println!("cargo:rerun-if-changed={}", include_dir.display());
    println!("cargo:rerun-if-env-changed=LIBTIFF_RS_C_COVERAGE");
    println!("cargo:rerun-if-env-changed=LIBTIFF_RS_CC");

    let cc = env::var("LIBTIFF_RS_CC").unwrap_or_else(|_| "clang".to_string());
    let c_coverage = env::var("LIBTIFF_RS_C_COVERAGE").ok().as_deref() == Some("1");

    let mut c_objs = Vec::new();
    for (src, obj_name) in [
        (&variadic_c, "variadic_shim.o"),
        (&jpeg_bridge_c, "jpeg_bridge.o"),
    ] {
        let obj_path = out_dir.join(obj_name);
        let mut cmd = Command::new(&cc);
        cmd.arg("-c")
            .arg("-fPIC")
            .arg("-Wall")
            .arg("-Wextra")
            .arg("-I")
            .arg(&include_dir);
        if c_coverage {
            cmd.arg("-O0")
                .arg("-g")
                .arg("-fprofile-instr-generate")
                .arg("-fcoverage-mapping");
        } else {
            cmd.arg("-O2");
        }
        cmd.arg(src).arg("-o").arg(&obj_path);

        let status = cmd
            .status()
            .unwrap_or_else(|e| panic!("failed to invoke C compiler `{cc}`: {e}"));
        assert!(
            status.success(),
            "C compiler `{cc}` failed compiling {}",
            src.display()
        );
        c_objs.push(obj_path);
    }

    let archive_path = out_dir.join("libtiff_c_shim.a");
    if archive_path.exists() {
        let _ = std::fs::remove_file(&archive_path);
    }
    let mut ar_cmd = Command::new("ar");
    ar_cmd.arg("crs").arg(&archive_path);
    for obj in &c_objs {
        ar_cmd.arg(obj);
    }
    let ar_status = ar_cmd.status().expect("failed to invoke ar");
    assert!(ar_status.success(), "ar failed building libtiff_c_shim.a");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=tiff_c_shim");
}

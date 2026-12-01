fn main() {
    println!("cargo:rustc-check-cfg=cfg(kageha_image_classifier)");
    println!("cargo:rustc-check-cfg=cfg(kageha_product_mask)");
    let zvec = std::env::var_os("CARGO_FEATURE_ZVEC").is_some();
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            if zvec {
                println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path/lib");
                if !build_macos_swift_helper(
                    "src/ui_uploads/media_recall.swift",
                    "KagehaImageRecall",
                    "kageha_image_classifier",
                ) {
                    println!("cargo:warning=Could not build the local macOS image classifier. Text metadata recall remains available.");
                }
            }
            if build_macos_swift_helper(
                "src/native_media/product_mask.swift",
                "KagehaProductMask",
                "kageha_product_mask",
            ) {
                println!("cargo:rustc-link-lib=framework=CoreGraphics");
                println!("cargo:rustc-link-lib=framework=CoreVideo");
            } else {
                println!("cargo:warning=Could not build the local macOS product mask. An explicit mask remains available.");
            }
        }
        Ok("linux") if zvec => println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/lib"),
        _ => {}
    }
}

fn build_macos_swift_helper(source: &str, module: &str, cfg: &str) -> bool {
    use std::{env, path::PathBuf, process::Command};

    println!("cargo:rerun-if-changed={source}");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo output directory"));
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("Cargo target architecture");
    let target = format!(
        "{}-apple-macosx14.0",
        if arch == "aarch64" { "arm64" } else { &arch }
    );
    let status = Command::new("xcrun")
        .args([
            "swiftc",
            "-target",
            &target,
            "-O",
            "-emit-library",
            "-static",
            "-module-name",
            module,
            source,
            "-o",
        ])
        .arg(out.join(format!("lib{module}.a")))
        .status();
    if !status.is_ok_and(|status| status.success()) {
        return false;
    }
    println!("cargo:rustc-cfg={cfg}");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    println!("cargo:rustc-link-lib=static={module}");
    println!("cargo:rustc-link-lib=dylib=swiftCore");
    println!("cargo:rustc-link-lib=framework=Vision");
    println!("cargo:rustc-link-lib=framework=Foundation");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    true
}

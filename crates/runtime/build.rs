use std::env;
use std::fs;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    export("RUSTEL_BUILD_TARGET", "TARGET");
    export("RUSTEL_BUILD_PROFILE", "PROFILE");

    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    let manifest = Path::new(&manifest_dir);
    let out = Path::new(&out_dir);
    minify_asset(
        &manifest.join("assets/sample-banks.json"),
        &out.join("sample-banks.min.json"),
    );
    minify_asset(
        &manifest.join("assets/gm-fonts.json"),
        &out.join("gm-fonts.min.json"),
    );
}

fn export(destination: &str, source: &str) {
    let value = env::var(source).unwrap_or_else(|_| "unknown".to_owned());
    println!("cargo:rustc-env={destination}={value}");
}

fn minify_asset(src_path: &Path, dst_path: &Path) {
    println!("cargo:rerun-if-changed={}", src_path.display());
    let src = fs::read(src_path).expect("read runtime json asset");
    let mut out = Vec::with_capacity(src.len());
    let mut in_string = false;
    let mut escaped = false;
    for &b in &src {
        if in_string {
            out.push(b);
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else if b == b'"' {
            in_string = true;
            out.push(b);
        } else if !matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            out.push(b);
        }
    }
    fs::write(dst_path, out).expect("write minified runtime json asset");
}

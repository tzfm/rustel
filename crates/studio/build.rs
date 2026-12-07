use std::env;
use std::fs;
use std::path::Path;

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let out_dir = env::var("OUT_DIR").expect("OUT_DIR");
    let manifest = Path::new(&manifest_dir);
    let out = Path::new(&out_dir);

    compress_json(
        &manifest.join("assets/examples.json"),
        &out.join("examples.json.deflate"),
    );
    compress_json(
        &manifest.join("src/terminals.json"),
        &out.join("terminals.json.deflate"),
    );
}

fn compress_json(src_path: &Path, dst_path: &Path) {
    println!("cargo:rerun-if-changed={}", src_path.display());
    let src = fs::read(src_path).expect("read embedded json asset");
    let minified = minify_json(&src);
    let compressed = miniz_oxide::deflate::compress_to_vec(&minified, 10);
    fs::write(dst_path, compressed).expect("write compressed json asset");
}

fn minify_json(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(src.len());
    let mut in_string = false;
    let mut escaped = false;
    for &b in src {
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
    out
}

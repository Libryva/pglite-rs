use std::env;
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let lib_dir = root.join("lib");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=lib");
    if lib_dir.join("libpglite.a").exists() || lib_dir.join("libpglite.a.zst").exists() {
        println!("cargo:root={}", root.display());
    }
}

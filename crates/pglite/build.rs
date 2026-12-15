use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    let dest = PathBuf::from(env::var("OUT_DIR").unwrap()).join("pglite-runtime.tar");

    if env::var_os("DOCS_RS").is_some() {
        fs::write(&dest, []).expect("cannot write stub runtime tar");
        return;
    }

    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => println!("cargo:rustc-link-arg=-Wl,-export_dynamic"),
        Ok("windows") => {}
        _ => println!("cargo:rustc-link-arg=-Wl,--export-dynamic"),
    }

    let runtime_tar = env::var("DEP_PGLITE_RUNTIME_TAR")
        .expect("super-pglite-rs-sys did not export DEP_PGLITE_RUNTIME_TAR");
    let src = Path::new(&runtime_tar);
    assert!(
        src.is_file(),
        "resolved runtime tar `{}` does not exist",
        src.display()
    );
    println!("cargo:rerun-if-changed={}", src.display());

    let needs_copy = match (fs::metadata(src), fs::metadata(&dest)) {
        (Ok(s), Ok(d)) => s.len() != d.len() || s.modified().ok() != d.modified().ok(),
        _ => true,
    };
    if needs_copy {
        let tmp = dest.with_extension(format!("tmp-{}", std::process::id()));
        fs::copy(src, &tmp).unwrap_or_else(|e| {
            panic!("cannot copy {} into {}: {e}", src.display(), tmp.display())
        });
        fs::rename(&tmp, &dest).unwrap_or_else(|e| panic!("cannot rename {}: {e}", dest.display()));
    }
    println!("cargo:rustc-env=PGLITE_RUNTIME_TAR={}", dest.display());
}

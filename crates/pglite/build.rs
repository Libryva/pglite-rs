use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn export_sys_env(dep_var: &str, env_var: &str, default: &str) {
    let val = env::var(dep_var).unwrap_or_else(|_| default.to_string());
    println!("cargo:rustc-env={env_var}={val}");
}

fn main() {
    let dest = PathBuf::from(env::var("OUT_DIR").unwrap()).join("pglite-runtime.tar");

    export_sys_env("DEP_PGLITE_PG_VERSION", "PGLITE_PG_VERSION", "18.7");
    export_sys_env("DEP_PGLITE_PG_MAJOR", "PGLITE_PG_MAJOR", "18");
    export_sys_env(
        "DEP_PGLITE_PG_SOURCE_COMMIT",
        "PGLITE_PG_SOURCE_COMMIT",
        "ab4b4ca19bf9a6f234f4200fd8593dcca4b964c5",
    );
    export_sys_env(
        "DEP_PGLITE_ENGINE_TAG",
        "PGLITE_ENGINE_TAG",
        "engine-18.7-ab4b4ca19b-p1",
    );
    export_sys_env(
        "DEP_PGLITE_NATIVE_PATCH_DIGEST",
        "PGLITE_NATIVE_PATCH_DIGEST",
        "unknown",
    );
    export_sys_env(
        "DEP_PGLITE_ENGINE_FEATURES",
        "PGLITE_ENGINE_FEATURES",
        "core",
    );
    export_sys_env(
        "DEP_PGLITE_ENGINE_TARGET",
        "PGLITE_ENGINE_TARGET",
        &env::var("TARGET").unwrap_or_default(),
    );
    export_sys_env(
        "DEP_PGLITE_ARTIFACT_FINGERPRINT",
        "PGLITE_ARTIFACT_FINGERPRINT",
        "unknown",
    );

    if env::var_os("DOCS_RS").is_some() {
        fs::write(&dest, []).expect("cannot write stub runtime tar");
        println!("cargo:rustc-env=PGLITE_RUNTIME_TAR={}", dest.display());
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

use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use tar::{Archive, Builder, EntryType, Header};

const PG_VERSION: &str = "18.7";
const PG_MAJOR: &str = "18";
const PG_SOURCE_COMMIT: &str = "ab4b4ca19bf9a6f234f4200fd8593dcca4b964c5";
const ENGINE_TAG: &str = "engine-18.7-ab4b4ca19b-p1";
const RELEASE_BASE: &str = "https://github.com/Libryva/super-pglite/releases/download";

const EXTENSIONS: &[(&str, &str)] = &[
    ("pgcrypto", "CARGO_FEATURE_PGCRYPTO"),
    ("pgvector", "CARGO_FEATURE_PGVECTOR"),
    ("pg_trgm", "CARGO_FEATURE_PG_TRGM"),
    ("unaccent", "CARGO_FEATURE_UNACCENT"),
];

// Pinned SHA-256 hashes for GitHub-release fallback assets (`ENGINE_TAG`).
// An empty table or missing entry refuses fallback downloads unless
// `PGLITE_ALLOW_UNVERIFIED_DOWNLOAD=1` is explicitly set in development.
const PINNED_ASSET_SHA256: &[(&str, &str)] = &[];

fn main() {
    println!("cargo:rerun-if-env-changed=PGLITE_LIB_DIR");
    println!("cargo:rerun-if-env-changed=PGLITE_ALLOW_DOWNLOAD");
    println!("cargo:rerun-if-env-changed=PGLITE_OFFLINE");
    println!("cargo:rerun-if-env-changed=PGLITE_ALLOW_UNVERIFIED_DOWNLOAD");
    println!("cargo:rerun-if-env-changed=PGLITE_ALLOW_UNSUPPORTED_TARGET");
    println!("cargo:rerun-if-env-changed=CARGO_NET_OFFLINE");

    if env::var_os("DOCS_RS").is_some() {
        println!("cargo:lib_dir=");
        println!("cargo:runtime_tar=");
        println!("cargo:pg_version={PG_VERSION}");
        println!("cargo:pg_major={PG_MAJOR}");
        println!("cargo:pg_source_commit={PG_SOURCE_COMMIT}");
        println!("cargo:engine_tag={ENGINE_TAG}");
        println!("cargo:native_patch_digest=docs-rs");
        println!("cargo:artifact_fingerprint=docs-rs");
        println!("cargo:engine_features=docs-rs");
        println!("cargo:engine_target=docs-rs");
        return;
    }

    validate_target();

    let target = env::var("TARGET").unwrap_or_default();
    let lib_dir = resolve_lib_dir();
    let patch_digest = compute_native_patch_digest();
    let engine_features = enabled_feature_list();
    println!("cargo:lib_dir={}", lib_dir.display());
    println!("cargo:pg_version={PG_VERSION}");
    println!("cargo:pg_major={PG_MAJOR}");
    println!("cargo:pg_source_commit={PG_SOURCE_COMMIT}");
    println!("cargo:engine_tag={ENGINE_TAG}");
    println!("cargo:native_patch_digest={patch_digest}");
    println!("cargo:engine_features={engine_features}");
    println!("cargo:engine_target={target}");

    // Watch the source artifacts too: a rebuild of libpglite.a must relink
    // every test binary, not just refresh the prepared copies.
    println!(
        "cargo:rerun-if-changed={}",
        lib_dir.join("libpglite.a").display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        lib_dir.join("pglite-runtime.tar").display()
    );
    let link_dir = prepare_static_lib(&lib_dir);
    let runtime_tar = prepare_runtime_tar(&lib_dir);
    let artifact_fp =
        compute_artifact_fingerprint(&patch_digest, &engine_features, &target, &lib_dir);
    println!("cargo:artifact_fingerprint={artifact_fp}");
    println!("cargo:runtime_tar={}", runtime_tar.display());
    println!(
        "cargo:rustc-env=PGLITE_RUNTIME_TAR={}",
        runtime_tar.display()
    );

    // The prepared artifacts change whenever the native scripts rerun; watch
    // them so test binaries are always relinked against the current engine.
    println!(
        "cargo:rerun-if-changed={}",
        link_dir.join("libpglite.a").display()
    );
    println!("cargo:rerun-if-changed={}", runtime_tar.display());
    println!("cargo:rustc-link-search=native={}", link_dir.display());
    println!("cargo:rustc-link-lib=static:+whole-archive=pglite");

    match env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => {
            println!("cargo:rustc-link-arg=-Wl,-export_dynamic");
            if env::var_os("CARGO_FEATURE_ICU").is_some() {
                println!("cargo:rustc-link-lib=c++");
            }
        }
        Ok("windows") => {
            println!("cargo:rustc-link-lib=ws2_32");
            println!("cargo:rustc-link-lib=secur32");
            println!("cargo:rustc-link-lib=advapi32");
            println!("cargo:rustc-link-lib=crypt32");
            println!("cargo:rustc-link-lib=bcrypt");
        }
        _ => {
            println!("cargo:rustc-link-arg=-Wl,--export-dynamic");
            if env::var_os("CARGO_FEATURE_ICU").is_some() {
                println!("cargo:rustc-link-lib=stdc++");
            }
        }
    }
}

include!("src/target_support.rs");

fn validate_target() {
    let target = env::var("TARGET").unwrap_or_default();
    if env::var("PGLITE_ALLOW_UNSUPPORTED_TARGET").as_deref() == Ok("1")
        && env::var_os("PGLITE_LIB_DIR").is_some()
    {
        return;
    }

    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let abi = env::var("CARGO_CFG_TARGET_ABI").unwrap_or_default();

    if supported_target(&os, &arch, &target_env, &abi) {
        return;
    }
    if let Some(message) = unsupported_target_message(&os, &target_env, &abi, &target) {
        panic!("{message}");
    }
    panic!("{}", generic_unsupported_target_message(&target));
}

fn has_engine_archive(dir: &Path) -> bool {
    dir.join("libpglite.a").exists() || dir.join("libpglite.a.zst").exists()
}

fn has_runtime_tar(dir: &Path) -> bool {
    dir.join("pglite-runtime.tar").exists() || dir.join("pglite-runtime.tar.zst").exists()
}

fn variant_subdir() -> &'static str {
    if env::var_os("CARGO_FEATURE_ICU").is_some() {
        "icu"
    } else {
        ""
    }
}

fn asset_stem() -> &'static str {
    if env::var_os("CARGO_FEATURE_ICU").is_some() {
        "pglite-icu"
    } else {
        "pglite"
    }
}

fn resolve_lib_dir() -> PathBuf {
    if let Ok(raw) = env::var("PGLITE_LIB_DIR") {
        let dir = PathBuf::from(&raw);
        if !has_engine_archive(&dir) || !has_runtime_tar(&dir) {
            panic!(
                "PGLITE_LIB_DIR (`{}`) does not contain both libpglite.a[.zst] and pglite-runtime.tar[.zst]",
                dir.display()
            );
        }
        return dir;
    }

    if let Some(dir) = artifact_lib_dir() {
        return dir;
    }

    let local = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../../native/out")
        .join(variant_subdir());
    if has_engine_archive(&local) && has_runtime_tar(&local) {
        return local;
    }

    download_or_load_cached()
}

fn artifact_lib_dir() -> Option<PathBuf> {
    if env::var_os("CARGO_FEATURE_ICU").is_some() {
        return None;
    }
    for (key, val) in env::vars() {
        if key.starts_with("DEP_PGLITE_LIB_") && key.ends_with("_ROOT") {
            let dir = PathBuf::from(val).join("lib");
            if has_engine_archive(&dir) && has_runtime_tar(&dir) {
                return Some(dir);
            }
        }
    }
    None
}

fn cache_dir() -> PathBuf {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(env::temp_dir)
        .join(".cache/super-pglite-rs")
        .join(ENGINE_TAG)
        .join(env::var("TARGET").unwrap())
        .join(variant_subdir())
}

fn download_allowed() -> bool {
    let offline = env::var("CARGO_NET_OFFLINE").as_deref() == Ok("true")
        || env::var("PGLITE_OFFLINE").as_deref() == Ok("1");
    !offline && env::var("PGLITE_ALLOW_DOWNLOAD").as_deref() == Ok("1")
}

fn pinned_sha256(asset: &str) -> Option<&'static str> {
    PINNED_ASSET_SHA256
        .iter()
        .find(|(name, _)| *name == asset)
        .map(|(_, hash)| *hash)
}

fn verify_cache_marker(cache: &Path) -> bool {
    let marker = cache.join(".verified.sha256");
    let Ok(text) = fs::read_to_string(&marker) else {
        return false;
    };
    let lib_a = cache.join("libpglite.a");
    let runtime_tar = cache.join("pglite-runtime.tar");
    if !lib_a.is_file() || !runtime_tar.is_file() {
        return false;
    }
    let mut recorded_lib = None;
    let mut recorded_tar = None;
    for line in text.lines() {
        if let Some((hash, name)) = line.split_once("  ") {
            match name.trim() {
                "libpglite.a" => recorded_lib = Some(hash.trim()),
                "pglite-runtime.tar" => recorded_tar = Some(hash.trim()),
                _ => {}
            }
        }
    }
    match (recorded_lib, recorded_tar) {
        (Some(l), Some(t)) => sha256_file(&lib_a) == l && sha256_file(&runtime_tar) == t,
        _ => false,
    }
}

fn write_cache_marker(cache: &Path) {
    let lib_hash = sha256_file(&cache.join("libpglite.a"));
    let tar_hash = sha256_file(&cache.join("pglite-runtime.tar"));
    let body = format!("{lib_hash}  libpglite.a\n{tar_hash}  pglite-runtime.tar\n");
    let _ = fs::write(cache.join(".verified.sha256"), body);
}

fn download_or_load_cached() -> PathBuf {
    let target = env::var("TARGET").unwrap();
    let cache = cache_dir();

    if verify_cache_marker(&cache) {
        return cache;
    }

    if cache.exists() {
        eprintln!(
            "cargo:warning=clearing unverified or corrupted pglite cache at {}",
            cache.display()
        );
        let _ = fs::remove_dir_all(&cache);
    }

    if !download_allowed() {
        panic!(
            "no prebuilt super-pglite-rs native engine found for target `{target}` \
             (checked PGLITE_LIB_DIR, packaged artifact crate, local native/out, and verified cache `{}`). \
             Build locally with ./native/build-libpglite.sh, set PGLITE_LIB_DIR, or set PGLITE_ALLOW_DOWNLOAD=1.",
            cache.display()
        );
    }

    let asset = format!("{}-{target}.tar.gz", asset_stem());
    let staging = cache.with_file_name(format!(
        "{}.staging-{}",
        cache.file_name().unwrap().to_string_lossy(),
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging).expect("cannot create cache staging dir");

    let url = format!("{RELEASE_BASE}/{ENGINE_TAG}/{asset}");
    let tarball = staging.join(&asset);
    let sha_file = staging.join(format!("{asset}.sha256"));

    fetch(&url, &tarball);
    fetch(&format!("{url}.sha256"), &sha_file);
    verify_downloaded_asset(&asset, &tarball, &sha_file);

    unpack_tar_gz_safe(&tarball, &staging);
    write_cache_marker(&staging);

    if cache.exists() {
        let _ = fs::remove_dir_all(&cache);
    }
    if let Some(parent) = cache.parent() {
        fs::create_dir_all(parent).expect("cannot create cache parent dir");
    }
    if fs::rename(&staging, &cache).is_err() && !verify_cache_marker(&cache) {
        let _ = fs::remove_dir_all(&staging);
        panic!(
            "failed to stage downloaded engine cache at {}",
            cache.display()
        );
    }
    let _ = fs::remove_dir_all(&staging);
    cache
}

fn verify_downloaded_asset(asset: &str, tarball: &Path, sha_file: &Path) {
    let actual = sha256_file(tarball);
    let remote_expected = fs::read_to_string(sha_file)
        .expect("cannot read checksum file")
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert_eq!(
        remote_expected, actual,
        "remote checksum mismatch for {asset}"
    );

    if let Some(pinned) = pinned_sha256(asset) {
        assert_eq!(
            pinned.to_ascii_lowercase(),
            actual,
            "pinned SHA-256 mismatch for {asset}: expected {pinned}, got {actual}"
        );
    } else if env::var("PGLITE_ALLOW_UNVERIFIED_DOWNLOAD").as_deref() != Ok("1") {
        panic!(
            "no pinned SHA-256 checksum recorded for `{asset}` under `{ENGINE_TAG}`; \
             refusing TOFU-only download without PGLITE_ALLOW_UNVERIFIED_DOWNLOAD=1"
        );
    }
}

fn prepare_static_lib(lib_dir: &Path) -> PathBuf {
    let plain = lib_dir.join("libpglite.a");
    if plain.exists() {
        println!("cargo:rerun-if-changed={}", plain.display());
        return lib_dir.to_path_buf();
    }
    let zst = lib_dir.join("libpglite.a.zst");
    if zst.exists() {
        println!("cargo:rerun-if-changed={}", zst.display());
        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let dst = out_dir.join("libpglite.a");
        zstd_decompress_cached(&zst, &dst);
        return out_dir;
    }
    panic!("no libpglite.a or libpglite.a.zst in {}", lib_dir.display());
}

fn prepare_runtime_tar(lib_dir: &Path) -> PathBuf {
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let base_tar = resolve_base_tar(lib_dir, &out_dir);

    let enabled: Vec<&str> = EXTENSIONS
        .iter()
        .filter(|(_, flag)| env::var_os(flag).is_some())
        .map(|(name, _)| *name)
        .collect();

    let dest = out_dir.join("pglite-runtime.tar");
    if enabled.is_empty() {
        copy_if_changed(&base_tar, &dest);
        return dest;
    }

    let target = env::var("TARGET").unwrap();
    let mut ext_tars = Vec::with_capacity(enabled.len());
    for name in &enabled {
        let ext_tar = resolve_ext_tar(name, &target, lib_dir);
        println!("cargo:rerun-if-changed={}", ext_tar.display());
        ext_tars.push(ext_tar);
    }

    merge_runtime_tars(&base_tar, &ext_tars, &dest);
    dest
}

fn resolve_base_tar(lib_dir: &Path, out_dir: &Path) -> PathBuf {
    let plain = lib_dir.join("pglite-runtime.tar");
    if plain.exists() {
        println!("cargo:rerun-if-changed={}", plain.display());
        return plain;
    }
    let zst = lib_dir.join("pglite-runtime.tar.zst");
    if zst.exists() {
        println!("cargo:rerun-if-changed={}", zst.display());
        let dst = out_dir.join("pglite-runtime-base.tar");
        zstd_decompress_cached(&zst, &dst);
        return dst;
    }
    panic!(
        "no pglite-runtime.tar or pglite-runtime.tar.zst in {}",
        lib_dir.display()
    );
}

fn resolve_ext_tar(name: &str, target: &str, lib_dir: &Path) -> PathBuf {
    let zst_asset = format!("pglite-ext-{name}-{target}.tar.zst");
    let local_zst = lib_dir.join(&zst_asset);
    if local_zst.exists() {
        return local_zst;
    }
    let asset = format!("pglite-ext-{name}-{target}.tar.gz");
    let local = lib_dir.join(&asset);
    if local.exists() {
        return local;
    }
    let cache = cache_dir();
    let cached = cache.join(&asset);
    let cached_sha = cache.join(format!("{asset}.sha256"));
    if cached.is_file() && cached_sha.is_file() {
        let recorded = fs::read_to_string(&cached_sha)
            .unwrap_or_default()
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let actual = sha256_file(&cached);
        let pin_ok = pinned_sha256(&asset)
            .map(|p| p.eq_ignore_ascii_case(&actual))
            .unwrap_or_else(|| env::var("PGLITE_ALLOW_UNVERIFIED_DOWNLOAD").as_deref() == Ok("1"));
        if !recorded.is_empty() && recorded == actual && pin_ok {
            return cached;
        }
        let _ = fs::remove_file(&cached);
        let _ = fs::remove_file(&cached_sha);
    }

    if !download_allowed() {
        panic!(
            "extension archive `{asset}` not found in `{}` or verified cache `{}`. \
             Build extensions with ./native/build-extensions.sh, set PGLITE_LIB_DIR, or set PGLITE_ALLOW_DOWNLOAD=1.",
            lib_dir.display(),
            cache.display()
        );
    }

    fs::create_dir_all(&cache).expect("cannot create extension cache dir");
    let url = format!("{RELEASE_BASE}/{ENGINE_TAG}/{asset}");
    let staging = cache.join(format!("{asset}.part-{}", std::process::id()));
    let staging_sha = cache.join(format!("{asset}.sha256.part-{}", std::process::id()));
    fetch(&url, &staging);
    fetch(&format!("{url}.sha256"), &staging_sha);
    verify_downloaded_asset(&asset, &staging, &staging_sha);
    fs::rename(&staging, &cached).expect("cannot promote extension archive");
    fs::rename(&staging_sha, &cached_sha).expect("cannot promote extension sha256");
    cached
}

fn stamp_file_for(dst: &Path) -> PathBuf {
    PathBuf::from(format!("{}.sha256", dst.display()))
}

fn zstd_decompress_cached(src: &Path, dst: &Path) {
    let src_hash = sha256_file(src);
    let stamp_path = stamp_file_for(dst);
    if dst.is_file() && fs::read_to_string(&stamp_path).ok().as_deref() == Some(&src_hash) {
        return;
    }

    let tmp = PathBuf::from(format!("{}.tmp-{}", dst.display(), std::process::id()));
    let f = File::open(src).unwrap_or_else(|e| panic!("open {}: {e}", src.display()));
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(f)
        .unwrap_or_else(|e| panic!("zstd init for {}: {e}", src.display()));
    let mut out = File::create(&tmp).unwrap_or_else(|e| panic!("create {}: {e}", tmp.display()));
    io::copy(&mut decoder, &mut out)
        .unwrap_or_else(|e| panic!("zstd decode {}: {e}", src.display()));
    out.flush().expect("flush decompressed payload");
    fs::rename(&tmp, dst).unwrap_or_else(|e| panic!("rename {}: {e}", dst.display()));
    fs::write(&stamp_path, src_hash)
        .unwrap_or_else(|e| panic!("write {}: {e}", stamp_path.display()));
}

fn copy_if_changed(src: &Path, dst: &Path) {
    let src_hash = sha256_file(src);
    let stamp = stamp_file_for(dst);
    if dst.is_file() && fs::read_to_string(&stamp).ok().as_deref() == Some(&src_hash) {
        return;
    }
    let tmp = PathBuf::from(format!("{}.tmp-{}", dst.display(), std::process::id()));
    fs::copy(src, &tmp)
        .unwrap_or_else(|e| panic!("copy {} -> {}: {e}", src.display(), tmp.display()));
    fs::rename(&tmp, dst).unwrap_or_else(|e| panic!("rename {}: {e}", dst.display()));
    fs::write(&stamp, src_hash).unwrap_or_else(|e| panic!("write {}: {e}", stamp.display()));
}

fn merge_runtime_tars(base_tar: &Path, ext_tars: &[PathBuf], dest: &Path) {
    let _ = fs::remove_file(stamp_file_for(dest));
    let tmp = PathBuf::from(format!("{}.tmp-{}", dest.display(), std::process::id()));
    {
        let out_file = File::create(&tmp).expect("cannot create merged runtime tar");
        let mut builder = Builder::new(out_file);
        let mut seen_dirs = HashSet::new();

        append_tar_stream(
            File::open(base_tar).expect("open base runtime tar"),
            &mut builder,
            &mut seen_dirs,
        );
        for ext in ext_tars {
            let f = File::open(ext).unwrap_or_else(|e| panic!("open {}: {e}", ext.display()));
            if ext.extension().and_then(|s| s.to_str()) == Some("zst") {
                let dec = ruzstd::decoding::StreamingDecoder::new(f)
                    .unwrap_or_else(|e| panic!("zstd init for {}: {e}", ext.display()));
                append_tar_stream(dec, &mut builder, &mut seen_dirs);
            } else {
                append_tar_stream(GzDecoder::new(f), &mut builder, &mut seen_dirs);
            }
        }
        builder.finish().expect("finish merged runtime tar");
    }
    fs::rename(&tmp, dest).expect("rename merged runtime tar");
}

fn append_tar_stream<R: Read, W: Write>(
    reader: R,
    builder: &mut Builder<W>,
    seen_dirs: &mut HashSet<PathBuf>,
) {
    let mut archive = Archive::new(reader);
    let entries = archive.entries().expect("read tar entries");
    for entry in entries {
        let mut entry = entry.expect("read tar entry");
        let rel = sanitize_tar_rel_path(&entry.path().expect("tar entry path"));
        if rel.as_os_str().is_empty() {
            continue;
        }
        let kind = entry.header().entry_type();
        match kind {
            EntryType::Directory => {
                if !seen_dirs.insert(rel.clone()) {
                    continue;
                }
                let mut hdr = clone_clean_header(entry.header());
                builder
                    .append_data(&mut hdr, &rel, io::empty())
                    .expect("append dir");
            }
            EntryType::Regular => {
                let mut hdr = clone_clean_header(entry.header());
                builder
                    .append_data(&mut hdr, &rel, &mut entry)
                    .expect("append file");
            }
            EntryType::Symlink => {
                let link_name = entry
                    .link_name()
                    .expect("read symlink target")
                    .expect("symlink missing target");
                validate_relative_symlink(&rel, &link_name);
                let mut hdr = clone_clean_header(entry.header());
                hdr.set_size(0);
                builder
                    .append_link(&mut hdr, &rel, &link_name)
                    .expect("append symlink");
            }
            EntryType::Link => {
                let link_name = entry
                    .link_name()
                    .expect("read hardlink target")
                    .expect("hardlink missing target");
                let clean_target = sanitize_tar_rel_path(&link_name);
                assert!(
                    !clean_target.as_os_str().is_empty(),
                    "empty hardlink target for `{}`",
                    rel.display()
                );
                let mut hdr = clone_clean_header(entry.header());
                hdr.set_size(0);
                builder
                    .append_link(&mut hdr, &rel, &clean_target)
                    .expect("append hardlink");
            }
            other => panic!(
                "unsupported tar entry `{}` of type {:?}",
                rel.display(),
                other
            ),
        }
    }
}

fn clone_clean_header(src: &Header) -> Header {
    let mut hdr = Header::new_ustar();
    hdr.set_entry_type(src.entry_type());
    hdr.set_mode(src.mode().unwrap_or(0o644));
    hdr.set_size(src.size().unwrap_or(0));
    hdr.set_mtime(src.mtime().unwrap_or(0));
    hdr.set_uid(0);
    hdr.set_gid(0);
    hdr.set_cksum();
    hdr
}

fn unpack_tar_gz_safe(tarball: &Path, dest: &Path) {
    let f = File::open(tarball).expect("open tarball");
    let mut archive = Archive::new(GzDecoder::new(f));
    for entry in archive.entries().expect("read tarball entries") {
        let mut entry = entry.expect("read tarball entry");
        let rel = sanitize_tar_rel_path(&entry.path().expect("entry path"));
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest.join(&rel);
        match entry.header().entry_type() {
            EntryType::Directory => fs::create_dir_all(&target).expect("create extracted dir"),
            EntryType::Regular => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).expect("create extracted parent");
                }
                let mut out = File::create(&target).expect("create extracted file");
                io::copy(&mut entry, &mut out).expect("write extracted file");
                #[cfg(unix)]
                if let Ok(mode) = entry.header().mode() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
                }
            }
            other => panic!(
                "unsafe or unsupported archive entry `{}` ({:?})",
                rel.display(),
                other
            ),
        }
    }
}

fn sanitize_tar_rel_path(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                panic!("unsafe archive path `{}`", path.display())
            }
        }
    }
    clean
}

fn validate_relative_symlink(link_path: &Path, target: &Path) {
    if target.is_absolute() {
        panic!(
            "unsafe absolute symlink `{}` -> `{}`",
            link_path.display(),
            target.display()
        );
    }
    let mut depth: isize = link_path
        .parent()
        .map(|p| {
            p.components()
                .filter(|c| matches!(c, Component::Normal(_)))
                .count() as isize
        })
        .unwrap_or(0);
    for comp in target.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    panic!(
                        "symlink escapes archive root: `{}` -> `{}`",
                        link_path.display(),
                        target.display()
                    );
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                panic!(
                    "unsafe symlink target `{}` -> `{}`",
                    link_path.display(),
                    target.display()
                );
            }
        }
    }
}

fn fetch(url: &str, dest: &Path) {
    let status = Command::new("curl")
        .args(["-fsSL", "--retry", "3", "-o", dest.to_str().unwrap(), url])
        .status()
        .expect("failed to run curl; install curl or set PGLITE_LIB_DIR");
    assert!(
        status.success(),
        "failed to download {url}; build locally with ./native/build-libpglite.sh or set PGLITE_LIB_DIR"
    );
}

fn sha256_file(path: &Path) -> String {
    let mut file = File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).expect("read file for sha256");
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn enabled_feature_list() -> String {
    let mut active = Vec::new();
    for (flag, name) in [
        ("CARGO_FEATURE_ICU", "icu"),
        ("CARGO_FEATURE_PGCRYPTO", "pgcrypto"),
        ("CARGO_FEATURE_PGVECTOR", "pgvector"),
    ] {
        if env::var_os(flag).is_some() {
            active.push(name);
        }
    }
    if active.is_empty() {
        "core".to_string()
    } else {
        active.join(",")
    }
}

fn compute_native_patch_digest() -> String {
    let native_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../native");
    let patches_dir = native_dir.join("patches");
    if !patches_dir.is_dir() {
        return "packaged".to_string();
    }
    let mut paths = Vec::new();
    if let Ok(rd) = fs::read_dir(&patches_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("patch") {
                paths.push(p);
            }
        }
    }
    paths.sort();
    for rel in [
        "build-libpglite.sh",
        "build-extensions.sh",
        "pglite_native.c",
        "pglite_native.h",
        "pglite_reset.c",
        "pglite_static_ext.c",
    ] {
        let p = native_dir.join(rel);
        if p.is_file() {
            paths.push(p);
        }
    }
    let mut hasher = Sha256::new();
    for path in paths {
        println!("cargo:rerun-if-changed={}", path.display());
        if let Ok(bytes) = fs::read(&path) {
            hasher.update(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .as_bytes(),
            );
            hasher.update(b"\0");
            hasher.update(&bytes);
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Stable identity of the prepared engine, derived from the engine inputs
/// (version, source, patches, enabled features, glue sources) instead of the
/// artifact bytes: archive and tar metadata differ on every rebuild, and a
/// fingerprint that changes per rebuild would re-extract the runtime into a
/// fresh temp directory on every build.
fn compute_artifact_fingerprint(
    patch_digest: &str,
    engine_features: &str,
    target: &str,
    lib_dir: &Path,
) -> String {
    let mut hasher = Sha256::new();
    for part in [
        PG_VERSION,
        PG_MAJOR,
        PG_SOURCE_COMMIT,
        ENGINE_TAG,
        patch_digest,
        engine_features,
        target,
    ] {
        hasher.update(part.as_bytes());
        hasher.update(b"|");
    }
    // The glue sources sit beside the artifacts in a development checkout and
    // are baked into the packaged artifacts elsewhere.
    let mut sources: Vec<PathBuf> = match lib_dir.parent() {
        Some(dir) => std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.is_file() && path.extension().is_some_and(|ext| ext == "c" || ext == "h")
            })
            .collect(),
        None => Vec::new(),
    };
    sources.sort();
    for source in sources {
        hasher.update(b"src:");
        hasher.update(source.file_name().unwrap_or_default().as_encoded_bytes());
        if let Ok(bytes) = std::fs::read(&source) {
            hasher.update(&bytes);
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

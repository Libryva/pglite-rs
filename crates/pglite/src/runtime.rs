use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::engine::try_lock_exclusive;
use crate::error::Error;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

const MANIFEST: &str = ".manifest";
const MARKER: &str = ".extracted";
const RUNTIME_PREFIX: &str = "pglite-rs-runtime-";

pub(crate) fn resolve_runtime_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    if let Ok(dir) = std::env::var("PGLITE_RUNTIME_DIR") {
        return PathBuf::from(dir);
    }
    std::env::temp_dir().join(format!(
        "pglite-rs-runtime-{}-{:x}",
        env!("CARGO_PKG_VERSION"),
        crate::engine::Engine::runtime_fingerprint()
    ))
}

pub(crate) struct RuntimeLease {
    _file: File,
}

fn lock_path(runtime_dir: &Path) -> PathBuf {
    let name = runtime_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pglite-runtime".to_string());
    runtime_dir.with_file_name(format!("{name}.lock"))
}

fn open_lock_file(runtime_dir: &Path) -> Result<File, Error> {
    let path = lock_path(runtime_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?)
}

#[cfg(unix)]
fn try_lock_shared(file: &File) -> std::io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock {
        Ok(false)
    } else {
        Err(err)
    }
}

#[cfg(unix)]
fn convert_to_shared(file: &File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn try_lock_shared(file: &File) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: *mut std::ffi::c_void,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LockFileEx(
            h_file: *mut std::ffi::c_void,
            flags: u32,
            reserved: u32,
            bytes_low: u32,
            bytes_high: u32,
            overlapped: *mut Overlapped,
        ) -> i32;
    }
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    let mut overlapped = Overlapped {
        internal: 0,
        internal_high: 0,
        offset: 0,
        offset_high: 0,
        h_event: std::ptr::null_mut(),
    };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok != 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION) {
        Ok(false)
    } else {
        Err(err)
    }
}

#[cfg(windows)]
fn convert_to_shared(file: &File) -> std::io::Result<()> {
    use crate::engine::unlock_exclusive;
    unlock_exclusive(file)?;
    if try_lock_shared(file)? {
        Ok(())
    } else {
        Err(std::io::Error::other(
            "another process holds the runtime lock exclusively",
        ))
    }
}

fn marker_fingerprint() -> String {
    format!(
        "{}-{:x}",
        env!("CARGO_PKG_VERSION"),
        crate::engine::Engine::runtime_fingerprint()
    )
}

fn fast_check(runtime_dir: &Path) -> bool {
    let marker_ok = std::fs::read_to_string(runtime_dir.join(MARKER))
        .map(|content| content.trim() == marker_fingerprint())
        .unwrap_or(false);
    if !marker_ok {
        return false;
    }
    let initdb = runtime_dir.join(format!("bin/initdb{}", std::env::consts::EXE_SUFFIX));
    let postgres = runtime_dir.join(format!("bin/postgres{}", std::env::consts::EXE_SUFFIX));
    initdb.is_file() && postgres.is_file()
}

fn metadata_check(runtime_dir: &Path) -> bool {
    let Ok(manifest) = std::fs::read_to_string(runtime_dir.join(MANIFEST)) else {
        return false;
    };
    for line in manifest.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(kind), Some(meta), Some(rel)) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        let path = runtime_dir.join(rel);
        match kind {
            "F" => {
                let expected: u64 = meta
                    .split(':')
                    .next()
                    .and_then(|size| size.parse().ok())
                    .unwrap_or(u64::MAX);
                match std::fs::metadata(&path) {
                    Ok(stat) if stat.is_file() && stat.len() == expected => {}
                    _ => return false,
                }
            }
            "D" => {
                if !path.is_dir() {
                    return false;
                }
            }
            "L" => match std::fs::read_link(&path) {
                Ok(target) if target == Path::new(meta) => {}
                _ => return false,
            },
            _ => return false,
        }
    }
    true
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn write_manifest(root: &Path, manifest_path: &Path) -> Result<(), Error> {
    let mut lines = Vec::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(rel_dir) = stack.pop() {
        for entry in std::fs::read_dir(root.join(&rel_dir))? {
            let entry = entry?;
            let rel = rel_dir.join(entry.file_name());
            if rel == Path::new(MANIFEST) || rel == Path::new(MARKER) {
                continue;
            }
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                lines.push(format!("D\t\t{rel_str}"));
                stack.push(rel);
            } else if file_type.is_symlink() {
                let target = std::fs::read_link(entry.path())?;
                lines.push(format!("L\t{}\t{rel_str}", target.to_string_lossy()));
            } else if file_type.is_file() {
                let size = entry.metadata()?.len();
                lines.push(format!(
                    "F\t{size}:{}\t{rel_str}",
                    hash_file(&entry.path())?
                ));
            }
        }
    }
    lines.sort();
    let mut file = File::create(manifest_path)?;
    for line in lines {
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
    }
    Ok(())
}

/// Fully verifies the extracted runtime against its cryptographic manifest.
/// `None` uses the default runtime directory. Returns false when any file
/// is missing, changed, or has an unexpected size.
pub fn verify_runtime(runtime_dir: Option<&Path>) -> Result<bool, Error> {
    let runtime_dir = &resolve_runtime_dir(runtime_dir);
    if !fast_check(runtime_dir) || !metadata_check(runtime_dir) {
        return Ok(false);
    }
    let Ok(manifest) = std::fs::read_to_string(runtime_dir.join(MANIFEST)) else {
        return Ok(false);
    };
    for line in manifest.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(kind), Some(meta), Some(rel)) = (parts.next(), parts.next(), parts.next()) else {
            return Ok(false);
        };
        if kind != "F" {
            continue;
        }
        let Some(expected) = meta.split(':').nth(1) else {
            return Ok(false);
        };
        match hash_file(&runtime_dir.join(rel)) {
            Ok(actual) if actual == expected => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

fn unique_staging(runtime_dir: &Path) -> PathBuf {
    let name = runtime_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pglite-runtime".to_string());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    runtime_dir.with_file_name(format!(
        "{name}.staging-{}-{}-{nanos}",
        std::process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::SeqCst)
    ))
}

fn remove_stale_staging(runtime_dir: &Path) {
    let name = runtime_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let prefix = format!("{name}.staging-");
    let Some(parent) = runtime_dir.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let entry_name = entry.file_name().to_string_lossy().into_owned();
        if entry_name.starts_with(&prefix) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn extract(runtime_dir: &Path) -> Result<(), Error> {
    remove_stale_staging(runtime_dir);
    let staging = unique_staging(runtime_dir);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let result = (|| -> Result<(), Error> {
        let mut archive = tar::Archive::new(crate::RUNTIME_TAR);
        archive.unpack(&staging)?;
        write_manifest(&staging, &staging.join(MANIFEST))?;
        std::fs::write(staging.join(MARKER), marker_fingerprint())?;
        match std::fs::rename(&staging, runtime_dir) {
            Ok(()) => Ok(()),
            Err(_) if fast_check(runtime_dir) => Ok(()),
            Err(err) => Err(Error::Boot(format!(
                "runtime extraction could not be promoted: {err}"
            ))),
        }
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

pub(crate) fn ensure_runtime(runtime_dir: &Path) -> Result<RuntimeLease, Error> {
    if fast_check(runtime_dir) && metadata_check(runtime_dir) {
        let file = open_lock_file(runtime_dir)?;
        if try_lock_shared(&file)? {
            return Ok(RuntimeLease { _file: file });
        }
        // An extraction or cleanup holds the lock exclusively; fall through
        // to the exclusive path which waits for it.
    }

    let file = open_lock_file(runtime_dir)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if try_lock_exclusive(&file)? {
            break;
        }
        if fast_check(runtime_dir)
            && metadata_check(runtime_dir)
            && (try_lock_shared(&file)? || convert_to_shared(&file).is_ok())
        {
            return Ok(RuntimeLease { _file: file });
        }
        if std::time::Instant::now() >= deadline {
            return Err(Error::Boot(format!(
                "timed out waiting for the runtime lock on `{}`",
                runtime_dir.display()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    let healthy = fast_check(runtime_dir) && metadata_check(runtime_dir);
    if !healthy {
        if runtime_dir.exists() {
            std::fs::remove_dir_all(runtime_dir)?;
        }
        extract(runtime_dir)?;
    }
    convert_to_shared(&file)?;
    Ok(RuntimeLease { _file: file })
}

/// Removes extracted runtimes nobody is using, returning how many were
/// removed. A runtime is in use while any process holds its lease; unknown
/// files and data directories are never touched. `None` uses the default
/// runtime directory.
pub fn cleanup_unused_runtimes(runtime_dir: Option<&Path>) -> Result<usize, Error> {
    let runtime_dir = &resolve_runtime_dir(runtime_dir);
    let Some(parent) = runtime_dir.parent() else {
        return Ok(0);
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Ok(0);
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(RUNTIME_PREFIX) || name.contains(".staging-") {
            continue;
        }
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let candidate = entry.path();
        let Ok(lock_file) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path(&candidate))
        else {
            continue;
        };
        if !try_lock_exclusive(&lock_file)? {
            continue;
        }
        if std::fs::remove_dir_all(&candidate).is_ok() {
            removed += 1;
        }
        let _ = crate::engine::unlock_exclusive(&lock_file);
        drop(lock_file);
        let _ = std::fs::remove_file(lock_path(&candidate));
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_verify_and_repair() {
        let base = std::env::temp_dir().join(format!(
            "pglite-runtime-test-{}-{}",
            std::process::id(),
            STAGING_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let runtime = base.join("pglite-rs-runtime-test");

        let lease = ensure_runtime(&runtime).unwrap();
        assert!(fast_check(&runtime));
        assert!(metadata_check(&runtime));
        assert!(verify_runtime(Some(&runtime)).unwrap());
        drop(lease);

        // Corrupt one payload file; metadata (size) changes -> repair.
        let postgres = runtime.join(format!("bin/postgres{}", std::env::consts::EXE_SUFFIX));
        let original_len = std::fs::metadata(&postgres).unwrap().len();
        std::fs::write(&postgres, b"corrupted").unwrap();
        let lease = ensure_runtime(&runtime).unwrap();
        assert!(verify_runtime(Some(&runtime)).unwrap());
        assert_eq!(std::fs::metadata(&postgres).unwrap().len(), original_len);
        drop(lease);

        // Corrupt content preserving size -> metadata check passes but
        // full verification detects it.
        let initdb = runtime.join(format!("bin/initdb{}", std::env::consts::EXE_SUFFIX));
        let mut bytes = std::fs::read(&initdb).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xff;
        std::fs::write(&initdb, &bytes).unwrap();
        assert!(!verify_runtime(Some(&runtime)).unwrap());

        // Lease-protected cleanup removes only unlocked runtimes.
        let lease = ensure_runtime(&runtime).unwrap();
        assert_eq!(cleanup_unused_runtimes(Some(&runtime)).unwrap(), 0);
        drop(lease);
        assert_eq!(cleanup_unused_runtimes(Some(&runtime)).unwrap(), 1);
        assert!(!runtime.exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}

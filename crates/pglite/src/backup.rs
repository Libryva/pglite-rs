use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::engine::try_lock_exclusive;
use crate::error::Error;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

const MANIFEST_FILE: &str = "MANIFEST";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone)]
pub struct BackupManifest {
    pub format_version: u32,
    pub pg_version: String,
    pub engine: String,
    pub created_unix_secs: u64,
    pub entries: Vec<ManifestEntry>,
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

impl BackupManifest {
    fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("format {}\n", self.format_version));
        out.push_str(&format!("pg_version {}\n", self.pg_version));
        out.push_str(&format!("engine {}\n", self.engine));
        out.push_str(&format!("created {}\n", self.created_unix_secs));
        for entry in &self.entries {
            out.push_str(&format!(
                "F {} {} {}\n",
                entry.size, entry.sha256, entry.path
            ));
        }
        out
    }

    fn parse(text: &str) -> Result<BackupManifest, Error> {
        let malformed = || Error::Boot("malformed backup manifest".into());
        let mut manifest = BackupManifest {
            format_version: 0,
            pg_version: String::new(),
            engine: String::new(),
            created_unix_secs: 0,
            entries: Vec::new(),
        };
        for line in text.lines() {
            if let Some(path) = line.strip_prefix("F ") {
                let mut parts = path.splitn(3, ' ');
                let (Some(size), Some(sha), Some(path)) =
                    (parts.next(), parts.next(), parts.next())
                else {
                    return Err(malformed());
                };
                manifest.entries.push(ManifestEntry {
                    path: path.to_string(),
                    size: size.parse().map_err(|_| malformed())?,
                    sha256: sha.to_string(),
                });
                continue;
            }
            let mut parts = line.splitn(2, ' ');
            let (Some(key), Some(value)) = (parts.next(), parts.next()) else {
                return Err(malformed());
            };
            match key {
                "format" => manifest.format_version = value.parse().map_err(|_| malformed())?,
                "pg_version" => manifest.pg_version = value.to_string(),
                "engine" => manifest.engine = value.to_string(),
                "created" => manifest.created_unix_secs = value.parse().map_err(|_| malformed())?,
                _ => return Err(malformed()),
            }
        }
        if manifest.format_version != FORMAT_VERSION {
            return Err(Error::Boot(format!(
                "unsupported backup manifest format {}",
                manifest.format_version
            )));
        }
        Ok(manifest)
    }

    /// Verifies every recorded file exists with its recorded size and hash.
    pub fn verify(&self, root: &Path) -> Result<(), Error> {
        for entry in &self.entries {
            let path = root.join(&entry.path);
            let meta = std::fs::metadata(&path)
                .map_err(|_| Error::Boot(format!("backup is missing `{}`", entry.path)))?;
            if meta.len() != entry.size {
                return Err(Error::Boot(format!(
                    "backup file `{}` has size {} (expected {})",
                    entry.path,
                    meta.len(),
                    entry.size
                )));
            }
            let actual = hash_file(&path)?;
            if actual != entry.sha256 {
                return Err(Error::Boot(format!(
                    "backup file `{}` failed its checksum",
                    entry.path
                )));
            }
        }
        Ok(())
    }
}

/// Reads and parses the manifest of a backup directory without hashing.
pub fn read_backup_manifest(backup: impl AsRef<Path>) -> Result<BackupManifest, Error> {
    let text = std::fs::read_to_string(backup.as_ref().join(MANIFEST_FILE))?;
    BackupManifest::parse(&text)
}

/// Parses and fully verifies a backup directory against its manifest.
pub fn verify_backup(backup: impl AsRef<Path>) -> Result<BackupManifest, Error> {
    let backup = backup.as_ref();
    let manifest = read_backup_manifest(backup)?;
    manifest.verify(backup)?;
    Ok(manifest)
}

fn unique_staging(dest: &Path, label: &str) -> PathBuf {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "pglite-backup".to_string());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    dest.with_file_name(format!(
        ".{label}-{name}-{}-{}-{nanos}",
        std::process::id(),
        STAGING_COUNTER.fetch_add(1, Ordering::SeqCst)
    ))
}

fn skip_runtime_state(rel: &Path) -> bool {
    rel == Path::new("postmaster.pid") || rel == Path::new(".pglite.lock")
}

fn copy_tree(
    root: &Path,
    rel_dir: &Path,
    dest_root: &Path,
    entries: &mut Vec<ManifestEntry>,
) -> Result<(), Error> {
    let mut children: Vec<_> = std::fs::read_dir(root.join(rel_dir))?.collect::<Result<_, _>>()?;
    children.sort_by_key(|entry| entry.file_name());
    for entry in children {
        let rel = rel_dir.join(entry.file_name());
        if skip_runtime_state(&rel) || rel == Path::new(MANIFEST_FILE) {
            continue;
        }
        let source = root.join(&rel);
        let target = dest_root.join(&rel);
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            std::fs::create_dir_all(&target)?;
            std::fs::set_permissions(&target, entry.metadata()?.permissions())?;
            copy_tree(root, &rel, dest_root, entries)?;
        } else if file_type.is_symlink() {
            let link_target = std::fs::read_link(&source)?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&link_target, &target)?;
            #[cfg(windows)]
            {
                if file_type.is_dir() {
                    std::os::windows::fs::symlink_dir(&link_target, &target)?;
                } else {
                    std::os::windows::fs::symlink_file(&link_target, &target)?;
                }
            }
        } else if file_type.is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&source, &target)?;
            let sha256 = hash_file(&target)?;
            entries.push(ManifestEntry {
                path: rel.to_string_lossy().replace('\\', "/"),
                size: std::fs::metadata(&target)?.len(),
                sha256,
            });
        }
    }
    Ok(())
}

/// Takes a consistent offline physical snapshot of `data_dir` into `dest`.
///
/// The engine must not be running: the data-directory lock is acquired for
/// the duration, and `dest` must not already exist. The snapshot is staged
/// beside `dest`, hashed file by file into a manifest, and promoted with an
/// atomic rename.
pub fn physical_backup(
    data_dir: impl AsRef<Path>,
    dest: impl AsRef<Path>,
) -> Result<BackupManifest, Error> {
    let data_dir = data_dir.as_ref();
    let dest = dest.as_ref();
    if dest.exists() {
        return Err(Error::InvalidConfig(format!(
            "backup destination `{}` already exists",
            dest.display()
        )));
    }
    if !data_dir.is_dir() {
        return Err(Error::InvalidConfig(format!(
            "data directory `{}` does not exist",
            data_dir.display()
        )));
    }
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(data_dir.join(".pglite.lock"))
        .map_err(|e| Error::Boot(format!("backup: cannot open the data-dir lock: {e}")))?;
    if !try_lock_exclusive(&lock_file)? {
        return Err(Error::DatabaseOwnership(format!(
            "database directory `{}` is in use; close the engine before backing it up",
            data_dir.display()
        )));
    }
    if data_dir.join("postmaster.pid").exists() {
        return Err(Error::DatabaseOwnership(format!(
            "database directory `{}` has a running postmaster",
            data_dir.display()
        )));
    }

    let pg_version = std::fs::read_to_string(data_dir.join("PG_VERSION"))
        .map_err(|_| {
            Error::Boot(format!(
                "`{}` is not a PostgreSQL data directory (missing PG_VERSION)",
                data_dir.display()
            ))
        })?
        .trim()
        .to_string();

    let staging = unique_staging(dest, "pglite-backup-staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let result = (|| -> Result<BackupManifest, Error> {
        let mut entries = Vec::new();
        copy_tree(data_dir, Path::new(""), &staging, &mut entries)
            .map_err(|e| Error::Boot(format!("backup: copying the data directory failed: {e}")))?;
        let manifest = BackupManifest {
            format_version: FORMAT_VERSION,
            pg_version,
            engine: format!(
                "super-pglite-rs {}-{:x}",
                env!("CARGO_PKG_VERSION"),
                crate::engine::Engine::runtime_fingerprint()
            ),
            created_unix_secs: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default(),
            entries,
        };
        let mut file = File::create(staging.join(MANIFEST_FILE))?;
        file.write_all(manifest.render().as_bytes())?;
        drop(file);
        std::fs::rename(&staging, dest)
            .map_err(|e| Error::Boot(format!("backup: promoting the snapshot failed: {e}")))?;
        Ok(manifest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    drop(lock_file);
    result
}

/// Restores a physical backup into `data_dir` after verifying the whole
/// manifest. The target must be absent or an empty directory; the copy is
/// staged beside it and promoted atomically.
pub fn physical_restore(
    backup: impl AsRef<Path>,
    data_dir: impl AsRef<Path>,
) -> Result<BackupManifest, Error> {
    let backup = backup.as_ref();
    let data_dir = data_dir.as_ref();
    let manifest = verify_backup(backup)?;
    if data_dir.exists() {
        let empty = std::fs::read_dir(data_dir)?.next().is_none();
        if !empty {
            return Err(Error::InvalidConfig(format!(
                "restore target `{}` is not empty",
                data_dir.display()
            )));
        }
        std::fs::remove_dir(data_dir)?;
    }
    let staging = unique_staging(data_dir, "pglite-restore-staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging)?;
    let result = (|| -> Result<(), Error> {
        let mut entries = Vec::new();
        copy_tree(backup, Path::new(""), &staging, &mut entries)?;
        let mut expected = manifest.entries.clone();
        expected.sort_by(|a, b| a.path.cmp(&b.path));
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        if entries != expected {
            return Err(Error::Boot(
                "restored tree does not match the backup manifest".into(),
            ));
        }
        std::fs::rename(&staging, data_dir)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(match result {
            Err(error) => error,
            Ok(()) => unreachable!(),
        });
    }
    Ok(manifest)
}

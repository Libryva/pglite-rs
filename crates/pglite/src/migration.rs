use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::Error;

/// Options for migrating a PostgreSQL 17 data directory to the current engine.
#[derive(Debug, Clone)]
pub struct MigrationOptions {
    /// Runtime directory of the old (PostgreSQL 17) engine, containing
    /// `bin/postgres`.
    pub old_runtime_dir: PathBuf,
    /// Existing PostgreSQL 17 data directory.
    pub old_data_dir: PathBuf,
    /// Destination for the migrated cluster; must be absent or empty.
    pub new_data_dir: PathBuf,
    /// Superuser role of the old cluster.
    pub username: String,
    /// Runtime directory of the current engine; `None` uses the default.
    pub runtime_dir: Option<PathBuf>,
}

impl Default for MigrationOptions {
    fn default() -> Self {
        Self {
            old_runtime_dir: PathBuf::new(),
            old_data_dir: PathBuf::new(),
            new_data_dir: PathBuf::new(),
            username: "postgres".into(),
            runtime_dir: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    pub source_version: String,
    pub target_version: String,
    pub migrated: bool,
}

fn runtime_bin(runtime_dir: &Path, name: &str) -> PathBuf {
    runtime_dir
        .join("bin")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn command_output(cmd: &mut Command) -> Result<String, Error> {
    let output = cmd.output().map_err(Error::Io)?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        return Err(Error::Boot(format!(
            "`{:?}` failed ({}): {text}",
            cmd.get_program(),
            output.status
        )));
    }
    Ok(text)
}

/// Dumps the database behind `connection_uri` into `dest` in pg_dump's
/// custom archive format, using the runtime's bundled `pg_dump`.
pub fn logical_export(
    connection_uri: &str,
    dest: impl AsRef<Path>,
    runtime_dir: Option<&Path>,
) -> Result<(), Error> {
    let runtime = crate::runtime::resolve_runtime_dir(runtime_dir);
    let mut cmd = Command::new(runtime_bin(&runtime, "pg_dump"));
    cmd.args(["-Fc", "-f"])
        .arg(dest.as_ref())
        .args(["-d", connection_uri])
        .env("PGCONNECT_TIMEOUT", "30");
    command_output(&mut cmd).map(|_| ())
}

/// Restores an archive produced by [`logical_export`] into the database
/// behind `connection_uri`, using the runtime's bundled `pg_restore`.
/// Fails on the first restore error.
///
/// `connection_uri` must be served by a real PostgreSQL postmaster
/// (multi-process mode, or any external server): the archive replays table
/// data with `COPY FROM STDIN`, which the in-process gateway does not
/// service. Export has no such restriction.
pub fn logical_restore(
    connection_uri: &str,
    src: impl AsRef<Path>,
    runtime_dir: Option<&Path>,
) -> Result<(), Error> {
    let runtime = crate::runtime::resolve_runtime_dir(runtime_dir);
    let mut cmd = Command::new(runtime_bin(&runtime, "pg_restore"));
    cmd.args(["-e", "-d", connection_uri])
        .arg(src.as_ref())
        .env("PGCONNECT_TIMEOUT", "30");
    command_output(&mut cmd).map(|_| ())
}

struct Postmaster {
    child: Child,
    sock_dir: PathBuf,
}

impl Postmaster {
    fn start(
        runtime_dir: &Path,
        data_dir: &Path,
        sock_dir: &Path,
        extra_params: &[&str],
    ) -> Result<Self, Error> {
        std::fs::create_dir_all(sock_dir)?;
        let mut cmd = Command::new(runtime_bin(runtime_dir, "postgres"));
        cmd.arg("-D")
            .arg(data_dir)
            .arg("-k")
            .arg(sock_dir)
            .args(["-c", "listen_addresses="])
            .args(["-c", "fsync=off"]);
        for param in extra_params {
            cmd.args(["-c", param]);
        }
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
        let child = cmd.spawn().map_err(Error::Io)?;
        let postmaster = Self {
            child,
            sock_dir: sock_dir.to_path_buf(),
        };
        postmaster.wait_ready(data_dir)?;
        Ok(postmaster)
    }

    fn wait_ready(&self, data_dir: &Path) -> Result<(), Error> {
        let pidfile = data_dir.join("postmaster.pid");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Ok(text) = std::fs::read_to_string(&pidfile) {
                if text.lines().any(|line| line.trim() == "ready") {
                    return Ok(());
                }
            }
            if Instant::now() >= deadline {
                return Err(Error::Boot(format!(
                    "postmaster on `{}` did not become ready",
                    data_dir.display()
                )));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn uri(&self, username: &str) -> String {
        format!(
            "postgresql://{}@/postgres?host={}",
            username,
            self.sock_dir.display()
        )
    }

    fn stop(mut self) {
        #[cfg(unix)]
        unsafe {
            libc::kill(self.child.id() as i32, libc::SIGINT);
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return;
                }
            }
        }
    }
}

/// Migrates a PostgreSQL 17 cluster to the current engine through a logical
/// dump and restore: boots the old cluster with its own runtime, dumps it
/// with the new `pg_dump`, initializes a fresh target cluster with the new
/// runtime, restores into it, and shuts both postmasters down.
///
/// The old runtime must be a PostgreSQL 17 runtime directory (the previous
/// `super-pglite-rs` payload) and is supplied by the caller. Returns
/// `migrated: false` when the source is already at the target version.
pub fn migrate_pg17_to_18(options: MigrationOptions) -> Result<MigrationReport, Error> {
    #[cfg(windows)]
    {
        let _ = options;
        return Err(Error::InvalidConfig(
            "migration requires a unix host (the embedded postmaster runs on unix sockets)".into(),
        ));
    }
    #[cfg(unix)]
    {
        let new_runtime = crate::runtime::resolve_runtime_dir(options.runtime_dir.as_deref());
        let source_version = std::fs::read_to_string(options.old_data_dir.join("PG_VERSION"))
            .map_err(|_| {
                Error::Boot(format!(
                    "`{}` is not a PostgreSQL data directory",
                    options.old_data_dir.display()
                ))
            })?
            .trim()
            .to_string();
        let target_version = env!("PGLITE_PG_MAJOR").to_string();
        if source_version == target_version {
            return Ok(MigrationReport {
                source_version,
                target_version,
                migrated: false,
            });
        }
        if source_version != "17" {
            return Err(Error::UnsupportedDatabaseVersion {
                found: source_version,
                expected: "17".into(),
                path: options.old_data_dir.clone(),
            });
        }
        if options.new_data_dir.exists() {
            let empty = std::fs::read_dir(&options.new_data_dir)?.next().is_none();
            if !empty {
                return Err(Error::InvalidConfig(format!(
                    "migration target `{}` is not empty",
                    options.new_data_dir.display()
                )));
            }
            std::fs::remove_dir(&options.new_data_dir)?;
        }
        if let Some(parent) = options.new_data_dir.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let work = std::env::temp_dir().join(format!(
            "pgl-migrate-{}-{}",
            std::process::id(),
            crate::random::hex_token(4)?
        ));
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work)?;
        let result = (|| -> Result<MigrationReport, Error> {
            let dump = work.join("migration.dump");
            let old_sock = work.join("old");
            let new_sock = work.join("new");

            let old = Postmaster::start(
                &options.old_runtime_dir,
                &options.old_data_dir,
                &old_sock,
                &[],
            )?;
            let dump_result =
                logical_export(&old.uri(&options.username), &dump, Some(&new_runtime));
            old.stop();
            dump_result?;

            command_output(
                Command::new(runtime_bin(&new_runtime, "initdb"))
                    .arg("-D")
                    .arg(&options.new_data_dir)
                    .arg("--auth=trust")
                    .arg("-U")
                    .arg(&options.username),
            )?;

            let new = Postmaster::start(&new_runtime, &options.new_data_dir, &new_sock, &[])?;
            let restore_result =
                logical_restore(&new.uri(&options.username), &dump, Some(&new_runtime));
            new.stop();
            restore_result?;

            Ok(MigrationReport {
                source_version,
                target_version,
                migrated: true,
            })
        })();
        let _ = std::fs::remove_dir_all(&work);
        result
    }
}

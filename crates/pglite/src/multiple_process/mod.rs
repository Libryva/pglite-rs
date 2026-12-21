//! Multi-process mode: spawns the bundled `bin/postgres` as a child postmaster on a
//! private unix socket (no networking) and pools N connections behind the same
//! `PGlite` API, giving true concurrent sessions with the shared lock table and
//! cross-session MVCC of a regular Postgres.
//!
//! Pool connections self-heal: a worker that hits an IO error reconnects, and if the
//! server is gone the connection leaves the rotation. Acquire waits are bounded by a
//! 30s timeout surfacing [`Error::PoolExhausted`](crate::Error).
//!
//! Parent-death protection: on Linux the postmaster gets `PR_SET_PDEATHSIG`; on
//! macOS a forked supervisor holds a pipe whose write end lives in the host
//! process and kills the postmaster's process group if the host dies. Postmasters
//! stranded by older hosts or SIGKILL races are reclaimed by
//! [`reap_orphaned_postmasters`](crate::reap_orphaned_postmasters) once no live
//! process holds the data directory's lock; abandoned socket dirs under the OS
//! temp dir persist until the OS cleans them.

pub(crate) mod notify;
mod parent_death;
pub(crate) mod pool;

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::db::{Backend, LocaleProvider, PGlite};
use crate::engine::{DataDirLock, Engine};
use crate::error::Error;
use pool::Pool;

static INSTANCE_COUNTER: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Debug)]
pub struct MultiProcessOptions {
    pub username: String,
    pub database: String,
    pub min_connections: usize,
    pub max_connections: usize,
    pub extra_connections: usize,
    pub idle_ttl: Duration,
    pub relaxed_durability: bool,
    pub start_params: Vec<String>,
    pub locale_provider: LocaleProvider,
    pub listen_addresses: Option<String>,
    pub port: Option<u16>,
    pub runtime_dir: Option<PathBuf>,
}

impl MultiProcessOptions {
    /// Selects where the native runtime is extracted. Overrides the
    /// `PGLITE_RUNTIME_DIR` environment variable.
    pub fn with_runtime_dir(mut self, runtime_dir: impl Into<PathBuf>) -> Self {
        self.runtime_dir = Some(runtime_dir.into());
        self
    }
}

impl Default for MultiProcessOptions {
    fn default() -> MultiProcessOptions {
        MultiProcessOptions {
            username: "postgres".into(),
            database: "postgres".into(),
            min_connections: 0,
            max_connections: 5,
            extra_connections: 4,
            idle_ttl: Duration::from_secs(300),
            relaxed_durability: false,
            start_params: Vec::new(),
            locale_provider: LocaleProvider::default(),
            listen_addresses: None,
            port: None,
            runtime_dir: None,
        }
    }
}

pub(crate) struct Server {
    child: Mutex<Child>,
    pid: i32,
    _dir_lock: DataDirLock,
    _runtime_lease: crate::runtime::RuntimeLease,
    _parent_death: parent_death::ParentDeathGuard,
    pub(crate) sock_dir: PathBuf,
    pub(crate) sock_path: PathBuf,
    pub(crate) data_dir: PathBuf,
    pub(crate) tcp_password: Option<String>,
}

impl Server {
    fn spawn(
        runtime_dir: &Path,
        data_dir: &Path,
        options: &MultiProcessOptions,
        pool_size: usize,
        dir_lock: DataDirLock,
        runtime_lease: crate::runtime::RuntimeLease,
    ) -> Result<Arc<Server>, Error> {
        let sock_dir = Engine::ram_backed_dir().join(format!(
            "pgl-{}-{}",
            std::process::id(),
            INSTANCE_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let port = options.port.unwrap_or(5432);
        let tcp_enabled = options
            .listen_addresses
            .as_deref()
            .map(|addresses| !addresses.trim().is_empty())
            .unwrap_or(false);
        let tcp_password = if tcp_enabled {
            Some(crate::random::hex_token(24)?)
        } else {
            None
        };
        let sock_path = sock_dir.join(format!(".s.PGSQL.{port}"));
        if sock_path.as_os_str().len() > 96 {
            return Err(Error::PostmasterStart(format!(
                "socket path too long: {}",
                sock_path.display()
            )));
        }
        std::fs::create_dir_all(&sock_dir)?;
        std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o700))?;

        let mut cmd =
            Command::new(runtime_dir.join(format!("bin/postgres{}", std::env::consts::EXE_SUFFIX)));
        cmd.arg("-D")
            .arg(data_dir)
            .arg("-k")
            .arg(&sock_dir)
            .args([
                "-c",
                &format!(
                    "listen_addresses={}",
                    options.listen_addresses.clone().unwrap_or_default()
                ),
            ])
            .args(["-c", &format!("port={port}")])
            .args([
                "-c",
                &format!(
                    "max_connections={}",
                    pool_size + 2 + options.extra_connections
                ),
            ]);
        if options.relaxed_durability {
            cmd.args(["-c", "fsync=off"]);
        }
        for param in &options.start_params {
            cmd.args(["-c", param]);
        }
        let log = std::fs::File::create(sock_dir.with_extension("log"))?;
        cmd.stdout(Stdio::null()).stderr(log);
        cmd.process_group(0);
        parent_death::arm_pdeathsig(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|e| Error::PostmasterStart(e.to_string()))?;
        let pid = child.id() as i32;
        let parent_death = parent_death::ParentDeathGuard::arm(data_dir, pid)
            .map_err(|e| Error::PostmasterStart(e.to_string()))?;

        let server = Arc::new(Server {
            child: Mutex::new(child),
            pid,
            _dir_lock: dir_lock,
            _runtime_lease: runtime_lease,
            _parent_death: parent_death,
            sock_dir,
            sock_path,
            data_dir: data_dir.to_path_buf(),
            tcp_password,
        });

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            match pool::connect_and_handshake(
                &server.sock_path,
                &options.username,
                &options.database,
            ) {
                Ok(_) => break,
                Err(_) if Instant::now() < deadline => {
                    if let Ok(Some(status)) = server.child.lock().unwrap().try_wait() {
                        return Err(Error::PostmasterStart(format!(
                            "postmaster exited during startup: {status}"
                        )));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    server.terminate();
                    return Err(Error::PostmasterStart(format!(
                        "postmaster never became ready: {e}"
                    )));
                }
            }
        }
        Ok(server)
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_wait()
            .ok()
            .flatten()
            .is_some()
    }

    pub(crate) fn shutdown(&self) {
        unsafe { libc::kill(self.pid, libc::SIGINT) };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match self.child.lock().unwrap().try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                _ => {
                    self.terminate();
                    break;
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.sock_dir);
    }

    fn terminate(&self) {
        unsafe { libc::kill(-self.pid, libc::SIGTERM) };
        std::thread::sleep(Duration::from_millis(200));
        let mut child = self.child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self
            .child
            .lock()
            .unwrap()
            .try_wait()
            .ok()
            .flatten()
            .is_none()
        {
            self.terminate();
        }
        let _ = std::fs::remove_dir_all(&self.sock_dir);
    }
}

impl PGlite {
    pub fn socket_path(&self) -> Option<&Path> {
        match self.backend() {
            Backend::MultiProcess(pool) => Some(&pool.server.sock_path),
            _ => None,
        }
    }

    pub fn tcp_connection_uri(&self) -> Option<String> {
        match self.backend() {
            Backend::MultiProcess(pool) => {
                let password = pool.server.tcp_password.as_deref()?;
                let pidfile =
                    std::fs::read_to_string(pool.server.data_dir.join("postmaster.pid")).ok()?;
                let port = pidfile.lines().nth(3)?.trim();
                Some(format!(
                    "postgresql://{}:{}@127.0.0.1:{}/{}",
                    pool.credentials.0, password, port, pool.credentials.1
                ))
            }
            _ => None,
        }
    }

    pub fn connection_uri(&self) -> Option<String> {
        match self.backend() {
            Backend::MultiProcess(pool) => Some(format!(
                "postgresql://{}@localhost/{}?host={}",
                pool.credentials.0,
                pool.credentials.1,
                pool.server.sock_dir.display()
            )),
            _ => None,
        }
    }

    pub async fn open_multi_process(
        data_dir: impl AsRef<Path>,
        options: MultiProcessOptions,
    ) -> Result<PGlite, Error> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let runtime_dir = crate::runtime::resolve_runtime_dir(options.runtime_dir.as_deref());
        let runtime_lease = crate::runtime::ensure_runtime(&runtime_dir)?;
        let dir_lock = DataDirLock::prepare_and_lock(
            &runtime_dir,
            &data_dir,
            &options.username,
            options.locale_provider,
        )?;

        let pool_size = options.max_connections.max(1);
        let server = Server::spawn(
            &runtime_dir,
            &data_dir,
            &options,
            pool_size,
            dir_lock,
            runtime_lease,
        )?;
        let config = pool::PoolConfig {
            min: options.min_connections.min(pool_size),
            max: pool_size,
            idle_ttl: options.idle_ttl,
        };
        let pool = Pool::start(server, config, &options.username, &options.database)?;
        let tcp_password = pool.server.tcp_password.clone();
        let db = PGlite::assemble(Backend::MultiProcess(Arc::new(pool)), data_dir.clone());
        if let Some(password) = tcp_password {
            configure_tcp_scram(&db, &data_dir, &options.username, &password).await?;
        }
        db.sweep_live_views().await?;
        Ok(db)
    }
}

async fn configure_tcp_scram(
    db: &PGlite,
    data_dir: &Path,
    username: &str,
    password: &str,
) -> Result<(), Error> {
    debug_assert!(password.chars().all(|c| c.is_ascii_hexdigit()));
    let role = format!("\"{}\"", username.replace('"', "\"\""));
    db.exec(&format!("ALTER USER {role} PASSWORD '{password}'"))
        .await?;
    let hba_path = data_dir.join("pg_hba.conf");
    let existing = std::fs::read_to_string(&hba_path)?;
    let tcp_rules = "host all all 0.0.0.0/0 scram-sha-256\nhost all all ::/0 scram-sha-256\n";
    if !existing.starts_with(tcp_rules) {
        std::fs::write(&hba_path, format!("{tcp_rules}{existing}"))?;
    }
    db.query("SELECT pg_reload_conf()", &[]).await?;
    Ok(())
}

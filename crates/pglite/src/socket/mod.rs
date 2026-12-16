use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::db::PGlite;
use crate::engine::Engine;
use crate::error::Error;
use crate::gateway::{serve_client, AuthMode, GatewayDb};

static GATEWAY_COUNTER: AtomicU32 = AtomicU32::new(0);

pub(crate) struct SocketGateway {
    stop: Arc<AtomicBool>,
    sock_dir: PathBuf,
    sock_path: PathBuf,
    uri: String,
    doorman: Option<JoinHandle<()>>,
}

impl PGlite {
    pub(crate) async fn start_gateway(&self) -> Result<SocketGateway, Error> {
        let (server_version, user, database) = self.gateway_identity().await?;

        let sock_dir = Engine::ram_backed_dir().join(format!(
            "pgl-gw-{}-{}",
            std::process::id(),
            GATEWAY_COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let sock_path = sock_dir.join(".s.PGSQL.5432");
        if sock_path.as_os_str().len() > 96 {
            return Err(Error::Protocol(format!(
                "socket path too long: {}",
                sock_path.display()
            )));
        }
        std::fs::create_dir_all(&sock_dir)?;
        std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o700))?;
        let listener = UnixListener::bind(&sock_path)?;

        let uri = format!(
            "postgresql://{}@localhost/{}?host={}",
            user,
            database,
            sock_dir.display()
        );
        let stop = Arc::new(AtomicBool::new(false));
        let (backend, tx_lock, listeners) = self.gateway_parts();
        let doorman_db = GatewayDb {
            backend,
            tx_lock,
            listeners,
        };
        let doorman_stop = stop.clone();
        let doorman = std::thread::Builder::new()
            .name("pglite-socket".into())
            .spawn(move || doorman_loop(doorman_db, listener, doorman_stop, server_version))
            .map_err(Error::Io)?;

        Ok(SocketGateway {
            stop,
            sock_dir,
            sock_path,
            uri,
            doorman: Some(doorman),
        })
    }
}

impl SocketGateway {
    pub(crate) fn uri(&self) -> &str {
        &self.uri
    }

    fn stop_doorman(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.sock_path);
        if let Some(handle) = self.doorman.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !handle.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for SocketGateway {
    fn drop(&mut self) {
        self.stop_doorman();
        let _ = std::fs::remove_dir_all(&self.sock_dir);
    }
}

fn doorman_loop(
    db: GatewayDb,
    listener: UnixListener,
    stop: Arc<AtomicBool>,
    server_version: String,
) {
    while !stop.load(Ordering::SeqCst) {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let _ = serve_client(&db, stream, &stop, &server_version, AuthMode::Trust);
    }
}

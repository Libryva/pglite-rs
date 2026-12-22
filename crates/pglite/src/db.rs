use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;

use bytes::BytesMut;
use fallible_iterator::FallibleIterator;
use futures::channel::oneshot;
use futures::lock::Mutex;
use postgres_protocol::message::backend::Message;
use postgres_protocol::message::frontend;
use postgres_types::{IsNull, ToSql, Type};

use crate::engine::{BootFailure, Engine, EngineCommand, EngineLifecycle, EngineState};
use crate::error::Error;
use crate::row::{Column, Row};

static INPROCESS_STATE: AtomicU8 = AtomicU8::new(EngineState::Uninitialized as u8);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LocaleProvider {
    #[default]
    Libc,
    Icu,
}

#[derive(Clone, Debug)]
pub struct PGliteOptions {
    pub username: String,
    pub database: String,
    pub relaxed_durability: bool,
    pub start_params: Vec<String>,
    pub locale_provider: LocaleProvider,
    pub runtime_dir: Option<std::path::PathBuf>,
}

impl PGliteOptions {
    /// Selects where the native runtime is extracted. Overrides the
    /// `PGLITE_RUNTIME_DIR` environment variable; the default is a
    /// version-fingerprinted directory under the system temp dir.
    pub fn with_runtime_dir(mut self, runtime_dir: impl Into<std::path::PathBuf>) -> Self {
        self.runtime_dir = Some(runtime_dir.into());
        self
    }
}

impl Default for PGliteOptions {
    fn default() -> PGliteOptions {
        PGliteOptions {
            username: "postgres".into(),
            database: "postgres".into(),
            relaxed_durability: false,
            start_params: Vec::new(),
            locale_provider: LocaleProvider::default(),
            runtime_dir: None,
        }
    }
}
static BOOTED: AtomicBool = AtomicBool::new(false);

pub(crate) struct CloseOnDrop {
    cmd_tx: mpsc::Sender<EngineCommand>,
    handle: std::sync::Mutex<Option<JoinHandle<()>>>,
    lifecycle: Arc<EngineLifecycle>,
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        let mut slot = self.handle.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = slot.take() {
            let (reply, _rx) = oneshot::channel();
            let _ = self.cmd_tx.send(EngineCommand::Close { reply });
            let _ = handle.join();
            let final_state = match self.lifecycle.state() {
                EngineState::Poisoned => EngineState::Poisoned,
                _ => {
                    self.lifecycle.set_state(EngineState::Closed);
                    EngineState::Closed
                }
            };
            INPROCESS_STATE.store(final_state as u8, Ordering::SeqCst);
        }
    }
}

pub(crate) type NotificationCallback = Box<dyn Fn(&str) + Send + Sync>;
pub(crate) type ListenerMap = HashMap<String, Vec<(u64, NotificationCallback)>>;

#[derive(Clone)]
pub(crate) enum Backend {
    InProcess {
        cmd_tx: mpsc::Sender<EngineCommand>,
        lifecycle: Arc<EngineLifecycle>,
        close: Arc<CloseOnDrop>,
    },
    #[cfg(feature = "multiple-process")]
    MultiProcess(Arc<crate::multiple_process::pool::Pool>),
}

impl Backend {
    pub(crate) fn state(&self) -> EngineState {
        match self {
            Backend::InProcess { lifecycle, .. } => lifecycle.state(),
            #[cfg(feature = "multiple-process")]
            Backend::MultiProcess(pool) => {
                if pool.server.is_closed() {
                    EngineState::Closed
                } else {
                    EngineState::Ready
                }
            }
        }
    }

    pub(crate) async fn roundtrip(&self, wire: Vec<u8>) -> Result<Vec<u8>, Error> {
        match self {
            Backend::InProcess {
                cmd_tx, lifecycle, ..
            } => {
                match lifecycle.state() {
                    EngineState::Poisoned => {
                        return Err(Error::Poisoned(
                            lifecycle
                                .poison_reason()
                                .unwrap_or_else(|| "engine is poisoned".into()),
                        ));
                    }
                    EngineState::Closing | EngineState::Closed | EngineState::Uninitialized => {
                        return Err(Error::Closed);
                    }
                    EngineState::Initializing | EngineState::Ready => {}
                }
                let (reply, rx) = oneshot::channel();
                cmd_tx
                    .send(EngineCommand::Exec { wire, reply })
                    .map_err(|_| Error::Closed)?;
                let res = rx.await.map_err(|_| Error::Closed)?;
                if lifecycle.state() == EngineState::Poisoned {
                    INPROCESS_STATE.store(EngineState::Poisoned as u8, Ordering::SeqCst);
                }
                res
            }
            #[cfg(feature = "multiple-process")]
            Backend::MultiProcess(pool) => pool.roundtrip(wire).await,
        }
    }

    pub(crate) fn fire_and_forget(&self, wire: Vec<u8>) {
        match self {
            Backend::InProcess {
                cmd_tx, lifecycle, ..
            } => {
                if matches!(
                    lifecycle.state(),
                    EngineState::Ready | EngineState::Initializing
                ) {
                    let (reply, _rx) = oneshot::channel();
                    let _ = cmd_tx.send(EngineCommand::Exec { wire, reply });
                }
            }
            #[cfg(feature = "multiple-process")]
            Backend::MultiProcess(pool) => pool.fire_and_forget(wire),
        }
    }

    pub(crate) async fn close(&self) -> Result<(), Error> {
        match self {
            Backend::InProcess {
                cmd_tx,
                lifecycle,
                close,
            } => {
                let handle = close
                    .handle
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                let Some(handle) = handle else {
                    return Ok(());
                };
                if lifecycle.state() != EngineState::Poisoned {
                    lifecycle.set_state(EngineState::Closing);
                    INPROCESS_STATE.store(EngineState::Closing as u8, Ordering::SeqCst);
                }
                let (reply, rx) = oneshot::channel();
                let _ = cmd_tx.send(EngineCommand::Close { reply });
                let _ = rx.await;
                if handle.join().is_err() {
                    lifecycle.mark_poisoned("engine thread panicked during shutdown");
                    INPROCESS_STATE.store(EngineState::Poisoned as u8, Ordering::SeqCst);
                    return Err(Error::Shutdown(
                        "engine thread panicked during shutdown".into(),
                    ));
                }
                let final_state = match lifecycle.state() {
                    EngineState::Poisoned => EngineState::Poisoned,
                    _ => {
                        lifecycle.set_state(EngineState::Closed);
                        EngineState::Closed
                    }
                };
                INPROCESS_STATE.store(final_state as u8, Ordering::SeqCst);
                Ok(())
            }
            #[cfg(feature = "multiple-process")]
            Backend::MultiProcess(pool) => {
                pool.server.shutdown();
                Ok(())
            }
        }
    }

    pub(crate) fn is_multi_process(&self) -> bool {
        match self {
            Backend::InProcess { .. } => false,
            #[cfg(feature = "multiple-process")]
            Backend::MultiProcess(_) => true,
        }
    }
}

#[derive(Clone)]
pub struct PGlite {
    backend: Backend,
    data_dir: Arc<std::path::PathBuf>,
    tx_lock: Arc<Mutex<()>>,
    listeners: Arc<std::sync::Mutex<ListenerMap>>,
    next_listener: Arc<AtomicU64>,
    live_triggers: Arc<std::sync::Mutex<HashMap<(u32, u32), usize>>>,
    #[cfg(all(unix, feature = "socket"))]
    gateway: Arc<std::sync::Mutex<Option<crate::socket::SocketGateway>>>,
    #[cfg(feature = "tcp-gateway")]
    tcp_gateway: Arc<std::sync::Mutex<Option<crate::gateway::TcpGateway>>>,
    pub(crate) statement_cache: Arc<std::sync::Mutex<crate::api::StatementCache>>,
    _temp_dir: Option<Arc<TempDataDir>>,
}

impl PGlite {
    #[cfg(feature = "multiple-process")]
    pub(crate) fn assemble(backend: Backend, data_dir: std::path::PathBuf) -> PGlite {
        PGlite {
            backend,
            data_dir: Arc::new(data_dir),
            tx_lock: Arc::new(Mutex::new(())),
            listeners: Arc::new(std::sync::Mutex::new(HashMap::new())),
            next_listener: Arc::new(AtomicU64::new(0)),
            live_triggers: Arc::new(std::sync::Mutex::new(HashMap::new())),
            #[cfg(all(unix, feature = "socket"))]
            gateway: Arc::new(std::sync::Mutex::new(None)),
            #[cfg(feature = "tcp-gateway")]
            tcp_gateway: Arc::new(std::sync::Mutex::new(None)),
            statement_cache: Arc::new(std::sync::Mutex::new(crate::api::StatementCache::new())),
            _temp_dir: None,
        }
    }

    pub(crate) async fn serial_guard(&self) -> Option<futures::lock::MutexGuard<'_, ()>> {
        if self.backend.is_multi_process() {
            None
        } else {
            Some(self.tx_lock.lock().await)
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Via<'v> {
    Backend(std::marker::PhantomData<&'v ()>),
    #[cfg(feature = "multiple-process")]
    Pin(&'v crate::multiple_process::pool::PinnedConn),
}

impl Via<'_> {
    pub(crate) fn backend() -> Via<'static> {
        Via::Backend(std::marker::PhantomData)
    }
}

struct TempDataDir(std::path::PathBuf);

impl Drop for TempDataDir {
    fn drop(&mut self) {
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

impl PGlite {
    pub async fn open(data_dir: impl AsRef<Path>) -> Result<PGlite, Error> {
        Self::open_inner(
            data_dir.as_ref().to_path_buf(),
            None,
            PGliteOptions::default(),
        )
        .await
    }

    pub async fn open_with(
        data_dir: impl AsRef<Path>,
        options: PGliteOptions,
    ) -> Result<PGlite, Error> {
        Self::open_inner(data_dir.as_ref().to_path_buf(), None, options).await
    }

    pub async fn open_temp() -> Result<PGlite, Error> {
        let dir = std::env::temp_dir().join(format!(
            "pglite-temp-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        Self::open_inner(
            dir.clone(),
            Some(Arc::new(TempDataDir(dir))),
            PGliteOptions::default(),
        )
        .await
    }

    pub async fn open_temp_with(options: PGliteOptions) -> Result<PGlite, Error> {
        let dir = std::env::temp_dir().join(format!(
            "pglite-temp-{}-{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        Self::open_inner(dir.clone(), Some(Arc::new(TempDataDir(dir))), options).await
    }

    pub fn state(&self) -> EngineState {
        self.backend.state()
    }

    pub fn inprocess_state() -> EngineState {
        EngineState::from_u8(INPROCESS_STATE.load(Ordering::SeqCst))
    }

    async fn open_inner(
        data_dir: std::path::PathBuf,
        temp_dir: Option<Arc<TempDataDir>>,
        options: PGliteOptions,
    ) -> Result<PGlite, Error> {
        Engine::validate_data_dir_version(&data_dir)?;
        if let Err(prev) = INPROCESS_STATE.compare_exchange(
            EngineState::Uninitialized as u8,
            EngineState::Initializing as u8,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            return match EngineState::from_u8(prev) {
                EngineState::Initializing | EngineState::Ready | EngineState::Closing => {
                    Err(Error::AlreadyOpen)
                }
                _ => Err(Error::ReopenUnsupported),
            };
        }
        if BOOTED.load(Ordering::SeqCst) {
            INPROCESS_STATE.store(EngineState::Closed as u8, Ordering::SeqCst);
            return Err(Error::ReopenUnsupported);
        }

        let lifecycle = Arc::new(EngineLifecycle::new(EngineState::Initializing));
        let spawned = match Engine::spawn(data_dir.clone(), options, lifecycle.clone()) {
            Ok(parts) => parts,
            Err(e) => {
                INPROCESS_STATE.store(EngineState::Uninitialized as u8, Ordering::SeqCst);
                return Err(e);
            }
        };
        let (cmd_tx, handle, boot_rx) = (spawned.cmd_tx, spawned.handle, spawned.boot_rx);
        match boot_rx.await {
            Ok(Ok(())) => {
                BOOTED.store(true, Ordering::SeqCst);
                INPROCESS_STATE.store(EngineState::Ready as u8, Ordering::SeqCst);
                let close = Arc::new(CloseOnDrop {
                    cmd_tx: cmd_tx.clone(),
                    handle: std::sync::Mutex::new(Some(handle)),
                    lifecycle: lifecycle.clone(),
                });
                let db = PGlite {
                    backend: Backend::InProcess {
                        cmd_tx,
                        lifecycle,
                        close,
                    },
                    data_dir: Arc::new(data_dir),
                    tx_lock: Arc::new(Mutex::new(())),
                    listeners: Arc::new(std::sync::Mutex::new(HashMap::new())),
                    next_listener: Arc::new(AtomicU64::new(0)),
                    live_triggers: Arc::new(std::sync::Mutex::new(HashMap::new())),
                    #[cfg(all(unix, feature = "socket"))]
                    gateway: Arc::new(std::sync::Mutex::new(None)),
                    #[cfg(feature = "tcp-gateway")]
                    tcp_gateway: Arc::new(std::sync::Mutex::new(None)),
                    statement_cache: Arc::new(std::sync::Mutex::new(
                        crate::api::StatementCache::new(),
                    )),
                    _temp_dir: temp_dir,
                };
                db.sweep_live_views().await?;
                Ok(db)
            }
            Ok(Err(BootFailure {
                error,
                entered_native,
            })) => {
                let _ = handle.join();
                if entered_native {
                    BOOTED.store(true, Ordering::SeqCst);
                    INPROCESS_STATE.store(EngineState::Poisoned as u8, Ordering::SeqCst);
                } else {
                    INPROCESS_STATE.store(EngineState::Uninitialized as u8, Ordering::SeqCst);
                }
                Err(error)
            }
            Err(_) => {
                let _ = handle.join();
                BOOTED.store(true, Ordering::SeqCst);
                lifecycle.mark_poisoned("engine thread died during boot");
                INPROCESS_STATE.store(EngineState::Poisoned as u8, Ordering::SeqCst);
                Err(Error::Poisoned("engine thread died during boot".into()))
            }
        }
    }

    pub async fn exec(&self, sql: &str) -> Result<(), Error> {
        let _guard = self.serial_guard().await;
        self.exec_unlocked(sql).await
    }

    pub async fn query(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, Error> {
        let _guard = self.serial_guard().await;
        self.query_unlocked(sql, params).await
    }

    pub async fn transaction(&self) -> Result<crate::transaction::Transaction<'_>, Error> {
        crate::transaction::Transaction::begin(self).await
    }

    pub async fn listen<F>(&self, channel: &str, callback: F) -> Result<u64, Error>
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        let _guard = self.tx_lock.lock().await;
        let token = self.next_listener.fetch_add(1, Ordering::SeqCst);
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(channel.to_lowercase())
            .or_default()
            .push((token, Box::new(callback)));
        let sql = format!("LISTEN \"{}\"", channel.replace('"', "\"\""));
        self.notify_command(&sql).await?;
        Ok(token)
    }

    pub async fn unlisten_token(&self, channel: &str, token: u64) -> Result<(), Error> {
        let _guard = self.tx_lock.lock().await;
        let empty = {
            let mut listeners = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
            let key = channel.to_lowercase();
            if let Some(entries) = listeners.get_mut(&key) {
                entries.retain(|(t, _)| *t != token);
                if entries.is_empty() {
                    listeners.remove(&key);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if empty {
            self.notify_command(&format!("UNLISTEN \"{}\"", channel.replace('"', "\"\"")))
                .await?;
        }
        Ok(())
    }

    pub async fn copy_in(&self, sql: &str, data: &[u8]) -> Result<(), Error> {
        let _guard = self.serial_guard().await;
        let mut wire = BytesMut::new();
        frontend::query(sql, &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        let mut wire = wire.to_vec();
        wire.push(b'd');
        wire.extend_from_slice(&((4 + data.len()) as u32).to_be_bytes());
        wire.extend_from_slice(data);
        wire.push(b'c');
        wire.extend_from_slice(&4u32.to_be_bytes());

        let response = self.roundtrip(wire).await?;
        self.process_response(&response)?;
        if !Self::has_message(&response, |m| matches!(m, Message::CopyInResponse(_)))? {
            return Err(Error::Protocol("statement did not initiate COPY IN".into()));
        }
        Ok(())
    }

    pub async fn copy_out(&self, sql: &str) -> Result<Vec<u8>, Error> {
        let _guard = self.serial_guard().await;
        let mut wire = BytesMut::new();
        frontend::query(sql, &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        let response = self.roundtrip(wire.to_vec()).await?;
        self.process_response(&response)?;
        if !Self::has_message(&response, |m| matches!(m, Message::CopyOutResponse(_)))? {
            return Err(Error::Protocol(
                "statement did not initiate COPY OUT".into(),
            ));
        }

        let mut out = Vec::new();
        let mut buf = BytesMut::from(&response[..]);
        while let Some(message) =
            Message::parse(&mut buf).map_err(|e| Error::Protocol(e.to_string()))?
        {
            if let Message::CopyData(body) = message {
                out.extend_from_slice(body.data());
            }
        }
        Ok(out)
    }

    pub async fn dump_data_dir(&self, dest: impl AsRef<Path>) -> Result<(), Error> {
        let _guard = self.tx_lock.lock().await;
        self.exec_unlocked("CHECKPOINT").await?;
        let file = std::fs::File::create(dest.as_ref())?;
        let mut builder = tar::Builder::new(file);
        append_data_dir_entries(&mut builder, self.data_dir.as_ref(), self.data_dir.as_ref())?;
        builder.finish()?;
        Ok(())
    }

    pub fn restore_data_dir(
        tar_path: impl AsRef<Path>,
        data_dir: impl AsRef<Path>,
    ) -> Result<(), Error> {
        let file = std::fs::File::open(tar_path.as_ref())?;
        std::fs::create_dir_all(data_dir.as_ref())?;
        let mut archive = tar::Archive::new(file);
        archive.unpack(data_dir.as_ref())?;
        let _ = std::fs::remove_file(data_dir.as_ref().join("postmaster.pid"));
        Ok(())
    }

    fn has_message<F>(response: &[u8], pred: F) -> Result<bool, Error>
    where
        F: Fn(&Message) -> bool,
    {
        let mut buf = BytesMut::from(response);
        while let Some(message) =
            Message::parse(&mut buf).map_err(|e| Error::Protocol(e.to_string()))?
        {
            if pred(&message) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub async fn unlisten(&self, channel: &str) -> Result<(), Error> {
        let _guard = self.tx_lock.lock().await;
        self.notify_command(&format!("UNLISTEN \"{}\"", channel.replace('"', "\"\"")))
            .await?;
        self.listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&channel.to_lowercase());
        Ok(())
    }

    pub async fn close(self) -> Result<(), Error> {
        self.shutdown().await
    }

    pub async fn shutdown(&self) -> Result<(), Error> {
        #[cfg(all(unix, feature = "socket"))]
        drop(
            self.gateway
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        #[cfg(feature = "tcp-gateway")]
        drop(
            self.tcp_gateway
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
        );
        let _guard = self.tx_lock.lock().await;
        self.backend.close().await
    }

    #[cfg(all(unix, feature = "socket"))]
    pub async fn unix_uri(&self) -> Result<String, Error> {
        #[cfg(feature = "multiple-process")]
        if let Some(uri) = self.connection_uri() {
            return Ok(uri);
        }
        if let Some(gateway) = self
            .gateway
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            return Ok(gateway.uri().to_string());
        }
        let fresh = self.start_gateway().await?;
        let mut slot = self.gateway.lock().unwrap_or_else(|e| e.into_inner());
        let gateway = slot.get_or_insert(fresh);
        Ok(gateway.uri().to_string())
    }

    #[cfg(feature = "tcp-gateway")]
    pub async fn tcp_uri(&self) -> Result<String, Error> {
        if let Some(gateway) = self
            .tcp_gateway
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            return Ok(gateway.uri().to_string());
        }
        let fresh = self.start_tcp_gateway().await?;
        let mut slot = self.tcp_gateway.lock().unwrap_or_else(|e| e.into_inner());
        let gateway = slot.get_or_insert(fresh);
        Ok(gateway.uri().to_string())
    }

    #[cfg(any(all(unix, feature = "socket"), feature = "tcp-gateway"))]
    pub(crate) async fn gateway_identity(&self) -> Result<(String, String, String), Error> {
        let rows = self
            .query(
                "SELECT current_setting('server_version'), current_user, current_database()",
                &[],
            )
            .await?;
        Ok((
            rows[0].get::<&str>(0)?.to_string(),
            rows[0].get::<&str>(1)?.to_string(),
            rows[0].get::<&str>(2)?.to_string(),
        ))
    }

    #[cfg(any(all(unix, feature = "socket"), feature = "tcp-gateway"))]
    pub(crate) fn gateway_parts(
        &self,
    ) -> (Backend, Arc<Mutex<()>>, Arc<std::sync::Mutex<ListenerMap>>) {
        (
            self.backend.clone(),
            self.tx_lock.clone(),
            self.listeners.clone(),
        )
    }

    pub(crate) async fn notify_command(&self, sql: &str) -> Result<(), Error> {
        #[cfg(feature = "multiple-process")]
        if let Backend::MultiProcess(pool) = &self.backend {
            return pool.notify_conn(&self.listeners)?.command(sql).await;
        }
        self.exec_unlocked(sql).await
    }

    pub(crate) async fn exec_unlocked(&self, sql: &str) -> Result<(), Error> {
        self.exec_via(Via::backend(), sql).await
    }

    pub(crate) async fn exec_via(&self, via: Via<'_>, sql: &str) -> Result<(), Error> {
        let mut wire = BytesMut::new();
        frontend::query(sql, &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        let response = self.route(via, wire.to_vec()).await?;
        self.process_response(&response)?;
        Ok(())
    }

    pub(crate) async fn route(&self, via: Via<'_>, wire: Vec<u8>) -> Result<Vec<u8>, Error> {
        match via {
            Via::Backend(_) => self.backend.roundtrip(wire).await,
            #[cfg(feature = "multiple-process")]
            Via::Pin(pin) => pin.roundtrip(wire).await,
        }
    }

    pub(crate) async fn query_unlocked(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, Error> {
        self.query_via(Via::backend(), sql, params).await
    }

    pub(crate) async fn query_via(
        &self,
        via: Via<'_>,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, Error> {
        let (response, columns) = self.query_wire(via, sql, params).await?;
        crate::api::decode_rows(columns, &response)
    }

    pub(crate) async fn query_wire(
        &self,
        via: Via<'_>,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<(Vec<u8>, Arc<Vec<Column>>), Error> {
        let mut wire = BytesMut::new();
        frontend::parse("", sql, std::iter::empty(), &mut wire)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::describe(b'S', "", &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::sync(&mut wire);

        let response = self.route(via, wire.to_vec()).await?;
        self.process_response(&response)?;
        let (param_types, columns) = Self::parse_describe(&response)?;
        if param_types.len() != params.len() {
            return Err(Error::Protocol(format!(
                "statement takes {} parameters, {} given",
                param_types.len(),
                params.len()
            )));
        }

        let mut wire = BytesMut::new();
        let values: Vec<(&(dyn ToSql + Sync), Type)> = params
            .iter()
            .copied()
            .zip(param_types.iter().cloned())
            .collect();
        frontend::bind(
            "",
            "",
            Some(1),
            values.iter(),
            |(value, ty), buf| match value.to_sql_checked(ty, buf) {
                Ok(IsNull::No) => Ok(postgres_protocol::IsNull::No),
                Ok(IsNull::Yes) => Ok(postgres_protocol::IsNull::Yes),
                Err(e) => Err(e),
            },
            Some(1),
            &mut wire,
        )
        .map_err(|e| match e {
            frontend::BindError::Conversion(e) => Error::Protocol(e.to_string()),
            frontend::BindError::Serialization(e) => Error::Protocol(e.to_string()),
        })?;
        frontend::execute("", 0, &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::sync(&mut wire);

        let response = self.route(via, wire.to_vec()).await?;
        self.process_response(&response)?;
        Ok((response, Arc::new(columns)))
    }

    pub(crate) fn is_multi_process(&self) -> bool {
        self.backend.is_multi_process()
    }

    pub(crate) fn fire_and_forget(&self, wire: Vec<u8>) {
        self.backend.fire_and_forget(wire);
    }

    pub(crate) fn live_triggers(&self) -> &std::sync::Mutex<HashMap<(u32, u32), usize>> {
        &self.live_triggers
    }

    pub(crate) async fn describe_param_types(&self, sql: &str) -> Result<Vec<Type>, Error> {
        let mut wire = BytesMut::new();
        frontend::parse("", sql, std::iter::empty(), &mut wire)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::describe(b'S', "", &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::sync(&mut wire);
        let response = self.roundtrip(wire.to_vec()).await?;
        self.process_response(&response)?;
        Ok(Self::parse_describe(&response)?.0)
    }

    pub(crate) async fn query_with_types(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
        types: &[Type],
    ) -> Result<Vec<Row>, Error> {
        let mut wire = BytesMut::new();
        frontend::parse("", sql, types.iter().map(|t| t.oid()), &mut wire)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::describe(b'S', "", &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        let values: Vec<(&(dyn ToSql + Sync), Type)> =
            params.iter().copied().zip(types.iter().cloned()).collect();
        frontend::bind(
            "",
            "",
            Some(1),
            values.iter(),
            |(value, ty), buf| match value.to_sql_checked(ty, buf) {
                Ok(IsNull::No) => Ok(postgres_protocol::IsNull::No),
                Ok(IsNull::Yes) => Ok(postgres_protocol::IsNull::Yes),
                Err(e) => Err(e),
            },
            Some(1),
            &mut wire,
        )
        .map_err(|e| match e {
            frontend::BindError::Conversion(e) => Error::Protocol(e.to_string()),
            frontend::BindError::Serialization(e) => Error::Protocol(e.to_string()),
        })?;
        frontend::execute("", 0, &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::sync(&mut wire);

        let response = self.roundtrip(wire.to_vec()).await?;
        self.process_response(&response)?;
        let (_, columns) = Self::parse_describe(&response)?;
        let columns = Arc::new(columns);
        let mut rows = Vec::new();
        let mut buf = BytesMut::from(&response[..]);
        while let Some(message) =
            Message::parse(&mut buf).map_err(|e| Error::Protocol(e.to_string()))?
        {
            if let Message::DataRow(body) = message {
                rows.push(Row::new(columns.clone(), body)?);
            }
        }
        Ok(rows)
    }

    pub(crate) async fn format_literals(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<String, Error> {
        if params.is_empty() {
            return Ok(sql.to_string());
        }
        let param_types = self.describe_param_types(sql).await?;
        if param_types.len() != params.len() {
            return Err(Error::Protocol(format!(
                "statement takes {} parameters, {} given",
                param_types.len(),
                params.len()
            )));
        }

        let mut subbed = String::with_capacity(sql.len());
        let mut chars = sql.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '$' && chars.peek().is_some_and(|n| n.is_ascii_digit()) {
                subbed.push('%');
                while let Some(d) = chars.peek().copied().filter(|d| d.is_ascii_digit()) {
                    subbed.push(d);
                    chars.next();
                }
                subbed.push('L');
            } else {
                subbed.push(c);
            }
        }

        let placeholders: Vec<String> = (0..params.len()).map(|i| format!("${}", i + 2)).collect();
        let select = format!("SELECT format($1, {})", placeholders.join(", "));
        let mut all_types = vec![Type::TEXT];
        all_types.extend(param_types);
        let mut all_params: Vec<&(dyn ToSql + Sync)> = vec![&subbed];
        all_params.extend_from_slice(params);

        let rows = self
            .query_with_types(&select, &all_params, &all_types)
            .await?;
        rows.first()
            .ok_or_else(|| Error::Protocol("format($1, ...) returned no row".into()))?
            .get::<&str>(0)
            .map(str::to_string)
    }

    pub(crate) async fn lock_for_transaction(&self) -> futures::lock::MutexGuard<'_, ()> {
        self.tx_lock.lock().await
    }

    pub(crate) fn rollback_fire_and_forget(&self) {
        if let Some(wire) = Self::rollback_wire() {
            self.backend.fire_and_forget(wire);
        }
    }

    pub(crate) fn rollback_wire() -> Option<Vec<u8>> {
        let mut wire = BytesMut::new();
        frontend::query("ROLLBACK", &mut wire).ok()?;
        Some(wire.to_vec())
    }

    #[cfg(feature = "multiple-process")]
    pub(crate) fn backend(&self) -> &Backend {
        &self.backend
    }

    async fn roundtrip(&self, wire: Vec<u8>) -> Result<Vec<u8>, Error> {
        self.backend.roundtrip(wire).await
    }

    #[cfg(any(all(unix, feature = "socket"), feature = "tcp-gateway"))]
    pub(crate) fn dispatch_notifications_to(
        listeners: &std::sync::Mutex<ListenerMap>,
        response: &[u8],
    ) {
        let mut buf = BytesMut::from(response);
        while let Ok(Some(message)) = Message::parse(&mut buf) {
            if let Message::NotificationResponse(body) = message {
                let (Ok(channel), Ok(payload)) = (body.channel(), body.message()) else {
                    continue;
                };
                let channel = channel.to_lowercase();
                if let Some(callbacks) = listeners
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&channel)
                {
                    for (_, callback) in callbacks {
                        callback(payload);
                    }
                }
            }
        }
    }

    pub(crate) fn process_response(&self, response: &[u8]) -> Result<(), Error> {
        let mut buf = BytesMut::from(response);
        while let Some(message) =
            Message::parse(&mut buf).map_err(|e| Error::Protocol(e.to_string()))?
        {
            match message {
                Message::ErrorResponse(body) => {
                    return Err(Error::from_error_fields(body.fields()));
                }
                Message::NotificationResponse(body) => {
                    let channel = body
                        .channel()
                        .map_err(|e| Error::Protocol(e.to_string()))?
                        .to_lowercase();
                    let payload = body
                        .message()
                        .map_err(|e| Error::Protocol(e.to_string()))?
                        .to_string();
                    if let Some(callbacks) = self
                        .listeners
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&channel)
                    {
                        for (_, callback) in callbacks {
                            callback(&payload);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(crate) fn parse_describe(response: &[u8]) -> Result<(Vec<Type>, Vec<Column>), Error> {
        let mut param_types = Vec::new();
        let mut columns = Vec::new();
        let mut buf = BytesMut::from(response);
        while let Some(message) =
            Message::parse(&mut buf).map_err(|e| Error::Protocol(e.to_string()))?
        {
            match message {
                Message::ParameterDescription(body) => {
                    param_types = body
                        .parameters()
                        .map(|oid| Ok(Column::type_from_oid(oid)))
                        .collect()
                        .map_err(|e: std::io::Error| Error::Protocol(e.to_string()))?;
                }
                Message::RowDescription(body) => {
                    columns = body
                        .fields()
                        .map(|f| {
                            Ok(Column::new(
                                f.name().to_string(),
                                Column::type_from_oid(f.type_oid()),
                            ))
                        })
                        .collect()
                        .map_err(|e: std::io::Error| Error::Protocol(e.to_string()))?;
                }
                _ => {}
            }
        }
        Ok((param_types, columns))
    }
}

fn append_data_dir_entries(
    builder: &mut tar::Builder<std::fs::File>,
    root: &Path,
    current: &Path,
) -> Result<(), Error> {
    for entry in std::fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if current == root
            && matches!(
                name.to_str(),
                Some(".pglite.lock" | "postmaster.pid" | "postmaster.opts")
            )
        {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|e| Error::Boot(e.to_string()))?;
        let ft = entry.file_type()?;
        if ft.is_dir() {
            builder.append_dir(rel, &path)?;
            append_data_dir_entries(builder, root, &path)?;
        } else if ft.is_file() {
            builder.append_path_with_name(&path, rel)?;
        }
    }
    Ok(())
}

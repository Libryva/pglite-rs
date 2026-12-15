use std::cell::RefCell;
use std::ffi::{CString, OsString};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::raw::{c_char, c_int, c_void};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;

use futures::channel::oneshot;

use crate::db::{LocaleProvider, PGliteOptions};
use crate::error::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EngineState {
    Uninitialized = 0,
    Initializing = 1,
    Ready = 2,
    Closing = 3,
    Closed = 4,
    Poisoned = 5,
}

impl EngineState {
    pub(crate) fn from_u8(val: u8) -> Self {
        match val {
            0 => EngineState::Uninitialized,
            1 => EngineState::Initializing,
            2 => EngineState::Ready,
            3 => EngineState::Closing,
            4 => EngineState::Closed,
            _ => EngineState::Poisoned,
        }
    }
}

pub(crate) struct EngineLifecycle {
    state: AtomicU8,
    poison_reason: Mutex<Option<String>>,
}

impl EngineLifecycle {
    pub(crate) fn new(initial: EngineState) -> Self {
        Self {
            state: AtomicU8::new(initial as u8),
            poison_reason: Mutex::new(None),
        }
    }

    pub(crate) fn state(&self) -> EngineState {
        EngineState::from_u8(self.state.load(Ordering::SeqCst))
    }

    pub(crate) fn set_state(&self, next: EngineState) {
        self.state.store(next as u8, Ordering::SeqCst);
    }

    pub(crate) fn mark_poisoned(&self, reason: impl Into<String>) {
        let msg = reason.into();
        let mut slot = self.poison_reason.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(msg);
        }
        self.state
            .store(EngineState::Poisoned as u8, Ordering::SeqCst);
    }

    pub(crate) fn poison_reason(&self) -> Option<String> {
        self.poison_reason
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

thread_local! {
    static IO: RefCell<EngineIo> = const {
        RefCell::new(EngineIo {
            input: Vec::new(),
            input_off: 0,
            output: Vec::new(),
            poisoned: None,
        })
    };
}

struct EngineIo {
    input: Vec<u8>,
    input_off: usize,
    output: Vec<u8>,
    poisoned: Option<&'static str>,
}

fn take_io_poison() -> Option<&'static str> {
    IO.with(|io| io.borrow_mut().poisoned.take())
}

fn set_io_poison(msg: &'static str) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        IO.with(|io| {
            if let Ok(mut io) = io.try_borrow_mut() {
                if io.poisoned.is_none() {
                    io.poisoned = Some(msg);
                }
            }
        });
    }));
}

unsafe extern "C" fn dead_read_cb(_buffer: *mut c_void, _max_length: usize) -> isize {
    -1
}

unsafe extern "C" fn dead_write_cb(_buffer: *mut c_void, _length: usize) -> isize {
    -1
}

unsafe extern "C" fn read_cb(buffer: *mut c_void, max_length: usize) -> isize {
    if max_length == 0 {
        return 0;
    }
    if buffer.is_null() {
        set_io_poison("null read buffer passed by native engine");
        return -1;
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        IO.with(|io| {
            let mut io = io.borrow_mut();
            if io.poisoned.is_some() {
                return -1;
            }
            let avail = io.input.len().saturating_sub(io.input_off);
            let n = avail.min(max_length).min(isize::MAX as usize);
            if n > 0 {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        io.input.as_ptr().add(io.input_off),
                        buffer as *mut u8,
                        n,
                    );
                }
                io.input_off += n;
            }
            n as isize
        })
    })) {
        Ok(n) => n,
        Err(_) => {
            set_io_poison("panic trapped in FFI read callback");
            -1
        }
    }
}

unsafe extern "C" fn write_cb(buffer: *mut c_void, length: usize) -> isize {
    if length == 0 {
        return 0;
    }
    if buffer.is_null() {
        set_io_poison("null write buffer passed by native engine");
        return -1;
    }
    if length > isize::MAX as usize {
        set_io_poison("oversized write length passed by native engine");
        return -1;
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        IO.with(|io| {
            let mut io = io.borrow_mut();
            if io.poisoned.is_some() {
                return -1;
            }
            let slice = unsafe { std::slice::from_raw_parts(buffer as *const u8, length) };
            io.output.extend_from_slice(slice);
            length as isize
        })
    })) {
        Ok(n) => n,
        Err(_) => {
            set_io_poison("panic trapped in FFI write callback");
            -1
        }
    }
}

const PG_ENV_KEYS: [&str; 6] = [
    "PGUSER",
    "PGDATABASE",
    "TZ",
    "PGTZ",
    "PGCLIENTENCODING",
    "LANG",
];

struct EnvBackup {
    vars: Vec<(&'static str, Option<OsString>)>,
    cwd: Option<PathBuf>,
}

impl EnvBackup {
    fn capture() -> Self {
        let vars = PG_ENV_KEYS
            .iter()
            .map(|&k| (k, std::env::var_os(k)))
            .collect();
        let cwd = std::env::current_dir().ok();
        Self { vars, cwd }
    }

    fn restore(&mut self) {
        for (k, prev) in self.vars.drain(..) {
            match prev {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        if let Some(dir) = self.cwd.take() {
            if std::env::set_current_dir(&dir).is_err() {
                let _ = std::env::set_current_dir(std::env::temp_dir());
            }
        }
    }
}

impl Drop for EnvBackup {
    fn drop(&mut self) {
        self.restore();
    }
}

pub(crate) enum EngineCommand {
    Exec {
        wire: Vec<u8>,
        reply: oneshot::Sender<Result<Vec<u8>, Error>>,
    },
    Close {
        reply: oneshot::Sender<()>,
    },
}

pub(crate) struct BootFailure {
    pub(crate) error: Error,
    pub(crate) entered_native: bool,
}

pub(crate) struct Engine {
    data_dir: PathBuf,
    runtime_dir: PathBuf,
    options: PGliteOptions,
    lifecycle: Arc<EngineLifecycle>,
    boot_strings: Vec<CString>,
    boot_argv: Vec<*mut c_char>,
    env_backup: EnvBackup,
    entered_native: bool,
    dir_lock: Option<DataDirLock>,
}

pub(crate) struct DataDirLock {
    file: File,
}

impl DataDirLock {
    pub(crate) fn prepare_and_lock(
        runtime_dir: &Path,
        data_dir: &Path,
        username: &str,
        locale_provider: LocaleProvider,
    ) -> Result<Self, Error> {
        Engine::validate_data_dir_version(data_dir)?;
        if data_dir.join("PG_VERSION").exists() {
            return Self::acquire_file_lock(data_dir, &data_dir.join(".pglite.lock"));
        }

        let _init_guard = ScopedInitLock::acquire(data_dir)?;
        Engine::run_initdb_at(runtime_dir, data_dir, username, locale_provider)?;
        Self::acquire_file_lock(data_dir, &data_dir.join(".pglite.lock"))
    }

    fn acquire_file_lock(data_dir: &Path, lock_path: &Path) -> Result<Self, Error> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)?;
        if !try_lock_exclusive(&file)? {
            return Err(Error::DatabaseOwnership(format!(
                "database directory `{}` is currently owned by another active process",
                data_dir.display()
            )));
        }
        Ok(Self { file })
    }
}

impl Drop for DataDirLock {
    fn drop(&mut self) {
        let _ = unlock_exclusive(&self.file);
    }
}

struct ScopedInitLock {
    lock: Option<DataDirLock>,
    path: Option<PathBuf>,
}

impl ScopedInitLock {
    fn acquire(data_dir: &Path) -> Result<Self, Error> {
        let Some(parent) = data_dir.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Ok(Self {
                lock: None,
                path: None,
            });
        };
        if !parent.exists() {
            std::fs::create_dir_all(parent)?;
        }
        let mut h: u64 = 0xcbf29ce484222325;
        for b in data_dir.to_string_lossy().as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        let init_lock_path = parent.join(format!(".pglite-init-{h:016x}.lock"));
        match OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&init_lock_path)
        {
            Ok(file) => {
                if !try_lock_exclusive(&file)? {
                    return Err(Error::DatabaseOwnership(format!(
                        "database directory `{}` is being initialized by another process",
                        data_dir.display()
                    )));
                }
                Ok(Self {
                    lock: Some(DataDirLock { file }),
                    path: Some(init_lock_path),
                })
            }
            Err(_) => Ok(Self {
                lock: None,
                path: None,
            }),
        }
    }
}

impl Drop for ScopedInitLock {
    fn drop(&mut self) {
        drop(self.lock.take());
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(unix)]
fn try_lock_exclusive(file: &File) -> std::io::Result<bool> {
    use std::os::unix::io::AsRawFd;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock || err.raw_os_error() == Some(libc::EWOULDBLOCK)
    {
        Ok(false)
    } else {
        Err(err)
    }
}

#[cfg(unix)]
fn unlock_exclusive(file: &File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
    Ok(())
}

#[cfg(windows)]
fn try_lock_exclusive(file: &File) -> std::io::Result<bool> {
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: *mut c_void,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn LockFileEx(
            hFile: *mut c_void,
            dwFlags: u32,
            dwReserved: u32,
            nNumberOfBytesToLockLow: u32,
            nNumberOfBytesToLockHigh: u32,
            lpOverlapped: *mut Overlapped,
        ) -> i32;
    }
    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x00000001;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x00000002;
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
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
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
fn unlock_exclusive(file: &File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn UnlockFile(
            hFile: *mut c_void,
            dwFileOffsetLow: u32,
            dwFileOffsetHigh: u32,
            nNumberOfBytesToUnlockLow: u32,
            nNumberOfBytesToUnlockHigh: u32,
        ) -> i32;
    }
    unsafe {
        UnlockFile(file.as_raw_handle(), 0, 0, 1, 0);
    }
    Ok(())
}

pub(crate) struct SpawnedEngine {
    pub(crate) cmd_tx: mpsc::Sender<EngineCommand>,
    pub(crate) handle: JoinHandle<()>,
    pub(crate) boot_rx: oneshot::Receiver<Result<(), BootFailure>>,
}

impl Engine {
    pub(crate) fn spawn(
        data_dir: PathBuf,
        options: PGliteOptions,
        lifecycle: Arc<EngineLifecycle>,
    ) -> Result<SpawnedEngine, Error> {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (boot_tx, boot_rx) = oneshot::channel();
        let handle = std::thread::Builder::new()
            .name("pglite-engine".into())
            .spawn(move || {
                let mut engine = Engine {
                    data_dir,
                    runtime_dir: Self::runtime_dir(),
                    options,
                    lifecycle: lifecycle.clone(),
                    boot_strings: Vec::new(),
                    boot_argv: Vec::new(),
                    env_backup: EnvBackup::capture(),
                    entered_native: false,
                    dir_lock: None,
                };
                match engine.boot() {
                    Ok(()) => {
                        lifecycle.set_state(EngineState::Ready);
                        let _ = boot_tx.send(Ok(()));
                    }
                    Err(error) => {
                        engine.dir_lock.take();
                        if engine.entered_native {
                            lifecycle.mark_poisoned(error.to_string());
                        } else {
                            lifecycle.set_state(EngineState::Uninitialized);
                        }
                        engine.env_backup.restore();
                        let _ = boot_tx.send(Err(BootFailure {
                            error,
                            entered_native: engine.entered_native,
                        }));
                        return;
                    }
                }
                engine.run(cmd_rx);
                engine.dir_lock.take();
            })
            .map_err(Error::Io)?;
        Ok(SpawnedEngine {
            cmd_tx,
            handle,
            boot_rx,
        })
    }

    pub(crate) fn runtime_dir() -> PathBuf {
        std::env::var("PGLITE_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                std::env::temp_dir().join(format!(
                    "pglite-rs-runtime-{}-{:x}",
                    env!("CARGO_PKG_VERSION"),
                    Self::runtime_fingerprint()
                ))
            })
    }

    #[cfg(all(unix, any(feature = "multiple-process", feature = "socket")))]
    pub(crate) fn ram_backed_dir() -> PathBuf {
        if cfg!(target_os = "linux") {
            let shm = Path::new("/dev/shm");
            if shm.is_dir()
                && shm
                    .metadata()
                    .map(|m| !m.permissions().readonly())
                    .unwrap_or(false)
            {
                return shm.to_path_buf();
            }
        }
        std::env::temp_dir()
    }

    fn runtime_fingerprint() -> u64 {
        let mut hash: u64 = 0xcbf29ce484222325;
        for chunk in crate::RUNTIME_TAR.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            hash ^= u64::from_le_bytes(word);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    fn run(&mut self, cmd_rx: mpsc::Receiver<EngineCommand>) {
        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                EngineCommand::Exec { wire, reply } => {
                    let result = if self.lifecycle.state() == EngineState::Poisoned {
                        Err(Error::Poisoned(
                            self.lifecycle
                                .poison_reason()
                                .unwrap_or_else(|| "engine is poisoned".into()),
                        ))
                    } else {
                        self.exec_protocol(&wire)
                    };
                    let _ = reply.send(result);
                }
                EngineCommand::Close { reply } => {
                    if self.lifecycle.state() != EngineState::Poisoned {
                        self.lifecycle.set_state(EngineState::Closing);
                        self.terminate_backend();
                    }
                    unsafe {
                        pglite_sys::pgl_setPGliteActive(0);
                        pglite_sys::pgl_run_atexit_funcs();
                        pglite_sys::pgl_set_rw_cbs(dead_read_cb, dead_write_cb);
                        pglite_sys::pgl_native_reset();
                    }
                    self.env_backup.restore();
                    if self.lifecycle.state() != EngineState::Poisoned {
                        self.lifecycle.set_state(EngineState::Closed);
                    }
                    let _ = reply.send(());
                    return;
                }
            }
        }
    }

    fn terminate_backend(&mut self) {
        IO.with(|io| {
            let mut io = io.borrow_mut();
            io.input.clear();
            io.input.extend_from_slice(&[b'X', 0, 0, 0, 4]);
            io.input_off = 0;
            io.output.clear();
            io.poisoned = None;
        });
        unsafe {
            for _ in 0..8 {
                let drained = IO.with(|io| {
                    let io = io.borrow();
                    io.input_off >= io.input.len()
                });
                if drained && pglite_sys::pq_buffer_remaining_data() <= 0 {
                    break;
                }
                let rc = pglite_sys::pgl_native_pump();
                if rc == 0 || rc == -2 {
                    break;
                }
                if rc == 100 {
                    pglite_sys::PostgresMainLongJmp();
                } else if rc >= 0 {
                    break;
                }
            }
        }
    }

    fn exec_protocol(&mut self, wire: &[u8]) -> Result<Vec<u8>, Error> {
        if let Some(reason) = self.lifecycle.poison_reason() {
            return Err(Error::Poisoned(reason));
        }
        IO.with(|io| {
            let mut io = io.borrow_mut();
            io.input.clear();
            io.input.extend_from_slice(wire);
            io.input_off = 0;
            io.output.clear();
            io.poisoned = None;
        });

        unsafe {
            loop {
                let drained = IO.with(|io| {
                    let io = io.borrow();
                    io.input_off >= io.input.len()
                });
                if drained && pglite_sys::pq_buffer_remaining_data() <= 0 {
                    break;
                }
                let rc = pglite_sys::pgl_native_pump();
                if let Some(msg) = take_io_poison() {
                    self.lifecycle.mark_poisoned(msg);
                    pglite_sys::pgl_setPGliteActive(0);
                    pglite_sys::pgl_set_rw_cbs(dead_read_cb, dead_write_cb);
                    return Err(Error::Poisoned(msg.into()));
                }
                if rc == 100 {
                    pglite_sys::PostgresMainLongJmp();
                } else if rc != -1 {
                    let msg = format!("PostgreSQL backend exited unexpectedly (code {rc})");
                    self.lifecycle.mark_poisoned(msg.clone());
                    pglite_sys::pgl_setPGliteActive(0);
                    pglite_sys::pgl_set_rw_cbs(dead_read_cb, dead_write_cb);
                    return Err(Error::Poisoned(msg));
                }
            }
            pglite_sys::PostgresSendReadyForQueryIfNecessary();
            pglite_sys::pgl_pq_flush();
            if let Some(msg) = take_io_poison() {
                self.lifecycle.mark_poisoned(msg);
                pglite_sys::pgl_setPGliteActive(0);
                pglite_sys::pgl_set_rw_cbs(dead_read_cb, dead_write_cb);
                return Err(Error::Poisoned(msg.into()));
            }
        }

        Ok(IO.with(|io| std::mem::take(&mut io.borrow_mut().output)))
    }

    fn boot(&mut self) -> Result<(), Error> {
        self.extract_runtime()?;
        self.dir_lock = Some(DataDirLock::prepare_and_lock(
            &self.runtime_dir,
            &self.data_dir,
            &self.options.username,
            self.options.locale_provider,
        )?);

        let compat_runtime = pg_compatible_path(&self.runtime_dir)?;
        let postgres_bin =
            compat_runtime.join(format!("bin/postgres{}", std::env::consts::EXE_SUFFIX));
        if !postgres_bin.is_file() {
            return Err(Error::Boot(format!(
                "missing postgres binary at {}",
                postgres_bin.display()
            )));
        }

        self.boot_strings.push(path_to_c_arg(&postgres_bin)?);
        let compat_data = path_to_c_arg(&self.data_dir)?;
        self.boot_strings.push(compat_data.clone());
        let devnull = CString::new(if cfg!(windows) { "NUL" } else { "/dev/null" })
            .map_err(|e| Error::InvalidConfig(e.to_string()))?;
        let rmode = CString::new("r").map_err(|e| Error::InvalidConfig(e.to_string()))?;

        let mut arg_cstrings: Vec<CString> = Vec::new();
        for flag in [
            "--single",
            "-O",
            "-j",
            "-c",
            "io_method=sync",
            "-c",
            "search_path=public",
            "-c",
            "exit_on_error=false",
            "-c",
            "log_checkpoints=false",
            "-c",
            "max_worker_processes=0",
            "-c",
            "max_parallel_workers=0",
            "-c",
            "max_parallel_workers_per_gather=0",
            "-c",
            "max_parallel_maintenance_workers=0",
        ] {
            arg_cstrings.push(str_to_cstring(flag)?);
        }
        if self.options.relaxed_durability {
            arg_cstrings.push(str_to_cstring("-F")?);
        }
        for param in &self.options.start_params {
            arg_cstrings.push(str_to_cstring("-c")?);
            arg_cstrings.push(str_to_cstring(param)?);
        }
        arg_cstrings.push(str_to_cstring("-D")?);
        arg_cstrings.push(compat_data);
        arg_cstrings.push(str_to_cstring(&self.options.database)?);
        self.boot_strings.extend(arg_cstrings);
        let bin = &self.boot_strings[0];
        let args = &self.boot_strings[2..];

        std::env::set_var("PGUSER", &self.options.username);
        std::env::set_var("PGDATABASE", &self.options.database);
        std::env::set_var("TZ", "UTC");
        std::env::set_var("PGTZ", "UTC");
        std::env::set_var("PGCLIENTENCODING", "UTF8");
        std::env::set_var("LANG", "C");

        self.entered_native = true;

        let rc = unsafe {
            pglite_sys::pgl_native_setup();
            let fp = pglite_sys::pgl_freopen(devnull.as_ptr(), rmode.as_ptr(), 0);
            if fp.is_null() {
                return Err(Error::Boot("freopen of null device failed".into()));
            }
            pglite_sys::pgl_set_rw_cbs(read_cb, write_cb);
            pglite_sys::pgl_setPGliteActive(1);

            self.boot_argv.push(bin.as_ptr() as *mut c_char);
            self.boot_argv
                .extend(args.iter().map(|a| a.as_ptr() as *mut c_char));
            let argc = self.boot_argv.len() as c_int;
            self.boot_argv.push(std::ptr::null_mut());

            pglite_sys::pgl_native_call(
                pglite_sys::pgl_backend_main,
                argc,
                self.boot_argv.as_mut_ptr(),
            )
        };
        if rc != 99 {
            unsafe {
                pglite_sys::pgl_setPGliteActive(0);
                pglite_sys::pgl_set_rw_cbs(dead_read_cb, dead_write_cb);
            }
            return Err(Error::Boot(format!(
                "backend main returned {rc}, expected 99"
            )));
        }

        unsafe { pglite_sys::pgl_startPGlite() };

        IO.with(|io| {
            let mut io = io.borrow_mut();
            io.input.clear();
            io.input.extend_from_slice(&self.startup_packet());
            io.input_off = 0;
            io.output.clear();
            io.poisoned = None;
        });
        let rc = unsafe {
            pglite_sys::pgl_process_startup_packet(pglite_sys::pgl_getMyProcPort(), true, true)
        };
        if rc != 0 {
            unsafe {
                pglite_sys::pgl_setPGliteActive(0);
                pglite_sys::pgl_set_rw_cbs(dead_read_cb, dead_write_cb);
            }
            return Err(Error::Boot(format!("startup packet rejected: {rc}")));
        }
        if let Some(msg) = take_io_poison() {
            unsafe {
                pglite_sys::pgl_setPGliteActive(0);
                pglite_sys::pgl_set_rw_cbs(dead_read_cb, dead_write_cb);
            }
            return Err(Error::Poisoned(msg.into()));
        }
        unsafe {
            pglite_sys::pgl_sendConnData();
            pglite_sys::pgl_pq_flush();
        }
        if let Some(msg) = take_io_poison() {
            unsafe {
                pglite_sys::pgl_setPGliteActive(0);
                pglite_sys::pgl_set_rw_cbs(dead_read_cb, dead_write_cb);
            }
            return Err(Error::Poisoned(msg.into()));
        }
        IO.with(|io| io.borrow_mut().output.clear());
        Ok(())
    }

    fn startup_packet(&self) -> Vec<u8> {
        Self::build_startup_packet(&self.options.username, &self.options.database)
    }

    pub(crate) fn build_startup_packet(username: &str, database: &str) -> Vec<u8> {
        let mut params = Vec::new();
        for (k, v) in [
            ("user", username),
            ("database", database),
            ("client_encoding", "UTF8"),
        ] {
            params.extend_from_slice(k.as_bytes());
            params.push(0);
            params.extend_from_slice(v.as_bytes());
            params.push(0);
        }
        params.push(0);
        let total = (4 + 4 + params.len()) as u32;
        let mut pkt = Vec::with_capacity(total as usize);
        pkt.extend_from_slice(&total.to_be_bytes());
        pkt.extend_from_slice(&196608u32.to_be_bytes());
        pkt.extend_from_slice(&params);
        pkt
    }

    fn extract_runtime(&self) -> Result<(), Error> {
        Self::extract_runtime_to(&self.runtime_dir)
    }

    pub(crate) fn extract_runtime_to(runtime_dir: &Path) -> Result<(), Error> {
        let initdb_rel = format!("bin/initdb{}", std::env::consts::EXE_SUFFIX);
        let postgres_rel = format!("bin/postgres{}", std::env::consts::EXE_SUFFIX);
        if runtime_dir.join(".extracted").exists()
            && runtime_dir.join(&initdb_rel).is_file()
            && runtime_dir.join(&postgres_rel).is_file()
        {
            return Ok(());
        }
        let name = runtime_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "pglite-runtime".to_string());
        let staging = runtime_dir.with_file_name(format!("{name}.staging-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging)?;
        let mut archive = tar::Archive::new(crate::RUNTIME_TAR);
        archive.unpack(&staging)?;
        std::fs::write(staging.join(".extracted"), b"")?;
        let mut renamed = false;
        for attempt in 0..5 {
            match std::fs::rename(&staging, runtime_dir) {
                Ok(()) => {
                    renamed = true;
                    break;
                }
                Err(err)
                    if cfg!(windows)
                        && err.kind() == std::io::ErrorKind::PermissionDenied
                        && attempt < 4 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(40));
                }
                Err(_) => break,
            }
        }
        if !renamed {
            let _ = std::fs::remove_dir_all(&staging);
            if !(runtime_dir.join(".extracted").exists()
                && runtime_dir.join(&initdb_rel).is_file()
                && runtime_dir.join(&postgres_rel).is_file())
            {
                return Err(Error::Boot(
                    "runtime extraction race lost and target invalid".into(),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_data_dir_version(data_dir: &Path) -> Result<(), Error> {
        if data_dir.exists() && !data_dir.is_dir() {
            return Err(Error::InvalidConfig(format!(
                "data directory path `{}` is not a directory",
                data_dir.display()
            )));
        }
        let version_file = data_dir.join("PG_VERSION");
        if !version_file.exists() {
            if data_dir.join("base").exists()
                || data_dir.join("global").exists()
                || data_dir.join("pg_wal").exists()
            {
                return Err(Error::Boot(format!(
                    "corrupted or partial PostgreSQL directory `{}` is missing PG_VERSION (preserved for recovery)",
                    data_dir.display()
                )));
            }
            return Ok(());
        }
        let raw = std::fs::read_to_string(&version_file)?;
        let found = raw.trim().to_string();
        let expected = env!("PGLITE_PG_MAJOR");
        if found != expected {
            return Err(Error::UnsupportedDatabaseVersion {
                found,
                expected: expected.to_string(),
                path: data_dir.to_path_buf(),
            });
        }
        let pg_control = data_dir.join("global/pg_control");
        let Ok(meta) = std::fs::metadata(&pg_control) else {
            return Err(Error::Boot(format!(
                "corrupted PostgreSQL cluster `{}`: missing global/pg_control (preserved for recovery)",
                data_dir.display()
            )));
        };
        if meta.len() < 512 {
            return Err(Error::Boot(format!(
                "corrupted PostgreSQL cluster `{}`: truncated global/pg_control ({} bytes)",
                data_dir.display(),
                meta.len()
            )));
        }
        let mut head = [0u8; 64];
        File::open(&pg_control)?.read_exact(&mut head)?;
        if head.iter().all(|&b| b == 0) {
            return Err(Error::Boot(format!(
                "corrupted PostgreSQL cluster `{}`: zeroed global/pg_control (preserved for recovery)",
                data_dir.display()
            )));
        }
        Ok(())
    }

    pub(crate) fn run_initdb_at(
        runtime_dir: &Path,
        data_dir: &Path,
        username: &str,
        locale_provider: LocaleProvider,
    ) -> Result<(), Error> {
        Self::validate_data_dir_version(data_dir)?;
        if data_dir.join("PG_VERSION").exists() {
            return Ok(());
        }
        std::fs::create_dir_all(data_dir)?;
        let compat_runtime = pg_compatible_path(runtime_dir)?;
        let initdb_bin = compat_runtime.join(format!("bin/initdb{}", std::env::consts::EXE_SUFFIX));
        if !initdb_bin.is_file() {
            return Err(Error::Boot(format!(
                "missing initdb binary at {}",
                initdb_bin.display()
            )));
        }
        let compat_data = pg_compatible_path(data_dir)?;
        let locale_args: &[&str] = match locale_provider {
            LocaleProvider::Libc => &["--locale=C", "--locale-provider=libc"],
            LocaleProvider::Icu => &["--locale=C", "--locale-provider=icu", "--icu-locale=en"],
        };
        let output = Command::new(&initdb_bin)
            .args([
                "--allow-group-access",
                "--data-checksums",
                "--encoding",
                "UTF8",
            ])
            .args(locale_args)
            .args(["--auth=trust", "-U", username, "-D"])
            .arg(&compat_data)
            .env("TZ", "UTC")
            .output()?;
        if !output.status.success() {
            return Err(Error::Boot(format!(
                "initdb failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        Ok(())
    }
}

fn str_to_cstring(value: &str) -> Result<CString, Error> {
    CString::new(value)
        .map_err(|_| Error::InvalidConfig("argument contains interior NUL byte".into()))
}

#[cfg(unix)]
fn pg_compatible_path(path: &Path) -> Result<PathBuf, Error> {
    Ok(path.to_path_buf())
}

#[cfg(unix)]
fn path_to_c_arg(path: &Path) -> Result<CString, Error> {
    use std::os::unix::ffi::OsStrExt;
    CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        Error::InvalidConfig(format!("path contains interior NUL: {}", path.display()))
    })
}

#[cfg(windows)]
fn win32_short_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetShortPathNameW(
            lpszLongPath: *const u16,
            lpszShortPath: *mut u16,
            cchBuffer: u32,
        ) -> u32;
    }

    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let wide: Vec<u16> = resolved.as_os_str().encode_wide().chain(Some(0)).collect();
    let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed > 1 {
        let mut buf = vec![0u16; needed as usize];
        let written = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
        if written > 0 && written < needed {
            buf.truncate(written as usize);
            return strip_win32_verbatim_prefix(&buf);
        }
    }
    let fallback: Vec<u16> = path.as_os_str().encode_wide().collect();
    strip_win32_verbatim_prefix(&fallback)
}

#[cfg(any(windows, test))]
fn strip_win32_verbatim_prefix(wide: &[u16]) -> Vec<u16> {
    const PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
    const UNC: [u16; 4] = [b'U' as u16, b'N' as u16, b'C' as u16, b'\\' as u16];
    if let Some(rest) = wide.strip_prefix(&PREFIX) {
        if let Some(unc_rest) = rest.strip_prefix(&UNC) {
            let mut out = Vec::with_capacity(2 + unc_rest.len());
            out.extend_from_slice(&[b'\\' as u16, b'\\' as u16]);
            out.extend_from_slice(unc_rest);
            return out;
        }
        if rest.len() >= 2 && rest[1] == b':' as u16 {
            return rest.to_vec();
        }
    }
    wide.to_vec()
}

#[cfg(windows)]
fn win32_wide_to_pg_bytes(wide: &[u16], original: &Path) -> Result<Vec<u8>, Error> {
    #[link(name = "kernel32")]
    extern "system" {
        fn WideCharToMultiByte(
            CodePage: u32,
            dwFlags: u32,
            lpWideCharStr: *const u16,
            cchWideChar: i32,
            lpMultiByteStr: *mut u8,
            cbMultiByte: i32,
            lpDefaultChar: *const u8,
            lpUsedDefaultChar: *mut i32,
        ) -> i32;
    }
    const CP_ACP: u32 = 0;
    const WC_NO_BEST_FIT_CHARS: u32 = 0x0400;

    if wide.is_empty() {
        return Err(Error::InvalidConfig("path must not be empty".into()));
    }
    if wide.iter().all(|&u| u < 0x80) {
        return Ok(wide.iter().map(|&u| u as u8).collect());
    }
    let mut used_default: i32 = 0;
    let needed = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            wide.len() as i32,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            &mut used_default,
        )
    };
    if needed <= 0 || used_default != 0 {
        return Err(Error::InvalidConfig(format!(
            "Windows path `{}` contains Unicode characters unsupported by PostgreSQL's ANSI filesystem API on this volume",
            original.display()
        )));
    }
    let mut bytes = vec![0u8; needed as usize];
    let written = unsafe {
        WideCharToMultiByte(
            CP_ACP,
            WC_NO_BEST_FIT_CHARS,
            wide.as_ptr(),
            wide.len() as i32,
            bytes.as_mut_ptr(),
            needed,
            std::ptr::null(),
            &mut used_default,
        )
    };
    if written <= 0 || used_default != 0 {
        return Err(Error::InvalidConfig(format!(
            "Windows path `{}` could not be encoded for PostgreSQL",
            original.display()
        )));
    }
    bytes.truncate(written as usize);
    Ok(bytes)
}

#[cfg(windows)]
fn pg_compatible_path(path: &Path) -> Result<PathBuf, Error> {
    use std::os::windows::ffi::OsStringExt;
    let wide = win32_short_wide(path);
    win32_wide_to_pg_bytes(&wide, path)?;
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&wide)))
}

#[cfg(windows)]
fn path_to_c_arg(path: &Path) -> Result<CString, Error> {
    let wide = win32_short_wide(path);
    let bytes = win32_wide_to_pg_bytes(&wide, path)?;
    CString::new(bytes).map_err(|_| {
        Error::InvalidConfig(format!("path contains interior NUL: {}", path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_callbacks_trap_null_and_zero_lengths() {
        IO.with(|io| {
            let mut io = io.borrow_mut();
            io.input = b"hello".to_vec();
            io.input_off = 0;
            io.output.clear();
            io.poisoned = None;
        });

        unsafe {
            assert_eq!(read_cb(std::ptr::null_mut(), 0), 0);
            assert_eq!(write_cb(std::ptr::null_mut(), 0), 0);
            assert!(take_io_poison().is_none());

            assert_eq!(read_cb(std::ptr::null_mut(), 16), -1);
            assert_eq!(
                take_io_poison(),
                Some("null read buffer passed by native engine")
            );

            IO.with(|io| io.borrow_mut().poisoned = None);
            assert_eq!(write_cb(std::ptr::null_mut(), 16), -1);
            assert_eq!(
                take_io_poison(),
                Some("null write buffer passed by native engine")
            );

            IO.with(|io| io.borrow_mut().poisoned = None);
            assert_eq!(dead_read_cb(std::ptr::null_mut(), 8), -1);
            assert_eq!(dead_write_cb(std::ptr::null_mut(), 8), -1);
        }
    }

    #[test]
    fn win32_verbatim_prefix_strip_handles_drive_and_unc() {
        let drive: Vec<u16> = r"\\?\C:\Users\RUNNER~1\DB".encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&strip_win32_verbatim_prefix(&drive)).unwrap(),
            r"C:\Users\RUNNER~1\DB"
        );
        let unc: Vec<u16> = r"\\?\UNC\srv\share\db".encode_utf16().collect();
        assert_eq!(
            String::from_utf16(&strip_win32_verbatim_prefix(&unc)).unwrap(),
            r"\\srv\share\db"
        );
    }

    #[test]
    fn engine_round_trip_off_thread() {
        let data_dir =
            std::env::temp_dir().join(format!("pglite-engine-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data_dir);

        let lifecycle = Arc::new(EngineLifecycle::new(EngineState::Initializing));
        let spawned = Engine::spawn(
            data_dir.clone(),
            PGliteOptions::default(),
            lifecycle.clone(),
        )
        .unwrap();
        let (cmd_tx, handle, boot_rx) = (spawned.cmd_tx, spawned.handle, spawned.boot_rx);
        futures::executor::block_on(boot_rx)
            .unwrap()
            .map_err(|f| f.error)
            .unwrap();
        assert_eq!(lifecycle.state(), EngineState::Ready);

        let mut wire = vec![b'Q'];
        let sql = b"SELECT 1;\0";
        wire.extend_from_slice(&((4 + sql.len()) as u32).to_be_bytes());
        wire.extend_from_slice(sql);

        let (reply_tx, reply_rx) = oneshot::channel();
        cmd_tx
            .send(EngineCommand::Exec {
                wire,
                reply: reply_tx,
            })
            .unwrap();
        let response = futures::executor::block_on(reply_rx).unwrap().unwrap();

        let types: Vec<u8> = {
            let mut t = Vec::new();
            let mut off = 0usize;
            while off + 5 <= response.len() {
                t.push(response[off]);
                let len = u32::from_be_bytes(response[off + 1..off + 5].try_into().unwrap());
                off += 1 + len as usize;
            }
            t
        };
        assert!(types.contains(&b'T'), "{types:?}");
        assert!(types.contains(&b'D'), "{types:?}");
        assert!(types.contains(&b'Z'), "{types:?}");

        let (close_tx, close_rx) = oneshot::channel();
        cmd_tx
            .send(EngineCommand::Close { reply: close_tx })
            .unwrap();
        futures::executor::block_on(close_rx).unwrap();
        handle.join().unwrap();
        assert_eq!(lifecycle.state(), EngineState::Closed);
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}

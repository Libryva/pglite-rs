use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(unix)]
use crate::engine::{try_lock_exclusive, unlock_exclusive};

const RUNTIME_DIR_PREFIX: &str = "pglite-rs-runtime-";
const HOME_RUNTIME_PREFIX: &str = "pglite-runtime-";
#[cfg(unix)]
const LOCK_FILE: &str = ".pglite.lock";

/// Stops postmasters stranded by a dead host process (SIGKILL,
/// `process::exit`, an interrupted test). Only postmasters execing a
/// `pglite-rs` runtime's `bin/postgres` with a data dir under `temp_root`
/// (or the system temp dir when `None`) qualify — test/dev leftovers, never
/// a real home store. Such a postmaster is an orphan once no live process
/// holds its data directory's lock: the kernel drops that lock when the
/// holder dies, so the rule holds under any process supervisor. Data
/// directories that predate the lock fall back to "parent is PID 1", which a
/// supervisor that adopts orphans defeats. Mirrors the server shutdown
/// ladder (SIGINT, group SIGTERM, SIGKILL), re-validating identity before
/// each escalation and counting only observed exits. Returns how many
/// postmasters were reaped.
pub fn reap_orphaned_postmasters(temp_root: Option<&Path>) -> usize {
    #[cfg(unix)]
    {
        let temp_root = temp_root
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        reap_orphaned_postgres(&temp_root)
    }
    #[cfg(not(unix))]
    {
        let _ = temp_root;
        0
    }
}

#[cfg(unix)]
struct Postmaster {
    pid: i32,
    ppid: i32,
    data_dir: String,
}

#[cfg(unix)]
fn ps_listing() -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,ppid=,command="])
        .output()
        .ok()?;
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(unix)]
fn temp_postmasters(ps_text: &str, temp_root: &Path) -> Vec<Postmaster> {
    let mut found = Vec::new();
    for line in ps_text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Ok(pid), Ok(ppid)) = (pid.parse::<i32>(), ppid.parse::<i32>()) else {
            continue;
        };
        if pid <= 1 {
            continue;
        }
        let rest: Vec<&str> = fields.collect();
        let Some(postgres) = rest.first() else {
            continue;
        };
        let ours = Path::new(postgres).components().any(|component| {
            let name = component.as_os_str().to_string_lossy();
            name.starts_with(RUNTIME_DIR_PREFIX) || name.starts_with(HOME_RUNTIME_PREFIX)
        });
        if !ours || !postgres.ends_with("/bin/postgres") {
            continue;
        }
        let Some(d_pos) = rest.iter().position(|arg| *arg == "-D") else {
            continue;
        };
        let Some(data_dir) = rest.get(d_pos + 1) else {
            continue;
        };
        if Path::new(data_dir).starts_with(temp_root) {
            found.push(Postmaster {
                pid,
                ppid,
                data_dir: (*data_dir).to_string(),
            });
        }
    }
    found
}

#[cfg(unix)]
fn ownership_gone(data_dir: &Path, ppid: i32) -> bool {
    let lock_path = data_dir.join(LOCK_FILE);
    if !lock_path.is_file() {
        return ppid == 1;
    }
    let Ok(lock) = std::fs::File::open(&lock_path) else {
        return false;
    };
    match try_lock_exclusive(&lock) {
        Ok(true) => {
            let _ = unlock_exclusive(&lock);
            true
        }
        _ => false,
    }
}

#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|state| !state.trim().is_empty() && !state.trim().starts_with('Z'))
        })
        .unwrap_or(false)
}

#[cfg(unix)]
fn signal_process(pid: i32, signal: &str, group: bool) -> bool {
    let target = if group {
        format!("-{pid}")
    } else {
        pid.to_string()
    };
    match std::process::Command::new("kill")
        .args([&format!("-{signal}"), &target])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

#[cfg(unix)]
fn wait_for_exit(pid: i32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !process_alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    !process_alive(pid)
}

#[cfg(unix)]
fn still_an_orphan(pid: i32, data_dir: &str, temp_root: &Path) -> bool {
    ps_listing().is_some_and(|text| {
        temp_postmasters(&text, temp_root).iter().any(|current| {
            current.pid == pid
                && current.data_dir == data_dir
                && ownership_gone(Path::new(&current.data_dir), current.ppid)
        })
    })
}

#[cfg(unix)]
fn reap_orphaned_postgres(temp_root: &Path) -> usize {
    let Some(text) = ps_listing() else {
        return 0;
    };
    let mut reaped = 0;
    for postmaster in temp_postmasters(&text, temp_root) {
        let (pid, data_dir) = (postmaster.pid, postmaster.data_dir.as_str());
        if !ownership_gone(Path::new(data_dir), postmaster.ppid) {
            continue;
        }
        let stopped =
            signal_process(pid, "INT", false) && wait_for_exit(pid, Duration::from_secs(2));
        let stopped = stopped
            || (still_an_orphan(pid, data_dir, temp_root)
                && signal_process(pid, "TERM", true)
                && wait_for_exit(pid, Duration::from_secs(1)));
        let stopped = stopped
            || (still_an_orphan(pid, data_dir, temp_root)
                && signal_process(pid, "KILL", false)
                && wait_for_exit(pid, Duration::from_secs(1)));
        if stopped {
            reaped += 1;
        }
    }
    reaped
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    static INSTANCE: AtomicU32 = AtomicU32::new(0);

    fn line(ppid: i32, exe: &str, data_dir: &str) -> String {
        format!("1234 {ppid} {exe} -D {data_dir} -k /tmp/x")
    }

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "pglite-orphan-test-{name}-{}-{}",
            std::process::id(),
            INSTANCE.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn ppid_of(pid: i32) -> Option<i32> {
        let output = std::process::Command::new("ps")
            .args(["-o", "ppid=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        String::from_utf8_lossy(&output.stdout).trim().parse().ok()
    }

    struct FakePostmaster {
        pid: i32,
        base: PathBuf,
    }

    impl FakePostmaster {
        fn start(with_lock_file: bool) -> Option<FakePostmaster> {
            let base = scratch("fake");
            let runtime = base.join("pglite-rs-runtime-test/bin");
            std::fs::create_dir_all(&runtime).unwrap();
            let source = base.join("fake_postmaster.c");
            std::fs::write(
                &source,
                "#include <signal.h>\n#include <unistd.h>\nint main(void){ signal(SIGINT, SIG_DFL); for(;;) pause(); }\n",
            )
            .unwrap();
            let compiled = std::process::Command::new("cc")
                .arg("-o")
                .arg(runtime.join("postgres"))
                .arg(&source)
                .status();
            match compiled {
                Ok(status) if status.success() => {}
                _ => {
                    let _ = std::fs::remove_dir_all(&base);
                    return None;
                }
            }
            let data = base.join("data");
            std::fs::create_dir_all(&data).unwrap();
            if with_lock_file {
                std::fs::write(data.join(".pglite.lock"), b"").unwrap();
            }

            let script = format!(
                "'{}' -D '{}' >/dev/null 2>&1 & echo $!",
                runtime.join("postgres").display(),
                data.display()
            );
            let output = std::process::Command::new("sh")
                .args(["-c", &script])
                .output()
                .unwrap();
            let pid: i32 = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse()
                .unwrap();
            let fake = FakePostmaster { pid, base };
            std::thread::sleep(Duration::from_millis(300));

            assert!(process_alive(pid), "fake postmaster must be running");
            Some(fake)
        }
    }

    impl Drop for FakePostmaster {
        fn drop(&mut self) {
            let _ = signal_process(self.pid, "KILL", false);
            std::thread::sleep(Duration::from_millis(50));
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    #[test]
    fn lists_only_our_postmasters_on_temp_data_dirs() {
        let temp = Path::new("/tmp");
        let ours = line(
            1,
            "/tmp/pglite-rs-runtime-0.3.0-abc/bin/postgres",
            "/tmp/data",
        );
        let adopted = line(
            7,
            "/tmp/pglite-rs-runtime-0.3.0-abc/bin/postgres",
            "/tmp/data",
        );
        let foreign = line(1, "/usr/lib/postgresql/bin/postgres", "/tmp/data");
        let home_data = line(
            1,
            "/tmp/pglite-rs-runtime-0.3.0-abc/bin/postgres",
            "/Users/me/.super-muse/store",
        );
        let text = [ours, foreign, adopted, home_data].join("\n");
        let found = temp_postmasters(&text, temp);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].pid, 1234);
        assert_eq!(found[0].data_dir, "/tmp/data");
        assert_eq!(found[1].ppid, 7);
    }

    #[test]
    fn ownership_is_the_data_dir_lock_once_it_exists() {
        let base = scratch("ownership");
        let unlocked = base.join("unlocked");
        let locked = base.join("locked");
        for dir in [&unlocked, &locked] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(".pglite.lock"), b"").unwrap();
        }
        let holder = std::fs::OpenOptions::new()
            .write(true)
            .open(locked.join(".pglite.lock"))
            .unwrap();
        assert!(try_lock_exclusive(&holder).unwrap());

        assert!(ownership_gone(&unlocked, 500));
        assert!(!ownership_gone(&locked, 1));

        drop(holder);
        // Closing the holder does not make the lock observable as free at
        // once while other threads are spawning processes.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !ownership_gone(&locked, 1) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ownership_gone(&locked, 1));

        let legacy = base.join("legacy");
        assert!(ownership_gone(&legacy, 1));
        assert!(!ownership_gone(&legacy, 500));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reaps_an_orphan_once_no_live_process_holds_its_lock() {
        let Some(fake) = FakePostmaster::start(true) else {
            return;
        };

        let reaped = reap_orphaned_postmasters(Some(&fake.base));
        assert!(reaped >= 1, "expected to reap the orphan");
        assert!(!process_alive(fake.pid), "orphan must be gone");
    }

    #[test]
    fn leaves_a_postmaster_with_a_live_owner_alone() {
        let Some(fake) = FakePostmaster::start(true) else {
            return;
        };
        let owner = std::fs::OpenOptions::new()
            .write(true)
            .open(fake.base.join("data").join(".pglite.lock"))
            .unwrap();
        assert!(try_lock_exclusive(&owner).unwrap());

        assert_eq!(reap_orphaned_postmasters(Some(&fake.base)), 0);
        assert!(
            process_alive(fake.pid),
            "a postmaster with a live owner must survive"
        );

        drop(owner);
    }

    #[test]
    fn legacy_data_dir_without_a_lock_follows_the_init_parent_rule() {
        let Some(fake) = FakePostmaster::start(false) else {
            return;
        };

        let parented_by_init = ppid_of(fake.pid) == Some(1);
        let reaped = reap_orphaned_postmasters(Some(&fake.base));
        if parented_by_init {
            assert!(reaped >= 1, "expected to reap the init-parented orphan");
            assert!(!process_alive(fake.pid), "orphan must be gone");
        } else {
            assert_eq!(
                reaped, 0,
                "a supervisor adopted the orphan; without a lock the rule stays conservative"
            );
            assert!(process_alive(fake.pid));
        }
    }
}

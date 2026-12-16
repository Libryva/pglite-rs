use std::path::Path;
use std::time::{Duration, Instant};

const RUNTIME_DIR_PREFIX: &str = "pglite-rs-runtime-";
const HOME_RUNTIME_PREFIX: &str = "pglite-runtime-";

/// Stops postmasters stranded by an abruptly dead host process (SIGKILL,
/// `process::exit`, an interrupted test): PPID 1, execing a `pglite-rs`
/// runtime's `bin/postgres`, with a data dir under `temp_root` (or the
/// system temp dir when `None`) — test/dev leftovers, never a real home
/// store. Mirrors the server shutdown ladder (SIGINT, group SIGTERM,
/// SIGKILL), re-validating identity before each escalation and counting
/// only observed exits. Returns how many postmasters were reaped.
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
fn orphan_postgres_pids(ps_text: &str, temp_root: &Path) -> Vec<(i32, String)> {
    let mut found = Vec::new();
    for line in ps_text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(ppid)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Ok(pid), Ok(ppid)) = (pid.parse::<i32>(), ppid.parse::<i32>()) else {
            continue;
        };
        if ppid != 1 || pid <= 1 {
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
            found.push((pid, (*data_dir).to_string()));
        }
    }
    found
}

#[cfg(unix)]
fn orphan_still_matches(pid: i32, data_dir: &str, temp_root: &Path) -> bool {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    orphan_postgres_pids(&text, temp_root)
        .iter()
        .any(|(candidate, dir)| *candidate == pid && dir == data_dir)
}

#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    std::process::Command::new("ps")
        .args(["-o", "pid=", "-p", &pid.to_string()])
        .output()
        .map(|output| !String::from_utf8_lossy(&output.stdout).trim().is_empty())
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
fn reap_orphaned_postgres(temp_root: &Path) -> usize {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output()
    else {
        return 0;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut reaped = 0;
    for (pid, data_dir) in orphan_postgres_pids(&text, temp_root) {
        let stopped =
            signal_process(pid, "INT", false) && wait_for_exit(pid, Duration::from_secs(2));
        let stopped = stopped
            || (orphan_still_matches(pid, &data_dir, temp_root)
                && signal_process(pid, "TERM", true)
                && wait_for_exit(pid, Duration::from_secs(1)));
        let stopped = stopped
            || (orphan_still_matches(pid, &data_dir, temp_root)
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
    use super::*;

    fn line(ppid: i32, exe: &str, data_dir: &str) -> String {
        format!("1234 {ppid} {exe} -D {data_dir} -k /tmp/x")
    }

    #[test]
    fn matches_only_our_orphans_with_temp_data_dirs() {
        let temp = Path::new("/tmp");
        let ours = line(
            1,
            "/tmp/pglite-rs-runtime-0.3.0-abc/bin/postgres",
            "/tmp/data",
        );
        let foreign = line(1, "/usr/lib/postgresql/bin/postgres", "/tmp/data");
        let parented = line(
            500,
            "/tmp/pglite-rs-runtime-0.3.0-abc/bin/postgres",
            "/tmp/data",
        );
        let home_data = line(
            1,
            "/tmp/pglite-rs-runtime-0.3.0-abc/bin/postgres",
            "/Users/me/.super-muse/store",
        );
        let text = [ours, foreign, parented, home_data].join("\n");
        let found = orphan_postgres_pids(&text, temp);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, 1234);
        assert_eq!(found[0].1, "/tmp/data");
    }

    #[test]
    fn reaps_a_real_orphaned_fake_postmaster() {
        let base = std::env::temp_dir().join(format!("pglite-orphan-test-{}", std::process::id()));
        let runtime = base.join("pglite-rs-runtime-test/bin");
        std::fs::create_dir_all(&runtime).unwrap();
        let source = base.join("fake_postmaster.c");
        std::fs::write(
            &source,
            "#include <unistd.h>\nint main(void){ for(;;) pause(); }\n",
        )
        .unwrap();
        let compiled = std::process::Command::new("cc")
            .arg("-o")
            .arg(runtime.join("postgres"))
            .arg(&source)
            .status();
        match compiled {
            Ok(status) if status.success() => {}
            _ => return,
        }
        let data = base.join("data");
        std::fs::create_dir_all(&data).unwrap();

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
        std::thread::sleep(Duration::from_millis(300));

        assert!(process_alive(pid), "fake postmaster must be running");
        let reaped = reap_orphaned_postmasters(Some(&base));
        assert!(reaped >= 1, "expected to reap the orphan");
        assert!(!process_alive(pid), "orphan must be gone");

        let _ = std::fs::remove_dir_all(&base);
    }
}

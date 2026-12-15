use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use futures::executor::block_on;
use pglite::{Error, PGlite, PGliteOptions};

fn spawn_child_step(step: &str, data_dir: &Path, extra: Option<&str>) -> std::process::Child {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", step, "--nocapture", "--include-ignored"])
        .env("PGLITE_DUR_CHILD", "1")
        .env("PGLITE_DUR_DIR", data_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(val) = extra {
        cmd.env("PGLITE_DUR_EXTRA", val);
    }
    cmd.spawn().unwrap()
}

fn run_child_step(step: &str, data_dir: &Path, extra: Option<&str>) -> std::process::Output {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", step, "--nocapture", "--include-ignored"])
        .env("PGLITE_DUR_CHILD", "1")
        .env("PGLITE_DUR_DIR", data_dir);
    if let Some(val) = extra {
        cmd.env("PGLITE_DUR_EXTRA", val);
    }
    cmd.output().unwrap()
}

fn wait_for_marker(child: &mut std::process::Child, expected: &str) {
    let stdout = child.stdout.take().expect("piped stdout");
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        let line = line.expect("reading child marker");
        if line.contains(expected) {
            return;
        }
    }
    panic!("child exited before printing marker `{expected}`");
}

#[test]
fn durability_crash_ownership_and_corruption_suite() {
    if std::env::var("PGLITE_DUR_CHILD").is_ok() {
        return;
    }

    let base = std::env::temp_dir().join(format!("pglite-dur-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    // 1. Production durability defaults & opt-in relaxed durability
    let def_dir = base.join("defaults");
    let out = run_child_step("dur_child_check_defaults", &def_dir, None);
    assert!(
        out.status.success(),
        "defaults check failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let rel_dir = base.join("relaxed");
    let out = run_child_step("dur_child_check_relaxed", &rel_dir, None);
    assert!(
        out.status.success(),
        "relaxed check failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. Kill immediately after acknowledged COMMIT -> must survive crash recovery
    let commit_dir = base.join("crash-commit");
    let mut child = spawn_child_step("dur_child_commit_and_park", &commit_dir, None);
    wait_for_marker(&mut child, "COMMITTED_READY");
    let _ = child.kill();
    let _ = child.wait();

    let out = run_child_step("dur_child_verify_count", &commit_dir, Some("50"));
    assert!(
        out.status.success(),
        "committed recovery failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // 3. Kill during uncommitted transaction -> committed kept, uncommitted discarded
    let uncommit_dir = base.join("crash-uncommit");
    let mut child = spawn_child_step("dur_child_uncommitted_and_park", &uncommit_dir, None);
    wait_for_marker(&mut child, "UNCOMMITTED_PARKED");
    let _ = child.kill();
    let _ = child.wait();

    let out = run_child_step("dur_child_verify_uncommitted", &uncommit_dir, None);
    assert!(
        out.status.success(),
        "uncommitted rollback recovery failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // 4. Write-heavy acknowledged commits interrupted by sudden process kill
    let heavy_dir = base.join("crash-heavy");
    let mut child = spawn_child_step("dur_child_heavy_loop", &heavy_dir, None);
    let mut acked = 0usize;
    {
        let stdout = child.stdout.take().unwrap();
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("ACK:") {
                if let Ok(n) = rest.trim().parse::<usize>() {
                    acked = n;
                    if acked >= 10 {
                        let _ = child.kill();
                        break;
                    }
                }
            }
        }
    }
    let _ = child.wait();
    assert!(
        acked >= 10,
        "expected >=10 heavy batches before kill, got {acked}"
    );
    let out = run_child_step(
        "dur_child_verify_heavy",
        &heavy_dir,
        Some(&(acked * 100).to_string()),
    );
    assert!(
        out.status.success(),
        "heavy crash recovery failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // 5. Concurrent ownership of the same data directory rejected without corruption
    let own_dir = base.join("ownership");
    let mut holder = spawn_child_step("dur_child_hold_lock", &own_dir, None);
    wait_for_marker(&mut holder, "LOCK_HELD");

    let intruder = run_child_step("dur_child_expect_ownership_err", &own_dir, None);
    assert!(
        intruder.status.success(),
        "ownership conflict check failed:\n{}\n{}",
        String::from_utf8_lossy(&intruder.stdout),
        String::from_utf8_lossy(&intruder.stderr)
    );
    let _ = holder.kill();
    let _ = holder.wait();

    // After holder exits cleanly or crashes, next owner opens cleanly
    let after_owner = run_child_step("dur_child_reopen_after_owner", &own_dir, None);
    assert!(
        after_owner.status.success(),
        "reopen after previous owner exited failed:\n{}\n{}",
        String::from_utf8_lossy(&after_owner.stdout),
        String::from_utf8_lossy(&after_owner.stderr)
    );

    // 6. Corrupted clusters and partial init directories preserved (never silently reset)
    let partial_dir = base.join("partial-no-pgver");
    std::fs::create_dir_all(partial_dir.join("base")).unwrap();
    std::fs::write(partial_dir.join("base/sentinel.bin"), b"keep-me").unwrap();
    let partial_out = run_child_step("dur_child_expect_boot_err", &partial_dir, None);
    assert!(partial_out.status.success());
    assert_eq!(
        std::fs::read(partial_dir.join("base/sentinel.bin")).unwrap(),
        b"keep-me"
    );

    // Zeroed global/pg_control on disposable fixture copy
    let corrupt_dir = base.join("corrupt-pg-control");
    copy_dir_all(&def_dir, &corrupt_dir);
    let _ = std::fs::remove_file(corrupt_dir.join(".pglite.lock"));
    let _ = std::fs::remove_file(corrupt_dir.join("postmaster.pid"));
    std::fs::write(corrupt_dir.join("global/pg_control"), vec![0u8; 8192]).unwrap();
    let corrupt_out = run_child_step("dur_child_expect_boot_err", &corrupt_dir, None);
    assert!(corrupt_out.status.success());
    assert!(corrupt_dir.join("PG_VERSION").exists());

    // 7. Unsupported PG 17 cluster preserved
    let pg17_dir = base.join("pg17-preserved");
    std::fs::create_dir_all(pg17_dir.join("base")).unwrap();
    std::fs::write(pg17_dir.join("PG_VERSION"), "17\n").unwrap();
    std::fs::write(pg17_dir.join("base/user_data"), b"pg17-bytes").unwrap();
    let pg17_out = run_child_step("dur_child_expect_pg17_err", &pg17_dir, None);
    assert!(pg17_out.status.success());
    assert_eq!(
        std::fs::read(pg17_dir.join("base/user_data")).unwrap(),
        b"pg17-bytes"
    );

    // 7b. Non-directory data_dir path rejected safely without disturbing the file
    let file_path = base.join("not-a-directory.txt");
    std::fs::write(&file_path, b"do-not-delete").unwrap();
    let file_out = run_child_step("dur_child_expect_invalid_config", &file_path, None);
    assert!(
        file_out.status.success(),
        "non-directory data_dir check failed:\n{}\n{}",
        String::from_utf8_lossy(&file_out.stdout),
        String::from_utf8_lossy(&file_out.stderr)
    );
    assert_eq!(std::fs::read(&file_path).unwrap(), b"do-not-delete");

    // 8. Simulate disk/write failure on Unix (RLIMIT_FSIZE) and confirm prior committed rows survive
    #[cfg(unix)]
    {
        let enospc_dir = base.join("enospc");
        let setup_out = run_child_step("dur_child_setup_enospc", &enospc_dir, None);
        assert!(
            setup_out.status.success(),
            "enospc setup failed:\n{}\n{}",
            String::from_utf8_lossy(&setup_out.stdout),
            String::from_utf8_lossy(&setup_out.stderr)
        );
        let fail_out = run_child_step("dur_child_hit_fsize_limit", &enospc_dir, None);
        let stdout = String::from_utf8_lossy(&fail_out.stdout);
        let stderr = String::from_utf8_lossy(&fail_out.stderr);
        assert!(
            (fail_out.status.success() && stdout.contains("ENOSPC_ERROR_CAPTURED"))
                || (!fail_out.status.success() && stderr.contains("File too large")),
            "expected safe failure or File too large abort, got status={:?}\nstdout={stdout}\nstderr={stderr}",
            fail_out.status
        );
        let recover_out = run_child_step("dur_child_verify_enospc_recovery", &enospc_dir, None);
        assert!(
            recover_out.status.success(),
            "enospc recovery failed:\n{}\n{}",
            String::from_utf8_lossy(&recover_out.stdout),
            String::from_utf8_lossy(&recover_out.stderr)
        );
    }

    let _ = std::fs::remove_dir_all(&base);
}

fn copy_dir_all(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if matches!(name.to_str(), Some(".pglite.lock" | "postmaster.pid")) {
            continue;
        }
        let target = dst.join(name);
        if entry.file_type().unwrap().is_dir() {
            copy_dir_all(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn dur_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("PGLITE_DUR_DIR").unwrap())
}

#[test]
#[ignore]
fn dur_child_check_defaults() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        for (guc, expected) in [
            ("data_checksums", "on"),
            ("fsync", "on"),
            ("synchronous_commit", "on"),
            ("full_page_writes", "on"),
        ] {
            let rows = db.query(&format!("SHOW {guc}"), &[]).await.unwrap();
            assert_eq!(rows[0].get::<&str>(0).unwrap(), expected, "{guc}");
        }
        db.close().await.unwrap();
    });
}

#[test]
#[ignore]
fn dur_child_check_relaxed() {
    block_on(async {
        let opts = PGliteOptions {
            relaxed_durability: true,
            ..Default::default()
        };
        let db = PGlite::open_with(dur_dir(), opts).await.unwrap();
        let rows = db.query("SHOW fsync", &[]).await.unwrap();
        assert_eq!(rows[0].get::<&str>(0).unwrap(), "off");
        db.close().await.unwrap();
    });
}

#[test]
#[ignore]
fn dur_child_commit_and_park() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        db.exec("CREATE TABLE items (id int PRIMARY KEY, v text)")
            .await
            .unwrap();
        let tx = db.transaction().await.unwrap();
        for i in 0..50 {
            tx.exec(&format!("INSERT INTO items VALUES ({i}, 'row-{i}')"))
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        println!("COMMITTED_READY");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
}

#[test]
#[ignore]
fn dur_child_verify_count() {
    let expected: i64 = std::env::var("PGLITE_DUR_EXTRA").unwrap().parse().unwrap();
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        let rows = db.query("SELECT count(*) FROM items", &[]).await.unwrap();
        assert_eq!(rows[0].get::<i64>(0).unwrap(), expected);
        db.close().await.unwrap();
    });
}

#[test]
#[ignore]
fn dur_child_uncommitted_and_park() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        db.exec("CREATE TABLE items (id int PRIMARY KEY, v text)")
            .await
            .unwrap();
        db.exec("INSERT INTO items VALUES (1, 'committed')")
            .await
            .unwrap();
        let tx = db.transaction().await.unwrap();
        tx.exec("INSERT INTO items VALUES (2, 'uncommitted')")
            .await
            .unwrap();
        std::mem::forget(tx);
        println!("UNCOMMITTED_PARKED");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
}

#[test]
#[ignore]
fn dur_child_verify_uncommitted() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        let rows = db
            .query("SELECT id, v FROM items ORDER BY id", &[])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<i32>(0).unwrap(), 1);
        assert_eq!(rows[0].get::<&str>(1).unwrap(), "committed");
        db.close().await.unwrap();
    });
}

#[test]
#[ignore]
fn dur_child_heavy_loop() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        db.exec("CREATE TABLE heavy (id int PRIMARY KEY, payload text)")
            .await
            .unwrap();
        let mut batch = 0usize;
        loop {
            let tx = db.transaction().await.unwrap();
            let start = batch * 100;
            for i in start..start + 100 {
                tx.exec(&format!("INSERT INTO heavy VALUES ({i}, repeat('x', 200))"))
                    .await
                    .unwrap();
            }
            tx.commit().await.unwrap();
            batch += 1;
            println!("ACK:{batch}");
        }
    });
}

#[test]
#[ignore]
fn dur_child_verify_heavy() {
    let min_expected: i64 = std::env::var("PGLITE_DUR_EXTRA").unwrap().parse().unwrap();
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        let rows = db.query("SELECT count(*) FROM heavy", &[]).await.unwrap();
        assert!(rows[0].get::<i64>(0).unwrap() >= min_expected);
        db.close().await.unwrap();
    });
}

#[test]
#[ignore]
fn dur_child_hold_lock() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        db.exec("CREATE TABLE own (v text)").await.unwrap();
        db.exec("INSERT INTO own VALUES ('held')").await.unwrap();
        println!("LOCK_HELD");
        std::mem::forget(db);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    });
}

#[test]
#[ignore]
fn dur_child_expect_ownership_err() {
    match block_on(PGlite::open(dur_dir())) {
        Err(Error::DatabaseOwnership(_)) => {}
        other => panic!("expected DatabaseOwnership, got {:?}", other.map(|_| ())),
    }
}

#[test]
#[ignore]
fn dur_child_reopen_after_owner() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        let rows = db.query("SELECT v FROM own", &[]).await.unwrap();
        assert_eq!(rows[0].get::<&str>(0).unwrap(), "held");
        db.close().await.unwrap();
    });
}

#[test]
#[ignore]
fn dur_child_expect_boot_err() {
    match block_on(PGlite::open(dur_dir())) {
        Err(Error::Boot(_)) => {}
        other => panic!("expected Error::Boot, got {:?}", other.map(|_| ())),
    }
}

#[test]
#[ignore]
fn dur_child_expect_pg17_err() {
    match block_on(PGlite::open(dur_dir())) {
        Err(Error::UnsupportedDatabaseVersion { found, .. }) => assert_eq!(found, "17"),
        other => panic!(
            "expected UnsupportedDatabaseVersion, got {:?}",
            other.map(|_| ())
        ),
    }
}

#[test]
#[ignore]
fn dur_child_expect_invalid_config() {
    match block_on(PGlite::open(dur_dir())) {
        Err(Error::InvalidConfig(_)) => {}
        other => panic!("expected Error::InvalidConfig, got {:?}", other.map(|_| ())),
    }
}

#[cfg(unix)]
#[test]
#[ignore]
fn dur_child_setup_enospc() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        db.exec("CREATE TABLE safe_rows (id int PRIMARY KEY, data text)")
            .await
            .unwrap();
        db.exec("INSERT INTO safe_rows VALUES (1, 'survives disk limit')")
            .await
            .unwrap();
        db.close().await.unwrap();
    });
}

#[cfg(unix)]
#[test]
#[ignore]
fn dur_child_hit_fsize_limit() {
    let wal_limit = 512 * 1024u64;
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let lim = libc::rlimit {
            rlim_cur: wal_limit,
            rlim_max: wal_limit,
        };
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &lim), 0);
    }
    block_on(async {
        let db = match PGlite::open(dur_dir()).await {
            Ok(db) => db,
            Err(_) => {
                println!("ENOSPC_ERROR_CAPTURED");
                return;
            }
        };
        let big = "a".repeat(32 * 1024);
        let mut failed = false;
        for i in 2..128 {
            if db
                .exec(&format!("INSERT INTO safe_rows VALUES ({i}, '{big}')"))
                .await
                .is_err()
            {
                failed = true;
                break;
            }
        }
        assert!(failed, "expected file size limit to reject large write");
        println!("ENOSPC_ERROR_CAPTURED");
        let _ = db.close().await;
    });
}

#[cfg(unix)]
#[test]
#[ignore]
fn dur_child_verify_enospc_recovery() {
    block_on(async {
        let db = PGlite::open(dur_dir()).await.unwrap();
        let rows = db
            .query("SELECT id, data FROM safe_rows WHERE id = 1", &[])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get::<&str>(1).unwrap(), "survives disk limit");
        db.close().await.unwrap();
    });
}

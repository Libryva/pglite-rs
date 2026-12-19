#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use futures::executor::block_on;

fn wait_ready(pidfile: &Path) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if std::fs::read_to_string(pidfile)
            .map(|text| text.lines().any(|line| line.trim() == "ready"))
            .unwrap_or(false)
        {
            return;
        }
        assert!(Instant::now() < deadline, "postmaster did not become ready");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn migrates_pg17_cluster() {
    let Ok(old_runtime) = std::env::var("PGLITE_PG17_RUNTIME_DIR") else {
        return;
    };
    let base = std::env::temp_dir().join(format!("pglite-migrate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let old_data = base.join("old-data");
    let new_data = base.join("new-data");
    let sock = base.join("sock");
    std::fs::create_dir_all(&sock).unwrap();

    let status = Command::new(Path::new(&old_runtime).join("bin/initdb"))
        .arg("-D")
        .arg(&old_data)
        .args(["--auth=trust", "-U", "postgres", "--no-sync"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "old initdb failed");

    let mut old = Command::new(Path::new(&old_runtime).join("bin/postgres"))
        .arg("-D")
        .arg(&old_data)
        .arg("-k")
        .arg(&sock)
        .args(["-c", "listen_addresses="])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_ready(&old_data.join("postmaster.pid"));

    let mut client = postgres::Client::connect(
        &format!("postgresql://postgres@/postgres?host={}", sock.display()),
        postgres::NoTls,
    )
    .unwrap();
    client
        .batch_execute(
            "CREATE TABLE legacy (v text);
             INSERT INTO legacy VALUES ('from-17');
             CREATE SEQUENCE legacy_seq;
             SELECT setval('legacy_seq', 41);",
        )
        .unwrap();
    drop(client);
    unsafe { libc::kill(old.id() as i32, libc::SIGINT) };
    old.wait().unwrap();

    let report = pglite::migrate_pg17_to_18(pglite::MigrationOptions {
        old_runtime_dir: old_runtime.into(),
        old_data_dir: old_data.clone(),
        new_data_dir: new_data.clone(),
        username: "postgres".into(),
        runtime_dir: None,
    })
    .unwrap();
    assert!(report.migrated);
    assert_eq!(report.source_version, "17");
    assert_eq!(report.target_version, env!("PGLITE_PG_MAJOR"));

    block_on(async {
        let db = pglite::PGlite::open(&new_data).await.unwrap();
        let rows = db.query("SELECT v FROM legacy", &[]).await.unwrap();
        assert_eq!(rows[0].get::<&str>(0).unwrap(), "from-17");
        let seq = db
            .query("SELECT last_value::bigint FROM legacy_seq", &[])
            .await
            .unwrap();
        assert_eq!(seq[0].get::<i64>(0).unwrap(), 41);
        db.close().await.unwrap();
    });

    let _ = std::fs::remove_dir_all(&base);
}

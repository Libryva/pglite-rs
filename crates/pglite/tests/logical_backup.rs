use futures::executor::block_on;
use pglite::PGlite;

const CHILD_ENV: &str = "PGLITE_TEST_LOGICAL_CHILD";

#[test]
fn logical_backup_roundtrip() {
    if std::env::var(CHILD_ENV).is_ok() {
        return;
    }
    let base = std::env::temp_dir().join(format!("pglite-logical-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let data = base.join("data");
    let dump = base.join("dump.pgdump");

    block_on(async {
        let db = PGlite::open(&data).await.unwrap();
        db.exec("CREATE TABLE things (id SERIAL PRIMARY KEY, label TEXT)")
            .await
            .unwrap();
        db.exec("INSERT INTO things (label) VALUES ('alpha'), ('beta')")
            .await
            .unwrap();
        let uri = db.tcp_uri().await.unwrap();
        pglite::logical_export(&uri, &dump, None).unwrap();
        db.close().await.unwrap();
    });
    assert!(dump.is_file(), "pg_dump must produce an archive");

    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "logical_restore_child",
            "--nocapture",
            "--include-ignored",
        ])
        .env(CHILD_ENV, "1")
        .env("PGLITE_TEST_DUMP", &dump)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "child logical restore failed:\n{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
#[ignore]
fn logical_restore_child() {
    if std::env::var(CHILD_ENV).is_err() {
        return;
    }
    #[cfg(not(feature = "multiple-process"))]
    return;
    #[cfg(feature = "multiple-process")]
    {
        let dump = std::env::var("PGLITE_TEST_DUMP").expect("child needs the dump path");
        let base =
            std::env::temp_dir().join(format!("pglite-logical-child-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        block_on(async {
            let db = PGlite::open_multi_process(&base, pglite::MultiProcessOptions::default())
                .await
                .unwrap();
            let uri = db.connection_uri().unwrap();
            pglite::logical_restore(&uri, &dump, None).unwrap();
            let rows = db
                .query("SELECT label FROM things ORDER BY id", &[])
                .await
                .unwrap();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].get::<&str>(0).unwrap(), "alpha");
            assert_eq!(rows[1].get::<&str>(0).unwrap(), "beta");
            db.close().await.unwrap();
        });
        let _ = std::fs::remove_dir_all(&base);
    }
}

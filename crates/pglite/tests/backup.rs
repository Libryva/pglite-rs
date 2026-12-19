use futures::executor::block_on;
use pglite::PGlite;

#[test]
fn physical_backup_restore_and_verification() {
    if std::env::var("PGLITE_TEST_BACKUP_CHILD").is_ok() {
        return;
    }
    let base = std::env::temp_dir().join(format!("pglite-backup-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let data = base.join("data");
    let backup = base.join("backup");
    let restored = base.join("restored");

    let manifest = block_on(async {
        let db = PGlite::open(&data).await.unwrap();
        db.exec("CREATE TABLE notes (id SERIAL PRIMARY KEY, body TEXT)")
            .await
            .unwrap();
        db.exec("INSERT INTO notes (body) VALUES ('first'), ('second')")
            .await
            .unwrap();

        let err = pglite::physical_backup(&data, &backup).unwrap_err();
        assert!(
            matches!(err, pglite::Error::DatabaseOwnership(_)),
            "a running engine must refuse the backup, got {err:?}"
        );

        db.close().await.unwrap();
        pglite::physical_backup(&data, &backup).unwrap()
    });

    assert_eq!(manifest.pg_version, env!("PGLITE_PG_MAJOR"));
    assert!(!manifest.entries.is_empty());
    assert!(manifest.entries.iter().any(|e| e.path == "PG_VERSION"));
    assert!(backup.join("MANIFEST").is_file());

    let verified = pglite::verify_backup(&backup).unwrap();
    assert_eq!(verified.entries.len(), manifest.entries.len());

    let victim = &manifest.entries[0];
    let victim_path = backup.join(&victim.path);
    let original = std::fs::read(&victim_path).unwrap();
    let mut tampered = original.clone();
    tampered[0] ^= 0xff;
    std::fs::write(&victim_path, &tampered).unwrap();
    assert!(pglite::verify_backup(&backup).is_err());
    std::fs::write(&victim_path, &original).unwrap();
    assert!(pglite::verify_backup(&backup).is_ok());

    let occupied = base.join("occupied");
    std::fs::create_dir_all(&occupied).unwrap();
    std::fs::write(occupied.join("stray"), b"x").unwrap();
    assert!(pglite::physical_restore(&backup, &occupied).is_err());

    pglite::physical_restore(&backup, &restored).unwrap();

    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "restored_child",
            "--nocapture",
            "--include-ignored",
        ])
        .env("PGLITE_TEST_BACKUP_CHILD", "1")
        .env("PGLITE_TEST_DATA_DIR", &restored)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "child restore-open failed:\n{}\n{}",
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
#[ignore]
fn restored_child() {
    let data_dir = std::env::var("PGLITE_TEST_DATA_DIR").expect("child needs a data dir");
    block_on(async {
        let db = PGlite::open(&data_dir).await.unwrap();
        let rows = db
            .query("SELECT body FROM notes ORDER BY id", &[])
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get::<&str>(0).unwrap(), "first");
        assert_eq!(rows[1].get::<&str>(0).unwrap(), "second");
        db.close().await.unwrap();
    });
}

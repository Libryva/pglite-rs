use futures::executor::block_on;
use pglite::{engine_identity, Error, PGlite};

#[test]
fn pg18_features_identity_and_version_guard() {
    let id = engine_identity();
    assert_eq!(id.crate_version, "0.3.0");
    assert_eq!(id.pg_version, "18.7");
    assert_eq!(id.pg_major, "18");
    assert_eq!(id.pg_source_commit.len(), 40);
    assert!(!id.native_patch_digest.is_empty());
    assert_eq!(id.artifact_fingerprint.len(), 64);

    block_on(async {
        let stale_pg17 =
            std::env::temp_dir().join(format!("pglite-pg17-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&stale_pg17);
        std::fs::create_dir_all(&stale_pg17).unwrap();
        std::fs::write(stale_pg17.join("PG_VERSION"), "17\n").unwrap();

        match PGlite::open(&stale_pg17).await {
            Err(Error::UnsupportedDatabaseVersion {
                found,
                expected,
                path,
            }) => {
                assert_eq!(found, "17");
                assert_eq!(expected, "18");
                assert_eq!(path, stale_pg17);
            }
            Err(other) => panic!("expected UnsupportedDatabaseVersion, got {other:?}"),
            Ok(_) => panic!("PG 17 directory must not open on PG 18 engine"),
        }
        assert_eq!(
            std::fs::read_to_string(stale_pg17.join("PG_VERSION")).unwrap(),
            "17\n"
        );
        let _ = std::fs::remove_dir_all(&stale_pg17);

        let db = PGlite::open_temp().await.unwrap();

        let rows = db.query("SELECT version()", &[]).await.unwrap();
        let ver: &str = rows[0].get(0).unwrap();
        assert!(
            ver.starts_with("PostgreSQL 18.7"),
            "unexpected server version: {ver}"
        );

        let rows = db.query("SHOW data_checksums", &[]).await.unwrap();
        assert_eq!(rows[0].get::<&str>(0).unwrap(), "on");

        let rows = db.query("SHOW io_method", &[]).await.unwrap();
        assert_eq!(rows[0].get::<&str>(0).unwrap(), "sync");

        let rows = db.query("SELECT uuidv7()::text", &[]).await.unwrap();
        let uuid: &str = rows[0].get(0).unwrap();
        assert_eq!(uuid.len(), 36);
        assert_eq!(uuid.as_bytes()[14], b'7', "expected UUIDv7, got {uuid}");

        db.exec("CREATE EXTENSION IF NOT EXISTS plpgsql")
            .await
            .unwrap();
        db.exec(
            "CREATE TABLE pl_test (n int); \
             DO $$ BEGIN INSERT INTO pl_test VALUES (123); END $$;",
        )
        .await
        .unwrap();
        let rows = db.query("SELECT n FROM pl_test", &[]).await.unwrap();
        assert_eq!(rows[0].get::<i32>(0).unwrap(), 123);

        db.close().await.unwrap();
    });
}

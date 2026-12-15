use futures::executor::block_on;
use pglite::{EngineState, Error, PGlite};

#[test]
fn ffi_lifecycle_env_restoration_and_longjmp_recovery() {
    let orig_cwd = std::env::current_dir().unwrap();
    let sentinel_tz = std::env::var_os("TZ");

    assert_eq!(PGlite::inprocess_state(), EngineState::Uninitialized);

    block_on(async {
        let stale = std::env::temp_dir().join(format!("pglite-ffi-stale17-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&stale);
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("PG_VERSION"), "17\n").unwrap();

        match PGlite::open(&stale).await {
            Err(Error::UnsupportedDatabaseVersion { .. }) => {}
            other => panic!(
                "expected UnsupportedDatabaseVersion, got {:?}",
                other.map(|_| ())
            ),
        }
        let _ = std::fs::remove_dir_all(&stale);
        assert_eq!(PGlite::inprocess_state(), EngineState::Uninitialized);

        let db = PGlite::open_temp().await.unwrap();
        assert_eq!(db.state(), EngineState::Ready);
        assert_eq!(PGlite::inprocess_state(), EngineState::Ready);

        match PGlite::open_temp().await {
            Err(Error::AlreadyOpen) => {}
            other => panic!("expected AlreadyOpen, got {:?}", other.map(|_| ())),
        }

        // Trigger multiple PostgreSQL C longjmp error paths inside Ready state
        assert!(matches!(
            db.exec("SELECT 1/0").await,
            Err(Error::Database { .. })
        ));
        assert_eq!(db.state(), EngineState::Ready);

        assert!(matches!(
            db.exec("SELEC BROKEN SYNTAX").await,
            Err(Error::Database { .. })
        ));
        assert_eq!(db.state(), EngineState::Ready);

        let tx = db.transaction().await.unwrap();
        tx.exec("CREATE TABLE tx_rec (x int)").await.unwrap();
        assert!(matches!(
            tx.exec("INSERT INTO tx_rec VALUES ('bad_int')").await,
            Err(Error::Database { .. })
        ));
        tx.rollback().await.unwrap();

        let rows = db.query("SELECT 7 * 6", &[]).await.unwrap();
        assert_eq!(rows[0].get::<i32>(0).unwrap(), 42);
        assert_eq!(db.state(), EngineState::Ready);

        let clone = db.clone();
        db.shutdown().await.unwrap();
        assert_eq!(clone.state(), EngineState::Closed);
        assert_eq!(PGlite::inprocess_state(), EngineState::Closed);

        assert!(matches!(clone.exec("SELECT 1").await, Err(Error::Closed)));
        clone.close().await.unwrap();

        match PGlite::open_temp().await {
            Err(Error::ReopenUnsupported) => {}
            other => panic!("expected ReopenUnsupported, got {:?}", other.map(|_| ())),
        }
    });

    assert_eq!(std::env::current_dir().unwrap(), orig_cwd);
    assert_eq!(std::env::var_os("TZ"), sentinel_tz);
}

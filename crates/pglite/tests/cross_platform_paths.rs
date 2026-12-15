use std::path::{Path, PathBuf};

use futures::executor::block_on;
use pglite::{Error, PGlite};

fn run_ignored_step(test_name: &str, data_dir: &Path, expected: &str) {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--nocapture", "--include-ignored"])
        .env("PGLITE_TEST_PATH_CHILD", "1")
        .env("PGLITE_TEST_XPATH_DIR", data_dir)
        .env("PGLITE_TEST_XPATH_EXPECTED", expected)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "step `{test_name}` at `{}` failed:\n{}\n{}",
        data_dir.display(),
        String::from_utf8_lossy(&status.stdout),
        String::from_utf8_lossy(&status.stderr)
    );
}

#[test]
fn paths_with_spaces_unicode_and_child_reopen() {
    if std::env::var("PGLITE_TEST_PATH_CHILD").is_ok() {
        return;
    }

    let base = std::env::temp_dir().join(format!("pglite-xpath-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let spaced = base.join("folder with spaces/sub dir/cluster");
    run_ignored_step("xpath_init_and_write", &spaced, "spaced value");
    run_ignored_step("xpath_reopen_child", &spaced, "spaced value");

    let latin_unicode = base.join("café-naïve cluster");
    run_ignored_step(
        "xpath_init_or_reject_non_acp",
        &latin_unicode,
        "latin unicode ok",
    );

    let cjk_dir = base.join("pglite-日本語-dir");
    run_ignored_step("xpath_init_or_reject_non_acp", &cjk_dir, "cjk ok");

    let mut deep: PathBuf = base.clone();
    for i in 0..8 {
        deep = deep.join(format!("segment_{i}_abcdef0123456789"));
    }
    run_ignored_step("xpath_init_and_write", &deep, "deep path ok");
    run_ignored_step("xpath_reopen_child", &deep, "deep path ok");

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
#[ignore]
fn xpath_init_and_write() {
    let data_dir = PathBuf::from(std::env::var_os("PGLITE_TEST_XPATH_DIR").unwrap());
    let expected = std::env::var("PGLITE_TEST_XPATH_EXPECTED").unwrap();
    block_on(async {
        let db = PGlite::open(&data_dir).await.unwrap();
        db.exec("CREATE TABLE xp (v text)").await.unwrap();
        db.exec(&format!("INSERT INTO xp VALUES ('{expected}')"))
            .await
            .unwrap();
        db.close().await.unwrap();
    });
}

#[test]
#[ignore]
fn xpath_init_or_reject_non_acp() {
    let data_dir = PathBuf::from(std::env::var_os("PGLITE_TEST_XPATH_DIR").unwrap());
    let expected = std::env::var("PGLITE_TEST_XPATH_EXPECTED").unwrap();
    match block_on(PGlite::open(&data_dir)) {
        Ok(db) => block_on(async {
            db.exec("CREATE TABLE xp (v text)").await.unwrap();
            db.exec(&format!("INSERT INTO xp VALUES ('{expected}')"))
                .await
                .unwrap();
            let rows = db.query("SELECT v FROM xp", &[]).await.unwrap();
            assert_eq!(rows[0].get::<&str>(0).unwrap(), expected);
            db.close().await.unwrap();
        }),
        Err(Error::InvalidConfig(_)) if cfg!(windows) => {}
        Err(e) => panic!("unexpected error for `{}`: {e}", data_dir.display()),
    }
}

#[test]
#[ignore]
fn xpath_reopen_child() {
    let data_dir = PathBuf::from(std::env::var_os("PGLITE_TEST_XPATH_DIR").unwrap());
    let expected = std::env::var("PGLITE_TEST_XPATH_EXPECTED").unwrap();
    block_on(async {
        let db = PGlite::open(&data_dir).await.unwrap();
        let rows = db.query("SELECT v FROM xp", &[]).await.unwrap();
        assert_eq!(rows[0].get::<&str>(0).unwrap(), expected);
        db.close().await.unwrap();
    });
}

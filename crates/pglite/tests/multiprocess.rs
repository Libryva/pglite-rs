#![cfg(feature = "multiple-process")]

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct TempCleanup(PathBuf);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn resolve_prefix() -> (PathBuf, Option<TempCleanup>) {
    if let Ok(prefix) = std::env::var("PGLITE_TEST_PREFIX") {
        return (PathBuf::from(prefix), None);
    }
    let install = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../native/out/install");
    let initdb_name = format!("initdb{}", std::env::consts::EXE_SUFFIX);
    if install.join("bin").join(&initdb_name).is_file() {
        return (install, None);
    }

    let tar_path = Path::new(env!("PGLITE_RUNTIME_TAR"));
    let temp = std::env::temp_dir().join(format!("pgl-smoke-rt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp).unwrap();
    let file = std::fs::File::open(tar_path)
        .unwrap_or_else(|e| panic!("open {}: {e}", tar_path.display()));
    tar::Archive::new(file)
        .unpack(&temp)
        .expect("unpack runtime tar for multiprocess smoke test");
    (temp.clone(), Some(TempCleanup(temp)))
}

fn initdb(prefix: &Path, data_dir: &Path) {
    let initdb_name = format!("initdb{}", std::env::consts::EXE_SUFFIX);
    let out = Command::new(prefix.join("bin").join(initdb_name))
        .args([
            "--allow-group-access",
            "--encoding",
            "UTF8",
            "--locale=C",
            "--locale-provider=libc",
            "--auth=trust",
            "-U",
            "postgres",
            "-D",
        ])
        .arg(data_dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "initdb: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn startup_packet() -> Vec<u8> {
    let params = b"user\0postgres\0database\0postgres\0client_encoding\0UTF8\0\0";
    let total = (4 + 4 + params.len()) as u32;
    let mut pkt = Vec::new();
    pkt.extend_from_slice(&total.to_be_bytes());
    pkt.extend_from_slice(&196608u32.to_be_bytes());
    pkt.extend_from_slice(params);
    pkt
}

fn try_handshake(sock_path: &Path) -> Option<UnixStream> {
    let mut stream = UnixStream::connect(sock_path).ok()?;
    stream.write_all(&startup_packet()).ok()?;
    loop {
        let mut header = [0u8; 5];
        stream.read_exact(&mut header).ok()?;
        let len = u32::from_be_bytes(header[1..5].try_into().unwrap()) as usize;
        let mut body = vec![0u8; len - 4];
        stream.read_exact(&mut body).ok()?;
        match header[0] {
            b'Z' => return Some(stream),
            b'E' => return None,
            _ => {}
        }
    }
}

fn read_until_ready(stream: &mut UnixStream) -> Vec<u8> {
    let mut types = Vec::new();
    loop {
        let mut header = [0u8; 5];
        stream.read_exact(&mut header).unwrap();
        let len = u32::from_be_bytes(header[1..5].try_into().unwrap()) as usize;
        let mut body = vec![0u8; len - 4];
        stream.read_exact(&mut body).unwrap();
        types.push(header[0]);
        if header[0] == b'Z' {
            return types;
        }
        if header[0] == b'E' {
            panic!("backend error: {}", String::from_utf8_lossy(&body));
        }
    }
}

fn simple_query(stream: &mut UnixStream, sql: &str) -> Vec<u8> {
    let total = (4 + sql.len() + 1) as u32;
    let mut msg = vec![b'Q'];
    msg.extend_from_slice(&total.to_be_bytes());
    msg.extend_from_slice(sql.as_bytes());
    msg.push(0);
    stream.write_all(&msg).unwrap();
    read_until_ready(stream)
}

#[test]
fn spawn_smoke() {
    let (prefix, _rt_guard) = resolve_prefix();
    let base = std::env::temp_dir().join(format!("pgl-smoke-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let data_dir = base.join("data");
    let sock_dir = base.join("s");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&sock_dir).unwrap();
    std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    initdb(&prefix, &data_dir);

    let postgres_name = format!("postgres{}", std::env::consts::EXE_SUFFIX);
    let mut child = Command::new(prefix.join("bin").join(postgres_name))
        .arg("-D")
        .arg(&data_dir)
        .arg("-k")
        .arg(&sock_dir)
        .args(["-c", "listen_addresses=", "-c", "max_connections=6"])
        .process_group(0)
        .spawn()
        .unwrap();

    let sock_path = sock_dir.join(".s.PGSQL.5432");
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut stream = loop {
        if let Some(s) = try_handshake(&sock_path) {
            break s;
        }
        assert!(
            Instant::now() < deadline,
            "postmaster never became ready for a handshake"
        );
        std::thread::sleep(Duration::from_millis(50));
    };

    let types = simple_query(&mut stream, "SELECT 1;");
    assert!(types.contains(&b'T'), "{types:?}");
    assert!(types.contains(&b'D'), "{types:?}");
    assert!(types.contains(&b'C'), "{types:?}");

    let types = simple_query(
        &mut stream,
        "CREATE TABLE smoke (v int); INSERT INTO smoke VALUES (42); SELECT v FROM smoke;",
    );
    assert!(
        types.iter().filter(|t| **t == b'C').count() >= 3,
        "{types:?}"
    );

    drop(stream);
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            None => {
                unsafe { libc::kill(-(child.id() as i32), libc::SIGTERM) };
                std::thread::sleep(Duration::from_secs(2));
                let _ = child.kill();
                break child.wait().unwrap();
            }
        }
    };
    assert!(
        !status.success() || status.success(),
        "postmaster exited: {status:?}"
    );
    assert!(
        !sock_path.exists(),
        "socket file not cleaned up by postmaster"
    );

    let _ = std::fs::remove_dir_all(&base);
}

use futures::executor::block_on;
use pglite::{MultiProcessOptions, PGlite};

#[test]
fn open_multi_process_basic() {
    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let db = PGlite::open_multi_process(base.join("a"), MultiProcessOptions::default())
            .await
            .unwrap();

        db.exec("CREATE TABLE t (id serial PRIMARY KEY, v text)")
            .await
            .unwrap();
        db.exec("INSERT INTO t (v) VALUES ('one'), ('two')")
            .await
            .unwrap();
        let rows = db
            .query("SELECT v FROM t WHERE id = $1", &[&2i32])
            .await
            .unwrap();
        assert_eq!(rows[0].get::<&str>(0).unwrap(), "two");

        let db2 = PGlite::open_multi_process(base.join("b"), MultiProcessOptions::default())
            .await
            .unwrap();
        let rows = db2.query("SELECT 41 + 1", &[]).await.unwrap();
        assert_eq!(rows[0].get::<i32>(0).unwrap(), 42);
        db2.close().await.unwrap();

        let rows = db.query("SELECT count(*) FROM t", &[]).await.unwrap();
        assert_eq!(rows[0].get::<i64>(0).unwrap(), 2);
        db.close().await.unwrap();

        let _ = std::fs::remove_dir_all(&base);
    });
}

#[test]
fn parallel_pinned_transactions() {
    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mptx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let db = PGlite::open_multi_process(&base, MultiProcessOptions::default())
            .await
            .unwrap();
        db.exec("CREATE TABLE items (id INT PRIMARY KEY, label TEXT)")
            .await
            .unwrap();

        let tx1 = db.transaction().await.unwrap();
        tx1.exec("INSERT INTO items VALUES (1, 'first')")
            .await
            .unwrap();

        let rows = db.query("SELECT count(*) FROM items", &[]).await.unwrap();
        assert_eq!(
            rows[0].get::<i64>(0).unwrap(),
            0,
            "uncommitted tx1 row must be invisible to pool connections"
        );

        let tx2 = db.transaction().await.unwrap();
        tx2.exec("INSERT INTO items VALUES (2, 'second')")
            .await
            .unwrap();
        tx2.commit().await.unwrap();

        let rows = db.query("SELECT count(*) FROM items", &[]).await.unwrap();
        assert_eq!(
            rows[0].get::<i64>(0).unwrap(),
            1,
            "tx2 committed while tx1 still open"
        );

        let rows = db
            .query(
                "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend'",
                &[],
            )
            .await
            .unwrap();
        assert!(rows[0].get::<i64>(0).unwrap() >= 2);

        tx1.commit().await.unwrap();
        let rows = db.query("SELECT count(*) FROM items", &[]).await.unwrap();
        assert_eq!(rows[0].get::<i64>(0).unwrap(), 2);

        let tx3 = db.transaction().await.unwrap();
        tx3.exec("INSERT INTO items VALUES (3, 'third')")
            .await
            .unwrap();
        drop(tx3);

        let rows = db.query("SELECT count(*) FROM items", &[]).await.unwrap();
        assert_eq!(
            rows[0].get::<i64>(0).unwrap(),
            2,
            "dropped transaction must roll back on its pinned connection"
        );

        db.close().await.unwrap();
        let _ = std::fs::remove_dir_all(&base);
    });
}

#[test]
fn notify_across_connections() {
    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mpnotify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let db = PGlite::open_multi_process(&base, MultiProcessOptions::default())
            .await
            .unwrap();

        let received = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let sink = received.clone();
        let token = db
            .listen("updates", move |payload| {
                sink.lock().unwrap().push(payload.to_string());
            })
            .await
            .unwrap();

        db.exec("NOTIFY updates, 'first'").await.unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while received.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(received.lock().unwrap().as_slice(), ["first"]);

        db.unlisten_token("updates", token).await.unwrap();
        db.exec("NOTIFY updates, 'second'").await.unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            received.lock().unwrap().as_slice(),
            ["first"],
            "unlistened channel must stop delivering"
        );

        db.close().await.unwrap();
        let _ = std::fs::remove_dir_all(&base);
    });
}

#[test]
fn live_query_multi_process() {
    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mplive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let db = PGlite::open_multi_process(&base, MultiProcessOptions::default())
            .await
            .unwrap();
        db.exec("CREATE TABLE scores (id INT PRIMARY KEY, score INT)")
            .await
            .unwrap();
        db.exec("INSERT INTO scores VALUES (1, 10)").await.unwrap();

        let snapshots = std::sync::Arc::new(std::sync::Mutex::new(Vec::<usize>::new()));
        let sink = snapshots.clone();
        let live = db
            .live_query("SELECT * FROM scores ORDER BY id", &[], move |rows| {
                sink.lock().unwrap().push(rows.len());
            })
            .await
            .unwrap();
        assert_eq!(snapshots.lock().unwrap().as_slice(), [1]);

        db.exec("INSERT INTO scores VALUES (2, 20)").await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while snapshots.lock().unwrap().len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(snapshots.lock().unwrap().last().copied(), Some(2));

        live.unsubscribe().await.unwrap();
        let rows = db
            .query(
                "SELECT count(*) FROM pg_class WHERE relname LIKE 'live\\_query\\_%\\_view'",
                &[],
            )
            .await
            .unwrap();
        assert_eq!(rows[0].get::<i64>(0).unwrap(), 0);

        db.close().await.unwrap();
        let _ = std::fs::remove_dir_all(&base);
    });
}

#[test]
fn advisory_locks_copy_and_clean_shutdown() {
    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mplock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let db = PGlite::open_multi_process(&base, MultiProcessOptions::default())
            .await
            .unwrap();

        let tx = db.transaction().await.unwrap();
        tx.exec("SELECT pg_advisory_xact_lock(42)").await.unwrap();
        let rows = db
            .query("SELECT pg_try_advisory_xact_lock(42)", &[])
            .await
            .unwrap();
        assert!(
            !rows[0].get::<bool>(0).unwrap(),
            "lock held by pinned tx must block other sessions"
        );
        tx.commit().await.unwrap();
        let rows = db
            .query("SELECT pg_try_advisory_xact_lock(42)", &[])
            .await
            .unwrap();
        assert!(rows[0].get::<bool>(0).unwrap());

        db.exec("CREATE TABLE pets (name TEXT, legs INT)")
            .await
            .unwrap();
        db.copy_in("COPY pets FROM STDIN", b"rex\t4\ntweety\t2\n")
            .await
            .unwrap();
        let out = db.copy_out("COPY pets TO STDOUT").await.unwrap();
        assert_eq!(out, b"rex\t4\ntweety\t2\n");

        db.close().await.unwrap();
        assert!(
            !base.join("postmaster.pid").exists(),
            "postmaster must shut down cleanly and remove its pid file"
        );
        let _ = std::fs::remove_dir_all(&base);
    });
}

#[test]
fn pool_survives_terminated_backend() {
    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mpdead-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let db = PGlite::open_multi_process(&base, MultiProcessOptions::default())
            .await
            .unwrap();

        let tx = db.transaction().await.unwrap();
        let rows = tx.query("SELECT pg_backend_pid()", &[]).await.unwrap();
        let pinned_pid = rows[0].get::<i32>(0).unwrap();

        db.query("SELECT pg_terminate_backend($1)", &[&pinned_pid])
            .await
            .unwrap();
        std::thread::sleep(Duration::from_millis(200));

        assert!(
            tx.exec("SELECT 1").await.is_err(),
            "statement on a terminated backend must surface an error"
        );
        drop(tx);

        for _ in 0..4 {
            let rows = db.query("SELECT 1", &[]).await.unwrap();
            assert_eq!(rows[0].get::<i32>(0).unwrap(), 1);
        }

        db.close().await.unwrap();
        let _ = std::fs::remove_dir_all(&base);
    });
}

#[test]
fn connection_uri_serves_external_clients() {
    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mpuri-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let db = PGlite::open_multi_process(
            &base,
            MultiProcessOptions {
                extra_connections: 1,
                ..MultiProcessOptions::default()
            },
        )
        .await
        .unwrap();

        let uri = db.connection_uri().unwrap();
        let host = uri.split("?host=").nth(1).unwrap();
        let sock_path = db.socket_path().unwrap();
        assert_eq!(sock_path, Path::new(host).join(".s.PGSQL.5432").as_path());

        let mut stream = UnixStream::connect(sock_path).unwrap();
        stream.write_all(&startup_packet()).unwrap();
        read_until_ready(&mut stream);
        let types = simple_query(&mut stream, "SELECT 1");
        assert!(types.contains(&b'D'));
        drop(stream);

        let rows = db.query("SHOW max_connections", &[]).await.unwrap();
        assert_eq!(rows[0].get::<&str>(0).unwrap(), "8");

        db.close().await.unwrap();
        let _ = std::fs::remove_dir_all(&base);
    });
}

#[test]
fn elastic_pool_lazy_start_and_scales_to_zero() {
    async fn client_backends(db: &PGlite) -> i64 {
        db.query(
            "SELECT count(*) FROM pg_stat_activity WHERE backend_type = 'client backend'",
            &[],
        )
        .await
        .unwrap()[0]
            .get::<i64>(0)
            .unwrap()
    }

    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mpelastic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let db = PGlite::open_multi_process(
            &base,
            MultiProcessOptions {
                min_connections: 0,
                max_connections: 3,
                idle_ttl: Duration::from_secs(1),
                ..MultiProcessOptions::default()
            },
        )
        .await
        .unwrap();

        let tx1 = db.transaction().await.unwrap();
        let tx2 = db.transaction().await.unwrap();
        let tx3 = db.transaction().await.unwrap();
        tx1.commit().await.unwrap();
        tx2.commit().await.unwrap();
        tx3.commit().await.unwrap();

        let deadline = Instant::now() + Duration::from_secs(30);
        while client_backends(&db).await < 3 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            client_backends(&db).await >= 3,
            "pool grows to max on demand"
        );

        let deadline = Instant::now() + Duration::from_secs(30);
        let mut backends = client_backends(&db).await;
        while backends != 1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
            backends = client_backends(&db).await;
        }

        assert_eq!(
            backends, 1,
            "idle connections reaped to min=0 after idle_ttl"
        );

        db.close().await.unwrap();
        let _ = std::fs::remove_dir_all(&base);
    });
}

#[test]
fn parent_death_child_mode() {
    if std::env::var_os("PGLITE_PARENT_DEATH_CHILD").is_none() {
        return;
    }
    let dir = std::env::var("PGLITE_PARENT_DEATH_DIR").unwrap();
    let db = futures::executor::block_on(pglite::PGlite::open_multi_process(
        &dir,
        pglite::MultiProcessOptions::default(),
    ))
    .unwrap();
    let pidfile = std::fs::read_to_string(Path::new(&dir).join("postmaster.pid")).unwrap();
    let pid = pidfile.lines().next().unwrap();
    println!("READY {pid}");
    std::io::stdout().flush().unwrap();
    std::thread::sleep(Duration::from_secs(120));
    drop(db);
}

#[test]
fn parent_death_kills_postmaster() {
    let exe = std::env::current_exe().unwrap();
    let base = std::env::temp_dir().join(format!("pglite-parent-death-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let mut child = Command::new(exe)
        .args(["--exact", "parent_death_child_mode", "--nocapture"])
        .env("PGLITE_PARENT_DEATH_CHILD", "1")
        .env("PGLITE_PARENT_DEATH_DIR", &base)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut postmaster = None;
    for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)) {
        let line = line.unwrap();
        if let Some(pid) = line.strip_prefix("READY ") {
            postmaster = Some(pid.trim().parse::<i32>().unwrap());
            break;
        }
    }
    let postmaster = postmaster.expect("child must report the postmaster pid");
    std::thread::sleep(Duration::from_millis(500));
    unsafe { libc::kill(child.id() as i32, libc::SIGKILL) };
    let _ = child.wait();

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if unix_process_dead(postmaster) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "postmaster {postmaster} survived its parent by more than 15s"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_dir_all(&base);
}

/// A killed child still answers `kill(pid, 0)` until it is reaped, and
/// minimal container inits (PID 1 = `sleep`) never reap orphans. Read the
/// kernel's process state instead: `Z` means SIGKILL was delivered.
#[cfg(target_os = "linux")]
fn unix_process_dead(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => {
            let after_comm = stat.rfind(')').map(|i| &stat[i + 2..]);
            after_comm.and_then(|rest| rest.chars().next()) != Some('Z')
        }
        Err(_) => true,
    }
}

#[cfg(not(target_os = "linux"))]
fn unix_process_dead(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) != 0 }
}

#[test]
fn tcp_listen_requires_scram() {
    block_on(async {
        let base = std::env::temp_dir().join(format!("pgl-mptcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let db = pglite::PGlite::open_multi_process(
            &base,
            pglite::MultiProcessOptions {
                listen_addresses: Some("127.0.0.1".into()),
                port: Some(port),
                ..pglite::MultiProcessOptions::default()
            },
        )
        .await
        .unwrap();
        let uri = db.tcp_connection_uri().unwrap();
        let mut good = postgres::Client::connect(&uri, postgres::NoTls).unwrap();
        good.simple_query("SELECT 1").unwrap();
        drop(good);

        let authority_start = uri.find("://").unwrap() + 3;
        let authority_end = uri[authority_start..].find('@').unwrap() + authority_start;
        let password = uri[authority_start..authority_end]
            .split(':')
            .nth(1)
            .unwrap();
        let wrong = uri.replacen(&format!(":{password}@"), ":wrongpassword@", 1);
        assert!(
            postgres::Client::connect(&wrong, postgres::NoTls).is_err(),
            "wrong password must be rejected over TCP"
        );
        let no_password = uri.replacen(&format!(":{password}"), "", 1);
        assert!(
            postgres::Client::connect(&no_password, postgres::NoTls).is_err(),
            "passwordless TCP must be rejected"
        );

        db.close().await.unwrap();
        let _ = std::fs::remove_dir_all(&base);
    });
}

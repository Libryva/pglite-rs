use std::sync::OnceLock;
use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, Criterion};
use futures::executor::block_on;
use pglite::PGlite;

static DB: OnceLock<PGlite> = OnceLock::new();

fn db() -> &'static PGlite {
    DB.get_or_init(|| {
        block_on(async {
            let cold = Instant::now();
            let db = PGlite::open_temp().await.unwrap();
            let cold_open = cold.elapsed();
            db.exec("CREATE TABLE bench (id SERIAL PRIMARY KEY, n INT, payload TEXT)")
                .await
                .unwrap();
            db.exec("INSERT INTO bench (n, payload) VALUES (42, 'answer')")
                .await
                .unwrap();

            for count in [10_000u32, 100_000] {
                let elapsed = insert_rows(&db, count).await;
                eprintln!(
                    "bench insert {count}: {:?} ({:.0} rows/s)",
                    elapsed,
                    f64::from(count) / elapsed.as_secs_f64()
                );
            }

            let query_time = query_point(&db).await;
            eprintln!("bench point_query: {:?}", query_time);

            let warm = Instant::now();
            db.exec("SELECT 1").await.unwrap();
            eprintln!("bench warm_roundtrip: {:?}", warm.elapsed());

            let rss = resident_set_bytes();
            eprintln!("bench resources: rss={} MiB", rss / (1024 * 1024));
            let stats = db.stats().await.unwrap();
            eprintln!(
                "bench resources: db_size={} KiB tables={} dead={}",
                stats.database_size_bytes / 1024,
                stats.user_tables,
                stats.dead_tuples
            );
            idle_cpu_report();
            memory_soak(&db, soak_seconds()).await;
            eprintln!("bench cold_open: {cold_open:?}");
            db
        })
    })
}

async fn insert_rows(db: &PGlite, count: u32) -> Duration {
    let started = Instant::now();
    let tx = db.transaction().await.unwrap();
    tx.exec("CREATE TABLE IF NOT EXISTS insert_bench (n INT)")
        .await
        .unwrap();
    for start in (0..count).step_by(1000) {
        let values: Vec<String> = (start..(start + 1000).min(count))
            .map(|i| format!("({i})"))
            .collect();
        tx.exec(&format!(
            "INSERT INTO insert_bench (n) VALUES {}",
            values.join(",")
        ))
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    let elapsed = started.elapsed();
    db.exec("TRUNCATE insert_bench").await.unwrap();
    elapsed
}

async fn query_point(db: &PGlite) -> Duration {
    let started = Instant::now();
    let rows = db
        .query("SELECT payload FROM bench WHERE id = $1", &[&1])
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(rows.len(), 1);
    elapsed
}

fn soak_seconds() -> u64 {
    std::env::var("PGLITE_SOAK_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(10)
}

fn cpu_time() -> Duration {
    #[cfg(unix)]
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) == 0 {
            let user = Duration::new(
                usage.ru_utime.tv_sec as u64,
                (usage.ru_utime.tv_usec as u32) * 1000,
            );
            let system = Duration::new(
                usage.ru_stime.tv_sec as u64,
                (usage.ru_stime.tv_usec as u32) * 1000,
            );
            return user + system;
        }
        Duration::ZERO
    }
    #[cfg(not(unix))]
    {
        Duration::ZERO
    }
}

fn idle_cpu_report() {
    let window = Duration::from_secs(3);
    let before = cpu_time();
    std::thread::sleep(window);
    let delta = cpu_time() - before;
    eprintln!(
        "bench idle_cpu: {:.2}% over {}s idle ({} ms CPU)",
        delta.as_secs_f64() / window.as_secs_f64() * 100.0,
        window.as_secs(),
        delta.as_millis()
    );
}

fn current_rss_bytes() -> u64 {
    let pid = std::process::id().to_string();
    std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()
        .and_then(|output| {
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<u64>()
                .ok()
        })
        .map(|kib| kib * 1024)
        .unwrap_or(0)
}

async fn memory_soak(db: &PGlite, seconds: u64) {
    let started = Instant::now();
    let rss_start = current_rss_bytes();
    let mut rss_max = rss_start;
    let mut iterations = 0u64;
    db.exec("CREATE TABLE IF NOT EXISTS soak (n INT)")
        .await
        .unwrap();
    while started.elapsed() < Duration::from_secs(seconds) {
        db.exec("INSERT INTO soak VALUES (1)").await.unwrap();
        db.query("SELECT count(*) FROM soak", &[]).await.unwrap();
        db.exec("DELETE FROM soak").await.unwrap();
        iterations += 1;
        rss_max = rss_max.max(current_rss_bytes());
    }
    let rss_end = current_rss_bytes();
    let growth = rss_end.saturating_sub(rss_start);
    eprintln!(
        "bench soak: {seconds}s {iterations} iterations rss_start={} KiB rss_end={} KiB rss_max={} KiB growth={} KiB",
        rss_start / 1024,
        rss_end / 1024,
        rss_max / 1024,
        growth / 1024
    );
}

fn resident_set_bytes() -> u64 {
    #[cfg(unix)]
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) == 0 {
            #[cfg(target_os = "macos")]
            {
                return usage.ru_maxrss as u64;
            }
            #[cfg(not(target_os = "macos"))]
            {
                return (usage.ru_maxrss as u64) * 1024;
            }
        }
        0
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn point_query(c: &mut Criterion) {
    let db = db();
    c.bench_function("point_query_by_pk", |b| {
        b.iter(|| {
            block_on(async {
                let rows = db
                    .query("SELECT payload FROM bench WHERE id = $1", &[&1])
                    .await
                    .unwrap();
                criterion::black_box(rows);
            })
        })
    });
}

fn point_query_cached(c: &mut Criterion) {
    let db = db();
    c.bench_function("point_query_by_pk_cached", |b| {
        b.iter(|| {
            block_on(async {
                let rows = db
                    .query_cached("SELECT payload FROM bench WHERE id = $1", &[&1])
                    .await
                    .unwrap();
                criterion::black_box(rows);
            })
        })
    });
}

#[cfg(feature = "pgvector")]
fn vector_knn(c: &mut Criterion) {
    let db = db();
    block_on(async {
        db.exec("CREATE EXTENSION IF NOT EXISTS vector")
            .await
            .unwrap();
        db.exec("CREATE TABLE vectors (embedding vector(3))")
            .await
            .unwrap();
        db.exec("INSERT INTO vectors VALUES ('[1,2,3]'), ('[4,5,6]'), ('[7,8,9]')")
            .await
            .unwrap();
    });
    c.bench_function("vector_knn", |b| {
        b.iter(|| {
            block_on(async {
                let rows = db
                    .query(
                        "SELECT embedding::text FROM vectors ORDER BY embedding <-> '[1,2,4]' LIMIT 1",
                        &[],
                    )
                    .await
                    .unwrap();
                criterion::black_box(rows);
            })
        })
    });
}

#[cfg(not(feature = "pgvector"))]
fn vector_knn(_c: &mut Criterion) {}

criterion_group!(benches, point_query, point_query_cached, vector_knn);
criterion_main!(benches);

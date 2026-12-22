#![cfg(feature = "pgvector")]

use futures::executor::block_on;
use pglite::PGlite;

const QUERY: &str = "'[5,5,0.5]'";
const K: usize = 5;

async fn neighbour_distances(db: &PGlite) -> Vec<f64> {
    db.query(
        &format!(
            "SELECT (embedding <-> {QUERY})::float8 FROM items ORDER BY embedding <-> {QUERY} LIMIT {K}"
        ),
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|row| row.get::<f64>(0).unwrap())
    .collect()
}

fn assert_same_profile(actual: &[f64], expected: &[f64], label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: row count");
    let mut actual = actual.to_vec();
    let mut expected = expected.to_vec();
    actual.sort_by(|a, b| a.partial_cmp(b).unwrap());
    expected.sort_by(|a, b| a.partial_cmp(b).unwrap());
    for (a, e) in actual.iter().zip(expected.iter()) {
        assert!(
            (a - e).abs() < 1e-6,
            "{label}: distance profile differs ({actual:?} vs {expected:?})"
        );
    }
}

#[test]
fn hnsw_and_ivfflat_indexes_match_the_exact_search_profile() {
    block_on(async {
        let db = PGlite::open_temp().await.unwrap();
        db.exec("CREATE EXTENSION vector").await.unwrap();
        db.exec("CREATE TABLE items (id INT, embedding vector(3))")
            .await
            .unwrap();
        let mut values = Vec::new();
        for id in 0..200 {
            let x = (id % 10) as f64;
            let y = ((id / 10) % 10) as f64;
            let z = (id / 100) as f64;
            values.push(format!("({id}, '[{x},{y},{z}]')"));
        }
        db.exec(&format!("INSERT INTO items VALUES {}", values.join(",")))
            .await
            .unwrap();

        let exact = neighbour_distances(&db).await;
        assert_eq!(exact.len(), K);

        db.exec("CREATE INDEX items_hnsw ON items USING hnsw (embedding vector_l2_ops)")
            .await
            .unwrap();
        db.exec("SET enable_seqscan = off").await.unwrap();
        let hnsw = neighbour_distances(&db).await;
        assert_same_profile(&hnsw, &exact, "HNSW");

        let plan = db
            .query(
                &format!("EXPLAIN SELECT id FROM items ORDER BY embedding <-> {QUERY} LIMIT {K}"),
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<&str>(0).unwrap().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            plan.contains("items_hnsw"),
            "planner must use the HNSW index:\n{plan}"
        );

        db.exec("DROP INDEX items_hnsw").await.unwrap();
        db.exec(
            "CREATE INDEX items_ivfflat ON items USING ivfflat (embedding vector_l2_ops) WITH (lists = 2)",
        )
        .await
        .unwrap();
        db.exec("SET ivfflat.probes = 2").await.unwrap();
        let ivfflat = neighbour_distances(&db).await;
        assert_same_profile(&ivfflat, &exact, "IVFFlat");

        db.close().await.unwrap();
    });
}

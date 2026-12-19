#![cfg(feature = "tcp-gateway")]

use std::time::Duration;

use futures::executor::block_on;
use pglite::PGlite;
use postgres::{Client, NoTls};

#[cfg(feature = "gateway-tests")]
use diesel_migrations::{embed_migrations, EmbeddedMigrations};

#[cfg(feature = "gateway-tests")]
pub const MIGRATIONS: EmbeddedMigrations = embed_migrations!("tests/tcp_gateway_migrations");

fn wrong_password_uri(uri: &str) -> String {
    let authority = uri.split('@').next().expect("uri carries authority");
    let password = authority.rsplit(':').next().expect("uri carries password");
    uri.replacen(&format!(":{password}@"), ":deadbeefdeadbeef@", 1)
}

#[test]
fn tcp_gateway_scenarios() {
    block_on(async {
        let db = PGlite::open_temp().await.unwrap();
        db.exec("CREATE TABLE shared_items (name TEXT)")
            .await
            .unwrap();
        db.exec("INSERT INTO shared_items VALUES ('from-direct-api')")
            .await
            .unwrap();

        let uri = db.tcp_uri().await.unwrap();
        assert!(uri.contains("@127.0.0.1:"), "uri must be loopback: {uri}");
        assert_eq!(db.tcp_uri().await.unwrap(), uri);

        let mut client = Client::connect(&uri, NoTls).unwrap();
        let rows = client.query("SELECT name FROM shared_items", &[]).unwrap();
        assert_eq!(rows[0].get::<_, &str>(0), "from-direct-api");

        // Writes over the wire are visible through the direct API.
        client
            .batch_execute("INSERT INTO shared_items VALUES ('from-wire')")
            .unwrap();
        drop(client);

        let rows = db
            .query("SELECT name FROM shared_items ORDER BY name", &[])
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);

        // Wrong password is rejected while the right one works.
        assert!(Client::connect(&wrong_password_uri(&uri), NoTls).is_err());

        // Single-session: a second client waits for the first to finish.
        let mut first = Client::connect(&uri, NoTls).unwrap();
        first.simple_query("SELECT 1").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread_uri = uri.clone();
        std::thread::spawn(move || {
            let result = Client::connect(&thread_uri, NoTls)
                .and_then(|mut client| client.query("SELECT 42", &[]).map(|rows| rows.len()))
                .map_err(|e| e.to_string());
            let _ = tx.send(result);
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(500)).is_err(),
            "second client must wait behind the first"
        );
        drop(first);
        let rows = rx
            .recv_timeout(Duration::from_secs(15))
            .expect("second client completes after the first disconnects")
            .unwrap();
        assert_eq!(rows, 1);

        #[cfg(feature = "gateway-tests")]
        diesel_sync_scenarios(&uri);

        db.close().await.unwrap();
    });
}

#[cfg(feature = "gateway-tests")]
fn diesel_sync_scenarios(uri: &str) {
    use diesel::prelude::*;
    use diesel::PgConnection;
    use diesel_migrations::MigrationHarness;

    #[derive(QueryableByName, Debug, PartialEq)]
    struct NameRow {
        #[diesel(sql_type = diesel::sql_types::Text)]
        name: String,
    }

    let mut conn = PgConnection::establish(uri).unwrap();

    diesel::sql_query("CREATE TABLE diesel_items (id SERIAL PRIMARY KEY, name TEXT NOT NULL)")
        .execute(&mut conn)
        .unwrap();
    diesel::sql_query("INSERT INTO diesel_items (name) VALUES ($1)")
        .bind::<diesel::sql_types::Text, _>("widget")
        .execute(&mut conn)
        .unwrap();

    conn.transaction::<_, diesel::result::Error, _>(|conn| {
        diesel::sql_query("INSERT INTO diesel_items (name) VALUES ($1)")
            .bind::<diesel::sql_types::Text, _>("in-transaction")
            .execute(conn)?;
        Ok(())
    })
    .unwrap();

    let rows: Vec<NameRow> = diesel::sql_query("SELECT name FROM diesel_items ORDER BY id")
        .load(&mut conn)
        .unwrap();
    assert_eq!(
        rows,
        vec![
            NameRow {
                name: "widget".into()
            },
            NameRow {
                name: "in-transaction".into()
            },
        ]
    );

    let applied = conn
        .run_pending_migrations(MIGRATIONS)
        .unwrap_or_else(|e| panic!("migrations failed: {e}"));
    assert_eq!(applied.len(), 1);
    let second_run = conn
        .run_pending_migrations(MIGRATIONS)
        .unwrap_or_else(|e| panic!("second migration run failed: {e}"));
    assert!(second_run.is_empty());

    let rows: Vec<NameRow> = diesel::sql_query("SELECT name FROM migrated_items")
        .load(&mut conn)
        .unwrap();
    assert_eq!(rows[0].name, "from-migration");

    #[cfg(feature = "pgvector")]
    {
        diesel::sql_query("CREATE EXTENSION vector")
            .execute(&mut conn)
            .unwrap();
        diesel::sql_query("CREATE TABLE embeddings (embedding vector(3) NOT NULL)")
            .execute(&mut conn)
            .unwrap();
        diesel::sql_query("INSERT INTO embeddings VALUES ('[1,2,3]'), ('[4,5,6]')")
            .execute(&mut conn)
            .unwrap();

        #[derive(QueryableByName, Debug)]
        struct EmbeddingRow {
            #[diesel(sql_type = diesel::sql_types::Text)]
            embedding: String,
        }
        let rows: Vec<EmbeddingRow> = diesel::sql_query(
            "SELECT embedding::text AS embedding FROM embeddings \
             ORDER BY embedding <-> '[1,2,4]' LIMIT 1",
        )
        .load(&mut conn)
        .unwrap();
        assert_eq!(rows[0].embedding, "[1,2,3]");
    }
}

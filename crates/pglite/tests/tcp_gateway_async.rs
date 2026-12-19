#![cfg(feature = "gateway-tests")]

use diesel::prelude::*;
use diesel_async::{AsyncConnection, AsyncPgConnection, RunQueryDsl};
use pglite::PGlite;

#[tokio::test]
async fn diesel_async_and_sqlx_scenarios() {
    let db = PGlite::open_temp().await.unwrap();
    let uri = db.tcp_uri().await.unwrap();

    let mut conn = AsyncPgConnection::establish(&uri).await.unwrap();
    diesel::sql_query("CREATE TABLE async_items (id SERIAL PRIMARY KEY, name TEXT NOT NULL)")
        .execute(&mut conn)
        .await
        .unwrap();
    diesel::sql_query("INSERT INTO async_items (name) VALUES ($1)")
        .bind::<diesel::sql_types::Text, _>("async-widget")
        .execute(&mut conn)
        .await
        .unwrap();

    #[derive(QueryableByName, Debug)]
    struct NameRow {
        #[diesel(sql_type = diesel::sql_types::Text)]
        name: String,
    }
    let rows: Vec<NameRow> = diesel::sql_query("SELECT name FROM async_items")
        .load(&mut conn)
        .await
        .unwrap();
    assert_eq!(rows[0].name, "async-widget");
    drop(conn);

    use sqlx::Row as _;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&uri)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE sqlx_items (name TEXT NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sqlx_items (name) VALUES ($1)")
        .bind("sqlx-widget")
        .execute(&pool)
        .await
        .unwrap();
    let row = sqlx::query("SELECT name FROM sqlx_items")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>(0), "sqlx-widget");

    pool.close().await;
    db.close().await.unwrap();
}

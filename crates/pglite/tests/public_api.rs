use futures::executor::block_on;
use pglite::PGlite;

#[test]
fn public_api_surface() {
    block_on(async {
        let db = PGlite::open_temp().await.unwrap();

        db.exec("CREATE TABLE items (id SERIAL PRIMARY KEY, n INT)")
            .await
            .unwrap();
        let inserted = db
            .exec_affected("INSERT INTO items (n) VALUES (1), (2), (3)")
            .await
            .unwrap();
        assert_eq!(inserted, 3);
        let updated = db
            .exec_affected("UPDATE items SET n = n + 10 WHERE n >= 2")
            .await
            .unwrap();
        assert_eq!(updated, 2);
        let deleted = db
            .exec_affected("DELETE FROM items WHERE n = 1")
            .await
            .unwrap();
        assert_eq!(deleted, 1);
        // Multi-statement: counts are summed.
        let summed = db
            .exec_affected("INSERT INTO items (n) VALUES (7); INSERT INTO items (n) VALUES (8)")
            .await
            .unwrap();
        assert_eq!(summed, 2);

        let row = db
            .query_one("SELECT count(*)::bigint FROM items", &[])
            .await
            .unwrap();
        assert_eq!(row.get::<i64>(0).unwrap(), 4);
        assert!(db
            .query_opt("SELECT n FROM items WHERE n = 999", &[])
            .await
            .unwrap()
            .is_none());
        assert!(db.query_one("SELECT n FROM items", &[]).await.is_err());
        assert!(db
            .query_one("SELECT n FROM items WHERE n = 999", &[])
            .await
            .is_err());
        assert!(db.query_opt("SELECT n FROM items", &[]).await.is_err());

        db.exec("CREATE TABLE series (i INT)").await.unwrap();
        let values: Vec<String> = (0..500).map(|i| format!("({i})")).collect();
        db.exec(&format!("INSERT INTO series VALUES {}", values.join(",")))
            .await
            .unwrap();
        let mut stream = db
            .query_stream("SELECT i FROM series ORDER BY i", &[])
            .await
            .unwrap();
        let first_five: Vec<i32> = stream
            .by_ref()
            .take(5)
            .map(|row| row.unwrap().get::<i32>(0).unwrap())
            .collect();
        assert_eq!(first_five, vec![0, 1, 2, 3, 4]);
        drop(stream);
        let total = db
            .query_stream("SELECT i FROM series", &[])
            .await
            .unwrap()
            .filter(|row| row.is_ok())
            .count();
        assert_eq!(total, 500);

        let before = db.get_guc("work_mem").await.unwrap();
        db.set_guc("work_mem", "16MB").await.unwrap();
        let after = db.get_guc("work_mem").await.unwrap();
        assert_ne!(before, after);
        assert!(after.contains("16"), "unexpected work_mem value {after}");
        assert!(db.set_guc("not_a_real_parameter", "1").await.is_err());
        assert!(db.set_guc("shared_buffers", "1MB").await.is_err());
        assert!(db.set_guc("work_mem", "not-a-size").await.is_err());
        assert!(db.get_guc("not_a_real_parameter").await.is_err());

        // Statement cache: repeated SQL reuses the prepared statement,
        // different parameters work, and eviction re-prepares cleanly.
        let hit1 = db
            .query_cached("SELECT n FROM items WHERE n = $1", &[&12])
            .await
            .unwrap();
        let hit2 = db
            .query_cached("SELECT n FROM items WHERE n = $1", &[&12])
            .await
            .unwrap();
        assert_eq!(hit1[0].get::<i32>(0).unwrap(), 12);
        assert_eq!(hit2[0].get::<i32>(0).unwrap(), 12);
        let other_param = db
            .query_cached("SELECT n FROM items WHERE n = $1", &[&13])
            .await
            .unwrap();
        assert_eq!(other_param[0].get::<i32>(0).unwrap(), 13);
        for i in 0..70 {
            db.query_cached(&format!("SELECT {i}"), &[]).await.unwrap();
        }
        let re_prepared = db
            .query_cached("SELECT n FROM items WHERE n = $1", &[&12])
            .await
            .unwrap();
        assert_eq!(re_prepared[0].get::<i32>(0).unwrap(), 12);

        db.exec("INSERT INTO items (n) VALUES (4), (5)")
            .await
            .unwrap();
        db.exec("DELETE FROM items WHERE n = 5").await.unwrap();
        db.vacuum_analyze().await.unwrap();
        db.checkpoint().await.unwrap();
        let stats = db.stats().await.unwrap();
        assert!(stats.database_size_bytes > 0);
        assert!(stats.user_tables >= 2, "tables: {}", stats.user_tables);
        assert_eq!(stats.dead_tuples, 0);

        db.close().await.unwrap();
    });
}

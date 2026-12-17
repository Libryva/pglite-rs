use std::collections::HashMap;
use std::sync::Arc;

use bytes::BytesMut;
use postgres_protocol::message::{backend::Message, frontend};
use postgres_types::{ToSql, Type};

use crate::db::{PGlite, Via};
use crate::error::Error;
use crate::row::{Column, Row};

/// Row-by-row reader over a query response. Rows are decoded lazily as the
/// iterator advances; the wire response itself is buffered by the engine.
pub struct RowStream {
    columns: Arc<Vec<Column>>,
    buf: BytesMut,
    failed: bool,
}

impl RowStream {
    fn new(columns: Arc<Vec<Column>>, response: Vec<u8>) -> RowStream {
        RowStream {
            columns,
            buf: BytesMut::from(&response[..]),
            failed: false,
        }
    }
}

impl Iterator for RowStream {
    type Item = Result<Row, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failed {
            return None;
        }
        loop {
            let message = match Message::parse(&mut self.buf) {
                Ok(Some(message)) => message,
                Ok(None) => return None,
                Err(e) => {
                    self.failed = true;
                    return Some(Err(Error::Protocol(e.to_string())));
                }
            };
            if let Message::DataRow(body) = message {
                match Row::new(self.columns.clone(), body) {
                    Ok(row) => return Some(Ok(row)),
                    Err(e) => {
                        self.failed = true;
                        return Some(Err(e));
                    }
                }
            }
        }
    }
}

const STATEMENT_CACHE_CAPACITY: usize = 64;

struct CachedStatement {
    name: String,
    param_types: Vec<Type>,
    columns: Arc<Vec<Column>>,
    last_used: u64,
}

pub(crate) struct StatementCache {
    entries: HashMap<String, CachedStatement>,
    counter: u32,
    tick: u64,
}

impl StatementCache {
    pub(crate) fn new() -> StatementCache {
        StatementCache {
            entries: HashMap::new(),
            counter: 0,
            tick: 0,
        }
    }

    fn next_name(&mut self) -> String {
        self.counter += 1;
        format!("pgl_stmt_{}", self.counter)
    }

    fn take(&mut self, sql: &str) -> Option<(String, Vec<Type>, Arc<Vec<Column>>)> {
        self.tick += 1;
        let tick = self.tick;
        let entry = self.entries.get_mut(sql)?;
        entry.last_used = tick;
        Some((
            entry.name.clone(),
            entry.param_types.clone(),
            entry.columns.clone(),
        ))
    }

    fn insert(
        &mut self,
        sql: String,
        name: String,
        param_types: Vec<Type>,
        columns: Arc<Vec<Column>>,
    ) -> Option<String> {
        self.tick += 1;
        let tick = self.tick;
        let evicted = if self.entries.len() >= STATEMENT_CACHE_CAPACITY {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            oldest
                .and_then(|key| self.entries.remove(&key))
                .map(|e| e.name)
        } else {
            None
        };
        self.entries.insert(
            sql,
            CachedStatement {
                name,
                param_types,
                columns,
                last_used: tick,
            },
        );
        evicted
    }

    fn remove(&mut self, sql: &str) -> Option<String> {
        self.entries.remove(sql).map(|entry| entry.name)
    }
}

pub(crate) fn decode_rows(columns: Arc<Vec<Column>>, response: &[u8]) -> Result<Vec<Row>, Error> {
    let mut rows = Vec::new();
    let mut buf = BytesMut::from(response);
    while let Some(message) =
        Message::parse(&mut buf).map_err(|e| Error::Protocol(e.to_string()))?
    {
        if let Message::DataRow(body) = message {
            rows.push(Row::new(columns.clone(), body)?);
        }
    }
    Ok(rows)
}

/// Aggregate figures for the embedded database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseStats {
    pub database_size_bytes: i64,
    pub user_tables: i64,
    pub dead_tuples: i64,
    pub client_backends: i64,
}

fn command_tag_counts(response: &[u8]) -> Result<u64, Error> {
    let mut total = 0u64;
    let mut buf = BytesMut::from(response);
    while let Some(message) =
        Message::parse(&mut buf).map_err(|e| Error::Protocol(e.to_string()))?
    {
        if let Message::CommandComplete(body) = message {
            let tag = body.tag().map_err(|e| Error::Protocol(e.to_string()))?;
            if let Some(count) = tag.rsplit(' ').next().and_then(|n| n.parse::<u64>().ok()) {
                total += count;
            }
        }
    }
    Ok(total)
}

impl PGlite {
    /// Executes one or more statements and returns the number of rows
    /// affected, summed over the command tags that report a count.
    pub async fn exec_affected(&self, sql: &str) -> Result<u64, Error> {
        let _guard = self.serial_guard().await;
        let mut wire = BytesMut::new();
        frontend::query(sql, &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        let response = self.route(Via::backend(), wire.to_vec()).await?;
        self.process_response(&response)?;
        command_tag_counts(&response)
    }

    /// Runs a query that must return exactly one row.
    pub async fn query_one(&self, sql: &str, params: &[&(dyn ToSql + Sync)]) -> Result<Row, Error> {
        let rows = self.query(sql, params).await?;
        let mut rows = rows.into_iter();
        match (rows.next(), rows.next()) {
            (Some(row), None) => Ok(row),
            (None, _) => Err(Error::Protocol(
                "query returned no rows, expected exactly one".into(),
            )),
            (Some(_), Some(_)) => Err(Error::Protocol(
                "query returned more than one row, expected exactly one".into(),
            )),
        }
    }

    /// Runs a query that may return zero or one row.
    pub async fn query_opt(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, Error> {
        let rows = self.query(sql, params).await?;
        let mut rows = rows.into_iter();
        match (rows.next(), rows.next()) {
            (None, _) => Ok(None),
            (Some(row), None) => Ok(Some(row)),
            (Some(_), Some(_)) => Err(Error::Protocol(
                "query returned more than one row, expected at most one".into(),
            )),
        }
    }

    /// Runs a query and returns its rows as a lazy stream.
    pub async fn query_stream(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<RowStream, Error> {
        let _guard = self.serial_guard().await;
        let (response, columns) = self.query_wire(Via::backend(), sql, params).await?;
        Ok(RowStream::new(columns, response))
    }

    /// Sets a runtime configuration parameter after validating it against
    /// `pg_settings`: unknown names and restart-only parameters are rejected
    /// with [`Error::InvalidConfig`], and the value is validated by the engine.
    pub async fn set_guc(&self, name: &str, value: &str) -> Result<(), Error> {
        let rows = self
            .query("SELECT context FROM pg_settings WHERE name = $1", &[&name])
            .await?;
        let Some(row) = rows.first() else {
            return Err(Error::InvalidConfig(format!(
                "unknown configuration parameter `{name}`"
            )));
        };
        let context: &str = row.get(0)?;
        if matches!(context, "internal" | "postmaster") {
            return Err(Error::InvalidConfig(format!(
                "`{name}` is a {context} parameter and can only change with a restart"
            )));
        }
        self.query("SELECT set_config($1, $2, false)", &[&name, &value])
            .await?;
        Ok(())
    }

    /// Reads a configuration parameter's current value, including its unit.
    pub async fn get_guc(&self, name: &str) -> Result<String, Error> {
        let rows = self
            .query(
                "SELECT setting || CASE WHEN unit IS NULL OR unit = '' THEN '' ELSE ' ' || unit END
                 FROM pg_settings WHERE name = $1",
                &[&name],
            )
            .await?;
        match rows.first() {
            Some(row) => Ok(row.get::<&str>(0)?.to_string()),
            None => Err(Error::InvalidConfig(format!(
                "unknown configuration parameter `{name}`"
            ))),
        }
    }

    /// Runs `VACUUM ANALYZE` over the whole database.
    pub async fn vacuum_analyze(&self) -> Result<(), Error> {
        self.exec("VACUUM ANALYZE").await
    }

    /// Forces a checkpoint.
    pub async fn checkpoint(&self) -> Result<(), Error> {
        self.exec("CHECKPOINT").await
    }

    /// Collects database size, table, dead-tuple, and connection figures.
    pub async fn stats(&self) -> Result<DatabaseStats, Error> {
        let rows = self
            .query(
                "SELECT pg_database_size(current_database())::bigint,
                        (SELECT count(*)::bigint FROM pg_stat_user_tables),
                        (SELECT coalesce(sum(n_dead_tup), 0)::bigint FROM pg_stat_user_tables),
                        (SELECT count(*)::bigint FROM pg_stat_activity WHERE backend_type = 'client backend')",
                &[],
            )
            .await?;
        let row = rows
            .first()
            .ok_or_else(|| Error::Protocol("stats query returned no rows".into()))?;
        Ok(DatabaseStats {
            database_size_bytes: row.get(0)?,
            user_tables: row.get(1)?,
            dead_tuples: row.get(2)?,
            client_backends: row.get(3)?,
        })
    }
}

impl PGlite {
    /// Like [`PGlite::query`], but reuses a bounded per-instance cache of
    /// named prepared statements for repeated SQL. Multi-process backends
    /// fall back to the uncached path because statements are session-scoped.
    pub async fn query_cached(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, Error> {
        if self.is_multi_process() {
            return self.query(sql, params).await;
        }
        let _guard = self.serial_guard().await;
        let cache = || {
            self.statement_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let cached = cache().take(sql);
        if let Some((name, param_types, columns)) = cached {
            match self.execute_cached(&name, &param_types, params).await {
                Ok(response) => match self.process_response(&response) {
                    Ok(()) => return decode_rows(columns, &response),
                    Err(Error::Database { sqlstate, .. }) if sqlstate == "26000" => {
                        let _ = cache().remove(sql);
                    }
                    Err(other) => return Err(other),
                },
                Err(other) => return Err(other),
            }
        }

        let name = cache().next_name();
        let mut wire = BytesMut::new();
        frontend::parse(&name, sql, std::iter::empty(), &mut wire)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::describe(b'S', &name, &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::sync(&mut wire);
        let response = self.route(Via::backend(), wire.to_vec()).await?;
        self.process_response(&response)?;
        let (param_types, columns) = Self::parse_describe(&response)?;
        if param_types.len() != params.len() {
            return Err(Error::Protocol(format!(
                "statement takes {} parameters, {} given",
                param_types.len(),
                params.len()
            )));
        }
        let columns = Arc::new(columns);
        let evicted = cache().insert(
            sql.to_string(),
            name.clone(),
            param_types.clone(),
            columns.clone(),
        );
        if let Some(old) = evicted {
            self.close_statement(&old);
        }
        let response = self.execute_cached(&name, &param_types, params).await?;
        self.process_response(&response)?;
        decode_rows(columns, &response)
    }

    async fn execute_cached(
        &self,
        name: &str,
        param_types: &[Type],
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<u8>, Error> {
        let mut wire = BytesMut::new();
        let values: Vec<(&(dyn ToSql + Sync), Type)> = params
            .iter()
            .copied()
            .zip(param_types.iter().cloned())
            .collect();
        frontend::bind(
            "",
            name,
            Some(1),
            values.iter(),
            |(value, ty), buf| match value.to_sql_checked(ty, buf) {
                Ok(postgres_types::IsNull::No) => Ok(postgres_protocol::IsNull::No),
                Ok(postgres_types::IsNull::Yes) => Ok(postgres_protocol::IsNull::Yes),
                Err(e) => Err(e),
            },
            Some(1),
            &mut wire,
        )
        .map_err(|e| match e {
            frontend::BindError::Conversion(e) => Error::Protocol(e.to_string()),
            frontend::BindError::Serialization(e) => Error::Protocol(e.to_string()),
        })?;
        frontend::execute("", 0, &mut wire).map_err(|e| Error::Protocol(e.to_string()))?;
        frontend::sync(&mut wire);
        self.route(Via::backend(), wire.to_vec()).await
    }

    fn close_statement(&self, name: &str) {
        let mut wire = BytesMut::new();
        if frontend::close(b'S', name, &mut wire).is_ok() {
            frontend::sync(&mut wire);
            self.fire_and_forget(wire.to_vec());
        }
    }
}

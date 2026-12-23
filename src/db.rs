use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{de::DeserializeOwned, Serialize};

use crate::error::{ApiError, ApiResult};

#[derive(Clone)]
pub struct Db {
    connection: Arc<Mutex<Connection>>,
}

impl Db {
    pub fn open(path: &Path) -> ApiResult<Self> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let connection = Connection::open(path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS records (
                 kind TEXT NOT NULL,
                 id TEXT NOT NULL,
                 body TEXT NOT NULL,
                 PRIMARY KEY (kind, id)
             );",
        )?;
        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    pub fn list<T: DeserializeOwned>(&self, kind: &str) -> ApiResult<Vec<T>> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| ApiError::internal("数据库锁不可用"))?;
        Self::list_connection(&connection, kind)
    }

    pub fn get<T: DeserializeOwned>(&self, kind: &str, id: &str) -> ApiResult<T> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| ApiError::internal("数据库锁不可用"))?;
        Self::get_connection(&connection, kind, id)
    }

    pub fn put<T: Serialize>(&self, kind: &str, id: &str, value: &T) -> ApiResult<()> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| ApiError::internal("数据库锁不可用"))?;
        Self::put_connection(&connection, kind, id, value)
    }

    pub fn delete(&self, kind: &str, id: &str) -> ApiResult<()> {
        let connection = self
            .connection
            .lock()
            .map_err(|_| ApiError::internal("数据库锁不可用"))?;
        Self::delete_connection(&connection, kind, id)
    }

    /// The closure holds the database lock and must never perform I/O or await.
    pub fn transaction<T>(&self, f: impl FnOnce(&Transaction<'_>) -> ApiResult<T>) -> ApiResult<T> {
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| ApiError::internal("数据库锁不可用"))?;
        let transaction = connection.transaction()?;
        let result = f(&transaction)?;
        transaction.commit()?;
        Ok(result)
    }

    pub fn list_tx<T: DeserializeOwned>(tx: &Transaction<'_>, kind: &str) -> ApiResult<Vec<T>> {
        Self::list_connection(tx, kind)
    }

    pub fn get_tx<T: DeserializeOwned>(tx: &Transaction<'_>, kind: &str, id: &str) -> ApiResult<T> {
        Self::get_connection(tx, kind, id)
    }

    pub fn put_tx<T: Serialize>(
        tx: &Transaction<'_>,
        kind: &str,
        id: &str,
        value: &T,
    ) -> ApiResult<()> {
        Self::put_connection(tx, kind, id, value)
    }

    pub fn delete_tx(tx: &Transaction<'_>, kind: &str, id: &str) -> ApiResult<()> {
        Self::delete_connection(tx, kind, id)
    }

    fn list_connection<T: DeserializeOwned>(
        connection: &Connection,
        kind: &str,
    ) -> ApiResult<Vec<T>> {
        let mut statement =
            connection.prepare("SELECT body FROM records WHERE kind = ?1 ORDER BY rowid")?;
        let bodies = statement.query_map([kind], |row| row.get::<_, String>(0))?;
        bodies
            .map(|body| {
                let body = body?;
                serde_json::from_str(&body).map_err(|e| {
                    tracing::error!("invalid persisted record: {e}");
                    ApiError::internal("存储数据无法读取")
                })
            })
            .collect()
    }

    fn get_connection<T: DeserializeOwned>(
        connection: &Connection,
        kind: &str,
        id: &str,
    ) -> ApiResult<T> {
        let body: Option<String> = connection
            .query_row(
                "SELECT body FROM records WHERE kind = ?1 AND id = ?2",
                params![kind, id],
                |row| row.get(0),
            )
            .optional()?;
        let body = body.ok_or_else(|| ApiError::not_found("记录不存在"))?;
        serde_json::from_str(&body).map_err(|e| {
            tracing::error!("invalid persisted record: {e}");
            ApiError::internal("存储数据无法读取")
        })
    }

    fn put_connection<T: Serialize>(
        connection: &Connection,
        kind: &str,
        id: &str,
        value: &T,
    ) -> ApiResult<()> {
        let body = serde_json::to_string(value)?;
        connection.execute(
            "INSERT INTO records(kind, id, body) VALUES (?1, ?2, ?3)
             ON CONFLICT(kind, id) DO UPDATE SET body = excluded.body",
            params![kind, id, body],
        )?;
        Ok(())
    }

    fn delete_connection(connection: &Connection, kind: &str, id: &str) -> ApiResult<()> {
        connection.execute(
            "DELETE FROM records WHERE kind = ?1 AND id = ?2",
            params![kind, id],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn failed_transaction_rolls_back_all_records() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let result: ApiResult<()> = db.transaction(|tx| {
            Db::put_tx(tx, "projects", "one", &json!({"id":"one"}))?;
            Err(ApiError::bad("abort"))
        });
        assert!(result.is_err());
        assert!(db.list::<Value>("projects").unwrap().is_empty());
    }
}

//! Database access: one sqlx `Any` pool, SQLite or Postgres chosen by URL.
//!
//! - `sqlite://data/app.db?mode=rwc` (default; the parent directory is
//!   created) or `sqlite::memory:` for tests.
//! - `postgres://user:pass@host/db` for production.
//!
//! Migrations live in `crates/engine/migrations/` and are embedded at compile
//! time; [`Db::connect`] applies pending ones. Keep the SQL portable (TEXT,
//! INTEGER/BIGINT, unix-ms timestamps, `$1` placeholders) so one migration set
//! serves both backends; MCP-Template's equivalent is SQLAlchemy + Alembic.

use sqlx::any::AnyPoolOptions;
use sqlx::AnyPool;
use std::time::{SystemTime, UNIX_EPOCH};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Env var that points [`Db::in_memory`] at a real Postgres server.
pub const TEST_DATABASE_URL_ENV: &str = "TEST_DATABASE_URL";

fn is_postgres(url: &str) -> bool {
    url.starts_with("postgres://") || url.starts_with("postgresql://")
}

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("unsupported database URL scheme (use sqlite:// or postgres://)")]
    UnsupportedScheme,
    #[error("cannot create the SQLite directory: {0}")]
    CreateDir(std::io::Error),
    #[error("cannot connect to the database: {0}")]
    Connect(sqlx::Error),
    #[error("migrations failed: {0}")]
    Migrate(sqlx::migrate::MigrateError),
}

/// A connected, migrated database.
#[derive(Clone, Debug)]
pub struct Db {
    pool: AnyPool,
}

impl Db {
    /// Connect to `url`, create a missing SQLite file, and run migrations.
    pub async fn connect(url: &str, max_connections: u32) -> Result<Self, DbError> {
        sqlx::any::install_default_drivers();
        // Only the SQLite in-memory URL form, not any URL containing the text.
        let memory = url
            .strip_prefix("sqlite:")
            .map(|r| r.trim_start_matches("//"))
            .is_some_and(|r| r == ":memory:" || r.starts_with(":memory:?"));
        if let Some(rest) = url.strip_prefix("sqlite://") {
            let path = rest.split('?').next().unwrap_or_default();
            if let Some(dir) = std::path::Path::new(path).parent() {
                if !dir.as_os_str().is_empty() {
                    std::fs::create_dir_all(dir).map_err(DbError::CreateDir)?;
                }
            }
        } else if !url.starts_with("sqlite:") && !is_postgres(url) {
            return Err(DbError::UnsupportedScheme);
        }
        // Fail fast at startup on a wrong URL instead of sqlx's 30s default.
        let mut opts = AnyPoolOptions::new()
            .max_connections(max_connections.max(1))
            .acquire_timeout(std::time::Duration::from_secs(5));
        if memory {
            // Every SQLite connection to `:memory:` opens a separate empty
            // database, so pin the pool to one connection that never closes.
            opts = opts
                .max_connections(1)
                .min_connections(1)
                .idle_timeout(None)
                .max_lifetime(None);
        }
        let pool = opts.connect(url).await.map_err(DbError::Connect)?;
        MIGRATOR.run(&pool).await.map_err(DbError::Migrate)?;
        Ok(Self { pool })
    }

    /// An isolated, migrated database for tests.
    ///
    /// In-memory SQLite by default. When [`TEST_DATABASE_URL_ENV`] holds a
    /// `postgres://` URL, each call instead creates a fresh schema on that
    /// server and pins the pool's `search_path` to it, so the same tests run
    /// against Postgres in parallel without seeing each other's rows (CI's
    /// `postgres` job; `make test_postgres` locally).
    pub async fn in_memory() -> Result<Self, DbError> {
        match std::env::var(TEST_DATABASE_URL_ENV) {
            Ok(url) if is_postgres(url.trim()) => Self::fresh_postgres_schema(url.trim()).await,
            _ => Self::connect("sqlite::memory:", 1).await,
        }
    }

    async fn fresh_postgres_schema(url: &str) -> Result<Self, DbError> {
        use sqlx::Connection;
        sqlx::any::install_default_drivers();
        let schema = format!("test_{}", uuid::Uuid::new_v4().simple());
        let mut conn = sqlx::AnyConnection::connect(url)
            .await
            .map_err(DbError::Connect)?;
        // Audited: `schema` is "test_" plus a UUID's hex digits, never input.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&mut conn)
            .await
            .map_err(DbError::Connect)?;
        let _ = conn.close().await;
        let sep = if url.contains('?') { '&' } else { '?' };
        Self::connect(&format!("{url}{sep}options[search_path]={schema}"), 2).await
    }

    pub fn pool(&self) -> &AnyPool {
        &self.pool
    }

    /// Round-trip check for `doctor` and health probes.
    pub async fn ping(&self) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT 1")
            .execute(&self.pool)
            .await
            .map(|_| ())
    }
}

/// Milliseconds since the Unix epoch, the timestamp format of every table.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn in_memory_db_migrates_and_pings() {
        let db = Db::in_memory().await.unwrap();
        db.ping().await.unwrap();
        let n: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM idempotency_keys")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(n.0, 0);
    }

    #[tokio::test]
    async fn sqlite_file_url_creates_parent_dir() {
        let dir = std::env::temp_dir().join(format!("engine-db-{}", uuid::Uuid::new_v4()));
        let url = format!("sqlite://{}/nested/app.db?mode=rwc", dir.display());
        let db = Db::connect(&url, 2).await.unwrap();
        db.ping().await.unwrap();
        assert!(dir.join("nested/app.db").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn unknown_scheme_is_rejected() {
        assert!(matches!(
            Db::connect("mysql://x", 1).await,
            Err(DbError::UnsupportedScheme)
        ));
    }
}

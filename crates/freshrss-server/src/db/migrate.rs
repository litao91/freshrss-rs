//! The schema migrator, and the one-time bridge from the sqlx era.
//!
//! Migrations are the same SQL files sqlx applied, embedded in order and applied in a transaction
//! each, recorded in `_freshrss_migrations`. A database written by the sqlx build carries its own
//! bookkeeping in `_sqlx_migrations`; on first open under turso those versions are adopted verbatim
//! so nothing re-runs, and the old table is left in place as an audit trail. That adoption is the
//! whole of the data migration: turso reads the SQLite file format, so the rows themselves never
//! move.

use turso::Connection;

use crate::error::{Error, Result};

pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

pub static MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "init",
        sql: include_str!("../../migrations/1_init.sql"),
    },
    Migration {
        version: 2,
        name: "folded columns",
        sql: include_str!("../../migrations/2_folded_columns.sql"),
    },
    Migration {
        version: 3,
        name: "favicon",
        sql: include_str!("../../migrations/3_favicon.sql"),
    },
];

/// A migration that failed, naming the version so the operator knows where the schema stopped.
#[derive(Debug, thiserror::Error)]
#[error("migration {version}: {source}")]
pub struct MigrationError {
    pub version: i64,
    #[source]
    pub source: turso::Error,
}

/// The highest schema version this binary carries.
pub fn bundled_schema_version() -> i64 {
    MIGRATIONS.iter().map(|m| m.version).max().unwrap_or(0)
}

/// Creates the bookkeeping table, adopts sqlx's applied versions if this file predates turso, and
/// applies whatever is pending.
pub async fn run(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS _freshrss_migrations (
             version    INTEGER PRIMARY KEY,
             name       TEXT    NOT NULL,
             applied_at INTEGER NOT NULL
         )",
    )
    .await?;

    let mut rows = conn
        .query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
            (),
        )
        .await?;
    let legacy = rows.next().await?.is_some();
    drop(rows);
    if legacy {
        let mut rows = conn
            .query("SELECT COUNT(*) FROM _freshrss_migrations", ())
            .await?;
        let adopted = rows
            .next()
            .await?
            .map(|r| r.get::<i64>(0))
            .transpose()?
            .unwrap_or(0);
        drop(rows);
        if adopted == 0 {
            conn.execute(
                "INSERT INTO _freshrss_migrations (version, name, applied_at)
                 SELECT version, description, ?1 FROM _sqlx_migrations WHERE success = 1",
                [now_secs()],
            )
            .await?;
            tracing::info!("adopted sqlx migration bookkeeping; rows stay in place");
        }
    }

    for migration in MIGRATIONS {
        let mut rows = conn
            .query(
                "SELECT 1 FROM _freshrss_migrations WHERE version = ?1",
                [migration.version],
            )
            .await?;
        let applied = rows.next().await?.is_some();
        drop(rows);
        if applied {
            continue;
        }
        let tx = crate::db::query::begin(conn).await?;
        tx.execute_batch(migration.sql)
            .await
            .map_err(|source| Error::Migrate(Box::new(MigrationError {
                version: migration.version,
                source,
            })))?;
        tx.execute(
            "INSERT INTO _freshrss_migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
            (migration.version, migration.name, now_secs()),
        )
        .await
        .map_err(|source| Error::Migrate(Box::new(MigrationError {
            version: migration.version,
            source,
        })))?;
        tx.commit().await?;
        tracing::info!(version = migration.version, "applied migration");
    }
    Ok(())
}

/// The highest schema version applied to this database.
pub async fn applied_schema_version(conn: &Connection) -> Result<i64> {
    let mut rows = conn
        .query("SELECT COALESCE(MAX(version), 0) FROM _freshrss_migrations", ())
        .await?;
    let row = rows.next().await?.ok_or(Error::RowNotFound)?;
    Ok(row.get::<i64>(0)?)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
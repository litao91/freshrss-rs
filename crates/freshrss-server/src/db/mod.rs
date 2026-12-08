//! Database access over turso, the SQLite-compatible engine.
//!
//! DAOs are `async fn(&mut Connection, …)` and otherwise read like synchronous code: [`Db::with`] is
//! the only place a connection is borrowed, so DAO unit tests need no mocking and a transaction is
//! just `conn.unchecked_transaction().await`.
//!
//! Writes that touch `entry`/`entrytmp` go through [`Db::with_writer`], which serializes them on an
//! in-process mutex. The engine tolerates concurrent writers better than SQLite did, but the mutex
//! also keeps the read-modify-write sequences in the refresh pipeline from interleaving.
//!
//! The mutex is a contention measure, not a correctness one, and nothing load-bearing may depend on
//! it: it exists per process, so two server instances sharing one database file have no mutex
//! between them at all. Anything that must not interleave — the entry-id allocator above all — is
//! atomic in its own SQL instead.

pub mod dao;
pub mod fold;
pub mod migrate;
pub mod query;

#[cfg(test)]
mod spike;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, Semaphore};
use turso::{Builder, Connection, Database};

use crate::config::DatabaseConfig;
use crate::error::{Error, Result};

/// A connection borrowed for the duration of one [`Db::with`] call.
pub type Pooled = Connection;

/// The marker this port writes into `meta` to say that text columns hold clean UTF-8 rather than
/// FreshRSS's HTML-encoded form. See [`Db::refuse_html_encoded`].
pub const TEXT_ENCODING: &str = "utf8-plain";

/// A turso-backed store. Cheap to clone (the engine handle is `Arc`-shared).
#[derive(Clone, Debug)]
pub struct Db {
    db: Database,
    /// `:memory:` databases are per-connection, so tests share one connection instead of a pool.
    mem: Option<Connection>,
    permits: Arc<Semaphore>,
    writer: Arc<Mutex<()>>,
    busy: Duration,
}

/// The per-connection setup every borrow gets.
async fn connect(db: &Database, busy: Duration) -> Result<Connection> {
    let conn = db.connect()?;
    conn.busy_timeout(busy)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA cache_size = -16000;
         PRAGMA temp_store = MEMORY;",
    )
    .await?;
    Ok(conn)
}

impl Db {
    /// Opens (creating the file and parent directory if needed) and migrates the database.
    ///
    /// A file written by the sqlx build opens as-is: turso reads the SQLite file format, and
    /// [`migrate::run`] adopts the old bookkeeping so no migration re-runs over live rows.
    pub async fn open(cfg: &DatabaseConfig) -> Result<Self> {
        if let Some(parent) = cfg.path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                std::fs::create_dir_all(parent).map_err(|source| Error::OpenDb {
                    path: cfg.path.display().to_string(),
                    source,
                })?;
            }
        }
        let busy = Duration::from_millis(u64::from(cfg.busy_timeout_ms));
        let path = cfg.path.to_str().ok_or_else(|| {
            Error::Internal(format!("database path {} is not valid UTF-8", cfg.path.display()))
        })?;
        let db = Builder::new_local(path).build().await?;
        let conn = connect(&db, busy).await?;
        let mut rows = conn.query("PRAGMA journal_mode = WAL", ()).await?;
        while rows.next().await?.is_some() {}
        let db = Self {
            db,
            mem: None,
            permits: Arc::new(Semaphore::new(cfg.pool_size.max(1) as usize)),
            writer: Arc::new(Mutex::new(())),
            busy,
        };
        db.migrate_and_check(&conn).await?;
        Ok(db)
    }

    /// A private, single-connection `:memory:` database for tests.
    pub async fn in_memory() -> Result<Self> {
        let busy = Duration::from_secs(5);
        let db = Builder::new_local(":memory:").build().await?;
        let conn = connect(&db, busy).await?;
        let db = Self {
            db,
            mem: Some(conn.clone()),
            permits: Arc::new(Semaphore::new(1)),
            writer: Arc::new(Mutex::new(())),
            busy,
        };
        db.migrate_and_check(&conn).await?;
        Ok(db)
    }

    /// Migrate eagerly so a bad schema fails at startup rather than on the first request, then
    /// refuse an encoded database and backfill the folded search columns.
    async fn migrate_and_check(&self, conn: &Connection) -> Result<()> {
        migrate::run(conn).await?;
        Self::refuse_html_encoded(conn).await?;
        let folded = fold::ensure(&conn.clone()).await?;
        if folded > 0 {
            tracing::info!(rows = folded, "backfilled folded search columns");
        }
        Ok(())
    }

    /// Runs `f` with a connection borrowed for the call.
    ///
    /// The closure takes the connection by value rather than by `&mut`. A future that *borrowed* it
    /// would carry that borrow in its type, and `FnOnce(&mut Connection) -> Fut` cannot name one
    /// `Fut` for every borrow lifetime the caller might choose. Owning it keeps the call sites plain
    /// `async move` blocks; the DAOs still take `&mut Connection`, so they accept `&conn` and
    /// `&tx` alike.
    pub async fn with<T, F, Fut>(&self, f: F) -> Result<T>
    where
        T: Send,
        F: FnOnce(Pooled) -> Fut + Send,
        Fut: Future<Output = Result<T>> + Send,
    {
        let _permit = tokio::time::timeout(Duration::from_secs(10), self.permits.acquire())
            .await
            .map_err(|_| Error::Internal("timed out waiting for a database connection".into()))?
            .map_err(|_| Error::Internal("database connection pool closed".into()))?;
        let conn = match &self.mem {
            Some(conn) => conn.clone(),
            None => connect(&self.db, self.busy).await?,
        };
        // Clones share one session, but turso's drop-rollback fires on the next access of the
        // handle the transaction borrowed — and that handle dies with the closure. Roll back here
        // while a handle of the session is still alive, or a failed closure would leave its
        // transaction open (and its writes visible) for the next borrower.
        let session = conn.clone();
        let out = f(conn).await;
        if !session.is_autocommit().unwrap_or(true) {
            let _ = session.execute_batch("ROLLBACK").await;
        }
        out
    }

    /// Like [`Db::with`], but holds the process-wide writer lock for the duration.
    ///
    /// Use for anything that inserts or updates `entry`/`entrytmp`, or that allocates entry ids.
    pub async fn with_writer<T, F, Fut>(&self, f: F) -> Result<T>
    where
        T: Send,
        F: FnOnce(Pooled) -> Fut + Send,
        Fut: Future<Output = Result<T>> + Send,
    {
        let _guard = self.writer.lock().await;
        self.with(f).await
    }

    /// The highest schema version applied to this database.
    pub async fn schema_version(&self) -> Result<i64> {
        self.with(|conn| async move { migrate::applied_schema_version(&conn).await })
            .await
    }

    /// Checkpoints the WAL before closing, the turso stand-in for `PRAGMA optimize` (which the
    /// engine does not implement): a quiet file is what a clean shutdown leaves behind.
    pub async fn optimize(&self) -> Result<()> {
        self.with(|conn| async move {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);").await;
            Ok(())
        })
        .await
    }

    /// Refuses to serve a database written by a FreshRSS-compatible (HTML-encoded) schema.
    ///
    /// FreshRSS stores title, author and body HTML-encoded at rest; this port stores clean UTF-8
    /// and says so in `meta`. There is no conversion to attempt — reading an encoded database as
    /// plain text would serve every article double-escaped — so it is a startup failure rather
    /// than a warning.
    async fn refuse_html_encoded(conn: &Connection) -> Result<()> {
        query::query(
            "INSERT INTO meta (key, value) VALUES ('text_encoding', ?1)
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(TEXT_ENCODING)
        .execute(conn)
        .await?;
        let found: String = query::query_scalar("SELECT value FROM meta WHERE key = 'text_encoding'")
            .fetch_one(conn)
            .await?;
        if found != TEXT_ENCODING {
            return Err(Error::WrongTextEncoding {
                found,
                expected: TEXT_ENCODING.to_owned(),
            });
        }
        Ok(())
    }
}

/// Shared scaffolding for the crate's database tests.
///
/// Every one of them starts from a migrated `:memory:` database and most of them poke at state no
/// DAO writes; keeping that in one place is what stops each test module growing its own slightly
/// different copy.
#[cfg(test)]
pub(crate) mod support {
    use super::*;
    use crate::db::query::Decode;

    /// A migrated in-memory database.
    pub(crate) async fn db() -> Db {
        Db::in_memory().await.expect("in-memory db")
    }

    /// Runs one statement that returns a single column, and unwraps it.
    pub(crate) async fn scalar<T: Decode + Send + 'static>(db: &Db, sql_text: &'static str) -> T {
        db.with(move |conn| async move {
            query::query_scalar::<T>(sql_text).fetch_one(&conn).await
        })
        .await
        .expect("query")
    }

    /// Runs a batch of statements, and panics if any of them fails.
    pub(crate) async fn exec(db: &Db, sql_text: &'static str) {
        db.with(move |conn| async move { conn.execute_batch(sql_text).await.map_err(Error::from) })
            .await
            .expect("batch");
    }

    /// A file-backed database in a fresh temporary directory, with the config that opened it.
    pub(crate) async fn file_db(dir: &std::path::Path) -> (DatabaseConfig, Db) {
        let cfg = DatabaseConfig {
            path: dir.join("nested/dir/test.sqlite"),
            pool_size: 2,
            busy_timeout_ms: 5_000,
        };
        let db = Db::open(&cfg).await.expect("open creates parent directories");
        (cfg, db)
    }
}

#[cfg(test)]
mod tests {
    use super::support::{db, exec, file_db, scalar};
    use super::*;

    #[tokio::test]
    async fn in_memory_opens_and_migrates() {
        let db = db().await;
        let version: i64 = scalar(
            &db,
            "SELECT MAX(version) FROM _freshrss_migrations",
        )
        .await;
        assert_eq!(version, migrate::bundled_schema_version());
        assert!(version >= 2, "the folded columns migration must be applied");
    }

    #[tokio::test]
    async fn in_memory_shares_one_database_across_borrows() {
        let db = db().await;
        exec(
            &db,
            "INSERT INTO user (id, username, password_hash, created_at) VALUES (1, 'alice', 'x', 0)",
        )
        .await;

        // A second borrow must see the row; with per-connect `:memory:` it would not.
        let count: i64 = scalar(&db, "SELECT COUNT(*) FROM user").await;
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn pragmas_are_applied_per_connection() {
        let db = db().await;
        let (fk, busy): (i64, i64) = db
            .with(|conn| async move {
                let fk: i64 = query::query_scalar("PRAGMA foreign_keys")
                    .fetch_one(&conn)
                    .await?;
                let busy: i64 = query::query_scalar("PRAGMA busy_timeout")
                    .fetch_one(&conn)
                    .await?;
                Ok((fk, busy))
            })
            .await
            .expect("pragma");
        assert_eq!(fk, 1, "foreign_keys must be ON for the ON DELETE CASCADE schema");
        assert_eq!(busy, 5_000);
    }

    #[tokio::test]
    async fn file_database_uses_wal() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (cfg, db) = file_db(dir.path()).await;
        assert!(cfg.path.exists(), "database file must exist");
        let mode: String = db
            .with(|conn| async move {
                query::query_scalar("PRAGMA journal_mode").fetch_one(&conn).await
            })
            .await
            .expect("journal_mode");
        assert_eq!(mode, "wal");
    }

    #[tokio::test]
    async fn opening_the_same_file_twice_is_a_noop() {
        // The migrate subcommand and the server both open the database; the second open must not
        // try to re-apply anything.
        let dir = tempfile::tempdir().expect("tempdir");
        let (cfg, db) = file_db(dir.path()).await;
        drop(db);
        let again = Db::open(&cfg).await.expect("reopen");
        assert_eq!(
            again.schema_version().await.expect("version"),
            migrate::bundled_schema_version(),
            "a reopened database is already at the version this binary carries"
        );
    }

    #[tokio::test]
    async fn creates_every_table_and_index() {
        let db = db().await;
        let tables: Vec<String> = db
            .with(|conn| async move {
                let rows = query::query(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
                )
                .fetch_all(&conn)
                .await?;
                rows.iter().map(|r| r.try_get_idx::<String>(0)).collect()
            })
            .await
            .expect("tables");
        for expected in [
            "_freshrss_migrations",
            "category",
            "entry",
            "entrytag",
            "entrytmp",
            "favicon",
            "feed",
            "meta",
            "session",
            "tag",
            "user",
            "user_query",
        ] {
            assert!(
                tables.iter().any(|t| t == expected),
                "missing table {expected}; have {tables:?}"
            );
        }
    }

    #[tokio::test]
    async fn records_the_text_encoding_marker() {
        let db = db().await;
        let value: String = scalar(&db, "SELECT value FROM meta WHERE key='text_encoding'").await;
        assert_eq!(value, TEXT_ENCODING);
    }

    #[tokio::test]
    async fn refuses_a_database_marked_as_html_encoded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (cfg, db) = file_db(dir.path()).await;
        exec(&db, "UPDATE meta SET value='html-entities' WHERE key='text_encoding'").await;
        drop(db);

        let err = Db::open(&cfg).await.expect_err("an encoded database must be refused");
        assert!(
            matches!(&err, Error::WrongTextEncoding { found, .. } if found == "html-entities"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn foreign_keys_cascade_from_user() {
        let db = db().await;
        exec(
            &db,
            "INSERT INTO user (id, username, password_hash, created_at) VALUES (1, 'alice', 'x', 0);
             INSERT INTO category (id, id_user, name) VALUES (1, 1, 'News');
             INSERT INTO feed (id, id_user, url, name, category) VALUES (1, 1, 'https://e.com/f', 'E', 1);
             INSERT INTO entry (id, id_user, guid, title, link, id_feed) VALUES (1, 1, 'g', 'T', 'https://e.com/a', 1);
             DELETE FROM user WHERE id = 1;",
        )
        .await;
        let left: i64 = scalar(
            &db,
            "SELECT (SELECT COUNT(*) FROM category) + (SELECT COUNT(*) FROM feed) + (SELECT COUNT(*) FROM entry)",
        )
        .await;
        assert_eq!(left, 0, "deleting a user must cascade to categories, feeds and entries");
    }

    #[tokio::test]
    async fn deleting_a_feed_orphans_its_category_reference_not_the_reverse() {
        let db = db().await;
        exec(
            &db,
            "INSERT INTO user (id, username, password_hash, created_at) VALUES (1, 'a', 'x', 0);
             INSERT INTO category (id, id_user, name) VALUES (1, 1, 'Uncategorized');
             INSERT INTO feed (id, id_user, url, name, category) VALUES (1, 1, 'u', 'n', 1);
             DELETE FROM category WHERE id = 1;",
        )
        .await;
        let cat: Option<i64> =
            scalar(&db, "SELECT category FROM feed WHERE id = 1").await;
        assert_eq!(cat, None, "ON DELETE SET NULL, matching FreshRSS");
    }

    #[tokio::test]
    async fn entry_guid_is_unique_per_feed_but_reusable_across_feeds() {
        let db = db().await;
        exec(
            &db,
            "INSERT INTO user (id, username, password_hash, created_at) VALUES (1, 'a', 'x', 0);
             INSERT INTO feed (id, id_user, url, name) VALUES (1, 1, '1', '1'), (2, 1, '2', '2');
             INSERT INTO entry (id, id_user, guid, title, link, id_feed) VALUES (10, 1, 'same', 't', 'l', 1);
             INSERT INTO entry (id, id_user, guid, title, link, id_feed) VALUES (11, 1, 'same', 't', 'l', 2);",
        )
        .await;
        let dup = db
            .with(|conn| async move {
                query::query(
                    "INSERT INTO entry (id, id_user, guid, title, link, id_feed) VALUES (12, 1, 'same', 't', 'l', 1)",
                )
                .execute(&conn)
                .await
            })
            .await;
        assert!(dup.is_err(), "duplicate (id_feed, guid) must be rejected");
    }

    #[tokio::test]
    async fn category_names_are_unique_per_user_not_globally() {
        let db = db().await;
        exec(
            &db,
            "INSERT INTO user (id, username, password_hash, created_at) VALUES (1, '1', 'x', 0), (2, '2', 'x', 0);
             INSERT INTO category (id_user, name) VALUES (1, 'Uncategorized'), (2, 'Uncategorized');",
        )
        .await;
        let n: i64 = scalar(&db, "SELECT COUNT(*) FROM category WHERE name='Uncategorized'").await;
        assert_eq!(n, 2);
        let dup = db
            .with(|conn| async move {
                query::query("INSERT INTO category (id_user, name) VALUES (1, 'Uncategorized')")
                    .execute(&conn)
                    .await
            })
            .await;
        assert!(dup.is_err(), "same user, same name must be rejected");
    }

    #[tokio::test]
    async fn with_borrows_a_connection() {
        let db = db().await;
        let n: i64 = scalar(&db, "SELECT COUNT(*) FROM feed").await;
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn with_writer_serializes_mutations() {
        let db = db().await;
        exec(
            &db,
            "INSERT INTO user (id, username, password_hash, created_at) VALUES (1, 'alice', 'x', 0)",
        )
        .await;

        // Twenty concurrent writers must all succeed and none may see a torn state.
        let mut handles = Vec::new();
        for i in 0..20 {
            let db = db.clone();
            handles.push(tokio::spawn(async move {
                db.with_writer(move |conn| async move {
                    query::query("INSERT INTO category (id_user, name) VALUES (1, ?1)")
                        .bind(format!("cat{i}"))
                        .execute(&conn)
                        .await
                })
                .await
            }));
        }
        for h in handles {
            h.await.expect("join").expect("insert");
        }
        let n: i64 = scalar(&db, "SELECT COUNT(*) FROM category").await;
        assert_eq!(n, 20, "no write may be lost");
    }

    #[tokio::test]
    async fn transaction_rolls_back_on_error() {
        let db = db().await;
        exec(
            &db,
            "INSERT INTO user (id, username, password_hash, created_at) VALUES (1, 'alice', 'x', 0)",
        )
        .await;

        let out: Result<()> = db
            .with(|conn| async move {
                let tx = crate::db::query::begin(&conn).await?;
                query::query("INSERT INTO category (id_user, name) VALUES (1, 'kept')")
                    .execute(&tx)
                    .await?;
                Err(Error::Internal("boom".into()))
            })
            .await;
        assert!(out.is_err());
        let n: i64 = scalar(&db, "SELECT COUNT(*) FROM category").await;
        assert_eq!(n, 0, "a failed transaction must not commit");
    }

    #[tokio::test]
    async fn every_borrow_sees_the_same_schema() {
        let db = db().await;
        exec(&db, "INSERT INTO meta (key, value) VALUES ('probe', '1')").await;
        for _ in 0..4 {
            let v: String = scalar(&db, "SELECT value FROM meta WHERE key='probe'").await;
            assert_eq!(v, "1");
        }
    }
}
//! S0 spike: pins the turso behaviours the port depends on, before any DAO moves.
//!
//! These are assumptions about a pre-1.0 engine, so they are tests rather than comments: anonymous
//! `?` numbering, by-name recovery through `column_names`, transaction ergonomics, and — the one
//! that decides whether "open in place" is safe at all — reading a sqlx-era database file.

use turso::{Builder, Connection, Value};

async fn mem() -> Connection {
    let db = Builder::new_local(":memory:").build().await.expect("memory db");
    db.connect().expect("connect")
}

#[tokio::test]
async fn anonymous_placeholders_number_in_bind_order() {
    let conn = mem().await;
    conn.execute_batch("CREATE TABLE t (a TEXT, b TEXT, c TEXT)")
        .await
        .expect("create");
    conn.execute(
        "INSERT INTO t (a, b, c) VALUES (?, ?, ?)",
        ["one", "two", "three"],
    )
    .await
    .expect("insert");
    let mut rows = conn
        .query("SELECT a, b, c FROM t WHERE a = ? AND c = ?", ["one", "three"])
        .await
        .expect("query");
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get_value(1).expect("b").as_text().unwrap(), "two");
}

#[tokio::test]
async fn numbered_placeholders_and_column_names() {
    let conn = mem().await;
    conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)")
        .await
        .expect("create");
    conn.execute("INSERT INTO t (id, name) VALUES (?1, ?2)", (7i64, "seven"))
        .await
        .expect("insert");
    let mut rows = conn
        .query("SELECT name, id FROM t WHERE id = ?1", [7i64])
        .await
        .expect("query");
    let names = rows.column_names();
    assert_eq!(names, vec!["name".to_string(), "id".to_string()]);
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get::<String>(0).expect("name"), "seven");
    assert_eq!(row.get::<i64>(1).expect("id"), 7);
}

#[tokio::test]
async fn transactions_deref_and_roll_back_on_drop() {
    let mut conn = mem().await;
    conn.execute_batch("CREATE TABLE t (v INTEGER)")
        .await
        .expect("create");
    {
        let tx = conn.transaction().await.expect("begin");
        tx.execute("INSERT INTO t (v) VALUES (?1)", [1i64])
            .await
            .expect("insert in tx");
        // dropped without commit
    }
    let mut rows = conn.query("SELECT COUNT(*) FROM t", ()).await.expect("count");
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get::<i64>(0).expect("count"), 0, "drop rolled back");

    let tx = conn.transaction().await.expect("begin");
    tx.execute("INSERT INTO t (v) VALUES (?1)", [2i64])
        .await
        .expect("insert in tx");
    tx.commit().await.expect("commit");
    let mut rows = conn.query("SELECT COUNT(*) FROM t", ()).await.expect("count");
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get::<i64>(0).expect("count"), 1);
}

#[tokio::test]
async fn returning_and_upsert_and_json_and_window() {
    let conn = mem().await;
    conn.execute_batch(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT, attrs TEXT);
         INSERT INTO t (id, v, attrs) VALUES (1, 'a', '{\"k\": 5}'), (2, 'b', '{\"k\": 6}');",
    )
    .await
    .expect("seed");
    let mut rows = conn
        .query(
            "INSERT INTO t (id, v) VALUES (?1, ?2)
             ON CONFLICT (id) DO UPDATE SET v = excluded.v
             RETURNING v",
            (1i64, "updated"),
        )
        .await
        .expect("upsert returning");
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get::<String>(0).expect("v"), "updated");

    let mut rows = conn
        .query("SELECT json_extract(attrs, '$.k') FROM t WHERE id = ?1", [2i64])
        .await
        .expect("json");
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get::<i64>(0).expect("k"), 6);

    let mut rows = conn
        .query("SELECT ROW_NUMBER() OVER (ORDER BY id) FROM t", ())
        .await
        .expect("window");
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get::<i64>(0).expect("rn"), 1);

    let mut rows = conn
        .query("SELECT id FROM t WHERE v COLLATE NOCASE = ?1", ["UPDATED"])
        .await
        .expect("nocase");
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get::<i64>(0).expect("id"), 1);
}

#[tokio::test]
async fn null_and_bool_decode() {
    let conn = mem().await;
    conn.execute_batch("CREATE TABLE t (a TEXT, b INTEGER)")
        .await
        .expect("create");
    conn.execute("INSERT INTO t (a, b) VALUES (?1, ?2)", (Option::<String>::None, 1i64))
        .await
        .expect("insert");
    let mut rows = conn.query("SELECT a, b FROM t", ()).await.expect("query");
    let row = rows.next().await.expect("row").expect("some");
    assert!(matches!(row.get_value(0).expect("a"), Value::Null));
    assert_eq!(row.get::<i64>(1).expect("b"), 1);
}

/// The decision test for "open in place": a database written by sqlx/SQLite, WAL sidecars and all,
/// must open and read correctly under turso. Skipped when the dev database is absent (CI).
#[tokio::test]
async fn a_sqlx_era_database_opens_in_place() {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/freshrss.sqlite");
    if !source.exists() {
        eprintln!("skipping: no dev database at {}", source.display());
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let copy = dir.path().join("freshrss.sqlite");
    std::fs::copy(&source, &copy).expect("copy db");
    for ext in ["-wal", "-shm"] {
        let side = source.with_file_name(format!("freshrss.sqlite{ext}"));
        if side.exists() {
            std::fs::copy(&side, copy.with_file_name(format!("freshrss.sqlite{ext}")))
                .expect("copy sidecar");
        }
    }
    let db = Builder::new_local(copy.to_str().expect("utf8 path"))
        .build()
        .await
        .expect("open sqlx-era file");
    let conn = db.connect().expect("connect");
    let mut rows = conn
        .query("SELECT COUNT(*) FROM entry", ())
        .await
        .expect("count entries");
    let row = rows.next().await.expect("row").expect("some");
    assert!(row.get::<i64>(0).expect("count") > 0, "entries readable");
    drop(rows);
    let mut rows = conn
        .query("SELECT MAX(version) FROM _sqlx_migrations", ())
        .await
        .expect("sqlx bookkeeping readable");
    let row = rows.next().await.expect("row").expect("some");
    assert_eq!(row.get::<i64>(0).expect("version"), 3);
    drop(rows);
    // And writable: the port will run its own migrations into this same file.
    conn.execute_batch("CREATE TABLE _spike_probe (v INTEGER)")
        .await
        .expect("write into sqlx-era file");
}

#[tokio::test]
async fn probe_drop_rollback() {
    let conn = mem().await;
    conn.execute_batch("CREATE TABLE t (v INTEGER)").await.unwrap();
    {
        let tx = crate::db::query::begin(&conn).await.unwrap();
        tx.execute("INSERT INTO t (v) VALUES (1)", ()).await.unwrap();
    }
    let mut rows = conn.query("SELECT COUNT(*) FROM t", ()).await.unwrap();
    let r = rows.next().await.unwrap().unwrap();
    assert_eq!(r.get_value(0).unwrap(), Value::Integer(0), "drop rolled back");
    drop(rows);
    assert!(conn.is_autocommit().unwrap());
}

#[tokio::test]
async fn probe_drop_rollback_via_db_with() {
    use crate::db::support::{db, scalar};
    let store = db().await;
    crate::db::support::exec(
        &store,
        "INSERT INTO user (id, username, password_hash, created_at) VALUES (1, 'alice', 'x', 0)",
    )
    .await;
    let out: crate::error::Result<()> = store
        .with(|conn| async move {
            let tx = crate::db::query::begin(&conn).await?;
            crate::db::query::query("INSERT INTO category (id_user, name) VALUES (1, 'kept')")
                .execute(&tx)
                .await?;
            Err(crate::error::Error::Internal("boom".into()))
        })
        .await;
    assert!(out.is_err());
    let n: i64 = scalar(&store, "SELECT COUNT(*) FROM category").await;
    assert_eq!(n, 0, "Db::with rolls back a transaction the closure left open");
}

#[tokio::test]
async fn probe_clone_session_visibility() {
    let conn = mem().await;
    conn.execute_batch("CREATE TABLE t (v INTEGER)").await.unwrap();
    let tx = crate::db::query::begin(&conn).await.unwrap();
    tx.execute("INSERT INTO t (v) VALUES (1)", ()).await.unwrap();
    let clone = conn.clone();
    let mut rows = clone.query("SELECT COUNT(*) FROM t", ()).await.unwrap();
    let r = rows.next().await.unwrap().unwrap();
    assert_eq!(r.get_value(0).unwrap(), Value::Integer(1), "clones share one session");
    drop(rows);
    assert!(!clone.is_autocommit().unwrap());
    assert!(!conn.is_autocommit().unwrap());
    tx.commit().await.unwrap();
}

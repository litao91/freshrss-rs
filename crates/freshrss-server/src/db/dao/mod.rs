//! Data access.
//!
//! Every function here is `async` and takes `&mut Connection`. The only place a connection is
//! acquired from the pool is [`crate::db::Db::with`], so these otherwise read like ordinary
//! functions: unit-testable against an in-memory database, and free to compose into a transaction
//! because `conn.unchecked_transaction().await` yields something that derefs to the same `&mut Connection`.
//!
//! Rows are read by column name, never by position. The wide `SELECT` lists these modules assemble
//! have been reordered before and will be again; a positional read turns that into a silently
//! wrong value rather than a decode error naming the column.
//!
//! Every query that reads owned rows is scoped by `id_user`. Sharing one database between users is
//! a divergence from FreshRSS (which gives each user their own file), so isolation is an invariant
//! this module has to enforce rather than one the filesystem gives us for free.
//!
//! Statements whose shape depends on a runtime value — an `IN` list, the entry listing — are
//! assembled with [`crate::db::query::QueryBuilder`] rather than by formatting a string, so a value can only
//! ever reach the database as a bound parameter. [`push_in_list`] carries the one rule that has to
//! hold across such a statement on SQLite.

pub mod category;
pub mod entry;
pub mod entry_query;
pub mod entry_retention;
pub mod favicon;
pub mod feed;
pub mod meta;
pub mod session;
pub mod tag;
pub mod user;
pub mod user_query;

use crate::db::query::Row;
use crate::error::Result;

use crate::domain::attributes::Attributes;

// The bind-limit helpers live with the query surface they constrain; re-exported here because every
// DAO module reaches for them through `super`.
pub(super) use crate::db::query::{chunks, push_in_list, MAX_BIND_PARAMS};

/// Reads an `attributes` column, tolerating NULL.
///
/// # Errors
///
/// Propagates a missing or wrongly-typed column rather than panicking on it. Every caller selects
/// the column, so this is a programming error when it happens — but one that has to arrive as a 500
/// in the JSON envelope, not as a panic that takes the connection task down with it.
pub fn row_attributes(row: &Row, column: &str) -> Result<Attributes> {
    Ok(Attributes::from_db(
        row.try_get::<Option<String>>(column)?.as_deref(),
    ))
}

#[cfg(test)]
mod tests {
    use crate::db::query::QueryBuilder;
    use super::*;
    use turso::Builder;

    /// A bare one-connection `:memory:` database. Deliberately not [`crate::db::Db`]: these tests
    /// are about the helpers, and a migrated schema would only get in the way.
    async fn db() -> turso::Connection {
        Builder::new_local(":memory:")
            .build()
            .await
            .expect("in-memory db")
            .connect()
            .expect("connect")
    }

    #[test]
    fn chunks_respects_the_bind_limit() {
        let items: Vec<i64> = (0..(MAX_BIND_PARAMS * 2 + 5) as i64).collect();
        let parts: Vec<usize> = chunks(&items, 1).map(<[i64]>::len).collect();
        // Derived rather than written out: a literal here rots the moment the bound moves, which is
        // exactly how it came to disagree with the slice it was checking.
        let per_chunk = MAX_BIND_PARAMS - 1;
        let mut expected = vec![per_chunk; items.len() / per_chunk];
        if items.len() % per_chunk > 0 {
            expected.push(items.len() % per_chunk);
        }
        assert_eq!(parts, expected);
        // The chunk plus the parameters beside it stay under the limit.
        assert!(parts.iter().all(|n| *n < MAX_BIND_PARAMS));
        assert_eq!(parts.iter().sum::<usize>(), items.len());
    }

    #[test]
    fn chunks_of_an_empty_slice_yields_nothing() {
        assert_eq!(chunks::<i64>(&[], 0).count(), 0);
    }

    #[tokio::test]
    async fn an_empty_list_is_false_for_every_row_rather_than_a_syntax_error() {
        let conn = db().await;
        conn.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1),(2);")
            .await
            .expect("seed");
        let mut builder = QueryBuilder::new("SELECT COUNT(*) FROM t WHERE id ");
        push_in_list(&mut builder, Vec::<i64>::new());
        let count: i64 = builder
            .build_query_scalar()
            .fetch_one(&conn)
            .await
            .expect("query");
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn a_list_binds_the_values_that_follow_it() {
        // The reason a statement is all-anonymous or all-numbered and never mixed: a bare `?` after a
        // `?1` is bound from the start of the value list again, and the row would quietly not match.
        let conn = db().await;
        conn.execute_batch(
            "CREATE TABLE t (a INTEGER, b INTEGER); INSERT INTO t VALUES (10,20),(11,21);",
        )
        .await
        .expect("seed");
        let mut builder = QueryBuilder::new("SELECT COUNT(*) FROM t WHERE a = ");
        builder.push_bind(10i64).push(" AND b ");
        push_in_list(&mut builder, [99i64, 20]);
        let count: i64 = builder
            .build_query_scalar()
            .fetch_one(&conn)
            .await
            .expect("query");
        assert_eq!(count, 1, "the 99 matches nothing and the 20 does");
    }
}

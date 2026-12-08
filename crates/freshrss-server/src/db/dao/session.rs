//! `session` table access.
//!
//! The cookie carries only an opaque random id; the session itself lives here so it can be listed,
//! revoked individually, and swept when it expires. A signed-JWT cookie would be stateless but
//! then "sign out everywhere" and the account menu's session list are both impossible.

use crate::db::query::query;
use crate::db::query::QueryBuilder;
use turso::Connection;

use crate::domain::ids::now_unix;
use crate::error::Result;

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub id: String,
    pub id_user: i64,
    pub created_at: i64,
    pub expires_at: i64,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

impl crate::db::query::FromRow for Session {
    fn from_row(row: &crate::db::query::Row) -> Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            id_user: row.try_get("id_user")?,
            created_at: row.try_get("created_at")?,
            expires_at: row.try_get("expires_at")?,
            ip: row.try_get("ip")?,
            user_agent: row.try_get("user_agent")?,
        })
    }
}

impl Session {
    pub fn is_expired(&self) -> bool {
        self.expires_at <= now_unix()
    }
}

/// Creates a session with a random id and returns it.
pub async fn create(
    conn: &Connection,
    id_user: i64,
    ttl_secs: i64,
    ip: Option<&str>,
    user_agent: Option<&str>,
) -> Result<Session> {
    let now = now_unix();
    let session = Session {
        // v4 is 122 bits of entropy, which is plenty for a bearer token that is only ever
        // compared by equality against this table.
        id: uuid::Uuid::new_v4().simple().to_string(),
        id_user,
        created_at: now,
        expires_at: now + ttl_secs.max(1),
        ip: ip.map(str::to_string),
        user_agent: user_agent.map(str::to_string),
    };
    query(
        "INSERT INTO session (id, id_user, created_at, expires_at, ip, user_agent)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )
    .bind(&session.id)
    .bind(session.id_user)
    .bind(session.created_at)
    .bind(session.expires_at)
    .bind(&session.ip)
    .bind(&session.user_agent)
    .execute(conn)
    .await?;
    Ok(session)
}

const COLUMNS: &str = "id, id_user, created_at, expires_at, ip, user_agent";

/// The same list qualified with the `s.` alias, for the join in [`find_valid`].
const COLUMNS_ALIASED: &str = "s.id, s.id_user, s.created_at, s.expires_at, s.ip, s.user_agent";

/// Looks a session up, returning `None` when it does not exist, has expired, or belongs to a
/// disabled account.
///
/// Expiry is enforced here rather than only by the cookie's `Max-Age`, because a cookie can be
/// replayed after the account was disabled and because the sweep is opportunistic.
pub async fn find_valid(conn: &Connection, id: &str) -> Result<Option<Session>> {
    let now = now_unix();
    let mut builder = QueryBuilder::new("SELECT ");
    builder.push(COLUMNS_ALIASED).push(
        " FROM session s
         INNER JOIN user u ON u.id = s.id_user
         WHERE s.id = ",
    );
    builder
        .push_bind(id)
        .push(" AND s.expires_at > ")
        .push_bind(now)
        .push(" AND u.enabled = 1");
    builder
        .build_query_as::<Session>()
        .fetch_optional(conn)
        .await
}

pub async fn find(conn: &Connection, id: &str) -> Result<Option<Session>> {
    let mut builder = QueryBuilder::new("SELECT ");
    builder
        .push(COLUMNS)
        .push(" FROM session WHERE id = ")
        .push_bind(id);
    builder
        .build_query_as::<Session>()
        .fetch_optional(conn)
        .await
}

pub async fn list_for_user(conn: &Connection, id_user: i64) -> Result<Vec<Session>> {
    let mut builder = QueryBuilder::new("SELECT ");
    builder
        .push(COLUMNS)
        .push(" FROM session WHERE id_user = ")
        .push_bind(id_user)
        .push(" ORDER BY created_at DESC");
    builder
        .build_query_as::<Session>()
        .fetch_all(conn)
        .await
}

pub async fn revoke(conn: &Connection, id: &str) -> Result<bool> {
    Ok(query("DELETE FROM session WHERE id = ?1")
        .bind(id)
        .execute(conn)
        .await?
        
        > 0)
}

pub async fn revoke_for_user(conn: &Connection, id_user: i64) -> Result<usize> {
    Ok(query("DELETE FROM session WHERE id_user = ?1")
        .bind(id_user)
        .execute(conn)
        .await?
         as usize)
}

/// Signs out every session except `keep`, for "sign out other devices" after a password change.
pub async fn revoke_others(conn: &Connection, id_user: i64, keep: &str) -> Result<usize> {
    Ok(
        query("DELETE FROM session WHERE id_user = ?1 AND id <> ?2")
            .bind(id_user)
            .bind(keep)
            .execute(conn)
            .await?
             as usize,
    )
}

/// Deletes expired sessions. Runs opportunistically from the scheduler rather than on a timer of
/// its own; a stale row is inert, so an occasional skip costs nothing.
pub async fn sweep_expired(conn: &Connection) -> Result<usize> {
    Ok(query("DELETE FROM session WHERE expires_at <= ?1")
        .bind(now_unix())
        .execute(conn)
        .await?
         as usize)
}

//! `user` table access.

use crate::db::query::{QueryBuilder, Row, query, query_scalar};
use turso::Connection;

use crate::db::dao::row_attributes;
use crate::domain::attributes::Attributes;
use crate::domain::ids::now_unix;
use crate::domain::user::{User, UserConfig};
use crate::error::Result;

/// Column list used by every `SELECT` in this module, so the shape of a row lives in one place.
pub const COLUMNS: &str = "id, username, email, password_hash, is_admin, enabled, \
                           created_at, last_seen_at, config, attributes";

fn from_row(row: &Row) -> Result<User> {
    let config_raw: Option<String> = row.try_get("config")?;
    let is_admin: i64 = row.try_get("is_admin")?;
    let enabled: i64 = row.try_get("enabled")?;
    // A corrupt config must not lock a user out of their own account; fall back to defaults and
    // let the next write repair it.
    let config = config_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str::<UserConfig>(raw).ok())
        .unwrap_or_default();

    Ok(User {
        id: row.try_get("id")?,
        username: row.try_get("username")?,
        email: row.try_get("email")?,
        password_hash: row.try_get("password_hash")?,
        is_admin: is_admin != 0,
        enabled: enabled != 0,
        created_at: row.try_get("created_at")?,
        last_seen_at: row.try_get("last_seen_at")?,
        config,
        attributes: row_attributes(row, "attributes")?,
    })
}

/// Everything needed to create an account. The hash is computed by
/// [`crate::service::auth`], never here.
pub struct NewUser<'a> {
    pub username: &'a str,
    pub email: Option<&'a str>,
    pub password_hash: &'a str,
    pub is_admin: bool,
}

/// Inserts a user and seeds their `Uncategorized` folder.
///
/// FreshRSS inserts one global `category(id=1,'Uncategorized')` at install; with a shared database
/// the folder has to be per-user, and creating it here means no other code path can forget.
pub async fn insert(conn: &Connection, new: &NewUser<'_>) -> Result<i64> {
    let tx = crate::db::query::begin(conn).await?;
    let config_json = serde_json::to_string(&UserConfig::default())?;

    query(
        "INSERT INTO user (username, email, password_hash, is_admin, enabled, created_at, config)
         VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)",
    )
    .bind(new.username)
    .bind(new.email)
    .bind(new.password_hash)
    .bind(i64::from(new.is_admin))
    .bind(now_unix())
    .bind(config_json)
    .execute(&tx)
    .await?;
    let id = tx.last_insert_rowid();

    query("INSERT INTO category (id_user, name, position) VALUES (?1, ?2, 0)")
        .bind(id)
        .bind(crate::domain::category::DEFAULT_CATEGORY_NAME)
        .execute(&tx)
        .await?;

    tx.commit().await?;
    Ok(id)
}

pub async fn find_by_id(conn: &Connection, id: i64) -> Result<Option<User>> {
    let mut builder = QueryBuilder::new("SELECT ");
    builder
        .push(COLUMNS)
        .push(" FROM user WHERE id = ")
        .push_bind(id);
    builder
        .build()
        .try_map(from_row)
        .fetch_optional(conn)
        .await
}

/// Looks a user up by username. The column is `COLLATE NOCASE`, so this matches regardless of the
/// case the visitor typed at the login form.
pub async fn find_by_username(conn: &Connection, username: &str) -> Result<Option<User>> {
    let mut builder = QueryBuilder::new("SELECT ");
    builder
        .push(COLUMNS)
        .push(" FROM user WHERE username = ")
        .push_bind(username);
    builder
        .build()
        .try_map(from_row)
        .fetch_optional(conn)
        .await
}

pub async fn find_by_email(conn: &Connection, email: &str) -> Result<Option<User>> {
    let mut builder = QueryBuilder::new("SELECT ");
    builder
        .push(COLUMNS)
        .push(" FROM user WHERE email = ")
        .push_bind(email);
    builder
        .build()
        .try_map(from_row)
        .fetch_optional(conn)
        .await
}

pub async fn list(conn: &Connection) -> Result<Vec<User>> {
    let mut builder = QueryBuilder::new("SELECT ");
    builder.push(COLUMNS).push(" FROM user ORDER BY username");
    builder
        .build()
        .try_map(from_row)
        .fetch_all(conn)
        .await
}

pub async fn count(conn: &Connection) -> Result<i64> {
    query_scalar("SELECT COUNT(*) FROM user")
        .fetch_one(conn)
        .await
}

/// The Fever reverse lookup: the API key is `md5(username:password)`, so the key names the user
/// and there is nothing to brute-force beyond the digest itself. Queried through the config JSON
/// rather than a column of its own because the key is a derived credential, not user data.
pub async fn find_by_fever_key(conn: &Connection, key: &str) -> Result<Option<User>> {
    let mut builder = QueryBuilder::new("SELECT ");
    builder
        .push(COLUMNS)
        .push(" FROM user WHERE json_extract(config, '$.fever_key') = ")
        .push_bind(key);
    builder
        .build()
        .try_map(from_row)
        .fetch_optional(conn)
        .await
}

pub async fn update_password(
    conn: &Connection,
    id: i64,
    password_hash: &str,
) -> Result<bool> {
    Ok(
        query("UPDATE user SET password_hash = ?2 WHERE id = ?1")
            .bind(id)
            .bind(password_hash)
            .execute(conn)
            .await?
            
            > 0,
    )
}

pub async fn update_email(
    conn: &Connection,
    id: i64,
    email: Option<&str>,
) -> Result<bool> {
    Ok(query("UPDATE user SET email = ?2 WHERE id = ?1")
        .bind(id)
        .bind(email)
        .execute(conn)
        .await?
        
        > 0)
}

pub async fn update_config(
    conn: &Connection,
    id: i64,
    config: &UserConfig,
) -> Result<bool> {
    let json = serde_json::to_string(config)?;
    Ok(query("UPDATE user SET config = ?2 WHERE id = ?1")
        .bind(id)
        .bind(json)
        .execute(conn)
        .await?
        
        > 0)
}

pub async fn update_attributes(
    conn: &Connection,
    id: i64,
    attributes: &Attributes,
) -> Result<bool> {
    Ok(query("UPDATE user SET attributes = ?2 WHERE id = ?1")
        .bind(id)
        .bind(attributes.to_db())
        .execute(conn)
        .await?
        
        > 0)
}

pub async fn set_enabled(conn: &Connection, id: i64, enabled: bool) -> Result<bool> {
    Ok(query("UPDATE user SET enabled = ?2 WHERE id = ?1")
        .bind(id)
        .bind(i64::from(enabled))
        .execute(conn)
        .await?
        
        > 0)
}

/// Records activity. Called on authenticated requests, throttled by the caller so it is not a
/// write on every single hit.
pub async fn touch_last_seen(conn: &Connection, id: i64) -> Result<()> {
    query("UPDATE user SET last_seen_at = ?2 WHERE id = ?1")
        .bind(id)
        .bind(now_unix())
        .execute(conn)
        .await?;
    Ok(())
}

/// Deletes a user. `ON DELETE CASCADE` removes their categories, feeds, entries, labels and
/// sessions; the schema tests in `crate::db` assert that.
pub async fn delete(conn: &Connection, id: i64) -> Result<bool> {
    Ok(query("DELETE FROM user WHERE id = ?1")
        .bind(id)
        .execute(conn)
        .await?
        
        > 0)
}

/// The id of the folder a new feed lands in when the caller does not name one.
pub async fn default_category_id(conn: &Connection, id_user: i64) -> Result<Option<i64>> {
    query_scalar(
        "SELECT id FROM category
         WHERE id_user = ?1 AND name = ?2
         ORDER BY position, id LIMIT 1",
    )
    .bind(id_user)
    .bind(crate::domain::category::DEFAULT_CATEGORY_NAME)
    .fetch_optional(conn)
    .await
}

//! The query surface the DAOs speak, over turso.
//!
//! turso's own API is positional and bare: `conn.query(sql, params)` yields rows read by index. The
//! DAOs were written against sqlx's builder shape and read every column **by name** (see
//! [`crate::db::dao`]), so this module reproduces exactly that surface — `query`/`query_as`/
//! `query_scalar` with `.bind`, a `QueryBuilder` for runtime-shaped statements, and a [`Row`] that
//! resolves names to indices once per result set. SQL strings and row mappers stay untouched by the
//! engine swap.
//!
//! The placeholder rule from the sqlx era carries over verbatim: a statement is either all anonymous
//! `?` (builder-shaped, bound in push order) or all numbered `?1…?N` (static SQL, bound in number
//! order). Mixing the two silently binds the wrong values.

use std::marker::PhantomData;
use std::sync::Arc;

use turso::{Connection, Value};

use crate::error::{Error, Result};

/// Converts a Rust value into a bind parameter. Deliberately our own trait: turso's `IntoValue`
/// is fallible and does not cover the primitive types the DAOs bind.
pub trait Bind {
    fn bind_value(self) -> Value;
}

impl Bind for Value {
    fn bind_value(self) -> Value {
        self
    }
}

impl Bind for i64 {
    fn bind_value(self) -> Value {
        Value::Integer(self)
    }
}

impl Bind for i32 {
    fn bind_value(self) -> Value {
        Value::Integer(i64::from(self))
    }
}

impl Bind for u32 {
    fn bind_value(self) -> Value {
        Value::Integer(i64::from(self))
    }
}

impl Bind for usize {
    fn bind_value(self) -> Value {
        Value::Integer(self as i64)
    }
}

impl Bind for f64 {
    fn bind_value(self) -> Value {
        Value::Real(self)
    }
}

impl Bind for bool {
    fn bind_value(self) -> Value {
        Value::Integer(i64::from(self))
    }
}

impl Bind for String {
    fn bind_value(self) -> Value {
        Value::Text(self)
    }
}

impl Bind for &str {
    fn bind_value(self) -> Value {
        Value::Text(self.to_owned())
    }
}

impl Bind for &String {
    fn bind_value(self) -> Value {
        Value::Text(self.clone())
    }
}

impl Bind for &[u8] {
    fn bind_value(self) -> Value {
        Value::Blob(self.to_vec())
    }
}

impl Bind for Vec<u8> {
    fn bind_value(self) -> Value {
        Value::Blob(self)
    }
}

impl<T: Bind + Clone> Bind for &Option<T> {
    fn bind_value(self) -> Value {
        self.clone().bind_value()
    }
}

impl<T: Bind> Bind for Option<T> {
    fn bind_value(self) -> Value {
        match self {
            Some(v) => v.bind_value(),
            None => Value::Null,
        }
    }
}

/// Decodes one column value, strictly: a wrongly-typed column is an error naming the type, not a
/// silent coercion. `Option<T>` is the only way to accept NULL.
pub trait Decode: Sized {
    fn decode(value: &Value) -> Result<Self>;
}

impl Decode for i64 {
    fn decode(value: &Value) -> Result<Self> {
        match value {
            Value::Integer(i) => Ok(*i),
            other => Err(type_error("integer", other)),
        }
    }
}

impl Decode for f64 {
    fn decode(value: &Value) -> Result<Self> {
        match value {
            Value::Real(f) => Ok(*f),
            Value::Integer(i) => Ok(*i as f64),
            other => Err(type_error("real", other)),
        }
    }
}

impl Decode for String {
    fn decode(value: &Value) -> Result<Self> {
        match value {
            Value::Text(t) => Ok(t.clone()),
            other => Err(type_error("text", other)),
        }
    }
}

impl Decode for Vec<u8> {
    fn decode(value: &Value) -> Result<Self> {
        match value {
            Value::Blob(b) => Ok(b.clone()),
            other => Err(type_error("blob", other)),
        }
    }
}

impl Decode for bool {
    fn decode(value: &Value) -> Result<Self> {
        match value {
            Value::Integer(i) => Ok(*i != 0),
            other => Err(type_error("integer (boolean)", other)),
        }
    }
}

impl<T: Decode> Decode for Option<T> {
    fn decode(value: &Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            other => T::decode(other).map(Some),
        }
    }
}

fn type_error(want: &str, got: &Value) -> Error {
    Error::Internal(format!("column holds {got:?}, expected {want}"))
}

/// One result row, with its column names attached so reads stay by name.
pub struct Row {
    names: Arc<[String]>,
    inner: turso::Row,
}

impl Row {
    /// Reads a column by name; an unknown name or a wrong type is an error, never a panic.
    pub fn try_get<T: Decode>(&self, column: &str) -> Result<T> {
        let idx = self
            .names
            .iter()
            .position(|n| n == column)
            .ok_or_else(|| Error::Internal(format!("no column {column:?} in this row")))?;
        self.try_get_idx(idx)
    }

    /// Reads a column by position, for the few aggregates (`COUNT(*)`) with no name to speak of.
    pub fn try_get_idx<T: Decode>(&self, idx: usize) -> Result<T> {
        T::decode(&self.inner.get_value(idx)?)
    }

    /// The raw value, for the one place that inspects a value's type rather than decoding it.
    pub fn value_idx(&self, idx: usize) -> Result<Value> {
        Ok(self.inner.get_value(idx)?)
    }

    /// Like [`Row::try_get`] but panics on failure, for mappers whose SELECT list is a compile-time
    /// constant beside them.
    pub fn get<T: Decode>(&self, column: &str) -> T {
        self.try_get(column).expect("column present and well-typed")
    }
}

/// Maps a whole row, replacing the three `sqlx::FromRow` derives.
pub trait FromRow: Sized {
    fn from_row(row: &Row) -> Result<Self>;
}

impl<A: Decode, B: Decode> FromRow for (A, B) {
    fn from_row(row: &Row) -> Result<Self> {
        Ok((row.try_get_idx(0)?, row.try_get_idx(1)?))
    }
}

impl<A: Decode, B: Decode, C: Decode> FromRow for (A, B, C) {
    fn from_row(row: &Row) -> Result<Self> {
        Ok((row.try_get_idx(0)?, row.try_get_idx(1)?, row.try_get_idx(2)?))
    }
}

/// A static statement with its binds, in `?1…?N` order.
pub struct Query {
    sql: String,
    binds: Vec<Value>,
}

pub fn query(sql: impl Into<String>) -> Query {
    Query {
        sql: sql.into(),
        binds: Vec::new(),
    }
}

pub fn query_scalar<T: Decode>(sql: impl Into<String>) -> QueryScalar<T> {
    QueryScalar {
        q: query(sql),
        _t: PhantomData,
    }
}

pub fn query_as<T: FromRow>(sql: impl Into<String>) -> QueryAs<T> {
    QueryAs {
        q: query(sql),
        _t: PhantomData,
    }
}

impl Query {
    pub fn bind(mut self, value: impl Bind) -> Self {
        self.binds.push(value.bind_value());
        self
    }

    /// Maps each row through `f`, for the few reads that want a tuple rather than a [`Row`].
    pub fn map<T>(self, f: impl Fn(&Row) -> T + Send + Sync + 'static) -> MappedQuery<T> {
        self.try_map(move |row| Ok(f(row)))
    }

    /// Like [`Query::map`] with a fallible mapper.
    pub fn try_map<T>(self, f: impl Fn(&Row) -> Result<T> + Send + Sync + 'static) -> MappedQuery<T> {
        MappedQuery {
            q: self,
            f: Box::new(f),
        }
    }

    pub async fn fetch_all(self, conn: &Connection) -> Result<Vec<Row>> {
        let mut rows = conn.query(&self.sql, turso::params_from_iter(self.binds)).await?;
        let names: Arc<[String]> = rows.column_names().into();
        let mut out = Vec::new();
        while let Some(inner) = rows.next().await? {
            out.push(Row {
                names: names.clone(),
                inner,
            });
        }
        Ok(out)
    }

    pub async fn fetch_optional(self, conn: &Connection) -> Result<Option<Row>> {
        let mut rows = conn.query(&self.sql, turso::params_from_iter(self.binds)).await?;
        let names: Arc<[String]> = rows.column_names().into();
        Ok(rows.next().await?.map(|inner| Row { names, inner }))
    }

    pub async fn fetch_one(self, conn: &Connection) -> Result<Row> {
        self.fetch_optional(conn)
            .await?
            .ok_or(Error::RowNotFound)
    }

    pub async fn execute(self, conn: &Connection) -> Result<u64> {
        Ok(conn.execute(&self.sql, turso::params_from_iter(self.binds)).await?)
    }
}

/// A fallible row mapper, boxed so [`MappedQuery`] stays nameable.
type RowMapper<T> = Box<dyn Fn(&Row) -> Result<T> + Send + Sync>;

/// A statement whose rows go through a mapper closure.
pub struct MappedQuery<T> {
    q: Query,
    f: RowMapper<T>,
}

impl<T> MappedQuery<T> {
    pub async fn fetch_all(self, conn: &Connection) -> Result<Vec<T>> {
        self.q
            .fetch_all(conn)
            .await?
            .iter()
            .map(|row| (self.f)(row))
            .collect()
    }

    pub async fn fetch_optional(self, conn: &Connection) -> Result<Option<T>> {
        self.q
            .fetch_optional(conn)
            .await?
            .map(|row| (self.f)(&row))
            .transpose()
    }

    pub async fn fetch_one(self, conn: &Connection) -> Result<T> {
        (self.f)(&self.q.fetch_one(conn).await?)
    }
}

/// A statement whose first column is the whole answer.
pub struct QueryScalar<T> {
    q: Query,
    _t: PhantomData<T>,
}

impl<T: Decode> QueryScalar<T> {
    pub async fn fetch_all(self, conn: &Connection) -> Result<Vec<T>> {
        self
            .q
            .fetch_all(conn)
            .await?
            .iter()
            .map(|row| row.try_get_idx::<T>(0))
            .collect::<Result<Vec<_>>>()
    }

    pub fn bind(mut self, value: impl Bind) -> Self {
        self.q = self.q.bind(value);
        self
    }

    pub async fn fetch_optional(self, conn: &Connection) -> Result<Option<T>> {
        self
            .q
            .fetch_optional(conn)
            .await?
            .map(|row| row.try_get_idx::<T>(0))
            .transpose()
    }

    pub async fn fetch_one(self, conn: &Connection) -> Result<T> {
        self.q.fetch_one(conn).await?.try_get_idx(0)
    }

    pub async fn execute(self, conn: &Connection) -> Result<u64> {
        self.q.execute(conn).await
    }
}

/// A statement whose rows map through [`FromRow`].
pub struct QueryAs<T> {
    q: Query,
    _t: PhantomData<T>,
}

impl<T: FromRow> QueryAs<T> {
    pub fn bind(mut self, value: impl Bind) -> Self {
        self.q = self.q.bind(value);
        self
    }

    pub async fn fetch_all(self, conn: &Connection) -> Result<Vec<T>> {
        self
            .q
            .fetch_all(conn)
            .await?
            .iter()
            .map(T::from_row)
            .collect::<Result<Vec<_>>>()
    }

    pub async fn fetch_optional(self, conn: &Connection) -> Result<Option<T>> {
        self
            .q
            .fetch_optional(conn)
            .await?
            .map(|row| T::from_row(&row))
            .transpose()
    }

    pub async fn fetch_one(self, conn: &Connection) -> Result<T> {
        T::from_row(&self.q.fetch_one(conn).await?)
    }
}

/// Runtime-shaped statements: SQL fragments and binds appended in text order, one anonymous `?`
/// per bind. The subset of `sqlx::QueryBuilder` the DAOs use.
pub struct QueryBuilder {
    sql: String,
    binds: Vec<Value>,
}

impl QueryBuilder {
    pub fn new(sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            binds: Vec::new(),
        }
    }

    pub fn push(&mut self, sql: impl std::fmt::Display) -> &mut Self {
        use std::fmt::Write as _;
        let _ = write!(self.sql, "{sql}");
        self
    }

    pub fn push_bind(&mut self, value: impl Bind) -> &mut Self {
        self.sql.push('?');
        self.binds.push(value.bind_value());
        self
    }

    /// Appends `(?,?,…),(?,?,…)` for a multi-row `VALUES`, one tuple per item.
    pub fn push_values<I, T, F>(&mut self, values: I, mut f: F) -> &mut Self
    where
        I: IntoIterator<Item = T>,
        F: FnMut(&mut Separated<'_>, T),
    {
        let mut values = values.into_iter().peekable();
        self.push(" VALUES ");
        while let Some(value) = values.next() {
            self.push("(");
            let mut row = self.separated(",");
            f(&mut row, value);
            self.push(")");
            if values.peek().is_some() {
                self.push(",");
            }
        }
        self
    }

    pub fn separated(&mut self, separator: &'static str) -> Separated<'_> {
        Separated {
            builder: self,
            separator,
            first: true,
        }
    }

    /// The assembled text, for tests that assert a statement's shape.
    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub fn build(&mut self) -> Query {
        Query {
            sql: self.sql.clone(),
            binds: self.binds.clone(),
        }
    }

    pub fn build_query_scalar<T: Decode>(&mut self) -> QueryScalar<T> {
        QueryScalar {
            q: self.build(),
            _t: PhantomData,
        }
    }

    pub fn build_query_as<T: FromRow>(&mut self) -> QueryAs<T> {
        QueryAs {
            q: self.build(),
            _t: PhantomData,
        }
    }
}

/// `push_bind` with a separator between elements, for `IN` lists and value tuples.
pub struct Separated<'a> {
    builder: &'a mut QueryBuilder,
    separator: &'static str,
    first: bool,
}

impl Separated<'_> {
    pub fn push(&mut self, sql: impl std::fmt::Display) -> &mut Self {
        if !self.first {
            self.builder.push(self.separator);
        }
        self.first = false;
        self.builder.push(sql);
        self
    }

    pub fn push_bind(&mut self, value: impl Bind) -> &mut Self {
        if !self.first {
            self.builder.push(self.separator);
        }
        self.first = false;
        self.builder.push_bind(value);
        self
    }
}

/// SQLite's `SQLITE_MAX_VARIABLE_NUMBER` defaults to 32766 on modern builds, but FreshRSS chunks at
/// 998 to stay safe on older ones. The same conservative bound is kept here so a statement never
/// fails on a deployment nobody tested.
pub const MAX_BIND_PARAMS: usize = 998;

/// Splits `items` into chunks small enough to bind in one statement, leaving room for the `extra`
/// parameters the rest of that statement binds.
pub fn chunks<T>(items: &[T], extra: usize) -> impl Iterator<Item = &[T]> {
    items.chunks(MAX_BIND_PARAMS.saturating_sub(extra).max(1))
}

/// Appends `IN (?,?,…)` to `builder`, binding one value per element.
///
/// Every placeholder the builder emits is anonymous, bound by counting the anonymous placeholders
/// before it. A statement must therefore be *all* anonymous: numbering one parameter `?1` while
/// leaving the rest `?` restarts that count at the first bound value and silently binds the wrong
/// ones. Building the list here, one `push_bind` per element, is what keeps text order and value
/// order the same order.
///
/// An empty iterator emits `IN (NULL)`, which is false for every row: `IN ()` is a syntax error in
/// SQLite, and an empty id set quietly becoming "every id" would be worse.
pub fn push_in_list<T, I>(builder: &mut QueryBuilder, values: I)
where
    T: Bind,
    I: IntoIterator<Item = T>,
{
    let mut values = values.into_iter().peekable();
    builder.push("IN (");
    if values.peek().is_none() {
        builder.push("NULL");
    } else {
        let mut list = builder.separated(",");
        for value in values {
            list.push_bind(value);
        }
    }
    builder.push(")");
}
/// A transaction that composes: when the caller already holds one, the DAO's work joins it instead
/// of failing with "cannot start a transaction within a transaction" (sqlx expressed this as a
/// savepoint; joining has the same effect for the way these DAOs are called, because an error
/// propagates to the caller whose transaction then rolls back as a whole).
pub enum Tx<'a> {
    Owned(turso::transaction::Transaction<'a>),
    Joined(&'a Connection),
}

/// Begins a transaction, or joins the one already open on this connection.
pub async fn begin(conn: &Connection) -> Result<Tx<'_>> {
    if conn.is_autocommit()? {
        let mut tx = conn.unchecked_transaction().await?;
        tx.set_drop_behavior(turso::transaction::DropBehavior::Rollback);
        Ok(Tx::Owned(tx))
    } else {
        Ok(Tx::Joined(conn))
    }
}

impl<'a> std::ops::Deref for Tx<'a> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        match self {
            Tx::Owned(tx) => tx,
            Tx::Joined(conn) => conn,
        }
    }
}

impl Tx<'_> {
    pub async fn commit(self) -> Result<()> {
        match self {
            Tx::Owned(tx) => Ok(tx.commit().await?),
            Tx::Joined(_) => Ok(()),
        }
    }
}

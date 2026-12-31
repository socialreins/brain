//! The raw SQL layer, on the Laravel connection.
//!
//! Brain's services were written against SeaORM's raw API: a `Statement` of SQL and bound
//! `Value`s run on a connection or a transaction, rows read by column name. This module keeps
//! that interface and runs it on `laravel::db`, so one pool and one driver serve the models and
//! the raw statements, and SeaORM is gone from the application. The framework's own way to run
//! SQL by hand (`db::query!`) is the better home for a new statement; the old ones move to it as
//! their areas are touched.
//!
//! What Laravel's driver cannot bind is an array. A `Vec<Uuid>` or `Vec<String>` value is sent as
//! one JSON array, and the placeholder that takes it (`$2`, `$2::uuid[]`, `$2::text[]`) is rewritten
//! to read the elements back (`ARRAY(SELECT jsonb_array_elements_text($2::jsonb)::uuid)`), so
//! `= ANY($2)` and `unnest($2::uuid[])` keep working as they were written.
pub mod action_lock;
pub mod backfills;
mod error;
pub mod migrations;
mod row;
mod value;

use std::sync::Arc;

use async_trait::async_trait;
use laravel::db::{AssertSqlSafe, Connection, Transaction};
use tokio::sync::Mutex;

pub use error::{DbErr, SqlErr};
pub use row::{QueryResult, TryGetable};
pub use value::Value;

/// What a struct of the columns of a row implements: `from_query_result!` writes it.
pub trait FromQueryResult: Sized {
    fn from_query_result(row: &QueryResult, prefix: &str) -> Result<Self>;

    /// The statement's rows as this type.
    fn find_by_statement(stmt: Statement) -> Selector<Self> {
        Selector {
            stmt,
            row: std::marker::PhantomData,
        }
    }
}

/// A statement whose rows become `T`.
pub struct Selector<T> {
    stmt: Statement,
    row: std::marker::PhantomData<T>,
}

impl<T: FromQueryResult> Selector<T> {
    pub async fn one(self, db: &impl ConnectionTrait) -> Result<Option<T>> {
        db.query_one_raw(self.stmt)
            .await?
            .map(|r| T::from_query_result(&r, ""))
            .transpose()
    }

    pub async fn all(self, db: &impl ConnectionTrait) -> Result<Vec<T>> {
        db.query_all_raw(self.stmt)
            .await?
            .iter()
            .map(|r| T::from_query_result(r, ""))
            .collect()
    }
}

/// `from_query_result!(Type: a, b)` reads `Type` from the columns `a` and `b`, each as the type
/// of the field of the same name.
#[macro_export]
macro_rules! from_query_result {
    ($type:ident: $($field:ident),+ $(,)?) => {
        impl $crate::database::FromQueryResult for $type {
            fn from_query_result(
                row: &$crate::database::QueryResult,
                _prefix: &str,
            ) -> $crate::database::Result<Self> {
                Ok(Self { $($field: row.try_get("", stringify!($field))?),+ })
            }
        }
    };
}
pub use from_query_result;

/// How a pool of the application connects.
pub struct Settings<'a> {
    pub url: &'a str,
    pub max_connections: u32,
    /// Seconds a statement may run; 0 is no limit.
    pub statement_timeout: u64,
    /// Seconds a transaction may sit idle; 0 is no limit.
    pub idle_in_transaction_timeout: u64,
}

/// The settings of every session of the application, on this pool and on the framework's: how many
/// seconds a statement may run and a transaction may sit idle (0 is no limit), and no JIT. Postgres
/// compiles a statement whose cost it guesses to be high, and for brain's reads that cost more than
/// it saved, in time and in the memory each connection then kept.
pub fn session(statement_timeout: u64, idle_in_transaction_timeout: u64) -> String {
    format!(
        "SET statement_timeout = {}; SET idle_in_transaction_session_timeout = {}; SET jit = off",
        statement_timeout * 1000,
        idle_in_transaction_timeout * 1000
    )
}

/// Connects a pool of its own to the database and proves it works. The pool opens its
/// connections as they are needed, each with the session settings of `settings`.
pub async fn connect(settings: Settings<'_>) -> Result<DatabaseConnection> {
    let session = session(
        settings.statement_timeout,
        settings.idle_in_transaction_timeout,
    );
    open(settings.url, settings.max_connections, session).await
}

/// The pool the migrations run on: 3 connections of its own, with no statement or idle timeout
/// (a migration may rightly take long on a big table), only `lock_timeout_ms` for the table
/// locks a migration takes.
pub async fn connect_migrating(url: &str, lock_timeout_ms: u128) -> Result<DatabaseConnection> {
    open(url, 3, format!("SET lock_timeout = {lock_timeout_ms}")).await
}

async fn open(url: &str, max_connections: u32, session: String) -> Result<DatabaseConnection> {
    use laravel::config::database::{ConnectionConfig, Database};
    use laravel::db::DatabaseManager;
    use laravel::time::ToSpan;

    let mut config = ConnectionConfig::new(url)
        .acquire_timeout(5.seconds())
        .initialize(AssertSqlSafe(session));
    config.max_connections = max_connections;
    let manager = DatabaseManager::new(&Database::default(), ".");
    let db = DatabaseConnection::new(manager.connect(config).map_err(DbErr::from)?);
    db.query_one_raw(Statement::from_string(DbBackend::Postgres, "SELECT 1"))
        .await?;
    Ok(db)
}

pub type Result<T> = std::result::Result<T, DbErr>;

/// The only SQL dialect brain speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbBackend {
    Postgres,
}

/// SQL and what is bound to its placeholders.
#[derive(Clone, Debug)]
pub struct Statement {
    pub sql: String,
    pub values: Vec<Value>,
}

impl Statement {
    pub fn from_string(_: DbBackend, sql: impl Into<String>) -> Self {
        Self {
            sql: sql.into(),
            values: Vec::new(),
        }
    }

    pub fn from_sql_and_values(
        _: DbBackend,
        sql: impl Into<String>,
        values: impl IntoIterator<Item = Value>,
    ) -> Self {
        Self {
            sql: sql.into(),
            values: values.into_iter().collect(),
        }
    }
}

/// What a statement that returns no rows did.
#[derive(Clone, Copy, Debug)]
pub struct ExecResult {
    rows: u64,
}

impl ExecResult {
    pub const fn rows_affected(&self) -> u64 {
        self.rows
    }
}

/// A pool of connections to the database.
#[derive(Clone)]
pub struct DatabaseConnection {
    connection: Connection,
}

impl std::fmt::Debug for DatabaseConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DatabaseConnection")
    }
}

impl DatabaseConnection {
    pub fn new(connection: Connection) -> Self {
        Self { connection }
    }

    /// Closes the pool: it waits for the connections in use, and every query after it fails.
    pub async fn close(&self) -> Result<()> {
        self.connection.close().await;
        Ok(())
    }

    /// The Laravel connection underneath, for the models and `db::query!`.
    pub fn laravel(&self) -> &Connection {
        &self.connection
    }
}

/// A transaction on one connection, or a savepoint inside one. Dropped without `commit`, it
/// rolls back (a savepoint rolls back to where it began, which leaves the transaction around it
/// usable even when a statement on the savepoint failed). Until a savepoint ends, only it can run
/// statements.
pub struct DatabaseTransaction {
    tx: Arc<Mutex<Option<Transaction<'static>>>>,
}

impl DatabaseTransaction {
    pub async fn commit(self) -> Result<()> {
        match self.tx.lock().await.take() {
            Some(tx) => tx.commit().await.map_err(DbErr::from),
            None => Ok(()),
        }
    }

    pub async fn rollback(self) -> Result<()> {
        match self.tx.lock().await.take() {
            Some(tx) => tx.rollback().await.map_err(DbErr::from),
            None => Ok(()),
        }
    }
}

/// How a statement runs.
#[derive(Clone, Copy)]
enum Op {
    One,
    All,
    Exec,
    Unprepared,
}

enum Out {
    One(Option<QueryResult>),
    All(Vec<QueryResult>),
    Exec(ExecResult),
}

/// Binds the values and runs the SQL the way `op` says.
macro_rules! run {
    ($query:expr, $op:expr, $values:expr) => {{
        let mut query = $query;
        for value in $values {
            query = query.bind(value);
        }
        // Reads and writes alike go to the writer: a statement with `RETURNING` or a lock is no read.
        let query = query.use_write_connection();
        match $op {
            Op::One => Out::One(
                query
                    .select_one()
                    .await
                    .map_err(DbErr::from)?
                    .map(QueryResult::new),
            ),
            Op::All => Out::All(
                query
                    .select()
                    .await
                    .map_err(DbErr::from)?
                    .into_iter()
                    .map(QueryResult::new)
                    .collect(),
            ),
            Op::Exec => Out::Exec(ExecResult {
                rows: query.statement().await.map_err(DbErr::from)?.rows_affected(),
            }),
            Op::Unprepared => Out::Exec(ExecResult {
                rows: query.unprepared().await.map_err(DbErr::from)?.rows_affected(),
            }),
        }
    }};
}

impl DatabaseConnection {
    async fn run(&self, stmt: Statement, op: Op) -> Result<Out> {
        let (sql, values) = value::prepare(stmt)?;
        Ok(run!(self.connection.query(AssertSqlSafe(sql)), op, values))
    }
}

impl DatabaseTransaction {
    async fn run(&self, stmt: Statement, op: Op) -> Result<Out> {
        let (sql, values) = value::prepare(stmt)?;
        let mut guard = self.tx.lock().await;
        let tx = guard
            .as_mut()
            .ok_or_else(|| DbErr::Custom("the transaction is closed".into()))?;
        Ok(run!(tx.query(AssertSqlSafe(sql)), op, values))
    }
}

/// What a statement runs on: a pool or a transaction.
#[async_trait]
pub trait ConnectionTrait: Send + Sync {
    async fn query_one_raw(&self, stmt: Statement) -> Result<Option<QueryResult>>;
    async fn query_all_raw(&self, stmt: Statement) -> Result<Vec<QueryResult>>;
    async fn execute_raw(&self, stmt: Statement) -> Result<ExecResult>;
    /// SQL without bindings, which may be several statements.
    async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult>;
    /// A savepoint when this is a transaction, none on a pool: work that must not poison the
    /// transaction around it runs on the savepoint and ends it with `commit` or `rollback`.
    async fn savepoint(&self) -> Option<DatabaseTransaction>;
}

macro_rules! connection_trait {
    ($type:ty, |$this:ident| $savepoint:expr) => {
        #[async_trait]
        impl ConnectionTrait for $type {
            async fn query_one_raw(&self, stmt: Statement) -> Result<Option<QueryResult>> {
                match self.run(stmt, Op::One).await? {
                    Out::One(row) => Ok(row),
                    _ => unreachable!("one row asked"),
                }
            }

            async fn query_all_raw(&self, stmt: Statement) -> Result<Vec<QueryResult>> {
                match self.run(stmt, Op::All).await? {
                    Out::All(rows) => Ok(rows),
                    _ => unreachable!("all rows asked"),
                }
            }

            async fn execute_raw(&self, stmt: Statement) -> Result<ExecResult> {
                match self.run(stmt, Op::Exec).await? {
                    Out::Exec(done) => Ok(done),
                    _ => unreachable!("a statement run"),
                }
            }

            async fn execute_unprepared(&self, sql: &str) -> Result<ExecResult> {
                let stmt = Statement::from_string(DbBackend::Postgres, sql);
                match self.run(stmt, Op::Unprepared).await? {
                    Out::Exec(done) => Ok(done),
                    _ => unreachable!("a statement run"),
                }
            }

            async fn savepoint(&self) -> Option<DatabaseTransaction> {
                let $this = self;
                $savepoint
            }
        }
    };
}

connection_trait!(DatabaseConnection, |_db| None);
connection_trait!(DatabaseTransaction, |tx| TransactionTrait::begin(tx)
    .await
    .ok());

/// Where a transaction can start.
#[async_trait]
pub trait TransactionTrait: Send + Sync {
    async fn begin(&self) -> Result<DatabaseTransaction>;
}

#[async_trait]
impl TransactionTrait for DatabaseConnection {
    async fn begin(&self) -> Result<DatabaseTransaction> {
        let tx = self.connection.begin().await.map_err(DbErr::from)?;
        Ok(DatabaseTransaction {
            tx: Arc::new(Mutex::new(Some(tx))),
        })
    }
}

#[async_trait]
impl TransactionTrait for DatabaseTransaction {
    /// A savepoint: what runs on it can be undone alone.
    async fn begin(&self) -> Result<DatabaseTransaction> {
        let mut guard = self.tx.lock().await;
        let outer = guard
            .as_mut()
            .ok_or_else(|| DbErr::Custom("the transaction is closed".into()))?;
        let inner = outer.begin().await.map_err(DbErr::from)?;
        // SAFETY: the lifetime of a nested transaction is a `PhantomData` marker and no
        // reference: it holds its own handle on the connection. The framework checks at run
        // time that the outer transaction is not used while the savepoint is open.
        let inner: Transaction<'static> = unsafe { std::mem::transmute(inner) };
        Ok(DatabaseTransaction {
            tx: Arc::new(Mutex::new(Some(inner))),
        })
    }
}

/// `DatabaseConnection` shared by the services, as the old pool was.
pub type Shared = Arc<DatabaseConnection>;

#[cfg(test)]
mod tests;

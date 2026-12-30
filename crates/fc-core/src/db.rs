use std::future::Future;
use std::ops::Deref;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use sqlx::sqlite::{SqliteArguments, SqliteConnectOptions, SqliteRow};
use sqlx::{Connection as _, Executor as _, Row as _, SqliteConnection};
use tokio::runtime::{Handle, Runtime, RuntimeFlavor};

use crate::store::SqlCounter;

pub type DbError = sqlx::Error;
pub type DbResult<T> = Result<T, DbError>;

static DB_IO_RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();
static NEXT_TX_SP_ID: AtomicU64 = AtomicU64::new(1);

fn db_runtime() -> Result<&'static Runtime, DbError> {
    DB_IO_RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("failed to create tokio SQLite runtime: {e}"))
        })
        .as_ref()
        .map_err(|msg| DbError::Protocol(msg.clone()))
}

/// Runs a `sqlx` async future from synchronous call sites without deadlocking under any Tokio
/// runtime flavor (`multi_thread`, `current_thread`, or outside Tokio).
pub fn block_on_db<F, T>(fut: F) -> DbResult<T>
where
    F: Future<Output = DbResult<T>> + Send,
    T: Send,
{
    if let Ok(handle) = Handle::try_current() {
        #[allow(clippy::wildcard_enum_match_arm)]
        match handle.runtime_flavor() {
            RuntimeFlavor::MultiThread => tokio::task::block_in_place(|| handle.block_on(fut)),
            _ => std::thread::scope(|scope| {
                let jh = scope.spawn(move || {
                    let rt = db_runtime()?;
                    rt.block_on(fut)
                });
                match jh.join() {
                    Ok(res) => res,
                    Err(_) => Err(DbError::Protocol("sqlx helper thread panicked".to_string())),
                }
            }),
        }
    } else {
        let rt = db_runtime()?;
        rt.block_on(fut)
    }
}

#[derive(Debug, Clone, Copy)]
pub enum SqlParam<'a> {
    Null,
    Int(i64),
    Float(f64),
    Text(&'a str),
    Blob(&'a [u8]),
}

pub trait ToSqlParam {
    fn to_sql_param(&self) -> SqlParam<'_>;
}

impl ToSqlParam for str {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Text(self)
    }
}

impl ToSqlParam for String {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Text(self.as_str())
    }
}

impl ToSqlParam for i64 {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Int(*self)
    }
}

impl ToSqlParam for i32 {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Int(i64::from(*self))
    }
}

impl ToSqlParam for u32 {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Int(i64::from(*self))
    }
}

impl ToSqlParam for u64 {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Int(i64::try_from(*self).unwrap_or(i64::MAX))
    }
}

impl ToSqlParam for usize {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Int(i64::try_from(*self).unwrap_or(i64::MAX))
    }
}

impl ToSqlParam for f64 {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Float(*self)
    }
}

impl ToSqlParam for bool {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Int(i64::from(*self))
    }
}

impl ToSqlParam for [u8] {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Blob(self)
    }
}

impl ToSqlParam for Vec<u8> {
    fn to_sql_param(&self) -> SqlParam<'_> {
        SqlParam::Blob(self.as_slice())
    }
}

impl<T: ToSqlParam + ?Sized> ToSqlParam for &T {
    fn to_sql_param(&self) -> SqlParam<'_> {
        (*self).to_sql_param()
    }
}

impl<T: ToSqlParam> ToSqlParam for Option<T> {
    fn to_sql_param(&self) -> SqlParam<'_> {
        match self {
            Some(v) => v.to_sql_param(),
            None => SqlParam::Null,
        }
    }
}

pub trait SqlParams {
    fn as_sql_params(&self) -> &[SqlParam<'_>];
}

impl SqlParams for &[SqlParam<'_>] {
    fn as_sql_params(&self) -> &[SqlParam<'_>] {
        self
    }
}

impl SqlParams for [SqlParam<'_>; 0] {
    fn as_sql_params(&self) -> &[SqlParam<'_>] {
        self
    }
}

#[macro_export]
macro_rules! fc_params {
    () => {
        &[] as &[$crate::db::SqlParam<'_>]
    };
    ($($param:expr),+ $(,)?) => {
        &[$($crate::db::ToSqlParam::to_sql_param(&$param)),+] as &[$crate::db::SqlParam<'_>]
    };
}

pub trait FromSqlValue: Sized {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self>;
}

impl FromSqlValue for String {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<String, _>(idx)
    }
}

impl FromSqlValue for i64 {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<i64, _>(idx)
    }
}

impl FromSqlValue for i32 {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<i32, _>(idx)
    }
}

impl FromSqlValue for u32 {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        let raw = row.try_get::<i64, _>(idx)?;
        u32::try_from(raw).map_err(|e| DbError::Protocol(format!("column {idx} negative u32: {e}")))
    }
}

impl FromSqlValue for u64 {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        let raw = row.try_get::<i64, _>(idx)?;
        u64::try_from(raw).map_err(|e| DbError::Protocol(format!("column {idx} negative u64: {e}")))
    }
}

impl FromSqlValue for usize {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        let raw = row.try_get::<i64, _>(idx)?;
        usize::try_from(raw)
            .map_err(|e| DbError::Protocol(format!("column {idx} negative usize: {e}")))
    }
}

impl FromSqlValue for f64 {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<f64, _>(idx)
    }
}

impl FromSqlValue for bool {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<bool, _>(idx)
    }
}

impl FromSqlValue for Vec<u8> {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<Vec<u8>, _>(idx)
    }
}

impl FromSqlValue for Option<String> {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<Option<String>, _>(idx)
    }
}

impl FromSqlValue for Option<i32> {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<Option<i32>, _>(idx)
    }
}

impl FromSqlValue for Option<i64> {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<Option<i64>, _>(idx)
    }
}

impl FromSqlValue for Option<f64> {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<Option<f64>, _>(idx)
    }
}

impl FromSqlValue for Option<Vec<u8>> {
    fn from_row(row: &SqliteRow, idx: usize) -> DbResult<Self> {
        row.try_get::<Option<Vec<u8>>, _>(idx)
    }
}

pub struct DbRow {
    inner: SqliteRow,
}

impl DbRow {
    pub fn get<T: FromSqlValue>(&self, idx: usize) -> DbResult<T> {
        T::from_row(&self.inner, idx)
    }
}

pub trait OptionalRowExt<T> {
    fn optional(self) -> DbResult<Option<T>>;
}

impl<T> OptionalRowExt<T> for DbResult<T> {
    fn optional(self) -> DbResult<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(DbError::RowNotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

fn bind_params<'q>(
    mut q: sqlx::query::Query<'q, sqlx::Sqlite, SqliteArguments<'q>>,
    params: &'q [SqlParam<'q>],
) -> sqlx::query::Query<'q, sqlx::Sqlite, SqliteArguments<'q>> {
    for p in params {
        q = match *p {
            SqlParam::Null => q.bind(Option::<String>::None),
            SqlParam::Int(v) => q.bind(v),
            SqlParam::Float(v) => q.bind(v),
            SqlParam::Text(s) => q.bind(s),
            SqlParam::Blob(b) => q.bind(b),
        };
    }
    q
}

async fn exec_raw(conn: &mut SqliteConnection, sql: &str) -> DbResult<()> {
    conn.execute(sql).await?;
    Ok(())
}

fn is_sqlite_cantopen_or_readonly(err: &DbError) -> bool {
    if let DbError::Database(db_err) = err
        && let Some(code) = db_err.code()
    {
        return matches!(
            code.as_ref(),
            "3" | "8" | "14" | "264" | "520" | "776" | "1032" | "1288" | "1544"
        );
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("(code: 14)")
        || msg.contains("(code: 8)")
        || msg.contains("(code: 3)")
        || msg.contains("unable to open database file")
        || msg.contains("readonly database")
}

/// Async-backed SQLite connection powered by `sqlx::SqliteConnection` on `tokio`.
pub struct DbConn {
    inner: Mutex<SqliteConnection>,
    sql_tracing: AtomicBool,
    last_rowid: AtomicI64,
}

impl DbConn {
    pub async fn open_async(path: &Path) -> DbResult<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_millis(5000));
        let conn = SqliteConnection::connect_with(&opts).await?;
        Ok(Self {
            inner: Mutex::new(conn),
            sql_tracing: AtomicBool::new(false),
            last_rowid: AtomicI64::new(0),
        })
    }

    pub fn open(path: impl AsRef<Path>) -> DbResult<Self> {
        let pb = path.as_ref().to_path_buf();
        block_on_db(async move { Self::open_async(&pb).await })
    }

    pub async fn open_read_only_async(path: &Path) -> DbResult<Self> {
        Self::open_read_only_with_timeout_async(path, Duration::from_millis(5000)).await
    }

    pub async fn open_read_only_with_timeout_async(
        path: &Path,
        busy_timeout: Duration,
    ) -> DbResult<Self> {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(busy_timeout);
        let conn = SqliteConnection::connect_with(&opts).await?;
        Ok(Self {
            inner: Mutex::new(conn),
            sql_tracing: AtomicBool::new(false),
            last_rowid: AtomicI64::new(0),
        })
    }

    pub fn open_read_only(path: impl AsRef<Path>) -> DbResult<Self> {
        let pb = path.as_ref().to_path_buf();
        block_on_db(async move { Self::open_read_only_async(&pb).await })
    }

    pub fn open_read_only_with_timeout(
        path: impl AsRef<Path>,
        busy_timeout: Duration,
    ) -> DbResult<Self> {
        let pb = path.as_ref().to_path_buf();
        block_on_db(async move { Self::open_read_only_with_timeout_async(&pb, busy_timeout).await })
    }

    /// Narrow, strictly gated read-only opener for self-contained catalog snapshots (e.g.
    /// `skills.db`) when standard read-only access fails specifically due to a read-only
    /// filesystem/sandbox rejecting WAL `-shm` creation (`SQLITE_CANTOPEN` / code 14,
    /// `SQLITE_READONLY` / code 8, or `SQLITE_PERM` / code 3) AND the DB is confirmed stable on
    /// disk (no non-empty active `-wal` sidecar). Never used for `SQLITE_BUSY` / `SQLITE_CORRUPT`
    /// or for live mutable `KnowledgeStore`/`SessionArchive` handles.
    pub fn open_read_only_sandbox_fallback(
        path: impl AsRef<Path>,
        busy_timeout: Duration,
    ) -> DbResult<Self> {
        let pb = path.as_ref().to_path_buf();
        block_on_db(async move {
            let opts = SqliteConnectOptions::new()
                .filename(&pb)
                .read_only(true)
                .create_if_missing(false)
                .busy_timeout(busy_timeout);
            let probe_err = match SqliteConnection::connect_with(&opts).await {
                Ok(mut c) => match c.execute("SELECT 1 FROM sqlite_master LIMIT 1").await {
                    Ok(_) => {
                        return Ok(Self {
                            inner: Mutex::new(c),
                            sql_tracing: AtomicBool::new(false),
                            last_rowid: AtomicI64::new(0),
                        });
                    }
                    Err(e) => e,
                },
                Err(e) => e,
            };

            let is_readonly_fs_err = is_sqlite_cantopen_or_readonly(&probe_err);
            let wal_path = std::path::PathBuf::from(format!("{}-wal", pb.display()));
            // Fail closed on unknown metadata errors, symlinks, non-regular files, or non-zero WAL:
            // ONLY an explicit `NotFound` or a regular 0-byte `-wal` file qualifies for `immutable=1`.
            let wal_empty_or_absent = match std::fs::symlink_metadata(&wal_path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                Ok(meta) => meta.is_file() && meta.len() == 0,
                Err(_) => false,
            };
            if is_readonly_fs_err && wal_empty_or_absent {
                let imm_opts = SqliteConnectOptions::new()
                    .filename(&pb)
                    .read_only(true)
                    .immutable(true)
                    .create_if_missing(false);
                let conn = SqliteConnection::connect_with(&imm_opts).await?;
                return Ok(Self {
                    inner: Mutex::new(conn),
                    sql_tracing: AtomicBool::new(false),
                    last_rowid: AtomicI64::new(0),
                });
            }

            Err(probe_err)
        })
    }

    pub async fn open_in_memory_async() -> DbResult<Self> {
        let opts = SqliteConnectOptions::new()
            .in_memory(true)
            .busy_timeout(Duration::from_millis(5000));
        let conn = SqliteConnection::connect_with(&opts).await?;
        Ok(Self {
            inner: Mutex::new(conn),
            sql_tracing: AtomicBool::new(false),
            last_rowid: AtomicI64::new(0),
        })
    }

    pub fn open_in_memory() -> DbResult<Self> {
        block_on_db(async move { Self::open_in_memory_async().await })
    }

    pub fn enable_sql_tracing(&self) {
        self.sql_tracing.store(true, Ordering::Release);
    }

    fn record_trace(&self, sql: &str) {
        if self.sql_tracing.load(Ordering::Acquire) {
            SqlCounter::global().record_sql(sql);
        }
    }

    pub fn last_insert_rowid(&self) -> i64 {
        self.last_rowid.load(Ordering::Acquire)
    }

    pub fn execute_batch(&self, sql: &str) -> DbResult<()> {
        if self.sql_tracing.load(Ordering::Acquire) {
            for stmt in sql.split(';') {
                let t = stmt.trim();
                if !t.is_empty() {
                    SqlCounter::global().record_sql(t);
                }
            }
        }
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DbError::Protocol("sqlx connection mutex poisoned".to_string()))?;
        let conn: &mut SqliteConnection = &mut guard;
        block_on_db(exec_raw(conn, sql))
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn execute(&self, sql: &str, params: impl SqlParams) -> DbResult<usize> {
        self.record_trace(sql);
        let slice = params.as_sql_params();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DbError::Protocol("sqlx connection mutex poisoned".to_string()))?;
        let conn: &mut SqliteConnection = &mut guard;
        let res = block_on_db(async move {
            let q = bind_params(sqlx::query(sql), slice);
            q.execute(conn).await
        })?;
        self.last_rowid
            .store(res.last_insert_rowid(), Ordering::Release);
        Ok(usize::try_from(res.rows_affected()).unwrap_or(0))
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn query_row<T, F>(&self, sql: &str, params: impl SqlParams, f: F) -> DbResult<T>
    where
        F: FnOnce(&DbRow) -> DbResult<T>,
    {
        self.record_trace(sql);
        let slice = params.as_sql_params();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DbError::Protocol("sqlx connection mutex poisoned".to_string()))?;
        let conn: &mut SqliteConnection = &mut guard;
        let raw = block_on_db(async move {
            let q = bind_params(sqlx::query(sql), slice);
            q.fetch_one(conn).await
        })?;
        f(&DbRow { inner: raw })
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn query_rows(&self, sql: &str, params: impl SqlParams) -> DbResult<DbRows> {
        self.record_trace(sql);
        let slice = params.as_sql_params();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| DbError::Protocol("sqlx connection mutex poisoned".to_string()))?;
        let conn: &mut SqliteConnection = &mut guard;
        let rows = block_on_db(async move {
            let q = bind_params(sqlx::query(sql), slice);
            q.fetch_all(conn).await
        })?;
        Ok(DbRows {
            rows: rows.into_iter().map(|inner| DbRow { inner }).collect(),
            idx: 0,
        })
    }

    pub fn query_map<T, F>(&self, sql: &str, params: impl SqlParams, mut f: F) -> DbResult<Vec<T>>
    where
        F: FnMut(&DbRow) -> DbResult<T>,
    {
        let rows = self.query_rows(sql, params)?;
        let mut out = Vec::with_capacity(rows.rows.len());
        for row in &rows.rows {
            out.push(f(row)?);
        }
        Ok(out)
    }

    pub fn unchecked_transaction(&self) -> DbResult<DbTransaction<'_>> {
        DbTransaction::new(self)
    }

    pub fn prepare<'a>(&'a self, sql: &'a str) -> DbResult<DbStatement<'a>> {
        Ok(DbStatement { conn: self, sql })
    }

    /// Acquires an exclusive SQLite write transaction upfront via `BEGIN IMMEDIATE;` so concurrent
    /// connections serialize cleanly under `busy_timeout` instead of hitting `SQLITE_BUSY_SNAPSHOT`.
    /// When already inside an outer transaction (e.g. a batch savepoint), transparently falls back
    /// to a nested `SAVEPOINT` so callers can compose safely.
    pub fn immediate_transaction(&self) -> DbResult<ImmediateTxGuard<'_>> {
        ImmediateTxGuard::begin(self)
    }
}

pub struct ImmediateTxGuard<'a> {
    conn: &'a DbConn,
    savepoint_name: Option<String>,
    committed: bool,
}

impl<'a> ImmediateTxGuard<'a> {
    fn begin(conn: &'a DbConn) -> DbResult<Self> {
        match conn.execute_batch("BEGIN IMMEDIATE;") {
            Ok(()) => Ok(Self {
                conn,
                savepoint_name: None,
                committed: false,
            }),
            Err(err) if err.to_string().contains("within a transaction") => {
                let id = NEXT_TX_SP_ID.fetch_add(1, Ordering::Relaxed);
                let name = format!("fc_imm_sp_{id}");
                conn.execute_batch(&format!("SAVEPOINT {name};"))?;
                Ok(Self {
                    conn,
                    savepoint_name: Some(name),
                    committed: false,
                })
            }
            Err(err) => Err(err),
        }
    }

    pub fn commit(mut self) -> DbResult<()> {
        if let Some(ref name) = self.savepoint_name {
            self.conn
                .execute_batch(&format!("RELEASE SAVEPOINT {name};"))?;
        } else {
            self.conn.execute_batch("COMMIT;")?;
        }
        self.committed = true;
        Ok(())
    }
}

impl Deref for ImmediateTxGuard<'_> {
    type Target = DbConn;

    fn deref(&self) -> &Self::Target {
        self.conn
    }
}

impl Drop for ImmediateTxGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            if let Some(ref name) = self.savepoint_name {
                let _ = self.conn.execute_batch(&format!(
                    "ROLLBACK TO SAVEPOINT {name}; RELEASE SAVEPOINT {name};"
                ));
            } else {
                let _ = self.conn.execute_batch("ROLLBACK;");
            }
        }
    }
}

pub struct DbTransaction<'a> {
    conn: &'a DbConn,
    name: String,
    committed: bool,
}

impl<'a> DbTransaction<'a> {
    fn new(conn: &'a DbConn) -> DbResult<Self> {
        let id = NEXT_TX_SP_ID.fetch_add(1, Ordering::Relaxed);
        let name = format!("fc_tx_{id}");
        conn.execute_batch(&format!("SAVEPOINT {name};"))?;
        Ok(Self {
            conn,
            name,
            committed: false,
        })
    }

    pub fn commit(mut self) -> DbResult<()> {
        self.conn
            .execute_batch(&format!("RELEASE SAVEPOINT {};", self.name))?;
        self.committed = true;
        Ok(())
    }
}

impl Deref for DbTransaction<'_> {
    type Target = DbConn;

    fn deref(&self) -> &Self::Target {
        self.conn
    }
}

impl Drop for DbTransaction<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.conn.execute_batch(&format!(
                "ROLLBACK TO SAVEPOINT {0}; RELEASE SAVEPOINT {0};",
                self.name
            ));
        }
    }
}

pub struct DbRows {
    rows: Vec<DbRow>,
    idx: usize,
}

impl DbRows {
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> DbResult<Option<&DbRow>> {
        let row = self.rows.get(self.idx);
        if row.is_some() {
            self.idx += 1;
        }
        Ok(row)
    }
}

pub struct DbStatement<'a> {
    conn: &'a DbConn,
    sql: &'a str,
}

impl DbStatement<'_> {
    pub fn execute(&mut self, params: impl SqlParams) -> DbResult<usize> {
        self.conn.execute(self.sql, params)
    }

    pub fn query(&mut self, params: impl SqlParams) -> DbResult<DbRows> {
        self.conn.query_rows(self.sql, params)
    }

    pub fn query_row<T, F>(&mut self, params: impl SqlParams, f: F) -> DbResult<T>
    where
        F: FnOnce(&DbRow) -> DbResult<T>,
    {
        self.conn.query_row(self.sql, params, f)
    }

    #[allow(clippy::needless_pass_by_value)]
    pub fn query_map<T, F>(
        &mut self,
        params: impl SqlParams,
        mut f: F,
    ) -> DbResult<std::vec::IntoIter<DbResult<T>>>
    where
        F: FnMut(&DbRow) -> DbResult<T>,
    {
        self.conn.record_trace(self.sql);
        let slice = params.as_sql_params();
        let mut guard = self
            .conn
            .inner
            .lock()
            .map_err(|_| DbError::Protocol("sqlx connection mutex poisoned".to_string()))?;
        let conn: &mut SqliteConnection = &mut guard;
        let rows = block_on_db(async move {
            let q = bind_params(sqlx::query(self.sql), slice);
            q.fetch_all(conn).await
        })?;
        let mut out = Vec::with_capacity(rows.len());
        for inner in rows {
            out.push(f(&DbRow { inner }));
        }
        Ok(out.into_iter())
    }
}

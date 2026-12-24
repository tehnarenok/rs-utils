use std::result::Result as StdResult;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

use futures_core::future::BoxFuture;
use futures_core::stream::BoxStream;
use futures_util::TryStreamExt;
use sqlx::postgres::{PgQueryResult, PgRow, PgStatement, PgTypeInfo};
use sqlx::{AssertSqlSafe, Either, Execute, Executor, PgPool, Postgres, SqlStr, Transaction};
use tokio::sync::{Mutex, MutexGuard};

use super::LOCK_TIMEOUT;
use super::guard::TxGuard;
use super::scope::{self, Target};
use crate::error::Error;

type TxSlot = Option<Transaction<'static, Postgres>>;

/// Shared state of one root transaction.
///
/// The fields are private on purpose: there must be no way for callers to get
/// hold of the `Transaction` and carry it off into another task.
pub(super) struct TxState {
    tx: Mutex<TxSlot>,
    pub(super) depth: AtomicUsize,
    pub(super) rollback_only: AtomicBool,
}

impl TxState {
    /// The single place that acquires the connection: timeout plus the
    /// "already finished" check.
    ///
    /// On `Ok` the inner `Option` is guaranteed to be `Some`.
    pub(super) async fn lock(&self) -> StdResult<MutexGuard<'_, TxSlot>, Error> {
        let guard = tokio::time::timeout(LOCK_TIMEOUT, self.tx.lock())
            .await
            .map_err(|_| Error::LockTimeout)?;

        if guard.is_none() {
            return Err(Error::TxFinished);
        }

        Ok(guard)
    }

    /// Take the transaction by value — only for committing/rolling back the root.
    pub(super) async fn take(&self) -> StdResult<Transaction<'static, Postgres>, Error> {
        self.lock().await?.take().ok_or(Error::TxFinished)
    }

    /// Run housekeeping SQL (savepoints and friends) on the transaction's
    /// connection.
    ///
    /// Uses `raw_sql` rather than `query`: simple protocol, nothing prepared,
    /// so unique savepoint names never pollute the prepared-statement cache.
    pub(super) async fn exec_raw(&self, sql: String) -> StdResult<(), Error> {
        let mut guard = self.lock().await?;
        let tx = guard.as_mut().expect("checked in lock()");

        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut **tx)
            .await
            .map_err(Error::Sqlx)?;

        Ok(())
    }

    /// Checks that the transaction can still be committed.
    ///
    /// Postgres answers `COMMIT` on an aborted transaction with a plain
    /// `ROLLBACK` command tag and *no error*, so `Transaction::commit` reports
    /// success while everything is silently discarded. That happens whenever a
    /// statement failed and its error was swallowed (`let _ = ins(1).await`).
    ///
    /// The connection's real status is not exposed by sqlx (`in_transaction`
    /// is `pub(crate)`), so the cheapest way to see it is a trivial statement:
    /// in an aborted transaction it fails with `25P02`.
    ///
    /// Costs one round trip, which is noise next to `COMMIT`'s own fsync.
    pub(super) async fn probe(&self) -> StdResult<(), Error> {
        let mut guard = self.lock().await?;
        let tx = guard.as_mut().expect("checked in lock()");

        match sqlx::raw_sql("SELECT 1").execute(&mut **tx).await {
            Ok(_) => Ok(()),
            Err(e) if is_in_failed_transaction(&e) => Err(Error::TxAborted),
            Err(e) => Err(Error::Sqlx(e)),
        }
    }

    /// For `Drop`, where `await` is unavailable, so only `try_lock` is possible.
    ///
    /// If the lock is held (a live stream), the transaction still gets dropped
    /// once the last `Arc` goes away.
    pub(super) fn try_drop_tx(&self) {
        if let Ok(mut guard) = self.tx.try_lock() {
            // Transaction's own Drop queues a ROLLBACK on the connection.
            *guard = None;
        }
    }
}

/// `25P02 in_failed_sql_transaction`: a statement was rejected because an
/// earlier one in this transaction failed.
fn is_in_failed_transaction(e: &sqlx::Error) -> bool {
    matches!(
        e,
        sqlx::Error::Database(db) if db.code().as_deref() == Some("25P02")
    )
}

/// Savepoint names are built from a `usize` only, so interpolation is safe:
/// a savepoint name cannot be passed as a bind parameter in Postgres.
///
/// The prefix is our own so it never collides with the `_sqlx_savepoint_N`
/// names sqlx uses for its own nesting.
pub(super) fn sp_name(depth: usize) -> String {
    format!("_sqlx_utils_sp_{depth}")
}

// ------------------------------------------------------------------ start

/// Opens a transaction, or issues a `SAVEPOINT` if one is already running.
///
/// Returns a `#[must_use]` [`TxGuard`]: the guard must be finished explicitly,
/// otherwise dropping it rolls the transaction back (root) or marks it
/// rollback-only (nested).
///
/// Most of the time [`transactional!`](crate::transactional) or
/// [`with_transaction`](super::with_transaction) is more convenient.
///
/// # Errors
/// - [`Error::NoScope`] — the entry point is not wrapped in [`scoped`](super::scoped);
/// - [`Error::NoPool`] — neither a local nor a global pool is configured;
/// - [`Error::ScopeLost`] — debug build, context lost while a transaction is live.
pub async fn start_tx() -> StdResult<TxGuard, Error> {
    match scope::resolve()? {
        Target::Tx(state) => {
            let depth = state.depth.fetch_add(1, SeqCst) + 1;

            if let Err(e) = state.exec_raw(format!("SAVEPOINT {}", sp_name(depth))).await {
                state.depth.fetch_sub(1, SeqCst);
                return Err(e);
            }

            Ok(TxGuard::new(state, depth))
        }
        Target::Pool(pool) => begin_root(pool).await,
    }
}

async fn begin_root(pool: PgPool) -> StdResult<TxGuard, Error> {
    let tx = pool.begin().await?;

    let state = Arc::new(TxState {
        tx: Mutex::new(Some(tx)),
        depth: AtomicUsize::new(0),
        rollback_only: AtomicBool::new(false),
    });

    scope::set_tx(Arc::clone(&state))?;
    scope::tx_opened();

    Ok(TxGuard::new(state, 0))
}

// -------------------------------------------------------------- executors

/// A sqlx executor that honours the current context.
///
/// Resolves as: active transaction -> task-local pool -> global pool.
///
/// ```ignore
/// sqlx::query_as!(User, "select * from users where id = $1", id)
///     .fetch_one(Db)
///     .await?;
/// ```
///
/// Inside a transaction, queries through `Db` are serialized: a transaction is
/// a single physical connection.
#[derive(Debug, Clone, Copy)]
pub struct Db;

/// An executor that always takes a **separate connection from the pool**,
/// bypassing the transaction.
///
/// This is not "the same connection minus the transaction": it cannot see
/// uncommitted data and it can block on row locks held by your own
/// transaction. See the module docs for details.
///
/// ```ignore
/// // survives a rollback of the main transaction
/// sqlx::query!("insert into audit_log(msg) values ($1)", msg)
///     .execute(BypassTx)
///     .await?;
/// ```
#[derive(Debug, Clone, Copy)]
pub struct BypassTx;

impl<'c> Executor<'c> for Db {
    type Database = Postgres;

    fn fetch_many<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxStream<'e, StdResult<Either<PgQueryResult, PgRow>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        // The lock is held for the whole lifetime of the stream. A query
        // issued inside `while let Some(row) = stream.try_next()` will hit
        // LOCK_TIMEOUT instead of hanging forever.
        Box::pin(async_stream::try_stream! {
            match scope::resolve()? {
                Target::Tx(state) => {
                    let mut guard = state.lock().await?;
                    let tx = guard.as_mut().expect("checked in lock()");

                    let mut stream = (&mut **tx).fetch_many(query);
                    while let Some(v) = stream.try_next().await? {
                        yield v;
                    }
                }
                Target::Pool(pool) => {
                    let mut stream = (&pool).fetch_many(query);
                    while let Some(v) = stream.try_next().await? {
                        yield v;
                    }
                }
            }
        })
    }

    fn fetch_optional<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, StdResult<Option<PgRow>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        Box::pin(async move {
            match scope::resolve()? {
                Target::Tx(state) => {
                    let mut guard = state.lock().await?;
                    let tx = guard.as_mut().expect("checked in lock()");
                    (&mut **tx).fetch_optional(query).await
                }
                Target::Pool(pool) => (&pool).fetch_optional(query).await,
            }
        })
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [PgTypeInfo],
    ) -> BoxFuture<'e, StdResult<PgStatement, sqlx::Error>>
    where
        'c: 'e,
    {
        Box::pin(async move {
            match scope::resolve()? {
                Target::Tx(state) => {
                    let mut guard = state.lock().await?;
                    let tx = guard.as_mut().expect("checked in lock()");
                    (&mut **tx).prepare_with(sql, parameters).await
                }
                Target::Pool(pool) => (&pool).prepare_with(sql, parameters).await,
            }
        })
    }

    #[cfg(feature = "offline")]
    fn describe<'e>(
        self,
        sql: SqlStr,
    ) -> BoxFuture<'e, StdResult<sqlx::Describe<Postgres>, sqlx::Error>>
    where
        'c: 'e,
    {
        Box::pin(async move {
            match scope::resolve()? {
                Target::Tx(state) => {
                    let mut guard = state.lock().await?;
                    let tx = guard.as_mut().expect("checked in lock()");
                    (&mut **tx).describe(sql).await
                }
                Target::Pool(pool) => (&pool).describe(sql).await,
            }
        })
    }
}

impl<'c> Executor<'c> for BypassTx {
    type Database = Postgres;

    fn fetch_many<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxStream<'e, StdResult<Either<PgQueryResult, PgRow>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        Box::pin(async_stream::try_stream! {
            let pool = scope::resolve_bypass()?;

            let mut stream = (&pool).fetch_many(query);
            while let Some(v) = stream.try_next().await? {
                yield v;
            }
        })
    }

    fn fetch_optional<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, StdResult<Option<PgRow>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        Box::pin(async move {
            let pool = scope::resolve_bypass()?;
            (&pool).fetch_optional(query).await
        })
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [PgTypeInfo],
    ) -> BoxFuture<'e, StdResult<PgStatement, sqlx::Error>>
    where
        'c: 'e,
    {
        Box::pin(async move {
            let pool = scope::resolve_bypass()?;
            (&pool).prepare_with(sql, parameters).await
        })
    }

    #[cfg(feature = "offline")]
    fn describe<'e>(
        self,
        sql: SqlStr,
    ) -> BoxFuture<'e, StdResult<sqlx::Describe<Postgres>, sqlx::Error>>
    where
        'c: 'e,
    {
        Box::pin(async move {
            let pool = scope::resolve_bypass()?;
            (&pool).describe(sql).await
        })
    }
}

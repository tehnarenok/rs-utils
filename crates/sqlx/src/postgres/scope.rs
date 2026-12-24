use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, OnceLock};

use sqlx::PgPool;

use super::tx::TxState;
use crate::error::{Error, Result};

/// Two orthogonal facts: which pool this task uses, and whether a transaction
/// is currently running.
///
/// This is a struct rather than an enum on purpose: `commit()` clears only
/// `tx` and leaves the task-local pool in place, so a pool set once per
/// request survives every transaction inside it.
#[derive(Clone, Default)]
pub(super) struct Scope {
    pub(super) tx: Option<Arc<TxState>>,
    pub(super) pool: Option<PgPool>,
}

static GLOBAL: OnceLock<PgPool> = OnceLock::new();

/// Number of live root transactions in the process. Diagnostics only: used to
/// detect a lost scope in debug builds.
static LIVE_TX: AtomicUsize = AtomicUsize::new(0);

tokio::task_local! {
    static SCOPE: RefCell<Scope>;
}

/// Where a query should go.
pub(super) enum Target {
    Tx(Arc<TxState>),
    Pool(PgPool),
}

// ----------------------------------------------------------------- entry

/// Sets the global pool — the fallback used when there is neither a
/// transaction nor a task-local pool.
///
/// Call once at application startup.
///
/// # Errors
/// [`Error::GlobalAlreadySet`] on a second call.
pub fn init_global(pool: PgPool) -> Result<()> {
    GLOBAL.set(pool).map_err(|_| Error::GlobalAlreadySet)
}

/// Creates a db scope for the task. Required by [`start_tx`](super::start_tx).
///
/// Install it at the entry point: an HTTP middleware, a worker body, the start
/// of a test. A nested call creates an independent scope and hides the outer
/// transaction, so wrap exactly once.
///
/// ```no_run
/// # async fn handler() {}
/// # async fn f() {
/// sqlx_utils::postgres::scoped(handler()).await;
/// # }
/// ```
pub async fn scoped<F: Future>(fut: F) -> F::Output {
    SCOPE.scope(RefCell::new(Scope::default()), fut).await
}

/// [`scoped`] with the task pool set up front. Handy in `#[sqlx::test]`.
pub async fn scoped_with_pool<F: Future>(pool: PgPool, fut: F) -> F::Output {
    let scope = Scope {
        tx: None,
        pool: Some(pool),
    };
    SCOPE.scope(RefCell::new(scope), fut).await
}

/// Overrides the pool for the current task: a shard, a tenant, a read replica.
///
/// Takes precedence over the global pool but not over an active transaction.
/// It survives transactions: after `commit()` the next query picks it up
/// again. It does not affect an already-open transaction, which keeps running
/// on its own connection.
///
/// # Errors
/// [`Error::NoScope`] when called outside [`scoped`].
pub fn set_local_pool(pool: PgPool) -> Result<()> {
    SCOPE
        .try_with(|s| s.borrow_mut().pool = Some(pool))
        .map_err(|_| Error::NoScope)
}

// ----------------------------------------------------------------- reads
//
// Everything below is synchronous: no `borrow()` ever crosses an `.await`,
// which is what keeps the `RefCell` sound and the futures `Send`.

fn current() -> Option<Scope> {
    SCOPE.try_with(|s| s.borrow().clone()).ok()
}

fn pool_of(cur: Option<&Scope>) -> Result<PgPool> {
    cur.and_then(|s| s.pool.clone())
        .or_else(|| GLOBAL.get().cloned())
        .ok_or(Error::NoPool)
}

/// Executor resolution: transaction -> task pool -> global pool.
pub(super) fn resolve() -> Result<Target> {
    let cur = current();

    if let Some(st) = cur.as_ref().and_then(|s| s.tx.clone()) {
        return Ok(Target::Tx(st));
    }

    // No scope at all while a transaction is live in this process: almost
    // certainly a context lost to `spawn`. It can false-positive when
    // unrelated queries run outside a transaction, hence debug builds only.
    if cfg!(debug_assertions) && cur.is_none() && LIVE_TX.load(SeqCst) > 0 {
        return Err(Error::ScopeLost);
    }

    Ok(Target::Pool(pool_of(cur.as_ref())?))
}

/// Always a separate connection from the pool, bypassing the transaction.
pub(super) fn resolve_bypass() -> Result<PgPool> {
    pool_of(current().as_ref())
}

// --------------------------------------------------- slot mutation (tx/guard)

pub(super) fn set_tx(st: Arc<TxState>) -> Result<()> {
    SCOPE
        .try_with(|s| {
            let mut b = s.borrow_mut();
            if b.tx.is_some() {
                return Err(Error::TxAlreadyActive);
            }
            b.tx = Some(st);
            Ok(())
        })
        .map_err(|_| Error::NoScope)?
}

pub(super) fn clear_tx() {
    let _ = SCOPE.try_with(|s| s.borrow_mut().tx = None);
}

pub(super) fn tx_opened() {
    LIVE_TX.fetch_add(1, SeqCst);
}

pub(super) fn tx_closed() {
    LIVE_TX.fetch_sub(1, SeqCst);
}

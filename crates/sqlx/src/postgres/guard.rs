use std::result::Result as StdResult;
use std::sync::Arc;
use std::sync::atomic::Ordering::SeqCst;

use super::scope;
use super::tx::{TxState, sp_name};
use crate::error::Error;

/// RAII ownership of a transaction or a savepoint.
///
/// It is finished in exactly one of these ways:
///
/// | Way | Root (`depth == 0`) | Nested |
/// |---|---|---|
/// | [`commit`](TxGuard::commit) | `COMMIT` | `RELEASE SAVEPOINT` |
/// | [`rollback`](TxGuard::rollback) | `ROLLBACK` | `ROLLBACK TO SAVEPOINT`, outer survives |
/// | drop | `ROLLBACK` | marks the whole transaction rollback-only |
///
/// Dropping a nested guard poisons the entire transaction, because `Drop`
/// cannot `await` and therefore cannot send `ROLLBACK TO SAVEPOINT`. That is
/// the fallback, not the normal path:
/// [`with_transaction`](super::with_transaction) and
/// [`transactional!`](crate::transactional) call `rollback()` explicitly on
/// error, so a nested failure handled further out leaves the outer transaction
/// alive and committable.
#[must_use = "the transaction is rolled back on drop; call .commit()"]
pub struct TxGuard {
    state: Arc<TxState>,
    /// 0 = root, > 0 = savepoint at that depth.
    depth: usize,
    /// Set only once this guard's slot has been released. Deliberately *not*
    /// set before the awaits in `commit`/`rollback`: if one of those futures
    /// is cancelled, `self` is dropped and `Drop` still has to clean up.
    done: bool,
}

impl TxGuard {
    pub(super) fn new(state: Arc<TxState>, depth: usize) -> Self {
        Self {
            state,
            depth,
            done: false,
        }
    }

    /// `true` if this is a savepoint inside an already-running transaction.
    pub fn is_nested(&self) -> bool {
        self.depth > 0
    }

    /// Forbids committing the whole transaction without finishing this guard.
    ///
    /// For the "business logic decided to roll back, but we do not want to
    /// return an error" case. The root `commit()` will return
    /// [`Error::RollbackOnly`].
    pub fn set_rollback_only(&self) {
        self.state.rollback_only.store(true, SeqCst);
    }

    pub fn is_rollback_only(&self) -> bool {
        self.state.rollback_only.load(SeqCst)
    }

    /// Releases this guard's slot. Idempotent, synchronous, and safe to call
    /// from `Drop` — it is the single place that gives the slot back, so a
    /// cancelled `commit` and a normal one end in exactly the same state.
    fn release(&mut self) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }

        if self.depth == 0 {
            scope::clear_tx();
            scope::tx_closed();
        } else {
            self.state.depth.fetch_sub(1, SeqCst);
        }
    }

    /// Savepoint names are derived from the depth, so finishing guards out of
    /// order would release somebody else's savepoint.
    fn check_lifo(&self) -> StdResult<(), Error> {
        if self.state.depth.load(SeqCst) != self.depth {
            self.set_rollback_only();
            return Err(Error::NestingOutOfOrder);
        }
        Ok(())
    }

    /// Commits: the root sends `COMMIT`, a nested guard sends
    /// `RELEASE SAVEPOINT`.
    ///
    /// # Errors
    /// - [`Error::TxAborted`] — a statement failed earlier and its error was
    ///   swallowed, so Postgres would turn this `COMMIT` into a silent
    ///   rollback. Nothing is saved and you are told so.
    /// - [`Error::RollbackOnly`] — the transaction was poisoned by a dropped
    ///   nested guard. The root is rolled back; nothing is saved.
    pub async fn commit(mut self) -> StdResult<(), Error> {
        let res = self.commit_inner().await;
        self.release();
        res
    }

    async fn commit_inner(&mut self) -> StdResult<(), Error> {
        if self.depth > 0 {
            if self.is_rollback_only() {
                return Err(Error::RollbackOnly);
            }
            self.check_lifo()?;

            // If the transaction is aborted, RELEASE SAVEPOINT fails with
            // 25P02 on its own, so a nested commit needs no separate probe.
            return match self
                .state
                .exec_raw(format!("RELEASE SAVEPOINT {}", sp_name(self.depth)))
                .await
            {
                Ok(()) => Ok(()),
                Err(e) => {
                    // the savepoint state is now unknown; never let the root commit
                    self.set_rollback_only();
                    Err(e)
                }
            };
        }

        // root
        if self.is_rollback_only() {
            let tx = self.state.take().await?;
            tx.rollback().await?;
            return Err(Error::RollbackOnly);
        }

        // Ask before committing: Postgres would answer COMMIT on an aborted
        // transaction with a plain ROLLBACK and no error at all.
        if let Err(e) = self.state.probe().await {
            if let Ok(tx) = self.state.take().await {
                let _ = tx.rollback().await;
            }
            return Err(e);
        }

        let tx = self.state.take().await?;
        tx.commit().await.map_err(Error::Sqlx)
    }

    /// A deliberate rollback.
    ///
    /// For a nested guard this is `ROLLBACK TO SAVEPOINT`: the outer
    /// transaction keeps working and can still be committed. It also clears an
    /// aborted state, which is what lets the outer transaction carry on after
    /// a failed nested block. That is exactly what distinguishes an explicit
    /// rollback from a drop.
    ///
    /// If the rollback itself fails the transaction is poisoned, so the root
    /// can never commit half-rolled-back work.
    pub async fn rollback(mut self) -> StdResult<(), Error> {
        let res = self.rollback_inner().await;
        self.release();
        res
    }

    async fn rollback_inner(&mut self) -> StdResult<(), Error> {
        if self.depth > 0 {
            self.check_lifo()?;

            let sp = sp_name(self.depth);

            // one round trip: raw_sql accepts several statements separated by `;`
            return match self
                .state
                .exec_raw(format!(
                    "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp}"
                ))
                .await
            {
                Ok(()) => Ok(()),
                Err(e) => {
                    self.set_rollback_only();
                    Err(e)
                }
            };
        }

        let tx = self.state.take().await?;
        tx.rollback().await.map_err(Error::Sqlx)
    }
}

impl std::fmt::Debug for TxGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TxGuard")
            .field("depth", &self.depth)
            .field("done", &self.done)
            .field("rollback_only", &self.is_rollback_only())
            .finish()
    }
}

impl Drop for TxGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }

        // An early `?`, a panic, or a cancelled `commit`/`rollback` future.
        // `Drop` cannot `await`, so ROLLBACK TO SAVEPOINT is impossible to
        // send; the only correct option left is to poison the whole
        // transaction, so the root does not commit changes the inner layer
        // believed were rolled back.
        self.set_rollback_only();

        if self.depth == 0 {
            self.state.try_drop_tx();
        }

        self.release();
    }
}

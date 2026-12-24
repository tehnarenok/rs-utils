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
/// cannot `await` and therefore cannot send `ROLLBACK TO SAVEPOINT`. Call
/// [`rollback`](TxGuard::rollback) explicitly when a partial rollback is what
/// you actually want.
#[must_use = "the transaction is rolled back on drop; call .commit()"]
pub struct TxGuard {
    state: Arc<TxState>,
    /// 0 = root, > 0 = savepoint at that depth.
    depth: usize,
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

    /// Commits: the root sends `COMMIT`, a nested guard sends
    /// `RELEASE SAVEPOINT`.
    ///
    /// # Errors
    /// [`Error::RollbackOnly`] if the transaction was poisoned by a dropped
    /// nested guard. The root is rolled back in that case — nothing is saved.
    pub async fn commit(mut self) -> StdResult<(), Error> {
        self.done = true;

        if self.depth > 0 {
            let res = if self.is_rollback_only() {
                Err(Error::RollbackOnly)
            } else {
                self.state
                    .exec_raw(format!("RELEASE SAVEPOINT {}", sp_name(self.depth)))
                    .await
            };

            self.state.depth.fetch_sub(1, SeqCst);
            return res;
        }

        // root
        let tx = self.state.take().await?;

        let res = if self.is_rollback_only() {
            // a nested block was dropped without committing: must not commit
            tx.rollback().await?;
            Err(Error::RollbackOnly)
        } else {
            tx.commit().await.map_err(Error::Sqlx)
        };

        scope::clear_tx();
        scope::tx_closed();

        res
    }

    /// A deliberate rollback.
    ///
    /// For a nested guard this is `ROLLBACK TO SAVEPOINT`: the outer
    /// transaction keeps working and can still be committed. That is exactly
    /// what distinguishes an explicit rollback from a drop.
    pub async fn rollback(mut self) -> StdResult<(), Error> {
        self.done = true;

        if self.depth > 0 {
            let sp = sp_name(self.depth);

            // one round trip: raw_sql accepts several statements separated by `;`
            let res = self
                .state
                .exec_raw(format!(
                    "ROLLBACK TO SAVEPOINT {sp}; RELEASE SAVEPOINT {sp}"
                ))
                .await;

            self.state.depth.fetch_sub(1, SeqCst);
            return res;
        }

        let tx = self.state.take().await?;
        tx.rollback().await?;

        scope::clear_tx();
        scope::tx_closed();

        Ok(())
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

        // An early `?`, a panic or a cancelled task. `Drop` cannot `await`, so
        // ROLLBACK TO SAVEPOINT is impossible to send; the only correct option
        // left is to poison the whole transaction, so the root does not commit
        // changes the inner layer believed were rolled back.
        self.state.rollback_only.store(true, SeqCst);

        if self.depth == 0 {
            self.state.try_drop_tx();
            scope::clear_tx();
            scope::tx_closed();
        } else {
            self.state.depth.fetch_sub(1, SeqCst);
        }
    }
}

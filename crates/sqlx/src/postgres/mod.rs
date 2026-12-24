//! Ambient transactions for sqlx + PostgreSQL.
//!
//! Lets you run queries without threading `&mut Transaction` or `&PgPool`
//! through every layer of the application. The current executor lives in a
//! task-local and is resolved automatically:
//!
//! ```text
//! active transaction -> task-local pool -> global pool
//! ```
//!
//! # Quick start
//!
//! ```no_run
//! # use sqlx::PgPool;
//! # use sqlx_utils::postgres::{self, Db};
//! # #[derive(sqlx::FromRow)] struct User { id: i64 }
//! # async fn example(pool: PgPool) -> Result<(), Box<dyn std::error::Error>> {
//! // 1. Once at application startup
//! postgres::init_global(pool)?;
//!
//! // 2. Once at the entry point (middleware, worker, test)
//! postgres::scoped(async {
//!     // 3. Inside: just `Db`, no pool or transaction in sight
//!     let user = sqlx::query_as::<_, User>("select * from users where id = $1")
//!         .bind(1_i64)
//!         .fetch_one(Db)
//!         .await?;
//!     Ok::<_, sqlx::Error>(user)
//! })
//! .await?;
//! # Ok(()) }
//! ```
//!
//! Without the [`scoped`] wrapper [`start_tx`] returns [`Error::NoScope`].
//! Plain queries through [`Db`] still work — they fall back to the global pool.
//!
//! # Transactions
//!
//! The usual way is the [`transactional!`](crate::transactional) macro: it
//! commits on `Ok` and rolls back on `Err` or any early exit.
//!
//! ```ignore
//! async fn transfer(from: i64, to: i64, amount: i64) -> Result<(), AppError> {
//!     transactional!({
//!         withdraw(from, amount).await?;   // an error here
//!         deposit(to, amount).await?;      // rolls this back too
//!         Ok(())
//!     })
//! }
//! ```
//!
//! The same thing as a function, when a block is awkward:
//! [`with_transaction`]`(async { ... }).await`.
//!
//! Manual control:
//!
//! ```ignore
//! let tx = postgres::start_tx().await?;
//! do_work().await?;      // early exit => Drop => rollback
//! tx.commit().await?;
//! ```
//!
//! [`TxGuard`] is `#[must_use]`, so a forgotten guard is a compiler warning
//! rather than a silent rollback at runtime.
//!
//! # Nested transactions
//!
//! A nested [`start_tx`] does not open a new transaction — it issues a
//! `SAVEPOINT` inside the existing one. Only the root call commits.
//!
//! How a nested block ends matters:
//!
//! | How the nested guard ended | What happens |
//! |---|---|
//! | `commit()` | `RELEASE SAVEPOINT`, changes stay in the outer transaction |
//! | `rollback()` — what [`transactional!`](crate::transactional) does on `Err` | `ROLLBACK TO SAVEPOINT`, the outer transaction **lives on** |
//! | dropped without either (panic, cancellation, a hand-rolled guard and `?`) | the whole transaction is marked rollback-only |
//!
//! So an error inside a nested `transactional!` that the caller handles does
//! **not** take the outer transaction down with it:
//!
//! ```ignore
//! transactional!({
//!     create_order().await?;
//!
//!     // the bonus is optional: its failure is rolled back to the savepoint
//!     // and the order survives
//!     let _ = transactional!({
//!         apply_bonus().await?;
//!         Ok::<_, AppError>(())
//!     });
//!
//!     ship_order().await?;
//!     Ok(())
//! })
//! ```
//!
//! `ROLLBACK TO SAVEPOINT` also clears an aborted transaction state, which is
//! what makes the outer transaction usable again after the nested failure.
//!
//! The last row of the table is a forced choice, not an oversight: `Drop`
//! cannot `await`, so sending `ROLLBACK TO SAVEPOINT` is physically
//! impossible there. The only correct alternative is to refuse to commit data
//! that the inner layer believed had been rolled back, so the root `commit()`
//! rolls everything back and returns [`Error::RollbackOnly`].
//!
//! Nesting must be lexical (LIFO), because savepoint names are derived from
//! the nesting depth. Guards finished out of order are detected and reported
//! as [`Error::NestingOutOfOrder`] rather than releasing the wrong savepoint.
//!
//! # Swallowed errors and `COMMIT`
//!
//! Postgres answers `COMMIT` on an aborted transaction with a plain
//! `ROLLBACK` command tag and no error, so a naive commit reports success
//! while saving nothing. That happens whenever a statement failed and its
//! error was discarded:
//!
//! ```ignore
//! let tx = start_tx().await?;
//! insert_user().await?;
//! let _ = insert_audit().await;   // fails, error swallowed
//! tx.commit().await?;             // would silently save nothing
//! ```
//!
//! [`TxGuard::commit`] probes the connection before committing and returns
//! [`Error::TxAborted`] in that case, so the failure is loud. The probe costs
//! one round trip per root commit, which is noise next to `COMMIT`'s own
//! fsync.
//!
//! # Cancellation
//!
//! A cancelled `commit()` (a `timeout`, a losing `select!` branch) drops the
//! guard mid-flight. The guard releases its slot from `Drop` in exactly the
//! same way it would on the normal path, so the scope is left clean: the
//! transaction is rolled back and the next [`start_tx`] in that task starts
//! fresh instead of writing into a dead transaction.
//!
//! # `tokio::spawn` loses the context
//!
//! Task-locals are **not inherited** by spawned tasks. Inside `tokio::spawn`
//! there is no context, and the query goes to the global pool, outside the
//! transaction.
//!
//! ```ignore
//! transactional!({
//!     sqlx::query("insert into a ...").execute(Db).await?;
//!
//!     tokio::spawn(async {
//!         // OUTSIDE the transaction: another connection, unaffected by rollback
//!         sqlx::query("insert into b ...").execute(Db).await
//!     });
//!
//!     Ok(())
//! })
//! ```
//!
//! It is not only explicit `spawn` calls: `spawn_blocking` does it too, as
//! does any library that spawns internally (retries, batchers, task pools).
//! Debug builds detect this case and return [`Error::ScopeLost`], but the
//! detection is heuristic and disabled in release.
//!
//! What to do instead: run concurrently in the same task — `try_join!` keeps
//! the context. If the task really is a background one, it should not be part
//! of the transaction anyway: hand it a pool explicitly via
//! [`scoped_with_pool`]. If a side effect must happen exactly on commit, use
//! an outbox table written inside the transaction plus a separate worker.
//!
//! Moving the transaction itself into a spawned task is a bad idea: it is one
//! physical connection, so the two race for `commit()`, and an error in the
//! child puts the transaction into an aborted state that the parent never
//! learns about.
//!
//! # Querying outside the transaction
//!
//! [`BypassTx`] always takes a **separate connection from the pool**. This is
//! not "the same connection minus the transaction":
//!
//! - it cannot see the current transaction's uncommitted data;
//! - it blocks on row locks held by your own transaction, up to `lock_timeout`.
//!   The classic case: the transaction ran `update users where id = 1`, then
//!   `BypassTx` tries to update the same row and waits on itself;
//! - it blocks on `acquire` when the pool is exhausted.
//!
//! Legitimate uses: an audit log that must survive a rollback, advisory locks,
//! metrics. Anything else is most likely a design mistake.
//!
//! # Streaming and deadlocks
//!
//! Inside a transaction, `fetch_many` holds the connection for the whole life
//! of the stream. A query issued inside the loop over that stream deadlocks —
//! the mutex is not reentrant:
//!
//! ```ignore
//! let mut rows = sqlx::query("select id from users").fetch(Db);
//! while let Some(row) = rows.try_next().await? {
//!     // DEADLOCK: the connection is busy with the stream
//!     sqlx::query("update ...").execute(Db).await?;
//! }
//! ```
//!
//! Instead of hanging forever it hits [`LOCK_TIMEOUT`] and returns
//! [`Error::LockTimeout`]. The fix is to collect into a `Vec` first.
//!
//! # Concurrency inside a transaction
//!
//! A transaction is a single connection, so queries through [`Db`] inside one
//! are serialized on the mutex. `try_join!` inside a transaction buys
//! notation, not parallelism.
//!
//! # Tests
//!
//! Wrap each test in its own scope; a transaction that is never committed is
//! rolled back when the guard drops:
//!
//! ```ignore
//! #[sqlx::test]
//! async fn test_something(pool: PgPool) {
//!     postgres::scoped_with_pool(pool, async {
//!         let _tx = postgres::start_tx().await.unwrap();
//!         // ... test body ...
//!         // _tx drops => rollback, database stays clean
//!     })
//!     .await;
//! }
//! ```

mod guard;
mod scope;
mod tx;

use std::time::Duration;

pub use guard::TxGuard;
pub use scope::{init_global, scoped, scoped_with_pool, set_local_pool};
pub use tx::{BypassTx, Db, start_tx};

pub use crate::error::Error;

/// How long to wait for the transaction connection before returning
/// [`Error::LockTimeout`].
///
/// Turns an indefinite hang (a query inside an open `fetch_many`) into a
/// diagnosable error.
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs a future inside a transaction: commit on `Ok`, rollback on `Err`.
///
/// A nested call issues a `SAVEPOINT`; only the outermost one commits.
/// This is what [`transactional!`](crate::transactional) is built on.
///
/// The rollback is explicit rather than a drop, which matters for nested
/// blocks: `rollback()` sends `ROLLBACK TO SAVEPOINT`, so an error caught
/// further out leaves the outer transaction alive and committable. Dropping
/// the guard instead would poison the whole transaction.
///
/// ```ignore
/// let user = with_transaction(async {
///     let id = create_user("bob").await?;
///     audit(id).await?;
///     Ok::<_, AppError>(id)
/// })
/// .await?;
/// ```
pub async fn with_transaction<T, E, Fut>(fut: Fut) -> Result<T, E>
where
    Fut: Future<Output = Result<T, E>>,
    E: From<Error>,
{
    let guard = start_tx().await.map_err(E::from)?;

    match fut.await {
        Ok(v) => {
            guard.commit().await.map_err(E::from)?;
            Ok(v)
        }
        Err(e) => {
            // If the rollback itself fails it poisons the transaction, so the
            // root can never commit half-rolled-back work. The caller's own
            // error is the more useful one of the two, so it is the one
            // returned.
            let _ = guard.rollback().await;
            Err(e)
        }
    }
}

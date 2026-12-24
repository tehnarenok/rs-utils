//! End-to-end tests against a live Postgres.
//!
//! Gated behind the `e2e` feature, so plain `cargo test` never builds them.
//!
//! The only thing needed is an empty database; the schema is created here.
//!
//! ```sh
//! createdb sqlx_utils_test
//! DATABASE_URL=postgres://localhost/sqlx_utils_test \
//!   cargo test --features e2e --test e2e -- --test-threads=1
//! ```
//!
//! `--test-threads=1` matters: the tests share one table and truncate it.

use sqlx::PgPool;
use sqlx_utils::Error;
use sqlx_utils::postgres::{self, BypassTx, Db};

async fn pool() -> PgPool {
    let url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL must be set; see the module docs for setup");

    let pool = PgPool::connect(&url).await.unwrap();

    // Owning the schema here keeps CI to "give me an empty database" and makes
    // a local run a single command.
    sqlx::raw_sql("create table if not exists t (id int primary key, note text)")
        .execute(&pool)
        .await
        .unwrap();

    pool
}

async fn reset(p: &PgPool) {
    sqlx::query("truncate t").execute(p).await.unwrap();
}

async fn count(p: &PgPool) -> i64 {
    sqlx::query_scalar("select count(*) from t")
        .fetch_one(p)
        .await
        .unwrap()
}

async fn ins(id: i32) -> Result<(), sqlx::Error> {
    sqlx::query("insert into t(id) values ($1)")
        .bind(id)
        .execute(Db)
        .await?;
    Ok(())
}

#[tokio::test]
async fn commit_persists() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();
        tx.commit().await.unwrap();
    })
    .await;

    assert_eq!(count(&p).await, 1);
}

#[tokio::test]
async fn drop_rolls_back() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();
        drop(tx);
    })
    .await;

    // give the queued rollback time to reach the connection
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(count(&p).await, 0);
}

#[tokio::test]
async fn nested_commit_keeps_both() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let root = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();

        let inner = postgres::start_tx().await.unwrap();
        assert!(inner.is_nested());
        ins(2).await.unwrap();
        inner.commit().await.unwrap();

        root.commit().await.unwrap();
    })
    .await;

    assert_eq!(count(&p).await, 2);
}

/// An explicit nested rollback undoes only the nested part; the outer
/// transaction lives on.
#[tokio::test]
async fn nested_explicit_rollback_keeps_outer() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let root = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();

        let inner = postgres::start_tx().await.unwrap();
        ins(2).await.unwrap();
        inner.rollback().await.unwrap();

        // the outer transaction is still usable
        ins(3).await.unwrap();
        root.commit().await.unwrap();
    })
    .await;

    let ids: Vec<i32> = sqlx::query_scalar("select id from t order by id")
        .fetch_all(&p)
        .await
        .unwrap();
    assert_eq!(ids, vec![1, 3]);
}

/// Dropping a nested guard poisons the whole transaction: the root refuses
/// to commit.
#[tokio::test]
async fn nested_drop_poisons_root() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let root = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();

        {
            let inner = postgres::start_tx().await.unwrap();
            ins(2).await.unwrap();
            drop(inner); // early exit
        }

        let err = root.commit().await.unwrap_err();
        assert!(matches!(err, Error::RollbackOnly), "{err:?}");
    })
    .await;

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(count(&p).await, 0, "nothing should have been saved");
}

#[tokio::test]
async fn set_rollback_only_blocks_commit() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();
        tx.set_rollback_only();

        let err = tx.commit().await.unwrap_err();
        assert!(matches!(err, Error::RollbackOnly), "{err:?}");
    })
    .await;

    assert_eq!(count(&p).await, 0);
}

/// BypassTx runs on a separate connection: it cannot see uncommitted data and
/// its own writes survive a rollback.
#[tokio::test]
async fn bypass_is_separate_connection() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();

        ins(1).await.unwrap();

        // the uncommitted row is invisible here
        let seen: i64 = sqlx::query_scalar("select count(*) from t where id = 1")
            .fetch_one(BypassTx)
            .await
            .unwrap();
        assert_eq!(seen, 0);

        // its own write (different id, so we do not hit a row lock)
        sqlx::query("insert into t(id, note) values (99, 'audit')")
            .execute(BypassTx)
            .await
            .unwrap();

        drop(tx); // roll the main transaction back
    })
    .await;

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let ids: Vec<i32> = sqlx::query_scalar("select id from t order by id")
        .fetch_all(&p)
        .await
        .unwrap();
    assert_eq!(ids, vec![99], "the BypassTx write survives the rollback");
}

/// After commit the tx slot is cleared but the task pool stays, so the next
/// query goes to the pool instead of failing.
#[tokio::test]
async fn pool_survives_commit() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();
        tx.commit().await.unwrap();

        // outside a transaction: the task pool, not the global one (there is none)
        ins(2).await.unwrap();

        // and a fresh transaction still opens
        let tx2 = postgres::start_tx().await.unwrap();
        ins(3).await.unwrap();
        tx2.commit().await.unwrap();
    })
    .await;

    assert_eq!(count(&p).await, 3);
}

/// tokio::spawn loses the context — in debug that is a ScopeLost error rather
/// than a silent write outside the transaction.
#[tokio::test]
async fn spawn_loses_scope() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();

        let h = tokio::spawn(async { ins(2).await });
        let res = h.await.unwrap();

        if cfg!(debug_assertions) {
            let e = res.unwrap_err();
            let msg = e.to_string();
            assert!(msg.contains("db scope lost"), "{msg}");
        }

        drop(tx);
    })
    .await;
}

#[tokio::test]
async fn transactional_macro_rolls_back_on_err() {
    let p = pool().await;
    reset(&p).await;

    let res: Result<(), sqlx::Error> = postgres::scoped_with_pool(p.clone(), async {
        sqlx_utils::transactional!({
            ins(1).await?;
            Err::<(), sqlx::Error>(sqlx::Error::RowNotFound)
        })
    })
    .await;

    assert!(res.is_err());
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(count(&p).await, 0);
}

#[tokio::test]
async fn transactional_macro_nested() {
    let p = pool().await;
    reset(&p).await;

    let res: Result<(), sqlx::Error> = postgres::scoped_with_pool(p.clone(), async {
        sqlx_utils::transactional!({
            ins(1).await?;
            sqlx_utils::transactional!({
                ins(2).await?;
                Ok::<(), sqlx::Error>(())
            })?;
            Ok::<(), sqlx::Error>(())
        })
    })
    .await;

    res.unwrap();
    assert_eq!(count(&p).await, 2);
}

/// A query issued inside a live stream hits the timeout instead of hanging
/// forever. Slow (LOCK_TIMEOUT), hence ignored by default.
#[tokio::test]
#[ignore = "waits for LOCK_TIMEOUT"]
async fn query_inside_stream_times_out() {
    use futures_util::TryStreamExt;

    let p = pool().await;
    reset(&p).await;
    sqlx::query("insert into t(id) values (1), (2)")
        .execute(&p)
        .await
        .unwrap();

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();

        let mut rows = sqlx::query("select id from t").fetch(Db);
        let _first = rows.try_next().await.unwrap();

        let err = ins(3).await.unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");

        drop(rows);
        drop(tx);
    })
    .await;
}

// ---------------------------------------------------------------------------
// Regressions
// ---------------------------------------------------------------------------

/// Postgres turns COMMIT on an aborted transaction into a silent ROLLBACK,
/// so a swallowed statement error must not produce `Ok` from `commit()`.
#[tokio::test]
async fn swallowed_error_fails_commit() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();

        ins(1).await.unwrap();
        let _ = ins(1).await; // duplicate key, error discarded

        let err = tx.commit().await.unwrap_err();
        assert!(matches!(err, Error::TxAborted), "{err:?}");
    })
    .await;

    assert_eq!(count(&p).await, 0, "nothing was saved, and we were told");
}

/// An error inside a nested `transactional!` that the caller handles must not
/// take the outer transaction down: the nested block rolls back to its
/// savepoint, which also clears the aborted state.
#[tokio::test]
async fn nested_error_handled_outside_keeps_root() {
    let p = pool().await;
    reset(&p).await;

    let res: Result<(), sqlx::Error> = postgres::scoped_with_pool(p.clone(), async {
        sqlx_utils::transactional!({
            ins(1).await?;

            let inner: Result<(), sqlx::Error> = sqlx_utils::transactional!({
                ins(1).await?; // duplicate key
                Ok::<(), sqlx::Error>(())
            });
            assert!(inner.is_err(), "the nested block must fail");

            // the outer transaction is still usable
            ins(2).await?;
            Ok::<(), sqlx::Error>(())
        })
    })
    .await;

    res.expect("root must commit");

    let ids: Vec<i32> = sqlx::query_scalar("select id from t order by id")
        .fetch_all(&p)
        .await
        .unwrap();
    assert_eq!(ids, vec![1, 2]);
}

/// A cancelled commit must leave the scope clean: the slot released, the
/// transaction rolled back, and the next start_tx working normally.
#[tokio::test]
async fn cancelled_commit_clears_scope() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let tx = postgres::start_tx().await.unwrap();
        ins(1).await.unwrap();

        // Cancel the commit while it is in flight: poll once, so the body
        // really starts and blocks on a round trip, then drop it. A `timeout`
        // would be racy — the commit can finish inside the first poll.
        let mut fut = Box::pin(tx.commit());
        assert!(
            futures_util::poll!(&mut fut).is_pending(),
            "expected the commit to block on a round trip"
        );
        drop(fut);

        // the scope must be usable again, not stuck on the dead transaction
        let tx2 = postgres::start_tx().await.unwrap();
        ins(2).await.unwrap();
        tx2.commit().await.unwrap();
    })
    .await;

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let ids: Vec<i32> = sqlx::query_scalar("select id from t order by id")
        .fetch_all(&p)
        .await
        .unwrap();
    assert_eq!(ids, vec![2], "the cancelled transaction was rolled back");

    // and the live-transaction counter was released: a query with no scope at
    // all must reach the global pool instead of reporting ScopeLost
    let _ = postgres::init_global(p.clone());
    ins(3).await.expect("no stale live-transaction counter");
}

/// Guards finished out of order must be refused, not silently release the
/// wrong savepoint.
#[tokio::test]
async fn out_of_order_nesting_is_refused() {
    let p = pool().await;
    reset(&p).await;

    postgres::scoped_with_pool(p.clone(), async {
        let root = postgres::start_tx().await.unwrap();

        let first = postgres::start_tx().await.unwrap();
        let second = postgres::start_tx().await.unwrap();

        // finishing the outer nested guard first is out of order
        let err = first.commit().await.unwrap_err();
        assert!(matches!(err, Error::NestingOutOfOrder), "{err:?}");

        drop(second);
        drop(root);
    })
    .await;
}

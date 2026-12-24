//! Unit and compile-time tests. No database required.
//!
//! Most of the value here is in what compiles: the `Executor` bounds on
//! realistic call sites and the `Send`-ness of the resulting futures.
//! Behaviour against a live Postgres is covered by tests/e2e.rs.

use futures_util::TryStreamExt;
use sqlx::{PgExecutor, PgPool};
use sqlx_utils::postgres::{self, BypassTx, Db, TxGuard, with_transaction};
use sqlx_utils::transactional;

#[derive(Debug)]
struct AppError(#[allow(dead_code)] sqlx_utils::Error);

impl From<sqlx_utils::Error> for AppError {
    fn from(e: sqlx_utils::Error) -> Self {
        Self(e)
    }
}

impl From<sqlx::Error> for AppError {
    fn from(e: sqlx::Error) -> Self {
        Self(e.into())
    }
}

#[derive(sqlx::FromRow)]
struct User {
    #[allow(dead_code)]
    id: i64,
}

fn is_send<T: Send>(_: &T) {}

// --- Db as an executor in every usual shape ------------------------------

#[allow(dead_code)]
async fn uses_db() -> Result<(), sqlx::Error> {
    sqlx::query("select 1").execute(Db).await?;

    let _: Option<User> = sqlx::query_as::<_, User>("select id from users where id = $1")
        .bind(1_i64)
        .fetch_optional(Db)
        .await?;

    let _: i64 = sqlx::query_scalar("select count(*) from users")
        .fetch_one(Db)
        .await?;

    let _: Vec<User> = sqlx::query_as::<_, User>("select id from users")
        .fetch_all(Db)
        .await?;

    // streaming
    let mut rows = sqlx::query("select id from users").fetch(Db);
    while let Some(_row) = rows.try_next().await? {}

    Ok(())
}

#[allow(dead_code)]
async fn uses_bypass() -> Result<(), sqlx::Error> {
    sqlx::query("insert into audit_log(msg) values ($1)")
        .bind("hi")
        .execute(BypassTx)
        .await?;
    Ok(())
}

/// `Db` must satisfy a generic `impl PgExecutor` bound, so layers written in
/// the explicit style keep accepting it unchanged.
#[allow(dead_code)]
async fn generic_layer(db: impl PgExecutor<'_>) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("select 1").fetch_one(db).await
}

#[allow(dead_code)]
async fn calls_generic_layer() -> Result<(), sqlx::Error> {
    let _ = generic_layer(Db).await?;
    let _ = generic_layer(BypassTx).await?;
    Ok(())
}

// --- Transactions --------------------------------------------------------

#[allow(dead_code)]
async fn manual_tx() -> Result<(), AppError> {
    let tx: TxGuard = postgres::start_tx().await?;
    sqlx::query("select 1").execute(Db).await?;
    tx.commit().await?;
    Ok(())
}

#[allow(dead_code)]
async fn nested_explicit_rollback() -> Result<(), AppError> {
    let root = postgres::start_tx().await?;

    let inner = postgres::start_tx().await?;
    assert!(inner.is_nested());
    inner.rollback().await?; // the outer transaction survives

    root.commit().await?;
    Ok(())
}

#[allow(dead_code)]
async fn via_macro() -> Result<i64, AppError> {
    transactional!({
        let id: i64 = sqlx::query_scalar("insert into users default values returning id")
            .fetch_one(Db)
            .await?;

        // nested call becomes a savepoint
        transactional!({
            sqlx::query("update users set touched = true where id = $1")
                .bind(id)
                .execute(Db)
                .await?;
            Ok::<_, AppError>(())
        })?;

        Ok(id)
    })
}

#[allow(dead_code)]
async fn via_fn() -> Result<i64, AppError> {
    with_transaction(async {
        let id: i64 = sqlx::query_scalar("select 1").fetch_one(Db).await?;
        Ok::<_, AppError>(id)
    })
    .await
}

// --- Send: without this nothing can be spawned in axum/tonic -------------

#[allow(dead_code)]
fn futures_are_send(pool: PgPool) {
    is_send(&uses_db());
    is_send(&uses_bypass());
    is_send(&manual_tx());
    is_send(&via_macro());
    is_send(&via_fn());
    is_send(&postgres::scoped(uses_db()));
    is_send(&postgres::scoped_with_pool(pool, uses_db()));

    // the stream has to be Send as well
    let stream = sqlx::query("select 1").fetch(Db);
    is_send(&stream);
}

// --- Outside a scope we return an error, never panic ---------------------

#[tokio::test]
async fn start_tx_without_scope_errors() {
    let err = postgres::start_tx().await.unwrap_err();
    // No scope and no global pool -> NoPool. ScopeLost cannot fire here,
    // there are no live transactions.
    assert!(matches!(err, sqlx_utils::Error::NoPool), "{err:?}");
}

#[tokio::test]
async fn set_local_pool_without_scope_errors() {
    let pool = PgPool::connect_lazy("postgres://user:pass@localhost/db").unwrap();
    let err = postgres::set_local_pool(pool).unwrap_err();
    assert!(matches!(err, sqlx_utils::Error::NoScope), "{err:?}");
}

#[tokio::test]
async fn error_downcasts_from_sqlx_error() {
    let e: sqlx::Error = sqlx_utils::Error::NoScope.into();
    match e {
        sqlx::Error::Configuration(b) => {
            assert!(b.downcast_ref::<sqlx_utils::Error>().is_some());
        }
        other => panic!("expected Configuration, got {other:?}"),
    }
}

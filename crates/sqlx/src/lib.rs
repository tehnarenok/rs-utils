//! Utilities on top of sqlx.
//!
//! For now there is a single module, [`postgres`], providing ambient
//! transactions: queries run through the [`postgres::Db`] executor, which
//! finds the current transaction or pool by itself, so neither has to be
//! threaded through every signature.
//!
//! All usage documentation lives in the [`postgres`] module docs.

mod error;

#[cfg(feature = "postgres")]
pub mod postgres;

pub use error::{Error, Result};

/// Runs a block inside a transaction: commit on `Ok`, rollback on `Err`.
///
/// A nested call issues a `SAVEPOINT` inside the existing transaction; only
/// the outermost one commits.
///
/// The block must evaluate to a `Result`, and the caller's error type must
/// implement `From<`[`Error`]`>`.
///
/// ```ignore
/// async fn create_user(name: &str) -> Result<i64, AppError> {
///     transactional!({
///         let id: i64 = sqlx::query_scalar("insert into users(name) values ($1) returning id")
///             .bind(name)
///             .fetch_one(Db)
///             .await?;
///
///         audit(id).await?;   // an error here rolls the insert back
///
///         Ok(id)
///     })
/// }
/// ```
#[cfg(feature = "postgres")]
#[macro_export]
macro_rules! transactional {
    ($body:block) => {
        $crate::postgres::with_transaction(async move $body).await
    };
}

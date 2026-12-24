use std::fmt;

/// Errors of the ambient-transaction utility.
///
/// Inside `impl Executor` these are wrapped into [`sqlx::Error::Configuration`],
/// so they can be recovered from a `sqlx::Error` via `downcast_ref` and told
/// apart from a real database failure:
///
/// ```ignore
/// match err {
///     sqlx::Error::Configuration(e) => {
///         if let Some(e) = e.downcast_ref::<sqlx_utils::Error>() { /* ours */ }
///     }
///     _ => { /* database */ }
/// }
/// ```
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Entry point was not wrapped in `scoped()`.
    NoScope,
    /// Neither a task-local pool nor a global one is set.
    NoPool,
    /// `init_global` called more than once.
    GlobalAlreadySet,
    /// The transaction was accessed after `commit`/`rollback`.
    TxFinished,
    /// A nested block was dropped without committing, so committing the whole
    /// transaction is forbidden.
    RollbackOnly,
    /// The transaction is in a failed state: a statement errored and the error
    /// was swallowed instead of propagated. Postgres answers `COMMIT` on such a
    /// transaction with a plain `ROLLBACK` and no error, so this is reported
    /// instead of a success that saved nothing.
    TxAborted,
    /// Nested guards were finished out of order. Savepoint names are derived
    /// from the nesting depth, so releasing them out of order would target the
    /// wrong savepoint; the transaction is poisoned instead.
    NestingOutOfOrder,
    /// The transaction connection stayed busy longer than `LOCK_TIMEOUT`.
    /// Usually a query issued inside a still-open `fetch_many` stream.
    LockTimeout,
    /// The scope was lost while a transaction is live. Almost always
    /// `tokio::spawn`. Detected heuristically, debug builds only.
    ScopeLost,
    /// `start_tx` called on a scope that already holds an unfinished transaction.
    TxAlreadyActive,
    Sqlx(sqlx::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoScope => write!(f, "db scope is not set: wrap the entry point in scoped()"),
            Self::NoPool => write!(f, "neither a local nor a global pool is configured"),
            Self::GlobalAlreadySet => write!(f, "the global pool is already initialized"),
            Self::TxFinished => write!(f, "the transaction is already finished"),
            Self::RollbackOnly => write!(f, "the transaction is marked rollback-only"),
            Self::TxAborted => write!(
                f,
                "the transaction is aborted and cannot be committed: \
                 an earlier statement failed and its error was swallowed"
            ),
            Self::NestingOutOfOrder => write!(
                f,
                "nested transaction guards were finished out of order (LIFO expected)"
            ),
            Self::LockTimeout => write!(
                f,
                "timed out waiting for the transaction connection: \
                 a query issued inside an open fetch_many stream?"
            ),
            Self::ScopeLost => write!(
                f,
                "db scope lost while a transaction is live (tokio::spawn?)"
            ),
            Self::TxAlreadyActive => write!(f, "a transaction is already active in this scope"),
            Self::Sqlx(e) => write!(f, "sqlx: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlx(e) => Some(e),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        Self::Sqlx(e)
    }
}

/// Back into `sqlx::Error` — required inside `impl Executor`, whose methods
/// must return exactly that type.
impl From<Error> for sqlx::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::Sqlx(e) => e,
            other => sqlx::Error::Configuration(Box::new(other)),
        }
    }
}

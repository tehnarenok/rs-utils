# sqlx-utils

Ambient transactions for sqlx + PostgreSQL: queries run through the `Db`
executor, which finds the current transaction or pool by itself, so neither
`&mut Transaction` nor `&PgPool` has to be threaded through every layer.

```rust
postgres::init_global(pool)?;                 // once at startup

postgres::scoped(async {                      // once at the entry point
    transactional!({
        let id = create_user("bob").await?;   // inside: just Db
        audit(id).await?;
        Ok(id)
    })
})
.await
```

Executor resolution: `active transaction -> task-local pool -> global pool`.

Full documentation lives in the rustdoc of the `postgres` module
(`cargo doc --open`).

## Limitations

1. **`tokio::spawn` loses the context.** Task-locals are not inherited, so a
   query in a spawned task goes to the pool outside the transaction. Use
   `try_join!` or hand the task a pool explicitly. Debug builds detect this
   and return `Error::ScopeLost`.

2. **Dropping a nested guard poisons the whole transaction.** `Drop` cannot
   `await`, so `ROLLBACK TO SAVEPOINT` is impossible to send. `transactional!`
   and `with_transaction` roll back explicitly on error, so this only bites a
   hand-rolled guard abandoned via `?`, a panic, or cancellation.

3. **No concurrency inside a transaction.** One connection, so queries are
   serialized on the mutex.

4. **A query inside a live `fetch_many` deadlocks.** It bails out after
   `LOCK_TIMEOUT` (30s) with a clear error. Collect into a `Vec` first.

5. **Nesting is LIFO only.** Guards finished in an arbitrary order produce a
   wrong `RELEASE SAVEPOINT` sequence.

6. **`BypassTx` is a separate connection.** It cannot see uncommitted data and
   can block on row locks held by your own transaction.

Item 1 is the one that actually loses data.

Two failure modes that are *handled*, and worth knowing about:

- A swallowed statement error aborts the transaction, and Postgres answers
  `COMMIT` on an aborted transaction with a silent `ROLLBACK`. `commit()`
  probes the connection first and returns `Error::TxAborted` instead of a
  success that saved nothing. Costs one round trip per root commit.
- A cancelled `commit()` releases the guard's slot from `Drop` exactly as the
  normal path would, so the scope is left clean rather than pointing at a dead
  transaction.

## Tests

Unit and compile-time tests (`tests/unit.rs`) need nothing but a compiler:

```sh
cargo test
```

End-to-end tests (`tests/e2e.rs`) need a live Postgres and are gated behind
the `e2e` feature, so the command above does not even build them. The suite
creates its own schema, so an empty database is all it needs:

```sh
createdb sqlx_utils_test

DATABASE_URL=postgres://localhost/sqlx_utils_test \
  cargo test -p sqlx-utils --features e2e --test e2e -- --test-threads=1
```

In CI the database comes from a GitHub Actions service container; see the
`e2e` job in `.github/workflows/rust.checks.yml`.

`--test-threads=1` matters: the e2e tests share one table and truncate it.
One of them waits out `LOCK_TIMEOUT`, so it is `#[ignore]`d; add `--ignored`
to run it.

Note that `--all-features` enables `e2e` too, so CI should use
`--features postgres,offline` rather than `--all-features` for the
database-free job.

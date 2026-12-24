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
   `await`, so `ROLLBACK TO SAVEPOINT` is impossible to send. Call
   `rollback()` explicitly when you want a partial rollback.

3. **No concurrency inside a transaction.** One connection, so queries are
   serialized on the mutex.

4. **A query inside a live `fetch_many` deadlocks.** It bails out after
   `LOCK_TIMEOUT` (30s) with a clear error. Collect into a `Vec` first.

5. **Nesting is LIFO only.** Guards finished in an arbitrary order produce a
   wrong `RELEASE SAVEPOINT` sequence.

6. **`BypassTx` is a separate connection.** It cannot see uncommitted data and
   can block on row locks held by your own transaction.

Items 1 and 2 are the ones that actually lose data.

## Tests

Unit and compile-time tests (`tests/unit.rs`) need nothing but a compiler:

```sh
cargo test
```

End-to-end tests (`tests/e2e.rs`) need a live Postgres and are gated behind
the `e2e` feature, so the command above does not even build them:

```sh
createdb sqlx_utils_test
psql -d sqlx_utils_test -c 'create table t(id int primary key, note text)'

DATABASE_URL=postgres://localhost/sqlx_utils_test \
  cargo test --features e2e --test e2e -- --test-threads=1
```

`--test-threads=1` matters: the e2e tests share one table and truncate it.
One of them waits out `LOCK_TIMEOUT`, so it is `#[ignore]`d; add `--ignored`
to run it.

Note that `--all-features` enables `e2e` too, so CI should use
`--features postgres,offline` rather than `--all-features` for the
database-free job.

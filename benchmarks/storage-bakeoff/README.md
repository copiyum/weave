# Weave storage bake-off

Reproducible, end-to-end comparison of SQLite, redb, and LMDB using the real
`weave-core` evaluator. It covers semantic conformance, exact revisions,
indexed reverse lookup, scale, concurrency, concurrent writes, reopen time,
disk use, linked binary size, and kill-during-commit recovery.

```sh
PATH=/Users/ash/.cargo/bin:/usr/bin:/bin:/usr/sbin:/sbin \
  cargo run --release -- run --profile full
```

Generated database files live below the repository `target/` directory. The
self-contained HTML and JSON reports are written to `results/`.

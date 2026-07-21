---
title: Durable storage
sidebar_position: 5
---

# Durable LMDB storage

LMDB is the durable embedded backend. Memory stays the default for tests, short-lived tools, and applications that already rebuild relationships on startup.

## How it is baked in

The evaluator depends on a small snapshot interface rather than LMDB itself. Each `check`, whole `batchCheck`, or `listObjects` call opens one short read transaction and uses one exact revision until it returns. This keeps authorization semantics in `weave-core` and the database boundary in `weave-lmdb`.

One write transaction updates every representation before publishing its revision:

| Database | Purpose |
| --- | --- |
| forward history | relation reads at any exact revision |
| reverse history | indexed direct-subject `listObjects` |
| live tuples | constant-time touch/delete detection |
| resource history | exact-revision resource enumeration |
| live resources | tuple counts and resource lifetimes |
| symbols | compact IDs for arbitrary tenant and entity strings |
| metadata | schema, next symbol, and latest committed revision |

Keys contain big-endian `u64` symbol IDs. They remain fixed at 64 bytes or less even when public entity IDs reach their 512-character limit, safely below LMDB's usual 511-byte key ceiling.

## Performance choices

- Read transactions use heed's faster thread-local reader slots and are never held beyond one public operation.
- A 64-shard symbol cache removes a global hot-path lock while keeping arbitrary strings out of relationship indexes.
- One writer batch interns strings and updates all indexes together, amortizing LMDB's single-writer commit.
- Direct permission plans stop after `pageSize + 1` authorized results and use the reverse index. Complex plans fall back rather than return incomplete results.
- The default 1 TiB map on 64-bit targets reserves sparse virtual address space; it does not preallocate a 1 TiB file.

The default keeps LMDB's safe durability behavior. `NO_SYNC`, `NO_META_SYNC`, `WRITE_MAP`, and `MAP_ASYNC` are not enabled.

## Capacity and recovery

Choose `mapSizeMb` above expected live tuples plus retained revision history. Weave deliberately does not resize an active environment because LMDB resizing requires coordination with every active transaction. A full map fails the write atomically; reopen with a larger configured map before retrying.

LMDB permits one writer and concurrent lock-free readers across processes. Long-running read transactions delay page reuse, which is why Weave scopes them to one API call. The test suite kills a subprocess during a 25,000-tuple commit and accepts only the complete old or complete new revision after reopen.

Run the production-backend benchmark with:

```sh
cargo bench -p weave-lmdb --bench authorization
```

Override its data size with `WEAVE_BENCH_TUPLES` and check count with `WEAVE_BENCH_CHECKS`. Treat results as machine-local engineering evidence, not a service SLO.

---
title: Durable storage
sidebar_position: 5
---

# Durable LMDB storage

LMDB is the durable embedded backend. Memory stays the default for tests, short-lived tools, and applications that already rebuild relationships on startup.

## How it is baked in

The evaluator depends on a small snapshot interface rather than LMDB itself. Each operation opens one short read transaction and uses one exact model-plus-data revision until it returns. This keeps authorization semantics in `project-weave-core` and the database boundary in `project-weave-lmdb`.

One write transaction updates every representation before publishing its revision:

| Database | Purpose |
| --- | --- |
| forward history | relation reads at any exact revision |
| reverse history | indexed direct, userset, and traversal `listObjects` plans |
| live tuples | constant-time touch/delete detection |
| symbols | compact IDs for arbitrary tenant and entity strings |
| symbol references | transactional reclamation without a global scan |
| tuple shapes | model compatibility proportional to distinct shapes |
| expirations | ordered, bounded incremental history pruning |
| models | canonical versioned source keyed by its domain-separated hash |
| model activations | immutable model identity active at each revision range |
| metadata | schema, retention boundary, next symbol, and latest committed revision |

Keys contain big-endian `u64` symbol IDs. They remain fixed at 64 bytes or less even when public entity IDs reach their 512-character limit, safely below LMDB's usual 511-byte key ceiling.

## Performance choices

- Read transactions use heed's faster thread-local reader slots and are never held beyond one public operation.
- A 64-shard symbol cache removes a global hot-path lock while keeping arbitrary strings out of relationship indexes.
- One writer batch interns strings and updates all indexes together, amortizing LMDB's single-writer commit.
- Relation fanout and reverse-index candidate reads stop at the configured work budget.
- Direct, nested-userset, exclusion, and recursive-traversal plans derive candidates from reverse indexes. A permission that can grant from context alone returns `WEAVE_UNINDEXED_LIST`; it never silently scans every object.
- The default 1 TiB map on 64-bit targets reserves sparse virtual address space; it does not preallocate a 1 TiB file.

The default keeps LMDB's safe durability behavior. `NO_SYNC`, `NO_META_SYNC`, `WRITE_MAP`, and `MAP_ASYNC` are not enabled.

## Capacity and recovery

Choose `mapSizeMb` above expected live tuples plus retained revision history. `maxHistoryRevisions` defaults to 10,000. Pruning removes expired tuple history and unreferenced symbols; LMDB reuses the freed pages. `pruneHistory()` forces the configured boundary immediately. A full map fails the write atomically; reopen with a larger configured map before retrying.

`backup(path)` publishes one compact LMDB bundle through a sibling temporary
file, checksum, file sync, atomic rename, and directory sync. It refuses
existing destinations and live database files. `restoreBackup` stages into a
new directory, verifies every index, then atomically publishes it.

`exportLogical` is the portable, versioned transfer path. It streams one exact
snapshot with canonical model source, bounded fields, tuple count, and BLAKE3
checksum. `importLogical` validates into staging before publication. A logical
import recreates the same state under a new local revision sequence; a physical
backup preserves exact historical revisions.

Opening an existing store is read-only with respect to schema and model
lifecycle. Use `inspectStore`, `planMigration`, and `migrateStore` explicitly,
and use activation dry-run plus compare-and-swap `activateModel` for semantics.

LMDB permits one writer and concurrent lock-free readers across processes. Long-running read transactions delay page reuse, which is why Weave scopes them to one API call. The test suite kills a subprocess during a 25,000-tuple commit and accepts only the complete old or complete new revision after reopen.

Run the production-backend benchmark with:

```sh
cargo bench -p project-weave-lmdb --bench authorization
```

Override its data size with `WEAVE_BENCH_TUPLES` and check count with `WEAVE_BENCH_CHECKS`. Treat results as machine-local engineering evidence, not a service SLO.

LMDB is supported only on a local filesystem. Tuples, model source, witnesses,
backups, and logical exports are plaintext; apply host access controls and
encryption at rest where required.

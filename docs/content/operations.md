---
title: Limits and testing
sidebar_position: 5
---

# Limits and testing

## Storage limits

- Memory relationships disappear on restart and retain a full immutable copy of every revision.
- LMDB retains tuple validity history for exact revisions; automatic history compaction is not implemented.
- Indexed `listObjects` applies to direct-only permission branches. Usersets and traversal scan known resources to preserve complete results.
- Each allow decision carries a bounded witness rather than a full proof tree.
- Conditions evaluate boolean equality only.
- Node methods are synchronous. Use one engine per LMDB path in each process.

There is no network server, replication, WASM build, or deployment configuration yet.

## Verify the workspace

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo bench -p weave-lmdb --bench authorization

cd packages/weave-node
npm ci
npm test
npm run typecheck
```

Rust and Node run the same cases from `tests/corpus`. Property tests cover mutation ordering, duplicate writes, deterministic decisions, and immutable snapshots.

## Fuzz the model parser

```sh
cargo +nightly fuzz run model_parser -- -runs=10000
```

Generated fuzz corpus, artifacts, native binaries, build output, logs, and dependencies are ignored by Git.

## Benchmark

```sh
cargo run --release -p weave-core --example benchmark -- direct
cargo run --release -p weave-core --example benchmark -- deep
cargo run --release -p weave-core --example benchmark -- negative
cargo run --release -p weave-core --example benchmark -- list
```

Profiles measure a direct grant, eight-level hierarchy, 1,000-edge denial, and a 100-object page over 1,000 visible resources. Results are machine-local engineering evidence, not service SLOs.

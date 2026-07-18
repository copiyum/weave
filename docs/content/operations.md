---
title: Limits and testing
sidebar_position: 5
---

# Limits and testing

## Deliberate MVP limits

- Relationships live in memory and disappear on restart.
- Every revision retains a full immutable snapshot without garbage collection.
- `listObjects` scans resources known through tuples; there is no reverse index.
- Explain returns a bounded allow witness rather than a full proof tree.
- Conditions evaluate boolean equality only.
- The engine is synchronous and designed for one application process.

There is no database adapter, network server, replication, cache, WASM build, or deployment configuration yet.

## Verify the workspace

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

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
cargo run --release -p weave-memory --example benchmark -- direct
cargo run --release -p weave-memory --example benchmark -- deep
cargo run --release -p weave-memory --example benchmark -- negative
cargo run --release -p weave-memory --example benchmark -- list
```

Profiles measure a direct grant, eight-level hierarchy, 1,000-edge denial, and a 100-object page over 1,000 visible resources. Results are machine-local engineering evidence, not service SLOs.

---
title: Limits and testing
sidebar_position: 5
---

# Limits and testing

- Memory is ephemeral and retains full immutable snapshots.
- LMDB retains a configured revision window and incrementally reclaims expired
  history, tuple-shape counts, and symbol references.
- Evaluation, contextual tuples, write batches, witnesses, and pages have hard
  limits.
- Conditions are boolean only.
- LMDB is local-filesystem only and stores plaintext unless the host encrypts
  it.
- Weave is embedded: it does not provide networking, identity, replication, or
  distributed consistency.

## Verify

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cd packages/weave-node
npm ci
npm test
npm run typecheck
```

CI also checks Rust 1.85, Node 22 and 24, ASan/UBSan, dependency advisories,
license policy, package assembly, and all supported native targets. Rust and
Node share `tests/corpus`.

## Fuzz

Use nightly explicitly; sanitizers required by cargo-fuzz are unavailable on
stable Rust:

```sh
cargo +nightly fuzz run model_parser -- -runs=10000
cargo +nightly fuzz run evaluator -- -runs=10000
cargo +nightly fuzz run logical_decoder -- -runs=10000
cargo +nightly fuzz run assertion_manifest -- -runs=10000
```

CI runs short campaigns on every change and one-hour campaigns weekly.

## Benchmarks

```sh
cargo run --release --manifest-path benchmarks/storage-bakeoff/Cargo.toml -- \
  run --profile full \
  --output benchmarks/storage-bakeoff/results/storage-bakeoff.html \
  --data-dir target/storage-bakeoff-data
WEAVE_BENCH_TUPLES=1000000 cargo bench -p project-weave-lmdb --bench authorization
```

The full bake-off covers 10K, 1M, 10M, and 25M tuples, hot and reopen paths,
direct/nested/exclusion/deep checks, batches, indexed listings, 1–128 readers,
one writer, density, package size, and kill recovery. The production LMDB
benchmark additionally churns across the incremental pruning boundary.

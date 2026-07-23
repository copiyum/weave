# Weave

Weave is a fast embedded RBAC/ReBAC engine. A deterministic Rust core compiles relationship models and answers authorization checks through Rust or Node.js, with either ephemeral memory or durable LMDB relationships.

```text
user:alice → group:engineering#member
group:engineering#member → folder:docs#viewer
document:report → folder:docs#parent
```

```js
const decision = engine.check({
  tenant: 'acme',
  subject: 'user:alice',
  permission: 'view',
  resource: 'document:report',
})

if (!decision.allowed) throw new Error('Forbidden')
```

## Workspace

```text
crates/weave-core/      Model compiler, bounded evaluator, and memory store
crates/weave-lmdb/      Durable LMDB store and performance benchmark
packages/weave-node/    Node-API and TypeScript SDK
tests/corpus/           Shared Rust/Node behavior cases
docs/                   Docusaurus documentation site
fuzz/                   Parser fuzz target
```

## Verify

```sh
export PATH="/Users/ash/.cargo/bin:$PATH"
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cd packages/weave-node
npm ci
npm test
npm run typecheck
```

## Documentation

```sh
cd docs
npm ci
npm run dev
```

Open the local URL printed by Docusaurus. Production static files are generated with `npm run build`; hosting configuration is intentionally not included yet.

Start with the [documentation](docs/content/index.md) or run the [Node example](packages/weave-node/examples/basic.mjs).

## Status

The engine supports typed immutable models, nested groups, hierarchical permissions, boolean conditions, preconditioned tuple mutations, relationship pagination and filtered deletion, `check`, `batchCheck`, recursively indexed `listObjects`, bounded witnesses, exact model-plus-data revisions, bounded LMDB history, compact backup/restore, and Node/Rust parity. A network server and replication are not implemented.

MIT licensed.

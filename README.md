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
fuzz/                   Compiler, evaluator, decoder, and manifest fuzz targets
```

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

## Documentation

```sh
cd docs
npm ci
npm run dev
```

Open the local URL printed by Docusaurus. Production static files are generated with `npm run build`; hosting configuration is intentionally not included yet.

Start with the [documentation](docs/content/index.md) or run the [Node example](packages/weave-node/examples/basic.mjs).

## Status

The engine supports explicit immutable model activation, nested groups, hierarchical permissions, wildcards and exclusions, contextual tuples, `check`, per-item `batchCheck`, indexed `listObjects` and `listSubjects`, exact model-plus-data revisions, bounded LMDB history, integrity verification, physical backup/restore, portable logical transfer, and Node/Rust parity. `check` is synchronous; blocking Node operations return Promises. A network server and replication are intentionally outside the embedded-v1 boundary.

MIT licensed.

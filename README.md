# Weave

Weave is a fast embedded RBAC/ReBAC engine. A deterministic Rust core compiles relationship models, stores exact in-memory snapshots, and answers authorization checks through Rust or Node.js.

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
crates/weave-core/      Model compiler and bounded evaluator
crates/weave-memory/    Exact-snapshot in-memory tuple store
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

The MVP supports typed models, nested groups, hierarchical permissions, conditions, atomic tuple mutations, `check`, `batchCheck`, `listObjects`, bounded explanations, exact revisions, and Node/Rust parity. Persistence, a network server, and distributed operation are not implemented.

MIT licensed.

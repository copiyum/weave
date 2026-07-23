---
title: Getting started
sidebar_position: 2
---

# Getting started

## Node.js

Build the local native package:

```sh
cd packages/weave-node
npm ci
npm run build
```

Create an engine and write a relationship:

```js
import binding from './packages/weave-node/index.js'

const engine = new binding.WeaveEngine(`
model demo_v1
type user
type document {
  relation viewer: user
  permission view = viewer
}
`)

engine.write([{
  operation: 'touch',
  tuple: {
    tenant: 'acme',
    resource: 'document:report',
    relation: 'viewer',
    subject: 'user:alice'
  }
}])

const decision = engine.check({
  tenant: 'acme',
  subject: 'user:alice',
  permission: 'view',
  resource: 'document:report'
})
```

For relationships that survive restarts, select LMDB when constructing the engine:

```js
const engine = new binding.WeaveEngine(model, undefined, {
  kind: 'lmdb',
  path: './data/weave',
  mapSizeMb: 262144,
  maxReaders: 512,
  maxHistoryRevisions: 10000
})
```

Keep one `WeaveEngine` for each LMDB path in a process. Other processes may open the same path and committed revisions become visible across processes.

Authorize only an explicit allow:

```js
if (decision.allowed !== true) {
  throw new Error('Forbidden')
}
```

`deny`, `indeterminate`, invalid input, and evaluation errors must never reach protected business logic.

## Rust

During the MVP, consume the workspace crates by path:

```toml
[dependencies]
weave-core = { path = "crates/weave-core" }
weave-lmdb = { path = "crates/weave-lmdb" }
```

Run the complete example:

```sh
cargo run -p weave-core --example basic
```

## Application lifecycle

1. Compile one model when the process starts.
2. Open one memory or LMDB relationship store for the application lifecycle.
3. Check authorization immediately before protected business logic.
4. Apply sharing and revocation changes with atomic mutation batches.
5. Record decision outcome, revision, and cost—not private tuple data—in application telemetry.

Memory storage is ephemeral. LMDB persists relationships, exact retained revisions, and model activation history across restarts and processes.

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
weave-memory = { path = "crates/weave-memory" }
```

Run the complete example:

```sh
cargo run -p weave-memory --example basic
```

## Application lifecycle

1. Compile one model when the process starts.
2. Load or create the relationship tuples needed by the application.
3. Check authorization immediately before protected business logic.
4. Apply sharing and revocation changes with atomic mutation batches.
5. Record decision outcome, revision, and cost—not private tuple data—in application telemetry.

The MVP store is not persistent. Restarting the process clears relationships, and separate processes do not share state.

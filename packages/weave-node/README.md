# @project-weave/node

Embedded RBAC/ReBAC authorization for Node 22 and 24, backed by a deterministic
Rust engine and optional durable LMDB storage.

```js
import { WeaveEngine } from '@project-weave/node'

const engine = new WeaveEngine(`
schema v1
model app
type user
type document {
  relation viewer: user
  permission view = viewer
}`)

await engine.write([{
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

Only `decision.allowed === true` authorizes. See the
[full documentation](https://github.com/copiyum/weave/tree/main/docs/content)
for durable storage, model activation, listings, recovery, and limits.

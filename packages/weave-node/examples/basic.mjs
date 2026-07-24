import { WeaveEngine } from '../index.mjs'

const engine = new WeaveEngine(`
schema v1
model example_v1
type user
type document {
  relation viewer: user
  permission view = viewer
}
`)

await engine.write([
  {
    operation: 'touch',
    tuple: {
      tenant: 'acme',
      resource: 'document:report',
      relation: 'viewer',
      subject: 'user:alice',
    },
  },
])

const decision = engine.check({
  tenant: 'acme',
  subject: 'user:alice',
  permission: 'view',
  resource: 'document:report',
})

console.log(decision)

import binding from '../index.js'

const engine = new binding.WeaveEngine(`
model example_v1
type user
type document {
  relation viewer: user
  permission view = viewer
}
`)

engine.write([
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

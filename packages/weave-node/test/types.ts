import { WeaveEngine, type CheckInput, type MutationInput } from '../index.js'

const engine = new WeaveEngine('model typed_v1\ntype user')
const mutations: MutationInput[] = []
const request: CheckInput = {
  tenant: 'acme',
  subject: 'user:alice',
  permission: 'view',
  resource: 'document:report',
}

engine.write(mutations)
engine.check(request)

new WeaveEngine('model durable_v1\ntype user', undefined, {
  kind: 'lmdb',
  path: '/tmp/weave-types-only',
  mapSizeMb: 256,
  maxReaders: 64,
})

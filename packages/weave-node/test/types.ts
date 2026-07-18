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

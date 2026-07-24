import { WeaveEngine, type MutationInput } from '@project-weave/node'

const engine = new WeaveEngine('schema v1\nmodel types\ntype user')
const mutations: MutationInput[] = []
void engine.write(mutations)

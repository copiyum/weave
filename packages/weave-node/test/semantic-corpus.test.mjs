import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

import binding from '../index.js'

const corpusUrl = new URL('../../../tests/corpus/', import.meta.url)
const model = readFileSync(new URL('workspace.model', corpusUrl), 'utf8')

function dataLines(filename) {
  return readFileSync(new URL(filename, corpusUrl), 'utf8')
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith('#'))
}

function loadEngine(storage) {
  const engine = new binding.WeaveEngine(model, undefined, storage)
  const mutations = dataLines('workspace.tuples').map((line) => {
    const [tenant, resource, relation, subject] = line.split('|')
    return {
      operation: 'touch',
      tuple: { tenant, resource, relation, subject },
    }
  })
  return { engine, revision: engine.write(mutations) }
}

test('Node binding matches the shared Rust semantic corpus', () => {
  const { engine, revision } = loadEngine()

  for (const line of dataLines('workspace.checks')) {
    const [expected, tenant, subject, permission, resource, rawContext] =
      line.split('|')
    const context =
      rawContext === '-'
        ? undefined
        : [
            {
              name: rawContext.split('=')[0],
              value: rawContext.split('=')[1] === 'true',
            },
          ]
    const decision = engine.check(
      { tenant, subject, permission, resource, context },
      revision,
    )
    assert.equal(decision.outcome, expected, line)
  }
})

test('batch and snapshot list use the same native engine', () => {
  const { engine, revision } = loadEngine()
  const report = {
    tenant: 'acme',
    subject: 'user:alice',
    permission: 'view',
    resource: 'document:report',
  }
  const denied = { ...report, subject: 'user:bob' }

  assert.deepEqual(
    engine.batchCheck([report, denied], revision).map(({ outcome }) => outcome),
    ['allow', 'deny'],
  )
  engine.write([
    {
      operation: 'touch',
      tuple: {
        tenant: 'acme',
        resource: 'document:zeta',
        relation: 'viewer',
        subject: 'user:alice',
      },
    },
  ])

  const first = engine.listObjects({
    tenant: 'acme',
    subject: 'user:alice',
    permission: 'view',
    objectType: 'document',
    pageSize: 1,
  })
  assert.ok(first.nextCursor)
  engine.write([
    {
      operation: 'delete',
      tuple: {
        tenant: 'acme',
        resource: first.objects[0],
        relation: first.objects[0] === 'document:report' ? 'parent' : 'viewer',
        subject:
          first.objects[0] === 'document:report'
            ? 'folder:eng_docs'
            : 'user:alice',
      },
    },
  ])
  const second = engine.listObjects({
    tenant: 'acme',
    subject: 'user:alice',
    permission: 'view',
    objectType: 'document',
    pageSize: 1,
    cursor: first.nextCursor,
  })
  assert.equal(second.revision, first.revision)
})

test('invalid inputs throw instead of granting access', () => {
  const { engine } = loadEngine()
  assert.throws(() =>
    engine.write([
      {
        operation: 'touch',
        tuple: {
          tenant: 'acme',
          resource: 'document:report',
          relation: 'viewer',
          subject: 'folder:not_a_user',
        },
      },
    ]),
  )
})

test('LMDB storage uses the same Node API', () => {
  const path = mkdtempSync(join(tmpdir(), 'weave-node-lmdb-'))
  const { engine, revision } = loadEngine({
    kind: 'lmdb',
    path,
    mapSizeMb: 256,
    maxReaders: 64,
  })
  const decision = engine.check(
    {
      tenant: 'acme',
      subject: 'user:alice',
      permission: 'view',
      resource: 'document:report',
    },
    revision,
  )
  assert.equal(decision.outcome, 'allow')
})

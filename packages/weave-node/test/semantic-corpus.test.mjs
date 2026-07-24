import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'

import binding from '../index.js'

const corpusUrl = new URL('../../../tests/corpus/', import.meta.url)
const model = readFileSync(new URL('workspace.model', corpusUrl), 'utf8')

function dataLines(filename) {
  return readFileSync(new URL(filename, corpusUrl), 'utf8')
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line && !line.startsWith('#'))
}

async function loadEngine(storage) {
  const engine = new binding.WeaveEngine(model, undefined, storage)
  const mutations = dataLines('workspace.tuples').map((line) => {
    const [tenant, resource, relation, subject] = line.split('|')
    return {
      operation: 'touch',
      tuple: { tenant, resource, relation, subject },
    }
  })
  return { engine, revision: await engine.write(mutations) }
}

test('Node binding matches the shared Rust semantic corpus', async () => {
  const { engine, revision } = await loadEngine()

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

  const report = await engine.runAssertions(
    readFileSync(new URL('workspace.checks', corpusUrl), 'utf8'),
    revision,
  )
  assert.equal(report.compatible, true)
})

test('batch and snapshot listings run off the main thread', async () => {
  const { engine, revision } = await loadEngine()
  const report = {
    tenant: 'acme',
    subject: 'user:alice',
    permission: 'view',
    resource: 'document:report',
  }
  const denied = { ...report, subject: 'user:bob' }

  assert.deepEqual(
    (await engine.batchCheck([report, denied], revision)).map(
      ({ decision }) => decision.outcome,
    ),
    ['allow', 'deny'],
  )
  await engine.write([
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

  const first = await engine.listObjects({
    tenant: 'acme',
    subject: 'user:alice',
    permission: 'view',
    objectType: 'document',
    pageSize: 1,
  })
  assert.match(first.nextCursor, /^wv1_[0-9a-f]+$/)
  await engine.write([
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
  const second = await engine.listObjects({
    tenant: 'acme',
    subject: 'user:alice',
    permission: 'view',
    objectType: 'document',
    pageSize: 1,
    cursor: first.nextCursor,
  })
  assert.equal(second.revision, first.revision)
})

test('wildcards, contextual tuples, listSubjects, and item errors agree', async () => {
  const { engine, revision } = await loadEngine()
  const contextual = engine.check(
    {
      tenant: 'acme',
      subject: 'user:carol',
      permission: 'view',
      resource: 'document:temporary',
      contextualTuples: [
        {
          tenant: 'acme',
          resource: 'document:temporary',
          relation: 'viewer',
          subject: 'user:carol',
        },
      ],
    },
    revision,
  )
  assert.equal(contextual.outcome, 'allow')

  const wildcardRevision = await engine.write([
    {
      operation: 'touch',
      tuple: {
        tenant: 'acme',
        resource: 'document:wild',
        relation: 'viewer',
        subject: 'user:*',
      },
    },
    {
      operation: 'touch',
      tuple: {
        tenant: 'acme',
        resource: 'document:wild',
        relation: 'blocked',
        subject: 'user:alice',
      },
    },
  ])
  const subjects = await engine.listSubjects({
    tenant: 'acme',
    resource: 'document:wild',
    permission: 'view',
    subjectType: 'user',
    pageSize: 10,
  })
  assert.equal(subjects.wildcard, true)
  assert.deepEqual(subjects.subjects, ['user:alice'])

  const batch = await engine.batchCheck(
    [
      {
        tenant: 'acme',
        subject: 'user:bob',
        permission: 'view',
        resource: 'document:wild',
        correlationId: 'allowed',
      },
      {
        tenant: 'acme',
        subject: 'user:bob',
        permission: 'missing',
        resource: 'document:wild',
        correlationId: 'invalid',
      },
    ],
    wildcardRevision,
  )
  assert.equal(batch[0].correlationId, 'allowed')
  assert.equal(batch[0].decision.outcome, 'allow')
  assert.equal(batch[1].correlationId, 'invalid')
  assert.equal(batch[1].error.code, 'WEAVE_INVALID_ARGUMENT')
})

test('invalid async inputs reject without granting access', async () => {
  const { engine } = await loadEngine()
  await assert.rejects(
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
    { code: 'WEAVE_INVALID_ARGUMENT' },
  )
})

test('LMDB storage uses the same Node API', async () => {
  const path = mkdtempSync(join(tmpdir(), 'weave-node-lmdb-'))
  const { engine, revision } = await loadEngine({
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
  assert.equal((await engine.verifyIntegrity(true)).healthy, true)
})

test('relationship management is revision-aware and preconditioned', async () => {
  const { engine, revision } = await loadEngine()
  assert.match(revision, /^m[0-9a-f]{64}:r\d+$/)

  const filter = { tenant: 'acme' }
  const first = await engine.readRelationships(filter, revision, 1)
  assert.equal(first.relationships.length, 1)
  assert.match(first.nextCursor, /^wv1_[0-9a-f]+$/)
  const second = await engine.readRelationships(
    filter,
    revision,
    10,
    first.nextCursor,
  )
  assert.ok(second.relationships.length > 0)

  const latest = await engine.write(
    [
      {
        operation: 'touch',
        tuple: {
          tenant: 'acme',
          resource: 'document:temporary',
          relation: 'viewer',
          subject: 'user:alice',
        },
      },
    ],
    revision,
  )
  await assert.rejects(engine.write([], revision), {
    code: 'WEAVE_REVISION_CONFLICT',
  })
  const deleted = await engine.deleteRelationships(
    { tenant: 'acme', resource: 'document:temporary' },
    latest,
  )
  assert.deepEqual(
    (
      await engine.readRelationships(
        { tenant: 'acme', resource: 'document:temporary' },
        deleted,
        10,
      )
    ).relationships,
    [],
  )
})

test('LMDB backup and logical transfer recover verified data', async () => {
  const root = mkdtempSync(join(tmpdir(), 'weave-node-recovery-'))
  const source = join(root, 'source')
  const backup = join(root, 'weave.backup')
  const logical = join(root, 'weave.logical')
  const restoredPath = join(root, 'restored')
  const importedPath = join(root, 'imported')
  const { engine, revision } = await loadEngine({ kind: 'lmdb', path: source })
  assert.equal(await engine.backup(backup), revision)
  assert.equal((await engine.exportLogical(logical)).revision, revision)

  const restoredInfo = await binding.restoreBackup(backup, restoredPath)
  assert.equal(restoredInfo.revision, revision)
  const restored = new binding.WeaveEngine(restoredInfo.modelSource, undefined, {
    kind: 'lmdb',
    path: restoredPath,
  })
  assert.equal(
    restored.check(
      {
        tenant: 'acme',
        subject: 'user:alice',
        permission: 'view',
        resource: 'document:report',
      },
      revision,
    ).outcome,
    'allow',
  )
  assert.equal(restored.storageStats().latestRevision, revision)

  const imported = await binding.importLogical(logical, importedPath)
  assert.equal(imported.sourceRevision, revision)
  const reopened = new binding.WeaveEngine(imported.modelSource, undefined, {
    kind: 'lmdb',
    path: importedPath,
  })
  assert.equal(
    reopened.check(
      {
        tenant: 'acme',
        subject: 'user:alice',
        permission: 'view',
        resource: 'document:report',
      },
      imported.importedRevision,
    ).outcome,
    'allow',
  )
})

test('close is explicit and idempotent', async () => {
  const { engine } = await loadEngine()
  assert.equal(engine.close(), true)
  assert.equal(engine.close(), false)
  assert.throws(
    () =>
      engine.check({
        tenant: 'acme',
        subject: 'user:alice',
        permission: 'view',
        resource: 'document:report',
      }),
    { code: 'WEAVE_CLOSED' },
  )
  await assert.rejects(engine.write([]), { code: 'WEAVE_CLOSED' })
})

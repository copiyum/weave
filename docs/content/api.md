---
title: API reference
sidebar_position: 4
---

# API reference

The Node package exports `WeaveEngine`, `validateModel`, `inspectStore`,
`planMigration`, `migrateStore`, `restoreBackup`, and `importLogical`.
Node 22 and 24 are supported.

## Engine

```ts
new WeaveEngine(model: string, limits?, {
  kind: 'memory' | 'lmdb'
  path?: string
  mapSizeMb?: number
  maxReaders?: number
  maxHistoryRevisions?: number
}?)
```

Memory is the default. Opening an existing LMDB store validates its schema and
active model; it never migrates or activates anything.

`check(request, revision?)` is the synchronous low-overhead path. Every
potentially large or blocking operation returns a Promise:

```ts
await engine.write(mutations, expectedRevision?)
await engine.batchCheck(requests, revision?)
await engine.runAssertions(source, revision?)
await engine.listObjects(input)
await engine.listSubjects(input)
await engine.readRelationships(filter, revision, pageSize, cursor?)
await engine.deleteRelationships(filter, expectedRevision?)
await engine.activationDryRun(candidate)
await engine.activateModel(candidate, expectedRevision)
await engine.modelHistory(afterRevision, limit)
await engine.backup(path)
await engine.exportLogical(path, revision?)
await engine.pruneHistory()
await engine.verifyIntegrity(full?)
await engine.clearStaleReaders()
```

Call `engine.close()` during shutdown. It is idempotent; already queued work may
finish, while new calls fail with `WEAVE_CLOSED`.

## Checks

```ts
const decision = engine.check({
  tenant,
  subject,
  permission,
  resource,
  context?: [{ name, value: boolean }],
  contextualTuples?: [{ tenant, resource, relation, subject }],
  correlationId?: string
}, revision?)
```

Contextual tuples are bounded, request-scoped, and never persisted. A decision
contains `outcome: 'allow' | 'deny' | 'indeterminate'`, `allowed`, the exact
model-plus-data `revision`, a bounded witness, and deterministic cost counters.
Only `allowed === true` authorizes.

`batchCheck` preserves order and correlation IDs. A store or revision failure
rejects the Promise; request-specific failures are returned on the individual
item without discarding other results.

## Listings and relationships

`listObjects` answers “what can this subject access?” and `listSubjects` answers
“who can access this resource?” Both use indexes for direct edges, nested
groups, traversal, wildcards, and exclusions. A wildcard `listSubjects` page
sets `wildcard: true`; its `subjects` are the excluded concrete subjects.

All `nextCursor` values are opaque, versioned strings bound to the exact
revision and query. Pass them back unchanged. Context-only permissions that
cannot derive a complete candidate set fail with `WEAVE_UNINDEXED_LIST` rather
than scanning the store.

Mutations use literal operations:

```ts
await engine.write([{
  operation: 'touch' | 'delete',
  tuple: { tenant, resource, relation, subject }
}], expectedRevision?)
```

The optimistic precondition prevents lost updates. Duplicate touches and
missing deletes are no-ops.

## Model lifecycle and recovery

`validateModel` compiles without opening storage. `activationDryRun` validates
distinct live tuple shapes, then `activateModel(candidate, expectedRevision)`
performs one compare-and-swap activation. Historical model source and tuple
data remain resolvable for every retained authorization revision.

`backup` produces a checksummed physical LMDB artifact for fast same-platform
recovery. `restoreBackup(backup, emptyTarget)` verifies before publishing and
returns the persisted model source. `exportLogical` and
`importLogical(source, emptyTarget)` provide the versioned backend-independent
transfer path.

`inspectStore` is read-only. A legacy store opens only after explicit
`planMigration` and `migrateStore`.

## Errors

Thrown errors have stable `WEAVE_*` codes. Storage capacity, reader exhaustion,
map resize/reopen, corruption, incompatibility, permissions, revision
conflicts, and general I/O are distinct. Treat all thrown errors and every
non-allow outcome as unauthorized.

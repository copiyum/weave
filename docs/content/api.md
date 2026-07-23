---
title: API reference
sidebar_position: 4
---

# API reference

The Node SDK exports `WeaveEngine`. Rust exposes the same semantics through `weave-core`.

## Constructor

```ts
new WeaveEngine(model: string, limits?: {
  maxDepth?: number
  maxWork?: number
  maxWitnessTuples?: number
  maxPageSize?: number
  maxWriteBatch?: number
}, storage?: {
  kind: 'memory' | 'lmdb'
  path?: string
  mapSizeMb?: number
  maxReaders?: number
  maxHistoryRevisions?: number
  restoreFrom?: string
})
```

Memory remains the default. LMDB requires `path`; its optional sizing values must be positive integers.
`maxWork` bounds check traversal and reverse-index candidate evaluation for `listObjects`.

## Mutations

```ts
engine.write([{
  operation: 'touch' | 'delete',
  tuple: { tenant, resource, relation, subject }
}], expectedRevision?): string
```

The returned token identifies both the immutable model and tuple snapshot, for example `m…:r42`. Passing `expectedRevision` makes the write fail with `WEAVE_REVISION_CONFLICT` if another writer advanced first. Duplicate touches and missing deletes are no-ops.

## Check

```ts
engine.check({
  tenant,
  subject,
  permission,
  resource,
  context?: [{ name, value: boolean }]
}, revision?): Decision
```

`batchCheck(requests, revision?)` evaluates several requests at one coherent snapshot. Every decision includes its bounded allow witness.

```ts
interface Decision {
  outcome: 'allow' | 'deny' | 'indeterminate'
  allowed: boolean
  revision: string
  witness: string[]
  witnessTruncated: boolean
  cost: {
    work: number
    tuplesRead: number
    maxDepth: number
  }
}
```

## List objects

```ts
engine.listObjects({
  tenant,
  subject,
  permission,
  objectType,
  pageSize,
  cursor?
})
```

The first page uses the latest revision. Every subsequent cursor remains bound to its original revision, tenant, subject, permission, and object type. Direct grants, nested groups, exclusions, and recursive traversal use reverse indexes. Permissions that can grant without an indexed relationship are rejected instead of scanning every object.

## Relationship management

`readRelationships(filter, revision, pageSize, after?)` returns a deterministic exact-revision page. Filters always require `tenant` and may include an exact `resource`, `relation`, or `subject`. Use `nextCursor` as `after` for the next page.

`deleteRelationships(filter, expectedRevision?)` deletes every matching tuple atomically, up to `maxWriteBatch`. Use paged reads plus preconditioned writes for larger migrations. `write` already serves as bounded bulk import; paged reads serve as export.

For LMDB, `backup(path)`, `pruneHistory()`, and `storageStats()` expose recovery and capacity operations. Restore uses constructor storage options `{ kind: 'lmdb', path: newEmptyPath, restoreFrom: backupPath }`.

## Outcomes

- `allow`: the permission was established.
- `deny`: complete bounded evaluation found no grant, or an exclusion applied.
- `indeterminate`: required condition context was missing.
- thrown error: inspect `error.code`, such as `WEAVE_INVALID_ARGUMENT`, `WEAVE_REVISION_CONFLICT`, `WEAVE_REVISION_UNAVAILABLE`, `WEAVE_MODEL_MISMATCH`, `WEAVE_BUDGET_EXCEEDED`, `WEAVE_STORAGE_CAPACITY`, or `WEAVE_STORE_UNAVAILABLE`.

Only `allowed === true` authorizes an operation.

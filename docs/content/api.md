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
}, storage?: {
  kind: 'memory' | 'lmdb'
  path?: string
  mapSizeMb?: number
  maxReaders?: number
})
```

Memory remains the default. LMDB requires `path`; its optional sizing values must be positive integers.

## Mutations

```ts
engine.write([{
  operation: 'touch' | 'delete',
  tuple: { tenant, resource, relation, subject }
}]): string // revision, for example r1
```

The entire batch is validated before a new revision is published. Duplicate touches and missing deletes are no-ops. With LMDB, forward, reverse, live, history, symbol, and revision records commit in one durable transaction.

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

The first page uses the latest revision. Every subsequent cursor remains bound to its original revision, tenant, subject, permission, and object type. Direct-only permission expressions use LMDB's reverse index; usersets and traversal fall back to a complete resource scan.

## Outcomes

- `allow`: the permission was established.
- `deny`: complete bounded evaluation found no grant, or an exclusion applied.
- `indeterminate`: required condition context was missing.
- thrown error: input, revision, storage, or evaluation limit failure.

Only `allowed === true` authorizes an operation.

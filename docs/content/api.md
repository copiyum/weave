---
title: API reference
sidebar_position: 4
---

# API reference

The Node SDK exports `WeaveEngine`. Rust exposes the same semantics through `weave-core` and `weave-memory`.

## Constructor

```ts
new WeaveEngine(model: string, limits?: {
  maxDepth?: number
  maxWork?: number
  maxWitnessTuples?: number
  maxPageSize?: number
})
```

## Mutations

```ts
engine.write([{
  operation: 'touch' | 'delete',
  tuple: { tenant, resource, relation, subject }
}]): string // revision, for example r1
```

The entire batch is validated before a new revision is published. Duplicate touches and missing deletes are no-ops.

## Check

```ts
engine.check({
  tenant,
  subject,
  permission,
  resource,
  context?: [{ name, valueType: 'bool' | 'string' | 'int', value }]
}, revision?): Decision
```

`batchCheck(requests, revision?)` evaluates several requests at one coherent snapshot. `explain(request, revision?)` returns the same decision plus its bounded witness.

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
    conditionFuel: number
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

The first page uses the latest revision. Every subsequent cursor remains bound to its original revision, tenant, subject, permission, and object type.

## Outcomes

- `allow`: the permission was established.
- `deny`: complete bounded evaluation found no grant, or an exclusion applied.
- `indeterminate`: required condition context was missing.
- thrown error: input, revision, storage, or evaluation limit failure.

Only `allowed === true` authorizes an operation.

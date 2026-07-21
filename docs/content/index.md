---
id: index
slug: /
title: Weave
sidebar_position: 1
---

# Authorization without a network hop

Weave is a deterministic Rust RBAC/ReBAC engine with a native TypeScript SDK.

- **Relationship-native:** direct roles, nested groups, sharing, parent inheritance, exclusions, and request conditions.
- **Predictable:** exact revisions, deterministic ordering, atomic writes, cycle detection, and hard work limits.
- **Embedded:** in-process evaluation through Rust or Node-API without an authorization service in the request path.

```text
Application request
  → authenticated user
  → weave.check(...)
  → allow: run business logic
  → deny, indeterminate, or error: reject
```

Weave owns authorization relationships while your application owns users, resources, and authentication. Memory storage is the zero-configuration default; LMDB adds durable, multi-process storage without adding a network hop.

[Get started](./getting-started) or read the [model language](./model).

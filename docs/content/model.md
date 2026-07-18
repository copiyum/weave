---
title: Model language
sidebar_position: 3
---

# Model language

```text
model workspace_v1

context request { device_trusted: bool }
condition trusted(request: request) = request.device_trusted == true

type user
type group { relation member: user | group#member }

type folder {
  relation parent: folder
  relation viewer: user | group#member
  relation editor: user | group#member
  permission view = viewer | editor | parent->view
}

type document {
  relation parent: folder
  relation viewer: user | group#member
  relation blocked: user
  permission view = (viewer | parent->view) - blocked
  permission export = view & trusted(request)
}
```

## Expressions

| Expression | Meaning |
| --- | --- |
| `viewer` | Evaluate a relation or permission on the current resource. |
| `parent->view` | Follow `parent`, then evaluate `view` on every target. |
| `a \| b` | Either expression may grant. |
| `a & b` | Both expressions must grant. |
| `a - b` | `a` must grant and `b` must not. |
| `(a \| b) - c` | Parentheses make precedence explicit. |
| `trusted(request)` | Evaluate a declared request condition. |

Stored relationships look like:

```text
document:report#viewer@user:alice
folder:docs#viewer@group:engineering#member
document:report#parent@folder:docs
```

Names begin with a lowercase letter and contain lowercase letters, digits, or underscores. Entity IDs are application-owned strings of 1–512 characters.

Context schemas accept `bool`, `string`, `int`, and `ip_address`, with `?` for optional fields. The MVP condition evaluator intentionally supports boolean equality only.

The compiler rejects duplicate or unknown references, invalid subject sets, ambiguous relation/permission names, invalid traversals, and recursive exclusion. Positive relationship cycles are legal and terminate safely.

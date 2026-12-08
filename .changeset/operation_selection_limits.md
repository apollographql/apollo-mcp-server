---
default: patch
---

# Limit the depth and the number of fragments in an operation

The server now rejects an operation when it loads it if the operation does any
of these:

- It nests fields and fragments more than 200 levels deep.
- It makes the server follow fragments more than 10,000 times.
- It contains fragments that form a cycle on a path the server follows.

A fragment spread or an inline fragment with a type condition counts each time
the server reaches it. A fragment that is spread in two places counts twice, and
it counts again for every place the fragment around it is spread. Fields don't
count, unless the operation selects a field with its own selections directly on
a union type, which GraphQL doesn't allow. Those selections count once for each
member of the union.

When output schemas are enabled, the server follows the operation's fragments a
second time to build the output schema. That pass has its own depth limit and
its own limit of 10,000, and it also counts inline fragments that have no type
condition.

The input schema of a tool could repeat the description of a variable, joined
with `#`, when the variable was used as an argument inside a fragment that was
spread under a nested field or inside a fragment on a member of a union. The
description is no longer repeated for those reasons.

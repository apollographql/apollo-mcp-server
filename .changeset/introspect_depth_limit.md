---
default: patch
---

# Limit the depth of the `introspect` tool

The `introspect` tool now returns an error when `depth` is more than 100.
Results for depths from 1 to 100 haven't changed, and a large depth on a schema
with types that refer to each other now returns quickly.

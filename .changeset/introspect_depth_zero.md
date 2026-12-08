---
default: patch
---

# A depth of 0 in the `introspect` tool now means the maximum depth

A `depth` of 0 in the `introspect` tool is now the same as a depth of 100, the
most the tool accepts. It used to mean no limit. The result only changes on a
schema where a type is 100 or more references away from the requested type:
those types are no longer returned.

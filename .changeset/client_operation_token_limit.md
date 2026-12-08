---
default: patch
---

# Limit the size of operations sent to the `execute` and `validate` tools

The `execute` and `validate` tools now reject an operation that has more than
100,000 tokens. Whitespace, commas, and comments count as tokens. Operations
that the server loads from its own configuration aren't limited.

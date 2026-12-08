---
default: patch
---

# Shorten the errors that the `execute` and `validate` tools return for an invalid operation

The `execute` and `validate` tools now list at most 10 errors for an operation
that doesn't parse or doesn't match the schema, followed by a count of the
remaining errors. Each error is one line with its line and column and at most
200 characters of its message. The errors no longer include labels, notes, or
an excerpt of the operation.

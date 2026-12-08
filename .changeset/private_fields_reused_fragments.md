---
default: patch
---

# Apply `@private` to every spread of a reused fragment

When an operation spread the same fragment in more than one place, `@private`
fields inside it were hidden from the model only at the first spread. They are
now hidden everywhere the fragment is spread.

Operations that use `@private` are now rejected when they nest fields and
fragments more than 200 levels deep, expand to more than 100,000 selections, or
contain fragments that form a cycle.

---
default: patch
---

# Allow `data: null` in `outputSchema`

With `overrides.enable_output_schema: true`, the generated `outputSchema` typed the response's `data` member as an object. GraphQL returns `"data": null` when an error propagates to the root field, and the server forwards that response as an error result with `structuredContent`. Clients that validate error results against `outputSchema`, such as the official TypeScript SDK, rejected it. `data` is now `anyOf` the selection's object schema and `null`.

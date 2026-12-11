---
default: minor
---

# Ignore headers saved with an operation

The server no longer sends headers saved with an operation in a GraphOS operation collection. Before, a saved header replaced any header with the same name that the server sent, including `Authorization`, `Cookie`, and API key headers. When an operation with saved headers loads, the server now logs a warning that names the operation and the headers it ignored.

An operation that relied on a saved header sends without it after you upgrade. To send a header with every request, set it in the config file instead:

```yaml
headers:
  Authorization: "Bearer ${env.GRAPHQL_TOKEN}"
  x-tenant: acme
```

When `transport.auth` is configured, the client's validated token replaces a static `Authorization` header unless `disable_auth_token_passthrough` is `true`. To send a different header for each operation, set it in an `on_execute_graphql_operation` hook.

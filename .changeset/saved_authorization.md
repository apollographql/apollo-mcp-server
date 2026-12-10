---
default: minor
---

# Ignore `Authorization` headers saved with an operation

Headers saved with an operation in a GraphOS operation collection no longer replace the `Authorization` header the server sends. The server drops a saved `Authorization` header and logs a warning naming the operation when it loads. Other saved headers still replace headers with the same name.

An operation that relied on a saved `Authorization` header sends no credential after you upgrade. Set the header in the config file instead:

```yaml
headers:
  Authorization: "Bearer ${env.GRAPHQL_TOKEN}"
```

When `transport.auth` is configured, the client's validated token replaces this header unless `disable_auth_token_passthrough` is `true`. To send a different credential for each operation, set `Authorization` in an `on_execute_graphql_operation` hook.

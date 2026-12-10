---
default: patch
---

# Ignore `Authorization` headers saved with an operation

Headers saved with an operation in a GraphOS operation collection no longer replace the `Authorization` header the server sends. The server drops a saved `Authorization` header and logs a warning naming the operation when it loads. Other saved headers still replace headers with the same name.

If your server relied on an `Authorization` header saved in a collection, set it in the config file instead:

```yaml
headers:
  Authorization: "Bearer ${env.GRAPHQL_TOKEN}"
```

---
default: patch
---

# Treat non-2xx GraphQL HTTP responses as tool errors

Previously, GraphQL tool execution ignored the upstream HTTP status code when parsing responses. Non-2xx JSON responses without a top-level `errors` field (such as 401/502 responses from gateways or proxies) were returned with `is_error: false` and recorded `apollo.mcp.success = true` in metrics.

Non-2xx responses without a GraphQL `errors` payload now return a GraphQL-shaped `structured_error` (`{"errors": [{"message": ...}]}`) containing the HTTP status (along with the filtered JSON body when valid JSON, or the decode error otherwise) and record `apollo.mcp.success = false`. Non-2xx responses that carry a GraphQL `errors` payload (such as HTTP 400 or 500 GraphQL-over-HTTP errors) continue to return `structured_error` with `is_error: true`.

When the primary operation of an app tool fails with a non-2xx HTTP status, the result keeps `toolName` and the prefetch results. When a prefetch fails, its error is kept under the prefetch ID, including errors that have only a text message.

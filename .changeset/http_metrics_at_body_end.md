---
default: patch
---

# Record HTTP server metrics when the response body ends

`http.server.request.duration` and `http.server.response.body.size` were recorded when the server returned the response head. A Streamable HTTP `POST` returns its head before the tool runs and then streams the result, so the duration stayed at a few milliseconds and the size at 0 bytes. The server now records both when the response body ends or the client disconnects: the duration covers the whole request, and the size counts the bytes sent. `http.server.active_requests` also counts a request until its body ends.

The metrics no longer carry `server.address`, which came from the client's `Host` header, and `url.scheme` is always `http`, the same as on the request span. Long-lived `GET /mcp` streams now report their full duration; filter by `http.request.method` to keep them out of request latency.

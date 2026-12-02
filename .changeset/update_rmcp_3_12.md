---
default: patch
---

# Update rmcp to 3.12.0

`completion/complete` now returns JSON-RPC `-32601` (method not found) instead of an empty result, because the server does not advertise the `completions` capability. Malformed Streamable HTTP request bodies are now answered with HTTP 400.

The update also picks up rmcp's transport and model fixes from 3.9.0 through 3.12.0, including a bound on buffered Streamable HTTP responses, rejection of `Mcp-Param` headers with invalid characters, and stateful session workers that honor the server's cancellation token.

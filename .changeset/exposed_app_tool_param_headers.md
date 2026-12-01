---
default: patch
---

# Stop rejecting exposed app tools that share a name with a `param_headers` operation

A tool listed under `apps.expose_without_app_param` replaces the operation of the same name. If that operation had an `overrides.param_headers` entry, the server still checked calls to the app tool for the operation's `Mcp-Param-*` header. Clients on protocol `2026-07-28` or later don't send that header for the app tool, so every call failed with HTTP 400 and JSON-RPC error `-32020`. The server no longer applies the operation's `param_headers` entry to an exposed app tool.

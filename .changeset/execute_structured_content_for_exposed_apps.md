---
default: patch
---

# Keep `execute` structured content for apps exposed without the app parameter

When `apps.expose_without_app_param` exposes app tools on `/mcp`, the `execute` tool now returns `structuredContent` there, as it does on `/mcp?app=<name>`. Previously, the server removed it unless `overrides.enable_output_schema` was on and the client used MCP 2025-06-18 or newer. Apps that read `structuredContent`, such as apps built with `@apollo/client-ai-apps`, got empty results for every query they ran after they opened.

---
default: minor
---

# Split `execute` into separate query and mutation tools

`execute` runs both queries and mutations, so MCP clients and app directories can't tell reads from writes by the tool alone. Set `introspection.execute.split: true` to expose `execute_query` (read-only) and `execute_mutation` (destructive) in place of `execute`. `execute_mutation` is listed only when `mutation_mode` is `all`. Each tool rejects the other operation type, and `overrides.required_scopes` can gate each one by name.

Without `split`, the model still sees one `execute` tool. Servers with MCP Apps and `execute` enabled now also register `execute_query` and `execute_mutation` as app-only tools, which newer versions of `@apollo/client-ai-apps` call from the app UI. An operation or app tool that already uses one of those names conflicts with them, so rename it before you upgrade.

If you use MCP Apps, upgrade `@apollo/client-ai-apps` before you set `split`, because older versions call `execute` from the app UI.

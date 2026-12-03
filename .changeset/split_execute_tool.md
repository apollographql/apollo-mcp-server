---
default: minor
---

# Split `execute` into separate query and mutation tools

`execute` runs both queries and mutations, so MCP clients and app directories can't tell reads from writes by the tool alone. Set `introspection.execute.split: true` to expose `execute_query` (read-only) and `execute_mutation` (destructive) in place of `execute`. `execute_mutation` is listed only when `mutation_mode` is `all`. Each tool rejects the other operation type, and `overrides.required_scopes` can gate each one by name.

MCP Apps still call `execute` from their UI, so the server keeps it when apps are configured, visible to apps only. The default is unchanged: one `execute` tool.

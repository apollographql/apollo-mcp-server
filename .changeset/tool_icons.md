---
default: minor
---

# Advertise icons for tools

The new `overrides.icons` option maps an MCP tool name to a list of icons. The server returns them in the tool's `icons` field in `tools/list`, so clients that support icons can show one next to the tool. Each icon takes the same `src`, `mime_type`, `sizes` and `theme` fields as `server_info.icons`.

```yaml
overrides:
  icons:
    GetAlerts:
      - src: "https://example.com/icons/alerts.svg"
        mime_type: "image/svg+xml"
        sizes: ["any"]
```

---
default: minor
---

# Validate opaque access tokens with token introspection

The new `transport.auth.introspection` option validates opaque access tokens with OAuth 2.0 Token Introspection (RFC 7662), for authorization servers that don't issue JWTs, such as Okta's org authorization server. The introspection endpoint comes from the authorization server's metadata, so `servers` must list exactly one server. The response must be active and have a `sub`, and it goes through the same audience, issuer, and scope checks as a JWT. Active results are cached for up to 60 seconds, never past the token's `exp`.

```yaml
transport:
  type: streamable_http
  auth:
    servers:
      - https://idp.example.com/oauth2
    audiences:
      - mcp-server
    resource: https://mcp.example.com/mcp
    introspection:
      client_id: ${env.INTROSPECTION_CLIENT_ID}
      client_secret: ${env.INTROSPECTION_CLIENT_SECRET}
```

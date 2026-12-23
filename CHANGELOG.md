# Changelog

All notable changes to this project will be documented in this file.

This project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 2.5.0 (2026-12-23)

### Features

#### Add Base64 and leveled logging functions to Rhai scripts - @DaleSeo #974

Rhai scripts can now encode and decode Base64 with `Base64::encode` and `Base64::decode`, for example to read the credentials in a `Basic` authorization header or the payload of a JWT. Both functions take an optional alphabet: `Base64::STANDARD` (the default), `Base64::STANDARD_NO_PAD`, `Base64::URL_SAFE`, or `Base64::URL_SAFE_NO_PAD`. `Base64::decode` throws if the input isn't valid Base64 or doesn't decode to UTF-8 text.

Scripts can also log at a chosen level with `log_error`, `log_warn`, `log_info`, `log_debug`, and `log_trace`, instead of logging everything at `info` with `print`.

```rhai
fn on_execute_graphql_operation(ctx) {
    let segments = ctx.incoming_request.headers["authorization"].split(".");
    if segments.len() != 3 {
        return;
    }
    try {
        let payload = Base64::decode(segments[1], Base64::URL_SAFE_NO_PAD);
        let claims = JSON::parse(payload);
        log_debug(`request from ${claims.sub}`);
    } catch (err) {
        log_warn(`unreadable token payload: ${err}`);
    }
}
```

#### Use rustls for outgoing HTTPS and stop bundling OpenSSL - @DaleSeo #983

The server now makes every outgoing HTTPS request with rustls. Before, it used OpenSSL on Linux, with a copy of OpenSSL 3.5.5 compiled into the binary, and the system TLS library on macOS and Windows. The binary no longer contains OpenSSL, so container scanners no longer report OpenSSL advisories such as CVE-2026-75803 for it.

The server still checks certificates against the trust store of the operating system. On Linux it reads the system CA bundle, or the paths in `SSL_CERT_FILE` and `SSL_CERT_DIR` when they are set.

Three things behave differently:

- rustls connects only with TLS 1.2 or 1.3.
- rustls is stricter than OpenSSL about malformed certificates, so a private CA or server certificate that OpenSSL accepted can now fail. If a connection that worked before fails after you upgrade, look at the certificate first.
- `transport.auth.tls.ca_cert` now trusts every certificate in the file. Before, the server trusted only the first one on Linux, and refused to start on macOS when the file had more than one.

#### Ignore headers saved with an operation - @gocamille #969

The server no longer sends headers saved with an operation in a GraphOS operation collection. Before, a saved header replaced any header with the same name that the server sent, including `Authorization`, `Cookie`, and API key headers. When an operation with saved headers loads, the server now logs a warning that names the operation and the headers it ignored.

An operation that relied on a saved header sends without it after you upgrade. To send a header with every request, set it in the config file instead:

```yaml
headers:
  Authorization: "Bearer ${env.GRAPHQL_TOKEN}"
  x-tenant: acme
```

When `transport.auth` passes the client's validated token through, that token replaces a static `Authorization` header. To send a different header for each operation, set it in an `on_execute_graphql_operation` hook.

#### Improve the relevance of `search` results - @DaleSeo #975

The `search` tool returned 5 paths, and a type could take up to 3 of them. So a few common types could fill every slot and hide the type the model was looking for. Now the tool ranks results like this:

1. If a field of a root type such as `Query` or `Mutation` has the same name as a search term (case is ignored), the path through that field ranks first. For example, the term `moderatePost` puts `Mutation -> moderatePost -> ModeratePostPayload` at the top.
2. Types that match more search terms rank above types that match fewer. A root type such as `Query` on its own ranks last, because it leads to no specific type.
3. Among types that match the same number of terms, each type gets one path before any type gets a second one.

The tool now rejects a call with more than 50 search terms.

Two new options set the size of the results:

```yaml
introspection:
  search:
    enabled: true
    max_results: 5 # paths to matching types in each result
    max_paths_per_type: 3 # paths to each matching type
```

#### Validate opaque access tokens with token introspection - @DaleSeo #966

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

#### Advertise icons for tools - @DaleSeo #962

The new `overrides.icons` option maps an MCP tool name to a list of icons. The server returns them in the tool's `icons` field in `tools/list`, so clients that support icons can show one next to the tool. Each icon takes the same `src`, `mime_type`, `sizes` and `theme` fields as `server_info.icons`.

```yaml
overrides:
  icons:
    GetAlerts:
      - src: "https://example.com/icons/alerts.svg"
        mime_type: "image/svg+xml"
        sizes: ["any"]
```

### Fixes

#### Refer to Cursor as Grok Build (Cursor) in docs - @mabuyo #973

Cursor is now Grok Build. The quickstart and the example config comment now say "Grok Build (Cursor)".

#### Allow `data: null` and `errors: null` in `outputSchema` - @DaleSeo #960

With `overrides.enable_output_schema: true`, the generated `outputSchema` typed the response's `data` member as an object. GraphQL returns `"data": null` when an error propagates to the root field, and the server forwards that response as an error result with `structuredContent`. Clients that validate error results against `outputSchema`, such as the official TypeScript SDK, rejected it. `data` is now `anyOf` the selection's object schema and `null`.

The same applied to successful responses carrying `"errors": null`, which some GraphQL servers send and the server already treats as success. `errors` now also accepts `null`.

#### Publish SHA-256 checksums with each release - @DaleSeo #964

Each GitHub release now includes a `sha256sums.txt` asset that lists the SHA-256 checksum of every other release asset. To verify a download, run `sha256sum --check --ignore-missing sha256sums.txt` in the folder that has the downloaded files and `sha256sums.txt`.

## 2.4.0 (2026-12-08)

### Features

#### Split `execute` into separate query and mutation tools - @DaleSeo #961

`execute` runs both queries and mutations, so MCP clients and app directories can't tell reads from writes by the tool alone. Set `introspection.execute.split: true` to expose `execute_query` (read-only) and `execute_mutation` (destructive) in place of `execute`. `execute_mutation` is listed only when `mutation_mode` is `all`. Each tool rejects the other operation type, and `overrides.required_scopes` can gate each one by name.

Without `split`, the model still sees one `execute` tool. Servers with MCP Apps and `execute` enabled now also register `execute_query` and `execute_mutation` as app-only tools, which newer versions of `@apollo/client-ai-apps` call from the app UI. An operation or app tool that already uses one of those names conflicts with them, so rename it before you upgrade.

If you use MCP Apps, upgrade `@apollo/client-ai-apps` before you set `split`, because older versions call `execute` from the app UI.

### Fixes

#### Add titles to the built-in tools - @DaleSeo #963

The built-in tools (`execute`, `execute_query`, `execute_mutation`, `introspect`, `search`, `validate`, and `explorer`) now have a human-readable title, such as "Search GraphQL schema". MCP clients show it in place of the tool name, and app directories that require a title on every tool accept these tools. The title is set in both the tool's `title` and `annotations.title`, so older clients show it too.

#### Shorten the errors that the `execute` and `validate` tools return for an invalid operation - @gocamille

The `execute` and `validate` tools now list at most 10 errors for an operation
that doesn't parse or doesn't match the schema, followed by a count of the
remaining errors. Each error is one line with its line and column and at most
200 characters of its message. The errors no longer include labels, notes, or
an excerpt of the operation.

#### Limit the size of operations sent to the `execute` and `validate` tools - @gocamille

The `execute` and `validate` tools now reject an operation that has more than
100,000 tokens. Whitespace, commas, and comments count as tokens. Operations
that the server loads from its own configuration aren't limited.

#### Limit the depth of the `introspect` tool - @gocamille

The `introspect` tool now returns an error when `depth` is more than 100.
Results for depths from 1 to 100 haven't changed, and a large depth on a schema
with types that refer to each other now returns quickly.

#### A depth of 0 in the `introspect` tool now means the maximum depth - @gocamille

A `depth` of 0 in the `introspect` tool is now the same as a depth of 100, the
most the tool accepts. It used to mean no limit. The result only changes on a
schema where a type is 100 or more references away from the requested type:
those types are no longer returned.

#### Limit the depth and the number of fragments in an operation - @gocamille

The server now rejects an operation when it loads it if the operation does any
of these:

- It nests fields and fragments more than 200 levels deep.
- It makes the server follow fragments more than 10,000 times.
- It contains fragments that form a cycle on a path the server follows.

A fragment spread or an inline fragment with a type condition counts each time
the server reaches it. A fragment that is spread in two places counts twice, and
it counts again for every place the fragment around it is spread. Fields don't
count, unless the operation selects a field with its own selections directly on
a union type, which GraphQL doesn't allow. Those selections count once for each
member of the union.

When output schemas are enabled, the server follows the operation's fragments a
second time to build the output schema. That pass has its own depth limit and
its own limit of 10,000, and it also counts inline fragments that have no type
condition.

The input schema of a tool could repeat the description of a variable, joined
with `#`, when the variable was used as an argument inside a fragment that was
spread under a nested field or inside a fragment on a member of a union. The
description is no longer repeated for those reasons.

#### Apply `@private` to every spread of a reused fragment - @gocamille

When an operation spread the same fragment in more than one place, `@private`
fields inside it were hidden from the model only at the first spread. They are
now hidden everywhere the fragment is spread.

Operations that use `@private` are now rejected when they nest fields and
fragments more than 200 levels deep, expand to more than 100,000 selections, or
contain fragments that form a cycle.

## 2.3.1 (2026-12-01)

### Fixes

#### Match app resource reads on the whole URI, not only its path - @DaleSeo #956

`resources/read` chose an app by the path of the requested URI alone. A request for `ui://other/records` returned the widget that the server lists as `ui://widget/records#<hash>`. The server now compares the scheme, host, path and query, and returns "resource not found" for any other URI. The fragment is still ignored, so a client can send a stale hash or none.

#### Keep `execute` structured content for apps exposed without the app parameter - @DaleSeo #953

When `apps.expose_without_app_param` exposes app tools on `/mcp`, the `execute` tool now returns `structuredContent` there, as it does on `/mcp?app=<name>`. Previously, the server removed it unless `overrides.enable_output_schema` was on and the client used MCP 2025-06-18 or newer. Apps that read `structuredContent`, such as apps built with `@apollo/client-ai-apps`, got empty results for every query they ran after they opened.

#### Stop rejecting exposed app tools that share a name with a `param_headers` operation - @DaleSeo #955

A tool listed under `apps.expose_without_app_param` replaces the operation of the same name. If that operation had an `overrides.param_headers` entry, the server still checked calls to the app tool for the operation's `Mcp-Param-*` header. Clients on protocol `2026-07-28` or later don't send that header for the app tool, so every call failed with HTTP 400 and JSON-RPC error `-32020`. The server no longer applies the operation's `param_headers` entry to an exposed app tool.

#### Keep the server running when a reloaded configuration fails at startup - @DaleSeo #951

With `streamable_http` transport, the server restarts in place when its configuration file changes. Before, it only checked that the new file parsed. A file that parsed but failed a later startup check stopped the server, for example when `apps.expose_without_app_param` listed a misspelled tool name.

The server now runs every startup check on the new configuration before it stops. If a check fails, the server logs the error and keeps running with its current configuration. It still stops if it can't bind the new `address` or `port`, because it can't check them until it restarts.

A second `SIGHUP` now reloads the configuration again. Before, only the first `SIGHUP` after a start or restart had an effect.

## 2.3.0 (2026-11-26)

### Features

#### Serve Streamable HTTP at the exact `transport.path` only - @DaleSeo #945

The server now serves MCP only at the exact `transport.path`, as it already did for the root path `/`. Before, a path such as `/mcp` also served MCP at every subpath such as `/mcp/anything`. Those requests now return HTTP 404.

Trailing slashes are ignored, as in Apollo Router. A request to `/mcp/` still reaches `/mcp`, and `transport.path` now accepts a trailing slash, so `/mcp/` configures the same endpoint as `/mcp`. A trailing slash in `health_check.path` is ignored the same way.

#### Serve Streamable HTTP at the root path - @DaleSeo #943

`transport.path` now accepts `/`. The server then serves MCP at `/` only, so requests to other paths never reach MCP, and the health check and OAuth protected resource metadata stay at their own paths. A deployment whose public URL is the root, or whose proxy strips a prefix such as `/mcp`, no longer needs to rewrite every request onto a subpath.

```yaml
transport:
  type: streamable_http
  path: /
```

#### Expose selected app tools without the `app` parameter - @inanna-apollo #948

A client that connects without the `app` parameter sees only server-wide operation tools, so using several apps took one connection per app. List app tools under `apps.expose_without_app_param` to add them to that connection. Each tool keeps its manifest name and opens its own app's UI.

```yaml
apps:
  expose_without_app_param:
    analytics: [usage_chart]
    records: [lookup]
```

Startup fails if two selected apps list the same tool name. If a listed tool and an operation have the same name, clients see and call the app tool, not the operation.

### Fixes

#### Hide server-wide operation tools from app tool lists - @DaleSeo #946

When a client connects to `/mcp?app=<name>`, `tools/list` now returns only the selected app's tools and, if enabled, the app-private `execute` tool. Previously, it also listed server-wide operation tools that the client could not call in app mode. Connect to `/mcp` without `?app=` to use those tools.

#### Parse stringified JSON for list and input object arguments - @alexhof-shyftplan #940

Some MCP clients send a list or input object argument as a JSON string
instead of structured JSON, and the GraphQL server rejects the request. The
server now parses such a string when the variable has a list or input object
type and the string holds a JSON object or array. Strings for other variable
types, invalid JSON, and JSON scalars are forwarded unchanged.

#### Remove the startup warning about `transport.auth.resource` and `transport.path` - @DaleSeo #944

The server no longer warns at startup when `transport.auth.resource` doesn't seem to match `transport.path`. It can't see its public URL, so the warning fired on correct setups behind a proxy. Instead, it logs the configured resource at startup, and the auth docs explain how to match it to the URL clients use.

#### Serve a single-target app's resource when the URL has no `appTarget` - @DaleSeo #947

Reading the resource of an app built for only one target failed with `Invalid apps target: no resource found for openai` (or `mcp`) unless the URL named that target. When the URL has no `appTarget`, the server now serves the one resource the app has. A target named in the URL must still match.

## 2.2.1 (2026-11-18)

### Fixes

#### Prompt argument values are no longer re-expanded

When a prompt argument value contains `{{placeholder}}` text, it now stays as
literal text in the rendered prompt instead of being filled in by a later
argument.

## 2.2.0 (2026-11-18)

### Features

#### Rate limit the OAuth token validation path - @gocamille #809

When OAuth authentication is configured, the server now rate limits requests before it validates the bearer token. Each bearer credential gets its own token bucket (10 requests per second, burst of 50 by default). Requests over the limit receive `429 Too Many Requests` with `Retry-After: 1` before any JWT parsing or JWKS lookup. Only requests that fail authentication count against the limit, so clients sharing a valid token are not throttled outside of very large concurrent bursts. Requests without a bearer credential and the OAuth discovery endpoints under `/.well-known/` are not limited.

The limiter is on by default and configured under `transport.auth.rate_limit`: `enabled` turns it off for deployments that already rate limit upstream, and `requests_per_second` and `burst` tune the limits.

To also limit each client address, enable `transport.auth.rate_limit.per_client` (see "Rate limit failed authentications per client" below).

Rejections are counted in the new `apollo.mcp.auth.rate_limit.count` metric and capacity fail-open events in `apollo.mcp.auth.rate_limit.overflow.count`. Repeated token-validation warnings are now summarised at most once every 60 seconds with a count of suppressed events, instead of one log line per failed request. Suppressed events are still logged at `DEBUG`.

#### Record client addresses on spans (opt-in) - @DaleSeo #923

Set `telemetry.exporters.tracing.client_address: true` to record the client's IP address on traces. The HTTP request span records `client.address`, `network.peer.address`, and `network.peer.port`, and MCP handler spans record `client.address` and `client.port`, as the OpenTelemetry HTTP and MCP semantic conventions recommend. Requests over stdio have no client address.

The option is off by default because an IP address is personal data in many jurisdictions. Metrics never carry these attributes. By default, the address comes from the TCP connection, so behind a reverse proxy or load balancer it is the proxy's address. To record the original client instead, list your proxies under `transport.trusted_proxies`.

#### Configurable Streamable HTTP endpoint path - @DaleSeo #914

You can now serve the Streamable HTTP transport at a path other than `/mcp` with the new `transport.path` option, for example when a gateway or ingress expects a specific path. The default stays `/mcp`.

```yaml
transport:
  type: streamable_http
  path: /v1/agents
```

If you use auth, keep `transport.auth.resource` in line with the new path, for example `https://mcp.example.com/v1/agents`, so that clients accept the OAuth protected resource metadata. The server logs a warning at startup when the two don't match.

#### Record OpenTelemetry MCP and GenAI attributes on tool call spans - @DaleSeo #898

The `tools/call` span now records attributes from the OpenTelemetry semantic conventions for MCP: `mcp.method.name` (`tools/call`), `gen_ai.operation.name` (`execute_tool`), and `gen_ai.tool.name`. When the tool result has `isError: true`, the span also records `error.type` as `tool_error`, and when the call fails with a JSON-RPC server error, it records the error code. In both cases, the span status is set to error. The existing `apollo.mcp.*` attributes are unchanged.

Set `telemetry.exporters.tracing.gen_ai_content: true` to also export the tool call's input and output as `gen_ai.tool.call.arguments` and `gen_ai.tool.call.result`, which observability platforms such as Langfuse show as the call's input and output. They're off by default because they may contain sensitive data. `gen_ai.tool.call.result` is recorded only for a successful call.

Omitting `tool_name`, `tool_arguments`, or `tool_result` with `omitted_attributes` also removes the matching `gen_ai.*` attribute, even when `gen_ai_content` is enabled.

#### Add JSON log output and `span_id` to log lines - @DaleSeo #907

A new `logging.format` option selects the log output format. `text` (the default) keeps today's human-readable output. `json` writes one JSON object per line, with `timestamp`, `level`, `target`, the current span's name as `span`, and the event's fields as top-level keys, so log pipelines can parse lines without regular expressions. JSON output never contains ANSI styling.

Log lines emitted inside a span now include the span's `span_id` next to its `trace_id`. In `text` format, the prefix is `trace_id=<hex> span_id=<hex>`. In `json` format, both are top-level keys. Lines outside a span have neither. Existing deployments see no change other than the added `span_id`.

#### Name MCP handler spans per the MCP semantic conventions - @DaleSeo #926

MCP handler spans now follow the OpenTelemetry MCP semantic conventions: each one is named after its MCP method and has span kind `SERVER` instead of `INTERNAL`. A `tools/call` span adds the tool name, and a `prompts/get` span adds the prompt name. When a request fails with a caller error, such as an unknown tool, or `omitted_attributes` lists `tool_name`, the name is the method alone. As the [telemetry docs](https://www.apollographql.com/docs/apollo-mcp-server/telemetry#semantic-conventions) note, handler span names are experimental: they track the MCP semantic conventions, which are still in development, so they may change in a future release.

**Migration**: Update any dashboard, alert, or query that filters on the old span names. To match a handler span by method regardless of its target, filter on the `mcp.method.name` attribute instead. Text and JSON logs keep the old span names.

| Before | After |
| --- | --- |
| `call_tool` | `tools/call {tool name}` |
| `get_prompt` | `prompts/get {prompt name}` |
| `list_tools` | `tools/list` |
| `list_resources` | `resources/list` |
| `list_resource_templates` | `resources/templates/list` |
| `read_resource` | `resources/read` |
| `list_prompts` | `prompts/list` |
| `set_level` | `logging/setLevel` |
| `listen` | `subscriptions/listen` |
| `initialize` | `initialize` (unchanged) |

Each MCP request over Streamable HTTP now has two `SERVER` spans: the HTTP request span, and the MCP handler span nested under it or parented by `_meta` trace context. Queries that assumed one `SERVER` span per request should also filter on `http.request.method` or `mcp.method.name`.

#### Record `mcp.method.name` on every MCP handler span - @DaleSeo #908

Every MCP handler span, not just `tools/call`, now records the request's method as `mcp.method.name`, as the OpenTelemetry semantic conventions for MCP require.

#### Record the recommended MCP attributes and links on every MCP handler span - @DaleSeo #917

Every MCP handler span now also records what the OpenTelemetry semantic conventions for MCP recommend for requests:

- `mcp.protocol.version` holds the request's MCP protocol version. On the `initialize` span, it's the version the server negotiated rather than the one the client asked for.
- `network.transport` is `tcp` for Streamable HTTP or `pipe` for stdio. Streamable HTTP requests also record `network.protocol.name` and `network.protocol.version`.
- `mcp.session.id` holds the session ID for a request on a session, the same value the HTTP request span records as `apollo.mcp.session_id`. Omitting `session_id` with `omitted_attributes` also omits `mcp.session.id`. Neither attribute is recorded for a request using protocol version `2026-07-28` or later, which has no session: the HTTP request span used to record whatever `Mcp-Session-Id` header such a request carried.
- When `_meta.traceparent` parents a handler span, the span links to the HTTP request span it arrived on, or to the `traceparent` header's context when that span is filtered out.

#### Record MCP request attributes and server errors on every MCP handler span - @DaleSeo #911

Every MCP handler span now records the attributes that the OpenTelemetry semantic conventions for MCP require for requests:

- `jsonrpc.request.id` holds the JSON-RPC request ID on every handler span. Omitting `request_id` with `omitted_attributes` also omits `jsonrpc.request.id`.
- `rpc.response.status_code` holds the JSON-RPC error code when a handler returns an error response.
- `error.type` and an error span status mark a handler that fails with a server error, not just `tools/call`. Errors caused by the caller, such as an unknown method or invalid parameters, leave the status unset.
- `mcp.resource.uri` holds the resource URI on the `resources/read` span, and `gen_ai.prompt.name` holds the prompt name on the `prompts/get` span.

#### Emit the `mcp.server.operation.duration` metric - @DaleSeo #913

The server now emits `mcp.server.operation.duration`, the request duration histogram from the OpenTelemetry semantic conventions for MCP. It records every MCP request in seconds, except `ping`, `server/discover`, and `completion/complete`, with `mcp.method.name`, `mcp.protocol.version`, the network attributes for the transport, the tool or prompt name, and `error.type` and `rpc.response.status_code` when the request fails. The existing `apollo.mcp.*` metrics are unchanged.

#### Follow the caller's sampling decision for traces - @DaleSeo #910

Trace sampling is now parent-based by default. When a request carries a trace context, in a `traceparent` header or in MCP `_meta`, Apollo MCP Server follows the caller's sampling decision, and the configured `sampler` applies only to requests that start a new trace. This keeps traces complete across services and lets you force a trace while troubleshooting by sending a `traceparent` with the sampled flag (`01`), even with a low sampling ratio.

This changes behavior when callers send trace context: a sampled parent is now always recorded, and an unsampled one is never recorded, whatever `sampler` is set to. Set `telemetry.exporters.tracing.parent_based_sampler: false` to keep the previous behavior.

#### Rate limit failed authentications per client - @DaleSeo #937

The new `transport.auth.rate_limit.per_client` option gives each client address its own rate-limit bucket, alongside the bucket for each bearer credential. A client that sends a new fabricated token on every request is now limited too. The client bucket uses the same `requests_per_second` and `burst`, and counts only requests that fail authentication. An IPv6 client is limited by its `/64` prefix. Behind a reverse proxy or load balancer, list it under `transport.trusted_proxies` so the limit applies to the original client instead of the proxy. The option is off by default, because without `trusted_proxies`, every client behind a proxy shares one bucket.

```yaml
transport:
  type: streamable_http
  trusted_proxies:
    - 10.0.4.0/24
  auth:
    rate_limit:
      per_client: true
```

#### Record prompt arguments on `prompts/get` spans - @DaleSeo #925

With `telemetry.exporters.tracing.gen_ai_content` enabled, the `prompts/get` span now records each argument the prompt declares as `gen_ai.prompt.variable.<name>`, following the OpenTelemetry MCP semantic conventions. The server skips arguments the prompt doesn't declare, so clients can't add attribute names. Prompt arguments can carry sensitive data, so they're off by default like the other GenAI content attributes.

If you already enable `gen_ai_content`, prompt arguments are exported after you upgrade. `omitted_attributes` can't remove them, so disable `gen_ai_content` if they must stay out of your traces.

#### Record the original client behind trusted proxies - @DaleSeo #930

The new `transport.trusted_proxies` option lists the reverse proxies and load balancers in front of the server, as CIDR ranges or single IP addresses. With `telemetry.exporters.tracing.client_address` enabled, a request from a trusted proxy records the client it names in `X-Forwarded-For` as `client.address`, instead of the proxy's address. `network.peer.address` and `network.peer.port` still record the proxy. The server ignores `X-Forwarded-For` from any other peer, so callers can't choose their recorded address. The list is empty by default, which keeps the current behavior.

```yaml
transport:
  type: streamable_http
  trusted_proxies:
    - 10.0.4.0/24 # the load balancer subnet
```

### Fixes

#### Stop exporting per-operation startup spans at the default log level - @DaleSeo #891

The spans that Apollo MCP Server creates while it turns each GraphQL operation into an MCP tool (`load_tool`, `operation_defs`, `tool_description`, `get_json_schema`, and others) are now `DEBUG`-level spans. At the default `INFO` log level, they're no longer exported to your tracing backend, so a large operation set no longer floods traces at startup and on every hot reload. To see them again, set `logging.level` to `debug`.

#### Don't require `@include`/`@skip`-gated fields in `outputSchema` - @alexhof-shyftplan #927

`outputSchema` listed every non-null selected field in `required`, including fields gated by `@include(if:)` or `@skip(if:)` on the field, an inline fragment, or a fragment spread. GraphQL omits those fields from the response when the condition excludes them, so clients that validate tool results against `outputSchema` rejected valid responses. Such fields are now left out of `required` unless the same response key is also selected without a condition. When a gated selection shares its response key with another selection, its nested fields are not required either. Literal `@include(if: true)` and `@skip(if: false)` still count as unconditional. Field types are unchanged.

#### Apply variable defaults when a tool argument is null - @alexhof-shyftplan #939

A variable with a default value is exposed as an optional, nullable tool argument. When a client sent an explicit `null` for such an argument, the `null` was forwarded and overrode the default. For a `Boolean` used in `@include(if:)` or `@skip(if:)`, this made the GraphQL server reject the request. The server now omits `null` arguments for variables that declare a default, so the default applies. `null` arguments for variables without a default are still forwarded unchanged.

#### Default the OTLP exporter `protocol` to `grpc` - @DaleSeo #921

The `protocol` of the trace and metrics OTLP exporters was documented as defaulting to `grpc`, but the server refused to start without it. It's now optional and defaults to `grpc`, and the configuration JSON schema no longer requires it. The `endpoint` of both exporters is required, and the docs no longer list a default for it.

#### Rebuild the `search` index when the schema changes - @asaunin #936

The `search` tool indexed the schema once at startup. When the schema changed while the server was running (a local schema file edit, an Uplink or GraphOS update), `introspect`, `validate` and `execute` saw the new schema, but `search` kept answering from the old index: it missed added types and still returned removed ones until the server restarted. The index is now rebuilt on every schema update.

#### Explain empty `search` results - @DaleSeo #931

The `search` tool now returns a text message that names the search terms when no type matches them, so clients can tell "nothing matched" apart from a dropped result. Calling `search` with an empty `terms` list now returns a tool error. Before, both cases returned a successful result with no content.

#### Trace MCP Tasks requests - @DaleSeo #909

The `tasks/get`, `tasks/cancel`, and `tasks/update` handlers now create spans like every other MCP handler, so task polling and cancellation show up in traces with the request's trace context. Each span records `mcp.method.name`. The task ID is never recorded, because it can act as a bearer handle.

#### Add the mapped type to custom scalar references - @alexhof-shyftplan #932

A custom scalar mapped through `custom_scalar_map` is referenced with a bare `$ref` in input schemas. Clients that do not dereference `$ref` cannot tell how to serialize its value. The reference now carries the mapped `type`, such as `{"type": "string", "$ref": "#/definitions/Date"}`, like enum and input object references already do. Scalars without a mapping keep a bare `$ref`.

#### Emit `type` alongside `$ref` for input-object and enum variables - @alexhof-shyftplan #838

The JSON Schema emitted for a bare input-object variable used to be `{ "$ref": "#/definitions/<Name>" }`, with no `type` sibling. In strict draft-07 that is correct: the referenced schema is authoritative, and any sibling to `$ref` is ignored.

Some MCP clients — including the transport used by VS Code's Copilot MCP integration — do not dereference `$ref` before deciding how to serialise a tool argument, and fall through to `JSON.stringify` on whatever value the caller provides. The GraphQL server then rejects the stringified payload with `Expected type <Name> to be an object`, and the mutation never reaches the schema. Array-of-input-object variables are unaffected because the property node already carries `"type": "array"`.

This changeset adds `"type": "object"` next to the `$ref` for a single input-object variable, and the corresponding `"type": "string"` for a single enum variable. Correctly dereferencing clients ignore the sibling and continue to use the full schema in `definitions`.

#### Update rmcp to 3.8.0 - @DaleSeo #912

With `stateful_mode` enabled, a Streamable HTTP POST that has no `Mcp-Session-Id` header and is not `initialize` is now rejected with HTTP 400 instead of 422, matching the spec and the existing response for GET and DELETE.

The update also picks up rmcp's transport and model fixes from 3.6.0 through 3.8.0, including a per-request tool schema lookup in the Streamable HTTP server and stricter rejection of malformed JSON-RPC messages.

## 2.1.0 (2026-10-23)

### Features

#### Configure where apps and prompts are loaded from - @HunterLarco #860

The directories the server reads MCP Apps and prompts from can now be set in the config file, matching the other file inputs such as `schema.path`, `operations.paths`, and `rhai.scripts`:

```yaml
apps:
  path: path/to/apps
prompts:
  path: path/to/prompts
```

Both accept absolute paths or paths relative to the process working directory, and can also be set with the `APOLLO_MCP_APPS__PATH` and `APOLLO_MCP_PROMPTS__PATH` environment variables. They default to `apps` and `prompts`, so existing deployments are unaffected.

#### Disable ANSI styling for non-terminal log output - @DaleSeo #886

Apollo MCP Server now emits ANSI-styled logs only when the output stream is connected to a terminal. Redirected output and configured log files use plain text, and a non-empty `NO_COLOR` environment variable disables ANSI styling for terminal output.

A non-empty `FORCE_COLOR` or `CLICOLOR_FORCE` environment variable (other than `0`) now enables ANSI styling even when the output isn't a terminal, useful for CI log viewers such as GitHub Actions that render ANSI from piped output. `NO_COLOR` takes precedence when both are set.

A new `logging.ansi` config key (`auto` | `always` | `never`, default `auto`) lets operators override terminal detection and all of the above environment variables explicitly. `always` also applies ANSI styling to configured log files.

#### Return MCP Tasks for slow GraphQL calls - @inanna-apollo #889

GraphQL tool calls that take longer than a configurable threshold can now return an [MCP Tasks](https://tasks.extensions.modelcontextprotocol.io/seps/2663-tasks-extension) handle. Clients then poll `tasks/get` for the result or stop the call with `tasks/cancel`. The feature is off by default. It applies only to clients that declare Tasks support:

```yaml
tasks:
  enabled: true
  detach_after_ms: 1000
```

Tasks are held in server memory, and fast calls return their results as before.

#### Stop defaulting `deployment.environment.name` to `development` - @DaleSeo #878

Telemetry no longer sets `deployment.environment.name=development` when `ENVIRONMENT`
is unset. The attribute is now omitted unless `ENVIRONMENT` or `OTEL_RESOURCE_ATTRIBUTES`
sets it. Before, production deployments that didn't set `ENVIRONMENT` were reported as
`development`.

**Behavior change:** if your dashboards, monitors, or filters rely on `env:development`,
set the environment explicitly, for example
`OTEL_RESOURCE_ATTRIBUTES=deployment.environment.name=development`.

`service.name`, `service.version`, and `deployment.environment.name` now follow one
precedence rule: server config (`telemetry.service_name`, `telemetry.version`,
`ENVIRONMENT`) wins over `OTEL_SERVICE_NAME` and `OTEL_RESOURCE_ATTRIBUTES`, which win
over defaults. Before, `OTEL_RESOURCE_ATTRIBUTES` silently overrode `telemetry.version`
and `ENVIRONMENT`. The server now logs a startup warning when the two sources disagree.

#### Mirror operation variables into `Mcp-Param-*` headers - @DaleSeo #879

A new `overrides.param_headers` config key maps an operation's variables to SEP-2243 header names. The server annotates the matching tool parameters with `x-mcp-header`, so clients on protocol `2026-07-28` or later send each value in an `Mcp-Param-{name}` header as well as the body. A proxy can then route, meter, or authorize on the value without parsing the body.

The server rejects a `tools/call` whose `Mcp-Param-*` header is missing or doesn't match the body with HTTP 400 and JSON-RPC error `-32020`. Header names must be unique HTTP tokens, and annotated variables must be `String`, `ID`, `Int`, `Boolean`, enum, or a custom scalar with a `string`, `integer`, or `boolean` schema. The server doesn't load an operation whose entry breaks these rules.

#### Publish to crates.io - @DaleSeo #882

Apollo MCP Server is now published to crates.io, so it can be built from source through a crates.io mirror:

```sh
cargo install --locked apollo-mcp-server
```

`--locked` builds with the same dependency versions that were tested for the release. It matters most for 2.0.0 and 1.20.0, which were published before this release and don't pin the internal crates to exact versions.

The supporting crates (`apollo-mcp-registry`, `apollo-mcp-rhai`, and `apollo-schema-index`) are published alongside it as internal dependencies. They are not a stable public API and may change in any release.

### Fixes

#### Return an error when introspecting an unknown type - @RaphaelFakhri #885

The `introspect` tool now returns a tool error that names the requested type when the type isn't in the schema. When a type differs only in letter case, the error suggests the correct name. Before, it returned an empty successful result, so clients couldn't tell a mistyped or missing type from a type with nothing to show.

#### Accept an array-valued `scope` claim - @jacobstringfellow #896

The server now accepts a JWT whose `scope` claim is an array of strings, as well as a space-separated string. Duende IdentityServer emits `scope` as an array by default. Before, such a token failed to deserialize and the server returned HTTP 401 even when the issuer, audience, signature and expiry were all valid.

## 2.0.0 (2026-10-05)

### Breaking Changes

#### Apollo MCP Server 2.0

Apollo MCP Server 2.0 adds support for MCP protocol `2026-07-28` while continuing to serve clients on earlier protocol versions. The major version reflects how much the MCP specification and the server have changed since 1.0.

Highlights since 1.0:

- MCP `2025-11-25` (1.16.0) and `2026-07-28` (2.0.0) support, including `server/discover`, `subscriptions/listen`, cache hints, and standard request headers. Tool output schemas and structured content arrived in 1.4.0.
- MCP Apps and OpenAI Apps SDK support (1.8.0), and prompts defined in Markdown files (1.13.0).
- Rhai scripting for request hooks (1.10.0), with hot reloading for scripts (1.11.0) and the config file (1.12.0).
- OAuth scope enforcement with `insufficient_scope` (1.4.0), metadata discovery (1.6.0), step-up authorization (1.10.0), issuer validation (1.15.0, 1.17.0), per-operation scope alternatives, and configurable token validation skips (1.18.0).
- Header forwarding to the GraphQL API (1.1.0) and distributed trace context propagation (1.4.0, 2.0.0).

Upgrading from 1.20.0 doesn't require configuration changes. Review Rhai scripts that write to variables declared at the top level of `main.rhai`, since each hook invocation now gets its own copy of those variables.

If you're upgrading from an earlier 1.x release, these changes may also need attention:

- 1.1.0: The default port changed from `5000` to `8000`.
- 1.5.0: The SSE transport was removed. Use `streamable_http`.
- 1.6.0: GraphQL API failures and input validation errors are returned as tool execution errors with `isError: true`.
- 1.7.0: Host header validation is enabled by default for `streamable_http`. Add hostnames other than localhost to `transport.host_validation.allowed_hosts`.
- 1.7.0 and 1.17.0: Invalid or misplaced configuration, such as `auth` at the top level or under `stdio`, fails at startup instead of being ignored.
- 1.14.0: `transport.auth.servers` entries are published as written, so each must exactly match its authorization server's `issuer`.
- 1.18.0: Nullable inputs in generated tool schemas use `anyOf` with a `null` alternative. `allow_anonymous_mcp_discovery` is deprecated in favor of `transport.auth.skip_token_validation.methods`.
- 1.20.0: Schemas are validated against the GraphQL September 2025 rules, so a schema that loaded before can be rejected at startup.

### Features

#### Support MCP protocol 2026-07-28

Declare support for MCP 2026-07-28, enabling subscriptions/listen, cache hints,
and standard request headers. Modern responses include resultType: "complete";
missing resources return -32602 and unknown methods return HTTP 404 with -32601.
Older supported protocol versions remain available.

#### Run Rhai hooks concurrently instead of behind an exclusive lock

A Rhai hook that blocked on an HTTP call could hang the server. Every hook call took an exclusive lock on the shared engine and held it for the whole script, blocking the waiting calls' tokio worker threads until none was left to finish the in-flight request; three concurrent tool calls were enough on a two-core deployment. Hooks now run against a snapshot of the engine with no lock held, and a reload swaps in a freshly compiled engine so hooks already in flight keep running against the scripts they started with. Hook bodies for concurrent requests now genuinely run in parallel, where the lock used to serialize them, so a hook that performs side effects can no longer assume it is the only one running.

Each hook invocation now gets its own copy of the variables declared at the top level of `main.rhai`. Hooks still read the values captured at load time, but a value a hook writes to one is discarded when the hook returns instead of reaching later calls, the experimental `on_startup` hook included. Variables that a top-level closure captured are copied too, so concurrent calls never read each other's values, and the closure keeps the value from load time. A script that kept a cached token or a counter there loses those writes with no error and no log, hence the minor bump.

### Fixes

#### Omit empty `_meta.ui` from MCP App resources

When an app manifest sets no CSP or widget settings, `resources/read` no longer returns `"_meta": {"ui": null}`. MCP Apps requires `_meta.ui` to be an object when present, so hosts that validate resource metadata could reject the app.

#### Return GraphQL operation tools in deterministic order

Predefined GraphQL operation tools in `tools/list` are now sorted alphabetically by operation name using case-sensitive lexicographic ordering. With unique operation names, the order remains stable across repeated calls and schema or operation reloads with the same operations, supporting client-side tool-list caching and LLM prompt cache reuse. Operations with equal names retain their source order. Built-in and app tools retain their existing order after the predefined operations.

#### Support serving the health check on its own address/port

`health_check.listen` is a new, optional config field that serves the health check on its own
socket instead of merging it into the main `streamable_http` listener. This mirrors how the
Apollo Router exposes a separate health-check listen address, and is useful when infrastructure
like a Kubernetes readiness probe expects a dedicated port, for example one that isn't exposed
through your ingress.

```yaml
health_check:
  enabled: true
  listen: 0.0.0.0:8088
```

When unset (the default), behaviour is unchanged: the health check is served on the same port as
the rest of the server.

#### Validate generated GraphQL tool schemas against JSON Schema 2020-12

Repeated non-null selections no longer create duplicate `required` entries.
Output schemas now validate fields selected through nested, named, and inline
fragments on unions and interfaces together, while accepting members with no
matching fragment and rejecting incompatible member-key combinations.
Regression tests check generated input and output schemas against Draft 2020-12
and through MCP `tools/list`.

#### Reject `logging/setLevel` under protocol 2026-07-28

Prepare `logging/setLevel` to return JSON-RPC method-not-found (`-32601`) for
protocol 2026-07-28 and later, with HTTP 404 over Streamable HTTP. Older protocol
versions retain the empty-success no-op. The server continues to omit the logging
capability and does not emit MCP logging notifications.

This change does not enable protocol 2026-07-28: the production version cap remains
2025-11-25 until the broader protocol support is enabled separately.

#### Use `Mcp-Name` headers for tool exceptions and per-operation scopes

For SDK-known protocol versions from `2026-07-28` onward, the auth middleware now reads the `tools/call` tool name from `Mcp-Name` instead of the body, for both `skip_token_validation.tools` and `overrides.required_scopes`. Authenticated tool calls no longer buffer the body in the auth middleware when their headers are usable. A tokenless request with a missing or malformed `Mcp-Method` or `Mcp-Name` is rejected. Older protocol versions keep the 16 KiB body peek.

Also updates `rmcp` to 3.5.0, which rejects repeated SEP-2243 headers and validates `Mcp-Method` on `initialize`, so the server's own checks for both are removed.

#### Propagate MCP request trace context

Read W3C `traceparent`, `tracestate`, and `baggage` from incoming request `_meta`
over stdio and Streamable HTTP. Valid metadata trace context parents the MCP
handler span directly; otherwise HTTP span parentage is retained. Metadata
baggage replaces HTTP baggage when present, and safe context propagates to
downstream GraphQL requests. Invalid telemetry values do not fail requests.
Context propagation and Rhai trace-ID correlation also work when logging
filters disable request spans.

#### Keep word spacing in minified descriptions

Minified `introspect` and `search` results previously removed all whitespace from type, field, argument, and input field descriptions and `@deprecated` reasons, merging words together. Each whitespace run now collapses to a single space and leading and trailing whitespace is trimmed, so descriptions stay compact and readable.

#### Include cache hints on resource template lists

Empty `resources/templates/list` responses now include the configured `ttlMs`
and private `cacheScope` for MCP 2026-07-28 clients. Earlier protocol versions
retain their existing response shape.

#### Update rmcp to 3.5.1

On protocol `2026-07-28`, errors such as an unknown tool, an unknown prompt, a missing prompt argument, or a missing resource are now sent with HTTP 200 as in-band JSON-RPC `-32602` errors. Previously they were sent with HTTP 400, which a client could mistake for a legacy server and fall back to `initialize`. Requests with malformed `_meta` are still rejected with HTTP 400.

Remote app resource reads now include `ttlMs: 0` and `cacheScope: "private"` for `2026-07-28` clients instead of omitting cache hints, which the protocol requires on every `resources/read` result.

#### Don't reject an unauthenticated 2026-07-28 GET with 401 when `stateful_mode` is true

With `transport.auth` configured and `stateful_mode: true` (the default), an unauthenticated `GET` on the MCP endpoint that sends `Mcp-Protocol-Version: 2026-07-28` now returns 405 instead of 401. Protocol 2026-07-28 has no sessions, so the transport never serves that `GET`, whatever `stateful_mode` says. This is the same correction already made for `stateful_mode: false`.

`stateful_mode` only affects clients on protocol versions before 2026-07-28, and their behavior is unchanged: an unauthenticated `GET` without a version header, or with an older or unrecognized version, still returns 401.

#### Send stdio transport logs to stderr

When `transport.type` is `stdio` and `logging.path` is not set, log output is written to stderr instead of stdout. The stdio transport reserves stdout for MCP JSON-RPC messages, and log lines on stdout could corrupt the message stream for MCP clients. The `streamable_http` transport continues to log to stdout.

#### Report unknown tools as invalid params

Calling a tool that doesn't exist now returns JSON-RPC error `-32602` (Invalid params), as the MCP tools specification requires. Previously the server returned `-32601` (Method not found). On the `2026-07-28` Streamable HTTP transport, `-32601` is sent with HTTP 404, which tells a client that the server doesn't implement `tools/call` at all.

## 1.20.0 (2026-09-24)

### Features

#### Validate schemas with the GraphQL September 2025 rules

MCP Server now parses schemas with apollo-compiler 2.0, pinned to `2.0.0-beta.1`, which follows the GraphQL September 2025 specification. Schemas you provide directly are validated against its stricter rules, so one that loaded before can now be rejected at startup or on hot reload. For example, `@deprecated` on a required argument, a default value that doesn't match its type, or one object type used for more than one root operation is now an error. Federation already validates the API schema it derives from a supergraph, so rule violations there are logged as warnings instead of preventing the server from starting.

#### Use operation and variable descriptions in tool definitions

Operations and their variables can now carry descriptions, as defined by the GraphQL September 2025 specification. An operation's description becomes the tool description, ahead of leading `#` comments; config-level `overrides.descriptions` still take priority over both. A variable's description becomes its input property description, ahead of a `#` comment on the variable and the schema's argument description. A variable description applies to the variable as a whole; describing individual fields of an input object isn't supported.

Descriptions on operations, fragments, and variables are removed before an operation is sent to the GraphQL endpoint, so endpoints whose parsers predate the syntax, including the Apollo Router, keep working.

#### Advertise a server icon in `initialize`

Server operators can now configure `server_info.icons`, letting the MCP
`initialize` response advertise one or more icons that clients render
alongside the server's name. Each entry mirrors the fields of the MCP
[`Icon`](https://modelcontextprotocol.io/specification/2025-11-25/schema#icon)
object: `src`, `mime_type`, `sizes`, and `theme`. No icon is advertised
by default.

### Fixes

#### Annotate built-in introspection tools

The built-in `introspect`, `search`, `validate`, and `execute` tools now expose MCP `ToolAnnotations`. Schema-only tools are marked read-only, non-destructive, and idempotent. `execute` is read-only unless `mutation_mode` is `all`, and is always marked open-world because it calls the configured GraphQL endpoint.

#### Annotate the built-in `explorer` tool

The `explorer` tool now exposes MCP `ToolAnnotations` alongside the other built-ins: read-only, non-destructive, idempotent, and closed-world, since it only formats an Apollo Explorer URL and reaches nothing. Clients that gate auto-approval on `readOnlyHint` no longer prompt for it.

The docs now describe the `explorer` tool itself, and note that `overrides.annotations` applies to operation tools only — an entry named after a built-in tool is ignored.

#### Use method headers for anonymous discovery when the protocol validates them

Anonymous method matching now prefers `Mcp-Method` for SDK-known protocol versions from `2026-07-28` onward, avoiding auth middleware body buffering when the header decides access. Older versions and requests without that header retain the 16 KiB body peek. Tool-name exceptions still inspect the body. The server's advertised protocol versions are unchanged.

The deprecated `allow_anonymous_mcp_discovery` flag retains its existing method list; its documentation and deprecation guidance now also list the already-supported `server/discover`. A local initialization check rejects contradictory method headers to cover rmcp's handshake exemption.

#### Delegate protocol version negotiation to rmcp

This server negotiated the `initialize` protocol version itself, echoing the client's requested version when supported and otherwise falling back to the newest revision it implements. rmcp 3.3.0 exposes that same rule through `ServerHandler::negotiate_initialize`, so the local copy has been removed in favor of the SDK's, along with the hand-filtered list of supported versions that `ProtocolVersion::known_up_to` now derives.

Negotiated versions are unchanged on every transport: a supported version is still echoed back, and anything newer or unrecognized still falls back to the newest revision this server implements.

#### Export the standard HTTP server metrics again

`axum-otel-metrics` supplies the server's `http.server.*` metrics, and it takes
its meter from `opentelemetry::global`. It was pinned to a version built
against OpenTelemetry 0.30 while the server runs 0.32, and each major version
of that crate keeps its own global, so the layer recorded into a no-op provider
and nothing reached the configured exporter. Every metric the telemetry docs
attributed to that library was missing.

Upgrading `axum-otel-metrics` to 0.14.1 collapses the two OpenTelemetry
versions into one, and the metrics now reach the provider the server installs.
The documented names change with it: the duration histogram follows the current
conventions as `http.server.request.duration` rather than `http.server.duration`,
and `http.server.request.body.size` and `http.server.response.body.size` are
emitted alongside `http.server.active_requests`.

#### Emit a standards-compliant HTTP `SERVER` span for inbound requests

The span wrapping every request to the MCP endpoint was exported as `INTERNAL` and carried its HTTP data under names of this server's own invention, so backends that derive request and error metrics from span kind and status under-counted requests and missed server errors. That span is now a `SERVER` span named `{method} {route}`, with its status set to error on a 5xx response, following the OpenTelemetry [HTTP server span conventions](https://opentelemetry.io/docs/specs/semconv/http/http-spans/#http-server-span).

Collector rules, dashboards and monitors that match the old span need to change:

| Before | After |
| --- | --- |
| span name `mcp_server` | `{method} {route}`, for example `POST /mcp` |
| span kind `INTERNAL` | `SERVER` |
| `method` | `http.request.method` |
| `uri` | `url.path` |
| `status_code`, a string such as `"200 OK"` | `http.response.status_code`, the integer `200` |
| `session_id` | `apollo.mcp.session_id` |

The span also carries `server.address`, `server.port`, `user_agent.original`, `network.protocol.version`, `error.type` on a 5xx response, and `http.request.method_original` for a method outside the conventions' set — such a request reports `http.request.method` as `_OTHER` and is named `HTTP {route}`.

Requests that stream a response — every tool call — now report the full request duration rather than the time to the response head, because the span stays open until the body finishes. This is the duration the span should always have carried, but it is several times larger than the old one, so alert thresholds and latency panels built on the previous number need re-baselining. A `GET` on the MCP endpoint is unaffected: it is the session's standing server-to-client stream, and its span still ends at the response head.

Trace context propagation, baggage handling and the rest of the span tree are unchanged.

#### Prepare tool-change subscription streams

Add request-scoped tool-list change subscriptions in preparation for MCP 2026-07-28 support. The supported protocol version and legacy notification behavior are unchanged.

## 1.19.0 (2026-09-11)

### Features

#### Prepare configurable cache hints for MCP list and read responses

Add `caching.ttl_ms` (default: 300,000 milliseconds) to configure SEP-2549 cache hints for `tools/list`, `resources/list`, `resources/read`, and `prompts/list`. Remote app resource reads omit cache hints. Cache scope is always `private` when hints are provided because response visibility can depend on authentication scope.

Hints require negotiated MCP protocol version `2026-07-28` or newer. The server currently caps negotiation at `2025-11-25`, so this is preparatory support: clients will not receive cache hints until the server implements and negotiates the required protocol revision.

### Fixes

#### Send tool-change notifications from service-owned tasks

Replace shared MCP peer tracking with service-owned tool-change notification tasks. Slow clients no longer delay catalog updates or other clients, and a slow send no longer permanently disables notifications after five seconds. Legacy session teardown releases notification resources. Catalog invalidations registered during initialization are retained until the initialized notification starts delivery, preventing missed updates while callbacks are scheduled.

Existing sessionless HTTP behavior and supported protocol versions are preserved.

#### Don't reject an unauthenticated GET with 401 on a stateless streamable-HTTP transport

With `transport.auth` configured and `stateful_mode: false`, an unauthenticated `GET` on the MCP endpoint now returns 405, matching what it already returned once a credential skipped validation, instead of 401. That route was never served in stateless mode regardless of a credential, so the 401 protected nothing on the wire. It did have a client-visible effect: at least one MCP client reads a 401 on that GET as "this server requires authentication" and hides every tool, including tools `transport.auth.skip_token_validation` was configured to expose without a token.

A stateful transport's GET is unaffected: it still returns 401 when unauthenticated, because that GET carries the real server-to-client stream and must stay protected.

## 1.18.0 (2026-09-09)

### Features

#### Configure which requests skip OAuth token validation

`transport.auth.skip_token_validation` lists requests that skip bearer token validation, keyed on the JSON-RPC method name, the tool named by a `tools/call`, or an HTTP header name such as `x-api-key`. `tools/call`, `resources/read`, `resources/subscribe`, `resources/unsubscribe`, `prompts/get`, and `completion/complete` are rejected from the method list, since each names one of many items through a request parameter the list can't see; `authorization` is rejected from the header list, since it could never match. A `tools/call` carrying an `?app=` query parameter never matches the tool list either, because the server dispatches that app's own tool rather than the named operation. Every list applies only when the request carries no `Authorization` header, so a caller that presents a token is always validated and an expired token is rejected even on a listed method, tool, or header. A tokenless request with a body too large or malformed to inspect no longer fails outright on that alone: it still gets the normal 401 challenge instead of a 413 or 400, since it was never going to succeed without a token.

This lets a deployment keep public tools reachable without a token, and lets a non-OAuth credential such as an API key coexist with OAuth, authenticated by a later layer.

`allow_anonymous_mcp_discovery` is deprecated in favor of `skip_token_validation.methods`, which it now maps onto (`initialize`, `tools/list`, `resources/list`) with a startup warning. Setting both is a startup error.

#### Support per-operation scope alternatives

`overrides.required_scopes` now accepts nested scope lists for per-operation authorization. Flat lists keep their existing behavior and require every listed scope. Nested lists define alternatives: each inner list is an AND group, and the outer list is OR.

This lets a single operation accept scope rules such as either `user:write` plus `tenant:admin`, or `admin`, while preserving existing flat-list configurations and flat-map builder inputs.

When a per-operation `403` is returned for a nested requirement, the `WWW-Authenticate` header's `scope` auth-param always names the complete first-listed alternative, regardless of the presented token, and its `scope_mode` auth-param always reports `require_all` regardless of the globally configured `scope_mode`.

If you embed Apollo MCP Server as a library, `Server::builder()`'s `required_scopes` parameter now takes `impl Into<OperationScopeRequirements>` instead of `HashMap<String, Vec<String>>` directly. Existing `HashMap<String, Vec<String>>` call sites keep working unchanged through that conversion.

#### Support the `server/discover` RPC

The server now answers `server/discover`, the RPC MCP 2026-07-28 requires for up-front protocol version selection. Clients can call it before any other request — including as the opening message on stdio, where it doubles as a backward-compatibility probe — without first establishing a session.

The response advertises the same capabilities the `initialize` response returns, lists the protocol versions the server implements, and carries the server's implementation metadata — name, version, title, website URL, and description — sourced from the `server_info` configuration key. Note that discovery carries this metadata in the result's `_meta` under `io.modelcontextprotocol/serverInfo` rather than a top-level field.

`server/discover` can now be listed in `skip_token_validation.methods` to allow it without authentication, and the deprecated `allow_anonymous_mcp_discovery` flag now folds it in alongside `initialize`, `tools/list`, and `resources/list`, since `server/discover` may be a client's first MCP request.

The newest protocol version the server negotiates remains `2025-11-25`. Answering `server/discover` does not by itself make the server conformant with `2026-07-28`: that revision also replaces the standalone notification stream with `subscriptions/listen`, which this server does not yet implement. Advertising `2026-07-28` while the server announces `tools.listChanged` would promise change notifications it has no way to deliver, so the supported-version list stays capped until that work lands.

### Fixes

#### Report config file errors against the file instead of `APOLLO_MCP_` environment variables

A validation error in a YAML config file was reported as coming from the environment whenever an `APOLLO_MCP_<SECTION>__*` variable was set for the same top-level section. With `APOLLO_MCP_TRANSPORT__PORT` set, a config file missing `transport.auth.resource` failed with ``missing field `resource` for key "TRANSPORT" in `APOLLO_MCP_` environment variable(s)``, sending operators to look through their deployment environment rather than the file that actually had the problem. Figment tags a section assembled from several providers with whichever provider won precedence, and the environment always wins over the file, so it was credited for errors it did not cause.

Config errors are now attributed by extracting the config file on its own. Figment reports an error against a key path only as precise as the deserializer that failed, so for a section both sources filled in the path cannot say which one supplied the offending value, but a failure that survives without the environment belongs to the file. Errors that really do come from an `APOLLO_MCP_` variable, including one that overrides a value the file already set, still name the environment.

Errors from a config file also name its path now, for example ``missing field `resource` for key "default.transport" in config file 'router-config.yaml'``, where they previously said only "YAML source string".

#### Cap protocol version negotiation on stateful transports

On stateful streamable HTTP sessions and stdio, rmcp's handshake re-negotiated the protocol version after this server's `initialize` handler ran, echoing back any version in rmcp's `KNOWN_VERSIONS` regardless of whether this server implements it. A stateful client requesting `2026-07-28`, a revision rmcp has a constant for but this server doesn't yet handle (SEP-2243 headers and `subscriptions/listen`), was told the server supports it and could send follow-up requests the server couldn't serve.

The rmcp upgrade to 3.2.0 adds a `ServerHandler::supported_protocol_versions` hook that rmcp's re-negotiation now consults on every transport. This server overrides it to the versions it actually implements, so the cap at the newest supported protocol version now holds consistently across stateless and stateful streamable HTTP and stdio.

#### Clarify security boundaries in documentation

The documentation now describes the server's security controls in terms of what the implementation actually enforces — secret handling, header forwarding, OAuth scope semantics, mutation modes, the GraphQL execution boundary, host and Origin validation, and telemetry redaction — along with their boundaries and the responsibilities that remain with MCP clients, operators, and upstream GraphQL services. Runtime behavior is unchanged apart from a more precise warning when global scope enforcement is disabled while global scopes are configured, plus a regression test covering explicitly forwarded authorization headers when automatic passthrough is disabled.

#### Default `transport.auth.scopes` to an empty list

`transport.auth.scopes` no longer has to be present in an auth configuration. Omitting it now means the same thing as an empty list, which is no global scope requirement. This matches its sibling list fields `audiences` and `issuers`, which already defaulted to empty, and it removes the `scopes: []` boilerplate that deployments running with `scope_mode: disabled` had to carry.

Previously an auth block without `scopes` failed at startup with `missing field 'scopes' for key "default.transport"`, an error that gave no hint that an empty list was an acceptable answer. The surrounding code already treated an empty list as valid, so only the deserialization requirement was out of step. `scopes` also drops out of the required list in the generated configuration JSON Schema.

#### Correct the documented CORS defaults and document list replacement

The CORS documentation showed `allow_methods` defaulting to `GET, POST`. The actual default has been `GET, POST, DELETE` for some time, and DELETE is how a client terminates a session it no longer needs, so a reader who copied the documented block as a starting point lost session termination.

The documentation also never said that `allow_methods`, `allow_headers`, and `expose_headers` replace the default lists rather than extend them. An operator setting `allow_headers` to add one custom header silently dropped `mcp-protocol-version` and `mcp-session-id` from the preflight response, which breaks every browser-based MCP client with nothing in the config or the logs pointing at the cause. The auth documentation steers operators into exactly this edit when they use `skip_token_validation.headers` with browser clients, so it now links to a worked example that repeats the defaults alongside the added header.

#### Document how GraphQL types map to generated tool schemas

The Define MCP Tools page gains a "Generated tool schemas" reference: a worked example with the exact `inputSchema` the server emits, the GraphQL-to-JSON-Schema type mapping, how nullability and `required` are expressed, how default values are converted, where input property descriptions come from, and the shape of the optional `outputSchema`. No runtime behavior changes.

#### Express nullability and default values in generated input schemas

The shape of generated tool input schemas changes: every nullable variable, input object field, and list item is now wrapped as `{"anyOf": [<type>, {"type": "null"}]}`. `anyOf` is used because the strict-mode schema subsets of OpenAI and Anthropic accept it and reject `oneOf`. Any call that was valid before stays valid, since omitting a property is still allowed and `required` only shrinks. Hosts that inspect `properties.<name>.type` directly will see `anyOf` instead of a bare type, and tests that snapshot tool schemas will need updating.

Previously, a variable was marked nullable only by leaving it out of `required`. Clients that rewrite schemas for strict function calling move every property into `required`, which removed the only way to leave a value unset, so models sent placeholder values such as `""`, `[]`, or an arbitrary boolean for filters they meant to skip. With an explicit `null` alternative, `null` stays valid after such a rewrite.

GraphQL default values on variables and input fields are emitted as JSON Schema `default`, following GraphQL input coercion so the value matches the property's schema: a single value declared for a list type is emitted as a one-element list, and an Int literal declared for an `ID` as a string. A non-null variable with a default value, such as `$limit: Int! = 10`, is no longer listed as `required`, matching GraphQL semantics and how input fields were already handled. Models may now omit it and let the default apply where they previously had to supply a value. This only helps clients that honor `required` as written; a strict rewrite that forces every property into `required` still has to supply such a variable, since a non-null type has no `null` alternative. Descriptions on list-typed variables now sit on the property itself rather than on its items, so they stay visible above the new wrapper.

#### Fix output schema rejecting valid responses for nullable and union fields

With `overrides.enable_output_schema: true`, a nullable field's `outputSchema` wrapped its inner schema in `oneOf` with `{"type": "null"}`. For a custom scalar with no entry in `custom_scalars`, and for unknown types, the inner schema is `{}`, which already accepts `null`. A `null` response value therefore matched both `oneOf` branches, and MCP clients that validate `structuredContent` against `outputSchema` (such as the official MCP TypeScript SDK) rejected the tool result.

GraphQL union fields had the same problem. Each inline fragment became a `oneOf` branch, but the member schemas carry no discriminator and allow extra properties, so a response object that satisfies more than one fragment (for example when fragments select the same field names) also failed validation.

Both places now use `anyOf`, which is the correct keyword for a union and has no exclusivity requirement.

#### Negotiate protocol version in stateless streamable HTTP mode

When running streamable HTTP in stateless mode, the server answered `initialize` with its newest supported MCP protocol version regardless of the version the client requested, breaking clients that require an older version (such as AWS AgentCore requesting `2025-06-18`). The server now echoes the client's requested protocol version when it is a version the server implements, and otherwise negotiates down to the newest version the server implements (`2025-11-25`). Versions that the underlying SDK recognizes but this server does not yet implement are capped rather than advertised, so the server never claims support for a revision it can't serve.

#### Propagate W3C baggage through MCP Server telemetry

Apollo MCP Server now registers a composite OpenTelemetry propagator containing W3C Trace Context and W3C Baggage so incoming `baggage` is extracted and outgoing GraphQL requests inject it. Default CORS `allow_headers` also includes `baggage` so browser clients can send the header on MCP requests.

## 1.17.0 (2026-07-30)

### Features

#### Add a GraphOS schema source for non-federated graphs

Uplink only distributes composed supergraphs, so non-federated (monograph) graphs had no live schema source and required a manually maintained local file. The new `schema.source: graphos` option fetches the latest published schema for the configured graph variant from the GraphOS Platform API, reusing the existing `graphos` credentials. The server polls the schema hash periodically, re-fetches the document only when it changes, and applies a republish without a restart.

### Fixes

#### Reject auth configuration under the stdio transport

An `auth` block nested under a `stdio` transport was parsed successfully and then silently dropped, so an operator could believe authentication was configured while the server ran with none of it applied. Apollo MCP Server now rejects misplaced keys such as `auth` under `stdio` at config parse time, matching how top-level `auth` and the `streamable_http` transport already reject unknown fields. Configurations that place `auth` under `streamable_http` (the normal case) are unaffected.

#### Retry transient Platform API errors instead of failing startup

HTTP error responses from the GraphOS Platform API were parsed as JSON before their status was checked, so a 5xx or 429 surfaced as a body decode error that the retry policy classified as permanent. A transient GraphOS failure during the initial operation collection fetch therefore stopped the server at startup instead of retrying. The server now checks the response status first, so 5xx and 429 responses are correctly treated as transient and retried.

#### Validate authorization server metadata issuer

Apollo MCP Server now checks that the `issuer` in an authorization server's discovery metadata matches the server it was fetched from, as required by [RFC 8414 section 3.3](https://datatracker.ietf.org/doc/html/rfc8414#section-3.3). Metadata that advertises a mismatched issuer is rejected before its keys are trusted, so a token cannot be bound to an issuer identity the signing server did not actually claim. Servers whose discovery document returns a matching issuer (the normal case) are unaffected.

## 1.16.0 (2026-07-08)

### Features

#### Per-issuer JWKS cache with singleflight fetches and refresh rate limiting

Apollo MCP Server now manages JSON Web Key Set (JWKS) as a cached, per-issuer resource instead of refetching keys for every token validation. Previously, each request triggered two network calls—OpenID Connect (OIDC) discovery and JWKS fetch—regardless of whether the issuer had been seen before. The new cache reuses JWKS responses on the warm path and triggers a refresh only when the entry is missing, past its TTL, or does not contain the requested key ID.

The cache TTL is 10 minutes. Stale entries continue to serve known key IDs while a refresh is in progress or when a refresh fails—keys are only evicted when a successful refresh no longer includes them.

When multiple requests arrive simultaneously for an issuer whose JWKS is not yet cached (or whose entry has just expired), Apollo MCP Server now coalesces them into a single outbound discovery + JWKS fetch instead of fanning out one fetch per request. Followers await the leader's result and then read the populated cache; one upstream round-trip serves all concurrent callers.

Apollo MCP Server now allows at most one JWKS refresh per issuer per internal window (default 60 seconds). When a token arrives with a `kid` that is absent from both the fresh and stale cached JWKS and the window is exhausted, the request is rejected with 401 immediately — no outbound HTTP request is made. Concurrent misses within an allowed window still coalesce into a single upstream fetch.

This closes the request-amplification vector where an attacker rotating unique bogus `kid`s could drive one upstream discovery + JWKS fetch pair per request.

#### Upgrade rmcp to 2.1 and support MCP 2025-11-25

Apollo MCP Server now depends on rmcp 2.1, which aligns the protocol implementation with the MCP 2025-11-25 specification. The server advertises `2025-11-25` as its latest supported protocol version and negotiates it with clients that request it. Clients on `2025-06-18` and `2025-03-26` continue to work, and clients requesting a version the server does not implement are downgraded to the latest supported version rather than refused. Output schema and structured content remain gated at `2025-06-18` and later, so they now apply to `2025-11-25` as well.

You can now configure browser Origin validation for the `streamable_http` transport with a new `allowed_origins` list under `host_validation`. Origin validation follows RFC 6454 and stays disabled when the list is empty, so existing configurations are unchanged.

### Fixes

#### Configure the Rhai scripts directory

Apollo MCP Server now supports configuring the directory used to load Rhai scripts with the top-level `rhai.scripts` option. The default remains `rhai`, preserving existing behavior, while deployments that mount scripts elsewhere can point startup loading and hot reload watching at that directory.

#### Keep operation collection polling alive after poll errors

Operation collection polling no longer stops permanently when a post-initial poll receives a GraphOS response error, such as an intermittent permission response or missing GraphQL data. Previously, those response errors were classified as non-transient and caused the poll loop to exit, so later edits to the Studio operation collection were not picked up until the server process restarted.

Apollo MCP Server now keeps serving the last known good operation set and retries on the next poll interval after any poll-loop failure. Initial collection load failures still retain their existing behavior: non-transient errors are reported as terminal startup/configuration failures before the server has a collection to serve.

## 1.15.0 (2026-06-24)

### Features

#### Add issuer validation for OAuth tokens

Apollo MCP Server can now validate the `iss` (issuer) claim of incoming JWTs. Set `transport.auth.issuers` to a list of accepted issuer values; a token's `iss` claim must match one of them or the request is rejected. Issuer validation is also bound to the authorization server that signed the token: the `iss` claim must equal the issuer that server advertises in its discovery metadata, so a token signed by one configured server cannot be accepted while it claims a different configured server's issuer. When `issuers` is empty (the default), issuer validation is skipped, so existing configurations are unaffected.

### Fixes

#### Accept `logging/setLevel` requests as a no-op

Apollo MCP Server now accepts `logging/setLevel` requests with an empty success response. Previously, clients that eagerly call `setLevel` immediately after `initialize` (notably the MCPJam inspector) received a `-32601 Method not found` response, which surfaced as a red error row in the inspector's logging panel and led users to believe their server was broken. The server does not advertise the `logging` capability and does not stream `notifications/message` to clients. The requested level has no effect on the existing stderr, file, and OpenTelemetry logging pipeline, which is the path recommended by the upcoming MCP [2026-07-28](https://modelcontextprotocol.io/specification/draft/server/utilities/logging) revision that deprecates this feature.

#### Stop ignoring `apollo_graph_ref` when inferring the operation source

When `operations.source` was not configured, Apollo MCP Server inferred the source by checking introspection settings first, which meant a configured `apollo_graph_ref` was silently ignored whenever any introspection tool (`execute`, `introspect`, `search`, `validate`) was also enabled. Now, when both `apollo_graph_ref` and `apollo_key` are available, the default GraphOS operation collection is loaded regardless of introspection settings. Users who have configured both will see operation tools alongside any enabled introspection tools.

#### Fix protocol version negotiation when output schema is enabled

Enabling `overrides.enable_output_schema` previously forced the MCP `initialize` response to advertise protocol version `2025-11-25`. Over the `streamable_http` transport that version was returned to clients verbatim, so any client that did not support `2025-11-25` was refused with `Server's protocol version is not supported: 2025-11-25`. With the flag disabled the server advertised `2025-03-26` and connected normally.

The server now negotiates the protocol version per the MCP lifecycle spec, echoing the client's requested version when it is supported and otherwise responding with the latest version the server supports (`2025-06-18`). The negotiated version no longer depends on `enable_output_schema`. The `outputSchema` and `structuredContent` fields stay gated by the negotiated version (`2025-06-18` and later), so older clients keep connecting without those fields.

#### Retain tool catalog on transient Uplink manifest fetch failure

When `operations.source: uplink` is configured, a transient Uplink persisted-query manifest fetch failure (network timeout, DNS failure, HTTP 5xx, or a retryable `retry_later` response) previously caused the server to silently replace its active tool catalog with an empty list. The server continued reporting `/health` as UP and sent `tools/list_changed` to clients, which then received `{"tools": []}` with no error signal.

Apollo MCP Server now retains the last known good tool catalog when a transient Uplink manifest fetch error occurs and logs the error. The catalog is only cleared when Uplink authoritatively returns a valid empty manifest (HTTP 200 with an empty persisted query collection), which represents an intentional operator action. A manifest fetch failure during initial startup before the first successful load remains fatal.

#### Tolerate transient Uplink manifest fetch errors during startup

A transient Uplink persisted-query manifest fetch error (network timeout, DNS failure, HTTP 5xx, or a retryable `retry_later` response) is now retried instead of being treated as fatal. Previously the first such error during startup would exit the server, even though the Uplink poll loop would have recovered on the next tick.

Apollo MCP Server now distinguishes transient errors (logged at warn and retried by the poll loop) from non-retryable errors such as an invalid API key (which remain fatal during startup and surface as an error while running). This matches how operation collections already behave, and the keep-last-good handling added previously is unchanged.

## 1.14.0 (2026-05-15)

### Features

#### Resolve signing algorithm when a JWK omits `alg`

Apollo MCP Server now infers the signing algorithm from the authorization server's discovery metadata when a JWK omits the `alg` field, enabling support for providers like Azure AD B2C, Microsoft Entra ID, and AWS Cognito.

#### Capture tool call arguments and results in OpenTelemetry spans

Tool execution spans now include `apollo.mcp.tool_arguments` and `apollo.mcp.tool_result` attributes on the `call_tool` span, and `apollo.mcp.graphql_query` and `apollo.mcp.graphql_response` on the child `execute` span. This makes it possible to correlate traces in observability dashboards with the actual queries and data that triggered them.

#### Expose `trace_id` to the `on_execute_graphql_operation` Rhai hook

The `on_execute_graphql_operation` Rhai hook now exposes a read-only `ctx.trace_id` property, allowing scripts to access the current OpenTelemetry trace ID for custom structured logging. The value is a 32-character lowercase hex string when an OpenTelemetry trace context is active and an empty string otherwise, matching the format already used for the `trace_id=<hex>` prefix on server log lines. This makes it possible to emit log lines from Rhai with `trace_id` as a discrete field that log aggregators (Splunk, ELK, etc.) can index for correlation with distributed traces.

### Fixes

#### Bump `rmcp` to 1.6 to address DNS rebinding advisory

Updates the `rmcp` Streamable HTTP server transport to 1.6.0, which patches [GHSA-89vp-x53w-74fx](https://github.com/modelcontextprotocol/rust-sdk/security/advisories/GHSA-89vp-x53w-74fx) (CVE-2026-42559). Host header validation is now performed inside `rmcp` itself, with a `tracing::warn!` event on each rejection so log-based alerting on DNS rebinding attempts continues to work; the server's existing `transport.streamable_http.host_validation` configuration is unchanged.

#### Preserve raw authorization server URLs in protected-resource metadata

Apollo MCP Server no longer normalizes the `transport.auth.servers` entries when it sets the `authorization_servers` field in `/.well-known/oauth-protected-resource`. Before, a scheme-authority-only configuration value, like `https://auth.example.com`, was re-parsed through `url::Url`, which added a trailing `/` to the empty path. This normalized form ended up in the metadata and caused mismatches in issuer claims for strict OAuth clients that compare `authorization_servers` with the auth server's discovery `issuer`. Now, server URLs are passed through exactly as they are, so users need to make sure each entry matches their auth server's `issuer` precisely.

## 1.13.0 (2026-04-22)

### Features

#### Add MCP prompts support via Markdown files

Apollo MCP Server now supports [MCP prompts](https://modelcontextprotocol.io/docs/concepts/prompts). Prompts are reusable templates that guide AI models through multi-step workflows using your GraphQL tools.

Each prompt is a Markdown file in a `prompts/` directory with YAML frontmatter for metadata (name, description, arguments) and a template body with `{{argument}}` placeholders. The server loads prompts at startup and serves them via the `prompts/list` and `prompts/get` MCP methods. No configuration changes are needed — the server automatically detects the `prompts/` directory.

#### Add per-operation MCP tool annotation overrides

Users can now configure MCP tool annotations per operation via `overrides.annotations` in the config file. Each entry maps an operation name to annotation hints (`title`, `read_only_hint`, `destructive_hint`, `idempotent_hint`, `open_world_hint`) that are merged with auto-detected defaults. Additionally, `idempotent_hint` is now auto-set to `true` for queries and `open_world_hint` is auto-set to `true` for all operations.

#### Add trace_id to log output for distributed trace correlation

Log lines emitted within an OpenTelemetry-traced span now include a `trace_id=<hex>` prefix, allowing operators to correlate logs with distributed traces in observability tools such as Jaeger and Grafana. Startup messages and other events outside a span are unaffected.

### Fixes

#### Add optional `instructions` for MCP initialize

Operators can set a top-level `instructions` value in the server configuration, or supply it through `APOLLO_MCP_INSTRUCTIONS`, to describe how models should use this server's tools and resources. The server returns that string in the MCP `initialize` response so clients can surface it to the model, consistent with the protocol's optional instructions field.

#### Fix aarch64 musl installer fallback

The install script previously blocked installation on `aarch64` Linux systems with older glibc versions, even though a musl binary is now available for that target. This change removes the block, allowing ARM64 musl systems to fall back to the musl binary just like `x86_64` systems.

The installer script is now testable via `source` without side effects, and a new `test-install.sh` validates architecture detection and download URL logic across OS, CPU, and libc combinations.

#### Fix config hot reload crashing server on invalid config

The config hot-reload feature was supposed to keep the server running when an invalid config file was saved, but instead the server would crash because it cancelled the running instance before validating the new config. The new config is now validated before the server is stopped, and if validation fails, the error is logged and the server continues running with the previous configuration.

#### Fix misleading error when APOLLO_KEY is missing

When `APOLLO_KEY` was not set, the server incorrectly reported "Missing environment variable: APOLLO_GRAPH_REF" instead of `APOLLO_KEY`. This was a copy-paste bug in `GraphOSConfig::key()` that referenced the wrong constant in its error path.

#### Accept the `scp` JWT claim for OAuth scope validation

Previously, the MCP server only read the RFC 9068 `scope` claim when validating OAuth tokens. Okta emits scopes as the non-standard `scp` claim, which caused otherwise-valid tokens from those providers to be rejected as having insufficient scopes. The server now falls back to `scp` when `scope` is absent.

## 1.12.0 (2026-04-01)

### Features

#### Add config file hot reloading

The MCP server now automatically detects changes to its YAML configuration file and reloads without requiring a restart. When a configuration change is detected, the server re-reads the file, applies the updated settings, and continues serving with the new configuration. If the updated config file contains errors, the server logs the issue and continues running with the previous configuration.

### Fixes

#### Fix server becoming unresponsive due to zombie peer lock starvation

The MCP server could become completely unresponsive to POST /mcp requests after hours of uptime while /health remained responsive. This occurred when a peer's transport entered a half-closed state (e.g., from an HTTP/2 RST_STREAM) and a subsequent schema or operations update tried to notify the zombie peer while holding the operations write lock — blocking all tool listing, tool calling, and session initialization indefinitely.

The operations write lock is now released before notifying peers, and each peer notification has a 5-second timeout. Unresponsive peers are dropped instead of blocking the server.

#### Fix unused import warning on Windows targets

The `tracing::error` macro was imported at the top level but only used inside a `#[cfg(unix)]` block, causing a build failure on Windows targets with `--deny warnings`.

## 1.11.0 (2026-03-23)

### Features

#### Add hot reloading for Rhai scripts

Rhai scripts in the `rhai/` directory are now automatically reloaded when changes are detected. You no longer need to restart the server after editing your Rhai hook scripts. Modifications to `main.rhai` or any file in the `rhai/` directory, including subdirectories, are picked up automatically.

If a script fails to compile during a reload, the server logs the error and continues running with the previous version of your scripts.

#### Add Rhai HTTP module with `Http::get` and `Http::post`

You can now make HTTP requests from within your Rhai scripts using `Http::get` and `Http::post`. Both methods return a `Promise` that you can `.wait()` on to get the response.

Each method accepts an optional options map with support for `headers`, `body`, and `timeout`:

```rhai
// Simple GET request
let response = Http::get("https://api.example.com/data").wait();
print(response.status);
print(response.text());

// GET with custom headers and a timeout
let response = Http::get("https://api.example.com/data", #{
    headers: #{
        "Authorization": "Bearer my-token"
    },
    timeout: 30
}).wait();

let data = response.json();
```

```rhai
// POST with a JSON body
let response = Http::post("https://api.example.com/data", #{
    headers: #{
        "Content-Type": "application/json"
    },
    body: JSON::stringify(#{
        key: "value"
    })
}).wait();

print(response.status);
```

#### Expose `tool_name` in the `on_execute_graphql_operation` Rhai hook

The `on_execute_graphql_operation` lifecycle hook now includes a read-only `tool_name` property on the context object. This lets you customize request behavior based on which MCP tool triggered the GraphQL operation.

```rhai
fn on_execute_graphql_operation(ctx) {
    if ctx.tool_name == "get_launch" {
        ctx.headers["x-priority"] = "high";
    }
}
```

#### Support `extraOutputs` on tools in MCP Apps manifest file

MCP Apps tools can now provide an `extraOutputs` argument. The content of this property is written as-is to the `extra` property under `structuredContent` on tool responses.

#### Support @private in operations to hide parts of a query result from LLMs

In MCP Apps, you may have data that you want made available to your app but hidden from the LLM.

```
query ProductsQuery {
  topProducts {
    sku
    title
    meta @private {
      createdAt
      barcode
    }
  }
}
```

This will result in the non-private portions of the result being passed back in `structuredContent` as usual, and the entire result, including private portions, in `_meta.structuredContent`.

## 1.10.0 (2026-03-19)

### Features

#### Add `allow_anonymous_mcp_discovery` setting to allow unauthenticated access to MCP discovery methods (e.g. `tools/list`) when oauth is enabled

Example:

```yaml
transport:
  auth:
    allow_anonymous_mcp_discovery: true
```

#### Add `discovery_headers` option to auth config

Add `discovery_headers` option to auth config for attaching custom headers to OIDC discovery and JWKS requests. This is useful when upstream OAuth servers or WAFs require headers like `User-Agent`.

```yaml
transport:
  type: streamable_http
  auth:
    servers:
      - https://auth.example.com
    resource: https://mcp.example.com
    scopes:
      - read
    discovery_headers:
      User-Agent: apollo-mcp-server
```

#### New Rhai-based extensibility

With this release, we're introducing our first extensibility to the MCP Server. This utilizes [Rhai](https://rhai.rs/) as the script engine and allows you to hook into the MCP Server lifecycle.

For this release, we've introduced a single lifecycle hook:

```rhai
fn on_execute_graphql_operation(context){

}
```

From within this hook you can do a number of things including:

- Logging with `print`/`debug`
- Get/set the graphql endpoint with `context.endpoint`
- Get info about the incoming request with `context.incoming_request.headers["authorization"]`
- Get environment variables with `Env::get("MY_VARIABLE")`
- Sha256 hashes using `Sha256::digest("my string")`
- Get/set outgoing headers using `context.headers["x-my-header"] = "hello"`
- End requests early like `throw ${ code: ErrorCode::INVALID_REQUEST, message: "I ended!" }`
- JSON with `JSON::stringify(obj)` and `JSON::parse(json_string)`
- Regex operations like `Regex::is_match("hello world", "hello");` and `Regex::replace("foo bar foo", "foo", "baz");` and `Regex::matches("abc 123 def 456", "\\d+");`

We've got more hooks and functions that we're looking at introducing (E.g. `on_startup` hook, `Http::get()` method) but we'd love to hear feedback on what you'd like to see made available!

#### Implement Step-up Authorization Flow

Implements the [step-up authorization flow](https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization#step-up-authorization-flow) from the MCP specification: when a client presents a valid token that lacks the scopes required for a specific operation, the server responds with HTTP 403 and a `WWW-Authenticate: Bearer error="insufficient_scope", scope="..."` header. The client can use this signal to re-authorize with elevated scopes and retry the request.

### Fixes

#### Fix OTLP HTTP exporter failing to connect to HTTPS endpoints

When the workspace upgraded from reqwest 0.12 to 0.13, Cargo feature unification stopped applying the workspace's TLS features to the reqwest 0.12 still used internally by opentelemetry-otlp. This left the OTLP HTTP exporter's reqwest client with no TLS backend, causing `"invalid URL, scheme is not http"` errors when exporting to any `https://` telemetry endpoint (e.g. Langfuse, New Relic). Adding the `reqwest-rustls` feature to opentelemetry-otlp restores TLS support for the internal reqwest 0.12 client.

## 1.9.0 (2026-03-10)

### Features

#### Add camelCase-aware search tokenization to schema index

Split camelCase and PascalCase identifiers into individual words before indexing and querying, so searching for "post" now matches types like `PostAnalytics`, `CreatePostInput`, and `createPost`. Uses `heck::ToSnakeCase` to split identifiers at word boundaries, matching Rover's existing behavior.

### Fixes

#### Allow missing `aud` claim in access tokens for AWS Cognito compatibility

AWS Cognito access tokens omit the `aud` claim entirely unless resource binding with managed login is used. Previously, this caused JWT validation to fail with "missing field `aud`" even when `allow_any_audience: true` was configured. The `aud` claim is now optional during deserialization, and tokens without it are accepted when `allow_any_audience` is enabled. When `allow_any_audience` is false, tokens missing `aud` are still explicitly rejected.

#### Fix unbound variable in install script glibc check

The `has_required_glibc` function in the nix install script referenced an undefined `_libc_version` variable in its error message. Because the script runs with `set -u`, this caused a crash instead of printing the intended diagnostic on systems with glibc < 2.38 (e.g. Red Hat UBI9). The variable is now correctly referenced as `_glibc_version`.

#### Fix isError for partial-success GraphQL responses

When a GraphQL resolver fails at runtime, servers often return a response where `errors` is populated alongside a non-null `data` object (e.g. `{"errors": [...], "data": {"createUsers": null}}`). The `execute` tool was incorrectly treating these responses as successes because its `isError` logic required `data` to be absent or null. The check now only requires the presence of a non-null `errors` array, which is the correct signal per the [GraphQL spec §7.1.6](https://spec.graphql.org/draft/#sec-Errors).

#### Fix path-aware OAuth protected resource metadata URL per RFC 9728

The `resource_metadata` URL in the `WWW-Authenticate` header and the `.well-known` endpoint route were ignoring the path component of the configured `resource` URL. Per [RFC 9728 Section 3](https://datatracker.ietf.org/doc/html/rfc9728#name-obtaining-protected-resourc), the well-known URI must be formed by inserting `/.well-known/oauth-protected-resource` between the host and path components. This fixes OAuth metadata discovery for MCP servers deployed behind reverse proxies with path-based routing, where clients like VS Code and Claude could not authenticate.

## 1.8.2 (2026-03-04)

### Fixes

- App resources will now only be listed when the "app" query param is present
- Fixed a scenario where operation tool names could collide with apps tool names

## 1.8.1 (2026-03-02)

### Fixes

#### Fix panic with multibyte UTF-8 characters in GraphQL schemas

Update `apollo-compiler` to 1.31.1, which upgrades the `ariadne` error reporting library from 0.5.1 to 0.6.0. This fixes a panic when handling GraphQL schemas containing CJK text or emoji in field names or descriptions, where byte-offset span calculations could land inside a multibyte character boundary.

#### Use `openai/widgetPrefersBorder` when `prefersBorder` setting is provided

Set `_meta['openai/widgetPrefersBorder']` for the resource because ChatGPT ignores `_meta.ui.prefersBorder` at the moment.

## 1.8.0 (2026-02-26)

### Features

#### Allow server "description" to be configured

Example:

```yaml title="config.yaml"
server_info:
  name: "Acme Corp GraphQL Server"
  version: "2.0.0"
  title: "Acme MCP Server"
  website_url: "https://acme.com/mcp-docs"
  description: "MCP server for Acme Corp's GraphQL API"
```

#### Support custom tool descriptions for all operation sources

Users can now provide custom tool descriptions via the `overrides.descriptions` config, regardless of the operation source (manifest, uplink, collection, local files). This lets AI models better understand when and how to use each tool, without requiring changes to operation files or manifests.

```yaml
overrides:
  descriptions:
    GetAlerts: "Get active weather alerts for a US state"
    GetForecast: "Get a detailed weather forecast for a coordinate"
```

#### Support for MCP Apps and OpenAI AppsSDK

This release includes support for MCP Apps and the OpenAI Apps SDK via our [AI Apps Template](https://github.com/apollographql/ai-apps-template) utilizing the [@apollo/client-ai-apps](https://github.com/apollographql/apollo-client-ai-apps) Apollo Client integration library.

This pattern enables serving AI Apps built with Apollo Client to platforms like ChatGPT, Goose, and others via Apollo MCP Server.

### Fixes

#### Fix server crash on collection sync with invalid operations

A single operation with malformed variables JSON in a collection would crash the entire server. Invalid operations are now skipped with a warning, and the server continues serving with the remaining valid operations.

#### Fix JSON schema type mapping for GraphQL Int

Map GraphQL `Int` to JSON schema `{ "type": "integer" }` instead of `{ "type": "number" }`. This tells MCP clients to send integer values rather than floats (e.g. `1234` instead of `1234.0`), fixing input coercion errors on GraphQL servers that strictly validate `Int` inputs.

#### Gate outputSchema and structuredContent on negotiated MCP protocol version

When `enable_output_schema` is configured, the server now advertises MCP protocol version `2025-06-18` and only includes `outputSchema` in `tools/list` and `structuredContent` in `tools/call` responses when the client negotiates a protocol version that supports them (`>= 2025-06-18`). Previously, these fields were sent regardless of the negotiated version, which could cause errors in clients that don't recognize them.

## 1.7.0 (2026-02-10)

### Features

- Add configurable scope enforcement via `scope_mode` to support flexible matching strategies (`require_any`, `disabled`)

#### Added configurable server metadata

The MCP server now supports customizable metadata in the `initialize` response. Configure the server name, version, title, and website URL via the new `server_info` section in your configuration file. This is useful when wrapping or branding Apollo MCP Server for specific use cases.

```yaml
server_info:
  name: "Acme Corp GraphQL Server"
  version: "2.0.0"
  title: "Acme MCP Server"
  website_url: "https://acme.com/mcp-docs"
```

All fields are optional and fall back to sensible defaults.

#### Configurable Metrics Export Interval

You can now customize how frequently metrics are exported to your observability backend using the new `export_interval` configuration option. The default remains 30 seconds.

```yaml
telemetry:
  exporters:
    metrics:
      export_interval: 1m # Supports human-readable values such as: 30s, 1m, 1h, 1d
```

#### Added configurable hints for introspection tools

Apollo MCP Server now supports configurable hint text for the built-in introspection tools (`execute`, `introspect`, `search`, and `validate`). These hints are appended to the tool descriptions so you can guide query generation without changing schema descriptions.

```yaml
introspection:
  execute:
    enabled: true
    hint: "Use carts(where: { status: ACTIVE }) for active carts."
```

#### Add host header validation

Add Host header validation to prevent DNS rebinding attacks. Requests with invalid Host headers are now rejected with 403 Forbidden. Enabled by default for StreamableHttp transport.

```yaml
transport:
  type: streamable_http
  host_validation:
    enabled: true # default
    allowed_hosts:
      - mcp.dev.example.com
      - mcp.staging.example.com
      - mcp.example.com
```

#### Validate configuration at startup

Validate configuration at startup. Invalid or misplaced configuration options (e.g., `auth` at the top level instead of nested under `transport`) now cause the server to fail with a clear error message listing the valid options, instead of being silently ignored.

### Fixes

#### SSE Resumability Support

Upgraded rmcp to 0.14, which adds support for MCP Spec 2025-11-25 SSE resumability. When using HTTP transport with `stateful_mode: true` (the default), clients can now reconnect to SSE streams after disconnection using the `Last-Event-ID` header. The server automatically sends priming events with event IDs and retry intervals to enable this behavior.

#### Warn when sensitive headers are forwarded

The server now logs a warning when sensitive credential headers such as `Authorization`, `Cookie`, `Proxy-Authorization`, or `X-Api-Key` are forwarded to the upstream GraphQL API. The warning is emitted when the header is actually present in an incoming request.

## 1.6.0 (2026-01-23)

### Features

#### Support OAuth 2.0 and OpenID Connect metadata discovery - @gocamille PR #586

Authorization server metadata discovery now supports both [OAuth 2.0 Authorization Server Metadata (RFC 8414)](https://www.rfc-editor.org/rfc/rfc8414) and [OpenID Connect Discovery 1.0](https://openid.net/specs/openid-connect-discovery-1_0.html), per [MCP Auth Spec 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization).

#### Return API failures as Tool Execution Errors - @DaleSeo PR #589

API failures are now returned as Tool Execution Errors per [MCP spec 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/server/tools#error-handling).

#### Return input validation errors as Tool Execution Errors - @DaleSeo PR #569

Input validation errors are now returned as Tool Execution Errors per [MCP spec 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/server/tools#error-handling).

### Fixes

### Update binary compatibility on older Linux distributions - @gocamille PR #578

Systems without GLIBC 2.38 (e.g., Debian Bookworm) now correctly fall back to the statically-linked `musl` binary, preventing "GLIBC_2.38 not found" errors at runtime.

## 1.5.0 (2026-01-21)

### ❗ BREAKING ❗

#### Remove SSE transport support - @DaleSeo PR #555

The SSE transport has been removed following the upgrade to rmcp 0.12. SSE was previously deprecated in favor of Streamable HTTP transport.

**Migration**: Update your configuration to use `streamable_http` transport instead of `sse`:

- Before

```yaml
transport:
  type: sse
  address: 127.0.0.1
  port: 8000
```

- After

```yaml
transport:
  type: streamable_http
  address: 127.0.0.1
  port: 8000
```

If you were using SSE transport, switch to `streamable_http` which provides the same HTTP-based communication with improved session handling and is the recommended transport in the MCP specification.

### Fixes

#### Fix transient error handling in collection polling loop - @DaleSeo PR #576

The MCP server currently restarts when it encounters network errors while polling operation collections from GraphOS. This causes unnecessary server restarts during temporary connectivity issues.

This PR applies the same transient error handling pattern to both polling loops (`collection_id_stream` and `default_collection_stream`). Transient errors are now logged as warnings and the server retries on the next poll interval (30 seconds), while permanent errors like permission denied or not found still trigger a restart.

## 1.4.1 (2026-01-15)

### Fixes

#### Restore tarball directory structure for Rover compatibility - @DaleSeo PR #563

Fixes a regression that broke Rover's ability to download and run the MCP server binary.

When the release workflow was rewritten recently, the tarball directory structure was changed. The original NIX-based workflow packaged the binary at dist/, but the new workflow put it under artifact/ instead.

## 1.4.0 (2026-01-14)

### Features

#### Add 403 Forbidden `insufficient_scope` support per MCP Auth Spec 2025-11-25 and RFC 6750 (Section 3.1) - @gocamille PR #537

This adds HTTP 403 Forbidden responses with `error="insufficient_scope"` per [MCP Auth Spec 2025-11-25 Section 10: Error Handling](https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization#error-handling) and [RFC 6750 Section 3.1](https://www.rfc-editor.org/rfc/rfc6750.html#section-3.1).

**Changes:**

- `www_authenticate.rs`: Added `BearerError::InsufficientScope` enum and [error](crates/apollo-mcp-server/src/auth/www_authenticate.rs#L135-L149) field to `WWW-Authenticate` header
- `valid_token.rs`: Extract [scope](crates/apollo-mcp-server/src/auth/valid_token.rs#L27-L38)/[scp](crates/apollo-mcp-server/src/auth/valid_token.rs#L503-L509) claims from JWTs (handles both standard OAuth and Azure AD)
- `auth.rs`: Scope validation with fail-closed behaviour—valid tokens lacking required scopes get `403`
- `headers.rs`: Updated tests for new `ValidToken` struct

**Behavior:**

- **401 Unauthorized**: Missing or invalid token
- **403 Forbidden**: Valid token but insufficient scopes (includes `error="insufficient_scope"` in response)

#### Add scope parameter to WWW-Authenticate header - @DaleSeo PR #523

Add support for optional `scope` parameter in the `WWW-Authenticate` header per [MCP Auth Spec 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization#protected-resource-metadata-discovery-requirements).

When returning 401 Unauthorized responses, the server now includes the configured scopes to guide clients on appropriate scopes to request during authorization.

This PR extends the `WwwAuthenticate::Bearer` variant with an optional scope field. When scopes are configured, they are space-separated and included in 401 responses. When no scopes are configured, the parameter is omitted.

#### Allow opting out of audience validation - @DaleSeo PR #535

Added an explicit `allow_any_audience` configuration option that follows the same pattern as CORS's `allow_any_origin`. When set to `true`, audience validation is skipped entirely.

```yaml
auth:
  servers:
    - https://auth.example.com

  # Validate specific audiences (default)
  audiences: ["my-api"]
  allow_any_audience: false

  # Or skip audience validation entirely
  audiences: []
  allow_any_audience: true## Changes
```

#### Server adds support for incoming distributed trace context propagation - @david-castaneda PR #484

The MCP server now extracts W3C traceparent headers from incoming requests and uses this context for its own emitted traces, enabling handler spans to nest under parent traces for complete end-to-end observability.

#### feat: add support for custom environment variable expansion - @gocamille PR #539

##### Summary

This PR adds support for `${env.VAR_NAME}` syntax in configuration files, allowing users to reference custom environment variables without being limited to the `APOLLO_MCP_*` naming convention.

Closes #454.

##### Changes

- `runtime/env_expansion.rs` (new module) - parser for variable expansion
- `runtime.rs` (modified) - integrates expansion into the `read_config()` function
- `config-file.mdx` - updated docs with syntax, escaping, and special characters handling

- **Note** The `APOLLO_MCP_*` environment variable(s) will still take precedence over expanded custom config values (no breaking change).

#### Add outputSchema support - @DaleSeo PR #509

This PR implements support for the MCP specification's [outputSchema](https://modelcontextprotocol.io/specification/2025-11-25/server/tools#output-schema) field on tools, which allows tools to declare the expected structure of their output. This helps LLMs better understand and reason about GraphQL response data.

This feature is opt-in to avoid additional token overhead. To enable it, add the following to your config:

```yaml
overrides:
  enable_output_schema: true
```

#### Add TLS configuration options for auth - @DaleSeo PR #536

Adds TLS configuration options for connecting to OAuth servers during token validation.

When the MCP server validates OAuth tokens, it connects to upstream OAuth servers to fetch JWKS keys. Previously, this required those servers to have certificates trusted by the system's default CA bundle. This change allows users to trust custom CA certificates or disable validation for development environments.

```yaml
transport:
  streamable_http:
    auth:
      servers:
        - https://auth.example.com
      audiences:
        - my-audience
      resource: https://mcp.example.com/mcp
      tls:
        ca_cert: /path/to/ca-certificate.pem
        danger_accept_invalid_certs: false # Set this to true for development or testing purposes only
```

### Fixes

#### Add server.json for MCP Registry publishing - @DaleSeo PR #540

In preparation for publishing Apollo MCP Server to the official MCP Registry at `registry.modelcontextprotocol.io`, this PR adds `server.json` configuration file and adds the `io.modelcontextprotocol.server.name` label Dockerfile for registry verification.

## 1.3.0 (2025-12-10)

### 🚀 Features

#### Set destructiveHint in tool annotations - @DaleSeo PR #510

This PR explicitly sets the `destructiveHint` annotation for MCP tools based on the GraphQL operation type. We now set `destructiveHint: false` for queries and `destructiveHint: true` for mutations to avoid relying on client-side spec compliance.

We currently only sets `readOnlyHint` based on whether the operation is a query and omits `destructiveHint`. Per [the MCP spec](https://modelcontextprotocol.io/legacy/concepts/tools#available-tool-annotations), `destructiveHint` defaults to true when omitted. The spec also says `destructiveHint` should be ignored when `readOnlyHint` is true, but OpenAI doesn't appear to implement this correctly.

### 🐛 Fixes

#### Fix broken non nullable return types in minified schema - @esilverm PR #514

Fix handling of minified return types to support non-null lists and other non-null cases to improve operation construction accuracy.

### 🛠 Maintenance

#### Clean up sanitize module - @DaleSeo PR #503

Just cleaning up unused code

#### Abstract away operation execution logic from the server's running state - @DaleSeo PR #517

I abstracted the operation execution logic from the server's running state, following the pattern used in apps. This change helped me write tests and identify a subtle bug where the execute tool wasn't propagating the OTel context.

## 1.2.1 (2025-11-18)

### 🚀 Features

#### feat: adding a debug print out for the entire parsed configuration - @alocay PR #496

Adding a debug print out to display the entire parsed configuration at the start of the server.

Example output:

```
2025-11-18T16:12:29.253985Z  INFO Apollo MCP Server v1.2.0 // (c) Apollo Graph, Inc. // Licensed under MIT
2025-11-18T16:12:29.254074Z DEBUG Configuration: Config {
    cors: CorsConfig {
        enabled: true,
        origins: [],
        match_origins: [],
        allow_any_origin: true,
        allow_credentials: false,
        allow_methods: [
            "GET",
            "POST",
            "DELETE",
        ],
        allow_headers: [
            "content-type",
            "mcp-protocol-version",
            "mcp-session-id",
            "traceparent",
            "tracestate",
        ],
        ...
```

### 🐛 Fixes

#### Fix fragment field validation in schema tree shaking - @DaleSeo PR #471

Fixed "field not found" errors that occurred when loading operations containing GraphQL fragments (inline fragments or fragment spreads) on union types or interfaces. The schema tree shaking algorithm now correctly handles fragments by evaluating them against their specific type conditions.

#### Implement deduplication of operations - @DaleSeo PR #491

Fixed an issue where specifying both a directory and an explicit file path within that directory in the `operations.paths` configuration would create duplicate tools.
The server now automatically deduplicates operations based on their canonical file paths, ensuring that only one tool is created per unique operation file, regardless of how the paths are specified in the configuration.

#### Index fields from interface implementing types - @DaleSeo PR #494

Fixed an issue where the search tool would not return results for fields that only exist on types implementing an interface.
Now when a query returns an interface type, the search tool correctly indexes and searches all fields from implementing types, making implementation-specific fields discoverable even when accessed through interface types.

## 1.2.0 (2025-11-13)

### 🚀 Features

#### Adding config option to specify metadata/header values for telemetry exporters - @alocay PR #460

Adding a `metadata` (for `grpc` protocol) and `headers` (for `http/protobuf` protocol) config option for the `telemetry.exporters.metrics.otlp` yaml config section.

```yaml
telemetry:
  exporters:
    metrics:
      otlp:
        endpoint: "http://127.0.0.1:4317"
        protocol: "grpc"
        metadata:
          the-key: some-value
    tracing:
      otlp:
        endpoint: "http://127.0.0.1:4317"
        protocol: "http/protobuf"
        headers:
          some-key: another-value
```

### 🐛 Fixes

#### Allow using builtin names for custom tools - @dylan-apollo PR #481

Previously, the names of builtin tools were reserved even if the tool was disabled.
These names are now available for custom tools _if_ the matching builtin tool is disabled via config:

- `introspect`
- `search`
- `explorer`
- `execute`
- `validate`

#### Improved performance of parallel tool calls - @dylan-apollo PR #475

Responsiveness of all tools is improved when many clients are connected.

## 1.1.1 (2025-10-21)

### 🐛 Fixes

#### fix docker image ignoring port setting - @DaleSeo PR #467

The Docker image had `APOLLO_MCP_TRANSPORT__PORT=8000` baked in as an environment variable in `flake.nix`. Since environment variables take precedence over config file settings (by design in our config loading logic), users are unable to override the port in their `config.yaml` when running the Docker container.

## 1.1.0 (2025-10-16)

### ❗ BREAKING ❗

#### Change default port from 5000 to 8000 - @DaleSeo PR #417

The default server port has been changed from `5000` to `8000` to avoid conflicts with common development tools and services that typically use port 5000 (such as macOS AirPlay, Flask development servers, and other local services).

**Migration**: If you were relying on the default port 5000, you can continue using it by explicitly setting the port in your configuration file or command line arguments.

- Before

```yaml
transport:
  type: streamable_http
```

- After

```yaml
transport:
  type: streamable_http
  port: 5000
```

### 🚀 Features

#### feat: Add configuration option for metric temporality - @swcollard PR #413

Creates a new configuration option for telemetry to set the Metric temporality to either Cumulative (default) or Delta.

- Cumulative - The metric value will be the overall value since the start of the measurement.
- Delta - The metric will be the difference in the measurement since the last time it was reported.

Some observability vendors require that one is used over the other so we want to support the configuration in the MCP Server.

#### Add support for forwarding headers from MCP clients to GraphQL APIs - @DaleSeo PR #428

Adds opt-in support for dynamic header forwarding, which enables metadata for A/B testing, feature flagging, geo information from CDNs, or internal instrumentation to be sent from MCP clients to downstream GraphQL APIs. It automatically blocks hop-by-hop headers according to the guidelines in [RFC 7230, section 6.1](https://datatracker.ietf.org/doc/html/rfc7230#section-6.1), and it only works with the Streamable HTTP transport.

You can configure using the `forward_headers` setting:

```yaml
forward_headers:
  - x-tenant-id
  - x-experiment-id
  - x-geo-country
```

Please note that this feature is not intended for passing through credentials as documented in the best practices page.

#### feat: Add mcp-session-id header to HTTP request trace attributes - @swcollard PR #421

Includes the value of the [Mcp-Session-Id](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports#session-management) HTTP header as an attribute of the trace for HTTP requests to the MCP Server

### 🐛 Fixes

#### Fix compatibility issue with VSCode/Copilot - @DaleSeo PR #447

This updates Apollo MCP Server’s tool schemas from [Draft 2020-12](https://json-schema.org/draft/2020-12) to [Draft‑07](https://json-schema.org/draft-07) which is more widely supported across different validators. VSCode/Copilot still validate against Draft‑07, so rejects Apollo MCP Server’s tools. Our JSON schemas don’t rely on newer features, so downgrading improves compatibility across MCP clients with no practical impact.

### 🛠 Maintenance

#### Update rmcp sdk to version 0.8.x - @swcollard PR #433

Bumping the Rust MCP SDK version used in this server up to 0.8.x

#### chore: Only initialize a single HTTP client for graphql requests - @swcollard PR #412

Currently the MCP Server spins up a new HTTP client every time it wants to make a request to the downstream graphql endpoint. This change creates a static reqwest client that gets initialized using LazyLock and reused on each graphql request.

This change is based on the suggestion from the reqwest [documentation](https://docs.rs/reqwest/latest/reqwest/struct.Client.html)

> "The Client holds a connection pool internally, so it is advised that you create one and reuse it."

## 1.0.0 (2025-10-01)

# Apollo MCP Server 1.0 Release Notes

Apollo MCP Server 1.0 marks the **General Availability (GA)** milestone, delivering a production-ready Model Context Protocol server that seamlessly bridges GraphQL APIs with AI applications. This release transforms how AI agents interact with GraphQL APIs through standardized MCP tools, enabling natural language access to your GraphQL operations.

### 🎯 GA Highlights

#### **Production-Ready MCP Protocol Implementation**

Apollo MCP Server 1.0 provides full compliance with the [MCP specification](https://modelcontextprotocol.io/specification/2025-06-18), enabling AI applications to discover and invoke GraphQL operations through standardized protocols. The server acts as a translation layer, converting GraphQL operations into MCP tools that AI models can execute through natural language requests.

**Key Benefits:**

- **Standardized AI Integration**: No more custom API bridges - use the industry-standard MCP protocol
- **Automatic Tool Discovery**: AI agents automatically discover available GraphQL operations as MCP tools
- **Type-Safe Execution**: All operations are validated against your GraphQL schema before execution
- **Enterprise-Ready**: Full OAuth 2.1 authentication and comprehensive observability

#### **🚀 Multi-Transport Architecture**

Flexible communication options for every deployment scenario:

- **stdio**: Perfect for local development and debugging with MCP Inspector
- **Streamable HTTP**: Production-grade transport with load balancer support and concurrent connections

All transports maintain full MCP protocol compliance while optimizing for specific use cases.

#### **🔧 Advanced GraphQL Integration**

**Custom Scalar Support**: Seamlessly handle specialized types like `DateTime`, `UUID`, and domain-specific scalars with automatic JSON Schema mapping.

**Mutation Controls**: Fine-grained security controls to prevent unintended data changes:

- `all`: Enable all mutations (default)
- `none`: Disable all mutations for read-only access
- `allowlist`: Only allow specific mutations

#### **📊 Flexible Schema & Operation Management**

**Dual Schema Sources:**

- **Local Files**: Direct schema control for development and offline scenarios
- **Apollo GraphOS**: Centralized schema management with automatic updates via uplink integration

**Multiple Operation Sources:**

- **Local Statement Files**: Hot-reloading `.graphql` files for rapid development
- **Persisted Query Manifests**: Security-focused pre-approved operation execution
- **GraphOS Operation Collections**: Centrally managed operations with automatic polling
- **GraphOS Persisted Queries**: Enterprise-grade operation management

#### **🤖 AI-Optimized Introspection Tools**

**Core Tools:**

- **`introspect`**: Comprehensive schema exploration with AI-friendly formatting
- **`execute`**: Safe dynamic operation execution with proper error handling
- **`validate`**: Operation validation without execution to prevent side effects
- **`search`**: Semantic schema search to efficiently find relevant types and fields

**AI Optimizations:**

- **Minified Output**: Configurable minification reduces context window usage by 30%+ while preserving essential information
- **Semantic Search**: Natural language schema exploration with ranked results

#### **⚙️ Configuration-Driven Architecture**

**YAML Configuration**: Replace complex command-line arguments with structured, version-controllable configuration files.

**Environment Variable Overrides**: Seamless environment-specific customization using the `APOLLO_MCP_` prefix convention.

**Comprehensive Validation**: Clear error messages and sensible defaults for rapid deployment.

#### **🔐 Enterprise Security & Observability**

**OAuth 2.1 Authentication**: Production-ready authentication supporting major identity providers:

- Auth0, WorkOS, Keycloak, Okta
- JWT token validation with audience and scope enforcement
- OIDC discovery for automatic provider configuration

**Health Monitoring**: Kubernetes-ready health checks with configurable liveness and readiness probes.

**OpenTelemetry Integration**: Comprehensive observability with traces, metrics, and events:

- Operation-level performance tracking
- Semantic conventions for HTTP servers when using the Streamable HTTP transport.
- OTLP export to any OpenTelemetry-compatible collector
- Integration with existing monitoring infrastructure

**CORS Support**: Enable browser-based MCP clients with comprehensive Cross-Origin Resource Sharing support following Apollo Router patterns.

### 🐛 Fixes

#### fix: remove verbose logging - @swcollard PR #401

The tracing-subscriber crate we are using to create logs does not have a configuration to exclude the span name and attributes from the log line. This led to rather verbose logs on app startup which would dump the full operation object into the logs before the actual log line.

This change strips the attributes from the top level spans so that we still have telemetry and tracing during this important work the server is doing, but they don't make it into the logs. The relevant details are provided in child spans after the operation has been parsed so we aren't losing any information other than a large json blob in the top level trace of generating Tools from GraphQL Operations.

### 🛠 Maintenance

#### deps: update rust to v1.90.0 - @DaleSeo PR #387

Updates the Rust version to v1.90.0

## 0.9.0 (2025-09-24)

### 🚀 Features

#### Prototype OpenTelemetry Traces in MCP Server - @swcollard PR #274

Pulls in new crates and SDKs for prototyping instrumenting the Apollo MCP Server with Open Telemetry Traces.

- Adds new rust crates to support OTel
- Annotates excecute and call_tool functions with trace macro
- Adds Axum and Tower middleware's for OTel tracing
- Refactors Logging so that all the tracing_subscribers are set together in a single module.

#### Add CORS support - @DaleSeo PR #362

This PR implements comprehensive CORS support for Apollo MCP Server to enable web-based MCP clients to connect without CORS errors. The implementation and configuration draw heavily from the Router's approach. Similar to other features like health checks and telemetry, CORS is supported only for the StreamableHttp transport, making it a top-level configuration.

#### Enhance tool descriptions - @DaleSeo PR #350

This PR enhances the descriptions of the introspect and search tools to offer clearer guidance for AI models on efficient GraphQL schema exploration patterns.

#### Telemetry: Trace operations and auth - @swcollard PR #375

- Adds traces for the MCP server generating Tools from Operations and performing authorization
- Includes the HTTP status code to the top level HTTP trace

#### Implement metrics for mcp tool and operation counts and durations - @swcollard PR #297

This PR adds metrics to count and measure request duration to events throughout the MCP server

- apollo.mcp.operation.duration
- apollo.mcp.operation.count
- apollo.mcp.tool.duration
- apollo.mcp.tool.count
- apollo.mcp.initialize.count
- apollo.mcp.list_tools.count
- apollo.mcp.get_info.count

#### Adding ability to omit attributes for traces and metrics - @alocay PR #358

Adding ability to configure which attributes are omitted from telemetry traces and metrics.

1. Using a Rust build script (`build.rs`) to auto-generate telemetry attribute code based on the data found in `telemetry.toml`.
2. Utilizing an enum for attributes so typos in the config file raise an error.
3. Omitting trace attributes by filtering it out in a custom exporter.
4. Omitting metric attributes by indicating which attributes are allowed via a view.
5. Created `telemetry_attributes.rs` to map `TelemetryAttribute` enum to a OTEL `Key`.

The `telemetry.toml` file includes attributes (both for metrics and traces) as well as list of metrics gathered. An example would look like the following:

```
[attributes.apollo.mcp]
my_attribute = "Some attribute info"

[metrics.apollo.mcp]
some.count = "Some metric count info"
```

This would generate a file that looks like the following:

```
/// All TelemetryAttribute values
pub const ALL_ATTRS: &[TelemetryAttribute; 1usize] = &[
    TelemetryAttribute::MyAttribute
];
#[derive(Debug, ::serde::Deserialize, ::schemars::JsonSchema,, Clone, Eq, PartialEq, Hash, Copy)]
pub enum TelemetryAttribute {
    ///Some attribute info
    #[serde(alias = "my_attribute")]
    MyAttribute,
}
impl TelemetryAttribute {
    /// Supported telemetry attribute (tags) values
    pub const fn as_str(&self) -> &'static str {
        match self {
            TelemetryAttribute::MyAttribute => "apollo.mcp.my_attribute",
        }
    }
}
#[derive(Debug, ::serde::Deserialize, ::schemars::JsonSchema,, Clone, Eq, PartialEq, Hash, Copy)]
pub enum TelemetryMetric {
    ///Some metric count info
    #[serde(alias = "some.count")]
    SomeCount,
}
impl TelemetryMetric {
    /// Converts TelemetryMetric to &str
    pub const fn as_str(&self) -> &'static str {
        match self {
            TelemetryMetric::SomeCount => "apollo.mcp.some.count",
        }
    }
}
```

An example configuration that omits `tool_name` attribute for metrics and `request_id` for tracing would look like the following:

```
telemetry:
  exporters:
    metrics:
      otlp:
        endpoint: "http://localhost:4317"
        protocol: "grpc"
      omitted_attributes:
        - tool_name
    tracing:
      otlp:
        endpoint: "http://localhost:4317"
        protocol: "grpc"
      omitted_attributes:
        - request_id
```

#### Adding config option for trace sampling - @alocay PR #366

Adding configuration option to sample traces. Can use the following options:

1. Ratio based samples (ratio >= 1 is always sample)
2. Always on
3. Always off

Defaults to always on if not provided.

### 🐛 Fixes

#### Update SDL handling in sdl_to_api_schema function - @lennyburdette PR #365

Loads supergraph schemas using a function that supports various features, including Apollo Connectors. When supergraph loading failed, it would load it as a standard GraphQL schema, which reveals Federation query planning directives in when using the `search` and `introspection` tools.

#### Include the cargo feature and TraceContextPropagator to send otel headers downstream - @swcollard PR #307

Inside the reqwest middleware, if the global text_map_propagator is not set, it will no op and not send the traceparent and tracestate headers to the Router. Adding this is needed to correlate traces from the mcp server to the router or other downstream APIs

#### Add support for deprecated directive - @esilverm PR #367

Includes any existing `@deprecated` directives in the schema in the minified output of builtin tools. Now operations generated via these tools should take into account deprecated fields when being generated.

### 📃 Configuration

#### Add basic config file options to otel telemetry - @swcollard PR #330

Adds new Configuration options for setting up configuration beyond the standard OTEL environment variables needed before.

- Renames trace->telemetry
- Adds OTLP options for metrics and tracing to choose grpc or http upload protocols and setting the endpoints
- This configuration is all optional, so by default nothing will be logged

#### Disable statefulness to fix initialize race condition - @swcollard PR #351

We've been seeing errors with state and session handling in the MCP Server. Whether that is requests being sent before the initialized notification is processed. Or running a fleet of MCP Server pods behind a round robin load balancer. A new configuration option under the streamable_http transport `stateful_mode`, allows disabling session handling which appears to fix the race condition issue.

### 🛠 Maintenance

#### Add tests for server event and SupergraphSdlQuery - @DaleSeo PR #347

This PR adds tests for some uncovered parts of the codebase to check the Codecov integration.

#### Fix version on mcp server tester - @alocay PR #374

Add a specific version when calling the mcp-server-tester for e2e tests. The current latest (1.4.1) as an issue so to avoid problems now and in the future updating the test script to invoke the testing tool via specific version.

## 0.8.0 (2025-09-12)

### 🚀 Features

#### feat: Configuration for disabling authorization token passthrough - @swcollard PR #336

A new optional new MCP Server configuration parameter, `transport.auth.disable_auth_token_passthrough`, which is `false` by default, that when true, will no longer pass through validated Auth tokens to the GraphQL API.

### 🛠 Maintenance

#### Configure Codecov with coverage targets - @DaleSeo PR #337

This PR adds `codecov.yml` to set up Codecov with specific coverage targets and quality standards. It helps define clear expectations for code quality. It also includes some documentation about code coverage in `CONTRIBUTING.md` and adds the Codecov badge to `README.md`.

#### Implement Test Coverage Measurement and Reporting - @DaleSeo PR #335

This PR adds the bare minimum for code coverage reporting using [cargo-llvm-cov](https://crates.io/crates/cargo-llvm-cov) and integrates with [Codecov](https://www.codecov.io/). It adds a new `coverage` job to the CI workflow that generates and uploads coverage reporting in parallel with existing tests. The setup mirrors that of Router, except it uses `nextest` instead of the built-in test runner and CircleCI instead of GitHub Actions.

#### chore: update RMCP dependency ([328](https://github.com/apollographql/apollo-mcp-server/issues/328))

Update the RMCP dependency to the latest version, pulling in newer specification changes.

#### ci: Pin stable rust version ([Issue #287](https://github.com/apollographql/apollo-mcp-server/issues/287))

Pins the stable version of Rust to the current latest version to ensure backwards compatibility with future versions.

## 0.7.5 (2025-09-03)

### 🐛 Fixes

#### fix: Validate ExecutableDocument in validate tool - @swcollard PR #329

Contains fixes for https://github.com/apollographql/apollo-mcp-server/issues/327

The validate tool was parsing the operation passed in to it against the schema but it wasn't performing the validate function on the ExecutableDocument returned by the Parser. This led to cases where missing required arguments were not caught by the Tool.

This change also updates the input schema to the execute tool to make it more clear to the LLM that it needs to provide a valid JSON object

### 🛠 Maintenance

#### test: adding a basic manual e2e test for mcp server - @alocay PR #320

Adding some basic e2e tests using [mcp-server-tester](https://github.com/steviec/mcp-server-tester). Currently, the tool does not always exit (ctrl+c is sometimes needed) so this should be run manually.

#### How to run tests?

Added a script `run_tests.sh` (may need to run `chmod +x` to run it) to run tests. Basic usage found via `./run_tests.sh -h`. The script does the following:

1. Builds test/config yaml paths and verifies the files exist.
2. Checks if release `apollo-mcp-server` binary exists. If not, it builds the binary via `cargo build --release`.
3. Reads in the template file (used by `mcp-server-tester`) and replaces all `<test-dir>` placeholders with the test directory value. Generates this test server config file and places it in a temp location.
4. Invokes the `mcp-server-tester` via `npx`.
5. On script exit the generated config is cleaned up.

#### Example run:

To run the tests for `local-operations` simply run `./run_tests.sh local-operations`

#### Update snapshot format - @DaleSeo PR #313

Updates all inline snapshots in the codebase to ensure they are consistent with the latest insta format.

#### Hardcoded version strings in tests - @DaleSeo PR #305

The GraphQL tests have hardcoded version strings that we need to update manually each time we release a new version. Since this isn't included in the release checklist, it's easy to miss it and only notice the test failures later.

## 0.7.4 (2025-08-27)

### 🐛 Fixes

#### fix: Add missing token propagation for execute tool - @DaleSeo PR #298

The execute tool is not forwarding JWT authentication tokens to upstream GraphQL endpoints, causing authentication failures when using this tool with protected APIs. This PR adds missing token propagation for execute tool.

## 0.7.3 (2025-08-25)

### 🐛 Fixes

#### fix: generate openAI-compatible json schemas for list types - @DaleSeo PR #272

The MCP server is generating JSON schemas that don't match OpenAI's function calling specification. It puts `oneOf` at the array level instead of using `items` to define the JSON schemas for the GraphQL list types. While some other LLMs are more flexible about this, it technically violates the [JSON Schema specification](https://json-schema.org/understanding-json-schema/reference/array) that OpenAI strictly follows.

This PR updates the list type handling logic to move `oneOf` inside `items` for GraphQL list types.

## 0.7.2 (2025-08-19)

### 🚀 Features

#### Prevent server restarts while polling collections - @DaleSeo PR #261

Right now, the MCP server restarts whenever there's a connectivity issue while polling collections from GraphOS. This causes the entire server to restart instead of handling the error gracefully.

```
Error: Failed to create operation: Error loading collection: error sending request for url (https://graphql.api.apollographql.com/api/graphql)
Caused by:
    Error loading collection: error sending request for url (https://graphql.api.apollographql.com/api/graphql)
```

This PR prevents server restarts by distinguishing between transient errors and permanent errors.

### 🐛 Fixes

#### Keycloak OIDC discovery URL transformation - @DaleSeo PR #238

The MCP server currently replaces the entire path when building OIDC discovery URLs. This causes authentication failures for identity providers like Keycloak, which have path-based realms in the URL. This PR updates the URL transformation logic to preserve the existing path from the OAuth server URL.

#### fix: build error, let expressions unstable in while - @ThoreKoritzius #263

Fix unstable let expressions in while loop
Replaced the unstable while let = expr syntax with a stable alternative, ensuring the code compiles on stable Rust without requiring nightly features.

### 🛠 Maintenance

#### Address Security Vulnerabilities - @DaleSeo PR #264

This PR addresses the security vulnerabilities and dependency issues tracked in Dependency Dashboard #41 (https://osv.dev/vulnerability/RUSTSEC-2024-0388).

- Replaced the unmaintained `derivate` crate with the `educe` crate instead.
- Updated the `tantivy` crate.

## 0.7.1 (2025-08-13)

### 🚀 Features

#### feat: Pass `remote-mcp` mcp-session-id header along to GraphQL request - @damassi PR #236

This adds support for passing the `mcp-session-id` header through from `remote-mcp` via the MCP client config. This header [originates from the underlying `@modelcontextprotocol/sdk` library](https://github.com/modelcontextprotocol/typescript-sdk/blob/a1608a6513d18eb965266286904760f830de96fe/src/client/streamableHttp.ts#L182), invoked from `remote-mcp`.

With this change it is possible to correlate requests from MCP clients through to the final GraphQL server destination.

### 🐛 Fixes

#### fix: Valid token fails validation with multiple audiences - @DaleSeo PR #244

Valid tokens are failing validation with the following error when the JWT tokens contain an audience claim as an array.

```
JSON error: invalid type: sequence, expected a string at line 1 column 97
```

According to [RFC 7519 Section 4.1.3](https://datatracker.ietf.org/doc/html/rfc7519#section-4.1.3), the audience claim can be either a single string or an array of strings. However, our implementation assumes it will always be a string, which is causing this JSON parsing error.
This fix updates the `Claims` struct to use `Vec<String>` instead of `String` for the `aud` field, along with a custom deserializer to handle both string and array formats.

#### fix: Add custom deserializer to handle APOLLO_UPLINK_ENDPOINTS environment variable parsing - @swcollard PR #220

The APOLLO_UPLINK_ENDPOINTS environment variables has historically been a comma separated list of URL strings.
The move to yaml configuration allows us to more directly define the endpoints as a Vec.
This fix introduces a custom deserializer for the `apollo_uplink_endpoints` config field that can handle both the environment variable comma separated string, and the yaml-based list.

## 0.7.0 (2025-08-04)

### 🚀 Features

#### feat: add mcp auth - @nicholascioli PR #210

The MCP server can now be configured to act as an OAuth 2.1 resource server, following
guidelines from the official MCP specification on Authorization / Authentication (see
[the spec](https://modelcontextprotocol.io/specification/2025-06-18/basic/authorization)).

To configure this new feature, a new `auth` section has been added to the SSE and
Streamable HTTP transports. Below is an example configuration using Streamable HTTP:

```yaml
transport:
  type: streamable_http
  auth:
    # List of upstream delegated OAuth servers
    # Note: These need to support the OIDC metadata discovery endpoint
    servers:
      - https://auth.example.com

    # List of accepted audiences from upstream signed JWTs
    # See: https://www.ory.sh/docs/hydra/guides/audiences
    audiences:
      - mcp.example.audience

    # The externally available URL pointing to this MCP server. Can be `localhost`
    # when testing locally.
    # Note: Subpaths must be preserved here as well. So append `/mcp` if using
    # Streamable HTTP or `/sse` is using SSE.
    resource: https://hosted.mcp.server/mcp

    # Optional link to more documentation relating to this MCP server.
    resource_documentation: https://info.mcp.server

    # List of queryable OAuth scopes from the upstream OAuth servers
    scopes:
      - read
      - mcp
      - profile
```

### 🐛 Fixes

#### Setting input_schema properties to empty when operation has no args ([Issue #136](https://github.com/apollographql/apollo-mcp-server/issues/136)) ([PR #212](https://github.com/apollographql/apollo-mcp-server/pull/212))

To support certain scenarios where a client fails on an omitted `properties` field within `input_schema`, setting the field to an empty map (`{}`) instead. While a missing `properties` field is allowed this will unblock
certain users and allow them to use the MCP server.

## 0.6.1 (2025-07-29)

### 🐛 Fixes

#### Handle headers from config file - @tylerscoville PR #213

Fix an issue where the server crashes when headers are set in the config file

#### Handle environment variables when no config file is provided - @DaleSeo PR #211

Fix an issue where the server fails with the message "Missing environment variable: APOLLO_GRAPH_REF," even when the variables are properly set.

### 🚀 Features

#### Health Check Support - @DaleSeo PR #209

Health reporting functionality has been added to make the MCP server ready for production deployment with proper health monitoring and Kubernetes integration.

## 0.6.0 (2025-07-14)

### ❗ BREAKING ❗

#### Replace CLI flags with a configuration file - @nicholascioli PR #162

All command line arguments are now removed and replaced with equivalent configuration
options. The Apollo MCP server only accepts a single argument which is a path to a
configuration file. An empty file may be passed, as all options have sane defaults
that follow the previous argument defaults.

All options can be overridden by environment variables. They are of the following
form:

- Prefixed by `APOLLO_MCP_`
- Suffixed by the config equivalent path, with `__` marking nested options.

E.g. The environment variable to change the config option `introspection.execute.enabled`
would be `APOLLO_MCP_INTROSPECTION__EXECUTE__ENABLED`.

Below is a valid configuration file with some options filled out:

```yaml
custom_scalars: /path/to/custom/scalars
endpoint: http://127.0.0.1:4000
graphos:
  apollo_key: some.key
  apollo_graph_ref: example@graph
headers:
  X-Some-Header: example-value
introspection:
  execute:
    enabled: true
  introspect:
    enabled: false
logging:
  level: info
operations:
  source: local
  paths:
    - /path/to/operation.graphql
    - /path/to/other/operation.graphql
overrides:
  disable_type_description: false
  disable_schema_description: false
  enable_explorer: false
  mutation_mode: all
schema:
  source: local
  path: /path/to/schema.graphql
transport:
  type: streamable_http
  address: 127.0.0.1
  port: 5000
```

### 🚀 Features

#### Validate tool for verifying graphql queries before executing them - @swcollard PR #203

The introspection options in the mcp server provide introspect, execute, and search tools. The LLM often tries to validate its queries by just executing them. This may not be desired (there might be side effects, for example). This feature adds a `validate` tool so the LLM can validate the operation without actually hitting the GraphQL endpoint. It first validates the syntax of the operation, and then checks it against the introspected schema for validation.

#### Minify introspect return value - @pubmodmatt PR #178

The `introspect` and `search` tools now have an option to minify results. Minified GraphQL SDL takes up less space in the context window.

#### Add search tool - @pubmodmatt PR #171

A new experimental `search` tool has been added that allows the AI model to specify a set of terms to search for in the GraphQL schema. The top types matching that search are returned, as well as enough information to enable creation of GraphQL operations involving those types.

## 0.5.2 (2025-07-10)

### 🐛 Fixes

#### Fix ServerInfo - @pubmodmatt PR #183

The server will now report the correct server name and version to clients, rather than the Rust MCP SDK name and version.

## 0.5.1 (2025-07-08)

### 🐛 Fixes

#### Fix an issue with rmcp 0.2.x upgrade - @pubmodmatt PR #181

Fix an issue where the server was unresponsive to external events such as changes to operation collections.

## 0.5.0 (2025-07-08)

### ❗ BREAKING ❗

#### Deprecate -u,--uplink argument and use default collection - @Jephuff PR #154

`--uplink` and `-u` are deprecated and will act as an alias for `--uplink-manifest`. If a schema isn't provided, it will get fetched from uplink by default, and `--uplink-manifest` can be used to fetch the persisted queries from uplink.
The server will now default to the default MCP tools from operation collections.

### 🚀 Features

#### Add --version argument - @Jephuff PR #154

`apollo-mcp-server --version` will print the version of apollo-mcp-server currently installed

#### Support operation variable comments as description overrides - @alocay PR #164

Operation comments for variables will now act as overrides for variable descriptions

#### Include operation name with GraphQL requests - @DaleSeo PR #166

Include the operation name with GraphQL requests if it's available.

```diff
{
   "query":"query GetAlerts(: String!) { alerts(state: ) { severity description instruction } }",
   "variables":{
      "state":"CO"
   },
   "extensions":{
      "clientLibrary":{
         "name":"mcp",
         "version": ...
      }
   },
+  "operationName":"GetAlerts"
}
```

### 🐛 Fixes

#### The execute tool handles invalid operation types - @DaleSeo PR #170

The execute tool returns an invalid parameters error when the operation type does not match the mutation mode.

#### Skip unnamed operations and log a warning instead of crashing - @DaleSeo PR #173

Unnamed operations are now skipped with a warning instead of causing the server to crash

#### Support retaining argument descriptions from schema for variables - @alocay PR #147

Use descriptions for arguments from schema when building descriptions for operation variables.

#### Invalid operation should not crash the MCP Server - @DaleSeo PR #176

Gracefully handle and skip invalid GraphQL operations to prevent MCP server crashes during startup or runtime.

## 0.4.2 (2025-06-24)

### 🚀 Features

#### Pass in --collection default to use default collection - @Jephuff PR #151

--collection default will use the configured default collection on the graph variant specified by the --apollo-graph-ref arg

## 0.4.1 (2025-06-20)

### 🐛 Fixes

#### Fix tool update on every poll - @Jephuff PR #146

Only update the tool list if an operation was removed, changed, or added.

## 0.4.0 (2025-06-17)

### 🚀 Features

#### Add `--collection <COLLECTION_ID>` as another option for operation source - @Jephuff PR #118

Use operation collections as the source of operations for your MCP server. The server will watch for changes and automatically update when you change your operation collection.

#### Allow overriding registry endpoints - @Jephuff PR #134

Set APOLLO_UPLINK_ENDPOINTS and APOLLO_REGISTRY_URL to override the endpoints for fetching schemas and operations

#### Add client metadata to GraphQL requests - @pubmodmatt PR #137

The MCP Server will now identify itself to Apollo Router through the `ApolloClientMetadata` extension. This allows traffic from MCP to be identified in the router, for example through telemetry.

#### Update license to MIT - @kbychu PR #122

The Apollo MCP Server is now licensed under MIT instead of ELv2

### 🐛 Fixes

#### Fix GetAstronautsCurrentlyInSpace query - @pubmodmatt PR #114

The `GetAstronautsCurrentlyInSpace` in the Quickstart documentation was not working.

#### Change explorer tool to return URL - @pubmodmatt PR #123

The explorer tool previously opened the GraphQL query directly in the user's browser. Although convenient, this would only work if the MCP Server was hosted on the end user's machine, not remotely. It will now return the URL instead.

#### Fix bug in operation directory watching - @pubmodmatt PR #135

Operation directory watching would not trigger an update of operations in some cases.

#### fix: handle headers with colons in value - @DaleSeo PR #128

The MCP server won't crash when a header's value contains colons.

### 🛠 Maintenance

#### Automate changesets and changelog - @pubmodmatt PR #107

Contributors can now generate a changeset file automatically with:

```console
cargo xtask changeset create
```

This will generate a file in the `.changesets` directory, which can be added to the pull request.

### [0.3.0] - 2025-05-29

#### 🚀 Features

- Implement the Streamable HTTP transport. Enable with `--http-port` and/or `--http-address`. (#98)
- Include both the type description and field description in input schema (#100)
- Hide String, ID, Int, Float, and Boolean descriptions in input schema (#100)
- Set the `readOnlyHint` tool annotation for tools based on GraphQL query operations (#103)

#### 🐛 Fixes

- Fix error with recursive input types (#100)

### [0.2.1] - 2025-05-27

#### 🐛 Fixes

- Reduce the log level of many messages emitted by the server so INFO is less verbose, and add a `--log` option to specify the log level used by the MCP Server (default is INFO) (#82)
- Ignore mutations and subscriptions rather than erroring out (#91)
- Silence \_\_typename used in operations errors (#79)
- Fix issues with the `introspect` tool. (#83)
  - The tool was not working when there were top-level subscription in the schema
  - Argument types were not being resolved correctly
- Improvements to operation loading (#80)
  - When specifying multiple operation paths, all paths were reloaded when any one changed
  - Many redundant events were sent on startup, causing verbose logging about loaded operations
  - Better error handling for missing, invalid, or empty operation files
- The `execute` tool did not handle variables correctly (#77 and #93)
- Cycles in schema type definitions would lead to stack overflow (#74)

### [0.2.0] - 2025-05-21

#### 🚀 Features

- The `--operations` argument now supports hot reloading and directory paths. If a directory is specified, all .graphql files in the directory will be loaded as operations. The running server will update when files are added to or removed from the directory. (#69)
- Add an optional `--sse-address` argument to set the bind address of the MCP server. Defaults to 127.0.0.1. (#63)

#### 🐛 Fixes

- Fixed PowerShell script (#55)
- Log to stdout, not stderr (#59)
- The `--directory` argument is now optional. When using the stdio transport, it is recommended to either set this option or use absolute paths for other arguments. (#64)

#### 📚 Documentation

- Fix and simplify the example `rover dev --mcp` commands

### [0.1.0] - 2025-05-15

#### 🚀 Features

- Initial release of the Apollo MCP Server

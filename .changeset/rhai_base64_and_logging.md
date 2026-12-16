---
default: minor
---

# Add Base64 and leveled logging functions to Rhai scripts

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

# JSON-RPC API — `mohawk-fabric-afxd` v0.2.0

This document specifies the newline-delimited JSON-RPC 2.0 interface of the
Mohawk Fabric AF_XDP plugin. It is the contract for core integrators and for
any client that speaks to the plugin over its Unix socket or TCP listener.

The AF_XDP datapath is **not** part of this API and is not implemented in
v0.2.0. See the AF_XDP design document for the separate, future contract.

## Status labels

- **Contract** — defined by the Phase 1 implementation spec and safe for
  integrators to rely on.
- **Verified** — exercised by the docs workstream in this worktree at the docs
  commit (build, tests, and/or a live smoke test).
- **Core-in-parallel** — a v0.2.0 behavior implemented by the core workstream
  in parallel. It is documented here but was not independently re-verified by
  the docs workstream; re-run `make verify` and the conformance suite on the
  merged tree.
- **Not implemented** — no implementation exists; do not depend on it.

| Area | Status |
| --- | --- |
| Framing, batching, notifications, `id`/`params` validation, error codes | Contract; baseline build/tests green (the 0.1.0 scaffold exercises a subset) |
| `hello`/`ping`/`capabilities` result shapes | Contract; smoke-verified over Unix and TCP on the baseline; v0.2.0 fields are contract |
| `health`/`metrics`, API-version rejection, auth, limits/timeouts, ready file, socket mode, graceful shutdown, exit codes | Core-in-parallel: specified and documented; verify on the merged tree |
| AF_XDP datapath, mTLS, zero-copy | Not implemented (unverified by design) |

## 1. Transport and framing

- The plugin listens on **one** transport: a Unix domain stream socket or a TCP
  socket. `--socket` and `--tcp` are mutually exclusive; supplying both is a
  usage error (exit 2), not a fallback to one transport.
- Framing is **one JSON value per line**, UTF-8, LF-terminated. Empty lines are
  ignored and produce no response.
- Maximum frame size is `--max-frame-bytes` (default `1048576`, i.e. 1 MiB),
  counting bytes **excluding** the terminating newline. A frame of exactly the
  limit is accepted; one byte over is oversized.
- An oversized frame produces a single parse/request error response
  (`-32600`, `id: null`) and the server **closes the connection**. The client
  should reconnect rather than retry on the same socket.
- A partial line or an idle connection that produces no complete line within
  `--read-timeout-ms` (default `30000`) is closed and counted as a timeout; no
  response is sent. The timer restarts as new data arrives.
- A write that cannot complete within `--write-timeout-ms` (default `10000`)
  closes the connection.
- There is no binary framing, compression, TLS, or HTTP. TCP is plaintext; use
  a tunnel or mTLS outside the plugin for untrusted networks (see
  [SECURITY](SECURITY.md)).
- Requests on one connection are processed and answered in order. Separate
  connections are handled concurrently.

## 2. Message shapes

### Request

```json
{"jsonrpc":"2.0","id":1,"method":"hello","params":{}}
```

- `jsonrpc` must be the string `"2.0"`. Any other value, or a missing/non-string
  `jsonrpc`, is an invalid request (`-32600`).
- `method` must be a string and is required. A missing or non-string `method` is
  an invalid request (`-32600`).
- `params` is optional. For the methods defined here it must be an object;
  omitted or `null` is treated as an empty object (current implementation). An
  array, string, number, or boolean `params` is invalid params (`-32602`). The
  spec defines omitted/object/array; arrays are not accepted by these methods.
- `id` must be a string or number, or absent/null for a notification. Any other
  type (object, array, boolean) is an invalid request; the response uses
  `"id": null` because the id cannot be echoed.
- **Notification:** omit `id`, or set `id` to `null`. Notifications produce no
  response. Note that this follows the Phase 1 spec, which treats `id: null` as
  a notification; strict JSON-RPC 2.0 would call that an invalid request. Clients
  should simply omit `id` for notifications.

### Response

Success:

```json
{"jsonrpc":"2.0","id":1,"result":{ ... }}
```

Failure:

```json
{"jsonrpc":"2.0","id":1,"error":{"code":-32602,"message":"invalid params"}}
```

- `id` is echoed for requests (the same string/number value). Parse errors and
  invalid id types use `"id": null`.
- An error object contains `code` (number) and `message` (string). `data` is
  not used by this server. Messages are human-readable; clients must branch on
  `code`, not on message text.
- Notifications have no response. A batch containing only notifications is a
  notification-only batch: the current implementation sends no response (the
  spec's "omitting notifications" can also be read as an empty array). Do not
  require a body for a notification-only batch.

### Batch

A line containing a JSON array is a batch of requests/notifications.

- Responses are returned as an array in **request order**, with notifications
  omitted. Batch responses are not wrapped in another object.
- An empty array (`[]`) is an invalid request: one `-32600` response with
  `"id": null` (not an array).
- A batch with only notifications returns `[]`.
- Batches are not nested. A nested array element is not a request and gets
  `-32600` with `"id": null`.
- The whole line (including the array brackets) counts toward
  `--max-frame-bytes`.
- If the line is not valid JSON, the response is `-32700` with `"id": null`;
  this applies to a malformed batch just as to a malformed single request.

## 3. Validation order and error codes

Processing order for a line (or each element of a batch):

1. Read and size-check the line (oversized → `-32600` with `id: null`, then
   close).
2. Parse JSON (`-32700` with `id: null` on failure).
3. Check the top-level shape: object = single request, array = batch, anything
   else = `-32600` with `id: null`.
4. Check request structure: `jsonrpc` exactly `"2.0"`, string `method`, and a
   valid `id` (string/number/absent/null). Violations are `-32600`; use
   `id: null` when the id is absent or invalid.
5. Check params shape for the entry: omitted/`null` is empty; an array,
   string, number, or boolean is `-32602` (this check precedes auth).
6. If auth is enabled, check `params.auth` for this entry (`-32001` for
   requests; notifications with bad auth are dropped and the connection is
   closed).
7. Dispatch the method and validate its fields (`-32601` unknown method,
   `-32602` invalid/unknown params, `-32603` internal failure).

Auth is checked before method dispatch. Structural validation happens before
auth, so a malformed request is reported as malformed rather than as an auth
failure.

| Code | Name | When |
| --- | --- | --- |
| `-32700` | Parse error | Line is not valid JSON. Response id is `null`. |
| `-32600` | Invalid request | Top-level value is not an object/array; empty batch; missing/non-string `jsonrpc`; missing/non-string `method`; invalid `id` type; oversized frame. Response id is `null` when the id is absent/invalid. |
| `-32601` | Method not found | `method` is not one of `hello`, `ping`, `capabilities`, `health`, `metrics`. Params are not validated for unknown methods. |
| `-32602` | Invalid params | `params` is not an object (or is an array) for a defined method; a field has the wrong type or is not defined for the method; `api_version` is not the integer 1 (including 0, negatives, non-integers, strings, booleans, or null); `hello` requests an unsupported version. |
| `-32603` | Internal error | Unexpected server-side failure while handling a request. |
| `-32001` | Auth failed | Auth is enabled and `params.auth` is missing, not a string, or does not equal the token. The message is generic and never includes the token. |

Messages are implementation-defined. Clients must not parse them.

## 4. Methods

All methods accept omitted or empty-object `params`. Results are objects.
Unknown methods return `-32601` before params are validated.

### `hello`

Negotiation and capability discovery.

Request params (all optional):

- `api_version` (number): the client's protocol API version. Omitted means 1
  (legacy). Must be the JSON integer `1`; `1.0`, `1.5`, strings, booleans, and
  `null` return `-32602` (messages vary: unsupported version, unsigned-integer,
  or number-type error). Other integers (including 0 and negatives) return
  `-32602`.
- `auth` (string): the token, present only when auth is enabled.

Result (Unix example; TCP uses `"tcp"` and `"tcp-loopback"` instead):

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "name": "mohawk-fabric-afxd",
    "version": "0.2.0",
    "api_version": 1,
    "negotiated_api_version": 1,
    "protocol": "mohawk.afxd",
    "active_transport": "unix",
    "capabilities": [
      "jsonrpc-2.0",
      "batch",
      "notifications",
      "health",
      "metrics",
      "unix-socket"
    ],
    "zero_copy": false,
    "limits": {
      "max_frame_bytes": 1048576,
      "max_connections": 256,
      "read_timeout_ms": 30000,
      "write_timeout_ms": 10000
    }
  }
}
```

Field notes:

- `version` is the plugin package version (`0.2.0` for this release).
- `api_version` is the version the server implements; `negotiated_api_version`
  is the version agreed for this connection (always 1 here).
- `active_transport` is `"unix"` or `"tcp"` — the one transport configured.
- `capabilities` contains the common tokens plus **only the active transport
  token** (`unix-socket`, `tcp-loopback` for loopback TCP, or `tcp-remote` for
  authenticated non-loopback TCP in the current implementation). It does not
  advertise both transports. When auth is enabled, the current implementation
  also adds a `token-auth` token (an informational extra; the Phase 1 spec does
  not list it).
- `zero_copy` is `false`; zero-copy is not implemented.
- `limits` echoes the server frame/connection/read/write limits. It does not
  include the graceful drain timeout.

### `ping`

Returns `{"pong":true}`. Useful as a liveness/latency check.

### `capabilities`

Returns the server's full capability/limit description:

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "result": {
    "api_version": 1,
    "min_api_version": 1,
    "max_api_version": 1,
    "active_transport": "unix",
    "transport": "unix",
    "max_frame_bytes": 1048576,
    "max_connections": 256,
    "read_timeout_ms": 30000,
    "write_timeout_ms": 10000,
    "idle_timeout_ms": 30000,
    "zero_copy": false,
    "auth": "none",
    "batch": true,
    "notifications": true,
    "health": true,
    "metrics": true
  }
}
```

Field notes:

- `transport` is `"unix"` or `"tcp"`; `active_transport` carries the same value.
- `idle_timeout_ms` equals `read_timeout_ms`.
- `auth` is `"none"` or `"token"` depending on whether a token is configured.
- All capability booleans are `true` in v0.2.0 except `zero_copy`, which is
  `false`.

### `health`

Params must be omitted or an empty object. Result:

```json
{
  "jsonrpc": "2.0",
  "id": 3,
  "result": {
    "status": "ok",
    "ready": true,
    "version": "0.2.0",
    "api_version": 1,
    "active_transport": "unix"
  }
}
```

`ready` is `true` once the listener is bound and accepting. `health` is a
liveness/readiness probe for the process, not a check of downstream dependencies
(the plugin has none in v0.2.0).

### `metrics`

Params must be omitted or an empty object. Result is a JSON object of cumulative
counters, for example:

```json
{
  "jsonrpc": "2.0",
  "id": 4,
  "result": {
    "version": "0.2.0",
    "api_version": 1,
    "active_transport": "unix",
    "uptime_secs": 12,
    "connections_accepted": 3,
    "connections_active": 1,
    "connections_closed": 2,
    "requests_total": 10,
    "responses_ok": 9,
    "responses_error": 1,
    "parse_errors": 0,
    "invalid_requests": 0,
    "oversized_frames": 0,
    "timeouts": 0,
    "notifications": 2,
    "bytes_read": 1234,
    "bytes_written": 2345
  }
}
```

(The numbers above are illustrative.)

Counter semantics:

| Field | Meaning |
| --- | --- |
| `version` | Plugin package version string. |
| `api_version` | Protocol API version implemented (1). |
| `active_transport` | `"unix"` or `"tcp"`. |
| `uptime_secs` | Seconds since process start. |
| `connections_accepted` | Cumulative connections accepted by the listener. |
| `connections_active` | Connections currently open. |
| `connections_closed` | Cumulative connections closed (including errors/timeouts). |
| `requests_total` | Cumulative requests (entries with an id) received. Notifications are counted separately. |
| `responses_ok` | Cumulative successful responses sent. |
| `responses_error` | Cumulative error responses sent. |
| `parse_errors` | Cumulative `-32700` responses. |
| `invalid_requests` | Cumulative `-32600` responses. |
| `oversized_frames` | Cumulative frames rejected for size. |
| `timeouts` | Cumulative connections closed due to read/write timeout. |
| `notifications` | Cumulative notification entries received. |
| `bytes_read` | Cumulative bytes read from connections (data plus framing). |
| `bytes_written` | Cumulative bytes written to connections (responses plus framing). |

The current implementation also returns informational extras not listed in the
Phase 1 spec: `auth` (`none`/`token`), `connections_rejected` (connections
closed for exceeding `--max-connections`), and `pid` (process id). Treat them
as informational; clients must ignore unknown fields.

`uptime_secs` is whole seconds since process start (not fractional).
`requests_total` counts object-valued entries handled, including notifications
and entries later rejected, so it is not simply the number of responses.
`notifications` counts notification entries that reached processing. Counters
are cumulative since process start and monotonically non-decreasing; they reset
when the process restarts. `responses_ok + responses_error` counts responses
actually sent and can be less than `requests_total - notifications` when entries
are rejected before a response or a connection is closed (oversized frame,
timeout, or an unauthenticated notification that was dropped). Counter increment
points are best-effort diagnostics; the field names and types above are the
contract. If a build disagrees with these definitions, report it rather than
depending on the ambiguity.

## 5. API-version negotiation

- The server implements API version **1** only.
- `hello` is the negotiation exchange. A client sends `params.api_version`; the
  server replies with `api_version` and `negotiated_api_version` set to 1.
- Omitted `api_version` assumes **1** (legacy 0.1.0 clients).
- A present `api_version` other than 1 returns `-32602`. This includes 2, 0,
  negatives, non-integers (`1.0`, `1.5`), strings, booleans, and `null`; the
  message varies (`unsupported api_version: N` for out-of-range integers,
  `must be an unsigned integer` for negatives/non-integers, `must be a number`
  for strings/booleans/null). There is no downgrade negotiation and no server
  support for 2.
- `capabilities` reports `min_api_version` and `max_api_version` as 1.
- `api_version` is not repeated on subsequent requests; a connection speaks
  version 1. Clients should call `hello` first and check
  `negotiated_api_version` before using other methods.
- When auth is enabled, `params.auth` is still required on `hello`; API version
  and auth are independent.

## 6. Authentication

- Configure a token with `--auth-token-file <PATH>` or
  `--auth-token-env <VAR>`. The token is read from the file or environment; it
  is **never** passed as a command-line argument. Passing it on a command line
  exposes it to process listings, shell history, and logs.
- When auth is enabled, **every** request — including every entry in a batch
  and every notification — must carry `params.auth` equal to the token. The
  comparison is constant-time.
- Auth is checked before method dispatch. A missing, non-string, or incorrect
  token yields `-32001` for requests. For notifications, the notification is
  dropped and the connection is closed after logging.
- In a batch, each entry is authenticated independently: valid entries are
  processed and receive responses; invalid entries receive `-32001`. A
  notification with invalid auth drops the connection.
- The token is never logged, never echoed in error messages, and never included
  in metrics. Error messages are generic (for example `authentication failed`).
- When auth is disabled, do not send `params.auth`: the current implementation
  rejects it as an unexpected parameter with `-32602`. (The spec does not define
  this case; treat `params.auth` as valid only when a token is configured.) Its
  presence is never authentication.
- Non-loopback TCP without a token is a startup failure (exit 2, fail closed).
  Loopback TCP without a token is allowed; if a token is configured it is
  required.
- Token rotation requires a restart with the new token; existing connections
  are closed with the process. There is no hot reload or per-connection token
  refresh in v0.2.0.
- A token is a shared secret in the request body. Prefer a Unix socket with
  filesystem permissions, or a private network/tunnel, over exposing TCP.
  Token auth is not a substitute for transport encryption or mTLS.

## 7. Limits, timeouts, and connection behavior

| Limit | Flag | Default | Behavior |
| --- | --- | --- | --- |
| Max frame | `--max-frame-bytes` | `1048576` | Frame > limit → `-32600` (`id: null`) then close. Exactly the limit is allowed. |
| Max connections | `--max-connections` | `256` | A new connection while at the limit is closed without a JSON response (connection-level backpressure). It is not admitted. |
| Read/idle timeout | `--read-timeout-ms` | `30000` | No complete line within the window → close and count a timeout. |
| Write timeout | `--write-timeout-ms` | `10000` | Stalled write → close. |
| Graceful drain | `--graceful-timeout-ms` | `5000` | On SIGTERM/SIGINT: stop accepting, wait up to this long for active connections, then close the rest and exit 0. |

- `capabilities.idle_timeout_ms` equals `read_timeout_ms`.
- Implementation caps: `--max-frame-bytes` 1..=67108864, `--max-connections`
  1..=65536, and timeouts 1..=3600000 ms; `0` or out-of-range values exit 2.
  (The spec gives defaults but not these ceilings.)
- Limits are per process and set at startup; there is no runtime reconfiguration.
- Max connections applies per transport/process. When the limit is reached, the
  server does not emit a protocol error: the peer sees EOF/close. Clients should
  treat that as "busy, back off and retry" rather than a protocol violation.
- Timeouts and oversized frames produce no application-level retry signal beyond
  the close; clients should reconnect and can retry idempotent requests
  (`ping`, `hello`) safely. Non-idempotent requests should not be blindly
  retried after a timeout without an application-level idempotency story (v0.2.0
  has none).

## 8. Transport-specific behavior

### Unix domain socket

- Path: `--socket <PATH>`, or default
  `$XDG_RUNTIME_DIR/mohawk-fabric-afxd.sock`, else
  `$TMPDIR/mohawk-fabric-afxd.sock` (or `/tmp/...` when unset).
- The socket is created with mode `--socket-mode` (default `0660`), applied after
  bind so it is independent of the umask. Modes are parsed as octal; values
  above `0777` are invalid (exit 2); `0777` is accepted with a warning because
  a world-accessible socket path is unsafe.
- If the path is already in use, the server probes with a connect attempt. A
  live listener means another server is running: exit 1 with a clear error. A
  stale socket with no listener is removed and the path is rebound. This probe
  is best-effort and does not coordinate simultaneous startups.
- On clean shutdown (SIGTERM/SIGINT), the socket path is unlinked only if it
  still refers to this process's socket (compare `fstat` device/inode). If the
  path was replaced, the plugin leaves it alone.
- Peer credentials (`SO_PEERCRED`: uid/gid/pid) are available for logging and
  operations. v0.2.0 does not implement uid/gid-based allowlisting; the socket
  mode and parent directory permissions are the access control.
- Unix sockets are not encrypted; filesystem permissions are the boundary.

### TCP

- Bind address: `--tcp <ADDR>` (for example `127.0.0.1:9000` or `:0`). Mutually
  exclusive with `--socket` (exit 2 if both).
- Loopback binds (`127.0.0.0/8`, `::1`, or `localhost`) are allowed without a
  token. Any other bind address (`0.0.0.0`, `::`, a LAN IP) requires an auth
  token; without one the server exits 2 (fail closed).
- `TCP_NODELAY` is enabled on accepted streams to avoid Nagle-induced latency.
  Sequential loopback pings should be well below the old ~41 ms baseline; this
  is a performance expectation, not a protocol guarantee.
- `--tcp :0` requests an ephemeral port. A leading `:` normalizes to
  `0.0.0.0`, which is non-loopback, so `--tcp :0` requires an auth token (exit
  2 without one). The actual bound address:port is written to `--ready-file`
  (and logged); for `:0` this may read `0.0.0.0:<port>`, so connect via loopback
  or the intended host using the port. `hello`/`capabilities` do not expose the
  port.
- TCP peers are identified by IP:port in logs; there are no peer credentials
  beyond that and no certificates/mTLS in v0.2.0.

### Ready file

- `--ready-file <PATH>` is written only after the listener is bound and
  accepting, using an atomic temp-file-plus-rename in the same directory.
- Content is `unix <socket-path>\n` or `tcp <bound-host:port>\n`. For
  `--tcp :0`, the actual assigned port is used.
- If the ready file cannot be written, startup fails (exit 1).
- Cleanup on exit is not part of the contract; a ready file can be stale after a
  crash. Treat it as a hint and verify with a `health` call or socket probe
  before assuming the plugin is healthy.

## 9. Logging (summary)

Logs go to **stderr** (structured JSON by default, or text with
`--log-format text`). Records include a timestamp, level, message, and safe
operational fields such as transport, address/socket path, method, duration,
status, and peer identifiers (uid/pid for Unix, IP:port for TCP). Tokens and
full request bodies are never logged at info level. See
[ARCHITECTURE](ARCHITECTURE.md) for the full operational logging model.

## 10. Examples

### Unix socket with auth

Start:

```sh
mohawk-fabric-afxd \
  --socket /run/mohawk-fabric-afxd/sock \
  --auth-token-file /etc/mohawk-fabric-afxd/token \
  --ready-file /run/mohawk-fabric-afxd/ready
```

Send (using `nc -U`, `socat`, or any Unix-socket client; the token is
placeholder text, not a real secret):

```json
{"jsonrpc":"2.0","id":1,"method":"hello","params":{"api_version":1,"auth":"TOKEN"}}
```

Response:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "name": "mohawk-fabric-afxd",
    "version": "0.2.0",
    "api_version": 1,
    "negotiated_api_version": 1,
    "protocol": "mohawk.afxd",
    "active_transport": "unix",
    "capabilities": ["jsonrpc-2.0", "batch", "notifications", "health", "metrics", "unix-socket"],
    "zero_copy": false,
    "limits": {
      "max_frame_bytes": 1048576,
      "max_connections": 256,
      "read_timeout_ms": 30000,
      "write_timeout_ms": 10000
    }
  }
}
```

A Python client equivalent (no extra dependencies):

```python
import json, socket

token = open("/etc/mohawk-fabric-afxd/token").read().strip()
req = {"jsonrpc": "2.0", "id": 1, "method": "hello",
       "params": {"api_version": 1, "auth": token}}
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
    s.connect("/run/mohawk-fabric-afxd/sock")
    s.sendall((json.dumps(req) + "\n").encode())
    print(s.makefile("r").readline())
```

### TCP on loopback with token from the environment

Start:

```sh
AFXD_TOKEN="$(cat /etc/mohawk-fabric-afxd/token)" \
mohawk-fabric-afxd --tcp 127.0.0.1:9000 --auth-token-env AFXD_TOKEN
```

Send:

```json
{"jsonrpc":"2.0","id":2,"method":"ping","params":{"auth":"TOKEN"}}
```

Response:

```json
{"jsonrpc":"2.0","id":2,"result":{"pong":true}}
```

A non-loopback bind without a token exits 2 instead of opening a port:

```sh
mohawk-fabric-afxd --tcp 0.0.0.0:9000
# exit 2: non-loopback TCP requires an auth token
```

### Batch with a notification

Request line:

```json
[{"jsonrpc":"2.0","id":1,"method":"ping"},
 {"jsonrpc":"2.0","method":"ping"},
 {"jsonrpc":"2.0","id":2,"method":"does-not-exist"}]
```

Response (notification omitted, order preserved):

```json
[
  {"jsonrpc":"2.0","id":1,"result":{"pong":true}},
  {"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"method not found: does-not-exist"}}
]
```

### Version rejection

Request:

```json
{"jsonrpc":"2.0","id":3,"method":"hello","params":{"api_version":2}}
```

Response:

```json
{"jsonrpc":"2.0","id":3,"error":{"code":-32602,"message":"unsupported api_version"}}
```

### Auth failure

Request:

```json
{"jsonrpc":"2.0","id":4,"method":"ping","params":{"auth":"wrong-token"}}
```

Response (the token is never echoed):

```json
{"jsonrpc":"2.0","id":4,"error":{"code":-32001,"message":"authentication failed"}}
```

### Malformed JSON and invalid params

```json
{not json}
```
→ `{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"parse error"}}`

```json
{"jsonrpc":"2.0","id":5,"method":"hello","params":"nope"}
```
→ `{"jsonrpc":"2.0","id":5,"error":{"code":-32602,"message":"invalid params"}}`

```json
[]
```
→ `{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"invalid request"}}`

## 11. Client checklist

- Speak one JSON value per line, UTF-8, LF-terminated; ignore empty lines.
- Handle single responses and batch response arrays; omit/ignore notifications
  (the server sends none).
- Echo `id` exactly (string or number); use strings for ids that must survive
  JSON number precision.
- Call `hello`, check `negotiated_api_version` and `active_transport`, and read
  the active transport capability token. Do not assume both transports exist.
- Send `params.auth` in every request when auth is enabled; never log it.
- Treat `-32001` as an authentication problem: re-read the token and reconnect
  if necessary. Treat `-32602` as a client bug, not a transient error.
- Handle EOF/close as a disconnect: reconnect with backoff. Do not assume a
  response will arrive after a timeout or oversized frame (the connection is
  closed).
- Respect the advertised limits; keep frames under `max_frame_bytes` and
  concurrency under `max_connections`.
- Use `health` for readiness and `metrics` for diagnostics; do not use
  `metrics` for per-request tracing.
- For Unix sockets, ensure the client is in the socket's group (or otherwise
  permitted by mode/parent directory). For TCP, bind clients to loopback or a
  trusted network and use a tunnel/mTLS when the network is untrusted.

## 12. Edge cases and limits of this specification

- **Invalid UTF-8 in a frame:** the current implementation responds `-32700`
  (`id: null`) and keeps the connection open. The spec does not mandate a
  response or a close; clients should not depend on either.
- **CRLF:** the current implementation strips one trailing CR before LF. The
  spec defines LF-terminated lines; send LF and do not rely on CR tolerance in
  other implementations.
- **Params content:** `params` must be an object (omitted or `null` = empty).
  Arrays, strings, numbers, and booleans are `-32602`. Unknown fields for a
  method are rejected with `-32602`; there is no open parameter extension. When
  auth is disabled, `params.auth` is rejected as unexpected (`-32602`).
- **Notification-only batch:** the current implementation sends no response; the
  spec's omission rule can also be read as an empty array. Do not require a
  body.
- **Notification with invalid params:** no response is sent; the entry is dropped
  and counted as a notification. The connection normally stays open unless auth,
  size, or a timeout applies.
- **Server-to-client messages:** the plugin sends only responses to requests.
  It does not push notifications or subscriptions.
- **Very large numeric ids:** JSON numbers are not exact for all 64-bit values
  in every client language. Use string ids when id precision matters.
- **Concurrent requests per connection:** processed in order; a slow handler
  delays later requests on that connection (there are no long-running handlers
  in v0.2.0).
- **Ready file after crash:** not cleaned up by contract; verify before use.

If a behavior here and a merged implementation disagree, the implementation is
the bug: report it with the request, response, and transport so the contract can
be corrected or the conformance suite extended.

## 13. Implementation notes and spec gaps

The Phase 1 spec is the contract. The current core build also shows these
additive or underspecified behaviors; integrators should not rely on unspecified
behavior, but should know them:

- Informational extras: `hello` adds a `token-auth` capability when auth is
  enabled; `capabilities` adds `protocol` and a `capabilities` array; `metrics`
  adds `auth`, `connections_rejected`, and `pid`.
- Non-loopback TCP advertises the capability token `tcp-remote`; the spec names
  only `unix-socket` and `tcp-loopback`.
- Params are strict: unknown fields are `-32602`; `params.auth` when auth is
  disabled is `-32602`; `params: null` is treated as omitted. The spec is
  silent on these cases.
- A notification-only batch produces no response (the spec could imply `[]`).
- Invalid UTF-8 gets `-32700` and the connection stays open; CRLF is tolerated
  (the spec defines LF).
- Shutdown: the spec requires SIGTERM/SIGINT graceful drain and unlink only if
  the socket is still owned (fstat device/inode). Confirm the merged build
  enforces both; treat any deviation as a release blocker.
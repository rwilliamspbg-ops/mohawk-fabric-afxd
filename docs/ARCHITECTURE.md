# Plugin architecture

```
Core (Apache-2.0)                     Plugin (AGPL-3.0, separate repo)
      │                                        │
      │  Unix stream socket (default)           │
      │  or TCP loopback (opt-in)               │
      └────────────────────────────────────────┘
            newline-delimited JSON-RPC 2.0
            hello → negotiated api_version, capabilities
            ping / capabilities / health / metrics
      │
      └─ ggml-rpc (default transport, always available)
```

The plugin is a separate process/container. It is not statically linked, not
loaded with `dlopen`, and not a Go plugin. The core can run without it and uses
`ggml-rpc` by default; a plugin crash, missing socket, or version mismatch must
not crash the core.

## 1. Scope

v0.2.0 is the hardened IPC scaffold: a stable JSON-RPC 2.0 boundary between the
core and an optional transport process, with limits, optional token auth,
health/metrics, readiness, socket lifecycle, and graceful shutdown.

**The AF_XDP datapath is not implemented.** There is no XDP program, AF_XDP
socket, UMEM/fill-ring setup, zero-copy path, or kernel-bypass behavior in this
release. AF_XDP is a separate design/roadmap item; see the AF_XDP datapath section below and the AF_XDP design
document.

## 2. Process boundary and deployment model

- **Separate process.** The plugin is its own executable (and may run in its
  own container). It communicates with the core only over the configured
  transport.
- **No in-process linking.** Do not link the plugin into the core; that would
  erase the AGPL/Apache-2.0 boundary and the process isolation. See
  [SECURITY](SECURITY.md) and the README license section.
- **One active transport per process.** `--socket` or `--tcp`, never both. The
  transport is fixed for the process lifetime; there is no runtime switch.
- **Optional dependency.** The core treats the plugin as an optional transport:
  absence/crash/version mismatch falls back to `ggml-rpc` or returns a clear
  error. Plugin startup is not required for core operation.
- **Two transports, different trust properties.** Unix sockets rely on
  filesystem permissions and peer credentials; TCP relies on the bind address
  and optional token auth. TCP is plaintext and, for non-loopback binds,
  requires a token (exit 2 otherwise). mTLS is not implemented; untrusted
  networks need mTLS or a tunnel outside the plugin.

## 3. Components

| Component | Responsibility |
| --- | --- |
| CLI/arg parsing | Parse flags, validate combinations (`--socket` + `--tcp` → exit 2), enforce non-loopback-TCP-without-token → exit 2, print `--version`/`--help`, map errors to exit codes. |
| Listener | Bind the Unix path or TCP address; apply socket mode; handle stale sockets; accept connections. |
| Connection handler | Per-connection read loop with read/write timeouts, framing, size limits, and ordered responses. |
| Framing/limits | One JSON value per LF-terminated line; enforce `--max-frame-bytes`; ignore empty lines; close on oversized frames/timeouts. |
| JSON-RPC dispatch | Parse/validate requests and batches, dispatch methods, build responses/errors, enforce notifications and batch ordering. |
| Auth | Read/token handling from env/file, constant-time compare, per-request check before dispatch, never log the token. |
| Health/metrics | `health` readiness/liveness result; cumulative `metrics` counters. |
| Logging | Structured JSON (default) or text logs to stderr with safe fields; no tokens or full bodies at info. |
| Signals/shutdown | SIGTERM/SIGINT → stop accepting, drain, close remaining, exit 0, unlink Unix socket only if still owned. |
| Ready file | Atomic write after bind/listen with the actual address (including ephemeral TCP ports). |

## 4. Startup sequence

1. Parse args; reject unknown/missing arguments and `--socket` + `--tcp` with
   exit 2.
2. Resolve the Unix path or TCP address. If TCP is non-loopback and no token is
   configured, exit 2 (fail closed).
3. Bind the listener. On Unix `EADDRINUSE`, probe with a connect: a live listener
   → exit 1; a stale socket → remove and rebind. Concurrent startups are not
   coordinated.
4. Apply the Unix socket mode (`0660` default, umask-independent; `0777` warns).
5. Write `--ready-file` atomically (temp + rename) with `unix <path>` or
   `tcp <host:port>` (actual port for `:0`). Failure → exit 1.
6. Start accepting. `health` becomes usable once the listener is bound.

Exit codes: `0` clean shutdown/success, `1` runtime bind/serve/ready-file
failure, `2` usage/config error.

## 5. Active transport and version handshake

- `hello` and `capabilities` report the one active transport: `active_transport`
  is `"unix"` or `"tcp"`; the capability token is `unix-socket`,
  `tcp-loopback` (loopback TCP), or `tcp-remote` (authenticated non-loopback
  TCP in the current implementation). Only that token is advertised — never
  both. When auth is enabled, a `token-auth` token is also included as an
  informational extra.
- The server implements protocol API version **1**. `hello` is the negotiation
  exchange: missing `api_version` assumes 1 (legacy), `1` succeeds, any other
  value returns `-32602` (`unsupported api_version`). There is no downgrade and
  no version 2 support.
- `capabilities` reports `min_api_version`/`max_api_version` as 1.
- The server serves API 1 from the first message; `hello` is the explicit
  negotiation/discovery step, not a hard prerequisite. Clients should call it
  first and check `negotiated_api_version`.
- The core should treat a plugin/advertised version mismatch as a fallback or a
  clear error, not a crash.

## 6. Request lifecycle

For each line (or each batch element):

1. Read a line with a size cap; oversized → `-32600` (`id: null`) and close.
2. Parse JSON; malformed → `-32700` (`id: null`).
3. Validate shape: object = single request, array = batch, other =
   `-32600` (`id: null`); check `jsonrpc`, string `method`, and `id` type.
4. Check params shape: omitted/`null` is empty; an array/string/number/boolean
   is `-32602` (before auth). Unknown method fields are rejected during
   dispatch with `-32602`.
5. If auth is enabled, check `params.auth` (constant-time) before dispatch:
   `-32001` for requests; drop notifications and close the connection on bad
   auth.
6. Dispatch: unknown method → `-32601`; params fields/types → `-32602`;
   unexpected server failure → `-32603`.
7. Write the response and update counters. Requests on a connection are answered
   in order; connections are independent. Notifications produce no response and
   are omitted from batch responses; an empty batch is `-32600` (`id: null`);
   a notification-only batch produces no response in the current implementation.

The server sends only responses — no push notifications or subscriptions.

## 7. Health and metrics

- `health` returns `{"status":"ok","ready":true,"version":...,"api_version":1,"active_transport":...}`.
  `ready` is true once the listener is bound and accepting. It is a process
  probe, not a check of downstream dependencies (there are none in v0.2.0).
- `metrics` returns cumulative counters since process start: version, API
  version, active transport, uptime, connection accepted/active/closed counts,
  request/response counts, parse/invalid/oversized/timeout counters,
  notifications, and bytes read/written. The current build also returns `auth`,
  `connections_rejected`, and `pid`; `uptime_secs` is whole seconds. Counters
  are monotonically non-decreasing and reset on restart. See [API](API.md) for
  the full field table and semantics.
- Use `health` for readiness probes and `metrics` for coarse diagnostics. Do not
  use metrics as a per-request audit log; the plugin does not log full request
  bodies at info.

## 8. Limits and enforcement

| Limit | Default | Enforcement |
| --- | --- | --- |
| `--max-frame-bytes` | 1048576 | Frame over the limit → `-32600` (`id: null`) then close; exactly the limit is allowed. |
| `--max-connections` | 256 | New connection while at the limit → closed without a JSON response (backpressure). |
| `--read-timeout-ms` | 30000 | No complete line within the window → close and count a timeout; timer restarts as data arrives. |
| `--write-timeout-ms` | 10000 | Stalled write → close. |
| `--graceful-timeout-ms` | 5000 | Drain budget after SIGTERM/SIGINT. |

Limits are process-wide and set at startup; there is no runtime reconfiguration.
Implementation caps are 64 MiB frames, 65536 connections, and 3,600,000 ms
timeouts; `0`/out-of-range values exit 2. Oversized frames and timeouts close
the connection rather than mutating state; clients should reconnect.
Max-connection rejection is a close, not a JSON error, so clients must treat EOF
as "busy/back off".

## 9. Graceful shutdown and socket lifecycle

- On SIGTERM/SIGINT: set a shutdown flag, stop accepting, drain active
  connections up to `--graceful-timeout-ms`, close any remaining, and exit 0.
  The Unix socket path is unlinked only if it still refers to this process's
  socket (compare `fstat` device/inode); if the path was replaced, it is left
  alone. Both are specified behaviors; confirm the merged build implements SIGTERM
  handling and the fstat guard (an early core snapshot exited on SIGTERM and
  unlinked the path unconditionally).
- Stale Unix sockets: on `EADDRINUSE`, a connect probe distinguishes a live
  listener (exit 1, clear error) from a stale socket (remove and rebind). The
  probe is best-effort and does not coordinate simultaneous startups.
- Ready-file cleanup on exit is not part of the contract; a ready file can be
  stale after a crash. Verify with `health` or a socket probe before trusting it.
- A live listener is never replaced: starting a second server against a busy
  Unix path fails rather than stealing the socket.

## 10. Logging

- Logs go to **stderr**, structured JSON by default (`--log-format text` for
  plain text), with levels `error`/`warn`/`info`/`debug` (`--log-level`).
- Records include a timestamp, level, message, and safe operational fields:
  transport, address/socket path, method, duration, status, and peer
  identifiers (uid/pid for Unix, IP:port for TCP).
- Tokens and full request bodies are never logged at info. Never log the token
  or a credential; avoid debug logging with sensitive parameters in production.
- Log routing is the deployment's responsibility (for example, journald via
  systemd); see [DEPLOYMENT](DEPLOYMENT.md).

## 11. Concurrency model

The accepted model is one handler per connection (thread per connection in the
baseline implementation), bounded by `--max-connections`; each connection has
independent read/write timeouts. Requests on a connection are processed and
answered in order. There is no shared mutable request state beyond counters, and
no long-running handlers in v0.2.0. Raising `--max-connections` increases
thread/connection memory linearly; size it for the host and the core's fan-out.

## 12. Failure modes and exit codes

| Condition | Result |
| --- | --- |
| Unknown/missing arg, `--socket` + `--tcp`, non-loopback TCP without token, invalid socket mode | Exit 2 (usage/config) |
| Bind failure (including a live Unix listener), ready-file write failure, serve error | Exit 1 (runtime) |
| Clean SIGTERM/SIGINT, drain complete or timeout | Stop accepting, drain/close, exit 0 |
| Oversized frame | `-32600` (`id: null`) then close that connection |
| Read/write timeout | Close that connection; count a timeout; no response |
| Auth failure (request) | `-32001`; never echo the token |
| Auth failure (notification) | Drop notification, close connection after logging |
| Unknown method / invalid params / internal error | `-32601` / `-32602` / `-32603` |

## 13. Security boundary (summary)

- Unix socket default mode `0660`, applied after bind (umask-independent);
  group-based access; parent-directory permissions matter; prefer
  `$XDG_RUNTIME_DIR` or a private directory over `/tmp`.
- TCP default is opt-in; loopback is allowed without a token; non-loopback
  requires a token or startup fails closed. Token auth uses env/file, never
  argv, and is constant-time compared; it is not mTLS and not transport
  encryption.
- No mTLS in v0.2.0. For untrusted networks, use mTLS, WireGuard/IPsec, or a
  private network/tunnel; do not expose TCP directly.
- Logging privacy: no tokens, no full bodies at info; peer identifiers are
  recorded; audit/retention is the operator's responsibility.
- AF_XDP future privileges: the datapath may require `CAP_NET_RAW` and program
  loading privileges (`CAP_NET_ADMIN`/`CAP_BPF` or equivalent). Run it as a
  dedicated, minimally privileged principal with systemd capability scoping and
  seccomp where possible; do not run the datapath as root by default. This is a
  design note — the datapath is not implemented.
- Full threat model, rollout/rollback, and checklist: [SECURITY](SECURITY.md).

## 14. AF_XDP datapath (not implemented)

The AF_XDP datapath is explicitly out of scope for v0.2.0. Nothing in this
release moves packets, programs the network card, or uses AF_XDP. The design
document (owned by the AF_XDP design workstream) records the intended contract,
prerequisites, test/benchmark plan, and non-goals; a benchmark harness is
planned under `bench/`.

What a future datapath would add, behind the existing boundary:

- An XDP program attached to a NIC interface, plus an AF_XDP socket and
  UMEM/fill/completion ring management.
- A zero-copy or low-copy packet path (currently `zero_copy: false`) with its
  own memory/model and process-privilege requirements.
- Integration with the IPC/plugin boundary without changing the core's
  JSON-RPC contract; the datapath would be a separate component or a plugin
  extension, with explicit failure/fallback behavior.
- Benchmarks for p99 latency, throughput, and CPU cost against the existing
  `ggml-rpc`/IPC path, on pinned hardware/kernel/drivers.

Non-goals/non-claims for v0.2.0: no AF_XDP, no mTLS, no zero-copy, no remote
plugin over untrusted networks, no configuration files, no `sd_notify`, no
per-client rate limiting, and no multi-platform/arm64 release claims.

## 15. Verification status

- **Verified** at the docs commit: baseline build/test gate (`cargo build
  --release --locked`, `make verify` = fmt + clippy `-D warnings` + tests) and
  live Unix/TCP `hello`/`ping`/`capabilities` smoke traffic on the 0.1.0 tree.
- **Core snapshot smoke test (not the merged tree):** 56/57 checks passed for
  result shapes/extras, strict params, batch/notification behavior, auth, socket
  mode `0660` under umask `022`, stale/live sockets, ready file with `:0`, exit
  codes, max-connection rejection, and log redaction. The failure is SIGTERM
  graceful shutdown (the snapshot terminated on SIGTERM without draining; SIGINT
  was graceful) and it unlinked the Unix path unconditionally rather than using
  the fstat guard. Both are release blockers until fixed/verified.
- **Documented from the Phase 1 spec, core-in-parallel:** the v0.2.0 handshake,
  auth, limits, ready file, socket lifecycle, graceful shutdown, metrics, and
  exit-code behavior. Re-run `make verify` and the conformance suite on the
  merged tree; correct any disagreement.
- **Not implemented:** the AF_XDP datapath, mTLS, zero-copy, remote plugin over
  untrusted networks, configuration files, `sd_notify`, and rate limiting.

If documented behavior disagrees with the merged implementation, the
implementation is the bug: report it with the request/response and transport.
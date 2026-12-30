# Changelog

All notable changes to this repository are documented here. Format follows
Keep a Changelog conventions; this project uses semantic versioning.

## Unreleased — v0.2.0 (Phase 1 hardening)

The AF_XDP datapath is **not** part of v0.2.0. This release hardens the IPC
scaffold: JSON-RPC 2.0 negotiation, optional token auth, limits/timeouts, ready
files, socket lifecycle, metrics, and graceful shutdown.

### Added

- Hardened Unix-domain-socket and TCP IPC with newline-delimited JSON-RPC 2.0
  framing, batching, and notifications.
- `hello`, `ping`, `capabilities`, `health`, and `metrics` methods with defined
  result shapes.
- API-version negotiation: the server implements API version 1; a missing
  `api_version` assumes 1 (legacy), `1` is accepted, and any other value
  (including 2) returns `-32602` (`unsupported api_version`).
- Optional shared-token auth via `--auth-token-file` or `--auth-token-env`,
  checked per request/batch entry/notification with a constant-time compare;
  auth failures return `-32001` and never echo the token. Non-loopback TCP
  without a token exits 2 (fail closed).
- Configurable limits/timeouts: `--max-frame-bytes` (default 1048576),
  `--max-connections` (256), `--read-timeout-ms` (30000),
  `--write-timeout-ms` (10000), and `--graceful-timeout-ms` (5000).
- Atomic `--ready-file` write (`unix <path>` / `tcp <host:port>`, including the
  real port for `--tcp :0`) after the listener is bound and accepting.
- Unix socket mode `--socket-mode` (default `0660`, applied after bind so it is
  umask-independent; `0777` is allowed as the maximum; invalid modes exit 2),
  stale-socket removal only when no live listener exists, and unlink-on-exit
  specified to occur only when the path still belongs to this process (fstat
  device/inode).
- Graceful shutdown on SIGTERM/SIGINT: stop accepting, drain up to
  `--graceful-timeout-ms`, close remaining connections, exit 0.
- Structured logging to stderr (JSON default, `text` option) with safe fields
  (transport, address/path, method, duration, status, peer uid/pid or IP:port)
  and no tokens/full request bodies at info.
- `TCP_NODELAY` on accepted TCP streams.
- Exit codes: `0` success/clean signal, `1` runtime bind/serve/ready-file
  failure, `2` usage/config error (unknown/missing args, both transports,
  non-loopback TCP without token, invalid socket mode).
- `--version` (prints `mohawk-fabric-afxd 0.2.0` from `CARGO_PKG_VERSION`) and
  complete `--help`.
- Documentation: `README.md`, `docs/API.md`, `docs/ARCHITECTURE.md`,
  `docs/SECURITY.md`, `docs/DEPLOYMENT.md`, `SECURITY.md`, and this changelog.

### Changed

- `hello` now reports `version` `0.2.0`, `api_version`/`negotiated_api_version`
  `1`, `protocol`, `active_transport`, an active-transport-only `capabilities`
  list, `zero_copy: false`, and the configured `limits`. The 0.1.0 result shape
  (both transport tokens, no API version/limits) is gone.
- `capabilities` now returns the full capability/limit object
  (`min/max_api_version`, `transport`, timers, `auth`, booleans) instead of the
  0.1.0 shape.
- `--socket` with `--tcp` now exits 2; previously TCP effectively won when both
  were supplied. Both transports are never active in one process.
- Unix socket permissions default to `0660` (previously umask-dependent, commonly
  `0755` with umask `022`).
- Non-loopback TCP without a token now exits 2 instead of starting an
  unauthenticated listener.
- `--version`/`--help` exit 0; previously `--version` was treated as an unknown
  argument (exit 2).
- SIGTERM/SIGINT now drain and clean up (socket unlink when owned, exit 0)
  instead of terminating the process and leaving the socket behind.
- Limits/timeouts are configurable; the frame default remains 1 MiB and the
  connection default is 256.
- Default socket path resolution is documented as
  `$XDG_RUNTIME_DIR/...`, else `$TMPDIR/...` (or `/tmp/...` if unset); containers
  and systemd should set `XDG_RUNTIME_DIR` or pass `--socket`/`--ready-file`
  explicitly.

### Security

- Token auth is read from a file or environment variable, never argv; tokens and
  full request bodies are not logged at info; auth errors are generic.
- Socket mode `0660` default, applied after bind; stale-vs-live socket probe
  before replacement; exit-on-live-listener instead of taking over a socket.
- Non-loopback TCP requires a token or refuses to start; no mTLS claim.
- No tokens in metrics/error messages; logging privacy guidance added.

### Non-goals / not in v0.2.0

- AF_XDP datapath: no XDP program, AF_XDP socket, UMEM/fill ring, zero-copy, or
  kernel-bypass behavior. See the AF_XDP design document (separate workstream).
- mTLS/transport encryption for TCP; token auth is not a substitute.
- Zero-copy transfers (`zero_copy: false`), remote plugin over untrusted
  networks, configuration files, `sd_notify`, per-client rate limiting, and
  arm64/cross-compilation release claims.

### Verification

Release gate: `make verify` (rustfmt check, clippy `-D warnings`, all tests) plus
the Phase 1 conformance suite on the merged tree. The docs workstream verified
the baseline 0.1.0 build/test commands and live Unix/TCP `hello`/`ping` smoke
traffic. A core snapshot smoke suite passed 56/57 checks (result shapes/extras,
strict params, batch/notification behavior, auth, socket mode, stale/live
sockets, ready file, exit codes, max connections, log redaction); the failure is
SIGTERM graceful shutdown (the snapshot terminated on SIGTERM without draining;
SIGINT was graceful) and the snapshot unlinked the Unix path unconditionally
instead of fstat-guarded. Both are specified behaviors and must be fixed/verified
before release. v0.2.0 conformance results must come from the merged tree/CI.

## [0.1.0] — baseline IPC scaffold

- Initial Unix-socket/TCP JSON-RPC 2.0 scaffold with `hello`, `ping`, and
  `capabilities`.
- Dual-advertised capabilities (`unix-socket`, `tcp-loopback`) and umask-dependent
  socket permissions; no auth, configurable limits, ready file, metrics, or
  graceful shutdown.
- Preserved here for migration reference; 0.1.0 is not supported for new
  deployments.
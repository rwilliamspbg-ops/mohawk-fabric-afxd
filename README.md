# Mohawk Fabric AF_XDP Plugin

Optional **AGPL-3.0-or-later** IPC plugin for **Mohawk Fabric**. This is the
separate plugin repository; it is not vendored, linked, or installed by default
in the core. The core runs without this plugin and uses `ggml-rpc` by default.
A plugin crash or version mismatch must not crash the core.

> **Status: hardened IPC scaffold, v0.2.0.** The Unix-socket/TCP boundary,
> JSON-RPC 2.0 framing and negotiation, limits, optional token auth,
> health/metrics, ready file, socket lifecycle, and graceful shutdown are the
> v0.2.0 scope. **The AF_XDP datapath is not implemented** — there is no XDP
> program, AF_XDP socket, UMEM/fill-ring path, or zero-copy transport yet. AF_XDP
> is a future design/roadmap item (see the AF_XDP roadmap section below),
> not a current feature. Do not present the plugin as a kernel
> bypass or packet-moving datapath.

## What is in scope for v0.2.0 — and what is not

| In scope (IPC scaffold) | Not implemented |
| --- | --- |
| Unix domain socket and opt-in TCP transports | AF_XDP datapath (XDP program, AF_XDP socket, UMEM/fill ring) |
| Newline-delimited JSON-RPC 2.0: framing, batches, notifications | Zero-copy transfers (`zero_copy: false`) |
| `hello`, `ping`, `capabilities`, `health`, `metrics` | mTLS / certificate-based peer auth |
| API-version negotiation (v1; missing = 1, v2 rejected) | Remote plugin over untrusted networks |
| Optional shared-token auth via env/file (never argv) | Configuration files (CLI flags only) |
| Frame/connection/read/write/graceful limits and timeouts | systemd notification (`sd_notify`) support |
| Ready file, socket mode `0660`, stale-socket handling, exit codes | Per-client rate limiting or quotas |
| Structured logs (JSON/text) to stderr | Cross-platform support (Linux-focused) |

The plugin remains a separate process/container. It is not statically linked,
not loaded with `dlopen`, and not a Go plugin.

## Transport modes

- **Default: localhost Unix socket.**
  `$XDG_RUNTIME_DIR/mohawk-fabric-afxd.sock`, else
  `$TMPDIR/mohawk-fabric-afxd.sock` (or `/tmp/mohawk-fabric-afxd.sock` when
  unset). Pass `--socket` to choose a path explicitly.
- **Opt-in TCP:** `--tcp 127.0.0.1:9000` for container/loopback use. Loopback
  works without a token; a non-loopback bind (`0.0.0.0`, `::`, a LAN address)
  **requires** a token and exits 2 without one (fail closed). Use a tunnel or
  mTLS for untrusted networks — token auth alone is not transport security.
- `--socket` and `--tcp` are mutually exclusive. Supplying both exits 2; TCP
  does not silently win.
- Unix sockets default to mode `0660` (applied after bind, umask-independent);
  the connecting principal must be in the socket's group or otherwise permitted.
  The `/tmp` fallback is a downgrade: prefer `$XDG_RUNTIME_DIR`, a private
  directory, or an explicit `--socket` path. See [SECURITY](docs/SECURITY.md).
- Remote plugin: post-v1.0 and only with mTLS plus pinned identity. Not in
  v0.2.0.

## Build and test

Requirements: Linux, Rust 1.82+ (the crate's `rust-version`), `cargo`, and
`make`. Build and test from the repository root:

```sh
make verify   # rustfmt check + clippy -D warnings + all tests
make lint     # rustfmt check + clippy -D warnings
```

Equivalent direct commands:

```sh
cargo test --all-targets --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo fmt --all --check
cargo build --release --locked
cargo package --list
```

`make verify` is the release gate; it must stay green on the merged tree. The
docs workstream verified the baseline build/test commands (`cargo build
--release --locked` and `make verify`) on the 0.1.0 tree; the v0.2.0 features
documented here must pass the same gate plus the conformance suite on the merged
tree (see [Verification status](#verification-status-of-this-documentation)).

Run the server:

```sh
cargo run -- --socket /tmp/mohawk-fabric-afxd.sock
cargo run -- --tcp 127.0.0.1:9000
```

For a release build:

```sh
cargo build --release --locked
./target/release/mohawk-fabric-afxd --socket /run/mohawk-fabric-afxd/sock
```

No arm64/cross-compilation or multi-platform release claims are made in v0.2.0;
build on the target platform.

## CLI and exit codes

```
mohawk-fabric-afxd [OPTIONS]
```

| Flag | Default | Notes |
| --- | --- | --- |
| `--socket <PATH>` | `$XDG_RUNTIME_DIR/mohawk-fabric-afxd.sock`, else `$TMPDIR/mohawk-fabric-afxd.sock` (or `/tmp/...` if unset) | Unix socket path. Mutually exclusive with `--tcp`. |
| `--tcp <ADDR>` | — | TCP listen address (`127.0.0.1:9000`, `:0`). Mutually exclusive with `--socket`. |
| `--version` | — | Prints `mohawk-fabric-afxd 0.2.0` (from `CARGO_PKG_VERSION`) and exits 0. |
| `--help` | — | Prints complete help and exits 0. |
| `--max-frame-bytes <N>` | `1048576` (1 MiB) | Max bytes per JSON line excluding newline; over limit → `-32600` and close. |
| `--max-connections <N>` | `256` | Max concurrent connections; excess connections are closed without a response. |
| `--read-timeout-ms <N>` | `30000` | Idle/partial-read timeout; closes and counts a timeout. |
| `--write-timeout-ms <N>` | `10000` | Write timeout; closes on a stalled write. |
| `--graceful-timeout-ms <N>` | `5000` | Drain timeout on SIGTERM/SIGINT. |
| `--auth-token-file <PATH>` | — | Require `params.auth` on every request; read token from file. |
| `--auth-token-env <VAR>` | — | Same, reading the token from an environment variable. |
| `--log-level <level>` | `info` | `error`, `warn`, `info`, or `debug`. |
| `--log-format <format>` | `json` | `json` or `text`; logs go to stderr. |
| `--ready-file <PATH>` | — | After bind, atomically write `unix <path>` or `tcp <host:port>` (real port for `:0`). |
| `--socket-mode <OCTAL>` | `0660` | Unix socket mode, parsed as octal; `0777` is the max (no special warning in the current build); values above `0777` exit 2. |

Rules:

- Unknown or missing arguments exit 2 with a stderr message; runtime bind/serve
  failures exit 1. Clean SIGTERM/SIGINT drains up to
  `--graceful-timeout-ms`, unlinks the Unix socket only if still owned by this
  process, and exits 0.
- `--socket` + `--tcp` → exit 2 (explicit, not silent).
- Non-loopback TCP without an auth token → exit 2 (fail closed). Loopback
  without a token is allowed; if a token is configured it is required.
- `--ready-file` is written only after the listener is bound and accepting, and
  for `--tcp ...:0` it contains the actual bound port.
- Unix socket mode is set explicitly after bind, so it does not depend on the
  umask.

Examples:

```sh
mohawk-fabric-afxd --socket /run/mohawk-fabric-afxd/sock \
  --auth-token-file /etc/mohawk-fabric-afxd/token \
  --ready-file /run/mohawk-fabric-afxd/ready

mohawk-fabric-afxd --tcp 127.0.0.1:9000 --auth-token-env AFXD_TOKEN

mohawk-fabric-afxd --socket /tmp/a.sock --tcp 127.0.0.1:9000   # exit 2
```

Exit codes: `0` success/clean signal, `1` runtime bind/serve failure, `2`
usage/config error (unknown or missing arguments, both transports, non-loopback
TCP without a token, invalid socket mode).

## Protocol quick start

The wire is newline-delimited JSON-RPC 2.0: one JSON value per LF-terminated
line, UTF-8, empty lines ignored. Batches are JSON arrays; notifications omit
`id` (or use `null`) and get no response. The full contract — validation order,
error codes, all result shapes, limits, and examples — is in
[API](docs/API.md).

Request:

```json
{"jsonrpc":"2.0","id":1,"method":"hello","params":{"api_version":1}}
```

Response (Unix; TCP loopback uses `"tcp"`/`"tcp-loopback"`):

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

Methods: `hello`, `ping`, `capabilities`, `health`, `metrics`.

- **Version negotiation:** the server implements API version 1 only. Missing
  `api_version` assumes 1 (legacy); `1` is accepted; any other value (including
  2, or non-integers/strings) returns `-32602` (the message may vary for
  non-integers). There is no downgrade.
  `capabilities` reports `min_api_version`/`max_api_version` as 1.
- **Capabilities:** `hello` and `capabilities` advertise only the active
  transport token (`unix-socket`, `tcp-loopback` for loopback TCP, or
  `tcp-remote` for authenticated non-loopback TCP in the current implementation),
  never both. When auth is enabled a `token-auth` token is also included as an
  informational extra. `zero_copy` is `false`.
- **Auth:** when configured, every request (including batch entries and
  notifications) must carry `params.auth` equal to the token, compared
  constant-time. Missing/wrong → `-32001`; notifications are dropped and the
  connection is closed. The token is never logged or echoed. Configure it with
  `--auth-token-file` or `--auth-token-env` — never on the command line. When
  auth is disabled, omit `params.auth`; the current implementation rejects it as
  an unexpected parameter (`-32602`).
- **Limits:** default 1 MiB frame, 256 concurrent connections, 30 s read/idle,
  10 s write, 5 s graceful drain; implementation caps are 64 MiB / 65536 /
  3,600,000 ms, and `0`/out-of-range values exit 2. See
  [API](docs/API.md) for enforcement and error behavior.
- **Batches/notifications:** responses are an array in request order with
  notifications omitted; an empty batch is `-32600`; a notification-only batch
  gets no response in the current implementation.

Quick Unix example:

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}' \
  | nc -U /run/mohawk-fabric-afxd/sock
```

Quick TCP example:

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}' \
  | nc 127.0.0.1 9000
```

## Deployment

See [DEPLOYMENT](docs/DEPLOYMENT.md) for systemd units, ready files, socket
groups/permissions, log routing, restart/upgrade/rollback, stale sockets, and
container notes. Start with a Unix socket or loopback TCP, enable auth when the
transport is not protected by filesystem permissions or a private network, and
verify with `hello`/`ping`/`health` before exposing anything else.

Security detail: [SECURITY](docs/SECURITY.md) (threat model, socket
permissions, token handling, non-loopback fail-closed behavior, logging
privacy, AF_XDP future privileges, rollout/rollback) and the root
[SECURITY.md](SECURITY.md) (supported versions and vulnerability reporting).

## Migration notes from 0.1.0

| Area | 0.1.0 | 0.2.0 | Action |
| --- | --- | --- | --- |
| `hello` result | `version: "0.1.0"`, capabilities `["unix-socket","tcp-loopback"]`, no API version or limits | `version: "0.2.0"`, capabilities contain **only** the active transport token, plus `api_version`, `negotiated_api_version`, `protocol`, `zero_copy`, `limits` | Update clients to read `active_transport`/`negotiated_api_version`; tolerate extra fields; do not require both transport tokens. |
| `capabilities` method | Different/older shape (`transport: "afxd"`, `unix_socket_default`) | Full capability/limit object (`min/max_api_version`, `auth`, timers, booleans) | Re-implement against [API](docs/API.md); do not reuse 0.1.0 field assumptions. |
| `--socket` + `--tcp` | One transport won (TCP was used when both were supplied) | Exit 2; both transports are never active | Remove one flag; pick Unix or TCP explicitly. |
| Socket permissions | Relied on umask (commonly `0755` with umask `022`) | Default `0660`, set after bind, umask-independent | Ensure the core user/group can access the socket; do not expect `0755`. |
| Default socket path | `$XDG_RUNTIME_DIR/...`, else temp dir (`TMPDIR`/`/tmp`) | Same documented resolution: `$XDG_RUNTIME_DIR`, else `$TMPDIR`, else `/tmp` | Set `XDG_RUNTIME_DIR` or pass `--socket`/`--ready-file` explicitly in containers/systemd. |
| Auth | None | Optional token via env/file; non-loopback TCP without a token exits 2 | Configure a token for any non-loopback TCP; keep it out of argv. |
| Lifecycle | No signal handling/socket cleanup; SIGTERM killed the process | Graceful drain, socket unlink only if still owned, exit 0 | Set systemd `TimeoutStopSec` above `--graceful-timeout-ms` and expect a clean exit. |
| Limits/timeouts | Fixed 1 MiB frame; no connection/read/write flags | Configurable defaults: 1 MiB, 256 connections, 30 s read, 10 s write, 5 s drain | Check limits against peak concurrency/frame sizes; raise deliberately. |
| `--version`/`--help` | `--version` was an unknown argument (exit 2) | `--version`/`--help` exit 0 with complete help | Update scripts/probes that relied on the old behavior. |
| `health`/`metrics` | Not available | Available for readiness/diagnostics | Use `health` for readiness and `metrics` for monitoring; do not treat `metrics` as a request log. |

## AF_XDP roadmap (not implemented)

v0.2.0 does **not** implement the AF_XDP datapath. There is no XDP program, no
AF_XDP socket, no UMEM/fill/completion ring setup, no zero-copy path, and no
claim of kernel bypass or raw packet movement. The plugin remains the IPC
boundary; the core continues to use `ggml-rpc` by default and falls back cleanly
if the plugin is absent, crashes, or negotiates an incompatible version.

The design is documented separately in
[AF_XDP_DESIGN.md](docs/AF_XDP_DESIGN.md) (owned by the AF_XDP design
workstream). It records the intended datapath contract, prerequisites, test and
benchmark plan, and non-goals. A benchmark harness is planned under `bench/`.
Nothing in v0.2.0 should be described as AF_XDP functionality until that work
lands and is verified.

Prerequisites the design assumes (not present in v0.2.0): a Linux kernel and
NIC/driver with XDP/AF_XDP support, the necessary privileges
(`CAP_NET_RAW` and, for program loading, `CAP_NET_ADMIN`/`CAP_BPF` or equivalent),
a BPF/libbpf toolchain, and a dedicated test bed. The future datapath would sit
behind the existing IPC/transport boundary so the core contract does not change;
zero-copy and privilege separation are open design questions, not v0.2.0
features.

A default-off `afxd-datapath` Cargo feature now exposes pure-Rust framing, session,
chunk-reassembly, and metrics building blocks with deterministic unit/property
tests. It contains no AF_XDP socket, XDP program, UMEM/rings, privileged syscall,
or hardware path, and it is not a datapath or a performance result. See
[PHASE2_SCAFFOLD.md](docs/PHASE2_SCAFFOLD.md) and the
[privileged integration plan](docs/PHASE2_PRIVILEGED_INTEGRATION_PLAN.md); the
lab checklist is in [LAB_PRIVILEGED_CHECKLIST.md](docs/LAB_PRIVILEGED_CHECKLIST.md).

Non-goals for v0.2.0: AF_XDP, mTLS, zero-copy, remote plugin over untrusted
networks, configuration files, `sd_notify`, and per-client rate limiting.

## License and AGPL boundary

This repository is **AGPL-3.0-or-later**; see [LICENSE](LICENSE). The Mohawk
Fabric core is Apache-2.0 and is distributed separately. This plugin is not
vendored, linked, or installed by default in the core, and it must not be linked
into the core: keep it as a separate process/container so the AGPL boundary and
the Apache-2.0 core remain separate. If you combine or distribute the plugin
with the core in a way that creates a single work product, obtain legal review
first; the AGPL obligations (and any network-use implications) are not waived by
process separation alone. The plugin is optional: the core operates without it.

## Verification status of this documentation

- **Verified** in this worktree at the docs commit: the baseline 0.1.0 build and
  test gate (`cargo build --release --locked`, `make verify` = fmt + clippy
  `-D warnings` + tests) and live Unix/TCP `hello`/`ping`/`capabilities`
  smoke traffic. These checks do not cover the v0.2.0 additions below.
- **Core snapshot smoke test (not the merged tree):** 56/57 checks passed for
  result shapes and informational extras, strict params, batch/notification
  behavior, auth, socket mode `0660` under umask `022`, stale/live socket
  handling, ready file with `:0`, exit codes, max-connection rejection, and log
  redaction. The failure is SIGTERM graceful shutdown: the snapshot terminated
  on SIGTERM without draining (SIGINT was graceful) and removed the Unix path
  unconditionally instead of fstat-guarded unlink. Both are specified behaviors
  and release blockers until fixed/verified on the merged tree.
- **Documented from the Phase 1 spec, core-in-parallel:** API-version rejection,
  auth and `-32001`, limits/timeouts and oversized-frame behavior, ready file,
  socket mode/stale-socket handling, graceful shutdown/exit codes, metrics
  counter names, and the full v0.2.0 result shapes. The core workstream is
  implementing these in parallel; re-run `make verify` and the conformance suite
  on the merged tree and correct any disagreement.
- **Not implemented (unverified by design):** AF_XDP datapath, mTLS, zero-copy,
  remote plugin over untrusted networks, configuration files, `sd_notify`, rate
  limiting.

If a documented behavior disagrees with the merged implementation, treat the
implementation as the bug and report it with the request/response and transport.

## Links

- [API](docs/API.md) — full JSON-RPC 2.0 contract and examples.
- [Architecture](docs/ARCHITECTURE.md) — process boundary, transports, lifecycle, limits, logging.
- [Security](docs/SECURITY.md) — threat model and operational security.
- [Deployment](docs/DEPLOYMENT.md) — systemd, permissions, logs, upgrades, containers.
- [Security policy](SECURITY.md) — supported versions and vulnerability reporting.
- [Contributing](CONTRIBUTING.md) — development setup and expectations.
# Mohawk Fabric AF_XDP Plugin

Optional **AGPL-3.0-or-later** IPC plugin for **Mohawk Fabric**. It is a
separate-process Unix-socket/TCP **JSON-RPC 2.0** boundary for the core; the core
runs without it and uses `ggml-rpc` by default. The AF_XDP datapath is **not**
implemented in v0.2.0.

[![CI](https://github.com/rwilliamspbg-ops/mohawk-fabric-afxd/actions/workflows/ci.yml/badge.svg)](https://github.com/rwilliamspbg-ops/mohawk-fabric-afxd/actions/workflows/ci.yml)
[![License: AGPL-3.0-or-later](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue)](LICENSE)

> **Status: v0.2.0 — hardened IPC scaffold.** This release covers the
> transport/IPC boundary: Unix/TCP, newline-delimited JSON-RPC 2.0 framing and
> negotiation, limits, optional token auth, health/metrics, ready file, socket
> lifecycle, and graceful shutdown. The **AF_XDP datapath is not implemented** —
> no XDP program, AF_XDP socket, UMEM/fill-ring path, or zero-copy transport yet.
> AF_XDP is a future design/roadmap item. The default-off `afxd-datapath` Cargo
> feature exposes pure-Rust framing/session/chunk/metrics building blocks only;
> it contains no privileged syscalls, XDP program, UMEM/rings, or hardware path,
> and it is not a datapath or a performance result. Do not present the plugin as
> a kernel bypass or packet-moving datapath.

## Contents

- [What this is](#what-this-is)
- [Features (v0.2.0)](#features-v020)
- [What is not in v0.2.0](#what-is-not-in-v020)
- [Architecture](#architecture)
- [Build and test](#build-and-test)
- [Quick start](#quick-start)
- [CLI and exit codes](#cli-and-exit-codes)
- [Protocol at a glance](#protocol-at-a-glance)
- [Deployment](#deployment)
- [Security and limitations](#security-and-limitations)
- [Migrating from 0.1.0](#migrating-from-010)
- [Performance](#performance)
- [Development](#development)
- [AF_XDP roadmap](#af-xdp-roadmap)
- [License](#license)
- [Links](#links)

## What this is

- **Optional, separate process.** The plugin is its own executable (and may run
  in its own container). It is not statically linked, not loaded with `dlopen`,
  and not a Go plugin. The core runs without it, uses `ggml-rpc` by default, and
  a plugin crash, missing socket, or version mismatch must not crash the core.
- **IPC boundary.** Newline-delimited JSON-RPC 2.0 over one transport (Unix
  domain socket by default; opt-in TCP), with `hello`, `ping`, `capabilities`,
  `health`, and `metrics`, API-version 1 negotiation, optional shared-token
  auth, limits/timeouts, ready file, socket lifecycle, graceful shutdown, logs,
  and metrics.
- **License/AGPL boundary.** The plugin is AGPL-3.0-or-later; the Mohawk Fabric
  core is Apache-2.0 and distributed separately. Keep the plugin as a separate
  process/container and do not link it into the core. If combining or
  distributing creates a single work product, obtain legal review first; the
  AGPL obligations (and any network-use implications) are not waived by process
  separation alone. The plugin is optional: the core operates without it.
- **Not a datapath.** The AF_XDP work is design/roadmap. The default-off
  `afxd-datapath` feature is a pure-Rust scaffold (framing, sessions, chunk
  reassembly, metrics) with deterministic tests — not a datapath, a privileged
  syscall path, or a performance result.

## Features (v0.2.0)

| Area | What you get |
| --- | --- |
| Transports | Unix domain socket (default, mode `0660`) or opt-in TCP. Loopback TCP works without a token; a non-loopback bind (`0.0.0.0`, `::`, a LAN address) **requires** a token and exits 2 without one (fail closed). `--socket` and `--tcp` are mutually exclusive; supplying both exits 2. |
| Protocol | Newline-delimited JSON-RPC 2.0 (UTF-8/LF), batches, notifications, ordered responses. Methods: `hello`, `ping`, `capabilities`, `health`, `metrics`. API version 1 only (missing = 1, `1` ok, anything else → `-32602`). Error codes: `-32700`, `-32600`, `-32601`, `-32602`, `-32603`, `-32001`. |
| Auth | Optional shared token via `--auth-token-file` or `--auth-token-env` (never argv), constant-time compare, checked per request/batch entry/notification. Missing/wrong → `-32001`; the token is never logged or echoed. Non-loopback TCP without a token exits 2. |
| Limits/timeouts | Defaults: 1 MiB frame, 256 connections, 30 s read, 10 s write, 5 s graceful drain. Configurable; caps 64 MiB / 65536 / 3,600,000 ms; `0`/out-of-range exits 2. |
| Lifecycle | Atomic `--ready-file` (actual port for `:0`), stale-socket probe (live listener vs stale socket), Unix socket mode `0660` applied after bind (umask-independent), graceful SIGTERM/SIGINT drain, exit codes `0`/`1`/`2`. |
| Observability | Structured JSON (default) or text logs to stderr with safe fields; no tokens or full bodies at info. `health` readiness/liveness; `metrics` cumulative counters (connections, requests/responses, parse/invalid/oversized/timeout, bytes, uptime, plus informational `auth`/`connections_rejected`/`pid`). |
| Packaging/CI | Makefile gates (`verify`, `lint`, `test`, `release`, `package`, `package-artifact`), Dockerfile, deploy runbook/installer, CI (stable + 1.82.0), dependabot. The crate is not published to crates.io (`publish = false`); build from source. |
| Default-off scaffold | `afxd-datapath` feature: pure-Rust framing/session/chunk-reassembly/metrics with unit/property tests. No privileged syscalls, XDP program, UMEM/rings, or hardware path; not a datapath or performance result. |

## What is not in v0.2.0

Explicit non-goals/non-claims: the AF_XDP datapath, zero-copy, kernel bypass,
mTLS, remote plugin over untrusted networks, configuration files, `sd_notify`,
per-client rate limiting, and arm64/multi-platform release claims. See
[AF_XDP_DESIGN.md](docs/AF_XDP_DESIGN.md),
[PHASE2_PRIVILEGED_INTEGRATION_PLAN.md](docs/PHASE2_PRIVILEGED_INTEGRATION_PLAN.md),
[RELEASE_READINESS.md](docs/RELEASE_READINESS.md), and
[SECURITY.md](docs/SECURITY.md) for the full non-goal/prerequisite list.

## Architecture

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

The plugin is a separate process/container. One transport per process
(`--socket` or `--tcp`, never both). It is an optional dependency: absence,
crash, or version mismatch falls back to `ggml-rpc` or returns a clear error.
Unix sockets rely on filesystem permissions/peer credentials; TCP relies on the
bind address and optional token auth (plaintext; non-loopback requires a token
and fails closed). mTLS is not implemented; untrusted networks need mTLS or a
tunnel outside the plugin.

Components: CLI/arg parsing, listener (bind/stale-socket/ready file), connection
handler (per-connection timeouts/framing/limits), JSON-RPC dispatch, auth,
health/metrics, structured logging, signals/shutdown, and socket lifecycle.
See [ARCHITECTURE](docs/ARCHITECTURE.md) for the full model.

Repository layout:

```
.
├── src/            # library + binary (src/afxd/ IPC scaffold)
├── tests/          # conformance, IPC, and datapath-scaffold tests
├── docs/           # API, ARCHITECTURE, SECURITY, DEPLOYMENT, AF_XDP design/plan,
│                   # lab checklist, Phase 2 scaffold, release readiness
├── deploy/         # runbook/installer
├── bench/          # loopback transport benchmark harness (not an AF_XDP result)
├── .github/        # CI
├── Makefile        # verify/lint/test/release/package
├── Dockerfile
└── Cargo.toml
```

The crate is not published to crates.io (`publish = false`); build from source.

## Build and test

Requirements: Linux, Rust 1.82+ (the crate's `rust-version`), `cargo`, and
`make`. Build/test from the repository root:

```sh
make verify     # rustfmt check + clippy -D warnings + all tests (release gate)
make lint       # rustfmt check + clippy -D warnings
make test       # cargo test --all-targets --all-features
make release    # cargo build --release --locked (fails if Cargo.lock is stale)
make package    # cargo package --list
make package-artifact  # cargo package --locked + list the .crate
```

Equivalent direct commands:

```sh
cargo fmt --all --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-targets --all-features
cargo build --release --locked
cargo package --list
cargo package --locked
```

On the merged tree, `make verify` is green: **49/49 conformance + 2/2 IPC**
integration tests (the full all-features suite also passes). The evidence ledger,
real-route checks, and remaining pre-release gates (SBOM/signing/tag, systemd
install, AF_XDP datapath non-goal) are in
[RELEASE_READINESS.md](docs/RELEASE_READINESS.md). This README is a project
overview; it is not the API contract ([API](docs/API.md)) or the readiness
report.

Packaging: `cargo package` builds the .crate (the crate is `publish = false`);
`cargo package --list` shows the contents. Docker:
`docker build -t afxd:test .` (see [DEPLOYMENT](docs/DEPLOYMENT.md) and
[deploy/RUNBOOK.md](deploy/RUNBOOK.md)). No arm64/cross-compilation or
multi-platform release claims are made in v0.2.0; build on the target platform.

## Quick start

Build and run:

```sh
cargo build --release --locked
./target/release/mohawk-fabric-afxd --socket /tmp/mohawk-fabric-afxd.sock
# or, for container/loopback use:
./target/release/mohawk-fabric-afxd --tcp 127.0.0.1:9000
```

Ping (Unix/TCP):

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}' \
  | nc -U /tmp/mohawk-fabric-afxd.sock
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}' \
  | nc 127.0.0.1 9000
```

Hello (result shape abbreviated; full contract/examples in [API](docs/API.md)):

```json
{"jsonrpc":"2.0","id":1,"method":"hello","params":{"api_version":1}}
```

With token auth (the token is read from a file/env, never argv):

```sh
mohawk-fabric-afxd --socket /run/mohawk-fabric-afxd/sock \
  --auth-token-file /etc/mohawk-fabric-afxd/token \
  --ready-file /run/mohawk-fabric-afxd/ready
```

Transports: the default Unix socket is
`$XDG_RUNTIME_DIR/mohawk-fabric-afxd.sock`, else `$TMPDIR/...` (or `/tmp/...`
when unset); pass `--socket` to choose explicitly. Opt-in TCP is
`--tcp 127.0.0.1:9000` (loopback; add a token for non-loopback). `--socket` and
`--tcp` are mutually exclusive (exit 2). Unix sockets default to mode `0660`
(after bind, umask-independent); prefer `$XDG_RUNTIME_DIR` or a private
directory over `/tmp`. The `/tmp` fallback is a downgrade. A remote plugin is
post-v1.0 and only with mTLS plus pinned identity; not in v0.2.0.

For a Python client, the full examples (including the Unix auth client and TCP
loopback examples) are in [API](docs/API.md); deployment details are in
[DEPLOYMENT](docs/DEPLOYMENT.md) and [deploy/RUNBOOK.md](deploy/RUNBOOK.md).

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
| `--socket-mode <OCTAL>` | `0660` | Unix socket mode, parsed as octal; `0777` is the max; values above `0777` exit 2. |

Rules:

- Unknown/missing arguments exit 2 with a stderr message; runtime bind/serve
  failures exit 1. Clean SIGTERM/SIGINT drains up to `--graceful-timeout-ms`,
  unlinks the Unix socket only if still owned by this process, and exits 0.
- `--socket` + `--tcp` → exit 2 (explicit, not silent).
- Non-loopback TCP without an auth token → exit 2 (fail closed). Loopback
  without a token is allowed; if a token is configured it is required.
- `--ready-file` is written only after the listener is bound and accepting; for
  `--tcp ...:0` it contains the actual bound port.
- Unix socket mode is set explicitly after bind, so it does not depend on the
  umask.

Exit codes: `0` success/clean signal, `1` runtime bind/serve failure, `2`
usage/config error (unknown/missing arguments, both transports, non-loopback
TCP without a token, invalid socket mode).

Examples:

```sh
mohawk-fabric-afxd --socket /run/mohawk-fabric-afxd/sock \
  --auth-token-file /etc/mohawk-fabric-afxd/token \
  --ready-file /run/mohawk-fabric-afxd/ready

mohawk-fabric-afxd --tcp 127.0.0.1:9000 --auth-token-env AFXD_TOKEN

mohawk-fabric-afxd --socket /tmp/a.sock --tcp 127.0.0.1:9000   # exit 2
```

## Protocol at a glance

The wire is newline-delimited JSON-RPC 2.0: one JSON value per LF-terminated
line, UTF-8, empty lines ignored. Batches are JSON arrays; notifications omit
`id` (or use `null`) and get no response. The full contract — validation order,
error codes, all result shapes, limits, examples, and the client checklist — is
in [API](docs/API.md).

- **Methods:** `hello` (negotiation/capabilities/limits), `ping` (`{"pong":true}`),
  `capabilities` (full capability/limit object), `health` (`status`/`ready`/
  version/API/transport), `metrics` (cumulative counters). The server sends only
  responses — no push notifications/subscriptions.
- **Version negotiation:** the server implements API 1 only. Missing
  `api_version` assumes 1 (legacy); `1` is accepted; any other value (including
  2, non-integers, strings, booleans, null) returns `-32602`. There is no
  downgrade. `capabilities` reports `min_api_version`/`max_api_version` as 1.
- **Capabilities:** `hello`/`capabilities` advertise the active transport token
  (`unix-socket`, `tcp-loopback`, or `tcp-remote` for authenticated non-loopback
  TCP), plus `token-auth` when auth is enabled; never both transports.
  `zero_copy` is `false`.
- **Auth:** when enabled, every request (including batch entries/notifications)
  must carry `params.auth` equal to the token (constant-time). Missing/wrong →
  `-32001`; notifications with bad auth are dropped and the connection closed.
  The token is never logged/echoed. Configure via file/env, never argv. When
  auth is disabled, omit `params.auth`; the current implementation rejects it as
  an unexpected parameter (`-32602`).
- **Limits:** defaults 1 MiB frame, 256 connections, 30 s read/idle, 10 s write,
  5 s graceful drain; implementation caps 64 MiB / 65536 / 3,600,000 ms; `0`/
  out-of-range exits 2. Oversized frames → `-32600` (`id: null`) then close;
  timeouts close the connection; max-connection rejection is a close (EOF), not a
  JSON error. See [API](docs/API.md) for enforcement.
- **Batches/notifications:** responses are an array in request order with
  notifications omitted; an empty batch is `-32600`; a notification-only batch
  gets no response in the current implementation.
- **Errors:** `-32700` parse, `-32600` invalid request, `-32601` method not
  found, `-32602` invalid params, `-32603` internal, `-32001` auth. Clients
  branch on `code`, not message text.

Quick examples:

```sh
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}' \
  | nc -U /tmp/mohawk-fabric-afxd.sock
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"hello","params":{"api_version":1}}' \
  | nc -U /tmp/mohawk-fabric-afxd.sock
```

## Deployment

Start with a Unix socket or loopback TCP; enable auth when the transport is not
protected by filesystem permissions or a private network; verify with
`hello`/`ping`/`health` before exposing anything else. See
[DEPLOYMENT](docs/DEPLOYMENT.md) for systemd units, ready files, socket
groups/permissions, log routing, restart/upgrade/rollback, stale sockets, and
container notes; [deploy/RUNBOOK.md](deploy/RUNBOOK.md) has the runbook/installer.
Security detail: [SECURITY](docs/SECURITY.md) (threat model, socket permissions,
token handling, non-loopback fail-closed behavior, logging privacy, AF_XDP future
privileges, rollout/rollback) and the root [SECURITY.md](SECURITY.md) (supported
versions and vulnerability reporting).

## Security and limitations

- Unix socket default mode `0660`, applied after bind (umask-independent);
  group-based access; parent-directory permissions matter. Prefer
  `$XDG_RUNTIME_DIR` or a private directory over `/tmp`; the `/tmp` fallback is
  a downgrade. Peer credentials (`SO_PEERCRED`) are available for logging, but
  v0.2.0 does not implement uid/gid allowlisting — socket mode/parent directory
  are the access control.
- TCP is plaintext. Loopback is allowed without a token; non-loopback requires a
  token or startup exits 2 (fail closed). Token auth uses env/file, never argv,
  and is constant-time compared; it is not mTLS and not transport encryption.
  No mTLS in v0.2.0; for untrusted networks use mTLS, WireGuard/IPsec, or a
  private network/tunnel — do not expose TCP directly.
- Logging privacy: no tokens, no full bodies at info; peer identifiers are
  recorded; audit/retention is the operator's responsibility.
- The AF_XDP future datapath may require `CAP_NET_RAW` and program-loading
  privileges (`CAP_NET_ADMIN`/`CAP_BPF` or equivalent); run it as a dedicated,
  minimally privileged principal with systemd capability scoping/seccomp where
  possible, not as root by default. This is a design note — the datapath is not
  implemented.
- AGPL boundary: keep the plugin as a separate process/container; do not link it
  into the Apache-2.0 core. If combining creates a single work product, obtain
  legal review first. The plugin is optional.
- Explicit non-goals/non-claims: AF_XDP datapath, zero-copy, kernel bypass,
  mTLS, remote plugin over untrusted networks, configuration files, `sd_notify`,
  per-client rate limiting, arm64/multi-platform release claims. See
  [SECURITY](docs/SECURITY.md), [SECURITY.md](SECURITY.md), and
  [RELEASE_READINESS](docs/RELEASE_READINESS.md).

## Migrating from 0.1.0

| Area | 0.1.0 | 0.2.0 | Action |
| --- | --- | --- | --- |
| `hello` result | `version: "0.1.0"`, capabilities `["unix-socket","tcp-loopback"]`, no API version/limits | `version: "0.2.0"`, active-transport-only capabilities, plus `api_version`, `negotiated_api_version`, `protocol`, `zero_copy`, `limits` | Read `active_transport`/`negotiated_api_version`; tolerate extra fields; do not require both transport tokens. |
| `capabilities` method | Different/older shape (`transport: "afxd"`, `unix_socket_default`) | Full capability/limit object (`min/max_api_version`, `auth`, timers, booleans) | Re-implement against [API](docs/API.md); do not reuse 0.1.0 field assumptions. |
| `--socket` + `--tcp` | One transport won (TCP was used when both were supplied) | Exit 2; both transports are never active | Remove one flag; pick Unix or TCP explicitly. |
| Socket permissions | Relied on umask (commonly `0755` with umask `022`) | Default `0660`, set after bind, umask-independent | Ensure the core user/group can access the socket; do not expect `0755`. |
| Default socket path | `$XDG_RUNTIME_DIR/...`, else temp dir (`TMPDIR`/`/tmp`) | Same documented resolution | Set `XDG_RUNTIME_DIR` or pass `--socket`/`--ready-file` explicitly in containers/systemd. |
| Auth | None | Optional token via env/file; non-loopback TCP without a token exits 2 | Configure a token for any non-loopback TCP; keep it out of argv. |
| Lifecycle | No signal handling/socket cleanup; SIGTERM killed the process | Graceful drain, socket unlink only if still owned, exit 0 | Set systemd `TimeoutStopSec` above `--graceful-timeout-ms` and expect a clean exit. |
| Limits/timeouts | Fixed 1 MiB frame; no connection/read/write flags | Configurable defaults: 1 MiB, 256 connections, 30 s read, 10 s write, 5 s drain | Check limits against peak concurrency/frame sizes; raise deliberately. |
| `--version`/`--help` | `--version` was an unknown argument (exit 2) | Exit 0 with complete help | Update scripts/probes that relied on the old behavior. |
| `health`/`metrics` | Not available | Available for readiness/diagnostics | Use `health` for readiness and `metrics` for monitoring; do not treat `metrics` as a request log. |

See [API](docs/API.md) and [RELEASE_READINESS](docs/RELEASE_READINESS.md) for
the full contract and evidence.

## Performance

The repository includes a loopback IPC benchmark harness (`bench/bench_transport.py`;
see [bench/README.md](bench/README.md)). The recorded release-readiness run used:

```sh
python3 bench/bench_transport.py \
  --binary target/release/mohawk-fabric-afxd \
  --transport both --requests 1000 --warmup 500 --pipeline 32 \
  --json --out /tmp/final-bench.json
```

| Loopback, single client (IPC scaffold) | Result |
| --- | --- |
| Unix pipelined | ~90,232 ops/s |
| TCP pipelined | ~47,313 ops/s |
| TCP sequential | ~20,237 ops/s |
| TCP sequential latency | p50 38 µs / p95 73 µs (first-sample max 49 ms) |

These are loopback IPC scaffold measurements with single-client/Python overhead;
they are **not** AF_XDP, WAN, or production results, and the first-sample maximum
is an outlier. See [RELEASE_READINESS](docs/RELEASE_READINESS.md) for the full
evidence ledger and caveats.

## Development

- Work on a branch (for example `docs/<topic>`) and open a pull/merge request
  when ready. `make verify` is the gate: keep it green on the merged tree; do
  not disable lints or skip tests to make a change pass.
- Docs standards: label claims **verified**, **documented (spec)**, or
  **not implemented/unverified**; do not present planned behavior as working.
  Never claim AF_XDP works, mTLS is implemented, arm64 is built, or zero-copy is
  available unless the implementation/verification supports it. Keep internal
  links valid; update `CHANGELOG.md` for behavior changes and
  `SECURITY.md`/`docs/SECURITY.md` for security-relevant changes.
- API contract changes: update `docs/API.md`, the relevant README sections, and
  the changelog; preserve the version-negotiation rules (missing = 1, `1` ok,
  anything else → `-32602`). Deployment changes: update
  [DEPLOYMENT](docs/DEPLOYMENT.md) and any affected README migration notes.
- Ownership boundaries: docs (`README.md`, `docs/**`, `CHANGELOG.md`,
  `SECURITY.md`, `CONTRIBUTING.md`), core (`Cargo.toml`, `src/**`), packaging
  (`Makefile`, `.github/**`, `deploy/**`, `Dockerfile`, `.dockerignore`), tests
  (`tests/**`), AF_XDP design (`docs/AF_XDP_DESIGN.md`, `bench/**`). If a change
  needs a file outside your area, stop and report it. A docs-only change should
  not edit core/tests/Makefile/.github/Dockerfile/deploy.
- Tests: framing/batches/notifications, `id`/`params` validation, API-version
  rejection, auth (on/off/missing/wrong), frame boundaries, max connections,
  timeouts, socket mode, both-flags exit 2, `--version`/`--help`, SIGTERM
  cleanup, stale/live sockets, ready files with `:0`, non-loopback-without-token
  exit 2, and pipelining. Use temp-directory/child-process drop guards so
  failures leave no artifacts; avoid flaky timing assertions. The benchmark
  harness is loopback IPC, not an AF_XDP result.
- Commits: clear imperative messages that state the change and why; set the local
  git author to the project identity
  (`Ryan Williams <221235059+rwilliamspbg-ops@users.noreply.github.com>`).
  Do not push from a docs workstream without review/coordination; commits are
  local until a maintainer integrates them.
- Release gates: `make verify`; the evidence/pre-release gates are in
  [RELEASE_READINESS](docs/RELEASE_READINESS.md) (SBOM/signing/tag, systemd
  install, and the AF_XDP datapath non-goal are not included in this scaffold).
- See [CONTRIBUTING](CONTRIBUTING.md) for setup, ownership boundaries, tests,
  documentation standards, commit messages, and issue/security reporting.

## AF_XDP roadmap

v0.2.0 does **not** implement the AF_XDP datapath. There is no XDP program, no
AF_XDP socket, no UMEM/fill/completion ring setup, no zero-copy path, and no
claim of kernel bypass or raw packet movement. The plugin remains the IPC
boundary; the core continues to use `ggml-rpc` by default and falls back cleanly
if the plugin is absent, crashes, or negotiates an incompatible version.

Design/planning docs: [AF_XDP_DESIGN.md](docs/AF_XDP_DESIGN.md),
[PHASE2_PRIVILEGED_INTEGRATION_PLAN.md](docs/PHASE2_PRIVILEGED_INTEGRATION_PLAN.md),
[LAB_PRIVILEGED_CHECKLIST.md](docs/LAB_PRIVILEGED_CHECKLIST.md),
[PHASE2_SCAFFOLD.md](docs/PHASE2_SCAFFOLD.md), and the loopback benchmark
harness under `bench/`.

The design assumes (not present in v0.2.0): a Linux kernel and NIC/driver with
XDP/AF_XDP support, the necessary privileges (`CAP_NET_RAW` and, for program
loading, `CAP_NET_ADMIN`/`CAP_BPF` or equivalent), a BPF/libbpf toolchain, and a
dedicated test bed. A future datapath would sit behind the existing IPC/transport
boundary so the core contract does not change; zero-copy and privilege separation
are open design questions, not v0.2.0 features. The next step is the privileged
integration per the plan/lab checklist (the privileged steps are run by the
operator; this repo contains the design/scaffold, not the privileged datapath).

Nothing in v0.2.0 should be described as AF_XDP functionality until that work
lands and is verified. Non-goals for v0.2.0: AF_XDP, mTLS, zero-copy, remote
plugin over untrusted networks, configuration files, `sd_notify`, and per-client
rate limiting.

## License

This repository is **AGPL-3.0-or-later**; see [LICENSE](LICENSE). The Mohawk
Fabric core is Apache-2.0 and is distributed separately. This plugin is not
vendored, linked, or installed by default in the core, and it must not be linked
into the core: keep it as a separate process/container so the AGPL boundary and
the Apache-2.0 core remain separate. If you combine or distribute the plugin
with the core in a way that creates a single work product, obtain legal review
first; the AGPL obligations (and any network-use implications) are not waived by
process separation alone. The plugin is optional: the core operates without it.

## Links

- [API](docs/API.md) — full JSON-RPC 2.0 contract, field tables, examples, client checklist.
- [Architecture](docs/ARCHITECTURE.md) — process boundary, transports, lifecycle, limits, logging.
- [Security](docs/SECURITY.md) — threat model and operational security; [security policy](SECURITY.md).
- [Deployment](docs/DEPLOYMENT.md) — systemd, permissions, logs, upgrades, containers; [runbook](deploy/RUNBOOK.md).
- [AF_XDP design](docs/AF_XDP_DESIGN.md) · [privileged integration plan](docs/PHASE2_PRIVILEGED_INTEGRATION_PLAN.md) · [lab checklist](docs/LAB_PRIVILEGED_CHECKLIST.md) · [Phase 2 scaffold](docs/PHASE2_SCAFFOLD.md).
- [Release readiness](docs/RELEASE_READINESS.md) · [Changelog](CHANGELOG.md).
- [Contributing](CONTRIBUTING.md).

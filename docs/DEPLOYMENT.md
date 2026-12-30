# Deployment

This guide covers running `mohawk-fabric-afxd` v0.2.0 as a standalone process
or container next to the Mohawk Fabric core. The AF_XDP datapath is not
implemented; this is the IPC/transport deployment guide only.

For the threat model, token handling, and rollout/rollback rationale, see
[SECURITY](SECURITY.md). For the wire contract, see [API](API.md). For process
architecture, see [ARCHITECTURE](ARCHITECTURE.md).

## 1. Prerequisites

- Linux/Unix with the target architecture built for it (v0.2.0 makes no
  arm64/cross-compilation claims; build on the target).
- The release binary (or build from source with Rust 1.82+).
- A dedicated service account/group for the plugin, and a socket directory the
  core can access (or a shared group for `0660`).
- An auth token file (`0600`, or a systemd credential) if you use TCP beyond
  loopback or want token auth at all.
- No configuration file is supported in v0.2.0: all settings are CLI flags (and
  the token environment variable name). Plan systemd/`ExecStart` or an entrypoint
  accordingly.

## 2. Build and install

```sh
cargo build --release --locked
install -m 0755 target/release/mohawk-fabric-afxd /usr/local/bin/mohawk-fabric-afxd
mohawk-fabric-afxd --version   # expects: mohawk-fabric-afxd 0.2.0
```

If you build from source, keep `Cargo.lock` and use `--locked` in CI/rollouts so
the dependency set is reproducible. Do not commit tokens into the binary or the
unit file.

## 3. Configuration model

Everything is passed on the command line (or through the service manager's
`ExecStart`/environment). There is no config file and no runtime reload in
v0.2.0. Relevant flags:

| Flag | Use |
| --- | --- |
| `--socket` / `--tcp` | Exactly one transport. `--socket` + `--tcp` exits 2. |
| `--auth-token-file` / `--auth-token-env` | Optional token; never the token itself on the command line. |
| `--ready-file` | Startup readiness artifact; written atomically after bind. |
| `--socket-mode` | Unix socket mode (default `0660`). |
| `--max-frame-bytes`, `--max-connections`, `--read-timeout-ms`, `--write-timeout-ms`, `--graceful-timeout-ms` | Limits/timeouts; size for the host and core fan-out. |
| `--log-level`, `--log-format` | `info`/`json` is a good production default. |

Example (Unix socket, token file, ready file):

```sh
mohawk-fabric-afxd \
  --socket /run/mohawk-fabric-afxd/sock \
  --socket-mode 0660 \
  --auth-token-file /etc/mohawk-fabric-afxd/token \
  --ready-file /run/mohawk-fabric-afxd/ready \
  --log-level info \
  --log-format json
```

Example (loopback TCP, token from environment):

```sh
AFXD_TOKEN="$(cat /etc/mohawk-fabric-afxd/token)" \
mohawk-fabric-afxd --tcp 127.0.0.1:9000 --auth-token-env AFXD_TOKEN
```

Non-loopback TCP without a token exits 2. `--tcp :0` selects an ephemeral port,
but a leading `:` normalizes to `0.0.0.0` (non-loopback), so `:0` also requires
a token; the ready file may show `0.0.0.0:<port>` — connect via loopback or the
intended host using that port. Read the ready file or logs for the actual
address.

## 4. systemd

Use a dedicated user/group, a runtime directory for the socket, and a protected
token. A minimal unit:

```ini
[Unit]
Description=Mohawk Fabric AF_XDP plugin (IPC scaffold)
After=network.target
Before=mohawk-fabric-core.service

[Service]
Type=exec
User=mohawk-fabric
Group=mohawk-fabric
RuntimeDirectory=mohawk-fabric-afxd
RuntimeDirectoryMode=0750
ExecStart=/usr/local/bin/mohawk-fabric-afxd \
  --socket /run/mohawk-fabric-afxd/sock \
  --socket-mode 0660 \
  --auth-token-file /etc/mohawk-fabric-afxd/token \
  --ready-file /run/mohawk-fabric-afxd/ready \
  --log-level info \
  --log-format json
Restart=on-failure
RestartSec=2
TimeoutStopSec=10
KillSignal=SIGTERM

# Basic sandboxing (test on your deployment; adjust for your core/path layout)
NoNewPrivileges=yes
PrivateTmp=yes
ProtectSystem=strict
ProtectHome=yes
ReadWritePaths=/run/mohawk-fabric-afxd
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
MemoryMax=256M
TasksMax=512

[Install]
WantedBy=multi-user.target
```

Notes:

- `Type=exec` (or `simple`) is appropriate. v0.2.0 does not define `sd_notify`/
  `Type=notify` readiness; use the ready file plus an external health check, or
  a small probe that calls `health` over the socket. Do not use `Type=notify`
  unless the merged build explicitly supports sd_notify.
- `TimeoutStopSec` must be greater than `--graceful-timeout-ms` (default 5 s)
  plus shutdown overhead; 10 s is a reasonable starting point. On SIGTERM the
  plugin stops accepting, drains up to the graceful timeout, closes remaining
  connections, unlinks the Unix socket only if still owned, and exits 0.
- The token file must be readable by the service user. Prefer systemd
  `LoadCredential=afxd-token:/etc/mohawk-fabric-afxd/token` and pass
  `--auth-token-file %d/afxd-token`; systemd provides a private `0700`
  credentials directory, avoiding a broadly readable token file.
- `PrivateTmp=yes` isolates `/tmp`. If you use a `/tmp` socket shared with the
  core, do not combine it with `PrivateTmp` (or move the socket to `/run`).
- If the core runs as a different user, add it to the plugin's group (or use a
  shared socket group) so the `0660` socket is accessible; directory permissions
  also matter. Verify with `stat` and an actual client connection.
- The plugin does not implement systemd socket activation; it binds its own
  socket. Do not use a `.socket` unit expecting the plugin to inherit it.
- Sandboxing directives are examples. Test `ProtectSystem`, `PrivateTmp`,
  `RestrictAddressFamilies`, and memory limits against your core/path layout;
  adjust `ReadWritePaths` if the socket/ready file live elsewhere.
- The future AF_XDP datapath may need network capabilities; this unit grants
  none. That is correct for v0.2.0 (no datapath) and must be revisited only
  when that component lands, using least-privilege capability scoping.

Enable and start:

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now mohawk-fabric-afxd.service
systemctl status mohawk-fabric-afxd.service
journalctl -u mohawk-fabric-afxd.service -f
```

## 5. Ready file and startup detection

- `--ready-file` is written only after the listener is bound and accepting, using
  an atomic temp-file-plus-rename. Content is `unix <path>` or
  `tcp <host:port>`; for `--tcp :0` it contains the real port (and may read
  `0.0.0.0:<port>`).
- systemd does not watch the ready file by default. Use it from your own
  readiness logic or an `ExecStartPost` probe/health check; alternatively poll
  it from an orchestrator. A ready file can be stale after a crash (cleanup on
  exit is not part of the contract), so verify with a `health` call or socket
  probe before routing traffic.
- Example check (Unix socket; adjust for TCP):

```sh
test -S /run/mohawk-fabric-afxd/sock && \
  printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"health","params":{}}' \
  | nc -U /run/mohawk-fabric-afxd/sock
```

- For `--tcp :0`, read the port from the ready file/logs before connecting;
  `hello`/`capabilities` do not expose the port.

## 6. Socket permissions and group

- Unix socket default mode `0660`, applied after bind (umask-independent). The
  connecting principal must be in the socket's group or otherwise permitted.
- Choose the directory owner/mode deliberately: `0750`/`0770` with a dedicated
  group, or `0700` for plugin-only access. `/tmp` is a fallback, not a
  production recommendation; a world-writable directory enables path-hijack/
  replacement races even when the socket itself is `0660`.
- `0777` is accepted as the maximum (the current build does not emit a special
  warning); avoid it. Modes above `0777` are invalid (exit 2).
- Verify:

```sh
stat -c '%a %U:%G %n' /run/mohawk-fabric-afxd/sock
ls -ld /run/mohawk-fabric-afxd
```

- If the core cannot connect, check: socket mode/group, directory execute/search
  permission, service user/group, and whether the core is using the same path.
  A `-32001` means the transport reached the plugin but the token was missing or
  wrong; `ECONNREFUSED`/`ECONNABORTED` usually means path/permission/startup.

## 7. Log routing

- Logs go to **stderr** as JSON by default (`--log-format text` for plain text).
  Under systemd, journald captures them:

```sh
journalctl -u mohawk-fabric-afxd.service -f
journalctl -u mohawk-fabric-afxd.service -o json | jq -c 'select(.level=="error")'
```

- Use `--log-level info` in production; avoid `debug` with sensitive parameters.
  Tokens and full request bodies are never logged at info; auth errors are
  generic.
- Configure journald retention/limits (`SystemMaxUse`, `MaxRetentionSec`) or
  forward to your log system. Protect logs and ready files as operational
  metadata; they can contain peer identifiers, addresses, methods, statuses, and
  timings.
- If you run the plugin outside systemd, redirect stderr to your collector and
  ensure it does not include the token (it never should).

## 8. Restart, upgrade, and rollback

**Restart**

```sh
sudo systemctl restart mohawk-fabric-afxd.service
# or: sudo systemctl reload-or-restart ... (no reload is defined; use restart)
```

There is no config reload or hot upgrade in v0.2.0: restart is the supported
operation. Existing connections close with the process; clients should reconnect
and retry idempotent requests.

**Upgrade**

1. Stop the old instance gracefully (SIGTERM); confirm exit 0 and the socket
   cleanup/ready-file state.
2. Install the new binary (and config/token changes) with correct ownership and
   mode. Keep the previous binary for rollback.
3. Start the new instance; confirm the ready file and `hello`/`health`
   (`version`, `active_transport`, `negotiated_api_version`).
4. Watch logs/metrics for errors, timeouts, and connection rejections. Roll back
   if readiness or error rates are unacceptable.
5. Do not run two servers on the same socket path: a live listener causes exit
   1. Use a distinct path during staged rollouts if you must run both.

**Rollback**

1. Stop the new instance; restore the previous binary/config/token (or restart
   with the previous token) and start it.
2. Verify socket mode/owner/group, ready file, `hello`/`health`, and client
   reconnection.
3. If a token changed, coordinate client rotation or restore the old token during
   the rollback window; see [SECURITY](SECURITY.md) for rotation caveats.
4. Remove a stale socket only after confirming no live server (connect probe or
   process check); the plugin normally removes stale sockets itself on startup.

**Stale sockets**

- On startup, a stale Unix socket (no live listener) is removed and rebound; a
  live listener causes exit 1 with a clear error. The probe is best-effort and
  does not coordinate simultaneous startups.
- Manual inspection:

```sh
ss -xlp | grep mohawk-fabric-afxd     # who holds the socket
fuser /run/mohawk-fabric-afxd/sock     # processes using it (if available)
```

- Only remove a socket file after stopping any server and confirming it is stale.
  If the plugin cannot remove it (permissions/directory), fix ownership/mode or
  use a fresh path; do not blindly `rm` a path that might be live.
- systemd `RuntimeDirectory` is typically removed when the unit stops; with
  `RuntimeDirectoryPreserve=yes` it may persist, so treat leftovers carefully.

## 9. Container note

The `Dockerfile`/image is built separately by the packaging workstream; this
section covers deployment patterns, not image contents.

- Run as a non-root user with a read-only root filesystem where possible; provide
  a writable volume/tmpfs for the socket and ready file if they are not on the
  image's `/run`.
- Unix sockets work well across containers via a bind-mounted volume; the socket
  mode/group must be shared with the core container. TCP via port publishing is
  trickier: Docker proxy traffic typically arrives on the container's
  non-loopback interface, so binding `127.0.0.1` inside the container is often
  unreachable from the host. Bind `0.0.0.0` **with a token** and firewall/restrict
  the published port, or prefer a Unix socket volume. Verify with the ready file
  and `health`.
- `--tcp :0` works inside the container, but the host/orchestrator must read the
  ready file/logs to discover the port; port publishing needs a known port.
- Do not expose the plugin to untrusted networks. Containers add network
  namespaces/security groups but do not add mTLS; use a tunnel/mTLS in front for
  untrusted paths.
- The AF_XDP datapath is not implemented and is not a container use case in
  v0.2.0; it would require host/kernel/privileged access and separate design.
- No `sd_notify`/`Type=notify` readiness is defined; use the ready file, an
  exec/health probe, or orchestrator health checks.
- Keep the token out of `docker inspect`/environment dumps where possible; use
  secrets mounts/credentials or a read-only token file with tight permissions.

## 10. Operational limits and sizing

| Limit / constraint | Default / note | Planning implication |
| --- | --- | --- |
| Max connections | 256 (`--max-connections`) | One handler per connection; memory/threads grow with concurrency. Size for core fan-out; excess connections are closed without a response. |
| Max frame | 1 MiB (`--max-frame-bytes`) | Bounds per-request memory/CPU; larger requests require raising it deliberately. |
| Read/idle timeout | 30 s (`--read-timeout-ms`) | Long-lived idle connections are reaped; keep client keep-alive behavior aligned. |
| Write timeout | 10 s (`--write-timeout-ms`) | Slow clients can consume a connection; monitor timeouts. |
| Graceful drain | 5 s (`--graceful-timeout-ms`) | Set systemd `TimeoutStopSec` above it; long requests/retries may need more. |
| Throughput/latency | Not benchmarked in Phase 1 | `TCP_NODELAY` is enabled; do not assume zero-copy or kernel-bypass performance. Benchmark before relying on it. |
| Rate limiting | None built in | Place behind a firewall/rate limiter; cap concurrency at the core/client. |
| Configuration | CLI only, no reload | Changes require a restart; plan windows. |
| Readiness | Ready file / `health` | No `sd_notify`; use an external probe. Ready files can be stale. |
| Unix path length | Keep short (~108 bytes common limit) | Avoid deep container paths; use `/run/<service>/sock`. |
| Deployment model | Single process, one transport | No clustering/failover; core must tolerate restarts/crashes and fall back to `ggml-rpc`. |
| AF_XDP / mTLS / zero-copy | Not implemented | Do not plan capacity or features around them in v0.2.0. |

## 11. Smoke test

```sh
# Start (background for the test; use systemd in production)
mohawk-fabric-afxd --socket /tmp/mf-test.sock --ready-file /tmp/mf-test.ready &

# Ready file and socket
cat /tmp/mf-test.ready          # expect: unix /tmp/mf-test.sock
stat -c '%a %U:%G %n' /tmp/mf-test.sock

# Basic protocol
printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"hello","params":{}}' | nc -U /tmp/mf-test.sock
printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"health","params":{}}' | nc -U /tmp/mf-test.sock
printf '%s\n' '{"jsonrpc":"2.0","id":3,"method":"metrics","params":{}}' | nc -U /tmp/mf-test.sock

# Clean shutdown
kill -TERM $!
wait $!                         # expect exit 0
test -S /tmp/mf-test.sock && echo "socket still present (investigate)" || echo "socket removed"
```

With auth enabled, include `params.auth` on every request; test the missing-token
case (`-32001`) and the non-loopback-no-token startup failure (exit 2) in a
non-production path. Run `make verify` and the conformance suite before rollout.

## 12. Troubleshooting

| Symptom | Likely cause | Action |
| --- | --- | --- |
| Exit 2 at startup | `--socket` + `--tcp`, non-loopback TCP without token, invalid socket mode, unknown arg | Fix flags; pick one transport; add a token for non-loopback; use octal `0660`-style mode. |
| Exit 1 at startup | Bind failure, live Unix listener, ready-file write failure | Check the port/path, stop the other server, fix directory permissions/path, verify ready-file parent. |
| `Permission denied` connecting | Socket mode/group or directory permissions | Check `stat`/group, add the core user to the group, ensure directory search permission. |
| `Connection refused` | Not listening, wrong path/port, stale socket, crash | Check ready file/logs/process; start the service; verify path/port; stale sockets are handled on startup. |
| `-32001` on every request | Auth disabled but token sent, token mismatch, token file/env wrong, old token after rotation | Verify config/token; when auth is disabled, do not send `params.auth`; rotate/coordinate. |
| Timeouts/`timeouts` metric rising | Idle clients, slow readers/writers, `--read-timeout-ms`/write too low, overloaded host | Align client timeouts, raise limits cautiously, check load and max connections. |
| `-32600`/close on large requests | Frame over `--max-frame-bytes` | Increase the limit if legitimate; otherwise fix the client/frame size. |
| Ready file missing/stale | Startup failure, crash, or cleanup not guaranteed | Check logs/exit status; start the service; verify with `health`; do not trust the file alone. |
| `--tcp :0` port unknown | Ready file/log not read | Read the ready file/logs; for fixed deployments use a concrete port. |
| Logs not visible | Running outside systemd/journald, stderr redirected elsewhere | Capture stderr; use `journalctl -u` under systemd; check log level/format. |

## 13. Uninstall

1. Stop and disable the service (`systemctl stop --now ...`, `disable ...`).
2. Remove the unit, binary, token/secret, socket/ready file (after confirming no
   live server), and any group/user no longer needed.
3. Remove client configuration pointing at the old path/port/token; verify the
   core falls back to `ggml-rpc`/its default transport and remains healthy.

## 14. Verification before rollout

- `make verify` green on the merged tree (fmt, clippy `-D warnings`, tests), plus
  the conformance suite.
- `cargo build --release --locked` and the installed binary's `--version`.
- A live `hello`/`ping`/`health` check over the intended transport, with the
  intended socket mode/group and token configuration.
- Non-loopback-without-token exits 2; oversized frames/timeouts behave as
  documented; clean SIGTERM exits 0 and leaves no socket when it owned it
  (verify on the merged build: an early core snapshot terminated on SIGTERM
  without draining and unlinked unconditionally).
- Logs contain no tokens/full bodies at info; metrics reflect the expected
  counters.
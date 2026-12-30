# Security — threat model and operational security

This document covers the security posture of the `mohawk-fabric-afxd` IPC
plugin for v0.2.0. It is not a substitute for a formal audit. The plugin is an
IPC boundary, not a general-purpose network service; the AF_XDP datapath is not
implemented, and mTLS is not implemented.

For supported versions and how to report a vulnerability, see the root
[SECURITY.md](../SECURITY.md). For deployment hardening and rollout/rollback
procedures, see [DEPLOYMENT](DEPLOYMENT.md).

## 1. Scope, assets, and trust boundaries

**In scope:** the plugin process, its Unix/TCP listener, JSON-RPC requests and
responses, configured tokens, logs, socket/file permissions, process privileges,
and availability under load.

**Assets:** the shared auth token; socket/port reachability; request and response
content (which may include model/tool metadata depending on the core); log
contents; the plugin's process privileges; and availability of the core's
optional transport.

**Trust boundaries:**

- **Local users on the host** — anyone who can reach the socket path or the TCP
  port. Unix socket permissions and group membership are the primary local
  control; TCP relies on bind address plus optional token.
- **Core ↔ plugin** — the core is trusted to use the plugin and its token. v0.2.0
  has no plugin-to-core authentication or mutual TLS: if the core is compromised,
  it can act as any permitted client. Treat the core as trusted.
- **Network peers** — relevant only for TCP. TCP is plaintext; a network attacker
  can observe/modify traffic and replay captured requests. Use mTLS or a tunnel
  for untrusted networks.
- **Operators/logs** — anyone with log or ready-file access may see peer
  identifiers, method names, statuses, and timings, but not tokens or request
  bodies at info level.
- **Future AF_XDP/kernel boundary** — the datapath would run with privileged
  network access and see packet contents. It is not implemented in v0.2.0.

**Out of scope:** the Mohawk Fabric core, `ggml-rpc`, the OS/kernel, hardware,
and third-party dependencies' own vulnerabilities (though dependency updates and
the lockfile are part of safe operation).

## 2. Threat model

| Threat | Impact | Mitigation in v0.2.0 | Remaining limitation |
| --- | --- | --- | --- |
| Unprivileged local user connects to the socket | Unauthorized requests/data | Default socket mode `0660`, applied after bind; group-based access; prefer `$XDG_RUNTIME_DIR`/private directory over `/tmp` | No uid/gid allowlisting; anyone in the group or with directory access can connect |
| Socket path hijacking/replacement in a shared directory | Rogue listener or denied startup | Live-socket probe refuses to replace a listening socket; stale removal only when no listener; unlink on exit only if still owned (fstat) | A local attacker with write access to the parent directory may race/pre-create paths; use a private `0700`/`0750` directory or systemd `RuntimeDirectory` |
| Token leaked via command line | Impersonation | Token is read from `--auth-token-file` or `--auth-token-env`, never argv | Environment is readable by the same user/root; prefer a `0600` file |
| Token leaked in logs | Impersonation | Tokens and full request bodies are never logged at info; auth errors are generic | Debug logging or operator-added logging could expose data; avoid sensitive debug logs |
| Network eavesdropping/MITM on TCP | Token/request theft, tampering | Non-loopback TCP requires a token; loopback default guidance | TCP is plaintext; no TLS/mTLS. Use mTLS, WireGuard/IPsec, or a private network/tunnel |
| Captured request replay | Unauthorized repeat | Token required per request; non-loopback fails closed without a token | No nonces/timestamps/replay cache; replay is possible until the token rotates or the process restarts. Use a tunnel/mTLS and short token lifetimes where required |
| Connection/frame flood, slowloris, large messages | Availability/DoS | `--max-connections`, `--max-frame-bytes`, read/write timeouts; per-connection handlers; oversized frame → error/close | No per-IP rate limiting or quotas; thread-per-connection cost; place behind a firewall/rate limiter and size limits for the host |
| Compromised core or plugin process | Data/privilege abuse | Process isolation, optional token for network peers, least privilege | No mutual authentication; a compromised core can use the token; a compromised plugin can act as the plugin |
| Malicious request causing a crash/panic | Availability | Tests, `-D warnings` CI, graceful errors; core falls back if the plugin dies | A crash is an availability event, not a security boundary; core must fall back |
| Log injection | Log spoofing/poisoning | Structured JSON/text logging with field encoding; do not concatenate log lines | Operators must not add raw interpolated fields; treat logs as untrusted input for dashboards |
| Dependency/supply-chain compromise | Code execution/data | Minimal dependencies (`serde_json`), `Cargo.lock`, `--locked` builds, update cadence | No formal audit or SBOM claim in v0.2.0; review dependency updates |
| Future AF_XDP privilege abuse | Network/packet impact, host compromise | Design note: dedicated principal, least capabilities, seccomp/cgroup/isolation; do not run as root by default | Datapath not implemented; privilege model is a design target, not verified |

## 3. Unix socket security

- **Default mode `0660`**, applied after bind so it is independent of the umask.
  The connecting process must be in the socket's group (or otherwise permitted
  by the mode/parent directory). `0777` is accepted only with a warning; a
  world-accessible socket path is unsafe.
- **Parent directory matters as much as the mode.** A socket in a
  world-writable/sticky directory such as `/tmp` can be pre-created or replaced
  by another local user. Prefer `$XDG_RUNTIME_DIR` (typically `0700`), a
  dedicated `0750`/`0770` directory, or systemd `RuntimeDirectory` with an
  appropriate mode. Set the directory owner/group deliberately.
- **Stale vs live sockets:** on `EADDRINUSE`, the server probes with a connect.
  A live listener causes exit 1 (no takeover); a stale socket is removed and
  rebound. On clean exit, the path is unlinked only if `fstat` still shows this
  process's socket (device/inode), so a replacement path is not removed.
- **Peer credentials:** `SO_PEERCRED` (uid/gid/pid) is available for logging and
  operations. v0.2.0 does not implement uid/gid-based allowlisting; the socket
  mode and directory permissions are the access control. If you need per-user
  restrictions, put each user/tenant in a separate socket/path or enforce it
  outside the plugin.
- **No encryption on Unix sockets.** Filesystem permissions are the boundary.
  Unix sockets are not routed over a network, but local processes with the right
  permissions can connect.
- **Socket path length:** keep paths short (Unix paths are limited, commonly
  ~108 bytes including the null terminator), especially in containers and
  systemd unit names.

## 4. TCP and network exposure

- TCP is opt-in. Prefer loopback (`127.0.0.1`/`::1`) for local/container
  communication. A non-loopback bind (`0.0.0.0`, `::`, a LAN IP) without a token
  exits 2 (fail closed).
- With a token, the token is sent in every request's `params.auth` over plaintext
  TCP. It is visible to anyone who can intercept the connection. Token auth is
  not a substitute for transport encryption or mTLS.
- No mTLS, client certificates, or peer identity verification in v0.2.0. TCP
  peers are identified only by IP:port in logs. For untrusted networks, use
  mTLS, a VPN/tunnel, or a private network; do not expose the plugin directly to
  the internet.
- `--tcp :0` is useful for ephemeral ports, but the port is published in the
  ready file/logs; protect those artifacts if the port is sensitive. The ready
  file and logs may reveal the bind address/path.
- Firewall/security-group rules should restrict the port to trusted hosts, and
  the bind address should be as specific as possible (avoid `0.0.0.0`/`::`
  unless the deployment truly requires it).

## 5. Token authentication

- Configure with `--auth-token-file <PATH>` or `--auth-token-env <VAR>`. The
  secret is never passed as a command-line argument (argv is visible in process
  listings, shell history, and some logs).
- Prefer a `0600` token file readable only by the service user (and the group if
  the design requires). Environment variables are convenient for systemd
  `EnvironmentFile`, but are readable by the same user/root and may leak into
  crash reports or inspection tooling; a protected file is preferable when
  possible.
- Generate a strong random token (for example 32+ bytes from a CSPRNG, such as
  `openssl rand -hex 32`). Do not use empty, default, or human-memorized
  secrets. Do not commit tokens to git; use a secret manager or protected
  deployment secret.
- Comparison is constant-time. Missing, non-string, or incorrect tokens yield
  `-32001` for requests; notifications with bad auth are dropped and the
  connection is closed after logging. Error messages never include the token.
- Every request, batch entry, and notification must carry `params.auth`. Auth is
  checked before method dispatch. A token in a query string/header/URL is not
  supported; use the JSON-RPC `params.auth` field over a trusted transport.
- Rotation requires a restart with the new token; existing connections close with
  the process. There is no hot reload, per-connection token refresh, or session
  token. Coordinate client reconnects during rotation.
- Auth is client-to-server only. There is no plugin-to-core authentication, no
  mutual TLS, and no replay protection. A compromised core can use any valid
  token; a captured request can be replayed until the token rotates. Use transport
  security and short token lifetimes where those properties are required.
- When auth is disabled, `params.auth` is ignored; its presence is not
  authentication. Non-loopback TCP without a token fails closed at startup.

## 6. Non-loopback fail-closed and untrusted networks

- The server exits 2 if it would bind a non-loopback TCP address without a
  configured token. Loopback without a token is allowed; if a token is configured
  it is required.
- "Loopback" means `127.0.0.0/8`, `::1`, or `localhost`. Binding `0.0.0.0`,
  `::`, or a specific LAN IP is non-loopback and requires a token.
- Even with a token, plaintext TCP on a shared/untrusted network is risky. Use
  mTLS, WireGuard/IPsec, a private network, or an SSH/tunnel. Token auth is not
  transport encryption and does not protect against a network-level attacker.
- Do not expose the plugin to public internet endpoints. If a remote core needs
  access, terminate TLS/mTLS or a tunnel in front and restrict who can reach it.

## 7. Logging and data privacy

- Logs go to stderr as JSON by default or text. They include a timestamp, level,
  message, and safe fields such as transport, address/socket path, method,
  duration, status, and peer identifiers (uid/pid for Unix, IP:port for TCP).
- Tokens and full request bodies are never logged at info. Error messages are
  generic and never echo the token. Metrics contain counts/timings/version, not
  payloads.
- Structured logging encodes fields; do not build log messages by concatenating
  untrusted strings (log injection). If you add logging, keep it structured and
  redact secrets.
- Debug logs may include more detail. Avoid debug-level logging in production
  with sensitive parameters, and treat logs as potentially sensitive: restrict
  access, set retention, and ship to a controlled system.
- The ready file contains the transport address/path (and, for TCP, the port).
  Protect it like other operational metadata; it is not a secret but can aid
  attackers if exposed.
- The plugin does not log request/response payloads, so audit of model/tool
  content is the core's/operator's responsibility, not the plugin's.

## 8. AF_XDP future privileges and isolation

The AF_XDP datapath is not implemented. When it lands, it is likely to need
network privileges such as `CAP_NET_RAW` (AF_XDP socket) and `CAP_NET_ADMIN`/
`CAP_BPF` or equivalent for XDP program loading, plus access to the target
interface. Design considerations:

- Run the datapath as a dedicated, unprivileged user where possible; grant only
  the required capabilities via systemd (`AmbientCapabilities=`/`CapabilityBoundingSet=`)
  rather than running as root.
- Isolate with namespaces/cgroups/seccomp and a restrictive mount/pid namespace
  where the workload allows; pin the interface and avoid broad network exposure.
- Separate the privileged program-loading/control path from the data path if the
  design permits; minimize the lifetime and scope of elevated privileges.
- Treat packet contents as potentially sensitive: the datapath may see traffic
  that the IPC layer does not. Apply application-layer encryption/access control
  where required, and protect memory/core dumps appropriately.
- Re-review the AGPL/security boundary if the datapath is bundled with the core
  or run as a privileged helper.

These are design targets, not implemented or verified behavior in v0.2.0.

## 9. Safe rollout and rollback

**Rollout**

1. Start with the Unix socket or loopback TCP; enable a token whenever the
   transport is not protected by filesystem permissions or a private network.
2. Verify `hello` (transport and `negotiated_api_version`), `ping`, and `health`;
   confirm the socket mode/owner/group and ready file content.
3. Watch logs and `metrics` for errors, timeouts, oversized frames, and
   connection counts; test auth failure (`-32001`) and oversized frames in a
   non-production path if possible.
4. Only then consider TCP/non-loopback exposure, and only behind mTLS/a tunnel
   with firewall restrictions. Never start non-loopback TCP without a token
   (the server exits 2 anyway).
5. Keep the old binary/config available for rollback; avoid changing binary and
   config in the same step when possible.

**Upgrade**

1. Stop the old instance gracefully (SIGTERM), confirm the process exits 0 and
   the socket is removed/ready file is stale as expected.
2. Install the new binary/config/token (permissions included), start it, and
   confirm the ready file and `hello`/`health` versions.
3. Watch errors/metrics; roll back if readiness or error rates are unacceptable.
   Do not run two servers on the same socket path (a live listener causes exit
   1).

**Rollback**

1. Stop the new instance; restore the previous binary/config/token (or restart
   with the previous token) and start it.
2. Verify the socket mode/owner/group, ready file, `hello`/`health`, and client
   reconnection. Remove a stale socket only after confirming no live server
   (connect probe / process check).
3. If a token changed, rotate clients or restore the old token during the rollback
   window; document the rotation.

**Token rotation**

1. Generate/store the new token, update the protected secret, restart the plugin
   with it, and have clients re-read/reconnect. Existing connections close with
   the process.
2. Verify `-32001` is no longer returned with the new token and old credentials
   are rejected (once clients have rotated). Coordinate the window to avoid an
   outage; if zero-downtime rotation is required, it is not supported by v0.2.0
   and needs a front proxy/session layer outside this plugin.

## 10. Operational checklist

- Use `$XDG_RUNTIME_DIR` or a private directory; avoid `/tmp` for production
  sockets where possible.
- Set the socket group/mode intentionally (`0660` default; avoid `0777`).
- Keep the token in a `0600` file/secret manager; never in argv or git.
- Bind loopback by default; restrict non-loopback TCP by firewall and use mTLS/
  tunnel for untrusted networks.
- Size `--max-connections`, `--max-frame-bytes`, and timeouts for the host and
  core fan-out; monitor `connections_active`, `timeouts`,
  `oversized_frames`, and error responses.
- Do not enable debug logs with sensitive data in production; protect logs and
  ready files; set retention.
- Keep the core and plugin versions compatible; check `negotiated_api_version`
  and fall back cleanly on mismatch.
- Have a rollback plan and the previous binary/config/token ready.

## 11. Known security limitations (v0.2.0)

- No mTLS, client certificates, or transport encryption; TCP is plaintext.
- No plugin-to-core authentication or mutual authentication; the core is trusted.
- No uid/gid allowlisting, per-client quotas, or rate limiting.
- No replay protection/nonces/timestamps; captured requests can be replayed
  until token rotation/restart.
- No hot token reload; rotation requires a restart and drops connections.
- No formal security audit, SBOM, or multi-platform/arm64 release claims in
  v0.2.0.
- AF_XDP datapath not implemented; its privilege model is a design note only.
- Dependency vulnerabilities are mitigated only by lockfile/locked builds and
  update discipline; no audit claim is made.
# Deployment Runbook — `mohawk-fabric-afxd` 0.2.0 (Phase 1)

Author: Ryan Williams <221235059+rwilliamspbg-ops@users.noreply.github.com>
Date: 2026-12-30
Base: `f66f585` (`phase1/core`), branch `phase2/deploy-runbook`
Status: draft for PR review. Prepared without root and without executing
systemd; every host action below is either a documented root command or a
static check. See [Section 11](#11-static-vs-real-host-evidence) for exactly
what was and was not executed.

Scope: the Phase 1 IPC/transport daemon only. The AF_XDP datapath is **not**
implemented and this runbook does not cover it. v0.2.0 is a single-process,
single-transport JSON-RPC/IPC boundary with no hot reload, no clustering, and
no `sd_notify`.

This runbook complements, and should be read with, `docs/DEPLOYMENT.md` (flags,
limits, troubleshooting) and `docs/SECURITY.md` (token/rollout rationale).

---

## 1. What you are deploying

`mohawk-fabric-afxd` is a Unix-socket or loopback TCP JSON-RPC endpoint that the
core can use as a transport instead of `ggml-rpc`. It does not implement the
AF_XDP datapath; it is the IPC/transport deployment target.

Key properties that drive every step below:

| Property | Value / behavior |
| --- | --- |
| Transport | Exactly one of `--socket PATH` or `--tcp ADDR` (both = exit 2) |
| Default socket | `$XDG_RUNTIME_DIR/mohawk-fabric-afxd.sock`, else `$TMPDIR/...`, else `/tmp/...` — **always pass `--socket` explicitly in the unit** |
| Default socket mode | `0660`, applied after bind, umask-independent; `--socket-mode` accepts octal (`0660`, `0o660`), max `0777` |
| Ready file | Optional; written atomically (temp + rename) **after bind**, content `unix <path>` or `tcp <host:port>`. Not removed on exit. |
| Auth | Optional token from `--auth-token-file` or `--auth-token-env`; non-loopback TCP **requires** a token (exit 2 otherwise) |
| Logs | JSON on **stderr** by default (`--log-format text` for plain); journald captures them under systemd |
| Shutdown | SIGTERM/SIGINT: stop accepting, drain up to `--graceful-timeout-ms` (default 5 s), then exit **0** and unlink the socket if it still owns it. If the drain times out it logs a warning and still exits 0 after closing remaining connections. |
| Exit codes | `0` clean shutdown/success, `1` runtime error (bind failure, live listener, ready-file write failure), `2` usage/config error (both transports, non-loopback without token, invalid mode, unreadable/empty token file, unknown flag) |
| Reload | None. Config/token changes require a full restart. |
| Readiness | Ready file and/or `health` RPC. No `sd_notify`; do not use `Type=notify`. |

Version string: `mohawk-fabric-afxd 0.2.0` (`--version`).

---

## 2. Topology decisions

1. **Prefer a Unix socket under `/run/<service>/`** for a co-located core. It
   avoids TCP port exposure, works with `PrivateTmp`, and is what the shipped
   unit and the install script use. The core must be able to traverse the
   directory (`0750` owner `afxd`, group `afxd`) and connect to the `0660`
   socket, so the core's user must be in group `afxd` (or the socket/directory
   group must include it).
2. **TCP only when the core is on another host or namespace**, and then:
   bind a concrete loopback or internal address, not `0.0.0.0`, unless a token
   and an external firewall/security group are in place. Non-loopback TCP without
   a token exits 2 by design. There is no TLS/mTLS in v0.2.0: TCP is plaintext,
   so use a private network, VPN, or tunnel/mTLS in front for anything untrusted.
   Note that `--tcp :0` normalizes to `0.0.0.0` and therefore also requires a token.
3. **One process, one transport.** Never run two instances on the same socket
   path: the second exits 1 (`socket already in use`). For staged rollouts use a
   distinct socket path and switch the core, not two listeners on one path.
4. **Token file** at `/etc/mohawk-fabric-afxd/token`, `0400 root:root` when read
   through systemd `LoadCredential` (PID 1 reads it; the service sees a private
   `0400` copy). Without credentials, use `0440 root:afxd` and a plain
   `--auth-token-file` path. Never put the token in the unit, `Environment=`,
   `ExecStart`, or a shell history/argv.
5. **Ready file** inside the runtime directory (`/run/mohawk-fabric-afxd/ready`)
   so `ProtectSystem=strict` + `RuntimeDirectory` covers it. The ready file is
   never removed by the daemon, so its presence is not proof of liveness — always
   probe `health` before routing traffic.

---

## 3. One-time host preparation (root)

Run on the target host, as root (the script wraps these in `sudo`; do not run the
install script as a non-root user with `--apply`).

### 3.1 Prerequisites and artifact provenance

- Linux x86_64/arm64 matching the build; v0.2.0 makes no cross-compilation
  claim — build on the target with Rust 1.82+.
- Build from the reviewed commit with the locked dependency set:

```sh
cd /path/to/repo
git checkout f66f585
cargo build --release --locked
sha256sum target/release/mohawk-fabric-afxd | tee /root/mohawk-fabric-afxd.sha256
./target/release/mohawk-fabric-afxd --version   # mohawk-fabric-afxd 0.2.0
```

There is no signed release asset yet (SBOM/signing/tag are out of scope for this
phase), so provenance is the commit + `Cargo.lock` + the recorded sha256. If you
use a prebuilt binary instead, record its sha256 and verify it before install.

### 3.2 Dedicated user/group

```sh
getent group afxd >/dev/null || sudo groupadd --system afxd
getent passwd afxd >/dev/null || sudo useradd --system --gid afxd \
  --no-create-home --shell /usr/sbin/nologin afxd
id afxd
```

Expected: `afxd` is a system account with primary group `afxd`, no home, and
`/usr/sbin/nologin`. The unit must not run as root or as a shared account.

### 3.3 Binary

```sh
sudo install -d -m 0755 /usr/local/bin
sudo install -m 0755 -o root -g root \
  /path/to/target/release/mohawk-fabric-afxd /usr/local/bin/mohawk-fabric-afxd
/usr/local/bin/mohawk-fabric-afxd --version
sudo sha256sum /usr/local/bin/mohawk-fabric-afxd
```

Keep the previous binary as `/usr/local/bin/mohawk-fabric-afxd.prev` for
rollback (the install script does this automatically; do it manually if you
install by hand). `0755 root:root` is correct: the daemon does not need to be
writable by `afxd`.

### 3.4 Token

Generate on a trusted host/secret store, then move it in without echoing it:

```sh
sudo install -d -o root -g root -m 0750 /etc/mohawk-fabric-afxd
# generate with 0600, then tighten and move into place (no token in argv/history):
sudo sh -c 'umask 077; openssl rand -hex 32 > /etc/mohawk-fabric-afxd/token.new'
sudo chown root:root /etc/mohawk-fabric-afxd/token.new
sudo chmod 0400 /etc/mohawk-fabric-afxd/token.new
sudo mv /etc/mohawk-fabric-afxd/token.new /etc/mohawk-fabric-afxd/token
sudo chmod 0400 /etc/mohawk-fabric-afxd/token
sudo ls -l /etc/mohawk-fabric-afxd/token
```

If the token already exists in a vault/secret manager, install it with
`sudo install -m 0400 -o root -g root /path/from/vault /etc/mohawk-fabric-afxd/token`.
With the generated unit's `LoadCredential`, `0400 root:root` is sufficient: PID 1
reads the source and exposes a private credential to the service. If you use a
plain `--auth-token-file /etc/mohawk-fabric-afxd/token` without credentials, use
`0440 root:afxd` instead and confirm `afxd` can read it:

```sh
sudo -u afxd head -c 4 /etc/mohawk-fabric-afxd/token >/dev/null && echo readable
```

Do not create the token with `echo` on a command line (history/argv) and do not
commit it. The install script never prints token contents.

### 3.5 Runtime/socket directory (systemd vs manual)

With the unit below, `RuntimeDirectory=mohawk-fabric-afxd` creates
`/run/mohawk-fabric-afxd` owned `afxd:afxd` mode `0750` and removes it when the
unit stops (unless `RuntimeDirectoryPreserve=yes`). Do not pre-create it and do
not use `/tmp`: `/tmp` is world-accessible and is private when `PrivateTmp=yes`,
which breaks socket sharing with a core outside the unit's namespace.

If you are not using the unit (or use a custom path), create it explicitly:

```sh
sudo install -d -o afxd -g afxd -m 0750 /run/mohawk-fabric-afxd
```

For a boot-persistent manual layout, use a `tmpfiles.d` drop-in instead of a
hand-created `/run` directory:

```sh
# /etc/tmpfiles.d/mohawk-fabric-afxd.conf
d /run/mohawk-fabric-afxd 0750 afxd afxd -
```

The plugin also attempts `create_dir_all` on the socket/ready-file parent, but it
runs as `afxd`; under `ProtectSystem=strict` a parent it cannot create or write
causes exit 1 (`failed to bind ...`). Prefer `RuntimeDirectory`/`tmpfiles.d`.

---

## 4. Unit installation, enable, start

### 4.1 Which unit

- `deploy/mohawk-fabric-afxd.service` in the repo is a **minimal skeleton**
  (no token argument, no ready file, no `TimeoutStopSec`, no credential).
  It is useful for a first smoke test but is not the recommended production unit.
- Recommended: the hardened unit generated by `deploy/install-afxd.sh`
  (`./install-afxd.sh --print-unit`) or copied from Appendix A. It adds the
  token via `LoadCredential`, the ready file, `Type=exec`,
  `TimeoutStopSec=15`, `KillSignal=SIGTERM`, and the full sandbox set.

The generated unit:

```ini
[Unit]
Description=Mohawk Fabric AF_XDP plugin daemon
After=network.target
Before=mohawk-fabric-core.service

[Service]
Type=exec
User=afxd
Group=afxd
RuntimeDirectory=mohawk-fabric-afxd
RuntimeDirectoryMode=0750
RuntimeDirectoryPreserve=no
ExecStart=/usr/local/bin/mohawk-fabric-afxd --socket /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock --socket-mode 0660 --auth-token-file %d/afxd-token --ready-file /run/mohawk-fabric-afxd/ready --log-level info --log-format json
LoadCredential=afxd-token:/etc/mohawk-fabric-afxd/token
Restart=on-failure
RestartSec=2
TimeoutStopSec=15
KillSignal=SIGTERM
LimitNOFILE=65536

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
RestrictNamespaces=yes
LockPersonality=yes
CapabilityBoundingSet=
AmbientCapabilities=

[Install]
WantedBy=multi-user.target
```

Notes:

- `Before=mohawk-fabric-core.service` assumes the core unit has that name. If it
  does not, either change the name or drop the line (it has no effect otherwise).
- `%d` expands to the credentials directory; with `LoadCredential`, the plugin
  reads `--auth-token-file %d/afxd-token` and the unit never contains the token.
- Alternative without credentials: replace the two lines with
  `--auth-token-file /etc/mohawk-fabric-afxd/token` and make that file
  `0440 root:afxd`. Do not use both.
- `Type=exec` fails fast if the binary is missing/not executable; `Type=simple`
  also works. Do **not** use `Type=notify` (no sd_notify support).
- `TimeoutStopSec=15` is above the 5 s default graceful drain plus margin. If you
  raise `--graceful-timeout-ms`, raise `TimeoutStopSec` above it.
- No `MemoryMax`/`TasksMax` by default. If you add them, size for
  `--max-connections` (one thread/connection) rather than copying an arbitrary
  256 M; a too-tight limit shows up as OOM/crashes, not clean errors.

### 4.2 Install, enable, start (root)

Using the script (default is dry-run; `--apply` requires root):

```sh
cd /path/to/repo
sudo ./deploy/install-afxd.sh \
  --binary /path/to/target/release/mohawk-fabric-afxd \
  --token /etc/mohawk-fabric-afxd/token
# review the plan, then:
sudo ./deploy/install-afxd.sh --apply \
  --binary /path/to/target/release/mohawk-fabric-afxd \
  --token /etc/mohawk-fabric-afxd/token
```

Equivalent manual steps:

```sh
sudo systemctl daemon-reload
sudo systemctl enable mohawk-fabric-afxd.service
sudo systemctl start mohawk-fabric-afxd.service     # or restart if already active
systemctl is-enabled mohawk-fabric-afxd.service
systemctl is-active mohawk-fabric-afxd.service
systemctl status mohawk-fabric-afxd.service --no-pager -l
journalctl -u mohawk-fabric-afxd.service -n 100 --no-pager
```

Do not enable a unit whose `ExecStart` binary is missing or whose token is
unreadable by PID 1: it will fail (and with `Restart=on-failure`, loop until
systemd's start limit is reached). `--dry-run` prints the exact commands and
changes nothing.

---

## 5. Verification

### 5.1 Static checks (no root, no host changes)

```sh
# 1. Build/test gate from the repo
make verify                     # fmt + clippy -D warnings + 49 conformance + 2 IPC

# 2. Unit syntax with the real binary at the final ExecStart path
#    (on a build host the shipped unit points at /usr/local/bin/... which does
#    not exist yet, so verify expects exit 1 with "not executable" until the
#    binary is installed; use a temp unit or the installed path afterward)
systemd-analyze verify deploy/mohawk-fabric-afxd.service; echo "exit=$?"

# 3. Generated unit, verified against the built binary and a real user.
#    Syntax-only: the credential source can be any readable placeholder.
./deploy/install-afxd.sh --print-unit > /tmp/gen.service
printf 'placeholder-for-syntax-check\n' > /tmp/afxd-syntax-token
sed -e 's#^ExecStart=.*#ExecStart=/path/to/target/release/mohawk-fabric-afxd --socket /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock --socket-mode 0660 --auth-token-file %d/afxd-token --ready-file /run/mohawk-fabric-afxd/ready --log-level info --log-format json#' \
    -e 's#^User=afxd#User=ryan#' -e 's#^Group=afxd#Group=ryan#' \
    -e 's#^LoadCredential=.*#LoadCredential=afxd-token:/tmp/afxd-syntax-token#' \
    /tmp/gen.service > /tmp/gen-test.service
systemd-analyze verify /tmp/gen-test.service; echo "exit=$?"
# Do not install /tmp/gen-test.service; it is a syntax check with a placeholder token.

# 4. Script static checks
bash -n deploy/install-afxd.sh
shellcheck deploy/install-afxd.sh          # if shellcheck is installed

# 5. Non-root behavior test (Section 5.3) — no root needed
```

`systemd-analyze verify` exits 1 when the `ExecStart` binary is missing; it does
**not** fail for a nonexistent `User=` (verified: exit 0 with `User=afxd` on a
host without that user), so user creation is not covered statically. It also does
not enforce the sandbox at runtime; `systemd-analyze security` needs the unit
loaded (root, after install) and is a real-host step.

### 5.2 Live checks (real host, root)

```sh
# unit/file state
systemctl is-enabled mohawk-fabric-afxd.service
systemctl is-active mohawk-fabric-afxd.service
systemctl show mohawk-fabric-afxd.service -p ExecMainStatus -p ActiveState -p SubState

# runtime/socket/permissions
cat /run/mohawk-fabric-afxd/ready                 # expect: unix /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock
stat -c '%a %U:%G %n' /run/mohawk-fabric-afxd /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock
# expect: 750 afxd:afxd dir, 660 afxd:afxd socket

# logs (JSON lines)
journalctl -u mohawk-fabric-afxd.service -n 50 --no-pager -o cat
journalctl -u mohawk-fabric-afxd.service -o json | jq -c 'select(.level=="error" or .level=="warn")'

# health with auth (run as root so the 0400 token is readable; the token stays
# out of argv by reading it inside the shell/python process)
sudo python3 - <<'PY'
import json, socket
tok = open('/etc/mohawk-fabric-afxd/token').read().strip()
s = socket.socket(socket.AF_UNIX)
s.connect('/run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock')
req = {"jsonrpc": "2.0", "id": 1, "method": "health", "params": {"auth": tok}}
s.sendall((json.dumps(req) + "\n").encode())
print(s.makefile('rw').readline())
PY
# expect a JSON object with result.status == "ok", result.ready == true,
# result.active_transport == "unix", result.version == "0.2.0"
```

Without auth (token-less deployment), the same request without `params.auth`
should return `{"result":{"status":"ok",...}}`. With auth enabled, a request
without the token must return error `-32001` (JSON-RPC app error), not a
connection failure.

Expected `hello` fields (no auth): `name=mohawk-fabric-afxd`,
`version=0.2.0`, `active_transport=unix`, capabilities include
`jsonrpc-2.0`, `batch`, `notifications`, `health`, `metrics`, `unix-socket`
(and `token-auth` when a token is configured). `metrics` includes `pid`,
`connections_accepted`, `connections_active`, `requests_total`,
`responses_ok`, `responses_error`, `auth`, and uptime/byte counters.

### 5.3 Unprivileged pre-install smoke test (no root, no systemd)

Run this as any user before installing, on a scratch path. It exercises the real
binary: bind, ready file, mode, auth, exit codes, stale sockets, SIGTERM cleanup.

```sh
BIN=/path/to/target/release/mohawk-fabric-afxd
D=$(mktemp -d)
req() { printf '%s\n' "$1" | nc -U -q1 "$D/$2.sock"; }   # OpenBSD netcat; see note

# 1. positive: bind, ready file, mode, hello/health, clean shutdown
"$BIN" --socket "$D/s.sock" --ready-file "$D/ready" --log-format json >"$D/log" 2>&1 &
PID=$!
for i in $(seq 1 100); do [ -s "$D/ready" ] && break; sleep 0.02; done
cat "$D/ready"                      # unix /tmp/.../s.sock
stat -c '%a %U:%G %n' "$D/s.sock"   # 660 <you>:<your group>
req '{"jsonrpc":"2.0","id":1,"method":"hello","params":{}}' s | jq -c '.result | {name,version,active_transport}'
req '{"jsonrpc":"2.0","id":2,"method":"health","params":{}}' s | jq -c '.result.status'
kill -TERM "$PID"; wait "$PID"; echo "exit=$? (expect 0)"
test -S "$D/s.sock" && echo "socket still present (investigate)" || echo "socket removed"
test -s "$D/ready" && echo "ready file remains (expected; not proof of liveness)"

# 2. live listener on the same path -> exit 1 (leave PID1 running for step 3)
"$BIN" --socket "$D/s.sock" --ready-file "$D/ready" >"$D/second.log" 2>&1 &
PID1=$!
sleep 0.3
"$BIN" --socket "$D/s.sock" >"$D/conflict.log" 2>&1; echo "second exit=$? (expect 1)"
grep -o 'socket already in use[^"]*' "$D/conflict.log"

# 3. stale socket/ready after SIGKILL are replaced on restart
kill -KILL "$PID1" 2>/dev/null; wait "$PID1" 2>/dev/null
test -S "$D/s.sock" && echo "socket survived SIGKILL (expected stale)"
printf 'old ready\n' > "$D/ready"
"$BIN" --socket "$D/s.sock" --ready-file "$D/ready" >/dev/null 2>&1 &
PID2=$!
for i in $(seq 1 100); do [ -s "$D/ready" ] && break; sleep 0.02; done
cat "$D/ready"                      # new path, not "old ready"
req '{"jsonrpc":"2.0","id":1,"method":"health","params":{}}' s | jq -r '.result.status'
kill -TERM "$PID2" 2>/dev/null; wait "$PID2" 2>/dev/null

# 4. non-loopback TCP without token -> exit 2
"$BIN" --tcp 0.0.0.0:19002 >/dev/null 2>&1; echo "exit=$? (expect 2)"

# 5. token auth positive/negative
printf 'test-token-example\n' > "$D/token"; chmod 600 "$D/token"
"$BIN" --socket "$D/a.sock" --auth-token-file "$D/token" >/dev/null 2>&1 &
PID3=$!
sleep 0.3
req '{"jsonrpc":"2.0","id":1,"method":"health","params":{}}' a | jq -c '.error.code'                 # -32001
req '{"jsonrpc":"2.0","id":2,"method":"health","params":{"auth":"test-token-example"}}' a | jq -r '.result.status'  # ok
kill -TERM "$PID3" 2>/dev/null; wait "$PID3" 2>/dev/null
```

Note: `nc -U -q1` is OpenBSD netcat. With traditional netcat, use
`socat - UNIX-CONNECT:$D/s.sock` or a small Python/Unix-socket client (the
section 5.2 Python probe works for both transports). `-q1` caps how long `nc`
waits for the server to close after stdin EOF; the daemon keeps connections
open, so without a quit timeout the command can block for the read timeout.

Observed on the build at `f66f585` (37/37 assertions, non-root): ready content,
`0660` mode/owner, hello/health/metrics shapes, clean SIGTERM exit 0 with socket
unlink and ready file left in place, stale-socket replacement after SIGKILL,
exit 1 + `socket already in use` for a live listener, `-32001` with/without
token, token absent from logs, exit 2 for non-loopback-without-token and for
invalid modes/conflicting transports, and graceful drain timeout exiting 0 after
the configured drain window with a warning and socket removal.

### 5.4 Upgrade/rollback rehearsal (recommended before production)

On a scratch host or VM with the same layout: install, run the smoke tests,
upgrade to a second binary (or the same version built from the next commit),
exercise rollback, then uninstall. Record: stop/start timings, whether the ready
file reappears, health result, log errors, and the core's behavior during the
outage (the core must tolerate the daemon restarting / falling back to
`ggml-rpc` per `docs/DEPLOYMENT.md`).

---

## 6. Operating: restart, logs, metrics, sizing

### 6.1 Restart

```sh
sudo systemctl restart mohawk-fabric-afxd.service
journalctl -u mohawk-fabric-afxd.service -f
```

There is no reload and no hot upgrade; restart is the supported operation.
Existing connections close when the process exits; clients should reconnect and
retry idempotent requests. On SIGTERM the daemon drains for up to
`--graceful-timeout-ms` (default 5 s) and exits 0; `TimeoutStopSec=15` gives
systemd margin. If drain times out, the daemon logs `graceful drain timed out`
with `active_connections` and exits 0 after closing them — treat that as an
incident signal, not a clean drain.

### 6.2 Logs

- Logs are JSON lines on stderr (default `--log-format json`), e.g.
  `{"ts":...,"level":"info","msg":"listening","data":{"target":"unix ..."}}`.
  Under systemd, journald captures stderr; `journalctl -u ... -o json` and
  `jq` work directly.
- Production default: `--log-level info --log-format json`. Use `debug` only
  transiently; it adds request/method/timing data and must not be left on with
  sensitive identifiers. Tokens and full request bodies are not logged at info;
  auth failures are generic. The token is never logged (verified: grep for the
  token value in the daemon log returned 0 in testing).
- Retention/limits are journald's responsibility (`SystemMaxUse`,
  `MaxRetentionSec`, `SystemMaxFileSize`) or your collector. The daemon writes
  no log files.
- Logs/ready files contain peer identifiers, addresses, methods, statuses and
  timings; treat them as operational metadata, not public artifacts.

### 6.3 Metrics/sizing

`metrics` reports `version`, `api_version`, `active_transport`, `auth`,
`uptime_secs`, `connections_accepted/active/closed/rejected`, `requests_total`,
`responses_ok/error`, `parse_errors`, `invalid_requests`, `oversized_frames`,
`timeouts`, `notifications`, `bytes_read/written`, and `pid`. Defaults:
max frame 1 MiB (max 64 MiB), max connections 256 (max 65536), read timeout
30 s, write timeout 10 s, graceful drain 5 s. Throughput/latency is not
benchmarked for production in Phase 1; loopback numbers are not production
numbers. Place behind a firewall/rate limiter; there is no built-in rate
limiting. Size `--max-connections` for core fan-out and raise
`LimitNOFILE`/systemd `LimitNOFILE` accordingly (unit sets 65536).

---

## 7. Upgrade and rollback

There is no in-place upgrade: stop, replace artifacts, start. Keep the previous
binary, unit, and token for rollback. The install script writes `.prev` copies
to `/var/backups/mohawk-fabric-afxd/` (binary, unit, token) before replacing.

### 7.1 Upgrade (root)

```sh
# 0. record current version/health and ensure backups exist
/usr/local/bin/mohawk-fabric-afxd --version
systemctl show mohawk-fabric-afxd.service -p ExecMainStatus -p ActiveState
ls -l /var/backups/mohawk-fabric-afxd/

# 1. stop gracefully and confirm the process exited (not just "stopping")
sudo systemctl stop mohawk-fabric-afxd.service
systemctl show mohawk-fabric-afxd.service -p ActiveState -p ExecMainStatus
# expect: inactive/dead and ExecMainStatus=0 for a clean drain

# 2. install the new binary (keep .prev), new token only if rotating, new unit
sudo install -m 0755 -o root -g root /path/to/new-binary /usr/local/bin/mohawk-fabric-afxd.new
sudo mv -f /usr/local/bin/mohawk-fabric-afxd.new /usr/local/bin/mohawk-fabric-afxd
# if rotating the token: install 0400 root:root to /etc/mohawk-fabric-afxd/token
# (coordinate client rotation; see section 9)

# 3. validate and start
sudo systemd-analyze verify /etc/systemd/system/mohawk-fabric-afxd.service
sudo systemctl daemon-reload
sudo systemctl restart mohawk-fabric-afxd.service

# 4. verify readiness and health; watch logs
for i in $(seq 1 150); do [ -s /run/mohawk-fabric-afxd/ready ] && break; sleep 0.1; done
cat /run/mohawk-fabric-afxd/ready
systemctl is-active mohawk-fabric-afxd.service
journalctl -u mohawk-fabric-afxd.service -n 100 --no-pager -o cat
# run the section 5.2 health probe; check metrics counters reset (uptime,
# requests_total) and that the core reconnects / falls back cleanly
```

Roll back immediately if: the unit fails to start (exit 1/2 in the journal), the
ready file does not appear within ~15 s, `health` fails, error/timeout counters
rise without a corresponding core change, or the core regresses.

### 7.2 Rollback (root)

```sh
sudo systemctl stop mohawk-fabric-afxd.service
# restore the previous artifacts (the script's .prev files, or your own backups)
sudo install -m 0755 -o root -g root \
  /var/backups/mohawk-fabric-afxd/mohawk-fabric-afxd.prev /usr/local/bin/mohawk-fabric-afxd
sudo install -m 0644 -o root -g root \
  /var/backups/mohawk-fabric-afxd/mohawk-fabric-afxd.service.prev \
  /etc/systemd/system/mohawk-fabric-afxd.service
# only if the token was rolled back too:
sudo install -m 0400 -o root -g root \
  /var/backups/mohawk-fabric-afxd/token.prev /etc/mohawk-fabric-afxd/token
sudo systemctl daemon-reload
sudo systemctl start mohawk-fabric-afxd.service
# re-run section 5.2 checks; confirm the core reconnects
```

If the new token was already distributed to clients, restoring the old token
only helps if clients still present it; otherwise rotate clients to the new
token (or the restored one) consistently. Do not leave the daemon running with a
token that no client accepts. If a token changed and rollback is urgent, prefer
restoring the old token and pausing client rotation, then complete rotation after
stability.

Two instances on one socket path is not a rollout strategy: the second exits 1.
Use a distinct socket path and switch the core if you must run both.

---

## 8. Uninstall (root)

```sh
sudo systemctl stop mohawk-fabric-afxd.service
sudo systemctl disable mohawk-fabric-afxd.service
sudo rm -f /etc/systemd/system/mohawk-fabric-afxd.service
sudo systemctl daemon-reload

# confirm no process still holds the socket/path before deleting data
ss -xlp | grep mohawk-fabric-afxd || true
fuser /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock 2>/dev/null || true

sudo rm -f /usr/local/bin/mohawk-fabric-afxd /usr/local/bin/mohawk-fabric-afxd.prev
sudo rm -f /etc/mohawk-fabric-afxd/token /etc/mohawk-fabric-afxd/token.new
sudo rmdir /etc/mohawk-fabric-afxd 2>/dev/null || true
sudo rm -f /run/mohawk-fabric-afxd/ready /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock
sudo rmdir /run/mohawk-fabric-afxd 2>/dev/null || true
sudo rm -rf /var/backups/mohawk-fabric-afxd

# only if no other service uses the account:
# sudo userdel afxd; sudo groupdel afxd

# update client configuration: point the core back at ggml-rpc/its default
# transport, then verify the core is healthy and the fallback path works.
```

`RuntimeDirectory` is normally removed with the unit; if
`RuntimeDirectoryPreserve=yes` was used, remove `/run/mohawk-fabric-afxd`
manually after confirming no live server. Do not remove the user/group while
files or the core still reference them. Verify the core's health and that it did
not retain a stale transport/token configuration.

---

## 9. Stale sockets, runtime dir, ready-file semantics

Observed behavior of the build (and implemented in `src/transport.rs`):

- **Stale socket is replaced on startup.** If bind returns `EADDRINUSE` and a
  connect probe fails, the daemon unlinks the path and rebinds. Verified: after
  `SIGKILL`, the socket file remained, and a restart removed it, rebound, and
  rewrote the ready file; `health` succeeded.
- **Live listener = exit 1.** If the connect probe succeeds, the daemon refuses
  and logs `socket already in use: <path>`, exiting 1. Verified with a second
  instance on the same path.
- **Clean shutdown unlinks the socket** it owns, even if the drain window
  expires (exit 0, warning logged). Verified.
- **The ready file is never removed** on exit (clean or otherwise). A stale ready
  file can therefore outlive the process; its content may also be from an old
  instance (`tcp :0` ports, old paths). Treat readiness as "probe `health`", not
  "file exists". Verified: after clean SIGTERM the ready file remained.
- **`RuntimeDirectory`** is removed when the unit stops by default
  (`RuntimeDirectoryPreserve=no`); with `yes`, leftovers persist and must be
  inspected before reuse. The socket/ready live inside it in the recommended unit.
- Inspection:

```sh
ss -xlp | grep mohawk-fabric-afxd        # which process holds the socket
fuser /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock
ls -l /run/mohawk-fabric-afxd/
```

- Remove a socket manually only after stopping the server and confirming it is
  stale (no listener/process). If the daemon cannot unlink it (permissions), fix
  ownership/mode or use a fresh path; do not blindly `rm` a path that might be
  live. The plugin creates the parent directory if needed but runs as `afxd`, so
  a root-owned parent will fail with exit 1.

---

## 10. Sandboxing: what the unit grants and denies

Generated-unit directives (all present in the recommended unit; the repo skeleton
has most but not all):

| Directive | Effect | Caveats / notes |
| --- | --- | --- |
| `NoNewPrivileges=yes` | No new privileges/setuid helpers | Correct for a token-reading, no-capability daemon |
| `ProtectSystem=strict` | Entire hierarchy read-only except `/dev`, `/proc`, `/sys` (and API subtrees) | `/etc` is read-only; reading the token/credential is fine. Writes must be under `RuntimeDirectory` or explicit `ReadWritePaths`; systemd documents that `RuntimeDirectory=`/`StateDirectory=`-style directories are excluded from `ProtectSystem=`, but confirm the ready-file write on the host. If you move the ready/socket outside `/run/mohawk-fabric-afxd`, add `ReadWritePaths=` and fix ownership |
| `ProtectHome=yes` | `/home`, `/root`, `/run/user` inaccessible | Fine; the daemon does not need home files |
| `PrivateTmp=yes` | Private `/tmp` and `/var/tmp` | Do not put a shared socket in `/tmp`; the recommended unit uses `/run` |
| `PrivateDevices=yes` | Private `/dev` (minimal pseudo-devices) | Fine for IPC. AF_XDP would need host device/kernel access — out of scope and not granted |
| `ProtectKernelTunables/Modules/ControlGroups=yes` | Read-only/protected kernel tunables, modules, cgroup FS | Fine; no kernel access needed |
| `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6` | Only those sockets | Includes AF_UNIX for the socket, AF_INET/6 for TCP/loopback and DNS if resolving names. Adding other families is unnecessary for v0.2.0 |
| `RestrictNamespaces=yes` | No namespace creation | Fine |
| `LockPersonality=yes` | No personality changes | Fine |
| `CapabilityBoundingSet=` (empty) | No capabilities | Correct for v0.2.0. The AF_XDP datapath may need caps/networking; that is a future least-privilege design, not a reason to grant now |
| `AmbientCapabilities=` (empty) | No ambient caps | Consistent with the above |
| `Type=exec` | Wait for exec/fail fast | Use `simple` if you prefer; neither is `notify` |
| `Restart=on-failure`, `RestartSec=2` | Restart on non-zero/exit by signal | Config errors (exit 2) will retry until systemd's start limit (default 5 in 10 s) then enter failed; check the journal rather than letting it loop forever |
| `TimeoutStopSec=15`, `KillSignal=SIGTERM` | Graceful stop window | Must exceed `--graceful-timeout-ms`; 15 s > 5 s default |
| `LimitNOFILE=65536` | File-descriptor limit | Match `--max-connections`/ulimit needs |

Sandboxing is static here: `systemd-analyze verify` checks syntax/known
directives, not enforcement. Confirm on the target host with
`systemd-analyze security mohawk-fabric-afxd.service` (requires the unit
installed/loaded, root) and by testing the real core→plugin path, including a
core running as a different user/group. If the core is outside the unit's
sandbox and cannot reach `/run/mohawk-fabric-afxd` or the `0660` socket, adjust
directory/socket group membership — not the daemon's sandbox.

Optional drop-ins (consider only after measurement):

```ini
# /etc/systemd/system/mohawk-fabric-afxd.service.d/limits.conf
[Service]
MemoryMax=1G
TasksMax=1024
```

Do not set `MemoryMax` below what `--max-connections`/frame limits require; the
daemon uses a thread per connection and 1 MiB max frames.

---

## 11. Static vs real-host evidence

### 11.1 What was executed in preparation (no root, no systemd)

| Check | Command | Result |
| --- | --- | --- |
| Build/test gate | `make verify` on `f66f585` | exit 0; 49/49 conformance + 2/2 IPC passed |
| Non-root behavior suite | scratch harness, real release binary | 37/37 assertions passed (see below) |
| Ready/socket/mode | `--socket`/`--ready-file` in temp dir | `unix <path>`; mode `0660`; owner = invoker |
| Clean shutdown | `SIGTERM` | exit 0; socket unlinked; ready file left in place |
| Crash/stale | `SIGKILL`, restart | stale socket replaced; stale ready overwritten; `health` ok |
| Live conflict | second instance, same path | exit 1; `socket already in use: <path>` |
| Auth | token file, with/without token | with token ok; without token `-32001`; token not in logs |
| TCP | loopback ready line, ping with/without token | ready `tcp 127.0.0.1:port`; pong with token; `-32001` without |
| Non-loopback guard | `--tcp 0.0.0.0:PORT` without token | exit 2; exact refusal message |
| Validation/exit codes | `--socket-mode 0999`, socket+tcp, unknown flag, `--version`, `--help` | exit 2/2/2/0/0 as documented; version `0.2.0` |
| Graceful drain | live connection + `--graceful-timeout-ms 500` | exit 0 after the drain window; `graceful drain timed out` warning; socket removed |
| Logging | parse every stderr line with `jq` | valid JSON lines (`ts`,`level`,`msg`,`data`); no token |
| Unit static verify | repo unit on this host | exit 1 only because `/usr/local/bin/mohawk-fabric-afxd` is not installed on this build host ("not executable"); no syntax errors |
| Unit static verify | temp unit, built binary, `User=ryan` | exit 0 |
| Unit static verify | generated unit, built binary, `User=ryan`, credential source present | exit 0 |
| Unit static verify | `User=afxd` (nonexistent here) | exit 0 — verify does not check user existence |
| Script syntax/style | `bash -n`, `shellcheck 0.12.0.1` | clean (exit 0) |
| Script dry-run | non-root, default mode | exit 0; printed sudo commands; `/etc/systemd/system/...`, `/usr/local/bin/...`, `/etc/mohawk-fabric-afxd/token` all still absent |
| Script guards | `--apply` as non-root; missing binary | exit 2 (root required) / exit 1 (missing binary) |
| Script apply flow | sandboxed copy: paths redirected, `sudo`/`systemctl` shims, ownership relaxed, real `install`/`systemd-analyze verify` | exit 0: binary `0755`, unit `0644`, token `0400`, `.prev` backups, `daemon-reload`/`enable`/`start` (or `restart` when active) |

The sandboxed apply test is a **logic** test: it did not use real root, real
`useradd`/`groupadd`, real systemd, or real sandbox enforcement. Those remain
real-host steps.

### 11.2 What requires a real host (not executed here)

| Step | Why not | How to confirm |
| --- | --- | --- |
| Create `afxd` user/group | no root/sudo in this session | `id afxd`, `getent group afxd` |
| Install binary/token/unit under `/usr/local/bin`, `/etc`, `/etc/systemd/system` | no root; also policy changes | `ls -l`, `systemd-analyze verify` after install |
| `systemctl daemon-reload`/`enable`/`start`/`restart` | no systemd manager access/unprivileged | `systemctl is-active/is-enabled`, `status`, journal |
| Sandbox enforcement (`ProtectSystem`, `PrivateTmp`, `PrivateDevices`, capability empty, etc.) | needs a real unit start; `systemd-analyze verify` is static only | `systemd-analyze security`, `systemctl status`, negative tests (write outside allowed paths, `/dev` access) |
| journald integration/routing | needs the service under systemd | `journalctl -u ...`, JSON fields, retention settings |
| Token rotation and client coordination | no real token/client topology | rotate on staging, verify old/new behavior, core reconnection |
| Upgrade/rollback on a host | no root/instance | rehearse on staging; measure downtime and health |
| Uninstall cleanup | no root/instance | stop/disable/remove, verify core fallback and no stale files |
| `systemd-analyze security` | needs the unit loaded (root) | run after install; review exposure score/observations |
| Boot ordering/`.wants` links, start-limit behavior | needs boot/real manager | `systemctl list-dependencies`, `systemctl show -p StartLimit*`, reboot test |
| AF_XDP datapath | not implemented | out of scope; future design |

### 11.3 Known static-verification gotchas

- The repo unit's `ExecStart` points at `/usr/local/bin/mohawk-fabric-afxd`;
  `systemd-analyze verify` exits 1 on a machine where that file is not installed.
  That is expected before install, not a unit syntax error. Verify after
  installing, or use a temp unit with the built binary.
- `systemd-analyze verify` does not check that `User=`/`Group=` exist; create the
  account first (the install script does).
- A unit with `LoadCredential` verifies only when the credential source exists;
  the install script stages the unit after installing the token.
- `systemd-analyze security` needs a loaded unit; it is not a substitute for a
  live sandbox test.

---

## 12. Risks, skips, and open items

1. **No AF_XDP datapath** — non-goal for Phase 1. Do not size network/device
   requirements or expect zero-copy/throughput claims from this deployment.
2. **No systemd/host execution** — the install/start/upgrade/rollback/uninstall
   steps were not executed against a real systemd host in preparation. They are
   written to be deterministic and were dry-run/sandbox-tested, but a host
   rehearsal (Section 5.4) is required before production.
3. **No root** — user/group creation, file ownership, enabling, and starting
   could not be performed here; the runbook gives the exact root commands.
4. **Sandbox behavior not enforced/tested** — directives are static and consistent
   with the documented hardening, but runtime effects (read-only `/etc`,
   private `/tmp`, empty capability set, `PrivateDevices`) need a host check,
   especially with the real core and any custom paths.
5. **No TLS/mTLS** — non-loopback TCP is plaintext with token auth. Use private
   networking or a tunnel/mTLS in front; do not expose the daemon directly.
6. **Token rotation is operationally coupled** — the daemon reads the token at
   startup and has no reload; rotating requires a restart and client coordination.
   The runbook documents the ordering but does not automate client rotation.
7. **No rate limiting/queueing** — a slow or pathological core can consume
   connections/threads; use `--max-connections`, external limits, and monitoring.
8. **Ready file is not removed** — automation that treats its presence as health
   can route to a dead instance; always probe `health`.
9. **Start-limit loops on config errors** — `Restart=on-failure` plus exit 2 will
   retry until the start limit; alert on `failed` units and check the journal
   rather than assuming a crash.
10. **Release supply chain** — no signed artifact/SBOM/tag yet; provenance is the
    commit + `Cargo.lock` + sha256 until pre-tag gates are met.
11. **Script apply mode not executed as root** — the apply branch was exercised
    in a sandbox with redirected paths/shims; real `useradd`, `install -o root`,
    and systemd operations need the host run.

Open items for the PR: confirm the core unit name used in `Before=`; decide
whether to ship the hardened unit as a file (currently generated by the script
and shown in Appendix A); add host-rehearsal results; and, when available, attach
SBOM/signature/checksum evidence.

---

## Appendix A — Generated unit (install script output)

```ini
[Unit]
Description=Mohawk Fabric AF_XDP plugin daemon
After=network.target
Before=mohawk-fabric-core.service

[Service]
Type=exec
User=afxd
Group=afxd
RuntimeDirectory=mohawk-fabric-afxd
RuntimeDirectoryMode=0750
RuntimeDirectoryPreserve=no
ExecStart=/usr/local/bin/mohawk-fabric-afxd --socket /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock --socket-mode 0660 --auth-token-file %d/afxd-token --ready-file /run/mohawk-fabric-afxd/ready --log-level info --log-format json
LoadCredential=afxd-token:/etc/mohawk-fabric-afxd/token
Restart=on-failure
RestartSec=2
TimeoutStopSec=15
KillSignal=SIGTERM
LimitNOFILE=65536

NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
RestrictNamespaces=yes
LockPersonality=yes
CapabilityBoundingSet=
AmbientCapabilities=

[Install]
WantedBy=multi-user.target
```

`deploy/install-afxd.sh --print-unit` prints this (with overrides for
`--user/--group/--socket/--log-level`). `--socket` must be under `/run/<name>/`;
the script derives `RuntimeDirectory` and the ready-file path from its directory.

## Appendix B — Exact root commands (copy-paste)

Install (after Sections 3.1–3.4):

```sh
cd /path/to/repo
sudo ./deploy/install-afxd.sh --apply \
  --binary /path/to/target/release/mohawk-fabric-afxd \
  --token /etc/mohawk-fabric-afxd/token
```

Manual equivalent (the steps the script performs):

```sh
set -euo pipefail
# 1. account
getent group afxd >/dev/null || sudo groupadd --system afxd
getent passwd afxd >/dev/null || sudo useradd --system --gid afxd \
  --no-create-home --shell /usr/sbin/nologin afxd

# 2. binary (keep a rollback copy)
sudo install -d -m 0755 /usr/local/bin /var/backups/mohawk-fabric-afxd
[ -f /usr/local/bin/mohawk-fabric-afxd ] && \
  sudo cp -a /usr/local/bin/mohawk-fabric-afxd /var/backups/mohawk-fabric-afxd/mohawk-fabric-afxd.prev
sudo install -m 0755 -o root -g root \
  /path/to/target/release/mohawk-fabric-afxd /usr/local/bin/mohawk-fabric-afxd

# 3. token (0400 root:root; LoadCredential is read by PID 1)
sudo install -d -o root -g root -m 0750 /etc/mohawk-fabric-afxd
[ -f /etc/mohawk-fabric-afxd/token ] && \
  sudo cp -a /etc/mohawk-fabric-afxd/token /var/backups/mohawk-fabric-afxd/token.prev
sudo install -m 0400 -o root -g root /path/to/token /etc/mohawk-fabric-afxd/token

# 4. unit (generate, verify, install; back up the old unit)
./deploy/install-afxd.sh --print-unit > /tmp/mohawk-fabric-afxd.service.stage   # no sudo needed for printing
sudo systemd-analyze verify /tmp/mohawk-fabric-afxd.service.stage
[ -f /etc/systemd/system/mohawk-fabric-afxd.service ] && \
  sudo cp -a /etc/systemd/system/mohawk-fabric-afxd.service \
  /var/backups/mohawk-fabric-afxd/mohawk-fabric-afxd.service.prev
sudo install -m 0644 -o root -g root \
  /tmp/mohawk-fabric-afxd.service.stage /etc/systemd/system/mohawk-fabric-afxd.service

# 5. start/enable and verify
sudo systemctl daemon-reload
sudo systemctl enable mohawk-fabric-afxd.service
sudo systemctl restart mohawk-fabric-afxd.service   # or start if not active
sleep 1
systemctl is-active mohawk-fabric-afxd.service
cat /run/mohawk-fabric-afxd/ready
stat -c '%a %U:%G %n' /run/mohawk-fabric-afxd /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock
journalctl -u mohawk-fabric-afxd.service -n 100 --no-pager -o cat
# then run the section 5.2 health probe
```

Verify (any time):

```sh
systemctl is-enabled mohawk-fabric-afxd.service && systemctl is-active mohawk-fabric-afxd.service
systemctl show mohawk-fabric-afxd.service -p ExecMainStatus -p ActiveState -p SubState
cat /run/mohawk-fabric-afxd/ready
stat -c '%a %U:%G %n' /run/mohawk-fabric-afxd /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock
journalctl -u mohawk-fabric-afxd.service -o json | jq -c 'select(.level=="error" or .level=="warn")'
# plus the section 5.2 health probe
```

Upgrade: follow Section 7.1 (stop, keep `.prev`, install, `daemon-reload`,
`restart`, verify; roll back with 7.2 if unhealthy). Rollback: follow 7.2.
Uninstall: follow Section 8.

## Appendix C — Troubleshooting quick reference

| Symptom | Likely cause | Action |
| --- | --- | --- |
| Exit 2 at startup | `--socket` + `--tcp`; non-loopback TCP without token; invalid `--socket-mode` (>0777/non-octal); unreadable/empty token file; unknown flag | Fix flags; one transport; add a token for non-loopback; use octal `0660`; check the token path/permissions |
| Exit 1 at startup | Bind failure (permission/inuse), live listener, ready-file write failure, non-writable parent under `ProtectSystem=strict` | Check path/port; stop the other server; fix directory ownership/mode; check `ReadWritePaths`/runtime dir; journal shows the bind/write error |
| Second instance exit 1 | Live listener on the path | Stop the old instance; do not run two on one path |
| `Permission denied` connecting | Socket `0660` group or directory `0750` does not include the core | Add the core user to `afxd` (or use a shared group); check directory execute/search and the exact path |
| `Connection refused` | Not listening, wrong path/port, stale socket, crash | Check ready/logs/process; start the service; stale sockets are replaced on startup |
| `-32001` on every request | Auth disabled but token sent, token mismatch, wrong token file/env, old token after rotation | Verify config/token; when auth is off, do not send `params.auth`; rotate/coordinate |
| Timeouts/`timeouts` rising | Idle clients, slow readers/writers, low timeouts, overload, max connections | Align client timeouts; raise limits cautiously; check load/`max-connections` |
| `-32600`/close on large requests | Frame over `--max-frame-bytes` | Raise the limit if legitimate, otherwise fix the client/frame size |
| Ready file missing/stale | Startup failure, crash, or cleanup not guaranteed | Check logs/exit status; start the service; probe `health`; do not trust the file alone |
| `--tcp :0` port unknown | Ready file/log not read | Read the ready file/logs; for fixed deployments use a concrete port (note `:0` binds `0.0.0.0` and needs a token) |
| Logs not visible | Outside systemd/journald, stderr redirected elsewhere | Capture stderr; use `journalctl -u`; check log level/format |
| Unit fails after install | Missing binary, unreadable credential source, bad unit syntax | `systemctl status`/`journalctl`; `systemd-analyze verify`; check `/usr/local/bin` and `/etc/mohawk-fabric-afxd/token` |
| Restart loop | Config error (exit 2) or repeated crashes | Check `ExecMainStatus`/journal; fix the cause; systemd's start limit will leave it failed |

---

## Commit

- Branch: `phase2/deploy-runbook`, based on `f66f585`.
- Files: `deploy/RUNBOOK.md`, `deploy/install-afxd.sh` (executable).
- Commit author: Ryan Williams <221235059+rwilliamspbg-ops@users.noreply.github.com>.
- No push; no changes to the main tree; no systemd/system changes executed.
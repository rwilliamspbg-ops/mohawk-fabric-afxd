#!/usr/bin/env bash
#
# install-afxd.sh - install mohawk-fabric-afxd 0.2.0 as a systemd service.
#
# SAFETY CONTRACT
#   * Default is --dry-run: every step is printed, nothing is executed.
#   * --apply performs real changes and requires root (EUID 0).
#   * The script never reads or prints token contents; it only copies the token
#     file and records its path. Never pass a token as an argument.
#   * No systemd/system changes happen with --dry-run, and --apply refuses to
#     run as non-root.
#
# USAGE
#   ./install-afxd.sh [--dry-run|--apply] [options]
#   ./install-afxd.sh --print-unit
#
# OPTIONS
#   --binary PATH        Built release binary (default: ./target/release/mohawk-fabric-afxd)
#   --user NAME          Service account (default: afxd)
#   --group NAME         Service group (default: afxd)
#   --socket PATH        Unix socket path under /run/<name>/ (default:
#                       /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock)
#   --token PATH         Token file to install (default: /etc/mohawk-fabric-afxd/token)
#   --log-level LEVEL    error|warn|info|debug (default: info)
#   --print-unit         Print the generated unit and exit (no changes)
#   -h, --help           Show this help
#
# The generated unit uses LoadCredential= so the token is not exposed through
# the unit file, the environment, or `systemctl show`.

set -euo pipefail

SERVICE_NAME="mohawk-fabric-afxd.service"
BINARY_PATH="/usr/local/bin/mohawk-fabric-afxd"
RUNTIME_DIR_NAME="mohawk-fabric-afxd"
RUNTIME_DIR="/run/${RUNTIME_DIR_NAME}"
SOCKET_PATH="${RUNTIME_DIR}/mohawk-fabric-afxd.sock"
READY_PATH="${RUNTIME_DIR}/ready"
TOKEN_DIR="/etc/mohawk-fabric-afxd"
TOKEN_DST="${TOKEN_DIR}/token"
UNIT_PATH="/etc/systemd/system/${SERVICE_NAME}"
BACKUP_DIR="/var/backups/mohawk-fabric-afxd"

BINARY_SRC="./target/release/mohawk-fabric-afxd"
TOKEN_SRC="${TOKEN_DST}"
USER_NAME="afxd"
GROUP_NAME="afxd"
LOG_LEVEL="info"
APPLY=0
PRINT_UNIT=0
SCRIPT_PATH="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/$(basename -- "${BASH_SOURCE[0]}")"

say()  { printf '\n== %s ==\n' "$*"; }
note() { printf '   %s\n' "$*"; }
warn() { printf 'WARNING: %s\n' "$*" >&2; }

usage() {
  cat <<'USAGE'
install-afxd.sh - install mohawk-fabric-afxd 0.2.0 as a systemd service.

Default is --dry-run: prints every command and changes nothing.
--apply performs real changes and requires root.

Options:
  --binary PATH     Built release binary (default: ./target/release/mohawk-fabric-afxd)
  --user NAME       Service account (default: afxd)
  --group NAME      Service group (default: afxd)
  --socket PATH     Unix socket path under /run/<name>/ (default:
                    /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock)
  --token PATH      Token file to install (default: /etc/mohawk-fabric-afxd/token)
  --log-level LEVEL error|warn|info|debug (default: info)
  --print-unit      Print the generated unit and exit (no changes)
  -h, --help        Show this help

The generated unit uses LoadCredential= so the token is not exposed through
the unit file, the environment, or `systemctl show`.
USAGE
}

need_arg() {
  if [ "$#" -lt 2 ] || [ -z "${2:-}" ]; then
    printf 'error: %s requires a value\n' "$1" >&2
    exit 2
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --apply) APPLY=1; shift ;;
    --dry-run) APPLY=0; shift ;;
    --binary) need_arg "$1" "${2:-}"; BINARY_SRC="$2"; shift 2 ;;
    --user) need_arg "$1" "${2:-}"; USER_NAME="$2"; shift 2 ;;
    --group) need_arg "$1" "${2:-}"; GROUP_NAME="$2"; shift 2 ;;
    --socket)
      need_arg "$1" "${2:-}"
      SOCKET_PATH="$2"
      RUNTIME_DIR="$(dirname "$SOCKET_PATH")"
      RUNTIME_DIR_NAME="$(basename "$RUNTIME_DIR")"
      READY_PATH="${RUNTIME_DIR}/ready"
      shift 2
      ;;
    --token) need_arg "$1" "${2:-}"; TOKEN_SRC="$2"; shift 2 ;;
    --log-level) need_arg "$1" "${2:-}"; LOG_LEVEL="$2"; shift 2 ;;
    --print-unit) PRINT_UNIT=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) printf 'error: unknown option: %s\n' "$1" >&2; exit 2 ;;
  esac
done

case "$LOG_LEVEL" in
  error|warn|info|debug) ;;
  *) printf 'error: --log-level must be one of error, warn, info, debug\n' >&2; exit 2 ;;
esac

# Emit the unit that would be installed. The token is referenced through
# LoadCredential, so its contents never appear in the unit or its logs.
emit_unit() {
  cat <<UNIT
[Unit]
Description=Mohawk Fabric AF_XDP plugin daemon
After=network.target
Before=mohawk-fabric-core.service

[Service]
Type=exec
User=${USER_NAME}
Group=${GROUP_NAME}
RuntimeDirectory=${RUNTIME_DIR_NAME}
RuntimeDirectoryMode=0750
RuntimeDirectoryPreserve=no
ExecStart=${BINARY_PATH} --socket ${SOCKET_PATH} --socket-mode 0660 --auth-token-file %d/afxd-token --ready-file ${READY_PATH} --log-level ${LOG_LEVEL} --log-format json
LoadCredential=afxd-token:${TOKEN_DST}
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
UNIT
}

if [ "$PRINT_UNIT" -eq 1 ]; then
  emit_unit
  exit 0
fi

PRIV=0
if [ "$(id -u)" -eq 0 ]; then PRIV=1; fi

if [ "$APPLY" -eq 1 ] && [ "$PRIV" -ne 1 ]; then
  printf 'error: --apply requires root; re-run with sudo (or use the default --dry-run)\n' >&2
  exit 2
fi


run_sh() {
  # Run or print a shell snippet; %q keeps the printed form copy-pasteable.
  local snippet="$1"
  if [ "$APPLY" -eq 1 ]; then
    printf '   +'
    if [ "$PRIV" -eq 0 ]; then printf ' sudo'; fi
    printf ' sh -c %q
' "$snippet"
    if [ "$PRIV" -eq 1 ]; then sudo -- sh -c "$snippet"; else sh -c "$snippet"; fi
  else
    # Snippets contain no single quotes, so the printed form is copy-pasteable.
    printf "   [dry-run] sh -c '%s'\n" "$snippet"
  fi
}

run() {
  if [ "$APPLY" -eq 1 ]; then
    printf '   +'
    if [ "$PRIV" -eq 0 ]; then printf ' sudo'; fi
    printf ' %s\n' "$*"
    if [ "$PRIV" -eq 1 ]; then sudo -- "$@"; else "$@"; fi
  else
    printf '   [dry-run]'
    if [ "$PRIV" -eq 0 ]; then printf ' sudo'; fi
    printf ' %s\n' "$*"
  fi
}

# ---------------------------------------------------------------------------
# Preflight: read-only, runs in both modes.
# ---------------------------------------------------------------------------
say "Preflight"
if [ ! -x "$BINARY_SRC" ]; then
  printf 'error: binary not found or not executable: %s\n' "$BINARY_SRC" >&2
  printf '       build it with: cargo build --release --locked\n' >&2
  printf '       or pass --binary /path/to/mohawk-fabric-afxd\n' >&2
  exit 1
fi
note "binary: $BINARY_SRC"
"$BINARY_SRC" --version || true
if ! command -v systemctl >/dev/null 2>&1; then
  printf 'error: systemctl not found; this script targets systemd hosts\n' >&2
  exit 1
fi
if [ ! -e "$TOKEN_SRC" ]; then
  printf 'error: token file not found: %s\n' "$TOKEN_SRC" >&2
  printf '       create it first (see RUNBOOK.md section 3); the script never prints token contents\n' >&2
  exit 1
fi
if [ ! -s "$TOKEN_SRC" ]; then
  printf 'error: token file is empty: %s\n' "$TOKEN_SRC" >&2
  exit 1
fi
if [ "$PRIV" -eq 0 ] && [ ! -r "$TOKEN_SRC" ]; then
  warn "token file is not readable by $(id -un); --apply as root will still work"
fi
note "token source: $TOKEN_SRC -> $TOKEN_DST (contents not read or printed)"
if id -u "$USER_NAME" >/dev/null 2>&1; then
  note "user $USER_NAME already exists"
else
  note "user $USER_NAME will be created"
fi
if getent group "$GROUP_NAME" >/dev/null 2>&1; then
  note "group $GROUP_NAME already exists"
else
  note "group $GROUP_NAME will be created"
fi

# ---------------------------------------------------------------------------
# Dry run: print the plan, change nothing.
# ---------------------------------------------------------------------------
if [ "$APPLY" -eq 0 ]; then
  say "Plan (dry run - no changes)"
  note "1. create the system group/user when absent"
  run groupadd --system "$GROUP_NAME"
  run useradd --system --gid "$GROUP_NAME" --no-create-home --shell /usr/sbin/nologin "$USER_NAME"
  note "2. back up and install the binary (0755 root:root); keep .prev for rollback"
  run install -d -m 0755 "$BACKUP_DIR"
  run install -d -m 0755 /usr/local/bin
  if [ -e "$BINARY_PATH" ]; then
    run cp -a "$BINARY_PATH" "${BACKUP_DIR}/mohawk-fabric-afxd.prev"
  fi
  run install -m 0755 -o root -g root "$BINARY_SRC" "$BINARY_PATH"
  note "3. install the token (0440 root:root, referenced through LoadCredential)"
  run install -d -o root -g root -m 0750 "$TOKEN_DIR"
  if [ -e "$TOKEN_DST" ]; then
    run cp -a "$TOKEN_DST" "${BACKUP_DIR}/token.prev"
  fi
  if [ "$TOKEN_SRC" = "$TOKEN_DST" ]; then
    run chown root:root "$TOKEN_DST"
    run chmod 0400 "$TOKEN_DST"
  else
    run install -m 0400 -o root -g root "$TOKEN_SRC" "${TOKEN_DST}.new"
    run mv -f "${TOKEN_DST}.new" "$TOKEN_DST"
  fi
  note "4. stage and verify the unit, then install it"
  run_sh "\"$SCRIPT_PATH\" --print-unit > /tmp/mohawk-fabric-afxd.service.stage"
  run systemd-analyze verify /tmp/mohawk-fabric-afxd.service.stage
  if [ -e "$UNIT_PATH" ]; then
    run cp -a "$UNIT_PATH" "${BACKUP_DIR}/mohawk-fabric-afxd.service.prev"
  fi
  run install -m 0644 -o root -g root /tmp/mohawk-fabric-afxd.service.stage "$UNIT_PATH"
  note "5. reload, enable, and start (restart if already active, else start)"
  run systemctl daemon-reload
  run systemctl enable "$SERVICE_NAME"
  note "   [apply] systemctl restart $SERVICE_NAME   # if already active"
  note "   [apply] systemctl start $SERVICE_NAME     # otherwise"
  note "6. wait for the ready file, then verify with the runbook health check"
  # Evaluated by the inner sh, so $() must not expand here.
  # shellcheck disable=SC2016
  run_sh 'for i in $(seq 1 100); do [ -s /run/mohawk-fabric-afxd/ready ] && [ -S /run/mohawk-fabric-afxd/mohawk-fabric-afxd.sock ] && break; sleep 0.1; done'
  run cat "$READY_PATH"
  run stat -c '%a %U:%G %n' "$SOCKET_PATH"
  note "7. the script does not probe with the token (it would need it on argv or"
  note "   in the script's memory); use the authenticated health check in RUNBOOK.md"
  note "8. rollback: stop, restore the .prev files in $BACKUP_DIR, reinstall,"
  note "   daemon-reload, start"
  exit 0
fi

# ---------------------------------------------------------------------------
# Apply: requires root (checked above).
# ---------------------------------------------------------------------------
say "Installing"
if ! getent group "$GROUP_NAME" >/dev/null 2>&1; then
  run groupadd --system "$GROUP_NAME"
fi
if ! id -u "$USER_NAME" >/dev/null 2>&1; then
  run useradd --system --gid "$GROUP_NAME" --no-create-home --shell /usr/sbin/nologin "$USER_NAME"
fi

run install -d -m 0755 "$BACKUP_DIR"
run install -d -m 0755 /usr/local/bin
if [ -e "$BINARY_PATH" ]; then
  run cp -a "$BINARY_PATH" "${BACKUP_DIR}/mohawk-fabric-afxd.prev"
fi
run install -m 0755 -o root -g root "$BINARY_SRC" "$BINARY_PATH"

run install -d -o root -g root -m 0750 "$TOKEN_DIR"
if [ -e "$TOKEN_DST" ]; then
  run cp -a "$TOKEN_DST" "${BACKUP_DIR}/token.prev"
fi
if [ "$TOKEN_SRC" = "$TOKEN_DST" ]; then
  # LoadCredential is read by PID 1, so 0400 root:root is sufficient and
  # keeps the service account from reading the source token directly.
  run chown root:root "$TOKEN_DST"
  run chmod 0400 "$TOKEN_DST"
else
  run install -m 0400 -o root -g root "$TOKEN_SRC" "${TOKEN_DST}.new"
  run mv -f "${TOKEN_DST}.new" "$TOKEN_DST"
fi

STAGE="$(mktemp --suffix=.service "/tmp/mohawk-fabric-afxd.XXXXXX")"
trap 'rm -f "$STAGE"' EXIT
emit_unit > "$STAGE"
run systemd-analyze verify "$STAGE"
if [ -e "$UNIT_PATH" ]; then
  run cp -a "$UNIT_PATH" "${BACKUP_DIR}/mohawk-fabric-afxd.service.prev"
fi
run install -m 0644 -o root -g root "$STAGE" "$UNIT_PATH"

run systemctl daemon-reload
run systemctl enable "$SERVICE_NAME"
if systemctl is-active --quiet "$SERVICE_NAME" 2>/dev/null; then
  run systemctl restart "$SERVICE_NAME"
else
  run systemctl start "$SERVICE_NAME"
fi

READY_OK=0
for _ in $(seq 1 100); do
  if [ -s "$READY_PATH" ] && [ -S "$SOCKET_PATH" ]; then READY_OK=1; break; fi
  sleep 0.1
done
if [ "$READY_OK" -eq 1 ]; then
  run cat "$READY_PATH"
  run stat -c '%a %U:%G %n' "$SOCKET_PATH"
  note "service is active and ready; run the health check from RUNBOOK.md section 8"
  note "the script does not probe with the token (keeps it out of argv and logs)"
else
  warn "ready file/socket did not appear; check: systemctl status $SERVICE_NAME and journalctl -u $SERVICE_NAME -n 100"
fi

note "rollback: systemctl stop $SERVICE_NAME; restore ${BACKUP_DIR}/mohawk-fabric-afxd.prev,"
note "        ${BACKUP_DIR}/mohawk-fabric-afxd.service.prev and ${BACKUP_DIR}/token.prev;"
note "        reinstall them, then: systemctl daemon-reload && systemctl start $SERVICE_NAME"
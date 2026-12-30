# Contributing

Thanks for helping harden the Mohawk Fabric AF_XDP plugin IPC scaffold. v0.2.0
is about the transport/IPC boundary; the AF_XDP datapath is not implemented, so
docs and code must not claim otherwise.

## Development setup

- Linux/Unix, Rust 1.82+ (the crate's `rust-version`), `cargo`, and `make`.
- Work on a branch (for example `phase1/<topic>`) and commit locally; open a
  pull/merge request when ready.
- Build/test:

```sh
make verify     # rustfmt check + clippy -D warnings + all tests
make lint       # rustfmt check + clippy -D warnings
cargo build --release --locked
```

`make verify` is the gate. Keep it green on the merged tree; do not disable
lints or skip tests to make a change pass.

## Ownership boundaries

Respect the workstream boundaries so parallel changes do not collide:

- **Docs:** `README.md`, `docs/**`, `CHANGELOG.md`, `SECURITY.md`,
  `CONTRIBUTING.md`.
- **Core:** `Cargo.toml`, `src/**`.
- **Packaging:** `Makefile`, `.github/**`, `deploy/**`, `Dockerfile`,
  `.dockerignore`.
- **Tests:** `tests/**`, `tools/**`.
- **AF_XDP design:** `docs/AF_XDP_DESIGN.md`, `bench/**`.

If a change needs a file outside your area, stop and report it instead of editing
it. Do not edit `Cargo.toml`, `src/**`, `tests/**`, `Makefile`, `.github/**`, or
`Dockerfile`/`deploy` from a docs-only change.

## Tests and manual checks

- Add/adjust unit and integration tests for framing, batches, notifications,
  `id`/`params` validation, API-version rejection, auth (on/off/missing/wrong),
  frame boundaries, max connections, timeouts, socket mode, both-flags exit 2,
  `--version`/`--help`, SIGTERM cleanup, stale/live sockets, ready files with
  `:0`, non-loopback-without-token exit 2, and pipelining.
- Use temp-directory/child-process drop guards so failures leave no artifacts.
- Avoid flaky timing assertions; the TCP latency regression should be a
  loopback sequential-ping check well under the old ~41 ms baseline, not a tight
  millisecond assertion.
- For docs-only changes, verify internal links and claims; do not fabricate test
  results. If you run commands, report the exact commands and observed results.

## Documentation standards

- Docs describe v0.2.0 per the Phase 1 implementation spec. Label claims as
  **verified**, **documented (spec)**, or **not implemented/unverified**; do not
  present planned behavior as working.
- Never claim AF_XDP works, mTLS is implemented, arm64 is built, or zero-copy is
  available unless the implementation and verification support it.
- Keep internal links valid (relative paths and anchors). Update `CHANGELOG.md`
  for behavior changes and `SECURITY.md`/`docs/SECURITY.md` for security-relevant
  changes.
- API contract changes: update `docs/API.md`, the relevant README sections, and
  the changelog; preserve the version-negotiation rules (missing = 1, 1 ok,
  anything else → `-32602`).
- Deployment changes: update `docs/DEPLOYMENT.md` (systemd, ready file, socket
  mode/group, logs, restart/upgrade/rollback, stale sockets, containers,
  operational limits) and any affected README migration notes.

## Commits and commits messages

- Clear, imperative commit messages that state the change and why (for example:
  `docs: specify JSON-RPC 2.0 auth and version negotiation`).
- Set the local git author to the project identity:
  `Ryan Williams <221235059+rwilliamspbg-ops@users.noreply.github.com>`.
- Do not push from the docs workstream without review/coordination; commits are
  local until a maintainer integrates them.

## Reporting issues and security reports

- Bugs: include the plugin version, OS/arch, transport (Unix/TCP) and bind
  address (redact secrets), config flags (redact tokens), request/response pairs
  (redact tokens), logs, and reproduction steps.
- Security vulnerabilities: report privately per [SECURITY.md](SECURITY.md); do
  not open a public issue or include exploitable details publicly.

## License

Contributions are licensed under the project's AGPL-3.0-or-later license; see
[LICENSE](LICENSE). By contributing, you agree that your contribution is covered
by that license.
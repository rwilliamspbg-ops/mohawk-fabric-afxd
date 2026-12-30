# Release Readiness — mohawk-fabric-afxd 0.2.0 (Phase 1 integration)

Date: 2026-12-30
Verdict: **candidate** for PR review / integration — not a tagged release
Scope: Phase 1 integration on `phase1/core`: core IPC hardening (v0.2.0), the
49-test conformance suite plus the 2-test IPC suite, packaging/CI/deploy
(Makefile, systemd unit, Dockerfile, release workflow, dependabot), docs
(API/SECURITY/DEPLOYMENT/ARCHITECTURE/CHANGELOG/README), and the AF_XDP
design + transport benchmark harness.

Excluded / non-goals: AF_XDP datapath implementation or throughput
(design and benchmark harness only, explicitly), production deployment or
systemd startup, SBOM/signing/tag/release assets, and any production
throughput/latency/WAN/full-model claim from loopback or scaffold runs.

## Claim boundary

| Claim | Status | Evidence class | Note |
| --- | --- | --- | --- |
| Default gate green on merged tree | verified | real tree | `make verify` exit 0: 49/49 conformance + 2/2 ipc |
| Max-capacity fix (active counter) | verified | real route | release binary: max-2 reject + close + new -> pong; persistent max-3 new-after-max -> pong |
| Real-route lifecycle + fail-closed negatives | verified | real artifact | Docker build/run; token pong, no token `-32001`; non-loopback no token exits 2 (conformance) |
| Packaging/build | verified | clean tree | `cargo fmt --check`, clippy `-D warnings`, `build --release --locked`, `package` clean; clean `cargo clean` rebuild |
| Latency / pipelining | harness + real route, loopback | real route | TCP p50 38 µs / p95 73 µs (first-sample max 49 ms); Unix pipelining 100/100 |
| systemd unit | documented/static | static verify | `systemd-analyze verify` exit 0 with the built binary; service not started |
| AF_XDP datapath/throughput | non-goal | documented | design + benchmark harness only; no datapath claim |
| SBOM / signing / tag / release assets | not included | unverified | pre-release scaffold; post-review gates |

## Evidence ledger

| Check | Command | Result | Evidence class | Notes |
| --- | --- | --- | --- | --- |
| Default gate | `make verify` | exit 0; 49 passed + 2 passed | real merged tree | Conformance + IPC; clean rebuild required (debug cache was stale after the core patch) |
| Core max fix | release binary, max-2 rejected third + close all + new; persistent max-3 new-after-max | `pong` in all cases | real route | Root cause: `ActiveGuard` decremented only `stats.connections_active`, not the max-check `active` atomic; fixed in `src/transport.rs` |
| Formatting/lint | `cargo fmt --all --check`; `cargo clippy --all-targets --all-features -- -D warnings` | clean | clean tree | no warnings/errors |
| Release/package | `cargo build --release --locked`; `cargo package --allow-dirty` | build/package OK | clean tree | 0.2.0; 33 packaged files |
| Docker/route | `docker build -t afxd:test2 .`; container on 0.0.0.0:9000 with token file | build OK; token `pong`; no token `-32001` | real artifact/container | logs show listening; container runs the release build |
| Latency | TCP 50 sequential; Unix pipelining 100 | p50 38 µs, p95 73 µs, first-sample max 49.6 ms; 100/100 | real route (loopback) | No production/WAN claim; max is the first connection sample |
| systemd | `systemd-analyze verify` on a temp unit with the built binary | exit 0 | static | Service not started/installed; deploy step remains |
| Clean rebuild | `cargo clean` + build/test | 49/49 + 2/2 | clean tree | Confirms the debug cache staleness was local, not a code issue |
| AF_XDP bench harness (final release) | `python3 bench/bench_transport.py --binary target/release/mohawk-fabric-afxd --transport both --requests 1000 --warmup 500 --pipeline 32 --json --out /tmp/final-bench.json` | exit 0; gates passed; both transports pipelining supported (window 32); unix pipelined 90,232 ops/s, TCP pipelined 47,313, TCP sequential 20,237 | real route (loopback) | single-client/Python overhead; no production/AF_XDP claim |

Merged branches: `phase1/packaging` (d86b985), `phase1/docs` (a8a6f55),
`phase1/afxd-design` (d7be9f9: `bench/bench_transport.py`, `bench/README.md`,
`docs/AF_XDP_DESIGN.md`), `phase1/tests` (340edd7: conformance/harness/ipc),
core hardening (941ec9a), core max fix (7efa202), integration merge
(14e01e8). The CI workflow fix (`8b8b160`: install rustfmt/clippy on every matrix leg) is on top of
that tree; this report is docs-only on top of it.

## Release checklist

- [x] Scope/claims written; non-goals explicit (AF_XDP datapath, production, SBOM/signing/tag)
- [x] Default gate green on the merged tree (`make verify` exit 0, 49/49 + 2/2)
- [x] Real-route lifecycle + fail-closed negatives (Docker auth positive/negative; max reject/release)
- [x] Clean build/package/Docker; clean target rebuild
- [x] CI matrix green on the workflow-fix SHA (`8b8b160`): stable + 1.82.0
- [ ] SBOM, signing/verify, license/AGPL scan, architecture execution — pre-tag gates, not included
- [ ] Clean commit/tag; final artifact set rebuilt/signed/checksummed — not a tagged release
- [ ] README/phase tables/report updated with final counts — this report; README/CHANGELOG from the docs branch

## Remaining risks / gates

1. **AF_XDP datapath not implemented** — non-goal for this phase. Next: implement/datapath
   benchmark per `docs/AF_XDP_DESIGN.md`; the existing harness is the starting point.
2. **Systemd service not started/installed** — static verify passes; deployment needs the
   `afxd` user, binary path, token file permissions, and enable/start (user/root action).
3. **CI** — stable and 1.82.0 pass on workflow-fix SHA `8b8b160` (run 52794635831).
   The initial 1.82.0 failure was environmental: the minimal toolchain profile omitted
   rustfmt, so `cargo fmt --check` failed; the workflow now installs `rustfmt, clippy`.
   This docs-only commit re-runs CI; the final PR-head run is the proof.
4. **SBOM/signing/tag/release assets not produced** — post-review pre-tag gates.
5. **Loopback latency is not production latency** — the 49 ms sample is the first
   connection; p50/p95 are loopback only. No WAN/full-model claims.
6. **Stale local build cache** — after source patches, force a clean/rebuild before
   trusting a test binary; the clean rebuild reproduced 49/49.

## Exact commands

```sh
make verify
cargo fmt --all --check
cargo clippy --all-targets --all-features -- -D warnings
cargo build --release --locked
cargo package --allow-dirty
docker build -t afxd:test2 .
docker run --rm -p 127.0.0.1:9001:9000 -v /tmp/afxd-token:/token:ro \
  afxd:test2 --tcp 0.0.0.0:9000 --auth-token-file /token
# then drive TCP ping with/without token (expect pong / -32001)
# latency + Unix pipelining against target/release/mohawk-fabric-afxd
systemd-analyze verify /tmp/afxd-verify.service   # ExecStart=built binary, User=ryan
```

## Sign-off

- Scope decision: Phase 1 integration candidate; AF_XDP datapath and production/
  supply-chain/tag gates are explicitly out of scope for this PR.
- Clean commit/tag: none (PR only); code merge HEAD `14e01e8`, docs commit on top.
- Final artifacts/SBOM/signatures: not produced (pre-release).
- Residual risks accepted by: pending review (Ryan Williams).
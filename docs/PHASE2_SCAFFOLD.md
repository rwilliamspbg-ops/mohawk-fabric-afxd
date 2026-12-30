# Phase 2 scaffold — pure-Rust framing/session/reassembly (default off)

**Status:** implemented in this worktree as a default-off Cargo feature and a
library target. The privileged AF_XDP datapath is **not** implemented. This
document describes the scaffold only; it is not a datapath, a performance
result, or a claim that AF_XDP will help.

## What exists

| Area | Where | Status |
| --- | --- | --- |
| Cargo feature `afxd-datapath` | `Cargo.toml` | Default off. Existing Phase 1 builds unaffected. |
| Library target | `src/lib.rs` + `src/afxd/` | Exposes the scaffold when the feature is enabled. |
| Length-prefixed framing | `src/afxd/framing.rs` | BE `u32` payload length, strict limit enforcement, streaming decoder with partial reads/truncation handling. |
| Chunk envelopes and reassembly | `src/afxd/chunk.rs` | Binary chunk header, out-of-order assembly, exact-duplicate tolerance, conflicting-duplicate rejection, chunk/byte/timeout bounds. |
| Session state machine | `src/afxd/session.rs` | `NEW → HANDSHAKE → READY → BUSY → CLOSING → CLOSED`, limit negotiation (minimum wins), in-flight window, constant-time token auth, per-request/idle/handshake deadlines, explicit close. |
| Bounded idempotency dedup | `src/afxd/idempotency.rs` | Insertion-ordered bounded store; in-flight duplicate rejection; evicts oldest entries; in-memory only. |
| Deterministic clock | `src/afxd/clock.rs` | `SystemClock` and a manually advanced `ManualClock` sharing one offset across clones. |
| Counters | `src/afxd/metrics.rs` | Application counters for frames/chunks/reassembly/requests/sessions/dedup/timeouts. No kernel or AF_XDP statistics. |
| Unit and property tests | inline `#[cfg(test)]` modules + `tests/afxd_datapath.rs` | Framing round-trips/streams, chunk bounds/timeouts/duplicates, session transitions/dedup/timeouts/close, deterministic property-style sequences. |
| Privileged integration plan | `docs/PHASE2_PRIVILEGED_INTEGRATION_PLAN.md` | Plan only; no privileged code executed. |
| Lab/privileged checklist | `docs/LAB_PRIVILEGED_CHECKLIST.md` | Checklist only; no privileged run performed. |

The scaffold models the contract, not the kernel path: there are no AF_XDP
sockets, UMEM allocations, XDP programs, XSKMAP updates, syscalls for
`socket(AF_XDP)`/`bpf`/`mmap` of UMEM, poll loops, or hardware operations. A
future privileged component would call these modules and own the kernel
interaction separately.

## Build and test

The feature is off by default, so the default build/test surface is unchanged:

```sh
cargo build --release --locked          # Phase 1 behavior, scaffold not compiled
cargo test --all-targets                # Phase 1 tests; scaffold tests not compiled
```

With the scaffold:

```sh
cargo build --release --locked --features afxd-datapath
cargo test --all-targets --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo fmt --all --check
```

`--all-features` is equivalent to enabling `afxd-datapath` today (the crate has
no other features). The scaffold has no runtime CLI wiring in this step; it is
a library for a later privileged component. Default-off builds must continue
to compile and pass without it.

## Design mapping

- Framing and limits: `docs/AF_XDP_DESIGN.md` §3.2 (length-prefixed frame,
  maximum frame, no trusted length, no silent truncation), §3.6 (negotiated
  limits; the scaffold negotiates `max_frame_bytes`, `max_message_bytes`,
  `max_chunks`, and `max_inflight` by taking the minimum).
- Sessions/auth/ordering/dedup: §3.3 (state lifecycle, token binding, dedup
  window), §3.4 (at-most-once plus idempotent retries; ambiguous outcomes;
  bounded dedup; no exactly-once claim), §4.6.1 (unit/state-machine tests).
- Chunking/reassembly: §3.2 (chunk envelope concept, max count/bytes/timeout,
  incomplete reassembly is a session error, not a hang), §3.6 (max chunks/
  bytes). The scaffold uses a binary chunk envelope; the design's final wire
  version and base64-vs-raw choice remain open.
- Metrics: §4.1 component 9 and §4.6.4 counters. These are application counters;
  AF_XDP/kernel counters and packet/throughput measurement are separate and not
  claimed here.

## Explicit non-goals of this scaffold

- No AF_XDP datapath, XDP program, XSK, UMEM, fill/CQ/TX/RX rings, poll loop,
  zero-copy/copy bind, or privileged syscall use.
- No hardware/kernel/driver validation, no privileged integration test, no
  soak, no packet capture, and no performance/throughput/latency claim.
- No durable idempotency, exactly-once, transactions, or application replay
  protection. Dedup is in-memory, bounded, and best-effort; restart loses it.
- No transport security. Token auth is an application-layer scaffold check, not
  mTLS, not encryption, and not a substitute for a trusted isolated link or
  network policy. Tokens are never logged by this code.
- No default transport switch, no core/plugin contract change, and no Phase 3
  performance gate. The existing Unix/TCP JSON-RPC path remains default and
  unchanged.

## How a future privileged component should use it

1. Configure bounds from negotiation/limits (never a larger value than the
   peer or local policy allows); feed frames to `FrameDecoder` with a fixed
   `max_frame_bytes`.
2. On a complete frame, parse the chunk envelope (if chunked) and call
   `ChunkReassembler::push`; call `poll_timeouts` on the same clock cadence as
   the session/transport loop.
3. Drive one `Session` per session/flow: `handshake`, `accept`, application
   work, `complete`, `begin_close`, and `poll_timeouts`. The session reserves
   and releases in-flight slots; it does not execute side effects.
4. Map `Error` to the dispatcher's error code/message, close the session on
   fatal/limit/protocol errors, and never retry a non-idempotent operation
   implicitly. Keep the control plane (health/metrics/config) on the existing
   authenticated Unix/TCP path.
5. Test the scaffold unprivileged; run privileged integration only in the lab
   per the plan/checklist, with skip/fail-closed handling when hardware or
   features are unavailable.

## Verification evidence for this step

With `--all-features`, the scaffold contributes 41 library unit tests plus 2
public-API integration tests (43 scaffold tests). The full suite is 41 scaffold
unit + 12 binary unit + 2 scaffold integration + 49 conformance + 2 IPC = 106
passing tests. With default features, the scaffold is not compiled and its
integration test binary is empty; the Phase 1 suite (12 + 49 + 2) still passes.
Commands, exact results, and the commit hash are recorded in the final handoff
and commit message. Tests are deterministic (fixed splitmix64 seeds; no
time/network/random crates) and do not require privileges or hardware.
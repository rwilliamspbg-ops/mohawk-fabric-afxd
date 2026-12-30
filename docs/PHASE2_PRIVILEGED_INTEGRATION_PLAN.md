# Phase 1 privileged AF_XDP integration plan (lab only)

**Status:** plan only. No XDP program, AF_XDP socket, UMEM/ring setup, privileged
syscall, hardware test, or performance measurement was performed for this
scaffold. The pure-Rust modules are unprivileged building blocks and do not
implement this plan.

This plan follows `docs/AF_XDP_DESIGN.md` §4.1–§4.6 and §7. It is written for a
lab/self-hosted privileged runner, not for a hosted runner and not for production.
A missing NIC/driver/kernel feature means **unverified/skip**, never a silent
pass.

## 0. Integration profile and non-goals

- **Profile A (preferred): proxy.** The core keeps JSON-RPC over Unix/TCP; the
  plugin terminates AF_XDP on one side and the existing IPC/control plane on the
  other. The core does not need AF_XDP support in Phase 1. Profile B (direct
  core AF_XDP) is later and requires core changes/security review.
- The AF_XDP endpoint is a dedicated, trusted topology (physical NIC, VF/SR-IOV,
  or a validated namespace/veth pair). Loopback is not assumed. Do not expose
  AF_XDP to shared/untrusted networks; it bypasses normal stack/netfilter paths
  for redirected traffic.
- Non-goals here: implementing the datapath in this change, making it default,
  claiming performance, providing encryption/mTLS on the raw path, exactly-once
  or transactions, universal kernel/driver support, or a breaking contract
  change. The existing Unix/TCP path remains available and is the rollback.

## 1. Prerequisites and lab setup

- Supported Linux kernel/driver/NIC/queue/MTU topology with `CONFIG_XDP_SOCKETS`
  and the required BPF features; verify exact feature support on the target
  kernel, not a single version number. Native/driver XDP is required for the
  intended fast path; generic/SKB mode is a separate, copy-heavy mode and must
  be labeled as such.
- Privileged self-hosted runner or equivalent lab host with a dedicated
  interface/queue, the ability to load/attach/detach XDP, and monitoring
  (`ethtool -S`, tracepoints, `bpftool`/xdp-tools if available). Hosted runners
  are not adequate.
- Privileges: a dedicated user/group with narrowly scoped `CAP_NET_ADMIN`,
  `CAP_BPF` (older kernels may use `CAP_SYS_ADMIN`), `CAP_NET_RAW` where needed,
  and `CAP_IPC_LOCK`/raised `RLIMIT_MEMLOCK` only if the target kernel/version
  requires it. Do not run the core as root and do not grant these capabilities
  to the core. Prefer systemd ambient capabilities/`CapabilityBoundingSet` over
  file capabilities on a broadly installed binary. Test whether capabilities
  can be dropped after setup without breaking XSK/ring operations; do not assume
  it is safe.
- Memory policy: UMEM/rings sized and accounted deliberately (memlock vs cgroup
  accounting varies by kernel). Decide hugepages/NUMA/affinity/priority with the
  lab; verify actual allocation, not intent. Set `MemoryMax`, `TasksMax`,
  `LimitNOFILE`, and a watchdog.
- Build/toolchain: the plugin build, BPF toolchain, XDP program version, and a
  reproducible lab configuration record (kernel, driver/firmware, NIC, queues,
  NUMA, build flags, compiler). Capture it before functional tests.
- Control plane stays on authenticated Unix/TCP (existing contract). Data-plane
  credentials/operations must not depend solely on the raw path.

## 2. XDP program workstream

Design and lab steps (not implemented here):

1. Versioned program source/artifact with load/attach/detach and rollback.
   Decide dedicated-interface (no filtering) vs shared filtering by
   EtherType/IPv4/UDP port or dedicated-link identity; shared traffic increases
   risk and must not silently break existing policy.
2. Attach to the chosen interface/queue; install the program in the XSKMAP with
   an XSK so traffic can be redirected. Verify the kernel does not silently use
   a stale/old program; record attach/detach results.
3. Keep the program bounded and verifier-safe: no unbounded loops, explicit
   bounds, deterministic drop/pass policy, and a defined behavior when the XSK
   is absent/down (do not assume fail-open; test it).
4. Add counters/tracepoints for redirected/passed/dropped packets and errors;
   correlate with application counters. Ensure capture/logging hygiene (no
   tokens/payloads at info).
5. Test filter correctness with non-target traffic unchanged, target traffic
   redirected, and program detach/reload/reattach. Do not claim zero-copy or
   performance from attach success alone.

Exit criteria: correct filter/redirect behavior, clean detach/reload, no leftover
program/XSK state, and documented behavior when the XSK/plugin is down. Performance
is not a Phase 1 correctness gate.

## 3. AF_XDP socket, UMEM, and rings workstream

Design/lab steps (not implemented here):

1. Create the AF_XDP socket, allocate/register UMEM, create/configure fill,
   completion, TX, and RX rings, and bind to ifindex/queue with the chosen
   copy/zero-copy mode. Force-or-fail policy must be explicit: silently
   degrading zero-copy to copy is not acceptable unless the deployment explicitly
   allows it. Verify the actual mode with kernel/driver/bind counters, not the
   requested flag alone.
2. Size rings/UMEM as a starting point only (for example a few thousand 4 KiB
   frames per socket/queue; the design's §4.3 values are unvalidated starting
   points). Account for all queues/cores/shared UMEM and per-session memory.
3. Implement ownership/completion handling: fill ring refills, CQ completions
   move RX ownership to the app, TX completions free blocks, and no block is
   reused/received into before ownership returns. Handle full/empty rings with
   bounded waits/errors, never an infinite busy loop. Decide zeroing vs trusted
   frames and per-session UMEM/isolation to avoid cross-session stale data;
   treat UMEM privacy as a security-review item.
4. Implement the poll/worker loop: per-queue/per-core ownership, batched RX/TX,
   busy-poll vs epoll/interrupt, idle backoff, watchdog for stuck rings, metrics
   for poll mode, and bounded backpressure. Avoid one thread per packet and
   unbounded queues.
5. Default to one session per XSK/flow for simple security/failure domains;
   explicit demux/multiplexing is a separate optimization with its own tests.
6. Test native vs generic, copy vs zero-copy (if supported), multi-queue/ordering,
   UMEM allocation/registration failure, ring full, completion loss/reuse, driver
   detach/reattach, interface down/up, and process kill cleanup. Verify FDs,
   threads, UMEM, and ring state are released; no partial packet path after
   setup failure.

Exit criteria: functional echo/ping and framing/chunk/session behavior on the lab
topology, clean fault behavior/recovery, documented copy/zero-copy mode, no
crashes/hangs/leaks in short tests, and a clear "unverified" status when the
hardware/feature matrix is incomplete. No performance gate yet.

## 4. Framing/session/backend integration

- Use the default-off scaffold modules for framing, chunk reassembly, session
  state/limits/auth/dedup/timeouts, and metrics. The privileged component owns
  I/O and kernel interactions; the scaffold does not execute side effects.
- Frame decoder: fixed negotiated `max_frame_bytes`, reject oversized lengths
  before buffering, treat truncation/EOF as a protocol/session error (never
  silent truncation). Chunk reassembly: bounded chunks/bytes, timeout, conflicting
  duplicates rejected, exact duplicates idempotent, incomplete reassembly is a
  session error rather than a hang.
- Session: handshake/token binding (constant-time comparison, no token logging),
  minimum-wins limit negotiation, in-flight window/backpressure, bounded
  idempotency dedup, per-request/idle/handshake deadlines, and explicit
  CLOSING/CLOSED cleanup. Preserve JSON-RPC semantics; do not mix newline and
  length-prefixed framing on one session without negotiation.
- Backend: keep `ggml-rpc`/TCP/Unix backend handling and timeouts/circuit
  breaking separate from AF_XDP liveness. A backend failure must not look like a
  datapath failure, and a datapath failure must not block the control plane.
- Batch/notification semantics remain non-atomic/notifications-fire-and-forget
  per the design; do not imply transactions or exactly-once.

## 5. Fallback and supervision

- Define fail-open vs fail-closed per workload/security policy. Availability
  paths may fall back to `ggml-rpc`/TCP/Unix; security-sensitive paths may need
  to refuse rather than use an unauthenticated/unencrypted path.
- Detect plugin death (EOF/health/watchdog), XSK/XDP absence, driver detach,
  link down/up, UMEM/ring errors, and ambiguous timeouts. Reinitialize with
  backoff; do not tight-loop. Keep the XDP program/XSKMAP behavior explicit when
  the plugin is down; test whether traffic is dropped or redirected elsewhere.
- On fallback, state that in-flight work does not survive; ambiguous outcomes
  must be surfaced, and non-idempotent operations must not be silently retried.
  Control plane remains available; core must not hang/crash because the plugin
  does. Test restart/races, stale sockets/ready files, and cleanup.
- Version/config mismatch: clear error/no silent downgrade. Keep the existing
  transport working throughout; feature flag off is the rollback.

## 6. Privilege and seccomp plan

- Dedicated unprivileged user/group, narrow ambient capabilities, no root core.
  Consider dropping caps after verified setup only if XSK/ring operations remain
  valid; otherwise keep the minimum set for the process lifetime.
- systemd/container shape should include `User`/`Group`,
  `AmbientCapabilities`/`CapabilityBoundingSet` (only what is needed),
  `NoNewPrivileges`, `ProtectSystem`/`PrivateTmp`/`ProtectProc`,
  `RestrictAddressFamilies=AF_XDP AF_UNIX AF_INET AF_INET6` (as appropriate),
  `MemoryMax`/`TasksMax`/`LimitNOFILE`, and a deliberate `LimitMEMLOCK`/cgroup
  policy. This is an illustrative shape, not a complete unit; the exact set must
  be tested with the real binary.
- Seccomp: deny-by-default allowlist generated/validated for the actual code path,
  including `bpf`, `socket(AF_XDP)`, `setsockopt`, `mmap/munmap/mprotect`,
  `mlock/munlock`, `read/write/send/recv`, `poll/epoll_wait`, `clone/clone3`
  (threads), signals/exit, and backend spawn/exec only if used. Deny
  `socket(AF_PACKET)` unless required, plus `mount`, `ptrace`, `keyctl`, module
  loading, etc. A too-tight filter can break AF_XDP/threads; a too-loose one
  defeats the purpose. Test with the real binary (startup, runtime, signals,
  fallback), not a stub, and audit with `strace`/seccomp tools. Do not copy a
  broad allowlist that defeats the sandbox.
- File capabilities on a broadly installed binary, interpreters/scripts, and
  `no_new_privs`/container interactions are surprising; prefer systemd ambient
  capabilities or a carefully scoped unit and review. Keep the plugin a separate
  process/container; do not link it into the core (AGPL boundary).

## 7. Test/lab sequence and exit criteria

1. Preflight: kernel/driver/NIC/features, privileges, memory policy, topology,
   monitoring, rollback/cleanup, and "unverified" handling.
2. Setup/teardown: load/attach/detach XDP, create/close XSK/UMEM/rings/XSKMAP,
   verify no leftovers and clean reinit/reattach.
3. Functional: echo/ping and JSON-RPC over AF_XDP, framing/chunking/reassembly,
   auth, limits, batching/pipelining, metrics, copy vs zero-copy behavior, and
   packet-counter consistency (received/transmitted/completed/dropped). Compare
   non-target traffic is unaffected.
4. Fault injection: ring full/CQ full/UMEM failure/driver detach/link
   down/up/loss/netem/CPU starvation/memory pressure/process kills/reorder/
   duplicate/protocol-limit faults. Each test defines expected behavior, bounded
   time, and metrics; goal is no hangs/crashes and predictable fallback.
5. Soak: 24 h minimum (72 h preferred) with mixed sizes/reconnects/restarts and
   separate fault/chaos schedules; pass criteria are no OOM/hangs/crashes, stable
   FD/thread/UMEM/RSS within a defined threshold, explainable fallbacks, clean
   shutdown/leftovers, and no secrets in logs/captures. Performance is not a
   Phase 1 correctness gate.
6. Captures: AF_XDP redirected traffic may bypass `tcpdump`; absence is expected
   and not proof of failure. Use XDP/AF_XDP tracepoints, driver counters, xdp-tools,
   and application counters; record capture-unavailable results explicitly. Keep
   pcaps/logs out of git and free of secrets.
7. Benchmarks: Phase 3 only, on target hardware, transport-only and end-to-end,
   copy/zero-copy, clean/degraded, vs `ggml-rpc` (production) and TCP (reference),
   with raw data artifacts and provisional gates. A null result is valid. No
   performance claim in this plan or the scaffold.

Exit criteria for Phase 1 privileged integration: functional correctness, fault
injection, short soak, cleanup/rollback, documented copy/zero-copy and topology,
and a clear verified/unverified status. GA/performance requires a separate Phase
3 review and measured gates.

## 8. Rollback and non-goals

- Rollback: disable the feature/path, keep the existing Unix/TCP transport and
  `ggml-rpc` default, detach/reload XDP only if safe, close XSKs/UMEM/rings, remove
  owned sockets/ready files, and verify no stale state. Feature-flag off must be
  sufficient in the normal case.
- Non-goals: no privileged code or hardware execution in this scaffold; no AF_XDP
  implementation/default switch; no performance/zero-copy claim; no mTLS/encryption
  on the raw path; no exactly-once/transactions; no universal kernel/driver support;
  no untrusted-network exposure; no breaking core contract without negotiation.
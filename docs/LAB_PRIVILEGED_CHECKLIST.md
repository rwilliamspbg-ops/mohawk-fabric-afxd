# Lab/privileged AF_XDP checklist

**Use:** lab/self-hosted privileged runner or equivalent dedicated test host only.
Do not run against production, shared networks, or a hosted runner. This checklist
is not evidence that any item was executed; tick boxes only when the real command/
observation was recorded. Missing hardware/features mean `SKIP / UNVERIFIED`,
never an implicit pass. In gated contexts, unavailable privileged capability must
fail closed.

Record for every run: date/time, operator, kernel, driver/firmware, NIC/interface/
queue, NUMA/topology, build/toolchain, XDP program version, copy/zero-copy mode,
poll mode, ring/UMEM sizes, and the exact commands/results.

## Preflight

- [ ] Target kernel has the required XDP/AF_XDP/BPF config and features; verify on
      the target (not a version guess).
- [ ] Supported NIC/driver/queue/MTU/jumbo topology confirmed; native XDP vs
      generic/SKB mode identified; loopback not assumed.
- [ ] Dedicated interface/link or validated namespace/veth pair; no shared/untrusted
      network exposure.
- [ ] Privileged runner/host access and a separate unprivileged operator account
      where possible; core is not root and does not hold AF_XDP privileges.
- [ ] Capability set decided (`CAP_NET_ADMIN`, `CAP_BPF`/older `CAP_SYS_ADMIN`,
      `CAP_NET_RAW`, `CAP_IPC_LOCK`/memlock only if required) and documented.
- [ ] Memory policy decided (memlock vs cgroup, hugepages/NUMA/affinity/priority)
      and limits set (`MemoryMax`, `TasksMax`, `LimitNOFILE`, watchdog).
- [ ] Build/toolchain/BPF toolchain reproducible; rollback path and feature flag
      confirmed; existing Unix/TCP path available.
- [ ] Monitoring/counters available (`ethtool -S`, tracepoints, `bpftool`/xdp-tools
      if present, app metrics); capture policy (no secrets/bodies at info) set.
- [ ] Cleanup/teardown and stale socket/ready-file handling verified in a non-production
      namespace/path.

## Setup

- [ ] Record baseline: link/interface state, existing XDP programs (if any), counters,
      routes/firewall policy relevant to the interface, and process/user/caps.
- [ ] Load/attach the versioned XDP program; record attach/detach results and verify
      the intended program is active (not a stale/old one).
- [ ] Update/install the XSK/XSKMAP entry as designed; test behavior when the XSK is
      absent/down (do not assume fail-open).
- [ ] Create/close AF_XDP socket, UMEM, and fill/CQ/TX/RX rings; bind to ifindex/queue;
      record requested vs actual copy/zero-copy mode and verify with kernel/driver/bind
      counters.
- [ ] Confirm ring/UMEM sizes, ownership rules, refills/completions, and no reuse before
      TX completion/ownership return. Decide zeroing/trusted frames and per-session
      isolation; document the privacy decision.
- [ ] Start the poll/worker with the intended mode (busy poll vs epoll/interrupt), batching,
      idle backoff, and watchdog; confirm no tight loops/unbounded queues.
- [ ] Start the control plane on the authenticated Unix/TCP path; verify data-plane liveness
      is not required for health/metrics/config.
- [ ] Verify FDs/threads/UMEM/ring counts before traffic; record baseline for leak comparison.

## Functional (correctness, not performance)

- [ ] Echo/ping and JSON-RPC over AF_XDP succeed on the lab topology; responses match ids.
- [ ] Framing: normal frames, multiple frames per read, partial reads, oversized length,
      truncated frame/EOF, and no silent truncation.
- [ ] Chunking/reassembly: out-of-order chunks, exact duplicates, conflicting duplicates,
      gaps, max chunks/bytes, timeout expiry, incomplete reassembly treated as a session
      error (not a hang).
- [ ] Session: NEW/HANDSHAKE/READY/BUSY/CLOSING/CLOSED transitions; handshake/token
      rejection; minimum-wins limits; in-flight window/backpressure; duplicate idempotency
      (cached/duplicate-in-flight/eviction); per-request/idle/handshake timeouts; close
      with/without in-flight work; cleanup/no stale state.
- [ ] Auth/token handling: correct token accepted, wrong/missing rejected, no token logging;
      separate control-plane auth; no claim that AF_XDP privilege is authentication.
- [ ] Limits/protocols: max frame/message/chunks/inflight/dedup, malformed batches/notifications,
      oversized payloads, version mismatch, invalid params/ids, and clear errors/codes.
- [ ] Batching/pipelining: per-entry order/errors, non-atomic batch behavior, notification
      dropping under backpressure if applicable; no implied transactions/exactly-once.
- [ ] Metrics: counters increment as expected; counts add up (received/transmitted/completed/
      dropped by reason); no kernel/AF_XDP performance claim from counters alone.
- [ ] Copy vs zero-copy (if supported): actual mode verified; fallback policy explicit
      (force-or-fail or explicitly allowed degradation); mixed directions/honest labeling.
- [ ] Non-target traffic unaffected; filter/redirect policy correct; detach/reload/reattach
      and clean reinit verified.

## Fault injection (each with expected behavior, bounded time, metrics)

- [ ] Fill ring full / ingress drop: stop draining; verify drops/timeouts/counters, recovery
      when draining, no memory growth/infinite loop; requests surface ambiguity, not silent
      success; notifications may be lost/counted.
- [ ] CQ full / app not draining: backpressure/timeouts/recovery; no deadlock.
- [ ] TX ring full / send error: bounded wait/overloaded error/backpressure/retry policy;
      no indefinite block; UMEM not reused before completion.
- [ ] UMEM allocation/registration/bind failure: fail closed at startup or runtime with clear
      error, no partial packet path, fallback/restart, no leak.
- [ ] Completion loss/sequence gaps: treated as loss/timeout, no infinite loop, counters.
- [ ] Driver detach/removal: XDP/XSK errors, cleanup, detection, reinit/backoff, fallback,
      recovery; no tight loop.
- [ ] Interface down/up and link flap: detection, no tight retries, rebind/recovery, metrics.
- [ ] Loss/duplication/reorder (netem/synthetic): idempotent retries, non-idempotent ambiguity
      surfaced, dedup, ordering/timeout, no double-apply; bounded retries/budget.
- [ ] CPU starvation (cgroup quota/nice/taskset): latency tail/watchdog/no deadlock/throttle/
      fallback/recovery; results separated from clean latency.
- [ ] Memory pressure/cgroup limits: UMEM/queue allocation failures, no core crash (separate
      process), bounded fallback, cleanup.
- [ ] Process kills (`kill -9` plugin/client): EOF/timeout, cleanup, stale socket/ready file,
      reconnect/restart/race, core not hung; ambiguous outcomes handled.
- [ ] Protocol/limit faults: oversized frame, max connections, auth failures, version mismatch,
      malformed batches, partial reads/writes, graceful shutdown during in-flight; expected
      errors/codes and cleanup.
- [ ] Reinit/reattach after faults: bounded time, no leaks/stale state, functional recovery.

## Soak and observability

- [ ] 24 h minimum (72 h preferred) with mixed sizes, reconnects, restarts, batching/pipelining,
      background load; fault/chaos run on a separate schedule so latency results are interpretable.
- [ ] Pass criteria: no OOM/hangs/crashes; FD/thread/UMEM/RSS stable within a defined leak
      threshold; p95/p99 drift bounded (if reported); fallback counts explainable; recovery
      after faults; clean shutdown/no leftovers; logs/traces free of secrets.
- [ ] Counters add up and are reproducible; capture-unavailable results recorded explicitly
      (absence in `tcpdump` is expected for redirected AF_XDP traffic, not proof of failure).
- [ ] Use XDP/AF_XDP tracepoints, driver counters, xdp-tools, app counters, and a SPAN/mirror
      if available; correlate timestamps/ids; keep pcaps/logs out of git and secret-free.
- [ ] Repeat after driver/kernel/firmware updates; document configuration and any unsupported
      combinations.

## Teardown/cleanup/rollback

- [ ] Stop accepting, drain boundedly, close XSKs/UMEM/rings, unload/detach XDP only if safe,
      and remove only owned sockets/ready files; verify no leftover program/socket/state.
- [ ] Reinitialize/reattach clean; test restart/race and stale-path replacement.
- [ ] Feature flag off / old transport restored; core/plugin fallback verified; no core hang.
- [ ] Collect results/artifacts with retention; do not commit bulky logs/pcaps; redact secrets.

## Sign-off / unverified handling

- [ ] Every row either has a recorded result or is explicitly `SKIP / UNVERIFIED` with the
      missing hardware/feature/access reason.
- [ ] No row is marked passed on a hosted runner, a stub, a mock, or an assumed capability.
- [ ] Functional/fault/soak/cleanup checks complete for the claimed scope; performance is
      not a Phase 1 pass/fail criterion and no performance/zero-copy claim is made here.
- [ ] Any unexpected drop/timeout/leak/hang/crash is documented with bounded behavior and a
      fallback/rollback result.
- [ ] Reviewer/date/scope recorded; residual risks and "unverified" items listed.
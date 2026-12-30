# AF_XDP Design for the Mohawk Fabric Plugin

**Status: Phase 1 design only. The AF_XDP datapath is not implemented.**
This document defines the data contract, architecture, security model, test
plan, and benchmark plan for a future AF_XDP transport. It does not add an XDP
program, an AF_XDP socket, a UMEM, zero-copy, or any AF_XDP performance claim.
The current plugin serves newline-delimited JSON-RPC 2.0 over a Unix socket and
opt-in loopback TCP, and advertises `zero_copy: false`.

> **Not implemented / unverified (read first)**
>
> | Item | Status |
> | --- | --- |
> | AF_XDP datapath (XDP program, AF_XDP socket, UMEM, fill/CQ/TX/RX rings, poll loop) | **Not implemented** |
> | Zero-copy RX/TX, copy mode, UMEM ownership, multi-buffer | **Not implemented** |
> | AF_XDP benchmark numbers or comparisons vs ggml-rpc/TCP | **Not measured** |
> | Kernel/driver/NIC requirements on the target hardware | **Documented, not validated** |
> | CAP_NET_ADMIN / CAP_BPF / CAP_NET_RAW / memlock requirements | **Documented, not validated on target** |
> | Authentication/authorization on an AF_XDP data path | **Not designed/implemented; security review not done** |
> | 0.2.0 JSON-RPC implementation in this worktree | The scaffold here is 0.1.0; 0.2.0 is per the Phase 1 spec and other agents' workstreams |
> | This harness | Implemented for TCP/Unix only; it does not test AF_XDP |
>
> Nothing in this document should be read as a promise that AF_XDP will be
> faster, that zero-copy will work on a given NIC/driver/kernel, or that the
> plugin is safe to expose beyond a trusted, isolated segment. Those are open
> questions with explicit test gates in Sections 5, 7, and 9.

## 1. Purpose, scope, and definitions

### 1.1 Purpose

The Mohawk Fabric core currently uses `ggml-rpc` by default and can use this
plugin as an optional transport/plugin. The plugin's current contract is
newline-delimited JSON-RPC 2.0 over a localhost Unix socket (default) or TCP
(loopback/container opt-in), with a capability handshake and `zero_copy: false`.

This design makes the eventual AF_XDP option concrete and gated: what would
move, how it is framed and correlated, what guarantees it can and cannot give,
what privileges and hardware it needs, how it fails and falls back, how it is
tested, and how it would be benchmarked against the existing paths. It also
records why AF_XDP must not be treated as a drop-in replacement for TCP/TLS or
as an authentication mechanism.

### 1.2 In scope for this document

- The data contract for a future AF_XDP transport carrying the plugin's
  JSON-RPC traffic (and, where noted, the same messages between the plugin and
  another endpoint).
- A reference architecture: XDP program, AF_XDP socket, UMEM, rings, poll
  loop, session/framing layer, metrics, and fallback.
- Privilege, security, and crash-isolation model, including the separation
  between AF_XDP privileges and token/mTLS.
- Phased implementation plan, test plan (unit/state-machine, privileged
  self-hosted, fault injection, soak, captures), and benchmark plan versus
  ggml-rpc and TCP on target hardware, with provisional regression gates.
- Non-goals and risks, including the fact that the datapath is not implemented.

### 1.3 Out of scope for this document

- Implementing or merging any AF_XDP datapath code.
- Changing the core/plugin JSON-RPC contract without a separate negotiation
  and conformance update. Additive capabilities may be proposed; required-field
  changes need a version decision.
- General-purpose packet processing, multi-protocol support, or replacing the
  LLM/backend path.
- Claims of exactly-once delivery, transactions, or business-level reliability.
- Non-Linux targets, unsupported NICs/drivers, or multi-cluster deployments.

### 1.4 Definitions

| Term | Meaning in this design |
| --- | --- |
| XDP | eXpress Data Path: a kernel hook for packets, before the normal stack; programs can pass, redirect, or drop. |
| Native/driver mode | XDP runs in the driver/NIC path; the fastest and required for meaningful zero-copy. |
| Generic/SKB mode | Generic XDP using sk_buffs; works where driver support is absent, with copies and much higher overhead. |
| AF_XDP / XSK | An address family and socket for receiving/transmitting packets into user-managed UMEM buffers. |
| UMEM | User memory region divided into chunks/frames, shared with the kernel via the XDP socket. |
| Fill ring (FQ) | Rings the kernel fills with free UMEM descriptors for RX. |
| Completion ring (CQ) | Ring of completed RX descriptors returned to the application. |
| TX/RX rings | Descriptor rings for transmitting and receiving; ring sizes and counts are configured per socket/queue. |
| XSKMAP | BPF map mapping a queue/element to an XSK; used by `XDP_REDIRECT` to steer packets. |
| Zero-copy | The NIC/DMA path writes into UMEM and the application reads it in place (TX may similarly avoid a copy), subject to driver/support. |
| Copy mode | The kernel copies packet data into/out of UMEM; still uses AF_XDP rings but not zero-copy. |
| Passive vs zero-copy bind | The kernel may fall back to copy when zero-copy is unavailable; forcing zero-copy should fail rather than silently degrade, depending on the chosen policy. |
| Session | An application-level conversation with negotiated protocol/version/auth/limits, mapped to a transport (Unix/TCP or a future AF_XDP flow). |
| Idempotency key | A caller-supplied identifier that lets the server deduplicate retries of a non-idempotent-looking operation. |

## 2. Goals and non-goals

### 2.1 Goals

1. Make the IPC/transport layer production-ready in Phase 1 (per the Phase 1
   spec): strict JSON-RPC 2.0, limits/auth/timeouts, structured logs, ready
   files, clean shutdown, and a benchmark harness.
2. Define a concrete, gated path to AF_XDP that does not fake behavior and does
   change the current contract silently.
3. Specify the data contract precisely enough for a separate implementation:
   framing, sessions, reliability/ordering, flow control, MTU/MSS, batching,
   copy vs zero-copy, and failure semantics.
4. Specify the architecture, privileges/security model, crash isolation, and
   fallback to `ggml-rpc`/TCP/Unix.
5. Specify a phased plan with entry/exit criteria and a test plan including
   fault injection, soak, and packet captures.
6. Specify a benchmark plan against ggml-rpc and TCP on target hardware, with
   p50/p99 latency, throughput, CPU, packets/sec, and provisional regression
   gates, while explicitly refusing to claim AF_XDP performance before it is
   measured.
7. Keep the plugin crash-isolated and the core available without it.

### 2.2 Non-goals

- Implementing the AF_XDP datapath in this workstream, or shipping it as the
  default transport.
- Claiming that AF_XDP will reduce latency or increase throughput; JSON-RPC
  serialization/parsing and backend inference may dominate, and the datapath
  may not help at all for small messages.
- Providing encryption, confidentiality, or integrity on the raw AF_XDP path.
  mTLS cannot terminate below TCP without a userspace stack; tokens are
  application-layer and are not transport security.
- Using AF_XDP on untrusted/shared networks as a substitute for mTLS/TLS or a
  tunnel. AF_XDP privilege is not authentication or authorization.
- Providing exactly-once delivery, distributed transactions, or a message
  queue. At-most-once plus idempotent retries is the realistic model; exactly-once
  *effects* require application-level idempotency/deduplication.
- Supporting every kernel/driver/NIC combination. A lab matrix and a
  "unverified" state are acceptable; silent fallback to a different behavior is
  not.
- Changing the core/plugin contract in a breaking way without version
  negotiation, conformance tests, and a migration path.

## 3. Data contract

This section separates what exists today (the 0.1.0/0.2.0 JSON-RPC over
Unix/TCP) from what a future AF_XDP transport would carry. Proposals marked
"proposed" are not implemented and must be validated in Phase 2.

### 3.1 What moves

Today, one JSON value per line (JSON-RPC 2.0 request, response, batch, or
notification) moves over a Unix stream socket or a TCP stream. The payload is
UTF-8 JSON; the current limit is `--max-frame-bytes` (default 1,048,576 bytes
excluding the newline). Methods include `hello`, `ping`, `capabilities`,
`health`, and `metrics`. Batching is a JSON array; notifications have no id
and produce no response; batches produce an array of responses in request order
(omitting notifications).

A future AF_XDP transport would carry the same *semantics* (JSON-RPC 2.0
messages, sessions, auth, limits) but not necessarily the same wire framing.
The transport must not change the meaning of method results, error codes, or
the core/plugin contract without a version negotiation.

### 3.2 Framing

**Today (Unix/TCP):** one JSON value per line, UTF-8, newline-terminated; empty
lines ignored; a line longer than `--max-frame-bytes` is a protocol violation
(send `-32600` with id null and close, per the spec); batches are JSON arrays.

**Proposed AF_XDP frame (v0, to be finalized in Phase 2):**

```
+--------+-----------+------------------+
| length | payload   | payload          |
| u32 BE | (JSON)    | (JSON)           |
+--------+-----------+------------------+
   4 bytes   length bytes (not counting the 4-byte header)
```

- Big-endian `uint32` length; length is the payload size, excluding the header.
- Payload is one JSON-RPC message or a JSON array (batch), UTF-8, no newline
  requirement. Zero-copy RX can hand the payload pointer/length to the parser
  without an intermediate copy (subject to the parser and ownership rules).
- Maximum frame size: align with the IPC limit initially (1 MiB), but the
  AF_XDP per-frame limit may be smaller because of MTU/UMEM constraints; the
  negotiated minimum wins. Propose `max_frame_bytes` in `hello`/capabilities and
  reject frames larger than the negotiated limit with a clear session error
  (not a silent truncation).
- No length is trusted: a frame larger than the limit, a truncated frame at
  connection/session end, or a length that overruns the available UMEM chunk is
  a protocol error; drop/close the session with a metric, and never buffer an
  unbounded amount.
- A future binary framing may add a type/session/sequence header and chunk
  envelopes; that is a separate wire version. Do not mix the newline JSON
  framing and the length-prefixed framing on one session without a
  negotiation/flag.
- Chunking for messages larger than the per-frame limit: the message is split
  into frames with a chunk envelope (message id, index, total, final flag, and
  payload bytes/base64). Reassembly has a maximum count/bytes and a timeout;
  incomplete reassembly is a session error, not a hang. Base64 costs ~33% and
  copies; a raw binary chunk type avoids that but requires a typed frame and
  careful zero-copy/ownership rules. Choose one in Phase 2 and document the
  overhead. The current 1 MiB JSON-RPC limit is an IPC limit, not an AF_XDP
  per-frame limit; a 1 MiB message over a 1500-byte MTU cannot be one frame
  without segmentation/coalescing that AF_XDP does not provide.

### 3.3 Sessions

- A **transport session** is the unit of correlation and flow control: for
  Unix/TCP, a connected socket; for AF_XDP, an XSK/flow bound to an interface
  and queue (or a dedicated point-to-point link) plus its UMEM/rings and
  application state. AF_XDP itself is not a TCP connection; there is no kernel
  handshake, ordering guarantee, or congestion control.
- **Application handshake:** the first request should be `hello` (or an
  equivalent) carrying `api_version`, capabilities, limits, transport identity,
  and (if used) an auth token/session credential. Until the handshake succeeds,
  the peer should not be treated as authorized; frames received before
  handshake are dropped/counted or rejected with a protocol error. This gives
  a defined session state (`NEW → HANDSHAKE → READY → BUSY → CLOSING → CLOSED`)
  and a place to enforce limits before allocating work.
- **Correlation:** request ids are unique per session (strings/numbers per
  JSON-RPC; propose an internal u64 sequence plus the JSON id for logs). Responses
  are matched by id, not by order, because the underlying link may reorder.
  Notifications have no id and no response; they are fire-and-forget and may be
  lost. If ordering matters, the caller uses requests (with responses) or an
  application sequence number.
- **Session lifecycle:** explicit close (JSON-RPC notification/method, or
  transport close) and timeout-based close. On close, stop reusing UMEM blocks
  until TX completions arrive, flush/drain boundedly, and remove the session
  from maps/lookup structures. A dead peer (EOF, timeout, watchdog) closes the
  session and increments counters; it does not leave rings/UMEM allocations
  pinned.
- **Multiplexing:** one XSK can carry multiple flows only with explicit
  demux (e.g., a session id/port in the payload or separate XSKs/queues). The
  default should be one session per XSK/flow to keep security and failure
  domains simple; multiplexing is a Phase 2/3 optimization with its own tests.
- **Auth binding:** the auth token/credential is bound to the session after
  handshake; do not accept a token in every frame if a session token is
  established, but never log either. If the transport is request/response with
  per-request auth (current design), keep that behavior and add constant-time
  comparison; document the replay/capture implications (see Section 6).

### 3.4 Reliability and ordering

**Packet level (AF_XDP):** best-effort. The kernel/NIC/ring can drop packets
(ring full, CPU stall, driver behavior, link events); there is no built-in
retransmission, ordering guarantee, or congestion control. The application must
assume loss, duplication (possible with some retry/multicast/loop paths; do not
rely on absence), and reordering (especially multi-queue). Do not write code
that assumes a frame count equals a delivered count.

**RPC level:** define explicit guarantees per request class:

| Class | Delivery/retry semantics | Use |
| --- | --- | --- |
| Notification | Best-effort, no response, no automatic retry; may be lost | Logs, progress, non-critical updates |
| Request, idempotent | Retry on ambiguous timeout/transport error within a bounded budget; server dedup optional | Reads, pings, idempotent updates |
| Request, non-idempotent | At-most-once by default: no automatic retry after an ambiguous outcome; caller can retry with an idempotency key if the server supports dedup | Writes, payments, state changes |
| Batch | Per-entry responses in request order; not a transaction; a failure in one entry does not roll back others (document this; do not imply atomicity) | Multiplexing/cost amortization |

- **Timeouts:** per-request and per-session deadlines; a deadline that expires
  after the request was sent produces an **unknown outcome**. Retry only if the
  operation is idempotent or an idempotency key is supported; otherwise return
  a clear "outcome unknown/retry with key" error. Never silently retry a
  non-idempotent write.
- **Ordering:** per-session application ordering can be preserved for requests
  sent in order if the implementation uses a single queue/socket and does not
  parallelize sends; but the design must not depend on link order. Responses
  are matched by id; if responses arrive out of order, buffer/reorder up to a
  bounded window (or handle ids independently). Define a reorder window and
  behavior on gaps (wait, timeout, or error). For pipelined batches, responses
  are in request order per the JSON-RPC batch contract, but individual frames
  may still be delivered out of order; the RPC layer must reassemble.
- **Duplicates:** deduplicate by idempotency key/message id within a bounded
  dedup window (size/expiry configured per session). Duplicates from retries
  must not double-apply side effects. The dedup store is bounded and
  crash-safe only if persisted; in-memory dedup loses entries on restart, so
  document the durability boundary. Do not claim exactly-once.
- **Batch semantics:** a batch is a JSON array of requests/notifications;
  responses are an array in request order, omitting notifications, with an
  error entry per failed request. Empty batch → `-32600`. A batch is not a
  transaction and does not provide all-or-nothing semantics. If a structural
  violation occurs (not an array, empty, malformed envelope), return
  `-32600`/parse error as appropriate; per-entry invalid params return
  `-32602` for that entry. The exact 0.2.0 behavior for a batch containing an
  entry with an invalid id type should be confirmed in conformance and not
  assumed; this design requires a documented, tested rule.
- **Loss/retry budget:** max retries, max total elapsed time, exponential backoff
 /jitter (if retrying across a shared link), and a circuit breaker. Retries
  must be idempotent or key-backed. Metrics: retries, dedup hits, timeouts,
  ambiguous outcomes, fallback counts.

### 3.5 Flow control and backpressure

AF_XDP does not provide TCP's congestion control or reliable stream flow
control. The design must make backpressure explicit at four levels:

1. **Ring/kernel level:** monitor fill-ring availability, CQ occupancy, TX ring
   availability, and UMEM free blocks. If the fill ring is full, the kernel may
   drop ingress (count it); if the TX ring is full, sends may block or return
   an error (behavior is API/driver-specific; verify and define). The application
   must not spin forever or reuse a UMEM block before its TX completion.
2. **Session level:** a bounded maximum in-flight window (credits) and bounded
   queues. A sender stops when credits are exhausted; the receiver/neighbor
   returns credits (in-band control messages or a documented credit scheme) or
   the window is advanced by completed responses. Without credit return, a
   fast sender will eventually fill rings and cause loss, not flow control.
3. **Application/plugin level:** bounded per-connection and global queues, max
   connections, max outstanding requests, backend (ggml-rpc) queue limits, and
   write/read timeouts. If the backend is slow, return a clear overloaded/
   backpressure error (server-defined, e.g., a `-32002`-class code) rather
   than growing memory without bound; the core can retry/fall back. Metrics:
   queue depth, rejected requests, wait times.
4. **Core/plugin boundary:** the plugin should not become a unbounded buffer.
   Honor `--max-connections`, frame limits, read/write timeouts, and graceful
   shutdown; on shutdown, stop accepting, drain boundedly, then exit. A slow
   consumer must not prevent the process from exiting or holding the core
   indefinitely.

Specific policy proposals (to validate):

- **Credits:** per-session initial credit = min(fill ring capacity, CQ capacity,
  app queue capacity, configured window). Credits are returned by completions
  and/or explicit credit frames. If in-band credits are used, they are part of
  the same framed stream and are subject to the same limits/ordering; a separate
  control channel adds a failure domain and must be documented.
- **Drop policy:** never silently drop a request the caller believes was sent.
  If the kernel drops, the client sees a missing response/timeout; the RPC layer
  surfaces an error/retry decision. For notifications, loss is acceptable and
  counted. Ring-full events are metrics/health signals, not silent success.
- **Blocking vs error:** for request sends, prefer a bounded wait with an
  explicit timeout/overloaded error over indefinite blocking; for backend
  processing, use async bounded queues. Document which calls can block and for
  how long.
- **TCP comparison:** TCP provides congestion control, retransmission, and
  ordered streams; AF_XDP bypasses them. A raw AF_XDP path can be more aggressive
  and less fair, and can cause loss/backpressure on a shared link. Use a
  dedicated link/queue or implement congestion/credit control; do not assume
  AF_XDP is a drop-in replacement for TCP behavior on shared networks.

### 3.6 MTU/MSS and message sizes

- Ethernet MTU 1500 bytes (payload; headers excluded) is the common default;
  jumbo frames may be 9000 bytes. AF_XDP frames are UMEM chunks; the usable
  payload depends on headroom/headers and the driver/link. TCP's MSS is derived
  from MTU; AF_XDP has no kernel segmentation/retransmission, so the application
  owns fragmentation/reassembly if a message exceeds a frame.
- Proposed table (values are starting points, to be negotiated/tested):

| Setting | Proposed v0 | Notes |
| --- | --- | --- |
| UMEM chunk/frame size | 4096 bytes (configurable 2048/4096/8192) | Must be ≥ link MTU plus headroom for typical frames; 4 KiB simplifies; jumbo needs larger |
| Max AF_XDP frame payload | 4096 bytes (or MTU-derived) | Per frame; not the max message |
| Max IPC frame (today) | 1,048,576 bytes | Existing `--max-frame-bytes` default |
| Max message after reassembly | e.g., 16 MiB, configurable | Bounded by memory/chunk count; reject larger with a clear error |
| Max chunks per message | e.g., 256 or 4096, whichever hits the byte cap first | Prevents memory exhaustion |
| Batch size | e.g., 256 requests or 1 MiB, whichever first | Batch is not a transaction; cap to bound latency/memory |
| Small-message target | one frame per ping/hello | Avoids chunking overhead |

- **MSS analog:** the largest request/response payload that fits in one frame
  (after headers/headroom) is the per-message MTU-like unit. Larger messages are
  chunked; the receiver reassembles with a timeout and a bounded buffer. If the
  link does not support jumbo and the message is 1 MiB, it must be many frames;
  a single 1 MiB AF_XDP frame is not implied by the IPC limit.
- **Negotiation:** `hello`/capabilities should advertise `max_frame_bytes`,
  `max_message_bytes`, `max_chunks`, `chunk_encoding`, and whether zero-copy is
  active. The two peers use the minimum; a mismatch is a clear handshake error,
  not a truncation. Current 0.2.0 capabilities expose `max_frame_bytes`; extend
  additively for AF_XDP values without breaking existing clients.
- **Fragmentation vs chunking:** do not rely on IP fragmentation (it is
  lossy/untrusted and interacts badly with NICs/XDP). Chunk at the application
  framing layer and reassemble there. If a transport supports multi-buffer/
  scatter-gather RX (driver/kernel feature), use it to avoid a contiguous copy;
  otherwise reassembly copies. Document which path is used.

### 3.7 Batching and pipelining

- A JSON-RPC batch is an array; responses are an array in request order,
  omitting notifications. Batching amortizes per-message overhead (syscalls,
  ring transitions, poll iterations) but increases head-of-line latency and
  couples the slowest request in the batch.
- Proposed defaults: small batches (e.g., 16–64 requests or a few KB/32 KB),
  flushed on a short timer or when the frame/window limit is reached; larger
  batches for bulk throughput with a separate latency budget. Do not make one
  global batch size; let the client choose and cap it server-side.
- Pipelining (multiple in-flight requests) is separate from batching: pipelining
  keeps a window of outstanding requests; batching groups them into one frame.
  The harness models pipelining with a window; AF_XDP should support both, with
  per-request ids and a bounded reorder/reassembly window.
- Notifications can be batched and pipelined without responses; they are the
  first to be dropped under backpressure (count them). Critical control messages
  should be requests with responses/ack.
- Metrics: batches, batch size distribution, flush delays, per-batch errors,
  pipelined windows, dropped notifications, and head-of-line/timeouts.

### 3.8 Copy vs zero-copy

Current: `zero_copy: false`; Unix/TCP copy-based IPC. Future AF_XDP has modes:

| Mode | RX path | TX path | Copies (typical) | Requirements/risks |
| --- | --- | --- | --- | --- |
| AF_XDP copy | Kernel copies packet into UMEM | Kernel copies UMEM to driver/NIC (or driver copies) | At least one copy each direction | Works where zero-copy is unavailable; still avoids some AF_PACKET overhead; performance may be modest |
| AF_XDP zero-copy RX | NIC DMA → UMEM; app reads in place | Depends on TX support/driver | No packet copy (RX) if truly zero-copy | Driver/NIC/kernel support; `XDP_ZEROCOPY`/bind behavior; frame ownership; may fall back to copy unless forced |
| AF_XDP zero-copy TX | — | App fills UMEM, NIC DMA reads it | No packet copy (TX) if supported | Driver support; completion before reuse; pinning/alignment; checksum/offload assumptions |
| Hybrid | Zero-copy RX, copy TX or vice versa | | Mixed | Measure both directions; do not assume symmetric |

Key points:

- Zero-copy eliminates packet copies, not JSON parsing/serialization, backend
  copies, or the process boundary. `serde_json` will typically allocate/copy
  into Rust values unless a zero-copy/deserializer strategy is used; forwarding
  to `ggml-rpc` may add copies. Measure actual copies/bandwidth, not just the
  label.
- UMEM frame ownership: fill ring = kernel/free for RX; CQ = application-owned
  RX completion; TX completion = kernel done, application may reuse. Never
  reuse/receive into a block before ownership is returned; respect TX
  completions and multi-buffer/segment semantics. Shared UMEM (kernel feature)
  requires sizing for all users and careful isolation.
- Security/privacy: UMEM is shared kernel/user memory; a process with the XSK
  can read/write frames. Zero-copy reuse without zeroing can expose stale data
  from previous frames/sessions if blocks are shared. Use per-session UMEM or
  explicit zeroing/ownership discipline; treat frame contents as potentially
  sensitive and audit the lifecycle. This is a security-review item, not a
  solved problem.
- When zero-copy is expected to matter: high packet rates, small packets, many
  flows, and payloads consumed without a full parse/copy. When it may not help:
  large JSON messages dominated by serialization/parsing, or a backend copy.
  Include a "raw frame" vs "JSON/backend" benchmark to attribute gains.

### 3.9 Failure semantics

The datapath is unreliable and the plugin is a separate process. Failure
semantics must be explicit, bounded, and observable. Default principles: no
indefinite blocking; no unbounded retry; no silent data loss for requests the
caller considers sent; clear error codes; metrics; fallback per policy; core
does not crash because the plugin does.

| Failure | Detection | Data-plane behavior | RPC/client behavior | Fallback/metrics |
| --- | --- | --- | --- | --- |
| Plugin process crash/kill -9 | EOF/connection close, health check, watchdog | XSK fd closes; redirected traffic may be dropped (XDP/XSKMAP behavior) | Session error/retry if idempotent; core falls back per policy | systemd restart if configured; `plugin_down`, fallback counters; core must not hang |
| Client crash | Peer EOF/timeout, server watchdog | Close session, release UMEM/rings (kernel cleans fd) | Not applicable (client gone) | Log/metrics; no core impact |
| NIC/driver detach | Link/driver events, bind/recv errors, XDP detach | Traffic stops/drops; XDP may auto-detach; XSK bind/operation errors | Fail session; bounded retry/reinitialize; fallback | Reinit with backoff; `driver_detach`; do not tight-loop |
| Interface down/up | Link monitor, `ip`/`ethtool`/netlink events | No traffic; rings/states stale | Fail/retry with backoff; fallback | Rebind on up; `link_down`/`link_up` |
| Fill ring full / ingress drop | Ring/full counters, missing completions/timeouts | Kernel drops (policy) | Timeout/ambiguous outcome; retry only if idempotent | Metrics `rx_drop`/`ring_full`; backpressure/credits; do not claim delivery |
| CQ full / app not draining | CQ occupancy/timeout | RX completion backpressure; possible drops | Same as above | Drain loop/poll policy; metrics |
| TX ring full / send error | `sendto` error/block, ring occupancy | Blocking or error (verify API behavior) | Bounded wait/timeout; retry if idempotent; else error | Backpressure; metrics `tx_full`/`tx_errors` |
| UMEM allocation/registration failure | `mmap`/setsockopt/bind error | Setup fails | Clear startup error; fallback | Fail closed at startup; no partial packet path |
| Completion loss (app bug/kernel) | CQ/timeout, sequence gaps | Frames still in UMEM/ring or lost | Request timeout; retry if idempotent | Counters; treat as loss; do not infinite-loop |
| CPU starvation / long stall | Latency/queue/watchdog | RX/TX stalls, drops | Timeouts; circuit breaker; fallback | Throttle/priority; metrics; test with cgroup/taskset |
| Loss/duplication/reorder | Missing responses, duplicate ids, gaps | Per packet/link behavior | Idempotent retry/dedup; sequence/reassembly; non-idempotent surfaced | `retries`, `duplicates`, `reorders`; test with netem/synthetic |
| Ambiguous timeout (sent, no response) | Deadline | Unknown | Unknown outcome; retry only idempotent/keyed; else error | `ambiguous_timeout`; no silent retry for writes |
| Duplicate request | Idempotency key/id dedup | Dedup/return original response | Return cached response if available | Dedup metrics; bounded store; durability caveat |
| Partial batch | Per-entry errors | Per-entry processing | Array with per-entry errors; no rollback | Document non-atomic; metrics |
| Auth failure | Token/credential check | Drop/count; maybe close | `-32001`/clear error; never log token | Auth failure metrics; do not leak |
| Version mismatch | Hello/capabilities | Reject/handshake fail | Clear error; fallback to compatible path | `version_mismatch`; no silent downgrade |
| XDP load/attach failure | Loader/verifier/attach error | No XDP/XSK path (or old program) | Plugin reports unhealthy; core falls back | Keep previous good program if possible; `xdp_attach_failed` |
| Fallback path failure | Health/timeouts | n/a | Core uses next path/error | Fallback counters; alert; no core crash |

Additional rules:

- **Ambiguity is explicit.** A timeout is not a failure of the operation; it is
  an unknown outcome. Non-idempotent operations need idempotency keys or a
  server-side operation id to be safely retried.
- **Bounded retries.** Retry budgets and deadlines; no unbounded retry loops;
  exponential backoff/jitter; circuit breaking after repeated failures; fallback
  rather than permanent retry.
- **Crash isolation.** The plugin is a separate process/container, not dlopen'd
  into the core. A plugin crash must not crash the core. The XDP program is in
  the kernel and survives a userspace plugin crash; if the XSK is gone, traffic
  redirected to it may be dropped. A supervisor must detect this and either
  reattach/reinitialize or move the data plane to a fallback mode. The control
  plane (health/metrics/config) must not depend on the data plane.
- **Fail-open vs fail-closed.** Define per workload: availability-sensitive
  paths can fall back to `ggml-rpc`/TCP/Unix; security-sensitive paths may need
  fail-closed (refuse rather than use an unauthenticated/unencrypted path).
  Make the policy explicit and configurable, with defaults reviewed by security.
- **Cleanup.** On shutdown/failure, stop accepting, drain boundedly, close
  sockets/XSKs, unload/detach XDP only if safe (the kernel may handle detach on
  netdev removal), release UMEM (or let the fd close), remove the Unix socket
  only if owned by this process, and leave no temp/ready files. Tests check for
  leaked FDs/threads/UMEM and stale sockets.

## 4. Architecture

### 4.1 Components and data flow

Current plugin (implemented):

```
core (Apache-2.0)                 plugin (AGPL-3.0, separate process)
   |  JSON-RPC 2.0 over Unix/TCP      |
   +--------------------------------->|--> ggml-rpc (default backend)
   |        capability/health/metrics |
   +--------------------------------->|
```

Future AF_XDP integration (two profiles; do not assume both):

**Profile A — proxy (preferred for Phase 2/3, preserves the core contract):**

```
core --JSON-RPC over Unix/TCP--> plugin --AF_XDP (trusted L2/dedicated link)--> peer/backend
                                      ^
                                      +-- control plane: health/metrics/config (Unix/TCP, auth)
```

The plugin terminates AF_XDP on one side and still exposes the existing
Unix/TCP JSON-RPC contract to the core. The core does not need AF_XDP support,
and the core/plugin boundary remains testable/unprivileged. The AF_XDP endpoint
is a separate network topology (container/namespace/VM/physical peer), not
loopback by assumption.

**Profile B — direct (core speaks AF_XDP):**

```
core --JSON-RPC over AF_XDP--> plugin --ggml-rpc/TCP/UNIX--> backend
```

Requires core support for the AF_XDP transport/capability negotiation, a shared
security model, and fallback logic. Higher performance potential, larger
integration/security surface. Do not start with B.

The AF_XDP data plane carries JSON-RPC messages (or chunks) between the two
ends. A separate **control/management plane** (existing Unix/TCP JSON-RPC or a
local admin socket) handles health, metrics, configuration, and fallback
decisions. Do not put control-plane credentials/operations only on the raw data
plane unless the security model explicitly allows it.

XDP/AF_XDP data path components:

1. **XDP program (eBPF):** attached to the chosen interface/queue(s). It may
   filter by Ethernet/IPv4/UDP port or dedicated-link identity and redirect
   matching packets to an XSK via `XDP_REDIRECT`/XSKMAP; non-matching packets
   are passed (or dropped by policy). It must be bounded, verifier-safe, and
   versioned. A bare AF_XDP socket is not enough: the kernel documentation
   notes that an XDP program and an XSK in the XSKMAP are needed to receive
   traffic. Decide whether the interface is dedicated (no filtering) or shared
   (filtering in BPF); shared traffic increases risk/complexity and may break
   existing firewall/routing expectations.
2. **AF_XDP socket setup:** `socket(AF_XDP, ...)`, UMEM allocation/registration,
   fill/CQ/TX/RX ring setup, bind to ifindex/queue, XSKMAP update, optional
   zero-copy bind flag, and option handling (busy poll/need_wakeup, timesync? no).
3. **UMEM/rings:** frames/chunks, ring sizes, NUMA/hugepage/memlock policy,
   ownership/completion handling, multi-buffer if supported.
4. **Poll/worker loop:** per-queue/per-core threads; busy poll vs epoll/interrupt;
   batched RX/TX; completion handling; timeouts; metrics; backoff when idle.
   Avoid one thread per tiny packet; use batching and a bounded poll strategy.
5. **Framing/session layer:** length-prefixed frames (Section 3.2), chunk
   reassembly, hello/handshake, request ids, sequencing/ordering, flow-control
   credits, dedup, error mapping, metrics.
6. **JSON-RPC dispatcher:** parse/validate, auth (constant-time), method dispatch,
   limits, batch handling, responses/notifications, logging without tokens/bodies.
7. **Backend client:** `ggml-rpc` (TCP/UNIX) or an in-process/library backend if
   the design ever changes; timeouts/retries/circuit breaker; the plugin must
   not couple AF_XDP liveness to backend liveness.
8. **Supervision/fallback:** health/ready, restart, XSK/XDP recovery, fallback to
   TCP/UNIX/ggml-rpc, fail-open/fail-closed policy, runbook.
9. **Observability:** metrics (counters/labels carefully), structured logs
   (no tokens/full bodies), tracepoints for latency/queues/errors, pprof/trace
   if useful. Include AF_XDP-specific counters: frames RX/TX, drops by reason,
   ring full, UMEM allocation/reuse, zero-copy vs copy, retries, dedup,
   reassembly, fallback.

### 4.2 Kernel, driver, NIC, and hardware requirements

- **Linux/AF_XDP:** AF_XDP was introduced in Linux 4.18 with `CONFIG_XDP_SOCKETS`;
  it requires an XDP program and an XSK in the XSKMAP to receive traffic. Features
  have matured since: need_wakeup/zero-copy-related work around 5.4, shared UMEM
  around 5.10, busy polling around 5.11, CAP_BPF around 5.8 (older kernels used
  CAP_SYS_ADMIN), and memcg accounting for AF_XDP rings in recent kernels
  (e.g., 6.x changes). Treat 4.18 as the historical minimum, 5.10+ as a
  practical recommendation for features, and 6.x as preferable for accounting/
  behavior; **validate exact features on the target kernel** rather than relying
  on a single version number. Check `CONFIG_XDP_SOCKETS`, BPF, and driver support.
- **Driver/NIC:** native/XDP support in the driver is required for the fast path;
  zero-copy AF_XDP additionally requires driver/NIC support and a bind that
  selects zero-copy (the kernel may fall back to copy; force/fail according to
  policy). Generic/SKB mode works on more devices but copies and is much slower;
  it may not meet latency/throughput goals. Check driver version, firmware, MSI-X/
  queues, channelization, offloads, and whether the NIC supports the required
  frame sizes/features. Intel/Mellanox/Broadcom/others are common examples, but
  the actual device/driver must be tested; do not assume a vendor name implies
  zero-copy.
- **Topology:** a dedicated interface/link (physical NIC, VF/SR-IOV, or a
  namespace/veth pair) is needed. Loopback is generally not a supported AF_XDP
  datapath; veth support/zero-copy must be verified and may be copy/generic
  only. A benchmark on loopback or an untested virtual link is not evidence for
  production hardware. The design must state the reference topology (endpoints,
  queues, NUMA, physical path) and test it.
- **Offloads/checksums:** zero-copy TX/RX and checksum/segmentation offloads
  interact with the protocol; verify behavior for JSON-RPC over whatever L3/L4
  port/protocol is used. If the XDP program filters by port, the port must be
  consistent with the actual packets; do not filter on assumptions.
- **Memory:** UMEM and rings need pinned/locked or cgroup-controlled memory;
  hugepages can reduce TLB/cache overhead; NUMA-local allocation matters.
  RLIMIT_MEMLOCK historically limited UMEM/map memory (before memcg accounting
  changes); recent kernels account some AF_XDP ring memory to memcg. Do not
  assume a single limit; set `LimitMEMLOCK`/cgroup limits deliberately and
  verify the actual allocation (dmesg/straces/metrics).
- **CPU:** isolated/pinned cores, IRQ affinity, no hyperthread sibling
  contention, and a poll strategy that matches latency vs CPU goals. Busy polling
  increases CPU; interrupt/epoll lowers CPU but adds latency. Provide both and
  benchmark.

### 4.3 Rings, UMEM, and poll loop (reference starting points)

These are starting points for a Phase 2 lab design, not validated production
values:

- UMEM: e.g., 4096 frames × 4096 bytes = 16 MiB per socket/queue (tune up/down);
  ring descriptor counts e.g., 2048–4096 for fill/CQ/TX/RX. Memory = UMEM +
  ring backing; account per queue/core and for shared UMEM.
- RX/TX batching: process multiple descriptors per poll; batch size based on
  ring occupancy and latency budget; avoid syscall-per-packet.
- Poll: busy poll with a bounded spin then epoll/interrupt, or `need_wakeup`/
  `SO_BUSY_POLL` where supported; per-core ownership; idle sleep to avoid
  100% CPU when idle; watchdog for stuck rings; metrics for poll mode.
- Ownership: RX descriptors from CQ are app-owned until the app is done; TX
  descriptors are rearmed only after TX completions; fill ring is refilled as
  blocks are freed. Never exceed ring capacities; handle full/empty without
  busy-looping forever.
- Ordering/multi-queue: one queue/session per thread for deterministic ordering;
  multi-queue needs explicit demux/ordering policy. Do not assume packets from
  a flow stay on one queue unless the setup guarantees it.
- Buffer reuse/zeroing: define whether frames are zeroed (cost) or trusted
  (security risk); per-session UMEM avoids cross-session leakage; document.

### 4.4 Privilege and security model

#### 4.4.1 Privileges

AF_XDP/XDP setup requires privileges, but the amount and combination depend on
the operation/kernel/version. Documented categories:

- `CAP_NET_ADMIN`: create/manage AF_XDP sockets, bind to an interface/queue,
  attach/load XDP programs (depending on kernel/policy).
- `CAP_BPF`: load BPF programs/maps (5.8+; older kernels may use
  `CAP_SYS_ADMIN`). `CAP_NET_RAW` is associated with copy-mode/raw packet
  operations in some deployments; zero-copy may also require `CAP_NET_ADMIN`/
  `CAP_BPF`; verify on the target. `CAP_IPC_LOCK`/raised `RLIMIT_MEMLOCK` is
  relevant to locking UMEM/maps on kernels/versions that account memory that way.
- Do not run the core as root and do not grant these capabilities to the core.
  Run the plugin as a dedicated, unprivileged user with narrow capabilities
  (systemd ambient capabilities or a carefully scoped unit), not file
  capabilities on a broadly installed binary (file caps can be surprising with
  interpreters/scripts/no_new_privs/containers). Grant only what the startup
  and runtime need; consider dropping capabilities after setup if verified safe,
  but do not break XSK/ring operations. Use `CapabilityBoundingSet`,
  `AmbientCapabilities`, `NoNewPrivileges`, `SecureBits`, and a dedicated
  user/group; containers need the same plus appropriate device/network policy.
- systemd example shape (illustrative, not a complete unit):

```ini
[Service]
User=mohawk-afxd
Group=mohawk-afxd
AmbientCapabilities=CAP_NET_ADMIN CAP_BPF CAP_NET_RAW
CapabilityBoundingSet=CAP_NET_ADMIN CAP_BPF CAP_NET_RAW
NoNewPrivileges=yes
ProtectSystem=strict
PrivateTmp=yes
ProtectProc=invisible
RestrictAddressFamilies=AF_XDP AF_UNIX AF_INET AF_INET6
SystemCallFilter=@system-service
SystemCallFilter=~@mount @privileged @module
LimitMEMLOCK=infinity
MemoryMax=...
# seccomp/systemd sandboxing must be tested with the actual syscalls
# (bpf, socket(AF_XDP), mmap/mlock, send/recv, poll/epoll, clone/thread, etc.)
```

  Do not copy this blindly: the exact syscall filter, caps, and memory limits
  depend on the kernel/version and whether the plugin spawns a backend. Test
  with `systemd-analyze security`, strace/seccomp audits, and fault injection.
  If the plugin needs to execute/spawn `ggml-rpc`, seccomp must allow that
  explicitly or the backend should be a separate process/pipe; avoid a broad
  allowlist that defeats the sandbox.

#### 4.4.2 seccomp/sandbox

- Use a syscall allowlist (deny by default) rather than a denylist, generated/
  validated for the actual code path (including thread creation, BPF, AF_XDP,
  memory locking, polling, and backend communication). Include `bpf`,
  `socket(AF_XDP)`, `setsockopt`, `mmap/munmap/mprotect`, `mlock/munlock`,
  `read/write/send/recv`, `poll/epoll_wait`, `clone/clone3` (threads), exit
  signals, and any backend spawn/exec if used. Deny `socket(AF_PACKET)` unless
  required, `mount`, `ptrace`, `keyctl`, module loading, etc.
- Sandbox: separate user/group, filesystem read-only where possible, private
  temp, no host paths unless required, network namespace/interface policy,
  `MemoryMax`, `TasksMax`, `LimitNOFILE`, CPU affinity/priority, and a
  watchdog. Seccomp and systemd sandboxing are defense-in-depth, not a
  substitute for the auth/isolation model.
- Test seccomp with the real binary (not a stub), including startup, runtime
  paths, signals, and fallback; a too-tight filter can break AF_XDP/threads,
  and a too-loose one defeats the purpose.

#### 4.4.3 Token/mTLS vs AF_XDP privilege are separate

This is a key point: **AF_XDP privilege is not authentication, and mTLS/token
auth are not AF_XDP features.** They operate at different layers and do not
substitute for each other.

| Mechanism | Layer | What it gives | What it does not give | Relation to AF_XDP |
| --- | --- | --- | --- | --- |
| Token auth (`params.auth`) | Application JSON-RPC | Knowledge of a shared secret; caller authorization if policy is correct | Transport encryption/integrity, peer identity binding, replay protection by itself | Can be carried in the JSON payload over AF_XDP, but the wire is plaintext on the link; a zero-copy path must still authenticate before trusting the session. Never log tokens. |
| mTLS | TLS (above TCP) | Certificate identity, encryption/integrity, mutual auth | Cannot terminate below TCP without a userspace TCP/TLS stack | Not available on the raw AF_XDP packet path unless a userspace stack/separate TLS channel is added; do not claim mTLS on AF_XDP. |
| AF_XDP/CAP_NET_ADMIN/CAP_BPF | Kernel capability/privilege | Right to create/manage AF_XDP, load/attach XDP, manipulate packets | Peer identity, auth, authorization, encryption, replay protection | Any process with the privileges can send/receive on the interface; the capability is necessary but not sufficient for trust. |
| Network isolation/VLAN/firewall/namespace | L2/L3/host | Traffic isolation/policy | End-to-end identity/encryption; XDP/AF_XDP may bypass the normal stack/netfilter for redirected traffic | Use a dedicated, trusted link/interface; explicitly account for XDP bypassing netfilter/conntrack/TCP stack; verify policy. |
| seccomp/systemd sandbox | Process | Limits on syscalls/files/etc. | Peer auth or transport security | Defense-in-depth for the plugin, not a substitute for token/mTLS/network policy. |

Consequences:

- A zero-copy AF_XDP path must not be treated as an authenticated channel. If
  it carries the same JSON-RPC, authenticate at the application layer (session
  token/handshake, constant-time compare, no logging) and keep the control
  plane authenticated. If the data plane bypasses JSON parsing (pure zero-copy
  forwarding), you need a different explicit security design (pre-shared
  identity at the link, eBPF policy, isolated segment), not an implicit trust.
- mTLS cannot protect a raw AF_XDP packet path; it requires a TCP/TLS endpoint
  or a userspace stack. If the threat model includes an on-path/shared network,
  do not use AF_XDP for that traffic; use TCP + mTLS or a tunnel, and accept
  the performance/complexity cost.
- Token auth over AF_XDP still has replay/capture considerations: the token
  travels in the payload; a compromised link/host can capture it. Use short
 -lived/session credentials, rotation, and policy; the current design's constant
 -time compare and no-token-logging rules still apply.
- XDP/AF_XDP traffic may bypass netfilter/iptables/nftables, conntrack, and the
  TCP stack for redirected traffic. Do not assume existing firewall rules
  protect it; use interface/VLAN/namespace isolation, explicit eBPF policy, and
  security review. This is a common operational surprise.

#### 4.4.4 Crash isolation and fallback

- The plugin is a separate process/container; the core does not load it into its
  address space. A plugin crash/OOM/RCE must not corrupt the core. The core
  treats the plugin as optional and falls back to `ggml-rpc`/TCP/Unix or returns
  a clear error per policy.
- The XDP program runs in the kernel; a plugin crash does not unload it. If the
  XSK/UXS mapping is gone, traffic redirected to it may be dropped. Design
  supervision: health/watchdog, detect dead XSK, update the XDP/XSKMAP or switch
  to a safe fallback program/behavior, reinitialize, and alert. Do not assume
  the kernel will "fail open" to the normal stack; verify behavior on the
  target kernel/driver (this is a test item).
- Control plane vs data plane: health/metrics/config can remain on the
  authenticated Unix/TCP control plane. If the data plane is down, the core can
  continue over the control/backend path or fall back; define what "degraded"
  means and what the core does. Avoid a single shared failure domain.
- Fallback: plugin down → core uses `ggml-rpc` (default) or another configured
  transport; AF_XDP attach/driver failure → plugin reports unhealthy and core
  falls back; fallback failure → clear error/retry/alert, not core crash. The
  fallback must be tested for correctness, latency, and state (do not assume
  in-flight work survives; requests may be ambiguous).
- Version/config mismatch → clear error, no silent behavior change; support
  rolling upgrades/dual-read where needed. Keep the current Unix/TCP path
  working throughout.

### 4.5 Phased implementation plan

| Phase | Scope | Entry criteria | Exit criteria | Rollback |
| --- | --- | --- | --- | --- |
| 0 — Design/harness (this) | Design doc, `bench_transport.py`, method/baseline, non-goals | Spec/ownership boundaries | Design reviewed; harness works with old/new binaries; baseline recorded; no AF_XDP claims | N/A (docs/harness only) |
| 1 — Production IPC (no AF_XDP) | 0.2.0 JSON-RPC/ops per spec, conformance, harness in CI | Phase 0; core/tests/packaging workstreams | `make verify` green; conformance green; TCP NODELAY regression fixed; harness passes unprivileged | Revert protocol/ops commits; keep fallback |
| 2 — Lab AF_XDP transport | XDP program, UMEM/rings, framing/session, echo/ping, metrics, stub fallback; no core integration | Hardware/privileged runner; kernel/driver matrix; security review started | Correctness/fault-injection/short-soak pass; deterministic; no crashes/hangs; documented zero-copy vs copy; no perf gate | Disable feature; keep existing transport |
| 3 — Integration/GA | Core/plugin integration behind a flag, auth model, fallback, soak, benchmark vs ggml-rpc/TCP, security/perf review, runbook | Phase 2 exit; target hardware; performance/security gates | Benchmarks meet provisional gates; soak clean; docs/runbook; rollback tested; GA decision | Feature flag off; core/plugin fallback; retain old path |

Phase 2 is experimental and separate from the production plugin where possible
(separate crate/component/branch or a disabled feature), so a buggy datapath
cannot take down the default path. Phase 3 requires an explicit performance and
security review; a feature flag and rollback plan are mandatory. No phase skips
the "unverified" label until the relevant tests run on the target hardware.

**Performance claim gate:** no AF_XDP performance claim (in docs, release notes,
or marketing) until Phase 3 benchmarks on the target topology/hardware show a
reproducible, gated result versus ggml-rpc/TCP, with the data and environment
recorded. If the result is "no significant gain," that is a valid outcome and
should be published; it may restrict AF_XDP to high-rate/bulk use or lead to not
shipping it.

### 4.6 Test plan

#### 4.6.1 Unit and state-machine tests (unprivileged)

- Framing: length 0, 1, max, max+1, truncated, extra bytes, multiple frames per
  read, partial frames across reads, invalid UTF-8, JSON with escaped newlines,
  large-but-legal payloads, chunk boundaries, reassembly timeouts, duplicate
  chunk ids, out-of-order chunks, max chunks/bytes.
- JSON-RPC: hello/ping/capabilities/health/metrics; api_version missing/1/2;
  auth on/off, missing/wrong/correct, auth in batches/notifications, constant-time
  behavior (not directly measurable; code review/tests), unknown method, invalid
  params, id types, malformed JSON, empty lines, batches (valid/empty/
  notifications/partial/order), notifications silence, parse errors, oversized
  frames, max connections, timeouts, graceful shutdown, socket mode/stale socket,
  ready file with `:0`, non-loopback without token exit 2, both flags exit 2.
- Session state machine: NEW/HANDSHAKE/READY/BUSY/CLOSING/CLOSED transitions,
  duplicate/unknown requests, timeouts, close during in-flight, reconnection,
  stale socket/ready-file handling, fallback transitions.
- Ring/UMEM state machine (test hooks or a simulated transport, no NIC): fill
  empty/full, CQ empty/full, TX full, UMEM no free blocks, completion before/after
  reuse, bounded waits, error codes, no deadlock, metrics counters.
- Retry/idempotency: idempotent retry, non-idempotent no-auto-retry, ambiguity,
  dedup hit/miss/expiry, retry budget, batch partial semantics, ordering/reorder
  buffer behavior.
- Fallback: plugin down, backend down, AF_XDP unavailable, version mismatch,
  auth failure; assert the core/plugin policy and that the default path still
  works.

#### 4.6.2 Privileged integration/self-hosted tests

- Require a privileged self-hosted runner with a supported NIC/VF and the target
  kernel/driver; GitHub-hosted runners are not adequate for AF_XDP. If the
  hardware/features are unavailable, the test must be skipped or marked
  "unverified" and fail closed in gated contexts — never silently pass.
- Setup/teardown: load/unload XDP, create/close XSKs, UMEM, rings, XSKMAP;
  verify no leftover program/socket/state; test reattach/reinit; test interface
  down/up and driver detach/reattach; test native vs generic, zero-copy vs copy,
  multi-queue, NUMA/hugepages/memlock.
- Functional: echo/ping and JSON-RPC over AF_XDP; framing/chunking/reassembly;
  batching/pipelining; auth; limits; metrics; zero-copy/copy behavior; compare
  packet counters to expected counts; verify the XDP program filters/drops as
  designed and that non-target traffic is unaffected.
- Performance is not a pass/fail criterion in Phase 2 correctness tests; record
  numbers, but do not gate on them until the benchmark plan is finalized.

#### 4.6.3 Fault injection

Each test must define expected behavior, bounded time, and metrics; the goal is
no hangs/crashes and predictable fallback.

- **Ring full:** stop draining fill/CQ; exhaust; verify drops/timeouts, counters,
  recovery when draining; TX ring full via backpressure; verify no infinite loop
  and no memory growth.
- **UMEM failure:** fault-injection hook/LD_PRELOAD or cgroup memory limit to
  fail mmap/registration/bind; verify clean startup/runtime error, no partial
  UMEM, fallback/restart, no leak.
- **Driver detach:** detach/remove the NIC/VF/driver; verify XDP detach/errors,
  XSK cleanup, app detection, reinit with backoff, fallback; recreate and
  recover.
- **Interface down/up:** `ip link set down/up`; verify no tight retries, link
  detection, rebind, recovery, metrics.
- **Loss:** netem/XDP drop/TC; verify retries for idempotent requests, non-idempotent
  surfacing/ambiguity, dedup, metrics; test burst and sustained loss.
- **CPU starvation:** cgroup CPU quota/`nice`/`taskset`; verify latency tail,
  watchdog, no deadlock, fallback/throttle, recovery.
- **Memory pressure:** cgroup/memory limits; verify UMEM/queue allocation failures,
  no core crash (separate process), bounded fallback, cleanup.
- **Process kills:** plugin `kill -9`, client kill; verify EOF/timeout, cleanup,
  stale socket/ready file handling, reconnect, core not hung; test restart/race.
- **Link flap/reorder/duplicate:** synthetic frames or test hooks; verify
  reassembly, dedup, ordering/timeout, no double-apply for non-idempotent ops.
- **Protocol/limit faults:** oversized frame, max connections, auth failures,
  version mismatch, malformed batches, partial reads/writes, graceful shutdown
  during in-flight; verify errors/codes and cleanup.

#### 4.6.4 Soak

- 24 hours minimum, 72 hours preferred on target hardware, with mixed sizes,
  reconnects, restarts, batches/pipelining, and background load; run
  fault-injection/chaos (link flap, CPU throttle, restarts) in a separate
  schedule so latency results are interpretable.
- Pass criteria: no OOM/hangs/crashes; FD/thread/UMEM/RSS/stable within a
  defined leak threshold; p95/p99 drift bounded; fallback counts explainable;
  logs/traces free of secrets; recovery after faults; clean shutdown/leftovers.
- Repeat after driver/kernel/firmware updates; document configuration.

#### 4.6.5 Packet captures and observability

- AF_XDP redirected traffic may bypass the normal stack, so `tcpdump` on the
  interface may show nothing (or only non-redirected traffic). Absence in
  tcpdump is expected and not proof of failure. Use:
  - fallback TCP/UNIX path: `tcpdump`/wireshark for JSON framing (newline or
    length-prefixed, as implemented);
  - AF_XDP data path: XDP/AF_XDP tracepoints, `bpftool`/xdp-tools, driver/NIC
    counters (`ethtool -S`), AF_XDP stats, and a mirror/SPAN port if available;
  - application counters/structured logs for frames, bytes, drops, retries,
    reassembly, and latency; correlate timestamps/ids.
- Capture policy: no secrets/tokens/bodies in captures/logs at info; sanitize or
  use test traffic; store pcaps only in CI artifacts with retention, not in git.
- Verify counters add up (received/transmitted/completed/dropped) and that a
  capture failure does not mask a functional failure; include a "capture
  unavailable" result in reports rather than an implicit pass.

## 5. Benchmark plan vs ggml-rpc/TCP on target hardware

### 5.1 What to compare and why

- **ggml-rpc:** the default production backend/transport baseline. This is the
  comparison that matters for users. The plugin's job is to improve or match the
  end-to-end path without regressing correctness.
- **TCP (loopback/remote as applicable):** a reference for the TCP stack's
  congestion control/retransmission/ordering and a lower-level transport
  comparison. It is not the default backend; do not present TCP as production.
- **Unix socket:** local IPC reference (often very low latency; not comparable
  to network paths).
- **AF_XDP (future):** the candidate; test copy and zero-copy, different ring
  sizes/poll modes, and topologies. Measure the transport alone (echo/ping) and
  an end-to-end JSON/backend path separately; transport gains may not translate
  to inference-dominated latency.
- **Current JSON-RPC/Unix/TCP:** the 0.1.0/0.2.0 behavior, including the known
  TCP NODELAY regression and the harness's Python overhead.

### 5.2 Metrics

| Metric | Why | How |
| --- | --- | --- |
| p50/p90/p99/max latency (client and, if available, server) | Tail matters; averages hide regressions | Harness phases; multiple runs; report distribution |
| Throughput (ops/s, requests/s, bytes/s, Gbps) | Capacity/throughput | Measured windows; pipelined/batched variants |
| CPU (user/sys/cycles/instructions, % per request/core) | Cost/efficiency; AF_XDP may trade CPU for latency | `perf stat`, `pidstat`/`mpstat`, cgroup CPU; pin/isolate |
| Packets/sec and frames RX/TX | Whether the datapath is actually packet-bound | `ethtool -S`, AF_XDP counters, tracepoints |
| Syscalls/context switches/request | Overhead indicators | `perf`, `strace -c` (careful), `/proc` |
| Memory/RSS/UMEM/FDs/leaks | Stability/cost | Soak/alloc counters; cgroup |
| Drops/ring full/timeouts/retries/dedup/errors | Correctness under load/failure | App/kernel counters; fault injection |
| Latency under concurrency/load (1/8/64 clients, pipeline/batch) | Tail and contention | Matrix; interleaved runs |
| Copy/zero-copy mode and backend path | Attribution | Explicit modes; raw-frame vs JSON vs end-to-end |

Include payload sizes (e.g., 32 B ping, 1 KiB, 16 KiB, 256 KiB, 1 MiB, and a
large chunked case), batch sizes (1/16/64), pipeline windows (1/8/32/128),
concurrency (1/8/64), and modes (copy/zero-copy, busy poll/epoll). Test both
transport-only and end-to-end with the real backend; do not conflate them.

### 5.3 Method and controls

- Same client/harness and wire semantics across candidates where possible; extend
  the harness with an explicit AF_XDP transport later, with the same request
  ids/timeouts/aggregation so numbers are comparable.
- Fix the environment: hardware, CPU model/topology, kernel, driver/firmware,
  NIC/interface/queues, NUMA, hugepages/memlock, build flags, compiler, and
  background load. Record them; repeat on at least two configurations if
  possible.
- Pin/isolate CPUs where appropriate, set frequency/power settings deliberately
  (record), warm up, and run interleaved A/B/A/B or randomized order to reduce
  drift/thermal bias. Use multiple runs (e.g., 5+), report median and spread,
  and do not gate on a single run.
- Measure with and without JSON parse/serialization and with the real backend to
  attribute the transport cost. Use `perf`/`bpftrace`/counters for copies,
  packets, syscalls, and stalls; verify zero-copy is actually active (bind/
  driver counters), not assumed.
- Test failure/load conditions separately (loss/latency via netem, CPU
  starvation, link flaps) rather than mixing them into clean latency numbers;
  report both clean and degraded behavior.
- For the current harness: it measures TCP/Unix with a Python client; it does
  not measure AF_XDP or zero-copy. Its absolute numbers include client overhead.
  Re-run against 0.2.0 after the TCP_NODELAY fix, and use the same harness for
  future transport modes.

### 5.4 Provisional regression gates (not claims)

Set gates after baselines exist on the target hardware; the following are
provisional and must be reviewed. Example policy:

- **Latency:** no p99 regression vs TCP greater than a small tolerance (e.g.,
  10%) and a meaningful improvement vs ggml-rpc for the target workload; if AF_XDP
  is not faster at small messages, do not claim a win; consider limiting use to
  high-rate/bulk cases. Report p50/p99/max and dispersion.
- **Throughput:** not lower than TCP/ggml-rpc for the target workload; CPU per
  request not higher than the baseline if the goal is efficiency.
- **Correctness/stability:** all correctness/fault/soak gates pass; zero
  unexplained drops/timeouts in clean tests; memory/FDs stable; fallback works.
- **Repeatability:** 3+ consecutive runs (or 5 with dispersion) meeting gates on
  the same hardware; no single-run gates; aborts on noise/config mismatch.
- **CI:** unprivileged hosted runners can gate the TCP/UNIX harness and
  conformance (including the NODELAY regression). Privileged AF_XDP benchmarks
  run on self-hosted hardware as a separate workflow/artifact, not a merge gate
  until the harness/thresholds are stable. Publish raw data/artifacts with
  retention and a concise summary in the PR/release notes; do not commit bulky
  logs/pcaps.

These thresholds are placeholders, not measurements. The design explicitly does
not assume AF_XDP wins; a null result is acceptable and should be documented.

## 6. Non-goals, risks, and open questions

### 6.1 Non-goals (recap)

- No AF_XDP implementation/claim in this workstream; no default switch; no
  public exposure beyond trusted/isolated links; no mTLS/encryption on the raw
  path; no exactly-once/transactions; no universal kernel/driver support; no
  breaking core contract without negotiation.

### 6.2 Risks

| Risk | Why it matters | Mitigation/next step |
| --- | --- | --- |
| Kernel/driver/NIC do not support zero-copy or native XDP | Fast path unavailable or much slower; generic/SKB mode may not meet goals | Lab matrix; explicit copy/zero-copy capabilities; force-or-fail policy; document unsupported combos; consider not shipping |
| JSON-RPC/serialization dominates; transport gains are small | AF_XDP may not improve end-to-end latency/throughput | Measure transport vs end-to-end; raw-frame vs JSON; batch/bulk use cases; set expectations |
| AF_XDP bypasses TCP congestion control/fairness; loss on shared links | Retransmissions/retry amplification, poor fairness, tail latency | Dedicated link; explicit credits/congestion control; load tests; compare with TCP; do not expose to shared networks |
| Loss/reorder/duplicates/ambiguous timeouts | Retry storms, double-apply, hangs | Idempotency keys/dedup, bounded retries, explicit unknown outcomes, circuit breakers, tests |
| Privilege/security: caps, seccomp, UMEM privacy, XDP bypassing netfilter | Escalation/data leakage/policy bypass | Dedicated user, narrow caps, seccomp/sandbox, security review, per-session UMEM/zeroing, network isolation, test |
| Crash/fallback correctness | XSK drop, stale state, core unavailable | Supervision/reinit, control/data plane separation, fail-open/fail-closed policy, fault tests, runbook |
| Operational complexity: memlock/hugepages/NUMA/ring tuning | Deployments fail or underperform; silent fallbacks | Documented prerequisites, preflight checks, metrics, runbook, stage/rollout |
| Test infrastructure cost | Privileged hardware/hard to get; unverified claims | Self-hosted runner, lab matrix, explicit unverified status, skip/fail-closed rules |
| AGPL/licensing/process boundary | Separate process/no linking; compliance | Keep separate process, legal review, do not link into core; document |
| Performance may not improve | Opportunity cost | Phase 2/3 measurement and a "no gain" outcome; gate before GA |

### 6.3 Open questions (resolve before Phase 2 implementation)

1. **Topology/endpoints:** core↔plugin, plugin↔backend, or plugin↔peer? Which
   interface/link (physical/VF/namespace/veth) and is it dedicated? Loopback
   is not assumed.
2. **Integration profile:** proxy (core stays Unix/TCP) or direct AF_XDP in the
   core? Recommend proxy first; direct requires core changes/security review.
3. **Wire version:** length-prefixed JSON only, or typed/chunked frames? Chunk
   encoding (base64 vs raw), max frame/message, and how zero-copy interacts
   with parsing.
4. **Reliability policy:** at-most-once vs optional idempotency keys; dedup
   durability; retry budget; batch atomicity (documented non-atomic); behavior
   of notifications under backpressure.
5. **Flow control:** in-band credits vs a separate control path; initial windows;
   drop vs error policy; interaction with TCP/backend backpressure.
6. **Privilege/caps:** exact cap set per kernel/version; whether to drop caps
   after setup; seccomp allowlist; systemd/container policy; memlock/hugepages.
7. **Zero-copy policy:** opt-in vs default; force-or-fail vs fallback; how to
   verify ZC active; mixed directions; multi-buffer support.
8. **Auth on AF_XDP:** session token vs per-request; replay/rotation; control
   plane separation; threat model for a dedicated link.
9. **Metrics/telemetry:** exact counters/labels, sampling, safe logs, capture
   strategy; privacy.
10. **Benchmark topology/hardware:** which NIC/kernel/driver/queue/NUMA config
    is representative; how to handle unavailable hardware (unverified/fail-closed).

## 7. What remains for a real AF_XDP implementation

This workstream delivers the design and harness only. A real implementation would
need, at minimum:

1. **Lab prerequisites:** target kernel/driver/NIC/queue/NUMA/hugepage/memlock
   validation; a privileged self-hosted runner; a documented reference topology;
   preflight checks for XDP/ZC/features; a rollback/cleanup procedure.
2. **XDP program:** load/attach/detach, filtering/redirect policy, XSKMAP
   management, versioning/rollback, verifier/safety, metrics/tracepoints, and
   behavior when the XSK/plugin is down.
3. **AF_XDP/UMEM/rings:** socket/UMEM/ring setup, bind modes (copy/zero-copy),
   ring sizing/policy, NUMA/hugepages/memlock, ownership/completion handling,
   multi-buffer if used, and robust error/cleanup paths.
4. **Poll/worker:** per-queue/core scheduling, busy poll/epoll, batching, timeouts,
   backpressure, starvation/fault behavior, metrics.
5. **Framing/session:** length-prefixed frames (or a finalized wire version),
   chunking/reassembly, hello/handshake, ids/ordering, credits/flow control,
   dedup/idempotency, limits, error mapping, metrics.
6. **JSON-RPC/auth/backend:** parser/dispatcher, constant-time auth (or the
   agreed session auth), limits/batches/notifications, ggml-rpc client/timeouts,
   circuit breaker, and no coupling of AF_XDP liveness to backend liveness.
7. **Fallback/supervision:** plugin/XDP/XSK failure detection, reinit, control
   plane separation, core fallback to ggml-rpc/TCP/Unix, fail-open/fail-closed
   policy, health/readiness, restart, runbook.
8. **Tests:** the unit/state-machine, privileged integration, fault-injection,
   soak, capture, and compatibility tests in Section 4.6, plus the benchmark
   harness extension for AF_XDP frames/modes. Include "unverified" handling when
   hardware/features are unavailable.
9. **Benchmarks:** the Section 5 plan on target hardware, transport-only and
   end-to-end, copy/zero-copy, clean/degraded, provisional gates, raw data
   artifacts, and a documented null-result path.
10. **Security/ops review:** threat model, seccomp/sandbox, caps/memlock, UMEM
    privacy/zeroing, XDP policy/firewall bypass, logging/capture hygiene,
    rollout/rollback, licensing/process boundary.
11. **Docs/contract updates:** additive capabilities/metrics if needed, version
    negotiation, README/runbook, and removal of the "not implemented" status only
    when the implementation and gates are real.

Until then, the correct status is: **designed, benchmarked only for TCP/Unix,
not implemented for AF_XDP, no performance claims.**

## 8. References and pointers

- Phase 1 implementation spec: `/tmp/afxd-phase1-spec.md` (CLI, JSON-RPC,
  limits, auth, tests, ownership boundaries).
- Linux kernel documentation: AF_XDP, XDP programs, BPF, and the relevant
  networking docs (kernel.org/docs); driver/NIC documentation for the chosen
  hardware; DPDK's AF_XDP PMD documentation for feature/version notes; the
  xdp-project tutorials for setup/debug patterns. Verify versions/features on
  the target kernel rather than relying on secondhand summaries.
- The current scaffold (`src/main.rs`, `src/ipc.rs`) and the 0.1.0 `hello`
  response; the 0.2.0 spec's methods/limits/auth/metrics for the IPC contract.
- `bench/bench_transport.py` and `bench/README.md` for the TCP/Unix harness and
  baseline methodology.

## 9. Quick decision summary

- AF_XDP is optional, not default; the control/plugin boundary stays JSON-RPC
  over Unix/TCP unless a separate, reviewed integration changes it.
- Keep JSON-RPC semantics; propose length-prefixed frames for AF_XDP, with
  explicit chunking/limits and negotiation; do not silently mix framings.
- Assume loss/reorder/duplicates and ambiguous outcomes; provide idempotency
  keys/dedup and bounded retries; no exactly-once guarantee.
- Implement explicit flow control/credits and bounded queues; AF_XDP has no TCP
  congestion control; do not treat a dedicated link as license to ignore
  backpressure.
- Support copy and zero-copy modes, with capability advertisement and
  force-or-fail policy; measure whether ZC is actually active; zero-copy is not
  zero-parsing.
- Use a dedicated user + narrow ambient capabilities + seccomp/sandbox; no root
  core; token/mTLS and AF_XDP privilege are separate; mTLS cannot terminate on
  the raw path; authenticate at the application layer or use a trusted isolated
  link, and do not expose AF_XDP to untrusted networks.
- Fault injection, soak, captures, and privileged self-hosted tests are required
  before any performance claim; hardware/features unavailable means
  "unverified," not "passed."
- Benchmark against ggml-rpc (production) and TCP (reference), with p50/p99,
  throughput, CPU, packets/sec, and provisional gates; a null result is valid.
- No AF_XDP performance/zero-copy claim until Phase 3 measured, gated results
  exist on the target topology.
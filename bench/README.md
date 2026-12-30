# Transport benchmark harness

`bench_transport.py` is a stdlib-only Python harness for the JSON-RPC 2.0
transport of `mohawk-fabric-afxd`. It starts the built binary, waits until the
listener is ready, and measures sequential and pipelined request latency and
throughput over a Unix socket and/or loopback TCP.

**This harness measures the JSON-RPC/IPC transport only.** It does not implement
or exercise an AF_XDP datapath, does not test zero-copy, and makes no AF_XDP
performance claim. AF_XDP is a separate, privileged, hardware-dependent design
(see [`../docs/AF_XDP_DESIGN.md`](../docs/AF_XDP_DESIGN.md)).

## Requirements

- Linux (the harness uses Unix sockets and `os.uname()`).
- Python 3.8+ with only the standard library.
- A built `mohawk-fabric-afxd` release binary. Build with:

  ```sh
  cargo build --release
  # or point at an existing binary:
  #   /tmp/afxd-review/target/release/mohawk-fabric-afxd
  ```

- No root or special privileges are needed for the Unix/TCP modes. The harness
  binds loopback or a temporary Unix socket path and cleans up after itself.

## Usage

```sh
# Both transports, 3000 measured requests per phase plus warmup
python3 bench/bench_transport.py \
  --binary ./target/release/mohawk-fabric-afxd \
  --transport both --requests 3000 --warmup 500 --pipeline 32

# JSON output (single object on stdout; useful for CI artifacts)
python3 bench/bench_transport.py --binary BIN --transport both --json

# Also write the JSON document
python3 bench/bench_transport.py --binary BIN --json --out bench-results.json

# TCP only, quick smoke
python3 bench/bench_transport.py --binary BIN --transport tcp \
  --requests 500 --warmup 100 --pipeline 16

# Regression gates (exit 3 when a gate fails; JSON is still printed)
python3 bench/bench_transport.py --binary BIN \
  --max-p50-us 500 --max-p99-us 5000 --min-throughput 20000
```

Options:

| Option | Default | Meaning |
| --- | --- | --- |
| `--binary PATH` | `$AFXD_BENCH_BINARY` or `./target/release/mohawk-fabric-afxd` | Server executable to start |
| `--transport tcp\|unix\|both` | `both` | Transports to benchmark |
| `--requests N` | 3000 | Measured requests per phase |
| `--warmup N` | 500 | Unmeasured warmup requests per phase |
| `--pipeline N` | 32 | In-flight window for the pipelined phase (sequential always uses window 1) |
| `--method NAME` | `ping` | JSON-RPC method (both 0.1.0 and 0.2.0 build `ping`) |
| `--op-timeout SEC` | 10 | Socket timeout per phase |
| `--ready-timeout SEC` | 10 | Server startup/ready timeout |
| `--stop-timeout SEC` | 5 | SIGTERM wait before SIGKILL |
| `--bind-host HOST` | `127.0.0.1` | Loopback bind host for TCP |
| `--json` | off | Print one JSON document to stdout |
| `--out PATH` | none | Also write the JSON document |
| `--max-p50-us`, `--max-p99-us`, `--min-throughput` | none | Optional regression gates |

Exit codes: `0` success and gates passed, `1` benchmark/runtime failure,
`2` usage error, `3` a regression gate failed.

## How it works

1. **Launch.** The harness probes the binary's `--help` for `--ready-file`.
   - If present (0.2.0 contract), it starts
     `--tcp 127.0.0.1:0 --ready-file <tmp>/ready` or
     `--socket <tmp>/afxd.sock --ready-file <tmp>/ready`, then parses the ready
     line (`tcp host:port` or `unix path`). For `--tcp :0` this gets the real
     assigned port.
   - If absent (0.1.0 scaffold), it starts TCP on a free port discovered by
     binding port 0 and closing it, or Unix on a fresh temporary socket path,
     and waits for a connect/socket probe. The JSON records
     `"launch_mode": "new-ready-file"` or `"legacy-fixed-port"` /
     `"legacy-socket"` so the baseline is never mistaken for the ready-file path.
2. **Handshake.** One `hello` request (id 0) is sent outside the measurement.
   The harness records `version`, `api_version` (null on 0.1.0),
   `active_transport` (null on 0.1.0), and `zero_copy`.
3. **Measure.** Per phase: warmup, then measured requests.
   - *Sequential*: send one request, wait for its response, repeat. The
     per-op latency is send-to-full-response wall time (one RTT).
   - *Pipelined*: send up to `--pipeline` requests, read that many replies,
     repeat. Per-op latency is the window's aggregate wall time divided by the
     window; this is a throughput/tail-under-load number, not a per-response
     completion timestamp. Responses are matched by id, so out-of-order replies
     are accepted.
   - **Pipelining probe:** before the measured pipelined phase, the harness
     sends up to 8 requests on a scratch connection and reads all replies,
     matching ids and tolerating out-of-order responses. If the server does not
     complete a window, the harness warns, records
     `pipelining.supported: false` / `effective_window: 1`, and runs the
     pipelined phase with window 1 rather than hanging or reporting a fabricated
     throughput. The in-review 0.2.0 build under test does not complete a
     pipelined window (it handles one request per connection/times out), so its
     pipelined phase is window 1 and is labeled as such; 0.1.0 and the mock
     server support real pipelining.
   Every response is validated for `jsonrpc: "2.0"`, the expected id (strict
   for sequential, set-based for pipelined), and absence of an `error`; a
   protocol failure aborts the phase with exit 1.
4. **Report.** Nearest-rank p50/p90/p99/max plus mean, ops/s, byte counts, and
   total wall time, per phase and transport. Text mode prints a summary;
   `--json` prints one machine-readable document (including binary sha256,
   host/kernel, options, per-transport hello data, and gate checks).
5. **Cleanup.** Every server is started in its own process session. On exit the
   harness sends SIGTERM to the process group, waits, then SIGKILLs if needed,
   closes the log, and removes the temporary directory (ready file, socket,
   log). If no transport completes, or a gate fails, cleanup still runs and the
   exit code reflects the failure. The harness uses a fresh temp directory per
   transport, so it does not touch a stale production socket; it never reuses
   a path it did not create.

## Measurement caveats

- **Loopback, one client, one connection per phase.** No switch, WAN, multi-flow,
  multi-queue, or concurrent-client load. Results are for relative regression
  comparisons, not network benchmarking.
- **Client overhead is included.** The client is Python and serializes/
  deserializes JSON; absolute numbers include harness, JSON-RPC, and server
  costs. Use same-harness comparisons across builds, not isolated kernel
  microbenchmarks.
- **TCP_NODELAY is the variable under test.** The harness deliberately does not
  set `TCP_NODELAY` on the client. The 0.1.0 build does not set it on the
  server, and this run reproduces the spec's ~41 ms old TCP sequential
  regression (Unix is ~16 µs); the 0.2.0 in-review build sets it and measures
  ~35 µs sequential TCP. A pipelined window can hide the per-response RTT, so
  compare sequential p50 for the latency regression and pipelined ops/s for
  throughput.
- **Pipelined latency is a window aggregate.** With window N, each reported
  per-op value is (window wall time)/N. p50/p99 describe the pipelined
  workload, not individual reply completion; use sequential p50/p99 for
  per-RTT latency.
- **No authentication.** The harness assumes an unauthenticated loopback
  listener. Auth-enabled builds need an `--auth-token`/env extension (not
  implemented here) before they can be benchmarked through this harness.
- **Only `ping` (and other existing methods) are exercised.** The harness does
  not test large payloads, batching, backpressure, or failure modes; those
  need separate tests/fault injection described in the design document.
- **AF_XDP is out of scope.** When a real AF_XDP datapath exists, add an
  explicit AF_XDP transport mode and a frame-size/batching matrix. Do not
  reuse this JSON newline framing blindly if the datapath uses length-prefixed
  frames or binary payloads; the harness's client/server lifecycle and metrics
  can be reused, but the wire contract must be negotiated.

## Baseline snapshot (0.1.0 scaffold, not AF_XDP)

Measured 2026-12-30 on this workspace: Linux 7.0.0-56-generic, 4-core Intel
N97, 14 GiB RAM, release build of the 0.1.0 scaffold (sha256
`5d75eadf7254513e5d6de1f0673a407ed66f378018dee328c1054efa2ebbe452`),
`--requests 1000 --warmup 500 --pipeline 32`, method `ping`, loopback.
Raw JSON was written to `/tmp` and is intentionally not committed.

| Transport | Phase | ops/s | p50 | p99 | max |
| --- | --- | ---: | ---: | ---: | ---: |
| unix | sequential | 28,841 | 16.4 µs | 136.7 µs | 903.2 µs |
| unix | pipelined (window 32) | 99,371 | 3.6 µs* | 9.7 µs* | 10.6 µs* |
| tcp | sequential | 24.2 | 40,961.9 µs | 42,455.2 µs | 46,954.3 µs |
| tcp | pipelined (window 32) | 752.4 | 1,275.8 µs* | 1,326.6 µs* | 5,102.9 µs* |

\* Pipelined values are window aggregates divided by the window; they are not
per-ping RTTs. The 41 ms TCP sequential number is the old scaffold's known
TCP latency regression (the build does not set `TCP_NODELAY`); Unix does not
have Nagle. Re-run for every build and record the new numbers here; do not
treat this table as an AF_XDP or zero-copy result. The 0.1.0 binary has no
`api_version`/`active_transport` in `hello` and no metrics/limits, which the
harness reports as null.

### Also measured: in-review 0.2.0 build (not a release)

The `/tmp/afxd-review` build `0.2.0` (sha256 `c1642cd635d177a045c82f4411f6211ba8348a4e46546fa5ade0d61fcdc9a7f`, uncommitted core work; not a release, and it may change) was run with the same 1000/500/32 settings:

| Transport | Phase | ops/s | p50 | p99 | max |
| --- | --- | ---: | ---: | ---: | ---: |
| unix | sequential | 36,452 | 16.4 µs | 39.8 µs | 87.1 µs |
| unix | pipelined (probe failed, window 1) | 32,158 | 16.9 µs | 38.9 µs | 102.7 µs |
| tcp | sequential | 18,515 | 35.0 µs | 135.9 µs | 502.6 µs |
| tcp | pipelined (probe failed, window 1) | 18,201 | 35.2 µs | 115.3 µs | 696.8 µs |

Its pipelining probe times out (it does not complete a multi-request window on
one connection), so the harness flags `pipelining.supported=false` and falls
back to window 1 rather than reporting a fake pipelined number. This is a
datapath-free IPC build, not AF_XDP; re-run against a fixed build before using
it as a baseline.

## CI and future use

- Unprivileged hosted runners can run the Unix/TCP smoke and regression checks.
  AF_XDP tests require a privileged self-hosted runner with a supported NIC or
  VF and must not be added to hosted workflows; if hardware is unavailable the
  test should be skipped or failed closed as "unverified", never silently pass.
- Keep raw benchmark output in CI artifacts with retention, not in git. This
  directory contains code and method documentation only; bulky logs/pcabs are
  not committed.
- Gate thresholds should start as comparisons against the previous build on the
  same hardware, not absolute numbers, until a stable baseline exists. The
  design document proposes the metric set and provisional gate logic.
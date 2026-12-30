#!/usr/bin/env python3
"""bench_transport.py -- JSON-RPC 2.0 transport benchmark for mohawk-fabric-afxd.

Stdlib-only harness. It starts a server binary, waits for the listener to be
ready (using --ready-file when the binary supports it, otherwise a fixed port
or a probed Unix socket path), and measures sequential and pipelined request
latency/throughput over a Unix socket and/or loopback TCP.

This harness measures the JSON-RPC/IPC transport only. It does not implement,
exercise, or benchmark an AF_XDP datapath and makes no zero-copy or AF_XDP
performance claims.

Usage:
    python3 bench/bench_transport.py --binary ./target/release/mohawk-fabric-afxd
    python3 bench/bench_transport.py --binary BIN --transport both \
        --requests 3000 --warmup 500 --pipeline 32 --json

Exit codes: 0 success (and gates passed), 1 runtime/benchmark failure,
2 usage error, 3 a regression gate failed.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from typing import Any, Dict, List, Optional, Sequence, Tuple

TOOL = "bench_transport"
SCHEMA = 1

DEFAULT_REQUESTS = 3000
DEFAULT_WARMUP = 500
DEFAULT_PIPELINE = 32
DEFAULT_OP_TIMEOUT_S = 10.0
DEFAULT_READY_TIMEOUT_S = 10.0
DEFAULT_STOP_TIMEOUT_S = 5.0
MAX_LINE_BYTES = 8 * 1024 * 1024


class BenchError(RuntimeError):
    """A harness or server-side error that should abort the run."""


def utc_now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _percentile(sorted_values: Sequence[int], pct: float) -> int:
    """Nearest-rank percentile over an already-sorted sequence (nanoseconds)."""
    if not sorted_values:
        return 0
    rank = int(math.ceil((pct / 100.0) * len(sorted_values)))
    rank = max(1, min(len(sorted_values), rank))
    return sorted_values[rank - 1]


class LineReader:
    """Buffered line reader that never loses bytes between pipelined reads."""

    def __init__(self, sock: socket.socket) -> None:
        self._sock = sock
        self._buf = bytearray()

    def readline(self) -> bytes:
        while True:
            idx = self._buf.find(b"\n")
            if idx >= 0:
                line = bytes(self._buf[: idx + 1])
                del self._buf[: idx + 1]
                return line
            if len(self._buf) > MAX_LINE_BYTES:
                raise BenchError("response line exceeds the harness limit")
            chunk = self._sock.recv(65536)
            if not chunk:
                raise BenchError("connection closed while reading a response")
            self._buf.extend(chunk)


def _encode_request(method: str, request_id: int) -> bytes:
    request = {"jsonrpc": "2.0", "id": request_id, "method": method}
    line = json.dumps(request, separators=(",", ":"), ensure_ascii=False)
    return (line + "\n").encode("utf-8")


def _validate_response(line: bytes, expected_id: Optional[int] = None) -> Dict[str, Any]:
    try:
        response = json.loads(line)
    except json.JSONDecodeError as err:
        raise BenchError(f"invalid JSON response: {err}") from err
    if not isinstance(response, dict):
        raise BenchError("response is not a JSON object")
    if response.get("jsonrpc") != "2.0":
        raise BenchError(f"response jsonrpc is {response.get('jsonrpc')!r}, expected '2.0'")
    if expected_id is not None and response.get("id") != expected_id:
        raise BenchError(
            f"response id mismatch: expected {expected_id!r}, got {response.get('id')!r}"
        )
    if "error" in response:
        error = response["error"]
        code = error.get("code") if isinstance(error, dict) else None
        message = error.get("message") if isinstance(error, dict) else str(error)
        raise BenchError(f"server error {code}: {message}")
    if "result" not in response:
        raise BenchError("response has neither 'result' nor 'error'")
    return response


def _free_tcp_port() -> int:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])
    finally:
        sock.close()


def _split_host_port(address: str) -> Tuple[str, int]:
    # Addresses produced by this harness are either 127.0.0.1:PORT or [v6]:PORT.
    if address.startswith("["):
        end = address.find("]")
        if end < 0:
            raise BenchError(f"bad TCP address: {address}")
        host = address[1:end]
        rest = address[end + 1 :]
        if not rest.startswith(":") or not rest[1:].isdigit():
            raise BenchError(f"bad TCP address: {address}")
        return host, int(rest[1:])
    host, sep, port = address.rpartition(":")
    if not sep or not port.isdigit():
        raise BenchError(f"bad TCP address: {address}")
    return host, int(port)


class Server:
    """A server process plus the address it is listening on."""

    def __init__(
        self,
        binary: str,
        transport: str,
        workdir: str,
        bind_host: str,
        ready_timeout: float,
        stop_timeout: float,
    ) -> None:
        self.binary = binary
        self.transport = transport
        self.workdir = workdir
        self.bind_host = bind_host
        self.ready_timeout = ready_timeout
        self.stop_timeout = stop_timeout
        self.proc: Optional[subprocess.Popen] = None
        self.log_file = None
        self.log_path = os.path.join(workdir, "server.log")
        self.ready_path = os.path.join(workdir, "ready")
        self.address = ""
        self.launch_mode = ""

    # ---- lifecycle -----------------------------------------------------

    def __enter__(self) -> "Server":
        os.makedirs(self.workdir, exist_ok=True)
        self.start()
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.stop()

    def _spawn(self, args: Sequence[str]) -> subprocess.Popen:
        self.log_file = open(self.log_path, "wb")
        proc = subprocess.Popen(
            list(args),
            stdin=subprocess.DEVNULL,
            stdout=self.log_file,
            stderr=self.log_file,
            start_new_session=True,
            close_fds=True,
        )
        self.proc = proc
        return proc

    def log_tail(self, lines: int = 40) -> str:
        try:
            with open(self.log_path, "rb") as handle:
                data = handle.read().decode("utf-8", "replace")
        except OSError:
            return ""
        return "".join(data.splitlines(keepends=True)[-lines:])

    def stop(self) -> None:
        proc = self.proc
        if proc is not None and proc.poll() is None:
            try:
                os.killpg(os.getpgid(proc.pid), signal.SIGTERM)
            except (ProcessLookupError, PermissionError):
                proc.terminate()
            try:
                proc.wait(timeout=self.stop_timeout)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    proc.kill()
                try:
                    proc.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    pass
        if self.log_file is not None:
            try:
                self.log_file.close()
            except OSError:
                pass
            self.log_file = None
        shutil.rmtree(self.workdir, ignore_errors=True)

    # ---- startup -------------------------------------------------------

    @staticmethod
    def _supports_ready_file(binary: str) -> bool:
        """Cheap behavioral probe: does --help advertise --ready-file?"""
        try:
            proc = subprocess.run(
                [binary, "--help"],
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                timeout=5,
                check=False,
            )
        except (OSError, subprocess.SubprocessError):
            return False
        return b"--ready-file" in proc.stdout

    def _read_ready_line(self) -> Optional[str]:
        try:
            with open(self.ready_path, "rb") as handle:
                data = handle.read()
        except OSError:
            return None
        if not data:
            return None
        # The 0.2.0 contract writes atomically (temp + rename), so a complete
        # ready file may omit the trailing newline. Accept it instead of
        # waiting forever; a non-atomic partial write is not the contract.
        line = data.splitlines()[0].decode("utf-8", "replace").strip()
        return line or None

    def _wait_ready(self, kind: str) -> str:
        deadline = time.monotonic() + self.ready_timeout
        while time.monotonic() < deadline:
            if self.proc is not None and self.proc.poll() is not None:
                raise BenchError(
                    f"server exited before ready ({kind}):\n{self.log_tail()}"
                )
            line = self._read_ready_line()
            if line is not None:
                parts = line.split(None, 1)
                if len(parts) != 2 or parts[0] != kind:
                    raise BenchError(
                        f"ready file has unexpected line {line!r} (expected {kind} ...)"
                    )
                address = parts[1].strip()
                if not address:
                    raise BenchError(f"ready file has an empty {kind} address")
                return address
            time.sleep(0.005)
        raise BenchError(f"timed out waiting for ready file {self.ready_path}")

    def _wait_tcp(self, port: int) -> str:
        deadline = time.monotonic() + self.ready_timeout
        address = f"{self.bind_host}:{port}"
        while time.monotonic() < deadline:
            if self.proc is not None and self.proc.poll() is not None:
                raise BenchError(
                    f"server exited during TCP startup on port {port}:\n{self.log_tail()}"
                )
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sock.settimeout(0.2)
            try:
                sock.connect((self.bind_host, port))
                return address
            except OSError:
                pass
            finally:
                sock.close()
            time.sleep(0.005)
        raise BenchError(f"timed out waiting for TCP port {port}")

    def _wait_unix(self, path: str) -> str:
        deadline = time.monotonic() + self.ready_timeout
        while time.monotonic() < deadline:
            if self.proc is not None and self.proc.poll() is not None:
                raise BenchError(
                    f"server exited during Unix startup on {path}:\n{self.log_tail()}"
                )
            if os.path.exists(path):
                sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                sock.settimeout(0.5)
                try:
                    sock.connect(path)
                    return path
                except OSError:
                    pass
                finally:
                    sock.close()
            time.sleep(0.005)
        raise BenchError(f"timed out waiting for Unix socket {path}")

    def _start_tcp(self) -> None:
        ready = self.ready_path
        if self._supports_ready_file(self.binary):
            self._spawn(
                [
                    self.binary,
                    "--tcp",
                    f"{self.bind_host}:0",
                    "--ready-file",
                    ready,
                ]
            )
            self.address = self._wait_ready("tcp")
            self.launch_mode = "new-ready-file"
        else:
            port = _free_tcp_port()
            self._spawn([self.binary, "--tcp", f"{self.bind_host}:{port}"])
            self.address = self._wait_tcp(port)
            self.launch_mode = "legacy-fixed-port"

    def _start_unix(self) -> None:
        path = os.path.join(self.workdir, "afxd.sock")
        ready = self.ready_path
        if self._supports_ready_file(self.binary):
            self._spawn(
                [self.binary, "--socket", path, "--ready-file", ready]
            )
            self.address = self._wait_ready("unix")
            self.launch_mode = "new-ready-file"
        else:
            self._spawn([self.binary, "--socket", path])
            self.address = self._wait_unix(path)
            self.launch_mode = "legacy-socket"

    def start(self) -> None:
        if self.transport == "tcp":
            self._start_tcp()
        elif self.transport == "unix":
            self._start_unix()
        else:  # pragma: no cover - guarded by argparse
            raise BenchError(f"unknown transport: {self.transport}")


def _connect(server: Server, timeout: float) -> socket.socket:
    if server.transport == "tcp":
        host, port = _split_host_port(server.address)
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.settimeout(timeout)
        sock.connect((host, port))
        return sock
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(timeout)
    sock.connect(server.address)
    return sock


def handshake(server: Server, timeout: float) -> Tuple[socket.socket, LineReader, Dict[str, Any]]:
    """Open a connection, complete a hello, and return the open session."""
    sock = _connect(server, timeout)
    reader = LineReader(sock)
    sock.settimeout(timeout)
    sock.sendall(_encode_request("hello", 0))
    response = _validate_response(reader.readline(), 0)
    result = response["result"]
    if not isinstance(result, dict):
        raise BenchError("hello result is not a JSON object")
    info = {
        "version": result.get("version"),
        "api_version": result.get("api_version"),
        "active_transport": result.get("active_transport"),
        "zero_copy": result.get("zero_copy"),
        "capabilities": result.get("capabilities"),
    }
    return sock, reader, info


def _sequential_once(
    sock: socket.socket,
    reader: LineReader,
    method: str,
    count: int,
    op_timeout: float,
    record: bool,
) -> Tuple[Optional[List[int]], int, int, float]:
    latencies: Optional[List[int]] = [] if record else None
    sent = 0
    received = 0
    request_id = 0
    sock.settimeout(op_timeout)
    started = time.perf_counter_ns()
    for _ in range(count):
        request_id += 1
        payload = _encode_request(method, request_id)
        before = time.perf_counter_ns()
        sock.sendall(payload)
        line = reader.readline()
        after = time.perf_counter_ns()
        sent += len(payload)
        received += len(line)
        _validate_response(line, request_id)
        if record:
            latencies.append(after - before)
    elapsed = (time.perf_counter_ns() - started) / 1e9
    return latencies, sent, received, elapsed


def _pipelined_once(
    sock: socket.socket,
    reader: LineReader,
    method: str,
    count: int,
    window: int,
    op_timeout: float,
    record: bool,
) -> Tuple[Optional[List[int]], int, int, float]:
    latencies: Optional[List[int]] = [] if record else None
    sent = 0
    received = 0
    request_id = 0
    remaining = count
    sock.settimeout(op_timeout)
    started = time.perf_counter_ns()
    while remaining > 0:
        size = min(window, remaining)
        payloads = []
        for _ in range(size):
            request_id += 1
            payload = _encode_request(method, request_id)
            payloads.append(payload)
            sent += len(payload)
        before = time.perf_counter_ns()
        for payload in payloads:
            sock.sendall(payload)
        lines = []
        for _ in range(size):
            line = reader.readline()
            lines.append(line)
            received += len(line)
        after = time.perf_counter_ns()
        expected_ids = set(range(request_id - size + 1, request_id + 1))
        seen_ids = set()
        for line in lines:
            response = _validate_response(line, None)
            response_id = response.get("id")
            if response_id not in expected_ids:
                raise BenchError(
                    f"unexpected response id {response_id!r}; "
                    f"expected one of {sorted(expected_ids)}"
                )
            if response_id in seen_ids:
                raise BenchError(f"duplicate response id {response_id!r}")
            seen_ids.add(response_id)
        if record:
            # Window aggregate split evenly across the in-flight requests.
            latencies.extend([(after - before) // size] * size)
        remaining -= size
    elapsed = (time.perf_counter_ns() - started) / 1e9
    return latencies, sent, received, elapsed


def _summary(
    latencies: List[int],
    sent: int,
    received: int,
    elapsed: float,
    method: str,
    window: int,
    warmup: int,
    phase: str,
) -> Dict[str, Any]:
    if not latencies:
        raise BenchError("no measurements recorded")
    ordered = sorted(latencies)
    return {
        "phase": phase,
        "method": method,
        "requests": len(latencies),
        "window": window,
        "warmup": warmup,
        "errors": 0,
        "total_seconds": elapsed,
        "ops_per_sec": len(latencies) / elapsed if elapsed > 0 else 0.0,
        "bytes_sent": sent,
        "bytes_received": received,
        "latency_ns": {
            "mean": sum(latencies) // len(latencies),
            "p50": _percentile(ordered, 50),
            "p90": _percentile(ordered, 90),
            "p99": _percentile(ordered, 99),
            "max": ordered[-1],
        },
        "latency_us": {
            "mean": round(sum(latencies) / len(latencies) / 1000.0, 3),
            "p50": round(_percentile(ordered, 50) / 1000.0, 3),
            "p90": round(_percentile(ordered, 90) / 1000.0, 3),
            "p99": round(_percentile(ordered, 99) / 1000.0, 3),
            "max": round(ordered[-1] / 1000.0, 3),
        },
    }


def _probe_pipelining(
    server: Server, method: str, window: int, timeout: float
) -> Tuple[bool, Optional[str]]:
    """Check that the server completes multiple in-flight requests on one connection.

    Some builds handle one request per connection; a pipelined phase would
    otherwise hang. A failed probe is recorded, not hidden: the caller falls
    back to window 1 and reports the limitation.
    """
    sock, reader, _info = handshake(server, timeout)
    try:
        payloads = [_encode_request(method, i) for i in range(1, window + 1)]
        for payload in payloads:
            sock.sendall(payload)
        expected_ids = set(range(1, window + 1))
        seen_ids = set()
        while len(seen_ids) < window:
            line = reader.readline()
            response = _validate_response(line, None)
            response_id = response.get("id")
            if response_id not in expected_ids:
                raise BenchError(
                    f"unexpected response id {response_id!r}; "
                    f"expected one of {sorted(expected_ids)}"
                )
            if response_id in seen_ids:
                raise BenchError(f"duplicate response id {response_id!r}")
            seen_ids.add(response_id)
        return True, None
    except Exception as err:  # noqa: BLE001 - probe result, not a fatal error
        return False, f"{type(err).__name__}: {err}"
    finally:
        sock.close()


def _run_phase(
    server: Server,
    phase: str,
    method: str,
    requests: int,
    warmup: int,
    window: int,
    op_timeout: float,
) -> Dict[str, Any]:
    sock, reader, _info = handshake(server, op_timeout)
    try:
        if warmup:
            if phase == "sequential":
                _sequential_once(sock, reader, method, warmup, op_timeout, record=False)
            else:
                _pipelined_once(
                    sock, reader, method, warmup, window, op_timeout, record=False
                )
        if phase == "sequential":
            latencies, sent, received, elapsed = _sequential_once(
                sock, reader, method, requests, op_timeout, record=True
            )
        else:
            latencies, sent, received, elapsed = _pipelined_once(
                sock, reader, method, requests, window, op_timeout, record=True
            )
        assert latencies is not None
        return _summary(
            latencies,
            sent,
            received,
            elapsed,
            method,
            window,
            warmup,
            phase,
        )
    finally:
        sock.close()


def run_transport(binary: str, transport: str, args: argparse.Namespace) -> Dict[str, Any]:
    workdir = tempfile.mkdtemp(prefix=f"afxd-bench-{transport}-")
    server = Server(
        binary=binary,
        transport=transport,
        workdir=workdir,
        bind_host=args.bind_host,
        ready_timeout=args.ready_timeout,
        stop_timeout=args.stop_timeout,
    )
    try:
        server.start()
        hello_sock, _reader, hello = handshake(server, args.op_timeout)
        hello_sock.close()

        probe_window = min(args.pipeline, 8)
        probe_timeout = min(3.0, max(1.0, args.op_timeout))
        pipelining_supported, probe_error = _probe_pipelining(
            server, args.method, probe_window, probe_timeout
        )
        effective_window = args.pipeline if pipelining_supported else 1
        if not pipelining_supported:
            print(
                f"warning: {transport}: pipelining probe failed ({probe_error}); "
                f"running the pipelined phase with window 1",
                file=sys.stderr,
            )

        sequential = _run_phase(
            server,
            "sequential",
            args.method,
            args.requests,
            args.warmup,
            1,
            args.op_timeout,
        )
        pipelined = _run_phase(
            server,
            "pipelined",
            args.method,
            args.requests,
            args.warmup,
            effective_window,
            args.op_timeout,
        )
        return {
            "transport": transport,
            "address": server.address,
            "launch_mode": server.launch_mode,
            "hello": hello,
            "pipelining": {
                "supported": pipelining_supported,
                "requested_window": args.pipeline,
                "effective_window": effective_window,
                "probe_window": probe_window,
                "probe_error": probe_error,
            },
            "sequential": sequential,
            "pipelined": pipelined,
        }
    except Exception:
        # Keep the server log for diagnosis; stop() removes the temp dir.
        print(server.log_tail(40), file=sys.stderr)
        raise
    finally:
        server.stop()


def _gate_checks(
    results: Dict[str, Dict[str, Any]], args: argparse.Namespace
) -> List[Dict[str, Any]]:
    checks: List[Dict[str, Any]] = []

    def add(name: str, ok: bool, detail: str) -> None:
        checks.append({"name": name, "passed": ok, "detail": detail})

    for transport, result in results.items():
        for phase in ("sequential", "pipelined"):
            stats = result[phase]
            label = f"{transport}/{phase}"
            if args.max_p50_us is not None:
                actual = stats["latency_us"]["p50"]
                add(
                    f"p50<={args.max_p50_us:g}us [{label}]",
                    actual <= args.max_p50_us,
                    f"p50={actual:g}us limit={args.max_p50_us:g}us",
                )
            if args.max_p99_us is not None:
                actual = stats["latency_us"]["p99"]
                add(
                    f"p99<={args.max_p99_us:g}us [{label}]",
                    actual <= args.max_p99_us,
                    f"p99={actual:g}us limit={args.max_p99_us:g}us",
                )
            if args.min_throughput is not None:
                actual = stats["ops_per_sec"]
                add(
                    f"throughput>={args.min_throughput:g}ops/s [{label}]",
                    actual >= args.min_throughput,
                    f"{actual:.1f}ops/s limit={args.min_throughput:g}ops/s",
                )
    return checks


def _resolve_binary(explicit: Optional[str]) -> str:
    if explicit:
        path = os.path.abspath(explicit)
    else:
        env = os.environ.get("AFXD_BENCH_BINARY")
        candidate = env or os.path.join(os.getcwd(), "target/release/mohawk-fabric-afxd")
        path = os.path.abspath(candidate)
    if not os.path.isfile(path):
        raise BenchError(
            f"binary not found: {path} (pass --binary or set AFXD_BENCH_BINARY)"
        )
    if not os.access(path, os.X_OK):
        raise BenchError(f"binary is not executable: {path}")
    return path


def build_payload(
    binary: str,
    results: Dict[str, Dict[str, Any]],
    errors: Dict[str, str],
    args: argparse.Namespace,
) -> Dict[str, Any]:
    versions = [
        result["hello"]
        for result in results.values()
        if isinstance(result.get("hello"), dict)
    ]
    first = versions[0] if versions else {}
    checks = _gate_checks(results, args)
    return {
        "tool": TOOL,
        "schema": SCHEMA,
        "generated_at": utc_now(),
        "host": {
            "platform": platform.platform(),
            "machine": platform.machine(),
            "cpus": os.cpu_count(),
            "kernel": os.uname().release,
        },
        "binary": {
            "path": binary,
            "sha256": sha256_file(binary),
            "size": os.path.getsize(binary),
            "version": first.get("version"),
            "api_version": first.get("api_version"),
        },
        "options": {
            "transport": args.transport,
            "requests": args.requests,
            "warmup": args.warmup,
            "pipeline": args.pipeline,
            "method": args.method,
            "op_timeout_s": args.op_timeout,
            "bind_host": args.bind_host,
        },
        "transports": results,
        "errors": errors,
        "gates": {"passed": all(check["passed"] for check in checks), "checks": checks},
    }


def print_text(payload: Dict[str, Any]) -> None:
    binary = payload["binary"]
    print("mohawk-fabric-afxd transport benchmark")
    print(
        "binary: {path} (sha256 {digest}, size {size}, version {version}{api})".format(
            path=binary["path"],
            digest=binary["sha256"][:16],
            size=binary["size"],
            version=binary.get("version") or "unknown",
            api=(
                f", api_version={binary['api_version']}"
                if binary.get("api_version") is not None
                else ""
            ),
        )
    )
    for transport, result in payload["transports"].items():
        print(
            "\n[{transport}] {address} (launch: {mode})".format(
                transport=transport,
                address=result["address"],
                mode=result["launch_mode"],
            )
        )
        pipelining = result.get("pipelining") or {}
        if pipelining and not pipelining.get("supported", True):
            print(
                "  note: server did not complete a pipelined probe; "
                f"pipelined phase uses window {pipelining.get('effective_window')}"
            )
        hello = result.get("hello") or {}
        if hello.get("version"):
            print(
                "  hello: version={version} api_version={api} transport={active}".format(
                    version=hello["version"],
                    api=hello.get("api_version") if hello.get("api_version") is not None else "-",
                    active=hello.get("active_transport") or "-",
                )
            )
        for phase in ("sequential", "pipelined"):
            stats = result[phase]
            latency = stats["latency_us"]
            print(
                "  {phase:11s} n={requests:6d} window={window:3d} "
                "{ops:10.1f} ops/s  p50={p50:9.3f}us p90={p90:9.3f}us "
                "p99={p99:9.3f}us max={max:9.3f}us errors={errors}".format(
                    phase=phase,
                    requests=stats["requests"],
                    window=stats["window"],
                    ops=stats["ops_per_sec"],
                    p50=latency["p50"],
                    p90=latency["p90"],
                    p99=latency["p99"],
                    max=latency["max"],
                    errors=stats["errors"],
                )
            )
    if payload["errors"]:
        print("\nerrors:", file=sys.stderr)
        for transport, error in payload["errors"].items():
            print(f"  {transport}: {error}", file=sys.stderr)
    gates = payload["gates"]
    print(f"\ngates: {'PASSED' if gates['passed'] else 'FAILED'}")
    if not gates["passed"]:
        for check in gates["checks"]:
            if not check["passed"]:
                print(f"  FAIL {check['name']}: {check['detail']}", file=sys.stderr)


def parse_args(argv: Optional[Sequence[str]] = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        prog="bench_transport.py",
        description=(
            "Benchmark the JSON-RPC 2.0 transport of mohawk-fabric-afxd over "
            "Unix sockets and loopback TCP. This does not test an AF_XDP datapath."
        ),
        epilog=(
            "The binary is started with --tcp 127.0.0.1:0 --ready-file when its "
            "help advertises --ready-file; otherwise the harness falls back to a "
            "fixed free port (TCP) or a probed socket path (Unix). All processes "
            "and temporary files are cleaned up on exit."
        ),
    )
    parser.add_argument(
        "--binary",
        default=None,
        help="path to the mohawk-fabric-afxd executable "
        "(default: $AFXD_BENCH_BINARY or ./target/release/mohawk-fabric-afxd)",
    )
    parser.add_argument(
        "--transport",
        choices=("tcp", "unix", "both"),
        default="both",
        help="transport to benchmark (default: both)",
    )
    parser.add_argument(
        "--requests",
        type=int,
        default=DEFAULT_REQUESTS,
        help=f"measured requests per phase (default: {DEFAULT_REQUESTS})",
    )
    parser.add_argument(
        "--warmup",
        type=int,
        default=DEFAULT_WARMUP,
        help=f"warmup requests per phase, not measured (default: {DEFAULT_WARMUP})",
    )
    parser.add_argument(
        "--pipeline",
        type=int,
        default=DEFAULT_PIPELINE,
        help=f"in-flight window for the pipelined phase (default: {DEFAULT_PIPELINE})",
    )
    parser.add_argument(
        "--method",
        default="ping",
        help="JSON-RPC method to benchmark (default: ping)",
    )
    parser.add_argument(
        "--op-timeout",
        type=float,
        default=DEFAULT_OP_TIMEOUT_S,
        help=f"per-phase socket timeout in seconds (default: {DEFAULT_OP_TIMEOUT_S:g})",
    )
    parser.add_argument(
        "--ready-timeout",
        type=float,
        default=DEFAULT_READY_TIMEOUT_S,
        help=f"server startup/ready timeout in seconds (default: {DEFAULT_READY_TIMEOUT_S:g})",
    )
    parser.add_argument(
        "--stop-timeout",
        type=float,
        default=DEFAULT_STOP_TIMEOUT_S,
        help=f"SIGTERM shutdown wait before SIGKILL in seconds (default: {DEFAULT_STOP_TIMEOUT_S:g})",
    )
    parser.add_argument(
        "--bind-host",
        default="127.0.0.1",
        help="loopback bind host for TCP (default: 127.0.0.1)",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="print a JSON document to stdout instead of a text summary",
    )
    parser.add_argument(
        "--out",
        default=None,
        help="also write the JSON document to this path",
    )
    parser.add_argument(
        "--max-p50-us",
        type=float,
        default=None,
        help="gate: fail if any phase p50 exceeds this many microseconds",
    )
    parser.add_argument(
        "--max-p99-us",
        type=float,
        default=None,
        help="gate: fail if any phase p99 exceeds this many microseconds",
    )
    parser.add_argument(
        "--min-throughput",
        type=float,
        default=None,
        help="gate: fail if any phase is below this many ops/s",
    )
    args = parser.parse_args(argv)
    if args.requests <= 0:
        parser.error("--requests must be positive")
    if args.warmup < 0:
        parser.error("--warmup must be non-negative")
    if args.pipeline <= 0:
        parser.error("--pipeline must be positive")
    if args.op_timeout <= 0 or args.ready_timeout <= 0 or args.stop_timeout <= 0:
        parser.error("timeouts must be positive")
    return args


def main(argv: Optional[Sequence[str]] = None) -> int:
    args = parse_args(argv)
    binary = _resolve_binary(args.binary)
    transports = ["unix", "tcp"] if args.transport == "both" else [args.transport]

    results: Dict[str, Dict[str, Any]] = {}
    errors: Dict[str, str] = {}
    for transport in transports:
        try:
            results[transport] = run_transport(binary, transport, args)
        except Exception as err:  # noqa: BLE001 - report and continue
            errors[transport] = f"{type(err).__name__}: {err}"
            print(f"error: {transport} transport failed: {err}", file=sys.stderr)

    if not results:
        print("error: no transport completed", file=sys.stderr)
        return 1

    payload = build_payload(binary, results, errors, args)
    encoded = json.dumps(payload, indent=2)
    if args.out:
        try:
            with open(args.out, "w", encoding="utf-8") as handle:
                handle.write(encoded + "\n")
        except OSError as err:
            print(f"error: cannot write --out {args.out}: {err}", file=sys.stderr)
            return 1
    if args.json:
        print(encoded)
    else:
        print_text(payload)

    if errors:
        return 1
    if not payload["gates"]["passed"]:
        return 3
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        print("interrupted", file=sys.stderr)
        sys.exit(130)
    except BenchError as err:
        print(f"error: {err}", file=sys.stderr)
        sys.exit(1)
#![cfg(unix)]
#![allow(dead_code)] // Shared harness: each test binary uses a subset of it.

//! Shared harness for the Mohawk Fabric AF_XDP Phase 1 conformance suite.
//!
//! Every test gets a unique temporary directory and its own server process, so
//! tests can run in parallel without shared sockets, ports, or files. The child
//! is killed and reaped and its directory removed in `Drop`, including when a
//! test panics; nothing depends on test execution order.

use serde_json::Value;
use std::fs;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Path of the binary under test (Cargo sets this for integration tests).
pub const BIN: &str = env!("CARGO_BIN_EXE_mohawk-fabric-afxd");

/// Token used by the authentication tests. Written without a trailing newline:
/// the spec does not require the server to trim a token file, so the tests do
/// not depend on that behavior.
pub const TOKEN: &str = "conformance-token-0123456789";

pub const READY_TIMEOUT: Duration = Duration::from_secs(5);
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);
const STDERR_CAP: usize = 256 * 1024;

// ---------------------------------------------------------------------------
// Temp directory cleanup
// ---------------------------------------------------------------------------

pub struct TempDir {
    path: PathBuf,
}

/// Directory for per-test temp dirs. `/tmp` is preferred when writable: Unix
/// socket paths are limited to `SUN_LEN` (108 bytes) and a deep `TMPDIR` (or a
/// probe path that races with parallel tests) can leave no room for the
/// per-test directory and socket. The probe is unique per call so parallel
/// tests cannot race it.
fn temp_root() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let fallback = std::env::temp_dir();
    let short = PathBuf::from("/tmp");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe = short.join(format!(
        ".mf-afxd-probe-{}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
        nonce
    ));
    if fs::create_dir(&probe).is_ok() {
        let _ = fs::remove_dir(&probe);
        return short;
    }
    fallback
}

impl TempDir {
    pub fn new(tag: &str) -> TempDir {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = temp_root().join(format!(
            "mf-afxd-{tag}-{}-{nonce}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path)
            .unwrap_or_else(|err| panic!("failed to create {}: {err}", path.display()));
        TempDir { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// Process lifecycle
// ---------------------------------------------------------------------------

pub struct Server {
    child: Option<Child>,
    dir: TempDir,
    socket: Option<PathBuf>,
    ready: Option<PathBuf>,
    addr: Option<SocketAddr>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_thread: Option<thread::JoinHandle<()>>,
}

impl Server {
    pub fn stderr(&self) -> String {
        let guard = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&guard).into_owned()
    }

    pub fn temp_dir(&self) -> &Path {
        self.dir.path()
    }

    pub fn socket(&self) -> &Path {
        self.socket
            .as_deref()
            .expect("server is not using a Unix socket")
    }

    pub fn ready_path(&self) -> Option<&Path> {
        self.ready.as_deref()
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr.expect("server has no TCP address")
    }

    pub fn child_id(&self) -> u32 {
        self.child.as_ref().expect("server child").id()
    }

    /// Wait for the child to exit, killing it first if it hangs.
    pub fn wait_exit(&mut self, timeout: Duration) -> ExitStatus {
        wait_exit(self.child.as_mut().expect("server child"), timeout)
    }

    /// Send SIGTERM and wait for a clean exit. Used by shutdown tests.
    pub fn terminate(&mut self) -> ExitStatus {
        let pid = self.child_id();
        let sent = Command::new("sh")
            .arg("-c")
            .arg(format!("kill -TERM {pid}"))
            .status();
        match sent {
            Ok(status) if status.success() => {}
            Ok(status) => panic!("failed to send SIGTERM to {pid}: {status}"),
            Err(err) => panic!("failed to run kill for {pid}: {err}"),
        }
        wait_exit(
            self.child.as_mut().expect("server child"),
            Duration::from_secs(10),
        )
    }

    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn spawn_stderr_thread(
        mut reader: BufReader<ChildStderr>,
    ) -> (Arc<Mutex<Vec<u8>>>, thread::JoinHandle<()>) {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let thread_buffer = Arc::clone(&buffer);
        let handle = thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut guard = thread_buffer.lock().unwrap_or_else(|e| e.into_inner());
                        let room = STDERR_CAP.saturating_sub(guard.len());
                        if room > 0 {
                            guard.extend_from_slice(&chunk[..n.min(room)]);
                        }
                    }
                }
            }
        });
        (buffer, handle)
    }

    pub fn connect(&self) -> Conn {
        let stderr = Arc::clone(&self.stderr);
        if let Some(socket) = &self.socket {
            let stream = UnixStream::connect(socket).unwrap_or_else(|err| {
                panic!(
                    "failed to connect to {}: {err}\nserver stderr:\n{}",
                    socket.display(),
                    self.stderr()
                )
            });
            Conn::unix(stream, stderr).expect("configure Unix connection")
        } else if let Some(addr) = self.addr {
            let stream = TcpStream::connect(addr).unwrap_or_else(|err| {
                panic!(
                    "failed to connect to {addr}: {err}\nserver stderr:\n{}",
                    self.stderr()
                )
            });
            Conn::tcp(stream, stderr).expect("configure TCP connection")
        } else {
            panic!("server has no configured transport");
        }
    }

    /// Connect to 127.0.0.1 on the port from a non-loopback bind.
    pub fn connect_loopback(&self) -> Conn {
        let addr = self.addr();
        let loopback = SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), addr.port());
        let stderr = Arc::clone(&self.stderr);
        let stream = TcpStream::connect(loopback).unwrap_or_else(|err| {
            panic!(
                "failed to connect to {loopback}: {err}\nserver stderr:\n{}",
                self.stderr()
            )
        });
        Conn::tcp(stream, stderr).expect("configure TCP connection")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(self.dir.path());
        if let Some(thread) = self.stderr_thread.take() {
            let _ = thread.join();
        }
    }
}

fn spawn(
    mut cmd: Command,
    dir: TempDir,
    socket: Option<PathBuf>,
    ready: Option<PathBuf>,
) -> Server {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("failed to spawn plugin");
    let stderr = child.stderr.take().expect("child stderr");
    let (buffer, handle) = Server::spawn_stderr_thread(BufReader::new(stderr));
    Server {
        child: Some(child),
        dir,
        socket,
        ready,
        addr: None,
        stderr: buffer,
        stderr_thread: Some(handle),
    }
}

fn wait_exit(child: &mut Child, timeout: Duration) -> ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => return status,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child did not exit within {timeout:?}");
            }
        }
    }
}

fn parse_ready(content: &str) -> SocketAddr {
    let line = content.lines().next().unwrap_or("").trim();
    let (kind, addr) = line
        .split_once(' ')
        .unwrap_or_else(|| panic!("invalid ready file (expected \"tcp <addr>\"): {content:?}"));
    assert_eq!(
        kind, "tcp",
        "ready file should describe a TCP endpoint: {content:?}"
    );
    addr.parse()
        .unwrap_or_else(|err| panic!("invalid address {addr:?} in ready file: {err}"))
}

impl Server {
    fn wait_ready_unix(&mut self) {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            if let Some(status) = self
                .child
                .as_mut()
                .expect("server child")
                .try_wait()
                .expect("try_wait")
            {
                panic!("server exited before ready ({status})\n{}", self.stderr());
            }
            if let Some(socket) = &self.socket {
                match UnixStream::connect(socket) {
                    Ok(stream) => {
                        drop(stream);
                        return;
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            ErrorKind::NotFound | ErrorKind::ConnectionRefused
                        ) => {}
                    Err(err) => panic!(
                        "failed connecting to {}: {err}\nserver stderr:\n{}",
                        socket.display(),
                        self.stderr()
                    ),
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "server not ready after {READY_TIMEOUT:?}\nserver stderr:\n{}",
                    self.stderr()
                );
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_ready_unix_file(&mut self) {
        let ready = self
            .ready
            .as_deref()
            .expect("Unix server requires a ready file");
        let socket = self
            .socket
            .as_deref()
            .expect("Unix server requires a socket path");
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            let status = self
                .child
                .as_mut()
                .expect("server child")
                .try_wait()
                .expect("try_wait");
            if let Some(status) = status {
                panic!("server exited before ready ({status})\n{}", self.stderr());
            }
            if let Ok(content) = fs::read_to_string(ready) {
                let line = content.lines().next().unwrap_or("").trim();
                if let Some((kind, path)) = line.split_once(' ') {
                    if kind == "unix" && Path::new(path) == socket {
                        return;
                    }
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "ready file {} not ready after {READY_TIMEOUT:?} (content: {:?})\nserver stderr:\n{}",
                    ready.display(),
                    fs::read_to_string(ready).ok(),
                    self.stderr()
                );
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_ready_tcp(&mut self) {
        let ready = self
            .ready
            .as_deref()
            .expect("TCP server requires a ready file");
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            let status = self
                .child
                .as_mut()
                .expect("server child")
                .try_wait()
                .expect("try_wait");
            if let Some(status) = status {
                panic!("server exited before ready ({status})\n{}", self.stderr());
            }
            if let Ok(content) = fs::read_to_string(ready) {
                let addr = parse_ready(&content);
                if let Ok(stream) = TcpStream::connect(addr) {
                    drop(stream);
                    self.addr = Some(addr);
                    return;
                }
            }
            if Instant::now() >= deadline {
                panic!(
                    "ready file {} not usable after {READY_TIMEOUT:?} (content: {:?})\nserver stderr:\n{}",
                    ready.display(),
                    fs::read_to_string(ready).ok(),
                    self.stderr()
                );
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

// ---------------------------------------------------------------------------
// Server constructors
// ---------------------------------------------------------------------------

fn spawn_unix(dir: TempDir, socket: PathBuf, extra: &[&str]) -> Server {
    let mut cmd = Command::new(BIN);
    cmd.arg("--socket").arg(&socket).args(extra);
    let mut server = spawn(cmd, dir, Some(socket), None);
    server.wait_ready_unix();
    server
}

/// Start a Unix-socket server that reports readiness through `--ready-file`
/// without opening a probe connection. Connection-counting tests use this so
/// the readiness check cannot consume a slot under `--max-connections`.
pub fn start_unix_ready(tag: &str, extra: &[&str]) -> Server {
    let dir = TempDir::new(tag);
    let socket = dir.path().join("afxd.sock");
    let ready = dir.path().join("ready");
    let mut cmd = Command::new(BIN);
    cmd.arg("--socket")
        .arg(&socket)
        .arg("--ready-file")
        .arg(&ready)
        .args(extra);
    let mut server = spawn(cmd, dir, Some(socket), Some(ready));
    server.wait_ready_unix_file();
    server
}

/// Start a Unix-socket server in a fresh temp directory.
pub fn start_unix(tag: &str, extra: &[&str]) -> Server {
    let dir = TempDir::new(tag);
    let socket = dir.path().join("afxd.sock");
    spawn_unix(dir, socket, extra)
}

/// Start a Unix-socket server at an existing path (for stale/live socket tests).
pub fn start_unix_path(tag: &str, socket: &Path, extra: &[&str]) -> Server {
    let dir = TempDir::new(tag);
    spawn_unix(dir, socket.to_path_buf(), extra)
}

/// Start a Unix server with umask 022 in effect (via `sh -c exec`).
pub fn start_unix_umask022(tag: &str) -> Server {
    let dir = TempDir::new(tag);
    let socket = dir.path().join("afxd.sock");
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg("umask 022; exec \"$0\" \"$@\"")
        .arg(BIN)
        .arg("--socket")
        .arg(&socket);
    let mut server = spawn(cmd, dir, Some(socket), None);
    server.wait_ready_unix();
    server
}

/// Start a TCP server on the given listen address with a ready file.
pub fn start_tcp_on(tag: &str, listen: &str, extra: &[&str]) -> Server {
    let dir = TempDir::new(tag);
    let ready = dir.path().join("ready");
    let mut cmd = Command::new(BIN);
    cmd.arg("--tcp")
        .arg(listen)
        .arg("--ready-file")
        .arg(&ready)
        .args(extra);
    let mut server = spawn(cmd, dir, None, Some(ready));
    server.wait_ready_tcp();
    server
}

/// Start a loopback TCP server with an ephemeral port.
pub fn start_tcp(tag: &str, extra: &[&str]) -> Server {
    start_tcp_on(tag, "127.0.0.1:0", extra)
}

/// Start an authenticated Unix-socket server (token file in the temp dir).
pub fn start_authenticated_unix(tag: &str) -> Server {
    let dir = TempDir::new(tag);
    let token = dir.path().join("token");
    fs::write(&token, TOKEN).expect("write auth token");
    let socket = dir.path().join("afxd.sock");
    let token_arg = token.to_str().expect("token path is UTF-8");
    spawn_unix(dir, socket, &["--auth-token-file", token_arg])
}

/// Start an authenticated loopback TCP server.
pub fn start_authenticated_tcp(tag: &str) -> Server {
    start_authenticated_tcp_on(tag, "127.0.0.1:0")
}

/// Start an authenticated TCP server on an arbitrary listen address.
pub fn start_authenticated_tcp_on(tag: &str, listen: &str) -> Server {
    let dir = TempDir::new(tag);
    let token = dir.path().join("token");
    fs::write(&token, TOKEN).expect("write auth token");
    let ready = dir.path().join("ready");
    let token_arg = token.to_str().expect("token path is UTF-8");
    let mut cmd = Command::new(BIN);
    cmd.arg("--tcp")
        .arg(listen)
        .arg("--ready-file")
        .arg(&ready)
        .arg("--auth-token-file")
        .arg(token_arg);
    let mut server = spawn(cmd, dir, None, Some(ready));
    server.wait_ready_tcp();
    server
}

// ---------------------------------------------------------------------------
// Client connection
// ---------------------------------------------------------------------------

enum Backend {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Read for Backend {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Backend::Unix(stream) => stream.read(buf),
            Backend::Tcp(stream) => stream.read(buf),
        }
    }
}

impl Write for Backend {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Backend::Unix(stream) => stream.write(buf),
            Backend::Tcp(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Backend::Unix(stream) => stream.flush(),
            Backend::Tcp(stream) => stream.flush(),
        }
    }
}

impl Backend {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Backend::Unix(stream) => stream.set_read_timeout(timeout),
            Backend::Tcp(stream) => stream.set_read_timeout(timeout),
        }
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Backend::Unix(stream) => stream.set_write_timeout(timeout),
            Backend::Tcp(stream) => stream.set_write_timeout(timeout),
        }
    }
}

pub struct Conn {
    writer: Backend,
    reader: BufReader<Backend>,
    stderr: Arc<Mutex<Vec<u8>>>,
}

impl Conn {
    fn new(writer: Backend, reader: Backend, stderr: Arc<Mutex<Vec<u8>>>) -> io::Result<Self> {
        writer.set_read_timeout(Some(IO_TIMEOUT))?;
        writer.set_write_timeout(Some(IO_TIMEOUT))?;
        reader.set_read_timeout(Some(IO_TIMEOUT))?;
        reader.set_write_timeout(Some(IO_TIMEOUT))?;
        Ok(Self {
            writer,
            reader: BufReader::new(reader),
            stderr,
        })
    }

    pub fn unix(stream: UnixStream, stderr: Arc<Mutex<Vec<u8>>>) -> io::Result<Self> {
        let reader = stream.try_clone()?;
        Self::new(Backend::Unix(stream), Backend::Unix(reader), stderr)
    }

    pub fn tcp(stream: TcpStream, stderr: Arc<Mutex<Vec<u8>>>) -> io::Result<Self> {
        let reader = stream.try_clone()?;
        Self::new(Backend::Tcp(stream), Backend::Tcp(reader), stderr)
    }

    fn stderr_text(&self) -> String {
        let guard = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
        String::from_utf8_lossy(&guard).into_owned()
    }

    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()
    }

    /// Write raw bytes (used for invalid UTF-8 and hand-built frames).
    pub fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()
    }

    pub fn read_line(&mut self) -> io::Result<String> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "connection closed",
            ));
        }
        Ok(line)
    }

    pub fn read_response(&mut self) -> Value {
        match self.read_line() {
            Ok(line) => serde_json::from_str(&line).unwrap_or_else(|err| {
                panic!(
                    "response is not valid JSON: {line:?}: {err}\nserver stderr:\n{}",
                    self.stderr_text()
                )
            }),
            Err(err) => panic!(
                "failed reading response: {err}\nserver stderr:\n{}",
                self.stderr_text()
            ),
        }
    }

    pub fn read_batch(&mut self) -> Vec<Value> {
        let response = self.read_response();
        let items = response
            .as_array()
            .unwrap_or_else(|| panic!("expected a batch response array, got: {response}"));
        items.clone()
    }

    pub fn request(&mut self, value: &Value) -> Value {
        if let Err(err) = self.write_line(&value.to_string()) {
            panic!(
                "failed to write request {value}: {err}\nserver stderr:\n{}",
                self.stderr_text()
            );
        }
        self.read_response()
    }

    pub fn send(&mut self, value: &Value) {
        if let Err(err) = self.write_line(&value.to_string()) {
            panic!(
                "failed to write notification {value}: {err}\nserver stderr:\n{}",
                self.stderr_text()
            );
        }
    }

    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) {
        let _ = self.writer.set_read_timeout(timeout);
        let _ = self.reader.get_mut().set_read_timeout(timeout);
    }
}

// ---------------------------------------------------------------------------
// Assertion helpers
// ---------------------------------------------------------------------------

/// Build a JSON-RPC request. `params` omitted entirely when `None`.
pub fn request(id: Value, method: &str, params: Option<Value>) -> Value {
    let mut object = serde_json::Map::new();
    object.insert("jsonrpc".to_string(), Value::String("2.0".to_string()));
    object.insert("id".to_string(), id);
    object.insert("method".to_string(), Value::String(method.to_string()));
    if let Some(params) = params {
        object.insert("params".to_string(), params);
    }
    Value::Object(object)
}

pub fn expect_ok(response: &Value) -> &Value {
    assert!(
        response.get("error").is_none(),
        "expected a success response, got error: {response}"
    );
    response
        .get("result")
        .unwrap_or_else(|| panic!("success response missing result: {response}"))
}

pub fn expect_error(response: &Value, expected: i64) {
    let code = response
        .get("error")
        .and_then(Value::as_object)
        .and_then(|error| error.get("code"))
        .and_then(Value::as_i64)
        .unwrap_or_else(|| panic!("expected error {expected}, got success response: {response}"));
    assert_eq!(
        code, expected,
        "wrong error code in response (expected {expected}): {response}"
    );
    assert!(
        response.get("result").is_none(),
        "error response must not contain a result: {response}"
    );
    assert!(
        response.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
        "response jsonrpc must be \"2.0\": {response}"
    );
}

pub fn assert_silent(conn: &mut Conn, millis: u64) {
    conn.set_read_timeout(Some(Duration::from_millis(millis)));
    match conn.read_line() {
        Ok(line) => panic!("expected no response, got: {line}"),
        Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
        Err(err) => panic!("connection closed while waiting for silence: {err}"),
    }
    conn.set_read_timeout(Some(IO_TIMEOUT));
}

/// Like [`assert_silent`] but a clean close is acceptable (auth notifications
/// are allowed to drop the connection).
pub fn assert_silent_or_close(conn: &mut Conn, millis: u64) {
    conn.set_read_timeout(Some(Duration::from_millis(millis)));
    match conn.read_line() {
        Ok(line) => panic!("expected no response, got: {line}"),
        Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
            ) => {}
        Err(err) => panic!("unexpected error while waiting for silence: {err}"),
    }
    conn.set_read_timeout(Some(IO_TIMEOUT));
}

/// Wait for the peer to close, returning false on timeout.
pub fn await_eof(conn: &mut Conn, timeout: Duration) -> bool {
    conn.set_read_timeout(Some(Duration::from_millis(500)));
    let deadline = Instant::now() + timeout;
    let closed = loop {
        match conn.read_line() {
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
                ) =>
            {
                break true;
            }
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if Instant::now() >= deadline {
                    break false;
                }
            }
            Ok(line) => panic!("expected EOF, got unexpected line: {line}"),
            Err(err) => panic!("unexpected read error while waiting for EOF: {err}"),
        }
    };
    conn.set_read_timeout(Some(IO_TIMEOUT));
    closed
}

pub fn assert_eof(conn: &mut Conn) {
    match conn.read_line() {
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
            ) => {}
        Ok(line) => panic!("expected EOF, got unexpected line: {line}"),
        Err(err) => panic!("expected EOF, got error: {err}"),
    }
}

/// Assert that a response to an over-limit connection is not a pong.
pub fn assert_not_pong(conn: &mut Conn, label: &str) {
    conn.set_read_timeout(Some(Duration::from_secs(1)));
    match conn.read_line() {
        Ok(line) => {
            let response: Value = serde_json::from_str(&line)
                .unwrap_or_else(|err| panic!("{label} sent invalid JSON {line:?}: {err}"));
            assert!(
                response
                    .get("result")
                    .and_then(|result| result.get("pong"))
                    .is_none(),
                "{label} was served despite the connection limit: {response}"
            );
        }
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::WouldBlock
                    | ErrorKind::TimedOut
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
            ) => {}
        Err(err) => panic!("{label} read failed: {err}"),
    }
    conn.set_read_timeout(Some(IO_TIMEOUT));
}

// ---------------------------------------------------------------------------
// CLI helpers
// ---------------------------------------------------------------------------

pub struct CliOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Run the binary with a hard 5s wall-clock limit, waiting for pipes to drain.
pub fn run_cli_expect(args: &[&str], expected_code: i32) -> CliOutput {
    let child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|err| panic!("failed to spawn plugin with {args:?}: {err}"));
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let result = child.wait_with_output();
        let _ = tx.send(result);
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let output = match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => panic!("plugin I/O failed for {args:?}: {err}"),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let _ = Command::new("sh")
                .arg("-c")
                .arg(format!("kill -TERM {pid}"))
                .status();
            let _ = Command::new("sh")
                .arg("-c")
                .arg(format!("kill -KILL {pid}"))
                .status();
            let output = rx
                .recv_timeout(Duration::from_secs(2))
                .ok()
                .and_then(|result| result.ok());
            panic!(
                "plugin did not exit within 5s for {args:?}; expected exit {expected_code}\noutput: {output:?}"
            );
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("plugin waiter died for {args:?}"),
    };

    let output = CliOutput {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    assert_eq!(
        output.code,
        Some(expected_code),
        "plugin exited with {:?} for {args:?}\nstdout:\n{}\nstderr:\n{}",
        output.code,
        output.stdout,
        output.stderr
    );
    waiter.join().ok();
    output
}

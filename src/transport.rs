//! Transport: Unix/TCP listeners, bounded connection handling, line limits,
//! timeouts, Nagle disabling, graceful shutdown, and ready-file publishing.

use crate::cli::Config;
use crate::log::Logger;
use crate::protocol::{self, ApiInfo, AuthMode, RequestContext, Transport};
use crate::stats::Stats;
use serde_json::Value;
use std::fs::{self, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

const ACCEPT_INTERVAL: Duration = Duration::from_millis(50);
const MAX_LINE_BUFFER: usize = 8192;

enum ReadLine {
    Line(Vec<u8>),
    Eof,
    TooLarge,
}

/// Reads newline-delimited frames while retaining any bytes beyond the current
/// newline. A `BufReader::read_line`-style loop that discards the tail of a
/// chunk breaks pipelining: the second request in a read buffer would be lost.
struct LineReader<R> {
    inner: R,
    leftover: Vec<u8>,
}

impl<R: Read> LineReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            leftover: Vec::new(),
        }
    }

    fn read_line_limited(&mut self, max_bytes: usize) -> io::Result<ReadLine> {
        let mut buffer = [0u8; MAX_LINE_BUFFER];
        loop {
            if let Some(pos) = self.leftover.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = self.leftover.drain(..=pos).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.len() > max_bytes {
                    return Ok(ReadLine::TooLarge);
                }
                return Ok(ReadLine::Line(line));
            }
            if self.leftover.len() > max_bytes {
                return Ok(ReadLine::TooLarge);
            }
            let read = self.inner.read(&mut buffer)?;
            if read == 0 {
                if self.leftover.is_empty() {
                    return Ok(ReadLine::Eof);
                }
                let line = std::mem::take(&mut self.leftover);
                return Ok(ReadLine::Line(line));
            }
            self.leftover.extend_from_slice(&buffer[..read]);
        }
    }
}

trait ConnectionStream: Read + Write + Send + 'static {
    fn set_stream_timeouts(&self, read: Duration, write: Duration) -> io::Result<()>;
    fn set_nodelay(&self) -> io::Result<()>;
    fn try_clone_stream(&self) -> io::Result<Self>
    where
        Self: Sized;
}

impl ConnectionStream for TcpStream {
    fn set_stream_timeouts(&self, read: Duration, write: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(read))?;
        self.set_write_timeout(Some(write))?;
        Ok(())
    }

    fn set_nodelay(&self) -> io::Result<()> {
        TcpStream::set_nodelay(self, true)
    }

    fn try_clone_stream(&self) -> io::Result<Self> {
        self.try_clone()
    }
}

impl ConnectionStream for UnixStream {
    fn set_stream_timeouts(&self, read: Duration, write: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(read))?;
        self.set_write_timeout(Some(write))?;
        Ok(())
    }

    fn set_nodelay(&self) -> io::Result<()> {
        Ok(())
    }

    fn try_clone_stream(&self) -> io::Result<Self> {
        self.try_clone()
    }
}

trait Listener {
    type Stream: ConnectionStream;
    fn accept_conn(&self) -> io::Result<Self::Stream>;
}

impl Listener for UnixListener {
    type Stream = UnixStream;

    fn accept_conn(&self) -> io::Result<UnixStream> {
        UnixListener::accept(self).map(|(stream, _)| stream)
    }
}

impl Listener for TcpListener {
    type Stream = TcpStream;

    fn accept_conn(&self) -> io::Result<TcpStream> {
        TcpListener::accept(self).map(|(stream, _)| stream)
    }
}

struct ActiveGuard {
    stats: Arc<Stats>,
    active: Arc<AtomicU64>,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        // The max-check counter must be decremented too. Previously only the
        // stats counter was decremented, so once the server reached
        // max_connections it rejected every future connection even after the
        // existing ones closed.
        self.active.fetch_sub(1, Ordering::Relaxed);
        self.stats.connection_closed();
    }
}

fn spawn_connection<S>(
    stream: S,
    config: Arc<Config>,
    api: Arc<ApiInfo>,
    stats: Arc<Stats>,
    logger: Arc<Logger>,
    shutdown: Arc<AtomicBool>,
    active: Arc<AtomicU64>,
) where
    S: ConnectionStream + Send + 'static,
{
    if active.load(Ordering::Relaxed) >= config.max_connections as u64 {
        stats.connection_rejected();
        logger.debug(
            "connection rejected: max connections",
            serde_json::json!({"max_connections": config.max_connections}),
        );
        return;
    }

    let spawn_stats = Arc::clone(&stats);
    let spawn_logger = Arc::clone(&logger);
    let spawned = thread::Builder::new()
        .name("afxd-connection".to_string())
        .spawn(move || {
            active.fetch_add(1, Ordering::Relaxed);
            let active_guard = Arc::clone(&active);
            spawn_stats.connection_active();
            let _guard = ActiveGuard {
                stats: Arc::clone(&spawn_stats),
                active: active_guard,
            };
            handle_connection(stream, config, api, spawn_stats, spawn_logger, shutdown);
        });

    match spawned {
        Ok(handle) => {
            stats.connection_accepted();
            drop(handle);
        }
        Err(error) => {
            stats.connection_rejected();
            logger.error(
                "failed to spawn connection thread",
                serde_json::json!({"error": error.to_string()}),
            );
        }
    }
}

fn handle_connection<S>(
    stream: S,
    config: Arc<Config>,
    api: Arc<ApiInfo>,
    stats: Arc<Stats>,
    logger: Arc<Logger>,
    shutdown: Arc<AtomicBool>,
) where
    S: ConnectionStream,
{
    if let Err(error) = stream.set_stream_timeouts(config.read_timeout, config.write_timeout) {
        logger.warn(
            "could not set stream timeouts",
            serde_json::json!({"error": error.to_string()}),
        );
        return;
    }
    let _ = stream.set_nodelay();

    let mut writer = stream;
    let reader_stream = match writer.try_clone_stream() {
        Ok(stream) => stream,
        Err(error) => {
            logger.warn(
                "could not clone stream",
                serde_json::json!({"error": error.to_string()}),
            );
            return;
        }
    };
    let mut reader = LineReader::new(reader_stream);
    let context = RequestContext {
        api: api.as_ref(),
        stats: stats.as_ref(),
        token: config.auth_token.as_deref(),
    };

    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }

        let started = Instant::now();
        let line = match reader.read_line_limited(config.max_frame_bytes) {
            Ok(ReadLine::Line(line)) => line,
            Ok(ReadLine::Eof) => break,
            Ok(ReadLine::TooLarge) => {
                stats.oversized();
                logger.warn(
                    "frame exceeded max_frame_bytes",
                    serde_json::json!({"limit_bytes": config.max_frame_bytes}),
                );
                let response = protocol::error_response(None, -32600, "request too large");
                let _ = write_value(&mut writer, &response, &stats);
                break;
            }
            // On Unix a read timeout can surface as WouldBlock; count both.
            Err(error) if matches!(error.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                stats.timeout();
                logger.debug(
                    "read timeout",
                    serde_json::json!({"timeout_ms": config.read_timeout.as_millis()}),
                );
                break;
            }
            Err(error) => {
                logger.debug(
                    "read error",
                    serde_json::json!({"error": error.to_string()}),
                );
                break;
            }
        };

        stats.bytes_read(line.len() + 1);

        if line.is_empty() {
            continue;
        }

        let text = match std::str::from_utf8(&line) {
            Ok(text) => text,
            Err(_) => {
                stats.parse_error();
                let response = protocol::error_response(None, -32700, "parse error: invalid UTF-8");
                if write_value(&mut writer, &response, &stats).is_err() {
                    break;
                }
                continue;
            }
        };

        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(_) => {
                stats.parse_error();
                let response = protocol::error_response(None, -32700, "parse error: invalid JSON");
                if write_value(&mut writer, &response, &stats).is_err() {
                    break;
                }
                continue;
            }
        };

        let method = value
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let outcome = protocol::handle_value(value, &context);

        let payload = match outcome {
            protocol::Outcome::Response(value) => value,
            protocol::Outcome::Batch(values) => Value::Array(values),
            protocol::Outcome::Notification => continue,
            protocol::Outcome::Close => {
                logger.warn(
                    "closing connection",
                    serde_json::json!({"reason": "protocol-close"}),
                );
                break;
            }
        };

        if let Err(error) = write_value(&mut writer, &payload, &stats) {
            logger.debug(
                "write error",
                serde_json::json!({"error": error.to_string()}),
            );
            break;
        }

        logger.debug(
            "request",
            serde_json::json!({
                "method": if method.is_empty() { "batch" } else { method.as_str() },
                "duration_ms": started.elapsed().as_millis() as u64,
            }),
        );
    }
}

fn write_value<W: Write>(writer: &mut W, value: &Value, stats: &Stats) -> io::Result<()> {
    let serialized = serde_json::to_string(value).map_err(io::Error::other)?;
    writeln!(writer, "{serialized}")?;
    stats.bytes_written(serialized.len() + 1);
    Ok(())
}

fn serve_loop<L: Listener>(
    listener: &L,
    config: &Arc<Config>,
    api: &Arc<ApiInfo>,
    stats: &Arc<Stats>,
    logger: &Arc<Logger>,
    shutdown: &Arc<AtomicBool>,
    active: &Arc<AtomicU64>,
) -> io::Result<()> {
    let mut interval = ACCEPT_INTERVAL;
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept_conn() {
            Ok(stream) => {
                interval = ACCEPT_INTERVAL;
                spawn_connection(
                    stream,
                    Arc::clone(config),
                    Arc::clone(api),
                    Arc::clone(stats),
                    Arc::clone(logger),
                    Arc::clone(shutdown),
                    Arc::clone(active),
                );
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => thread::sleep(interval),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => {
                logger.warn(
                    "accept error",
                    serde_json::json!({"error": error.to_string()}),
                );
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    let deadline = Instant::now() + config.graceful_timeout;
    while active.load(Ordering::Relaxed) > 0 && Instant::now() < deadline {
        thread::sleep(ACCEPT_INTERVAL);
    }

    let remaining = active.load(Ordering::Relaxed);
    if remaining > 0 {
        logger.warn(
            "graceful drain timed out",
            serde_json::json!({
                "active_connections": remaining,
                "graceful_timeout_ms": config.graceful_timeout.as_millis(),
            }),
        );
    }

    Ok(())
}

fn bind_unix(path: &Path, mode: u32) -> io::Result<UnixListener> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let listener = match UnixListener::bind(path) {
        Ok(listener) => listener,
        Err(error) if error.kind() == ErrorKind::AddrInUse => {
            if UnixStream::connect(path).is_ok() {
                return Err(io::Error::new(
                    ErrorKind::AddrInUse,
                    format!("socket already in use: {}", path.display()),
                ));
            }
            fs::remove_file(path)?;
            UnixListener::bind(path)?
        }
        Err(error) => return Err(error),
    };

    if let Err(error) = fs::set_permissions(path, Permissions::from_mode(mode)) {
        drop(listener);
        let _ = fs::remove_file(path);
        return Err(error);
    }

    Ok(listener)
}

fn write_ready(path: &Path, line: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("ready");
    let temporary = path.with_file_name(format!(".{name}.tmp.{}", std::process::id()));
    fs::write(&temporary, line)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

enum Bound {
    Unix {
        listener: UnixListener,
        path: PathBuf,
    },
    Tcp {
        listener: TcpListener,
    },
}

impl Bound {
    fn ready_line(&self) -> io::Result<String> {
        match self {
            Self::Unix { path, .. } => Ok(format!("unix {}", path.display())),
            Self::Tcp { listener } => Ok(format!("tcp {}", listener.local_addr()?)),
        }
    }

    fn cleanup(&self) {
        if let Self::Unix { path, .. } = self {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn run(config: Config) -> Result<(), String> {
    let config = Arc::new(config);
    let stats = Arc::new(Stats::new());
    let logger = Arc::new(Logger::new(config.log_level, config.log_json));
    let shutdown = Arc::new(AtomicBool::new(false));
    let active = Arc::new(AtomicU64::new(0));

    let transport = if config.tcp.is_some() {
        Transport::Tcp
    } else {
        Transport::Unix
    };
    let loopback = match (transport, config.tcp) {
        (Transport::Tcp, Some(address)) => address.ip().is_loopback(),
        _ => true,
    };
    let api = Arc::new(ApiInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        transport,
        loopback,
        max_frame_bytes: config.max_frame_bytes,
        max_connections: config.max_connections,
        read_timeout_ms: config.read_timeout.as_millis() as u64,
        write_timeout_ms: config.write_timeout.as_millis() as u64,
        auth: if config.auth_token.is_some() {
            AuthMode::Token
        } else {
            AuthMode::None
        },
    });

    let handler_shutdown = Arc::clone(&shutdown);
    if let Err(error) = ctrlc::set_handler(move || handler_shutdown.store(true, Ordering::Relaxed))
    {
        logger.warn(
            "could not install signal handler; graceful shutdown may be unavailable",
            serde_json::json!({"error": error.to_string()}),
        );
    }

    if let Err(error) =
        signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&shutdown))
    {
        logger.warn(
            "could not install SIGTERM handler; graceful shutdown may be unavailable",
            serde_json::json!({"error": error.to_string()}),
        );
    }

    logger.info(
        "starting",
        serde_json::json!({
            "pid": std::process::id(),
            "version": api.version,
            "max_frame_bytes": config.max_frame_bytes,
            "max_connections": config.max_connections,
        }),
    );

    let bound = match (&config.socket, config.tcp) {
        (Some(path), None) => Bound::Unix {
            listener: bind_unix(path, config.socket_mode)
                .map_err(|error| format!("failed to bind {}: {error}", path.display()))?,
            path: path.clone(),
        },
        (None, Some(address)) => Bound::Tcp {
            listener: TcpListener::bind(address)
                .map_err(|error| format!("failed to bind {address}: {error}"))?,
        },
        _ => return Err("internal: no transport configured".to_string()),
    };

    if let Some(ready) = &config.ready_file {
        let line = match bound.ready_line() {
            Ok(line) => line,
            Err(error) => {
                bound.cleanup();
                return Err(format!("failed to get local address: {error}"));
            }
        };
        if let Err(error) = write_ready(ready, &line) {
            bound.cleanup();
            return Err(format!(
                "failed to write ready file {}: {error}",
                ready.display()
            ));
        }
        logger.info(
            "ready file written",
            serde_json::json!({"path": ready.display().to_string(), "target": line}),
        );
    }

    let set_nonblocking = match &bound {
        Bound::Unix { listener, .. } => listener.set_nonblocking(true),
        Bound::Tcp { listener } => listener.set_nonblocking(true),
    };
    if let Err(error) = set_nonblocking {
        bound.cleanup();
        return Err(format!("failed to set listener nonblocking: {error}"));
    }

    logger.info(
        "listening",
        serde_json::json!({"target": bound.ready_line().unwrap_or_default()}),
    );

    let served = match &bound {
        Bound::Unix { listener, .. } => {
            serve_loop(listener, &config, &api, &stats, &logger, &shutdown, &active)
        }
        Bound::Tcp { listener } => {
            serve_loop(listener, &config, &api, &stats, &logger, &shutdown, &active)
        }
    };

    match served {
        Ok(()) => {
            logger.info(
                "shutdown complete",
                serde_json::json!({"pid": std::process::id()}),
            );
            bound.cleanup();
            Ok(())
        }
        Err(error) => {
            logger.error(
                "server error",
                serde_json::json!({"error": error.to_string()}),
            );
            bound.cleanup();
            Err(format!("server error: {error}"))
        }
    }
}

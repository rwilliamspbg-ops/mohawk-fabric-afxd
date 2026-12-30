//! Command-line parsing and configuration.

use std::env;
use std::fs;
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use crate::log::Level;

const SOCKET_NAME: &str = "mohawk-fabric-afxd.sock";
const MAX_FRAME_LIMIT: usize = 64 * 1024 * 1024;
const MAX_CONNECTIONS_LIMIT: usize = 65_536;
const MAX_TIMEOUT_MS: u64 = 3_600_000;

pub struct Config {
    pub socket: Option<PathBuf>,
    pub tcp: Option<SocketAddr>,
    pub max_frame_bytes: usize,
    pub max_connections: usize,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub graceful_timeout: Duration,
    pub auth_token: Option<String>,
    pub log_level: Level,
    pub log_json: bool,
    pub ready_file: Option<PathBuf>,
    pub socket_mode: u32,
}

enum Action {
    Run(Config),
    Help,
    Version,
}

pub fn run() -> ExitCode {
    match parse() {
        Ok(Action::Help) => {
            print!("{}", help_text());
            ExitCode::SUCCESS
        }
        Ok(Action::Version) => {
            println!("mohawk-fabric-afxd {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Action::Run(config)) => match crate::transport::run(config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("mohawk-fabric-afxd: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("error: {error}");
            eprintln!("Run 'mohawk-fabric-afxd --help' for usage.");
            ExitCode::from(2)
        }
    }
}

fn extract_option(arg: &str, name: &str) -> Option<Option<String>> {
    if arg == name {
        return Some(None);
    }
    let prefix = format!("{name}=");
    arg.strip_prefix(&prefix)
        .map(|value| Some(value.to_string()))
}

fn take_value(
    arg: &str,
    args: &mut impl Iterator<Item = String>,
    name: &str,
) -> Result<String, String> {
    if let Some(value) = extract_option(arg, name).and_then(|value| value) {
        return Ok(value);
    }
    args.next()
        .ok_or_else(|| format!("{name} requires a value"))
}

fn parse_usize(raw: &str, name: &str) -> Result<usize, String> {
    raw.parse::<usize>()
        .map_err(|_| format!("{name} must be a non-negative integer"))
}

fn parse_ms(raw: &str, name: &str) -> Result<u64, String> {
    let value = raw
        .parse::<u64>()
        .map_err(|_| format!("{name} must be an integer number of milliseconds"))?;
    if value == 0 || value > MAX_TIMEOUT_MS {
        return Err(format!("{name} must be between 1 and {MAX_TIMEOUT_MS}"));
    }
    Ok(value)
}

fn parse_socket_mode(raw: &str) -> Result<u32, String> {
    let raw = raw
        .strip_prefix("0o")
        .or_else(|| raw.strip_prefix("0O"))
        .unwrap_or(raw);
    let mode = u32::from_str_radix(raw, 8)
        .map_err(|_| "socket mode must be an octal number such as 0660".to_string())?;
    if mode > 0o777 {
        return Err("socket mode must not exceed 0777".to_string());
    }
    Ok(mode)
}

fn default_socket_path() -> PathBuf {
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join(SOCKET_NAME);
        }
    }
    let dir = env::var_os("TMPDIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join(SOCKET_NAME)
}

fn parse() -> Result<Action, String> {
    let mut socket: Option<String> = None;
    let mut tcp: Option<String> = None;
    let mut max_frame_bytes = 1024 * 1024usize;
    let mut max_connections = 256usize;
    let mut read_timeout_ms = 30_000u64;
    let mut write_timeout_ms = 10_000u64;
    let mut graceful_timeout_ms = 5_000u64;
    let mut auth_token_file: Option<PathBuf> = None;
    let mut auth_token_env: Option<String> = None;
    let mut log_level = Level::Info;
    let mut log_json = true;
    let mut ready_file: Option<PathBuf> = None;
    let mut socket_mode = 0o660u32;
    let mut help = false;
    let mut version = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                help = true;
                continue;
            }
            "--version" => {
                version = true;
                continue;
            }
            _ => {}
        }

        if let Some(state) = extract_option(&arg, "--socket") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--socket")?,
            };
            socket = Some(value);
            continue;
        }
        if let Some(state) = extract_option(&arg, "--tcp") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--tcp")?,
            };
            tcp = Some(value);
            continue;
        }
        if let Some(state) = extract_option(&arg, "--max-frame-bytes") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--max-frame-bytes")?,
            };
            max_frame_bytes = parse_usize(&value, "--max-frame-bytes")?;
            continue;
        }
        if let Some(state) = extract_option(&arg, "--max-connections") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--max-connections")?,
            };
            max_connections = parse_usize(&value, "--max-connections")?;
            continue;
        }
        if let Some(state) = extract_option(&arg, "--read-timeout-ms") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--read-timeout-ms")?,
            };
            read_timeout_ms = parse_ms(&value, "--read-timeout-ms")?;
            continue;
        }
        if let Some(state) = extract_option(&arg, "--write-timeout-ms") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--write-timeout-ms")?,
            };
            write_timeout_ms = parse_ms(&value, "--write-timeout-ms")?;
            continue;
        }
        if let Some(state) = extract_option(&arg, "--graceful-timeout-ms") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--graceful-timeout-ms")?,
            };
            graceful_timeout_ms = parse_ms(&value, "--graceful-timeout-ms")?;
            continue;
        }
        if let Some(state) = extract_option(&arg, "--auth-token-file") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--auth-token-file")?,
            };
            auth_token_file = Some(PathBuf::from(value));
            continue;
        }
        if let Some(state) = extract_option(&arg, "--auth-token-env") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--auth-token-env")?,
            };
            auth_token_env = Some(value);
            continue;
        }
        if let Some(state) = extract_option(&arg, "--log-level") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--log-level")?,
            };
            log_level =
                Level::parse(&value).ok_or_else(|| format!("invalid --log-level: {value}"))?;
            continue;
        }
        if let Some(state) = extract_option(&arg, "--log-format") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--log-format")?,
            };
            log_json = match value.to_ascii_lowercase().as_str() {
                "json" => true,
                "text" => false,
                _ => return Err("--log-format must be json or text".to_string()),
            };
            continue;
        }
        if let Some(state) = extract_option(&arg, "--ready-file") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--ready-file")?,
            };
            ready_file = Some(PathBuf::from(value));
            continue;
        }
        if let Some(state) = extract_option(&arg, "--socket-mode") {
            let value = match state {
                Some(value) => value,
                None => take_value(&arg, &mut args, "--socket-mode")?,
            };
            socket_mode = parse_socket_mode(&value)?;
            continue;
        }

        return Err(format!("unknown argument: {arg}"));
    }

    if help {
        return Ok(Action::Help);
    }
    if version {
        return Ok(Action::Version);
    }
    if socket.is_some() && tcp.is_some() {
        return Err("--socket and --tcp are mutually exclusive; choose one transport".to_string());
    }
    if max_frame_bytes == 0 || max_frame_bytes > MAX_FRAME_LIMIT {
        return Err(format!(
            "--max-frame-bytes must be between 1 and {MAX_FRAME_LIMIT}"
        ));
    }
    if max_connections == 0 || max_connections > MAX_CONNECTIONS_LIMIT {
        return Err(format!(
            "--max-connections must be between 1 and {MAX_CONNECTIONS_LIMIT}"
        ));
    }

    let tcp_address = match tcp {
        Some(spec) => {
            if spec.is_empty() {
                return Err("--tcp requires a non-empty address".to_string());
            }
            let normalized = spec
                .strip_prefix(':')
                .map(|port| format!("0.0.0.0:{port}"))
                .unwrap_or(spec.clone());
            let mut addrs = normalized
                .to_socket_addrs()
                .map_err(|_| format!("invalid --tcp address: {spec}"))?;
            let address = addrs
                .next()
                .ok_or_else(|| format!("--tcp address did not resolve: {spec}"))?;
            Some(address)
        }
        None => None,
    };

    let token = match (auth_token_file, auth_token_env) {
        (Some(path), None) => {
            let contents = fs::read_to_string(&path).map_err(|error| {
                format!("failed to read auth token file {}: {error}", path.display())
            })?;
            let token = contents.trim();
            if token.is_empty() {
                return Err(format!("auth token file {} is empty", path.display()));
            }
            Some(token.to_string())
        }
        (None, Some(variable)) => {
            let value = env::var(&variable).map_err(|_| {
                format!("auth token environment variable {variable} is not set or is not Unicode")
            })?;
            let token = value.trim();
            if token.is_empty() {
                return Err(format!(
                    "auth token environment variable {variable} is empty"
                ));
            }
            Some(token.to_string())
        }
        (Some(_), Some(_)) => {
            return Err("use only one of --auth-token-file or --auth-token-env".to_string());
        }
        (None, None) => None,
    };

    if let Some(address) = tcp_address {
        if !address.ip().is_loopback() && token.is_none() {
            return Err(
                "refusing to listen on a non-loopback TCP address without --auth-token-file or --auth-token-env"
                    .to_string(),
            );
        }
    }

    let config = if let Some(address) = tcp_address {
        build_config(
            None,
            Some(address),
            max_frame_bytes,
            max_connections,
            read_timeout_ms,
            write_timeout_ms,
            graceful_timeout_ms,
            token.clone(),
            log_level,
            log_json,
            ready_file,
            socket_mode,
        )
    } else {
        let socket_path = match socket {
            Some(path) => PathBuf::from(path),
            None => default_socket_path(),
        };
        build_config(
            Some(socket_path),
            None,
            max_frame_bytes,
            max_connections,
            read_timeout_ms,
            write_timeout_ms,
            graceful_timeout_ms,
            token,
            log_level,
            log_json,
            ready_file,
            socket_mode,
        )
    };

    Ok(Action::Run(config))
}

#[allow(clippy::too_many_arguments)]
fn build_config(
    socket: Option<PathBuf>,
    tcp: Option<SocketAddr>,
    max_frame_bytes: usize,
    max_connections: usize,
    read_timeout_ms: u64,
    write_timeout_ms: u64,
    graceful_timeout_ms: u64,
    auth_token: Option<String>,
    log_level: Level,
    log_json: bool,
    ready_file: Option<PathBuf>,
    socket_mode: u32,
) -> Config {
    Config {
        socket,
        tcp,
        max_frame_bytes,
        max_connections,
        read_timeout: Duration::from_millis(read_timeout_ms),
        write_timeout: Duration::from_millis(write_timeout_ms),
        graceful_timeout: Duration::from_millis(graceful_timeout_ms),
        auth_token,
        log_level,
        log_json,
        ready_file,
        socket_mode,
    }
}

fn help_text() -> String {
    format!(
        "mohawk-fabric-afxd {}\n\
         \n\
         Optional AGPL-3.0 AF_XDP transport plugin for Mohawk Fabric.\n\
         This build implements the JSON-RPC/IPC transport boundary; the AF_XDP\n\
         datapath is not implemented.\n\
         \n\
         Usage:\n  mohawk-fabric-afxd [--socket PATH | --tcp ADDR] [OPTIONS]\n\
         \n\
         Transport:\n  --socket PATH             Unix socket path (default: $XDG_RUNTIME_DIR/{SOCKET_NAME}, else $TMPDIR/{SOCKET_NAME} or /tmp/{SOCKET_NAME})\n  --tcp ADDR                TCP address (use 127.0.0.1:0 for an ephemeral port). Mutually exclusive with --socket.\n  --ready-file PATH         Atomically write the bound target after startup.\n  --socket-mode OCTAL       Unix socket mode (default 0660).\n  --auth-token-file PATH    Require params.auth on every request.\n  --auth-token-env VAR      Same, reading the token from an environment variable.\n  \
         Limits and timeouts:\n  --max-frame-bytes N       Max JSON line bytes excluding newline (default 1048576, max 67108864).\n  --max-connections N       Max concurrent connections (default 256, max 65536).\n  --read-timeout-ms N       Idle/partial-read timeout (default 30000).\n  --write-timeout-ms N      Write timeout (default 10000).\n  --graceful-timeout-ms N   Drain timeout on SIGTERM/SIGINT (default 5000).\n  \
         Logging:\n  --log-level LEVEL         error, warn, info (default) or debug.\n  --log-format FORMAT       json (default) or text.\n  \
         Other:\n  --version                 Print the version and exit.\n  -h, --help                Print this help and exit.\n\
         \n\
         Exit codes: 0 success/clean shutdown, 1 runtime error, 2 usage error.\n\
         \n\
         Examples:\n  mohawk-fabric-afxd --socket /run/mohawk/mohawk.sock\n  mohawk-fabric-afxd --tcp 127.0.0.1:9000 --auth-token-file /run/mohawk/token\n  mohawk-fabric-afxd --tcp 127.0.0.1:0 --ready-file /run/mohawk/ready\n",
        env!("CARGO_PKG_VERSION"),
        SOCKET_NAME = SOCKET_NAME
    )
}

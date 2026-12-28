use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::net::UnixStream;

fn unique_dir(name: &str) -> std::path::PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("mf-afxd-{name}-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

#[cfg(unix)]
fn wait_for_unix(socket: &Path) -> UnixStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match UnixStream::connect(socket) {
            Ok(stream) => return stream,
            Err(err) if Instant::now() < deadline => {
                let _ = err;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => panic!("connect to {}: {err}", socket.display()),
        }
    }
}

fn wait_for_tcp(addr: &str) -> TcpStream {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match TcpStream::connect(addr) {
            Ok(stream) => return stream,
            Err(err) if Instant::now() < deadline => {
                let _ = err;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => panic!("connect to {addr}: {err}"),
        }
    }
}

fn send_request(
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    request: &serde_json::Value,
) -> serde_json::Value {
    writeln!(writer, "{request}").expect("write request");
    let mut line = String::new();
    reader.read_line(&mut line).expect("read response");
    serde_json::from_str(&line).expect("parse response")
}

#[cfg(unix)]
#[test]
fn unix_socket_hello() {
    let dir = unique_dir("unix");
    let socket = dir.join("afxd.sock");
    let mut child = Command::new(env!("CARGO_BIN_EXE_mohawk-fabric-afxd"))
        .arg("--socket")
        .arg(&socket)
        .spawn()
        .expect("spawn plugin");

    let stream = wait_for_unix(&socket);
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut writer = stream;
    let response = send_request(
        &mut writer,
        &mut reader,
        &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {}}),
    );

    assert_eq!(response["result"]["protocol"], "mohawk.afxd");
    assert_eq!(response["result"]["version"], "0.1.0");

    child.kill().ok();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tcp_loopback_ping() {
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let mut child = Command::new(env!("CARGO_BIN_EXE_mohawk-fabric-afxd"))
        .arg("--tcp")
        .arg(&addr)
        .spawn()
        .expect("spawn plugin");

    let stream = wait_for_tcp(&addr);
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut writer = stream;
    let response = send_request(
        &mut writer,
        &mut reader,
        &serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}}),
    );

    assert_eq!(response["result"]["pong"], true);

    child.kill().ok();
    let _ = child.wait();
}

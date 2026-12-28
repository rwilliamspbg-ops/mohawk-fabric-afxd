mod ipc;

use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process;
use std::thread;

const DEFAULT_SOCKET: &str = "mohawk-fabric-afxd.sock";

fn default_socket_path() -> PathBuf {
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join(DEFAULT_SOCKET);
    }
    std::env::temp_dir().join(DEFAULT_SOCKET)
}

fn parse_args() -> (Option<PathBuf>, Option<String>) {
    let mut socket = None;
    let mut tcp = None;
    let mut args = env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => match args.next() {
                Some(path) => socket = Some(PathBuf::from(path)),
                None => {
                    eprintln!("--socket requires a path");
                    process::exit(2);
                }
            },
            "--tcp" => match args.next() {
                Some(addr) => tcp = Some(addr),
                None => {
                    eprintln!("--tcp requires an address");
                    process::exit(2);
                }
            },
            "-h" | "--help" => {
                println!("mohawk-fabric-afxd — optional AGPL-3.0 AF_XDP transport plugin");
                println!();
                println!("Usage:");
                println!("  mohawk-fabric-afxd [--socket PATH]");
                println!("  mohawk-fabric-afxd --tcp ADDR");
                println!();
                println!("Default Unix socket: $XDG_RUNTIME_DIR/mohawk-fabric-afxd.sock,");
                println!("or /tmp/mohawk-fabric-afxd.sock when XDG_RUNTIME_DIR is unset.");
                process::exit(0);
            }
            other => {
                eprintln!("unknown argument: {other}");
                process::exit(2);
            }
        }
    }

    (socket, tcp)
}

trait CloneStream: io::Read + io::Write + Send + 'static {
    fn clone_stream(&self) -> io::Result<Self>
    where
        Self: Sized;
}

impl CloneStream for std::os::unix::net::UnixStream {
    fn clone_stream(&self) -> io::Result<Self> {
        self.try_clone()
    }
}

impl CloneStream for TcpStream {
    fn clone_stream(&self) -> io::Result<Self> {
        self.try_clone()
    }
}

fn spawn_connection<S>(stream: S)
where
    S: CloneStream,
{
    thread::spawn(move || {
        let cloned = match stream.clone_stream() {
            Ok(stream) => stream,
            Err(_) => return,
        };
        let mut reader = BufReader::new(cloned);
        let mut writer = stream;

        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if ipc::handle_line(line.trim(), &mut writer).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
}

fn serve_unix(path: &PathBuf) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let listener = match std::os::unix::net::UnixListener::bind(path) {
        Ok(listener) => listener,
        Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("socket already in use: {}", path.display()),
                ));
            }
            fs::remove_file(path)?;
            std::os::unix::net::UnixListener::bind(path)?
        }
        Err(err) => return Err(err),
    };

    eprintln!("mohawk-fabric-afxd listening on {}", path.display());

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => spawn_connection(stream),
            Err(_) => continue,
        }
    }

    Ok(())
}

fn serve_tcp(addr: &str) -> io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    eprintln!("mohawk-fabric-afxd TCP listening on {addr}");

    for stream in listener.incoming() {
        match stream {
            Ok(stream) => spawn_connection(stream),
            Err(_) => continue,
        }
    }

    Ok(())
}

fn main() {
    let (socket, tcp) = parse_args();

    if let Some(addr) = tcp {
        if let Err(err) = serve_tcp(&addr) {
            eprintln!("mohawk-fabric-afxd TCP error: {err}");
            process::exit(1);
        }
        return;
    }

    let socket = socket.unwrap_or_else(default_socket_path);
    if let Err(err) = serve_unix(&socket) {
        eprintln!("mohawk-fabric-afxd error: {err}");
        process::exit(1);
    }
}

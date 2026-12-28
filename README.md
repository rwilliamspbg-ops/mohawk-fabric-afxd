# Mohawk Fabric AF_XDP Plugin

Optional **AGPL-3.0** transport plugin for **Mohawk Fabric**. This is the
separate plugin repository; it is not vendored, linked, or installed by default
in the core.

Status: IPC scaffold. The Unix-socket/TCP boundary and capability handshake are
implemented; the AF_XDP datapath implementation is Phase 3.

## Transport modes

- Default: localhost Unix socket
  (`$XDG_RUNTIME_DIR/mohawk-fabric-afxd.sock`, or
  `/tmp/mohawk-fabric-afxd.sock` when unset).
- Opt-in TCP: `--tcp 127.0.0.1:9000` for container/loopback use.
- Remote plugin: post-v1.0 and only with mTLS plus pinned identity.

The core runs without this plugin and uses `ggml-rpc` by default. A plugin
crash or version mismatch must not crash the core.

## Build and test

```sh
make verify   # lint + all tests
make lint     # rustfmt check + clippy -D warnings
```

Equivalent direct commands:

```sh
cargo test --all-targets --all-features
cargo clippy --all-targets --all-features -- -D warnings
cargo fmt --all --check
```

Run the socket server:

```sh
cargo run -- --socket /tmp/mohawk-fabric-afxd.sock
cargo run -- --tcp 127.0.0.1:9000
```

## Protocol

Newline-delimited JSON-RPC 2.0 over the socket.

Request:

```json
{"jsonrpc":"2.0","id":1,"method":"hello","params":{}}
```

Response:

```json
{"jsonrpc":"2.0","id":1,"result":{"name":"mohawk-fabric-afxd","version":"0.1.0","protocol":"mohawk.afxd","capabilities":["unix-socket","tcp-loopback"],"zero_copy":false}}
```

Methods: `hello`, `ping`, `capabilities`.

## License

AGPL-3.0-or-later. See `LICENSE`. This repository is distributed separately
from the Apache-2.0 Mohawk Fabric core. Do not link this code into the core.
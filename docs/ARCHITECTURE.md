# Plugin architecture

```
Core (Apache-2.0)                    Plugin (AGPL-3.0, separate repo)
      │                                        │
      │  Unix socket (default)                  │
      └────────────────────────────────────────┘
         JSON-RPC 2.0, capability handshake
      │
      └─ ggml-rpc (default transport, always available)
```

- The plugin is a separate process/container. It is not statically linked, not
  loaded with `dlopen`, and not a Go plugin.
- Default transport: localhost Unix socket, mode `0660`, core-issued token or
  peer credential; capability handshake; plugin health exposed to the core.
- TCP/container opt-in: loopback or container network, authenticated.
- Remote plugin: post-v1.0, mTLS plus pinned identity only.
- Core declares supported plugin API versions. Version mismatch is a clear error.
- Plugin crash/version mismatch falls back to `ggml-rpc` or returns a clear error.
- The plugin advertises `zero_copy: false` in this scaffold. Zero-copy is a
  later optimization, subject to architecture/legal review of the process
  boundary.

The AF_XDP datapath itself is not implemented in this scaffold. The repository
owns the transport boundary, IPC, capability negotiation, and tests so the
datapath can land without changing the core/plugin contract.
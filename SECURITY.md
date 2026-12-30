# Security Policy

## Supported versions

| Version | Supported |
| --- | --- |
| 0.2.0 (Phase 1 hardening) | Yes |
| 0.1.0 (baseline scaffold) | No — end of life; upgrade to 0.2.0 |

Only the latest release line receives security fixes. If you are on an older
version, upgrade and report any issue against the current version.

## Reporting a vulnerability

Please report vulnerabilities privately rather than opening a public issue.

- **Contact:** `security@example.invalid` (placeholder — replace with the real
  security address before release).
- Include the plugin version (`mohawk-fabric-afxd --version`), OS/arch, transport
  (Unix socket or TCP) and bind address (redact tokens/secrets), configuration
  flags (redact tokens), reproduction steps, expected vs. actual behavior, and
  impact. A minimal PoC or request/response is helpful.
- We aim to acknowledge reports on a best-effort basis; there is no formal SLA
  yet. We will assess the report, coordinate a fix, and discuss disclosure
  timing. Please give us a reasonable opportunity to address the issue before
  public disclosure.
- Do not test systems, accounts, or data you do not own or have authorization to
  test. If the report involves active exploitation or sensitive data, say so so
  we can respond appropriately.

## Scope

- In scope: the `mohawk-fabric-afxd` IPC plugin (Unix/TCP JSON-RPC, auth,
  permissions, logging, lifecycle) in this repository.
- The AF_XDP datapath is not implemented in v0.2.0; mTLS/transport encryption
  is not implemented. Reports about those missing features should be framed as
  design/roadmap feedback, not exploits of existing code.
- Out of scope: the Mohawk Fabric core, `ggml-rpc`, the OS/kernel, hardware, and
  third-party dependencies' own vulnerabilities (report dependency issues to the
  upstream project and include versions).

## Security status

See [docs/SECURITY.md](docs/SECURITY.md) for the threat model, socket/token
handling, non-loopback fail-closed behavior, logging privacy, and rollout/
rollback guidance. v0.2.0 has no mTLS, no plugin-to-core authentication, no
uid/gid allowlisting, and no replay protection; it is an IPC scaffold, not a
public internet service. There has been no formal security audit; keep the plugin
on loopback or a private network and use mTLS/a tunnel for untrusted networks.
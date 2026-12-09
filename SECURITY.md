# Security Policy

## Supported Versions

Security fixes are applied to the latest `0.2.x` release:

| Version | Supported |
| --- | --- |
| `0.2.x` | Yes |
| `< 0.2.0` | No |

## Reporting a Vulnerability

**Please do not open public GitHub issues for security vulnerabilities** (especially sandbox escapes, Landlock/bwrap bypasses, egress proxy SSRF/DNS-rebinding bypasses, or authentication flaws).

Instead, report vulnerabilities privately via GitHub Security Advisories:

- https://github.com/Ky1eYang/zelcage/security/advisories/new

Please include:
- A clear description of the vulnerability and its impact.
- Reproduction steps, proof-of-concept commands, or configuration details.
- Affected `zelcage` version and Linux kernel / `bwrap` / `zellij` versions.

We aim to acknowledge reports within **72 hours** and coordinate disclosure once a fix is verified.

## Security Model Notes

- `zelcage-gateway` binds to `127.0.0.1:7681` by default and generates a random Bearer token on startup. Do **not** expose `--no-token` or plain HTTP to untrusted networks without a TLS-terminating reverse proxy.
- Sandboxes isolate processes using Linux user/mount/PID/IPC/UTS/cgroup namespaces (`bwrap`), cgroup v2 (`systemd-run --user --scope`), and Landlock LSM, while denying access to sensitive host directories (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.kube`, `~/.docker`, `~/.config/gcloud`, `~/.netrc`).
- `NetworkMode::RestrictedEgress` isolates the network namespace (`--unshare-net`) and mediates outbound HTTP/HTTPS/SOCKS5 traffic through an in-process proxy with anti-DNS-rebinding and private/host-IP CIDR guardrails. Tools that ignore `HTTP_PROXY`/`ALL_PROXY` environment variables have no direct network route inside `restricted_egress`.

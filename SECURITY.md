# Security Policy

## Security Model

`dirstat` is a local-first storage analyzer. It sends zero telemetry and makes no outbound network requests unless you explicitly configure a webhook alert URL.

- **Desktop Loopback Auth**: In native desktop window mode (`DirStat`, `FinderStat`, and `LinDirStat`), the embedded HTTP server binds exclusively to `127.0.0.1:0` and requires a per-launch 256-bit cryptographically random `launch_token` exchanged for an `HttpOnly; SameSite=Strict` session cookie.
- **Browser / NAS Mode Auth**: Optional PBKDF2-SHA256 (100,000 iterations) web password lock with brute-force IP lockout, constant-time HMAC session cookies, and `--reset-password` local recovery.
- **CSRF & Browser Hardening**: Mutating API routes enforce same-origin checks (`Origin`, `Referer`, `Sec-Fetch-Site`), and all responses set `Content-Security-Policy`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: SAMEORIGIN`, and `Referrer-Policy: same-origin`.
- **Filesystem Safety**:
  - Scans are strictly read-only.
  - Cleanup actions (`Collector` and duplicate remediation) validate paths strictly within scanned roots, reject symlinks (`O_NOFOLLOW`), system roots, and parent/child overlaps, support dry-run previews, log every action to a SQLite audit journal, and default to reversible OS Trash / Synology `#recycle`.
  - Webhook alerts enforce SSRF IP blocking (rejecting loopback, RFC1918 private, link-local, multicast, and unspecified addresses).

## Reporting a Vulnerability

Please report security issues privately via GitHub Security Advisories at https://github.com/cwmoriarty/dirstat/security/advisories/new rather than opening a public issue.

# Security Policy

## Supported Versions

Security fixes are released on the latest minor release line of FolderFox.

| Version | Supported |
| ------- | --------- |
| 0.8.x   | Yes       |
| < 0.8   | No        |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities (such as remote code execution, arbitrary file read/write, archive path traversal, or privilege escalation).

Instead, report vulnerabilities privately via **GitHub Security Advisories**:
https://github.com/kitsuneorg/folderfox/security/advisories/new

Please include:
- FolderFox version and OS/architecture (Windows x64/ARM64, Linux x64/ARM64).
- Clear reproduction steps or a minimal proof-of-concept file/repository.
- Expected vs. actual behavior and impact.

We aim to acknowledge reports within 72 hours and ship a fix as quickly as possible.

## Security Architecture Notes

- **Untrusted repositories & files:** Background Git probes ignore submodules and check repository/submodule configs before trusting hooks or filters. Document/PDF/Office/PSD previews run in an isolated `folderfox-preview-worker` child process with timeouts and memory/size limits.
- **Updates:** Release packages are verified with minisign signatures bound to version and package filename, with downgrade protection.
- **Credentials & privacy:** Cloud credentials are stored in the OS keyring (`Windows Credential Manager` / `Secret Service`). Debug logs and diagnostic reports redact home paths and URL credentials.

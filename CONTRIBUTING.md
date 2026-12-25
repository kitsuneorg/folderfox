# Contributing to FolderFox

Thank you for your interest in contributing to FolderFox!

## Development Setup

- **Rust:** Stable toolchain (see `Cargo.toml` for workspace crates).
- **Windows:** MSVC toolchain (`x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`).
- **Linux:** `pkg-config`, `libxkbcommon-dev`, `libxkbcommon-x11-dev`, `libfontconfig1-dev`, `libfreetype-dev`, `libwayland-dev`, `libvulkan-dev`, `libx11-xcb-dev`, `libxcb1-dev`.

## Running Tests

```bash
cargo test --workspace --locked

# crates/folderfox-preview-worker is a standalone workspace with its own Cargo.lock
cargo build --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target --locked
cargo test --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target --locked
```

Before opening a pull request, make sure:
1. All workspace tests pass (`cargo test --workspace --locked`) and the standalone preview worker builds and passes its tests, including the `i18n` parity tests.
2. Every new Russian UI string in `tr(...)` / `trf(...)` has a corresponding English entry in `i18n/en.tsv`.
3. No blocking filesystem, network, or subprocess I/O runs on the GPUI UI thread.
4. File operations preserve user data safely (atomic writes + `sync_all()` + Trash/backup before destructive changes).
5. Code comments and commit messages are written in English.

## Pull Requests

- Keep pull requests focused on a single bug fix or feature.
- Add regression unit tests for bug fixes (especially data-safety, archive, cloud, and security fixes).
- Describe how the change was tested on Windows and/or Linux.

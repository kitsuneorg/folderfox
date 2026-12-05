# Changelog

Releases are built by CI from `v*` tags; the tag must match `version` in
`Cargo.toml`. The section of a version below becomes its release notes.

## [0.1.0] - 2026-12-05

> First release of FolderFox.

- **Tabs and sidebar**: two tab styles (browser-like or pills). The collapsed sidebar is a strip of icons that widens into the full panel when you hover over it; the pin keeps it open.
- **Fonts and accent**: choose the interface and monospace fonts; the accent colour follows the system or can be set by hand.
- **Toolbar**: the command palette, filter and search are icons; filter and search open into a field when needed.
- **WSL**: installed Linux distributions appear in the sidebar on Windows.
- **Convert files**: "Convert to" in the context menu turns documents, spreadsheets and images into other formats, and audio and video through an installed ffmpeg. "Advanced…" sets the format, codecs, quality, size, frame rate, sound, trimming and the output folder.
- **Dragging tabs out** into a new window works on Windows.

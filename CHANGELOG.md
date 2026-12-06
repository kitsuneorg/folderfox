# Changelog

Releases are built by CI from `v*` tags; the tag must match `version` in
`Cargo.toml`. The section of a version below becomes its release notes.

## [0.1.1] - 2026-12-06

- **Clearer context menu**, laid out like the one in Windows 11: cut, copy, paste, rename and delete as icons on top, then short groups with an icon on every row.
- **Windows commands in the menu**: "Run as administrator" for programs and shortcuts, "Open file location" for shortcuts, links and search results (goes to the target and selects it), "Pin to Start". "Show more options" opens the full Windows menu. Each can be turned off in Settings → Interface & Modules.
- The "+" button for a new tab is centred on the tabs.
- **Search index without the memory cost**: the index stays on disk, and only the folders that changed since it was built are kept in memory. New, deleted and renamed files show up in search within a fraction of a second while FolderFox runs; what changed while it was closed is picked up at start (on Windows from the NTFS journal, without admin rights; on Linux by checking folder times). "Fast via MFT (UAC)" builds the index once in seconds with admin rights and exits: the resident MFT helper and its logon task are gone.
- **New file** in the folder context menu: text, Markdown, JSON, HTML, scripts or an empty file, plus everything in your Templates folder. Undo removes a new file only while it is still untouched. It can be turned off in Settings → Interface & Modules.
- **Settings search**: a field at the top of the settings sidebar finds options on every page and the matching keyboard commands.
- **Copied files paste as files** on Linux, as in Thunar: messengers and browsers receive the files, text fields receive the path.
- Address bar suggestions update after a folder is picked with the arrows and Enter.
- A click outside a text field in Settings takes the focus out of it.

## [0.1.0] - 2026-12-05

> First release of FolderFox.

- **Tabs and sidebar**: two tab styles (browser-like or pills). The collapsed sidebar is a strip of icons that widens into the full panel when you hover over it; the pin keeps it open.
- **Fonts and accent**: choose the interface and monospace fonts; the accent colour follows the system or can be set by hand.
- **Toolbar**: the command palette, filter and search are icons; filter and search open into a field when needed.
- **WSL**: installed Linux distributions appear in the sidebar on Windows.
- **Convert files**: "Convert to" in the context menu turns documents, spreadsheets and images into other formats, and audio and video through an installed ffmpeg. "Advanced…" sets the format, codecs, quality, size, frame rate, sound, trimming and the output folder.
- **Dragging tabs out** into a new window works on Windows.

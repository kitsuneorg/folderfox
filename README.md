<p align="center"><img src="docs/brand/folderfox-512.png" width="96" alt="FolderFox logo"></p>

<h1 align="center">FolderFox</h1>

<p align="center"><b>Native file manager for Windows, Linux, and macOS (preview).</b><br>
Built in Rust with <a href="https://www.gpui.rs/">GPUI</a> — split panes, isolated previews, built-in Git, disk usage, and cloud mounts.</p>

<p align="center">
  <a href="https://github.com/kitsuneorg/folderfox/releases/latest"><img src="https://img.shields.io/github/v/release/kitsuneorg/folderfox?label=version&color=e5714a" alt="Latest release"></a>
  <a href="https://github.com/kitsuneorg/folderfox/stargazers"><img src="https://img.shields.io/github/stars/kitsuneorg/folderfox?style=flat&label=stars&color=e5714a" alt="GitHub stars"></a>
  <a href="https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml"><img src="https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml/badge.svg" alt="Build"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20(x64%20%7C%20ARM64)-e5714a" alt="Windows 10 and 11 x64 and ARM64">
  <img src="https://img.shields.io/badge/Linux-x86__64%20%7C%20ARM64-e5714a" alt="Linux x86_64 and ARM64">
  <img src="https://img.shields.io/badge/macOS-Apple%20Silicon%20(preview)-e5714a" alt="macOS Apple Silicon preview">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-e5714a" alt="MIT license"></a>
  <a href="https://rustyard.store/apps/folderfox/"><img src="https://rustyard.store/badge.svg" alt="Listed on Rustyard"></a>
</p>

<p align="center">
  <b>English</b> · <a href="README.ru.md">Русский</a> ·
  <a href="#download">Download</a> ·
  <a href="#features">Features</a> ·
  <a href="#keys">Keys</a> ·
  <a href="#build">Build</a>
</p>

<p align="center">
  <img src="docs/screenshots/dual-en.png" alt="FolderFox dual-pane view with live Markdown preview">
</p>

<div align="center" id="download">

### Download

| Platform | Package | Artifacts |
| --- | --- | --- |
| **Windows** | Installer (x64, ARM64) | [Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-windows-x64-setup.exe`, `*-windows-arm64-setup.exe`) |
| **Windows** | Portable ZIP (x64, ARM64) | [Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-windows-x64.zip`, `*-windows-arm64.zip`) |
| **Linux** | Tarball / install script | [Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-linux-x64.tar.gz`, `*-linux-arm64.tar.gz`) |
| **Linux** | DEB / RPM | [Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*.deb`, `*.rpm` for x64 and arm64) |
| **Linux** | AppImage | [Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-x86_64.AppImage`, `*-aarch64.AppImage`) |
| **macOS** | Apple Silicon (preview) | [Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-macos-arm64-adhoc.dmg`, `*-macos-arm64-adhoc.zip`) |

[All releases & checksums](https://github.com/kitsuneorg/folderfox/releases) · [Install notes](#install) · [Rustyard](https://rustyard.store/apps/folderfox/)

</div>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>GPU</h3>Rust + GPUI renderer<br><sub>off-thread I/O, search &amp; Git</sub></td>
    <td align="center" width="25%"><h3>213+</h3>code languages, PDF, Office,<br>RAW, 3D, STEP &amp; video preview</td>
    <td align="center" width="25%"><h3>6</h3>cloud &amp; remote protocols<br><sub>S3, SFTP, FTP, WebDAV, Immich, Cloudreve</sub></td>
    <td align="center" width="25%"><h3>0</h3>telemetry, accounts or ads<br><sub>MIT · minisign + SHA-256 + attestations</sub></td>
  </tr>
</table>

**FolderFox 0.11.0** adds light and dark WinUI themes (with Mica on Windows 11 22H2+ and Fluent System Icons), an optional fast search index with sizes and dates (sorted across all matches before truncation), direct NTFS MFT reading and an optional background index updater, OS-native copy acceleration (`CopyFile2` on Windows, `clonefile` on macOS APFS), and single-frame Linux CSD windows.

## Why FolderFox

- **Non-blocking UI.** Directory listing, sorting, icons, thumbnails, indexing, Git commands, and file transfers run off the UI thread.
- **Multi-pane file workflow.** Tree-based split panes (`Ctrl+\`), shared or per-pane tabs, drag-to-split, Workspaces, Shelf, F5/F6 transfers, batch rename, folder/file compare, and a copy queue with pause, conflict resolution, and per-window Undo/Redo.
- **Data safety and isolation.** Atomic temporary writes, verified cross-device moves, identity-checked copy undo, password zeroization for archives, and an out-of-process worker (`folderfox-preview-worker`) for document, image, SVG, 3D, audio-tag, and syntax decoders.
- **Native OS integration.** Explorer context menu, Recycle Bin, OLE drag-out, MTP, optional Open/Save COM dialog, and CFAPI cloud sync status on Windows; freedesktop trash, clipboard, `udisksctl` mount/eject, and `xdg-desktop-portal` file chooser on Linux; Finder Trash, `diskutil`, Spotlight, and native `Cmd` shortcuts on macOS (preview).

## Highlights

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/dual-en.png" alt="Two panes with a Markdown preview"><br>
      <b>Split panes &amp; live preview</b><br>
      Side-by-side folders with F5/F6 transfer, folder comparison, and previews for Markdown, code, PDF, Office, and 3D.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/tiles-en.png" alt="Icons view with a photo preview"><br>
      <b>Views &amp; media inspection</b><br>
      Details, List, Cards, Grid, Columns, and photo Timeline with zoom, RAW/JXL/AVIF/HEIC/PSD/Figma support, magnifier, and mpv playback.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/git-en.png" alt="Git window: history with a branch graph and commit diff"><br>
      <b>Built-in Git &amp; Time Machine</b><br>
      Inline status badges, history graph, side-by-side diff, file and hunk staging, blame, stashes, tags, worktrees, conflict tools, and read-only Time Machine (`Ctrl+Shift+H`).
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/disk-en.png" alt="Disk analyzer: interactive treemap of disk usage"><br>
      <b>Disk usage analyzer</b><br>
      Treemap and ring charts (`Ctrl+Alt+U`), live filtering, duplicate finder, temporary-file cleanup, and undoable deletions.
    </td>
  </tr>
</table>

## Features

### Navigation & Workspace
- **Tabs & split trees:** `Ctrl+\` toggles splits with support for 3+ panes, draggable splitters, pinned F5/F6 target with 3+ panes, shared or **per-pane tabs**, vertical tabs, **drag tabs to pane edges to split** or out into new windows, `Ctrl+Enter`, `Ctrl+U` swap, `Alt+O` / `Ctrl+Alt+Enter` sync, and full split/history session restore.
- **QuickJump, address bar & palette:** `Ctrl+P` jumps to recent, pinned, or indexed folders grouped by folder (hold `Space` to peek); `/` / `Ctrl+L` focuses the address bar with Tab completion, `%VAR%` expansion, `↑`/`↓` input history, and wildcard masks (`*.jpg`); `Ctrl+Shift+P` / `Ctrl+K` opens the command palette.
- **Sidebar, Workspaces & Tags:** quick access or folder tree, saved **Workspaces** icon strip, collapsible pin groups (`Ctrl+D`), boolean tag filters (`tag:` / `тег:` with `AND`/`OR`/`NOT`) and hover focus, drives with free space and hide-drive menu, live Recycle Bin indicator with *Empty Trash*, USB mount/eject, MTP devices, network shares, and tool dock.
- **Appearance & themes:** **WinUI** light/dark themes (4 px controls, 8 px dialogs, 32 px rows, Spacious density, Indicator selection, **Mica** on Windows 11 22H2+, Fluent System Icons), Appearance Studio with design schema v2, experimental **Wallpaper Glass** (accent sampled from the desktop), Zed/Telegram theme import, customizable toolbar, and per-folder view layouts (`layouts.json`).
- **Languages & community catalogs:** English, Russian, German, and Simplified Chinese built in, plus opt-in catalogs with sorting and optional account-free likes for [Themes](docs/THEMES.md), [Icon Packs](docs/ICONS.md) (independent UI icon packs supported), [Languages](docs/LANGUAGES.md), and [Plugins](docs/PLUGINS.md).
- **Tray & resource use:** single-instance routing, session restore, and idle cleanup on hide-to-tray (stops idle preview workers and trims GPU/thumbnail caches).

### Files & Operations
- **Copy queue:** SSD-aware parallel small-file copying, OS-native copy acceleration (`CopyFile2` on Windows for files ≥ 1 MiB, `clonefile` on macOS APFS, `FICLONE` on Linux btrfs/XFS), speed/elapsed/ETA, pause/resume/cancel, conflict resolution (*Replace / Skip / Keep both* + *for all*), atomic `.part` publishing, Ghost Drop Preview (hold `Alt` while dragging), and Windows UAC elevation / explicit single-item ownership change on fixed drives.
- **Undo / Redo (`Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y`):** per-window FIFO-serialized stacks; copy undo verifies file identity before moving items to Trash.
- **Selection, creation & Shelf:** multi-select, type-ahead, invert (`Ctrl+Shift+I`), same extension (`Ctrl+Shift+E`), copy path (`Ctrl+Shift+C`), duplicate, new folder from selection, inline rename on creation, nested paths (`a/b/c.txt`), bulk Windows MOTW unblock, and **The Shelf** (`Ctrl+Shift+A` / `Ctrl+Alt+S`) to collect files from multiple folders before copying or moving.
- **Archives & disk images:** browse `zip`, `7z`, `rar`, `iso/udf`, `tar` (`.gz/.zst/.xz/.bz2`), and split `.001` volumes with packed size, compression ratio, and encrypted-entry badges; drag files directly out of open archives into external apps; create and modify `zip`, `7z`, and `tar` (`Alt+F5`, incompressible files stored directly in `7z`), extract (`Alt+F9`) with conflict prompts and `Zone.Identifier` propagation; read-only **ISO/VHD/VHDX mount & dismount** on Windows.
- **Batch rename (`Ctrl+Shift+R`) & Quick Convert (`Ctrl+Alt+Q`):** rename templates (`{name}`, `{ext}`, `{n:3}`, `{date}`, `{parent}`), regex replace, and case transforms with live preview; radial **Quick Convert** overlay and full converter for documents, spreadsheets, images, and audio/video (Craft + FFmpeg).
- **Embedded workspace tools:** **Compare panes** (`Ctrl+Shift+D`), **File compare** (`Shift+F2`, side-by-side/unified syntax-highlighted diff with hunk copy), **Quick Compare** (recursive size/date + on-demand SHA-256), **Duplicate finder**, **Auto-organizer**, **Disk analyzer** (`Ctrl+Alt+U`), **Git** (`Ctrl+Alt+G`), **Downloads** (`Ctrl+J`), and **LocalSend** LAN transfer.

### Preview (`Alt+P`) & DirectLook (`Space`)
- **Isolated decoding:** document, SVG/SVGZ, modern photo, 3D/STEP, audio-metadata, PE, and syntax-highlighting decoders run in `folderfox-preview-worker` with size/memory caps and timeouts. DirectLook supports zoom/pan lock (`L`) and PDF page navigation (`PgUp`/`PgDn`).
- **Images:** PNG, JPEG, animated GIF & WebP (64 MiB / 200-frame cap), JPEG XL, AVIF, HEIC, JPEG 2000, EXR, HDR, DDS, TGA, SVG/SVGZ, PSD/PSB, camera RAW, and Figma/FigCraft, with zoomable magnifier.
- **Documents, mail, torrents & code:** PDF (`.ai`), Word/PowerPoint/Excel/OpenDocument, Markdown, `.eml` email viewer, `.torrent` viewer (with magnet link copy), Hex dump mode, 213+ syntax-highlighted languages, and streamed viewing for large text/log files.
- **Video, audio, 3D & metadata:** built-in **libmpv** player (seek, volume, worker-isolated audio tags/covers), interactive **STL, OBJ, PLY, 3MF, glTF/GLB, STEP** 3D viewer, font specimens, EXE/DLL metadata, and live folder totals.

### Search, Git, Clouds & Plugins
- **Unified Search (`Ctrl+F` / `Ctrl+E`):** mode chips for **Files**, **Content** (parallel 2–6 worker search across text, Office, and cancellable PDF up to 2 MiB text), **Disk**, **Tags**, and **Semantic**. Disk backends: built-in trigram index, optional **fast index with sizes and dates** (`Settings → Search`), optional background updater (Windows and Linux outside Flatpak), direct **NTFS MFT / USN journal** reading on Windows, [Everything](https://www.voidtools.com/) (Windows), `plocate` (Linux), Spotlight `mdfind` (macOS), and `fzf`.
- **Built-in Git (`git:///`, `Ctrl+Alt+G`):** inline status badges, branch graph, search by message/author/file/diff, side-by-side diff, file & hunk staging, blame, file history, stashes, tags, worktrees, conflict resolution, **Time Machine** (`Ctrl+Shift+H`, read-only commit browser and working-tree diff), interactive credential prompts, and untrusted repository hook/filter checks.
- **Clouds & remote mounts:** **S3**, **SFTP** (`~/.ssh/config` aliases, keys, `ProxyJump`, keyboard-interactive), **FTP/FTPS**, **WebDAV / Nextcloud**, **Immich**, and **Cloudreve** (in-place edit and live connection test), plus SMB/NFS/GVfs/sshfs and **Windows Cloud Sync status (CFAPI)** for OneDrive / Google Drive / iCloud / Dropbox (*Keep on this device* / *Free up space*).
- **Plugins (`Settings → Plugins`):** signed isolated add-ons verified against the release key on every launch (plus opt-in Developer Mode for local unsigned preview, columns, and VFS plugins). Ships with **Downloader** (HTTP, yt-dlp, gallery-dl, aria2 torrents with sequential streaming, browser extension, `Ctrl+J`) and **Semantic Search** (local multimodal search via EmbeddingGemma 2 + `llama.cpp`, CRC32-verified WAL, integrated into `Ctrl+P`).

### Platform Support

| Capability | Windows | Linux | macOS (preview) |
| --- | :---: | :---: | :---: |
| Split panes, tabs, views, filters, grouping | ✅ | ✅ | ✅ |
| Copy queue, archives, compare, batch rename, Git, disk map | ✅ | ✅ | ✅ |
| Native copy acceleration | `CopyFile2` (≥ 1 MiB) | `FICLONE` (btrfs/XFS) | `clonefile` (APFS) |
| Preview (images, PDF, Office, code, 3D, video, audio) | ✅ | ✅ | ✅ |
| Native icons & thumbnails | ✅ | freedesktop thumbnailers | App icons + `qlmanage` |
| Context menu | Explorer + FolderFox | FolderFox | FolderFox |
| System file clipboard | ✅ | Helper / `wl-clipboard` / `xclip` | Pasteboard |
| Drag out to other apps | OLE | Wayland | — |
| Trash (`trash:///`) | Recycle Bin | freedesktop | `~/.Trash` (no restore metadata) |
| Disk search | Index (MFT/USN), Everything, `fzf` | Index, `plocate`, `fzf` | Index, Spotlight (`mdfind`), `fzf` |
| Removable & MTP devices | Native drives & MTP | `udisksctl` & GVfs | `diskutil` unmount/eject |
| System Open/Save dialog | Optional COM (`folderfox_dialog.dll`) | `xdg-desktop-portal` | — |
| Cloud sync status (CFAPI) | OneDrive / GDrive / iCloud / Dropbox | — | — |
| ISO / VHD / VHDX mount | Read-only mount/dismount | — | — |

## Install

Package manifests are maintained in [`packaging/winget/`](packaging/winget/) (`KitsuneOrg.FolderFox`), [`packaging/flatpak/`](packaging/flatpak/) (`io.github.kitsuneorg.FolderFox`), and [`packaging/nix/`](packaging/nix/). FolderFox is also listed on [Rustyard](https://rustyard.store/apps/folderfox/).

### Windows
From [GitHub Releases](https://github.com/kitsuneorg/folderfox/releases/latest):

- **`folderfox-vX.Y.Z-windows-x64-setup.exe` / `*-arm64-setup.exe`** — installer (per-user without admin or machine-wide), optional desktop shortcut, Explorer *"Open in FolderFox"*, default file manager integration (restored on uninstall), and `libmpv` on x64.
- **`folderfox-vX.Y.Z-windows-x64.zip` / `*-arm64.zip`** — portable archive; unpack and run `folderfox.exe`.
- **Open/Save dialogs:** optional per-user COM integration (`folderfox_dialog.dll`) can be toggled in **Settings → System and integration**.

### Linux
From [GitHub Releases](https://github.com/kitsuneorg/folderfox/releases/latest):

- **`folderfox-vX.Y.Z-linux-x64.tar.gz` / `*-arm64.tar.gz`** — unpack and run `./folderfox`, or `./install.sh` to install into `~/.local` with a desktop entry.
- **`folderfox_X.Y.Z_amd64.deb` / `*_arm64.deb` and `*.rpm`** — native distribution packages.
- **`folderfox-vX.Y.Z-x86_64.AppImage` / `*-aarch64.AppImage`** — `chmod +x` and run (uses system `libmpv2` if installed).

**Runtime requirements (Linux):** Vulkan driver (`mesa-vulkan-drivers` or GPU driver), `libxkbcommon-x11-0`, `libwayland-client0`, and `fontconfig`. Optional tools (checked in **Settings → Programs**): `plocate`/`fzf`, `udisks2`, `wl-clipboard`/`xclip`, `sshfs`, `gvfs`, `xdg-utils`, `libmpv2`, `ffmpeg`.

<details>
<summary>FolderFox as the system file chooser on Linux (xdg-desktop-portal)</summary>

FolderFox implements `org.freedesktop.impl.portal.FileChooser` for Open/Save dialogs in browsers, Electron, and GTK/Qt apps:

1. Run `./install.sh --portal` (installs `folderfox.portal` into `~/.local/share/xdg-desktop-portal/portals` and the D-Bus service into `~/.local/share/dbus-1/services`).
2. Configure `~/.config/xdg-desktop-portal/portals.conf` (or `hyprland-portals.conf`, `sway-portals.conf`, etc.):
   ```ini
   [preferred]
   default=hyprland;gtk
   org.freedesktop.impl.portal.FileChooser=folderfox
   ```
3. Run `systemctl --user restart xdg-desktop-portal`.

Test with `folderfox --portal` in one terminal and in another:
```sh
gdbus call --session --dest org.freedesktop.portal.Desktop \
  --object-path /org/freedesktop/portal/desktop \
  --method org.freedesktop.portal.FileChooser.OpenFile "" "Test" "{}"
```
Ensure `WAYLAND_DISPLAY` / `DISPLAY` is exported to the user D-Bus session (e.g. `dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP`).

</details>

### macOS (Apple Silicon preview)
From [GitHub Releases](https://github.com/kitsuneorg/folderfox/releases/latest):

- **`FolderFox-X.Y.Z-macos-arm64-adhoc.dmg`** or **`FolderFox-X.Y.Z-macos-arm64-adhoc.zip`** — experimental Apple Silicon builds (ad-hoc signed, not Developer ID notarized).
- After copying `FolderFox.app` to `/Applications`, clear the quarantine flag once if Gatekeeper blocks launch:
  ```sh
  xattr -dr com.apple.quarantine /Applications/FolderFox.app
  ```
- Optional tools via Homebrew (`libmpv`, `ffmpeg`, `fzf`) are detected automatically in **Settings → Programs** (`/opt/homebrew/lib` and `/usr/local/lib`). See [docs/macos-port.md](docs/macos-port.md) for port status.

## Keys

Shortcuts can be rebound in **Settings (`Ctrl+,`)**. On macOS, standard actions map to `Cmd` (e.g. `Cmd+C/V/X/A/Z/W/T/F/E/L/N/,`, `Cmd+Backspace`).

| Keys | Action |
| --- | --- |
| **Enter** / double click | Open |
| **Ctrl+Enter** | Open folder in new tab |
| **Backspace** / **Alt+↑** | Parent folder |
| **Alt+← / Alt+→** | Back / forward |
| **Ctrl+\\** · **Tab** · **Ctrl+U** | Split panes · switch side · swap panes |
| **Alt+O** · **Ctrl+Alt+Enter** | Sync other pane · open folder in other pane |
| **F5 / F6** | Copy / move to other pane |
| **F2** · **Ctrl+Shift+R** | Rename · batch rename |
| **Ctrl+A** · **Ctrl+Shift+I** · **Ctrl+Shift+E** | Select all · invert · same extension |
| **Ctrl+F** · **Ctrl+E** · **Ctrl+P** | Search / filter · disk search · QuickJump |
| **Ctrl+Shift+P** / **Ctrl+K** | Command palette |
| **Alt+P** · **Space** | Preview pane · DirectLook |
| **Ctrl+Alt+Q** | Quick Convert (radial overlay) |
| **Ctrl+Alt+G** · **Ctrl+Shift+H** | Git tab · Time Machine |
| **Ctrl+Alt+U** · **Ctrl+Shift+A** | Disk analyzer · add to Shelf |
| **Ctrl+Z** / **Ctrl+Shift+Z** (`Ctrl+Y`) | Undo / redo |

<details>
<summary>All default shortcuts</summary>

| Keys | Action |
| --- | --- |
| Enter / double click | Open |
| Click, Ctrl+click, Shift+click | Select, toggle, range |
| Shift+arrows / Home / End / PgUp / PgDn | Extend selection |
| Ctrl+A / Ctrl+Shift+I / Ctrl+Shift+E / Esc | Select all / invert / same extension / clear |
| Right click, Shift+F10, Menu | Context menu |
| Backspace, Alt+↑ | Parent folder |
| Alt+← / Alt+→ | Back / forward |
| F2 / Ctrl+Shift+R | Rename / batch rename |
| Ctrl+Shift+N | New folder |
| Alt+F5 / Alt+F9 | Create archive / extract to folder |
| Ctrl+Alt+Q | Quick Convert (radial overlay) |
| Alt+Enter | Properties |
| Del / Shift+Del | Move to Trash / permanent delete |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste |
| Ctrl+Shift+C | Copy path |
| Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y | Undo / redo |
| Ctrl+H | Toggle hidden files |
| F5, Ctrl+R | Refresh (in split panes, F5 copies to the other pane) |
| F6 | Move to other pane |
| Ctrl+\\ / Tab / Ctrl+U / Alt+O / Ctrl+Alt+Enter | Split panes / switch side / swap / sync other / open in other |
| Ctrl+Shift+D / Shift+F2 | Compare panes / compare files |
| Ctrl+T / Ctrl+W / Ctrl+Shift+T | New tab / close tab / reopen closed tab |
| Ctrl+Enter / Ctrl+Shift+Enter | Open in new tab / open in new window |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+L, Alt+D, / | Focus address bar |
| Ctrl+P / Ctrl+Shift+P / Ctrl+K | QuickJump / command palette |
| Ctrl+D | Pin folder |
| Ctrl+F / Ctrl+Shift+F | Filter & search / filters & grouping |
| Ctrl+E | Disk search |
| Ctrl+J | Downloads tab |
| Alt+P / Space | Preview pane / DirectLook |
| Ctrl+Shift+S | Folder sizes |
| Ctrl+Shift+A / Ctrl+Alt+S | Add to Shelf / open Shelf |
| Ctrl+Alt+G / Ctrl+Shift+H / Ctrl+Alt+U / Ctrl+Alt+K | Git / Time Machine / Disk analyzer / Clouds |
| F4, Ctrl+` | Terminal here |
| Ctrl+wheel | View zoom |
| Ctrl+= / Ctrl+- / Ctrl+0 | Interface scale |
| Ctrl+F6 / Ctrl+Shift+F6 | Cycle focus region |
| Ctrl+, | Settings |

</details>

## Settings & Storage

Config files live in:
- Windows: `%APPDATA%\FolderFox\`
- Linux: `~/.config/FolderFox/`
- macOS: `~/Library/Application Support/FolderFox/`

Key files: `session.json`, `layouts.json`, `keymap.json`, `appearance.json`, `preview.json`, `general.json`, `clouds.json`, `downloads.json`, `catalog-likes.json`, `themes/*.json`, and `i18n/*.json`. Export/import and portable mode are available in Settings.

## Build

```sh
cargo build --release --locked
cargo build --release --locked --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target
```

- **Windows:** Rust MSVC (`x86_64-pc-windows-msvc` or `aarch64-pc-windows-msvc`) → `target/release/folderfox.exe`.
- **Linux:** install `pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev libx11-xcb-dev libxcb1-dev`.
- **Tests:** `cargo test --workspace --locked` and `cargo test --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target --locked`.
- **Developer tools** (test sandbox, Tracy profiling, dhat, valgrind): [docs/DEVELOPING.md](docs/DEVELOPING.md).

<details>
<summary>Code layout & release process</summary>

- **Workspace crates (`crates/`):** `folderfox-core`, `folderfox-index`, `folderfox-engine`, `folderfox-git`, `folderfox-media`, `folderfox-convert`, `folderfox-services`, `folderfox-shell`, `folderfox-ui`, `folderfox-theme`, `folderfox-panels`, `folderfox-archive`, `folderfox-cloud`, `folderfox-localsend`, `folderfox-plugin`, `folderfox-preview-protocol`, `folderfox-win`, `folderfox-dialog`, `folderfox-setup`.
- **Standalone workspace:** `crates/folderfox-preview-worker` (separate `Cargo.lock` because `deckcraft -> craft-i18n` pins `icu_locale_core ~2.3` while `gpui-kit` requires `^2.4`).
- **Built-in plugins (`plugins/`):** `downloader`, `semantic`.
- **Packaging (`packaging/`):** DEB/RPM scripts, `folderfox.appdata.xml`, `winget/`, `flatpak/`, `nix/`, `macos/`.
- **Releases:** bump `version` in root `Cargo.toml`, workspace crates, and `crates/folderfox-preview-worker/Cargo.toml`, update `packaging/` manifests and `CHANGELOG.md` / `CHANGELOG.ru.md`, then push tag `vX.Y.Z`. CI checks `tag == version`, signs packages with minisign, and attaches SHA-256 checksums and GitHub build provenance attestations.

</details>

## Limitations

- Archive creation and modification support `zip`, `7z`, and `tar`; `rar` and `iso` are read-only (creating `.rar` requires an external `rar` binary).
- MTP devices are native on Windows and accessed via GVfs on Linux.
- External drag-out on Linux requires Wayland; it is not yet implemented on macOS.
- macOS `~/.Trash` lacks `.trashinfo` metadata, so in-app restore is unavailable (browse, delete, and empty work).
- `libmpv` is bundled only in the Windows x64 installer; Windows ARM64, Linux, and macOS use system/Homebrew `libmpv` when installed.

## Code signing policy

Windows release binaries are not Authenticode-signed yet; signing steps in GitHub Actions stay disabled until a signing service is configured, so Windows may show a publisher warning on first run. macOS Apple Silicon preview builds are ad-hoc signed (`codesign --sign -`), not Developer ID notarized.

Release artifacts are built by this repository's GitHub Actions workflow from tagged sources and published with SHA-256 checksums and GitHub build provenance attestations. Windows and Linux release packages carry minisign signatures checked by the auto-updater. Bundled third-party binaries (`libmpv-2.dll`) are shipped as their authors publish them.

## Privacy

FolderFox has no telemetry and sends nothing about you or your files anywhere.
It connects to the network only for:

- update checks: the GitHub releases of this repository (or a mirror you
  set), turned off in Settings → System and integration;
- servers you add yourself: cloud accounts, SFTP/FTP/WebDAV, network
  folders, LocalSend (off by default);
- programs you download in Settings → Programs: libmpv, ffmpeg and fzf from
  their releases on GitHub;
- plugins you install: the package and the signed list of plugin versions
  come from the GitHub releases of this repository; with plugins installed
  and their updates on, the list is fetched once a day. The downloader connects to the links you give it and fetches
  yt-dlp and Deno from GitHub and gallery-dl from Codeberg; on Windows it downloads aria2 from GitHub, while on Linux it uses the system `aria2c`. The Semantic Search plugin downloads the EmbeddingGemma 2 GGUF model from Hugging Face and `llama.cpp` binaries from GitHub only when you trigger a download or index; all indexing and search runs locally;
- the opt-in community catalog (`kitsuneorg/folderfox-community`): only
  when you open the Themes, Icon Packs, or Languages catalog in Settings,
  FolderFox fetches its index and the file you choose from
  `raw.githubusercontent.com/kitsuneorg/folderfox-community`; optional
  catalog likes (no account) are fetched on catalog open and sent on click
  against the official catalog URL only; a theme you submit from Settings
  is sent to the project's submission endpoint, which opens a pull request
  against `kitsuneorg/folderfox-community`.

The browser extension sends links only to FolderFox on this computer. The list
of files and the button over videos need access to the sites you open; they are
off until you switch them on. The list is kept in the memory of the browser and
is gone with the tab.

## License

[MIT](LICENSE)

The WinUI themes include Fluent System Icons, Copyright (c) 2020 Microsoft
Corporation, [MIT](src/fluent_icons/LICENSE).

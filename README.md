<p align="center"><img src="docs/brand/folderfox-512.png" width="96" alt="FolderFox logo"></p>

<h1 align="center">FolderFox</h1>

<p align="center"><b>A fast native file manager for Windows and Linux that never freezes.</b><br>
GPU-rendered in Rust with <a href="https://www.gpui.rs/">GPUI</a> — dual panes, rich previews, built-in Git, disk map, and clouds in one native app.</p>

<p align="center">
  <a href="https://github.com/kitsuneorg/folderfox/releases/latest"><img src="https://img.shields.io/github/v/release/kitsuneorg/folderfox?label=version&color=e5714a" alt="Latest release"></a>
  <a href="https://github.com/kitsuneorg/folderfox/stargazers"><img src="https://img.shields.io/github/stars/kitsuneorg/folderfox?style=flat&label=stars&color=e5714a" alt="GitHub stars"></a>
  <a href="https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml"><img src="https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml/badge.svg" alt="Build"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-e5714a" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/Linux-x86__64-e5714a" alt="Linux x86_64">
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

| Platform | Package | How to get it |
| --- | --- | --- |
| **Windows** | Installer (recommended) | [Download from Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-windows-x64-setup.exe`, `*-windows-arm64-setup.exe`) |
| **Windows** | Portable ZIP | [Download from Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-windows-x64.zip`, `*-windows-arm64.zip`) |
| **Linux** | Tarball / Installer | [Download from Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-linux-x64.tar.gz`, `*-linux-arm64.tar.gz`) |
| **Linux** | DEB / RPM | [Download from Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*.deb`, `*.rpm` for x64 and arm64) |
| **Linux** | AppImage | [Download from Latest Release](https://github.com/kitsuneorg/folderfox/releases/latest) (`*-x86_64.AppImage`, `*-aarch64.AppImage`) |

[All releases & checksums](https://github.com/kitsuneorg/folderfox/releases) · [Install notes](#install)

</div>

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>GPU</h3>Rust + GPUI renderer<br><sub>smooth on 100,000+ files</sub></td>
    <td align="center" width="25%"><h3>213+</h3>code languages, PDF, Office,<br>RAW, 3D &amp; video preview</td>
    <td align="center" width="25%"><h3>6</h3>cloud &amp; remote protocols<br><sub>S3, SFTP, FTP, WebDAV, Immich, Cloudreve</sub></td>
    <td align="center" width="25%"><h3>0</h3>telemetry, accounts or ads<br><sub>MIT open source · SHA-256 + attestations</sub></td>
  </tr>
</table>

## Why FolderFox

- **It stays responsive.** Folder listing, sorting, icons, thumbnails, disk indexing, Git commands, and file transfers all run off the UI thread. A slow network share or a 100,000-file directory never freezes the window.
- **Built for real file work.** Tabs, dual panes (`Ctrl+\`), F5/F6 copy & move, swap/sync panes (`Ctrl+U`, `Alt+O`), batch rename, folder compare, and an own copy queue with pause, conflict resolution, and verified undo.
- **Safe with your data.** Files are written atomically to temporary names, moves verify source and destination identity + SHA-256 before removing originals, and heavy/untrusted preview decoders run out-of-process in an isolated worker.
- **Fits your OS.** On Windows: native Explorer context menu, Recycle Bin, OLE drag-out, MTP phones, and optional default file manager. On Linux: freedesktop trash, system clipboard, USB mount/eject, and native `xdg-desktop-portal` file chooser.

## Highlights

<table>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/dual-en.png" alt="Two panes with a Markdown preview"><br>
      <b>Dual panes &amp; live preview</b><br>
      Work across two folders side by side with F5/F6 transfer, folder comparison, and instant previews for Markdown, code, PDF, Office, and 3D.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/tiles-en.png" alt="Icons view with a photo preview"><br>
      <b>Rich media &amp; photo views</b><br>
      Details, List, Cards, Grid, Columns, and photo Timeline with smooth zoom, RAW/JXL/AVIF/HEIC/PSD/Figma support, magnifier, and mpv playback.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img src="docs/screenshots/git-en.png" alt="Git window: history with a branch graph and commit diff"><br>
      <b>Built-in Git client</b><br>
      Inline status badges, history with branch graph, side-by-side diff, file &amp; hunk staging, blame, stashes, tags, worktrees, and conflict tools.
    </td>
    <td width="50%" valign="top">
      <img src="docs/screenshots/disk-en.png" alt="Disk analyzer: interactive treemap of disk usage"><br>
      <b>Interactive disk analyzer</b><br>
      Spot what takes up space with an interactive treemap and ring chart (`Ctrl+Alt+U`), live filtering, duplicate finder, and safe cleanup.
    </td>
  </tr>
</table>

## Features

### Navigation & Workspace
- **Tabs & dual panes** (`Ctrl+\`), draggable splitters, shared or **per-pane tabs**, **drag tabs to pane edges to split** or out into new windows, **Open in new tab** (`Ctrl+Enter`), **Swap panes** (`Ctrl+U`), **Sync / Open in other pane** (`Alt+O` / `Ctrl+Alt+Enter`).
- **Quick Jump (`Ctrl+P`)** to recent, pinned, or known folders; **`/`** / **`Ctrl+L`** jumps to the address bar with Tab completion, **`↑`/`↓` input history**, and **wildcard search** (`*.jpg`, `*invoice*`); **Command Palette (`Ctrl+Shift+P` / `Ctrl+K`)** for every action.
- **Sidebar**: quick access or folder tree, **workspace icons strip**, **collapsible pin groups** (`Ctrl+D`), tag filters (`tag:` / `тег:`) with hover focus, drives with free space & **hide-drive** menu, live **non-empty Recycle Bin indicator** with *Empty Trash*, removable USB mount/eject, MTP devices, network shares, and a compact tool dock.
- **Single instance, session restore & low idle footprint**: tabs, panes, views, and window layout persist across restarts; folders opened externally route to the running instance; hiding to tray shuts down idle preview workers and trims GPU/thumbnail caches.
- **Languages & customization**: **English, Russian, German, and Simplified Chinese** out of the box (switched live in Settings), plus community catalogs and guides for [Themes](docs/THEMES.md), [Icon Packs](docs/ICONS.md), [Languages](docs/LANGUAGES.md), and [Plugins](docs/PLUGINS.md).

### Files & Operations
- **Own copy queue**: SSD-aware parallel small-file copying and Linux CoW (`FICLONE`) cloning, speed, elapsed time & ETA, pause/resume, cancel, conflict dialog (*Replace / Skip / Keep both* + *for all*), atomic `.part` publishing, and verified cross-device moves.
- **Undo / Redo (`Ctrl+Z` / `Ctrl+Shift+Z`)**: per-window FIFO-serialized stacks; copy undo verifies file identity before moving to Trash so user edits are never lost.
- **Power selection & fast creation**: multi-select, type-ahead, **Invert selection (`Ctrl+Shift+I`)**, **Select same extension (`Ctrl+Shift+E`)**, **Copy path (`Ctrl+Shift+C`)**, **Copy names**, **immediate inline rename** on New Folder/File + **nested path creation** (`a/b/c.txt`), bulk Windows MOTW unblock, and **The Shelf** (collect files from multiple folders and copy/move together).
- **Archives as folders**: browse `zip`, `7z`, `rar`, `iso/udf`, `tar` (`.gz/.zst/.xz/.bz2`), and split `.001` volumes with packed size & compression ratio; **drag files directly out of archives into external apps**; create & modify `zip`, `7z`, and `tar` archives (`Alt+F5`), extract (`Alt+F9`).
- **Batch rename (`Ctrl+Shift+R`)**: templates (`{name}`, `{ext}`, `{n:3}`, `{date}`, `{parent}`), regex find/replace, case transforms, and live preview.
- **Built-in tools as workspace tabs**: **Compare panes (`Ctrl+Shift+D`)**, **File compare** (side-by-side / unified diff with syntax highlighting and safe hunk copy), **Quick Compare** (size/date + on-demand SHA-256), **Duplicate finder**, **Auto-organizer**, **File converter** (documents, images, audio/video via Craft & ffmpeg), and **LocalSend** LAN transfer.

### Preview (`Alt+P`) & DirectLook (`Space`)
- **Images**: PNG, JPEG, **animated GIF & WebP**, **JPEG XL, AVIF, HEIC, JPEG 2000**, EXR, HDR, DDS, TGA, **SVG**, **PSD/PSB**, camera **RAW**, and **Figma / FigCraft** — decoded in the isolated worker with zoomable magnifier.
- **Documents & code**: **PDF** (`←`/`→` or `PgUp`/`PgDn` page navigation, `.ai`), **Word / PowerPoint / Excel / OpenDocument**, **Markdown**, **213+ syntax-highlighted languages** (worker-isolated), and streamed viewing for huge logs.
- **Video, audio & 3D**: built-in **mpv** player (seek, volume, worker-isolated audio covers/tags), **STL, OBJ, PLY, 3MF, glTF/GLB, STEP** interactive 3D viewer, font specimens, EXE/DLL metadata, and live folder totals.

### Search, Clouds & Plugins
- **Unified Search (`Ctrl+F` / `Ctrl+E`)**: switch between **Files**, **parallel Content search** (text, Office & cancellable PDF), and **Disk search** via the built-in trigram index, [Everything](https://www.voidtools.com/) (Windows), `plocate` (Linux), or `fzf`.
- **Clouds & remote servers as folders**: **S3**, **SFTP** (with `~/.ssh/config` aliases, keys & `ProxyJump`), **FTP/FTPS**, **WebDAV / Nextcloud**, **Immich**, and **Cloudreve** (with in-place edit & live connection test), plus SMB/NFS/GVfs/sshfs and **Windows Cloud Sync status** (OneDrive / Google Drive / iCloud / Dropbox pin & free-up-space).
- **Signed plugins** (Settings → Plugins): isolated add-ons verified against the release key before every launch. Ships with **Downloader** (HTTP, yt-dlp, gallery-dl, aria2 torrents with sequential streaming, browser extension, `Ctrl+J` Downloads tab) and **Semantic Search** (local multimodal search by meaning via EmbeddingGemma 2 + `llama.cpp`, CRC32-verified WAL, integrated into `Ctrl+P`).

### Windows and Linux

| Capability | Windows | Linux |
| --- | :---: | :---: |
| Dual panes, tabs, views, filters, grouping | ✅ | ✅ |
| Copy queue, archives, compare, batch rename, Git, disk map | ✅ | ✅ |
| Preview (images, PDF, Office, code, 3D, video, audio) | ✅ | ✅ |
| Native icons & thumbnails | ✅ | freedesktop thumbnailers |
| Context menu | Explorer + FolderFox | FolderFox |
| System file clipboard | ✅ | Built-in helper / `wl-clipboard` / `xclip` |
| Drag out to other apps | ✅ (OLE) | Wayland external drag |
| Trash / Recycle Bin (`trash:///`) | ✅ | ✅ (freedesktop) |
| Disk search | Built-in index, Everything, fzf | Built-in index, plocate, fzf |
| MTP devices (phones, cameras) | ✅ (native) | via GVfs |
| USB drives | Native drives | Mount & eject (`udisksctl`) |
| System file chooser ("Open / Save" dialogs) | Optional COM dialog | `xdg-desktop-portal` |
| Cloud sync status (OneDrive / Google Drive / iCloud) | ✅ (CFAPI pin / free up space) | — |

## Install

### Windows
From [GitHub Releases](https://github.com/kitsuneorg/folderfox/releases/latest):

- **`folderfox-vX.Y.Z-windows-x64-setup.exe`** — installer. Installs per-user (no admin) or for all users, with optional desktop shortcut, Explorer *"Open in FolderFox"*, default file manager integration (restored cleanly on uninstall), and `libmpv`.
- **`folderfox-vX.Y.Z-windows-x64.zip`** — portable. Unpack and run `folderfox.exe`.

### Linux
- **`folderfox-vX.Y.Z-linux-x64.tar.gz`** — unpack and run `./folderfox`, or `./install.sh` to install into `~/.local` with a desktop entry.
- **`folderfox-vX.Y.Z-x86_64.AppImage`** — `chmod +x` and run (uses system `libmpv2` if installed).

**Runtime requirements (Linux):** a Vulkan driver (`mesa-vulkan-drivers` or GPU driver), `libxkbcommon-x11-0`, `libwayland-client0`, and `fontconfig`. Optional tools (checked in *Settings → Programs*): `plocate`/`fzf`, `udisks2`, `wl-clipboard`/`xclip`, `sshfs`, `gvfs`, `xdg-utils`, `libmpv2`, `ffmpeg`.

<details>
<summary>FolderFox as the system file chooser on Linux (xdg-desktop-portal)</summary>

FolderFox implements `org.freedesktop.impl.portal.FileChooser` so browsers, Electron, and GTK/Qt apps can use it for Open/Save dialogs:

1. Run `./install.sh --portal` (installs `folderfox.portal` into `~/.local/share/xdg-desktop-portal/portals` and the D-Bus service into `~/.local/share/dbus-1/services`).
2. Configure `~/.config/xdg-desktop-portal/portals.conf` (or `hyprland-portals.conf`, `sway-portals.conf`, etc.):
   ```ini
   [preferred]
   default=hyprland;gtk
   org.freedesktop.impl.portal.FileChooser=folderfox
   ```
3. Run `systemctl --user restart xdg-desktop-portal`.

To test: run `folderfox --portal` in one terminal and in another:
```sh
gdbus call --session --dest org.freedesktop.portal.Desktop \
  --object-path /org/freedesktop/portal/desktop \
  --method org.freedesktop.portal.FileChooser.OpenFile "" "Test" "{}"
```
Make sure `WAYLAND_DISPLAY` / `DISPLAY` is exported to the user D-Bus session (e.g. `dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP`).

</details>

## Keys

Every shortcut can be rebound in **Settings (`Ctrl+,`)**. Core bindings:

| Keys | Action |
| --- | --- |
| **Enter** / double click | Open |
| **Ctrl+Enter** | Open folder in new tab |
| **Backspace** / **Alt+↑** | Parent folder |
| **Alt+← / Alt+→** | Back / forward |
| **Ctrl+\\** · **Tab** · **Ctrl+U** | Dual panes · switch side · swap panes |
| **Alt+O** · **Ctrl+Alt+Enter** | Sync other pane · open folder in other pane |
| **F5 / F6** | Copy / move to other pane |
| **F2** · **Ctrl+Shift+R** | Rename · batch rename |
| **Ctrl+A** · **Ctrl+Shift+I** · **Ctrl+Shift+E** | Select all · invert selection · select same extension |
| **Ctrl+F** · **Ctrl+E** · **Ctrl+P** | Filter · disk search · quick jump |
| **Ctrl+Shift+P** / **Ctrl+K** | Command palette |
| **Alt+P** · **Space** | Preview pane · DirectLook |
| **Ctrl+Alt+G** · **Ctrl+Alt+U** | Git window · disk analyzer |
| **Ctrl+Z** / **Ctrl+Shift+Z** | Undo / redo |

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
| Alt+Enter | Properties |
| Del / Shift+Del | Move to Trash / permanent delete |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste |
| Ctrl+Shift+C | Copy path |
| Ctrl+Z / Ctrl+Shift+Z | Undo / redo |
| Ctrl+H | Toggle hidden files |
| F5, Ctrl+R | Refresh (in dual panes, F5 copies to the other pane) |
| F6 | Move to other pane |
| Ctrl+\\ / Tab / Ctrl+U / Alt+O / Ctrl+Alt+Enter | Dual panes / switch side / swap / sync other / open in other |
| Ctrl+Shift+D | Compare panes |
| Ctrl+T / Ctrl+W / Ctrl+Shift+T | New tab / close tab / reopen closed tab |
| Ctrl+Enter / Ctrl+Shift+Enter | Open in new tab / open in new window |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+L, Alt+D, / | Focus address bar |
| Ctrl+P / Ctrl+Shift+P / Ctrl+K | Quick jump / command palette |
| Ctrl+D | Pin folder |
| Ctrl+F / Ctrl+Shift+F | Filter / filters & grouping |
| Ctrl+E | Disk search |
| Ctrl+J | Downloads tab |
| Alt+P / Space | Preview pane / DirectLook |
| Ctrl+Shift+S | Folder sizes |
| Ctrl+Alt+G / Ctrl+Alt+U / Ctrl+Alt+S / Ctrl+Alt+K | Git / Disk analyzer / Shelf / Clouds |
| F4, Ctrl+` | Terminal here |
| Ctrl+wheel | View zoom |
| Ctrl+= / Ctrl+- / Ctrl+0 | Interface scale |
| Ctrl+F6 / Ctrl+Shift+F6 | Cycle focus region |
| Ctrl+, | Settings |

</details>

## Settings & Storage

Settings live in `%APPDATA%\FolderFox\` on Windows and `~/.config/FolderFox/` on Linux (`session.json`, `keymap.json`, `appearance.json`, `preview.json`, `general.json`, `clouds.json`, `downloads.json`, `themes/*.json`, `i18n/*.json`). Full export/import and portable mode are available in Settings.

## Build

```sh
cargo build --release --locked
cargo build --release --locked --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target
```

- **Windows:** Rust MSVC (`x86_64-pc-windows-msvc`) → `target/release/folderfox.exe`.
- **Linux:** install `pkg-config libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev libx11-xcb-dev libxcb1-dev`.
- **Tests:** `cargo test --workspace --locked` and `cargo test --manifest-path crates/folderfox-preview-worker/Cargo.toml --target-dir target --locked` (run on both Windows and Linux in CI before every release).
- **Developer tools** (test sandbox, Tracy profiling, dhat, valgrind): see [docs/DEVELOPING.md](docs/DEVELOPING.md).

<details>
<summary>Code layout & release process</summary>

- **Workspace crates (`crates/`):** `folderfox-core` (platform-independent domain logic), `folderfox-archive` (zip/tar/7z/rar/iso), `folderfox-cloud` (S3, SFTP, FTP, WebDAV, Immich, Cloudreve), `folderfox-preview-worker` & `folderfox-preview-protocol` (out-of-process decoders), `folderfox-localsend`, `folderfox-plugin`, `folderfox-win`, `folderfox-dialog`, `folderfox-setup`.
- **Root crate (`src/`):** `workspace.rs`, `pane.rs`, `fs.rs`, `ops.rs`, `ops_queue.rs`, `history.rs`, `preview.rs`, `viewers/`, `git_ui.rs`, `disk_usage.rs`, `cloud_vfs.rs`, `index.rs`, `settings.rs`, `updater.rs`.
- **Releases:** bump `version` in root `Cargo.toml`, all workspace crates, and the standalone `crates/folderfox-preview-worker/Cargo.toml`, update the `packaging/` manifests (Flatpak, Nix, Winget, AppStream), add a `## [X.Y.Z]` section to `CHANGELOG.md` / `CHANGELOG.ru.md`, commit, then `git tag vX.Y.Z && git push origin vX.Y.Z`. CI verifies `tag == version` and publishes Windows & Linux artifacts with SHA-256 checksums and GitHub build attestations.

</details>

## Limitations

- Creating and modifying archives supports `zip`, `7z`, and `tar`; `rar` and `iso` archives are read-only (creating `.rar` requires an external `rar` binary).
- MTP devices are native on Windows and accessed via GVfs on Linux.
- External drag-out on Linux requires Wayland.

## Code signing policy

Windows release binaries are not Authenticode-signed yet. The signing steps
are present in the GitHub Actions workflow, but they stay off until a signing
service is configured, so Windows may show a publisher warning on first run.

Every release artifact is built by this repository's GitHub Actions workflow
from tagged sources and published with SHA-256 checksums and GitHub build
provenance attestations. Bundled third-party binaries (`libmpv-2.dll`) are
shipped as their authors publish them.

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
  yt-dlp and Deno from GitHub and gallery-dl from Codeberg; on Windows it downloads aria2 from GitHub, while on Linux it uses the system `aria2c`. The Semantic Search plugin downloads the EmbeddingGemma 2 GGUF model from Hugging Face and `llama.cpp` binaries from GitHub only when you trigger a download or index; all indexing and search runs locally.
- the opt-in community catalog (`kitsuneorg/folderfox-community`): only
  when you open the Themes, Icon Packs, or Languages catalog in Settings,
  FolderFox fetches its index and the file you choose from
  `raw.githubusercontent.com/kitsuneorg/folderfox-community`; a theme you
  submit from Settings is sent to the project's submission endpoint, which
  opens a pull request against `kitsuneorg/folderfox-community`.

The browser extension sends links only to FolderFox on this computer. The list
of files and the button over videos need access to the sites you open; they are
off until you switch them on. The list is kept in the memory of the browser and
is gone with the tab.

## License

[MIT](LICENSE)

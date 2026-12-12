<div align="center">

# FolderFox

**A fast native file manager for Windows and Linux**

Rust · [GPUI](https://www.gpui.rs/) (the Zed engine) · [gpui-kit](https://github.com/longbridge/gpui-kit)

[![build](https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml/badge.svg)](https://github.com/kitsuneorg/folderfox/actions/workflows/build.yml)

[Download](https://github.com/kitsuneorg/folderfox/releases) ·
[Features](#features) ·
[Keys](#keys) ·
[Install](#install) ·
[Build](#build) ·
[Русский](README.ru.md)

</div>

![Icons view with a photo preview](docs/screenshots/tiles-en.png)

![Two panes with a Markdown preview](docs/screenshots/dual-en.png)

![Git window: history with a branch graph and the changes of a commit](docs/screenshots/git-en.png)

![Disk analyzer: a map of what takes up space](docs/screenshots/disk-en.png)


---

FolderFox draws on the GPU, reads a folder with one system call and no extra
disk access, and stays smooth in folders with hundreds of thousands of
files. It fits into the system: on Windows the Explorer context menu,
recycle bin, clipboard and drag and drop work as in Explorer and MTP
devices open as ordinary folders; on Linux it has its own context menu,
the freedesktop trash, the system clipboard and USB sticks, and can be the
default file manager and the system file chooser.

The interface is in Russian or English (Settings → View), switchable on
the fly; more languages can be added as JSON files.

## Features

### Navigation
- **Tabs** and **two panes** per tab (Ctrl+\\); the splitter is dragged with
  the mouse. Tabs can be reordered and dragged out into **a new window**.
- Address bar, back / forward history, side mouse buttons.
- **Ctrl+P**: jump to a recent, pinned or any known folder by a few letters;
  **/** in the list goes straight to the address bar with folder
  completions (Tab completes), Esc goes back to the list.
- **Command palette** (Ctrl+Shift+P): every command by name, with its keys.
- **Home**: the start page with drives, places, pinned and recent folders.
- Sidebar: quick access or a **folder tree**; with two panes, shared tabs or
  **separate tabs per pane**.
- Sidebar: **pinned folders** (Ctrl+D or drag), drives with used space, USB
  sticks (mount and eject), **MTP devices**, **network**.
- Folder shortcuts open inside FolderFox, long paths (>260) work.
- Tabs, panes and sizes are restored after a restart.
- **One instance**: a folder opened from another program goes to the
  running FolderFox, in a new tab or a new window (a setting).

### Files
- Multi-select (Ctrl/Shift+click, Shift+arrows, Ctrl+A), type-ahead by name.
- **Own copy queue**: progress, speed, time left, pause, cancel, and
  "Replace / Skip / Keep both" with "for all". A file is written to a
  temporary one and replaces the old file only when complete.
- The clipboard works with other file managers both ways (Explorer on
  Windows; `wl-copy` / `xclip` on Linux). Cut files are drawn faded.
- Drag and drop: between panes, onto folders, onto the sidebar, from other
  programs into FolderFox and (on Windows) **from FolderFox out** to Explorer, a
  messenger, a browser. To or from a network location it always copies.
- **Archives**: create one from the selection (zip, tar, tar.gz/xz/zst/bz2,
  with a compression level), extract here or into a folder, copy files into
  zip and tar archives.
- **Properties** (Alt+Enter): type, sizes with live folder totals, dates,
  permissions and owner, file system, git branch, index options.
- **Batch rename**: templates `{name}`, `{ext}`, `{n:3}`, `{date}`,
  `{parent}`, find and replace (regex too), case, live preview.
- **Compare panes** highlights new, newer, older and different files and
  selects what the other side lacks: F5 copies it.
- Symbolic, hard and reflink links (Linux); link targets next to names.
- "Terminal here" (F4, Ctrl+`), with the terminal of your choice.

### View
- Details in three sizes, tiles and icons in three sizes with
  **thumbnails**: Ctrl+wheel or the slider in the bottom right corner.
- **Interface scale**: Ctrl+= / Ctrl+− / Ctrl+0.
- Preview on the right or **at the bottom**.
- **Filters** by type, size, date; masks like `*.jpg; *.png` and regular
  expressions `/…/` in the filter field.
- **Grouping** by type, date, size or letter; groups collapse.
- **Folder sizes** right in the size column (Ctrl+Shift+S), sortable.
- **Git status** next to file names in repositories; ignored files faded.
- **Git window** (Ctrl+Alt+G): history with a branch graph and search, changes
  side by side, staging file by file or part by part, commits, branches,
  stashes, tags, worktrees and conflicts. The history of a file and the authors
  of its lines open from the context menu. Private repositories work with the
  logins Git already has, or FolderFox asks and passes the answer to Git
  without saving it.
- Themes: system, light, dark, an accent color, or your own JSON themes.

### Preview (Alt+P)
- Images (also JPEG XL, AVIF, HEIC, JPEG 2000, EXR, HDR, DDS, TGA), **SVG**, **PSD/PSB**, camera **RAW**,
  **Figma / FigCraft** files, with a **magnifier** (wheel, drag, 1:1).
- **PDF** with page flipping, also `.ai`.
- **Documents**: Word and PowerPoint as real pages (storytold libraries);
  on Windows optionally with the same handler as Explorer. Excel and
  OpenDocument as tables and text.
- **Video and audio player** in the preview (sound, pause, seek, volume)
  with mpv: on Windows download it in Settings → Programs (or put
  `libmpv-2.dll` next to `folderfox.exe`); on Linux the `libmpv2`
  package. Without it a video frame is shown (freedesktop thumbnailers or
  ffmpeg).
- Code with **syntax highlighting** (213 languages), **Markdown** as a
  formatted page; huge text files and logs are streamed as you scroll.
- **Archives**: folders inside, sizes, compression; a click previews a file.
- Folders: what is inside by type and the **total size**, counted live.
- **3D models**: STL, OBJ, PLY, 3MF, glTF/GLB and **STEP**: rotate with the
  mouse, zoom with the wheel.
- Audio tags, length and cover; video length and resolution; **fonts** as
  a sample text; exe/dll version and publisher.
- Each kind can be switched off in the settings (Preview tab), along with a
  size limit for heavy files.

### Search, devices, network
- **Disk search** (Ctrl+E): **FolderFox's own index** (built the way plocate
  builds its database: sorted paths in zstd-compressed blocks plus trigram
  lists; a whole disk is a few dozen MB and a query takes milliseconds),
  [Everything](https://www.voidtools.com/) on Windows, `plocate` / `locate`
  on Linux, **fzf** (fuzzy, best matches first) or a walk of the open
  folder; chosen in the settings. The index updates itself once a day; a
  folder can be indexed again or left out in its Properties, and the whole
  index can be reset.
- **MTP devices** (phones, players, cameras, readers) on Windows: browse,
  copy both ways, rename, delete, open files. On Linux through GVfs.
- **Archives as folders**: zip, 7z, tar, tar.gz/zst/xz/bz2 and single
  .gz/.zst/.xz/.bz2 files; opening a file or copying it out extracts it.
- Network drives and `\\server\share`; on Linux NFS, SMB, SSHFS, ZFS and
  **GVfs**: `smb://`, `sftp://`, `ftp://`, `dav://`, `mtp://` addresses
  connect right from the address bar (with a password prompt), plus
  "Browse network" and a "Connect to server" form in the sidebar.
- `sftp://` goes through **sshfs** when it is installed, so ssh-agent keys
  and the whole `~/.ssh/config` (aliases, IdentityFile, ProxyJump) work.
- **Clouds and servers as folders**: Nextcloud, WebDAV, Immich, Cloudreve,
  S3 storage, FTP and SFTP (with aliases and ProxyJump from
  `~/.ssh/config`, on Windows too).

### Plugins
- Separate programs, installed in Settings → Plugins and started only when
  used. FolderFox works the same without them.
- Only packages signed with the release key are installed. Before every start
  the files are compared with the signed package.
- Plugins are released apart from FolderFox, as often as they need, and
  update by themselves once a day when they have nothing to do (a switch in
  Settings → Plugins). A version with a known hole is withdrawn and does not
  start.
- **Downloader**: files, videos, sound, pictures and torrents by link, with
  pause and resume; m3u8 videos and all photos of an account too. Uses yt-dlp,
  gallery-dl and aria2 and fetches them when needed (on Linux, install `aria2`
  for torrents). A browser extension for Chrome, Edge and Firefox comes with
  it.
- **Downloads tab** (Ctrl+J): progress, speed and history of all downloads, a
  new link for one that has expired, SHA-256 of a file.

### Settings
- **Every key can be rebound** (Ctrl+,): click a key, press the new
  combination. A taken combination is removed from the other command with
  a warning.
- Changes apply at once, without a restart.
- "Make default" turns FolderFox into the default file manager (Windows: for
  your account, no admin; Linux: `xdg-mime`), "Restore" puts the previous
  one back.
- The About tab lists the optional external programs (found or not) and
  the libraries FolderFox is built from, with licenses.

### Windows and Linux

| | Windows | Linux |
|---|:---:|:---:|
| File work, tabs, two panes, filters, views | ✅ | ✅ |
| Copy queue, archives, compare, batch rename | ✅ | ✅ |
| Preview of images, text, folders, 3D, video | ✅ | ✅ |
| Native icons and video/PDF thumbnails | ✅ | freedesktop thumbnailers |
| Context menu | Explorer's | FolderFox's own |
| System file clipboard | ✅ | `wl-clipboard` / `xclip` |
| Drag out to other programs | ✅ | — |
| Trash | ✅ | ✅ (freedesktop) |
| Disk search | Everything, fzf | plocate, fzf |
| MTP devices (phones, players, cameras) | ✅ | through GVfs |
| USB sticks | as drives | mount and eject (`udisksctl`) |
| System file chooser ("Open…" dialogs) | — | xdg-desktop-portal |

## Install

### Windows
From the [releases](https://github.com/kitsuneorg/folderfox/releases):

- `folderfox-vX.Y.Z-windows-x64-setup.exe`: the installer. Installs for you
  only (no admin) or for all users, adds FolderFox to Start and to "Apps"
  for uninstalling. Optional, all off by default: a desktop shortcut,
  "Open in FolderFox" in the Explorer menu of folders and drives, FolderFox as
  the default file manager (the uninstaller puts the previous one back),
  and libmpv for the video and music player.
- `folderfox-vX.Y.Z-windows-x64.zip`: portable. Unpack the whole folder and
  run `folderfox.exe`.

For disk search run [Everything](https://www.voidtools.com/).

### Linux
Download `folderfox-vX.Y.Z-linux-x64.tar.gz`, unpack it and run `./folderfox`, or
`./install.sh`: it installs FolderFox into `~/.local` and adds a menu entry.

Or take `folderfox-vX.Y.Z-x86_64.AppImage`: `chmod +x` and run, nothing to
install (libmpv is not inside: the player uses the system one if present).

Needed: a Vulkan driver (Mesa `mesa-vulkan-drivers` or your GPU's driver),
`libxkbcommon-x11-0`, `libwayland-client0` and fontconfig; desktop
distributions already have them. Optional, each enables only its feature:
`plocate` or `fzf` (search), `udisks2` (USB sticks), `wl-clipboard` or
`xclip` (clipboard), `sshfs` (sftp with your keys), `gvfs` (network, MTP),
`xdg-utils` (open with), `libmpv2` (player), `ffmpeg` (video frames).
Settings → Programs shows which ones were found and how to install the rest.

## FolderFox as the system file chooser (Linux)

FolderFox can replace the "Open / Save" dialog in every app that goes through
xdg-desktop-portal (browsers, Electron, GTK/Qt programs): it implements
`org.freedesktop.impl.portal.FileChooser`. The chooser is an ordinary
FolderFox window (panes, tabs, preview) with a bottom bar: "Select" / "Save",
"Cancel", a file type list and a name field when saving. Double click or
Enter on a file picks it; overwriting an existing file asks first.

1. Install: `./install.sh --portal` (puts `folderfox.portal` into
   `~/.local/share/xdg-desktop-portal/portals` and the D-Bus service into
   `~/.local/share/dbus-1/services`; for a distribution package copy the
   same files from `packaging/` into `/usr/share/...` and set `Exec=` to
   `/usr/bin/folderfox`).
2. Choose FolderFox in `~/.config/xdg-desktop-portal/portals.conf` (for
   Hyprland `hyprland-portals.conf`, for Sway `sway-portals.conf` and so on):

   ```ini
   [preferred]
   default=hyprland;gtk
   org.freedesktop.impl.portal.FileChooser=folderfox
   ```

3. `systemctl --user restart xdg-desktop-portal`.

To test: `folderfox --portal` in a terminal (the service on the session bus),
then in another one: `gdbus call --session --dest
org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop
--method org.freedesktop.portal.FileChooser.OpenFile "" "Test" "{}"`. The
window needs `WAYLAND_DISPLAY` / `DISPLAY` in the environment of the D-Bus
service: in Hyprland add `exec-once = dbus-update-activation-environment
--systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP`. If something is wrong the
dialog simply does not open and the app gets a refusal; service logs:
`journalctl --user -e`.

## Keys

Every combination can be changed in the settings (Ctrl+,). The main ones:

| | |
|---|---|
| **Enter** / double click | Open |
| **Backspace**, Alt+↑ | Parent folder |
| **Alt+← / Alt+→**, side mouse buttons | Back / forward |
| **Ctrl+C / X / V** | Copy / cut / paste |
| **Del** / Shift+Del | To trash / delete for good |
| **F2** | Rename (several files: batch rename) |
| **Ctrl+Shift+N** | New folder |
| **Ctrl+T / Ctrl+W** | New / close tab |
| **Ctrl+\\** · **Tab** | Two panes · other pane |
| **F5 / F6** | Copy / move to the other pane |
| **Ctrl+F** · **Ctrl+Shift+F** | Filter · filters and groups |
| **Ctrl+E** · **Ctrl+P** | Disk search · go to folder |
| **Ctrl+Shift+P** | Command palette |
| **Alt+P** | Preview |
| **Ctrl+wheel** · **Ctrl+= / −** | Icon size · interface scale |
| **Ctrl+,** | Settings |

<details>
<summary>All combinations</summary>

| Keys | Action |
|---|---|
| Enter / double click | Open (several files: each in its own program) |
| Click, Ctrl+click, Shift+click | Select, add, select a range |
| Shift+arrows / Home / End / PgUp / PgDn | Extend the selection |
| Ctrl+A / Esc | Select all / clear the selection |
| Right click, Shift+F10, Menu | Context menu (Shift: extended, Windows); on empty space: the folder menu |
| Backspace, Alt+↑ | Parent folder |
| Alt+← / Alt+→ | Back / forward |
| F2 | Rename |
| Ctrl+Shift+R | Batch rename |
| Ctrl+Shift+N | New folder |
| Alt+F5 | Create archive |
| Alt+F9 | Extract to folder |
| Alt+Enter | Properties |
| Del / Shift+Del | To trash / delete for good |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste |
| Ctrl+H | Hidden files (also in Settings → View) |
| F5, Ctrl+R | Refresh (with two panes F5 copies to the other one) |
| F6 | Move to the other pane |
| Ctrl+\\ | Two panes |
| Tab | Other pane |
| Ctrl+Shift+D | Compare panes |
| (no key) | Move tab to a new window (also: right click the tab, or drag it out of the window) |
| Ctrl+T / Ctrl+W | New / close tab |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+L, Alt+D | Address bar |
| Ctrl+P | Go to folder |
| Ctrl+Shift+P | Command palette |
| Ctrl+D | Pin folder |
| Ctrl+F | Filter |
| Ctrl+Shift+F | Filters and grouping |
| Ctrl+J | Downloads tab |
| Ctrl+E | Disk search |
| Letters | Jump to a name |
| Alt+P | Preview |
| Ctrl+Shift+S | Folder sizes |
| F4, Ctrl+` | Terminal here |
| Ctrl+wheel | View: details, tiles, icons |
| Ctrl+= / Ctrl+- / Ctrl+0 | Interface scale |
| Ctrl+, | Settings |
| Drag and drop | Same drive: move; other drive or network: copy. Shift moves, Ctrl copies |

</details>

## Where settings live

| File | Contents |
|---|---|
| `%APPDATA%\FolderFox\session.json` | Tabs, panes, pinned and recent folders, sizes, scale |
| `%APPDATA%\FolderFox\keymap.json` | Rebound keys (only the differences from the defaults) |
| `%APPDATA%\FolderFox\appearance.json` | Theme and accent color |
| `%APPDATA%\FolderFox\preview.json` | What the preview shows |
| `%APPDATA%\FolderFox\downloads.json` | History of the Downloads tab |
| `%APPDATA%\FolderFox\general.json` | Language, search engine, terminal and other general settings |
| `%APPDATA%\FolderFox\themes\*.json` | Your own themes |
| `%APPDATA%\FolderFox\i18n\<code>.json` | Your own translations |

On Linux the same files are in `~/.config/FolderFox/`.

## Build

```sh
cargo build --release
```

Windows: Rust with MSVC (`x86_64-pc-windows-msvc`); the result is
`target/release/folderfox.exe`.

Linux: needs `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev
libvulkan-dev libfontconfig-dev libfreetype-dev libx11-xcb-dev libxcb1-dev`.

Tests: `cargo test --workspace`; they are run on both systems before a tag.

Developer features (test data, Tracy profiling, heap profiling, valgrind)
are described in [docs/DEVELOPING.md](docs/DEVELOPING.md).

The Windows code can be checked from Linux without the Windows SDK if
`llvm-rc` is in `PATH` (a stub that creates the file given after `/fo` is
enough):

```sh
rustup target add x86_64-pc-windows-msvc
cargo check --target x86_64-pc-windows-msvc
```

A release Windows exe can't be built on Linux: GPUI's release shaders need
`fxc.exe`, so CI builds the release on `windows-latest`.

### Releases
CI builds Windows and Linux from a version tag, or when started by hand
(artifacts `folderfox-windows-x64` and `folderfox-linux-x64`). To release a version: bump `version` in
`Cargo.toml`, add a section to `CHANGELOG.md`, commit, then
`git tag vX.Y.Z && git push origin vX.Y.Z`. CI checks that the tag matches
the version and publishes a release with the exe, zip, tar.gz and AppImage;
the release text comes from the CHANGELOG.

<details>
<summary>Code layout</summary>

| Module | What it does |
|---|---|
| `src/workspace.rs` | Window: tabs, toolbar, sidebar, splitters, copy queue, Ctrl+P, compare, windows |
| `src/pane.rs` | Folder pane: list, icon grid, selection, history, filters, groups, batch rename |
| `src/fs.rs` | Reading folders (`FindFirstFileExW` on Windows), drives and mounts, MTP through `IShellFolder`, archives |
| `src/ops.rs` | Copy queue, shell operations (`SHFileOperation`, `IFileOperation`), trash, clipboard, links |
| `src/preview.rs` | Preview: file kinds, PDF pages, tables, thumbnails, folder contents and size |
| `src/viewers/` | Format readers: PDF, SVG, PSD, RAW, STEP, Office, audio, fonts, exe, code highlighting, text streaming |
| `src/prevhandler.rs` | Explorer preview handlers in a child window |
| `src/model3d.rs` | STL/OBJ/PLY/3MF/glTF loaders and a software rasterizer |
| `src/icons.rs` | Shell icons on background STA threads |
| `src/shellmenu.rs` · `src/menu.rs` | Explorer context menu on its own STA thread · FolderFox's own menu (Linux) |
| `src/dragout.rs` | Drag out through OLE |
| `src/everything.rs` | Disk search: Everything over IPC (`WM_COPYDATA`), `plocate`, fzf, folder walk |
| `src/gvfs.rs` · `src/sshfs.rs` | Network locations through GVfs and sshfs |
| `src/portal.rs` · `src/picker.rs` | xdg-desktop-portal file chooser backend |
| `src/keymap.rs` · `src/settings.rs` · `src/palette.rs` | Commands and keys, settings window and themes, command palette |
| `src/session.rs` · `src/instance.rs` | Saved tabs and panes · single instance |

</details>

## Limitations

- New archives and copying into archives work for zip and tar only; 7z is
  read-only, RAR is not supported.
- Disk search on Windows needs a running Everything (or fzf for the open
  folder).
- MTP devices are native on Windows only; on Linux they go through GVfs.
- On Linux there is no dragging out to other programs.

## Code signing policy

Windows release files are signed through SignPath. Free code signing
provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

- Committers and reviewers: [FolderFox maintainers](https://github.com/kitsuneorg)
- Approvers: [FolderFox maintainers](https://github.com/kitsuneorg)

Only files built by this repository's GitHub Actions workflow from tagged
sources are signed, and every signing request is approved by hand. Bundled
third-party binaries (`libmpv-2.dll`) are shipped as their authors publish
them and are not signed by this project.

## Privacy

FolderFox has no telemetry and sends nothing about you or your files anywhere.
It connects to the network only for:

- update checks: the GitHub releases of this repository (or a mirror you
  set), turned off in Settings → System and
  integration;
- servers you add yourself: cloud accounts, SFTP/FTP/WebDAV, network
  folders, LocalSend (off by default);
- programs you download in Settings → Programs: libmpv, ffmpeg and fzf from
  their releases on GitHub;
- plugins you install: the package and the signed list of plugin versions
  come from the GitHub releases of this repository; with plugins installed
  and their updates on, the list is fetched once a day. The downloader connects to the links you give it and fetches
  yt-dlp, Deno and aria2 from GitHub and gallery-dl from Codeberg.

The browser extension sends links only to FolderFox on this computer. The list
of files and the button over videos need access to the sites you open; they are
off until you switch them on. The list is kept in the memory of the browser and
is gone with the tab.

## License

[MIT](LICENSE)

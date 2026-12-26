# Changelog

Releases are built by CI from `v*` tags; the tag must match `version` in
`Cargo.toml`. The section of a version below becomes its release notes.

## [0.9.0] - 2026-12-26

### Appearance and navigation

- Preview changes in Appearance Studio, import version 2 themes and try experimental Wallpaper Glass with an accent sampled from your desktop.
- Open QuickJump to browse matches by folder. Hold Space to peek at a result. Hold Alt while dragging to preview a drop without copying files.
- Keep zoom and pan between photos in DirectLook with L. Pin a destination for F5/F6 when working with three or more panes.

### Files, Git and extensions

- Browse earlier commits in Git Time Machine and compare them with your working tree without checking out another revision.
- Compare folders side by side and copy individual differences in either direction. Resolve file conflicts when pasting into archives. Folder conflicts keep both copies, even with Replace All. Extract or compress directly to the other pane.
- Plugins can provide previews, columns and virtual locations. Unsigned local plugins require Developer Mode.
- Browse community themes and icon packs by popularity, date or name. Likes use the official catalog service and require no account.

### Reliability

- Improved recovery from damaged settings, cloud overwrite failures and conflicting profile edits. Fixed Windows crashes in Appearance and Git History.
- Expanded PDF text search to 2 MiB per document and updated German and Chinese translations.

## [0.8.0] - 2026-12-25

### New Features & Workspace UX

- **Unified Search modes & parallel content search:** switch seamlessly between **Files**, **Content**, and **Disk** search chips inside the search bar (`Esc` exits search cleanly); content search now runs in parallel across 2–6 bounded workers with an ASCII fast path, per-file hit capping, and a cancellable worker gate for PDF/Excel files.
- **Embedded workspace tool tabs:** Duplicate Finder, File Compare, and Auto-organizer now open directly inside integrated workspace tabs alongside `git:///`, `disk:///`, and `downloads:///`.
- **Windows Cloud Sync status (CFAPI):** displays OneDrive / Google Drive / iCloud / Dropbox sync state in a dedicated Cloud Status column, with context-menu actions to **Keep on this device** (pin) or **Free up space** (unpin) and placeholder checks before thumbnail/FFmpeg decoding.
- **Drag-to-split tabs & full-row DnD:** drag any tab to a pane edge to split immediately; drag files from anywhere across a Details row (with selection highlight stopping cleanly at the Size column edge), with icons/thumbnails + multi-item count badges in the drag preview and distinct drop-target styling.
- **4 built-in languages & community catalogs:** added built-in **German (`de`)** and **Simplified Chinese (`zh`)** translations alongside English and Russian, plus online catalogs and guides for [Themes](docs/THEMES.md), [Icon Packs](docs/ICONS.md), and [Languages](docs/LANGUAGES.md).
- **Cloud accounts overhaul:** connected accounts now appear at the top of the modal with in-place **Edit** (preserving IDs, roots, and jump targets), live **Test Connection** (including SFTP host-key init and Immich probe), pinned action bar, credential eviction on edit/delete, and session-secret fallback when the OS keychain is unavailable.
- **Quality of life:** immediate inline rename when creating a new folder or file, tag hover-dimming and `tag:`/`тег:` filter syntax, archive compressed size & ratio column, bulk Mark-of-the-Web (MOTW) unblock on Windows, sequential torrent streaming (`Job.streamable`) in Downloader, What's New dialog on upgrades, and optional first-run Windows default file manager prompt.

### Performance, Memory & Isolation

- **SSD-aware parallel small-file copying & Linux `FICLONE`:** small-file `Copy` batches (`<= 4 MiB`) automatically parallelize on non-rotational SSD/NVMe drives (detected via sysfs on Linux and `StorageDeviceSeekPenaltyProperty` on Windows) while staying sequential on spinning HDDs; Linux also uses `FICLONE` CoW cloning on btrfs/XFS with `unix_identity` Undo guards.
- **Tray VRAM/GPU cleanup & memory diagnostics:** hiding to tray shuts down idle preview workers and trims shared `ThumbCache` generations to free VRAM/RAM; Diagnostics now include a `[Memory]` breakdown.
- **Complete preview worker isolation:** moved modern photo codecs (JXL, AVIF, HEIC, JPEG 2000 with magic-byte content sniffing), `lofty` audio tags/artwork, and thumbnails (dedicated `THUMB` slot) into `folderfox-preview-worker`, eliminating untrusted codec crashes from the UI process.

### Architecture, Safety & Packaging

- **Typed `Location`, `LocationCaps` & unified `commands::availability()`:** replaced ad-hoc URI string checks with an 11-variant typed `Location` model, `transfer_plan()` parity across DnD/F5/F6/paste, and workspace-wide `clippy::disallowed_methods = "deny"` enforcement.
- **Per-window Undo/Redo & Semantic Search WAL:** isolated Undo/Redo stacks per window with strict archive/file stamp validation; added CRC32-checksummed WAL integrity checks and fail-closed poison handling in `plugins/semantic`.
- **Live Windows 11 QA fixes & ARM64 packages:** fixed live Dark ↔ Light titlebar re-rendering, multi-selection preview summary card, unfocused selection row contrast, theme palette tile truncation, and Windows boot-time `Instant` safety; added Linux `aarch64` AppImage, Windows ARM64 `setup.exe`, and Winget / Flatpak / Nix packaging manifests.

## [0.7.2] - 2026-12-24

### Built-in Git & UI Polish

- **Embedded Git tab (`git:///`):** opening Git (`Ctrl+Alt+G` or clicking the status-bar branch) now opens an integrated workspace tab instead of a modal dialog, with a two-column History view, responsive wrapping for commit/header bars, auto-hidden empty preview/command bar, and full `Alt+←` / `Alt+→` keyboard history navigation.
- **Refined UI & preview inspector:** fixed missing Lucide icons in release builds, refined selection fill vs. thin cursor border and muted inactive-pane tint, aligned Properties/Details under images/PDF/3D/video into a single two-column grid, added multi-selection summary (`Selected: N · size`) in the preview header, auto-hid empty preview on `disk:///` and `downloads:///`, tucked 11 rare context-menu items into "More" by default (preserving custom overrides), and replaced Settings → Context Menu buttons with a compact 3-column radio table.
- **Cloud & Downloads polish:** added persistent field labels and protocol-aware URL placeholders in Cloud settings, and added a quick "Plugins" button in the empty Downloads tab.

### Architecture, Performance & Isolation

- **Isolated SVG/SVGZ preview & protocol v2.0:** moved user SVG/SVGZ rendering (`resvg`) into `folderfox-preview-worker` with `O_NONBLOCK` regular-file checks, 64 MiB cap, and automatic downscaling under `MAX_RASTER_PIXELS`; removed unused protocol commands (`RenderRaster`, `InspectModel3d`, `Cancel`) and `stl_io`/`tobj` from the worker; added strict `build_id` version verification on handshake; moved SVG cache clearing off the UI thread.
- **Pure `render()`, `AppSignals` & `StatusBarView`:** extracted `StatusBarView` into its own GPUI `Entity` so cursor movement no longer re-renders the entire `Workspace` when the command bar is hidden; added `AppSignals` for `save_error`, `date_groups_epoch`, and `ops_rev`; moved `set_side_active` and remaining `is_dir()` / `archive::split()` checks off the UI thread.

### Fixes

- **Columns, Compare & ZIP:** adapted Columns view to actual pane width so the active folder stays visible; excluded hidden entries and synthetic `".."` rows from `ComparePanes` (`Ctrl+Shift+D`); fixed ZIP compression ratio display when packed size exceeds raw size; blocked file operations (F5/F6/drop) from targeting `git:///` URIs; preserved source permissions on fallback backup in `copy_hunk`.

## [0.7.1] - 2026-12-24

### Performance & Engine

- **GPUI Fast (`gpui-fast 0.1.24`):** switched `gpui-kit` to the `gpui-fast` rendering/layout backend across both the main app and Windows setup wizard (with single-engine build and zero `aws-lc`/`cmake` dependencies).
- **Smoother navigation & pure `render()`:** split `PaneEvent::SelectionChanged` so cursor movement no longer triggers address-bar sync or session saves; moved conflict dialogs and window-bounds persistence out of `Workspace::render`; moved preview cache clearing off the UI thread; per-account cloud dirty revisions (`dirty_revision_for`).

### New Features & UX

- **Text comparison upgraded to `component::diff` + syntax highlighting:** side-by-side and unified diff views with text selection/copy, hunk folding, atomic `copy_hunk` under `ActivityGuard`, bounded Myers fallback, and worker-isolated syntax highlighting in both file compare and Git diff.
- **Animated GIF & WebP previews:** renders multi-frame GIF/WebP animations with a strict 64 MiB / 200-frame memory budget checked before frame allocation.
- **Drag-out from open archives:** drag files directly out of ZIP/7z/TAR/ISO archives into external apps on Linux (Wayland) and Windows (OLE) via private `0700` staging directories with a shared 256 MiB budget and automatic cleanup.
- **Address bar & search upgrades:** `↑`/`↓` input history with draft restore in both the address bar and search box, plus direct wildcard mask search (`*.jpg`, `*invoice*`) from the address bar.
- **Sidebar upgrades:** one-click saved workspaces icon strip at the bottom of the sidebar, non-empty Recycle Bin indicator with right-click "Empty Recycle Bin" confirmation dialog, collapsible Favorite pin groups, and hiding individual drives from the sidebar (restorable in Settings).
- **Quality of life:** nested path creation (`a/b/c.txt` and `a/b/c/`) in New Folder/New File dialogs, elapsed duration on finished operation cards, and Quick Look PDF navigation (`←`/`→` for files, `PgUp`/`PgDn` for PDF pages).

### Fixes & Reliability

- **Keyboard & `Tab` dispatch:** fixed `Root::Tab` stealing focus from the address bar (collapsing autocomplete), `QuickJump` (`Ctrl+P`), and `Workspace` (walking toolbar buttons); fixed `Enter` on highlighted address completions and `Escape`/`Backspace` in Hop mode (`Alt+J`); moved `hop_focus` onto a zero-size child so clicking empty chrome never steals `FilePane` focus.
- **Background worker & shutdown safety:** spawn `preview-worker` from a single persistent thread (fixing Linux `PR_SET_PDEATHSIG` worker exits during PDF content search), record errors on panicking jobs in `FinishGuard`, reopen a window if closing the last window leaves a paused/conflict job waiting, guard Undo/Redo and Git write operations with `ActivityGuard`, flush settings on `SIGTERM`, version session writes at snapshot time, key preview poison cache by `(path, mtime, size)`, and apply Win32 `long_path` (`\\?\`) in `folderfox-win`.
- **Accessibility & CI:** added `Role::List`/`ListItem` to `FilePane` and Command Palette, migrated all 34 GPUI tests to `#[gpui_kit::test]`, and added Windows ARM64 `cargo check` to test CI.

## [0.7.0] - 2026-12-23

### Major Framework & Dependency Upgrades

- **GPUI Kit 1.1.0 & GPUI 0.3.0 (`wgpu` 31):** upgraded `gpui-kit` (`0.13.0 → 1.1.0`) and `gpui` (`=0.3.0`) across the main app and Windows setup wizard, fixing dialog resize-handle layering via `ResizeOverlay` (`RenderOnce` + `layer_priority`).
- **Updated core libraries (zero CMake/NASM):** updated `storytold/*` document/design engines (`craft-libs`, `wordcraft`, `deckcraft`, `figcraft`), `moxcms 0.9`, `russh 0.67`, `hadris-*` 3.0.0-rc.5, `ureq 3.6.0`, and `rustls 0.23.49` using the `ring` crypto provider (no `aws-lc-rs`/`cmake` dependency).
- **Isolated `folderfox-preview-worker` workspace:** separated the out-of-process preview worker into its own Cargo workspace while keeping shared release/dev optimization profiles and CI coverage.

### Architecture, Reliability & Safety

- **Unified split-pane model (`SplitLayout`) & session persistence:** replaced dual `left`/`right` + `split` tracking with a single tree-based `SplitLayout` using monotonic `PaneId`s; all split commands (`swap`, `sync`, `toggle`, `next`, `close`, `duplicate`) now work cleanly with 3+ panes, and full split trees + Back/Forward histories persist cleanly in `session.json` (backwards-compatible with `v0.6.x`).
- **OS-locked auto-updater state machine:** replaced PID lock files with OS advisory file locks (`File::try_lock` on `update_state.oslock`), unified all state transitions under `with_state(...)`, introduced a typed `UpdateStage` enum, persisted `Idle` before deleting `.bak` backups (with background retry), and skipped `startup_guard` early in service modes.
- **Archive safety & completeness:** added typed `ArchiveError` (eliminating substring-based password detection), materialized safe TAR hardlinks using actual written paths with `O_NOFOLLOW` / `(dev, ino)` / Windows reparse-point checks and `wanted` pre-filtering, surfaced skipped TAR entries as warnings, wired progress/cancel/byte-limit `Observer` into ISO extraction, preserved pre-existing directories in `drop_if_password_error`, preserved DST-ambiguous ZIP timestamps, and bounded the archive index cache (8 archives / 250k entries, always keeping the most recent archive).
- **Cloud, FTP & Git hardening:** added per-phase `ureq` timeouts (connect/headers + idle read/write timeouts for large transfers), redacted `CloudProfile` secrets in `Debug`, made remote folder matching case-sensitive while protecting case-insensitive FTP servers against silent overwrites (`copy_file`, `try_server_move`, `free_name`, `ftp::put`, `ftp::move_to`, `same_remote`, and fail-closed `LIST` parsing), preserved Immich `SEEN` lookups across dirty invalidations, pruned orphaned `.stamp` files, scoped `git` subprocess timeouts to read-only queries (so `add`/`commit`/`checkout`/`push`/`pull` are never aborted mid-write), surfaced `git status` errors, fixed porcelain `-z` `R`/`C` rename parsing, and fixed progress double-counting on `AlreadyExists` retries.
- **Settings, privacy & UI responsiveness:** serialized `general.json` generation checks, atomic writes, and `SAVE_ERROR` under `GENERAL_WRITE_LOCK` so `flush_general_save()` always waits for in-flight writes; masked `CustomButton` `command`/`label`/`args` in diagnostic reports; moved external-drag file checks and archive `is_file()` lookups off the UI thread; and debounced watcher-triggered `refresh_git` (300 ms with 2 s ceiling).

## [0.6.4] - 2026-12-23

### Reliability, Data Safety & Security

- **Auto-updater crash protection:** verified updates now confirm only after the main window actually opens (or immediately under `--no-window`), ignore service/CLI invocations (`--api`, `--portal`, `--pick`, `--set-default`), serialize state transitions across concurrent launches with a stale-PID-recovering lock file, automatically roll back and re-exec the previous version if a launch crashes, skip `failed_version` on subsequent checks, and clean up stale `.failed-<pid>` files.
- **Archives & large files:** fixed extracting archive directories into existing directories without false conflict prompts (preserving the prompt for RAR/ISO), preserved PAX sizes over 8 GiB, promoted surviving hardlinks when deleting or renaming a tar hardlink target, added multi-frame `.zst` decoding, capped growing files during tar packing with a non-fatal warning (while still rejecting truncated files), propagated Mark of the Web (`Zone.Identifier`) on Windows ZIP extraction, and allowed symlinked destination roots while still blocking symlink traversal inside relative paths.
- **Cloud, MTP & cross-device safety:** sealed cached cloud/MTP copies as read-only and preserved local user edits as `.local-edits-N` on eviction, blocked path-separator injection in cloud entry names, restricted glTF external buffers to the model directory, scanned imported settings for shell presets/toolbar commands and Git submodules for risky hooks, and extended Windows `MoveFileExW` with `\\?\` / `\\?\UNC\` UTF-16 encoding for paths over 240 characters.
- **Active-job & tray protection:** tray Quit, post-import Restart, and updater Restart now wait for active file operations, downloads, batch renames, and updates; the tray event loop stays responsive while waiting and cancels deferred quit when a window is opened; minimizing to tray only activates when the tray icon is actually registered (and resets if Windows Explorer fails to re-add it).
- **Disk Cleanup & Undo:** excluded `.bak` files and `%APPDATA%`/`%LOCALAPPDATA%`/`~/.local/share` roots from false-positive leftover cleanup, fixed browser ancestor matching, and snapshotted archive state for consecutive `ArchiveAdd` undos.

### UI Responsiveness, Panes & Polish

- **4,000+ file folders & nested splits:** fixed a panic when `patch_listing` crossed the 4,000-entry threshold; clicking rows in nested split panes now activates the clicked pane immediately, updates the address bar, and tracks the previously active pane deterministically; password-retry dialogs keep the original extraction destination.
- **Off-UI-thread performance:** moved `.lnk` resolution, file picker scanning, Git UI queries, Disk Usage scans, `general.json` writes (debounced 150 ms, flushed on quit), `BatchRename` previews, and large-folder sorting/filtering (4,000-entry async threshold + 75 ms debounce) off the UI thread; cached `custom_actions.json`.
- **Accessibility, themes & shortcuts:** enforced WCAG AA (`>= 4.5:1`) accent contrast across all 43 built-in/community themes (`>= 7.0:1` for High Contrast), added `Ctrl+Y` redo, `F11` fullscreen, resilient `keymap.json`/`preview.json` loading, `Enter` confirmation across rename/alias/convert dialogs, accessible tooltips in Preview/Quick Look, and `SECURITY.md` / `CONTRIBUTING.md`.
- **Packaging & CI:** added `.deb`/`.rpm` runtime dependencies, switched `linux-arm64` builds to `ubuntu-22.04-arm`, and hardened `plugins.yml` so transient network/5xx errors never overwrite the plugin index.

## [0.6.3] - 2026-12-22

### New Features & UX Improvements

- **Community Theme Market:** browse, preview, and one-click install community themes from `kitsuneorg/folderfox-themes` directly in **Settings → Themes**, with strict URL/redirect/SHA-256 verification, palette validation, and isolated `catalog-<id>.json` storage so user themes are never overwritten.
- **Per-folder layouts & columns:** per-folder view mode, zoom, and grouping now persist cleanly in `layouts.json` (with background locked writes and safe session restore), collapsed group states are remembered per folder, and an opt-in **Link target** column (`Columns` button in the Details header) shows symlink/junction targets on both Windows and Linux.
- **UI polish & feedback:**
  - **Drag action hint:** file drag previews now show the expected operation and destination (`Move → …` / `Copy → …` / `Cannot move here`) with zero I/O on mouse move, toggleable in **Settings → Interface → Mouse & scrolling**.
  - **Tabs & breadcrumbs:** horizontal tab drag shows a 2 px insertion marker and adds **Move left / Move right** to the tab menu; overflowing breadcrumbs now support horizontal wheel scrolling.
  - **QuickJump (`Ctrl+P`):** standard/semantic mode toggle (`Tab`) now syncs the input icon, placeholder, and empty-state message and prevents `Enter` from jumping to a stale semantic result while loading.
  - **Downloads:** copying a download link flashes a **Copied** confirmation in the row and details button, and running downloads with an unknown total size show an indeterminate activity bar + `Loading…` status instead of `0%`.
  - **Optional list styling & live Recycle Bin:** added opt-in **Alternate row shading** and **Hide labels under tiles** toggles in **Settings → Interface**, plus live Recycle Bin refresh while open.
- **Linux "Always open with…":** set default apps per MIME type directly from the context menu via `xdg-mime default` (no shell, strict `.desktop` ID validation, app allowlist, unsafe MIME blacklist, off the UI thread).

### Safety, Reliability & Platform Fixes

- **ARM64 auto-updater & Linux packaging:** fixed architecture-aware release asset selection (`windows-arm64.zip`, `linux-arm64.tar.gz`, `aarch64.AppImage`) in the updater and fixed AppStream metadata release replacement in CI/DEB/RPM packaging.
- **Data safety & privacy:** added `sync_all()` + recursive SHA-256 verification to Linux cross-device moves, resilient `session.json` recovery with `.corrupt-<ms>` backup, hard field/byte caps on CSV export, Linux `inotify` watch budget with BFS traversal, and home-path redaction (including `Debug`-escaped Windows paths) in debug logs.

## [0.6.2] - 2026-12-20

### Fixes & UX Improvements

- **Photo & Quick Look framing:** fixed downscaled large photos, PDFs, SVGs, and thumbnails (`sharp`-backed images) rendering with black borders on all four sides in enlarged Quick Look windows, while keeping small standalone images at 1:1.
- **No more stuck drag ghosts:** fixed floating drag previews (`index.html`, tab pills) and the tab split-zone overlay sticking to the cursor without holding the mouse button after double-clicking a file or clicking a tab.
- **Large text/HTML stream preview:** switched the `Content::Stream` list wrapper to `v_flex` and tracked a monotonic `blocks_loaded` counter so streamed files never stall on `…` after fast block loads.
- **Downloads discoverability & details:** added one-click **Downloads** buttons in the top bar (next to File Operations), inside the **File Operations** popover, and directly in the sidebar bottom dock; clicking any download row now expands a rich details panel (status, error, progress, current/peak speed, ETA, connections, chunk map, source URL with copy button, path, plugin, and completion time).

## [0.6.1] - 2026-12-20

### Fixes & New Features

- **Preview & Quick Look fixes:** fixed images, videos, and PDFs collapsing to minimum height after the first rendered frame (`div` → `v_flex` container in `preview.rs` and `look.rs`), and fixed the Quick Look (`Space`) title-bar close button (`×`) getting clipped on narrow windows or high DPI.
- **Native `.torrent` preview:** added a pure-Rust Bencode `.torrent` viewer with file list (up to 2,000 rows), trackers, piece info, private badge, creation metadata, RFC 3174 SHA-1 `info_hash`, and a **Copy magnet** button.
- **Community themes + Zed & Telegram import:** added 31 curated community palettes (Catppuccin, Tokyo Night, Dracula, Nord, Gruvbox, One Dark/Light, Rosé Pine, Kanagawa, Everforest, Solarized, Monokai Pro, Ayu, GitHub, Flexoki, Vesper) grouped under Built-in / Community / User themes with live search, plus local import for **Zed (`.json`)** and **Telegram (`.tdesktop-theme`, `.tdesktop-palette`, `.attheme`)** themes.
- **UX & robustness polish:** added a draggable height resize handle under vertical tabs in the sidebar, `Ctrl` + marquee drag to flip (XOR) selection, single-line sanitization for archive entry names containing line breaks, and WebDAV reverse-proxy self-entry filtering with URL credential redaction in error messages.

## [0.6.0] - 2026-12-20

### New Features & UX Improvements

- **File commands & navigation:** added **Duplicate** and **New folder from selection…** actions, `%VAR%` environment variable expansion in the address bar, optional synthetic `..` parent row in the file list (safely excluded from selection/operations), right-click navigation history menus on **Back / Forward**, **Shift+click multi-sort** in Details headers, and **spring-loaded folders** in the sidebar and folder tree.
- **Vertical tabs, customizable toolbar & Home:** added **Vertical tabs** in the sidebar (`Settings → Interface → Tab style`), a **Customizable Toolbar** with reorderable actions and user-defined command buttons (`{folder}`, `{file}`, `{files}`, `{name}`), visibility toggles for all 5 **Home** sections, and an accessibility (`aria_label`) pass across icon buttons.
- **Tags & PDF content search:** added boolean `tag:` filter queries (`AND`, `OR`, `NOT`, `-tag:`, parentheses) plus a clickable **Tags** section in the sidebar, and added **PDF text search** in `Ctrl+E` content search routed safely through the isolated `folderfox-preview-worker` IPC.
- **Preview upgrades:** added a native cross-platform **`.eml` email viewer** (headers, attachments, searchable body) and a **Hex dump** mode (`Hex` / `Show in Hex`) for inspecting binary files.
- **Compare upgrades:** added **Recursive folder compare** (`Subfolders` toggle, symlink-loop safe) in Quick Compare and **hunk copy (`→` / `←`)** with atomic writes and line-ending preservation in Text Diff.
- **Archive UX & safety:** added **7z in-place delete and rename**, interactive **extraction conflict resolution** (`Replace` / `Skip` / `Rename` / `Cancel`) with atomic replacement, **Mark of the Web (`Zone.Identifier`)** propagation on Windows extraction, **Undo/Redo** for archive rename and add, and a lock badge on encrypted archive entries (zip/rar/7z).
- **Converter & CLI:** added spreadsheet export to **JSON**, **Markdown**, and **HTML**, **Images → PDF** conversion, and a headless CLI (`folderfox convert --to <ext> [--out <dir>] <files...>`).
- **Properties:** added single-pass **SHA-384** and **SHA-512** checksums (with hash matching) and a Windows **Unblock** (`Zone.Identifier` / MOTW) button.
- **Windows reliability & MTP:** isolated third-party Windows shell context-menu extensions (`IContextMenu`) in a helper process (`folderfox --shell-menu`) so crashing DLLs cannot crash FolderFox, and upgraded **MTP (phone/e-reader) transfers** with read-only detection, `PKEY_FreeSpace` preflight checks, live Job-panel progress/cancel, and aborted-copy cleanup.
- **Visual polish & Glass 2.0:** fixed light imported-theme hover contrast, accent text readability, custom color preservation in Carbon, repeated glass-material opacity resets, live file-list glass swatches in Settings, 100–200% DPI layout clipping, and a hover crash on pinned folders.
- **Packaging & CI:** added native **`.deb`** and **`.rpm`** Linux packages and **ARM64** (`linux-arm64`, `windows-arm64`) CI builds.

## [0.5.6] - 2026-12-19

### New Features & UX Improvements

- **Collapsible plugins & resizable modals:** plugins in Settings → Plugins now start collapsed (showing name, version, description, enable toggle, and Expand/Collapse button); large popup modals (Semantic Search, File/Folder Compare, Duplicates, Cloud Manager, Git Panel, Organizer, LocalSend, Convert, Shelf, Properties, Custom Actions, Time Machine, Workspaces) support native invisible 8-edge/corner resizing with double-click corner reset; title-bar tabs now shrink smoothly as the window narrows so window controls never get pushed off-screen.
- **Modular Disk Cleanup & faster duplicates:** added 4 cleanup categories in Disk Usage (`Large files`, `Empty folders`, `Temporary junk`, `App leftovers`) powered by the safe before/after cleanup pipeline, plus verified 4 KB head+tail pre-hashing in Duplicates.
- **Preview upgrades:** added `Ctrl+F` find in text/code/Markdown previews and live row filtering in CSV/TSV/XLSX/ODS tables, a Copy button on Markdown code blocks, click/double-click/`Ctrl+C` cell copying in tables, preserved scroll offset when the same file reloads externally, and `Esc` closing the find bar first in QuickLook.
- **Address bar & tab navigation:** added `Ctrl+Shift+L` to jump to a path in the clipboard, smart replace-on-paste when pasting a full path into the address bar, horizontal mouse-wheel scrolling over the tab strip, and asynchronous folder-summary hover cards on background tabs and breadcrumbs.
- **File pane & archives:** added **Freeze order** (`Alt+F`), a live **Changing** indicator for actively written files, background folder **read-ahead** caching on hover/selection, and direct drag-and-drop onto `.zip` and `.7z` archives in the file list.
- **Custom Context-Menu Actions:** promoted from `dev` to full release with a resizable manager in Settings → Context Menu, safe shell-free argument parsing with `{path}`/`{dir}`/`{name}` placeholders, extension/scope filters, and optional confirmation.
- **Rename by Example:** added a "By example" mode in Batch Rename that infers prefixes, suffixes, replacements, case changes, extension changes, and sequential numbering from 1–2 examples with inline red/green diff previews.
- **Unified Content Search (`Ctrl+E`):** added pure-Rust exact/regex search inside text, code, and Office files (DOCX/XLSX/PPTX/ODF) via `text:` prefix or the "In text" toggle, showing matched line numbers and snippets directly below each result.
- **Folder Time Machine (`Ctrl+Shift+H`):** added Windows Volume Shadow Copies (VSS, no admin required) + FolderFox operation history timeline with folder diff filtering and non-overwriting file restore.
- **Named Workspaces (`Ctrl+Alt+W`) & Hop Mode (`Alt+J`):** save and switch named tab/split/pane layouts from the sidebar or `Ctrl+Alt+W`, and jump directly to tabs, breadcrumbs, pinned places, and visible rows via prefix-free keyboard hints (`Alt+J`).
- **Build & safety hygiene:** trimmed dev debug info (`debug = false` for deps, `line-tables-only` for app crates) and added `opt-level = "s"` for rare heavy decoders plus `string_slice = "warn"` across core crates.

## [0.5.5] - 2026-12-16

### Security, Reliability & Audit Fixes

- **Startup & Markdown safety:** switched CLI parsing to `args_os()` so non-UTF-8 Linux paths never crash at startup; fixed UTF-8 byte-slice panic on multibyte Markdown URLs; hardened external Markdown link confirmation (`open_centered`, `DialogId`, `Enter` via `.on_ok`).
- **Dialogs, shortcuts & UI responsiveness:** fixed archive password dialog focus and `Enter` submit; resolved default shortcut collisions (`QuickConvert` → `Ctrl+Alt+Q`, `SplitVertical` → `Ctrl+Alt+V`) and preserved defaults when invalid keys are stripped from `keymap.json`; made Tab Search live-filter on typing and open on `Enter`; moved settings import staging, cloud keychain calls (with 5s `secret-tool` timeout), preview thumbnail/info prep, and context-menu selection probes off the UI thread; cached settings page disk lookups; fixed file-compare Curtain alignment, image decode limits, and `RenderImage` GPU cleanup; ensured closing a LocalSend offer via `Esc`/close immediately rejects and clears pending state.
- **Archives, file ops & Linux trash:** created archive/conversion/rotation temp files exclusively (`create_new` + `O_NOFOLLOW`), refused silent plaintext appends into encrypted ZIPs without a password, fixed copying folders into symlinked destination directories, hardened cross-device (`EXDEV`) Linux trash restore and payload-first trash emptying, enforced preview byte limits on RAR extraction, blocked `".. "` trailing-dot/space archive paths on Windows, and reported parallel ZIP worker open errors.
- **Cloud & Windows hardening:** disabled automatic redirects on Immich API calls (`x-api-key` never leaks cross-origin) and verified `2xx` responses on downloads; fixed `with_scheme` host/IP parsing (`localhost.evil.com` no longer downgraded to HTTP) and non-ASCII `parse_http_date` panics; added backup-swap rollback on Cloudreve overwrites, pre-rename checks on FTP, streaming byte limits on cloud thumbnails, SFTP symlink-loop protection, and case-sensitive remote path comparison; hardened Windows virtual paste (`vfiles`), Recycle Bin `$I` restore validation, `desktop.ini` 64 KiB read cap, USN `nameindex` subdirectory retention, `DllCanUnloadNow` refcounting, silent `--all-users` uninstall cleanup, and multi-install `update_state.json` isolation.
- **Plugins (`semantic` & `downloader`) & CI:** fixed `semantic` model downloads on moderate connections (`timeout_per_read` + `timeout_recv_response` + HTTP 416 resume), added single-flight locking, `index.bin` bounds validation and atomic save, `--api-key` auth for `llama-server`, inactivity `Idle` reporting, stale chunk cleanup, and bounded `pdftotext` stdout; prevented duplicate plugin spawns during shutdown and replaced per-keystroke search threads with a single latest-wins worker; added `timeout_per_read`, process-group `SIGKILL`, and atomic inbox claim in `downloader`; upgraded CI to `cargo-nextest` with faster release builds (`codegen-units = 16`) on standard GitHub runners.

## [0.5.4] - 2026-12-15

### Fixes & Improvements

- **Linux dialogs (`New Folder`, `New File`, `Rename`, `Semantic Search`):** fixed `Enter` silently closing the dialog before `commit_name` could run (`Dialog::on_ok` returned `true` by default in `gpui-base 0.13`, clearing `name_input` before `InputEvent::PressEnter` ran).
- **Accurate editor & terminal detection (Linux & Windows):** stopped misidentifying OpenZFS's `/sbin/zed` / `/usr/sbin/zed` daemon as the Zed code editor; verified Unix executable bits in `PATH`; added detection for `vim`, `nvim`, `hx` (Helix), `nano`, `micro`, `gvim`, `neovide`, `nvim-qt`, JetBrains IDEs, and Flatpak editors; auto-wrapped TUI editors (`vim`/`nvim`/`hx`/`nano`/`micro`) in the detected Linux terminal on launch; expanded terminal detection (`Windows Terminal`, `Rio`, `GNOME Console (kgx)`, `Ptyxis`, `Tilix`, `Terminator`, `MATE Terminal`, `LXTerminal`, `Sakura`, `URxvt`).
- **Dependency updates:** updated 21 safe patch/minor crates (`tar 0.4.47`, `rarchive 0.1.2`, `lzma-rust2 0.26.1`, `ppmd-rust 1.6.0`, `wgpu 30.0.2`, `tokio 1.54.2`, `gpui-fast-* 0.1.23`, `indexmap 2.15.0`, `tracing*`, etc.) without pulling in `aws-lc-sys`/`cmake`.

## [0.5.3] - 2026-12-15

### Features & Fixes (Linux, Semantic Search & UI)

- **Dedicated Semantic Search window (`Ctrl+Alt+F`):** two-column DigUp-style modal (accessible from the toolbar, Tools menu, `Ctrl+Alt+F`, or `Ctrl+P`) with modality filter chips (`All / Text / Code / Documents / Photos / Media`), scope toggle (`Everywhere / Current folder`), matched location & excerpt card, and a live embedded `Preview` pane that updates as you browse results.
- **Linux clipboard file pasting:** disabled `wl-clipboard-rs` automatic text mirroring (`omit_additional_text_mime_types(true)`) so `file:///...` URIs no longer leak into `text/plain;charset=utf-8` / `UTF8_STRING`; matched Thunar's MIME set and target ordering on both Wayland and X11.
- **`Backspace` & text-input focus:** excluded `Input` from `FilePane` (`FilePane && !Input`) and `Undo`/`Redo` (`Workspace && !Input`) key contexts and guarded `GoUp` when a dialog is open, so `Backspace` deletes text normally in all inputs instead of navigating to the parent folder.
- **Folder/file creation from context menu on Linux:** fixed context menu `DismissEvent` stealing focus back from newly opened dialogs ("New folder", "New file", "Rename"), routed "New folder" directly to the pane, focused name inputs via `InputState::focus`, and guarded `NewFolder` on `folderfox:home`.
- **Smooth splitter dragging:** added a full-window drag-capture overlay while resizing splitters so fast mouse movement on Linux/Windows never loses the drag or triggers hover repaints on underlying lists.
- **Spreadsheet preview & QuickLook (`Space`):** fixed horizontal scrolling and drag-panning by setting the explicit total sheet width on the grid container, added `Shift+wheel` horizontal scrolling, and clipped long cell text cleanly with ellipsis so it never overflows adjacent cells.

## [0.5.2] - 2026-12-15

### Plugins & Semantic Search

- **Search provider capability in `folderfox-plugin`:** added backward-compatible `Capability::Search`, `SearchHit`, `ToPlugin::Search`, and `FromPlugin::SearchResults` so signed plugins can answer semantic/content search queries without bloating the core binary.
- **Semantic Search plugin (`semantic`, pure Rust):** new optional signed plugin powered by **EmbeddingGemma 2** (`ggml-org/embeddinggemma-2-GGUF`) and on-demand official `llama.cpp` binaries (Vulkan GPU with CPU fallback, SHA-256 verified). Indexes text, code, Office documents, PDFs, images, and video frames incrementally into a compact binary vector store (`index.bin`).
- **Semantic mode in `Ctrl+P` (`QuickJump`):** when a search plugin is installed and active, `Ctrl+P` adds a **Files and folders / By meaning** toggle (`Tab`), displaying relevance `%`, matched line/timestamp location, and text snippet, with `Enter` to navigate and `Ctrl+Enter` to open in a split pane.

## [0.5.1] - 2026-12-14

### Features & UX

- **Nested split panes & drag-tab-to-split:** arbitrary horizontal and vertical split layouts (`SplitHorizontal` `Ctrl+Shift+\`, `SplitVertical` `Ctrl+Alt+S`, `CloseSplitPane`) powered by `SplitNode`, plus dragging any tab onto the left/right/top/bottom edge of a pane to open it directly in a split.
- **File comparison (`Shift+F2` / `Space` on 2 files):** side-by-side / split-curtain / pixel-diff image comparison with diff percentage, virtualized LCS text diff with *Differences only* filter, and binary SHA-256 comparison — all computed off the UI thread.
- **Universal `Ctrl+P` Quick Jump:** unified fuzzy jump across folders and indexed files (`Folders` / `Files` sections), with `Ctrl+Enter` to open directly in a split pane.
- **Interactive Shelf Dropzone:** drop files directly onto the sidebar Shelf card, preview stacked items, run quick copy/move/clear actions, or drag the whole stack back into any folder.
- **Radial Quick Converter (`Ctrl+Alt+C`) & inline file progress badges:** format-selection ring with output filename preview and specific lossy/PSD-flatten hints, plus per-file progress and completion checkmarks in the file list.
- **Tabs & renaming upgrades:** pin tabs (left-aligned with pin icon, protected from close), custom tab titles (`RenameTab`), `SearchTabs` (`Ctrl+Shift+B`) across open and recently closed tabs, `CloseDuplicateTabs`, sequential `Tab`/`Shift+Tab` inline renaming, and automatic Windows-invalid character sanitization (toggleable in Settings).
- **Searchable Settings & Context Menu:** bilingual (`Ctrl+F` RU/EN) Settings search with per-setting `↺` reset buttons, type-to-filter in the FolderFox context menu, flicker-free pane search refinement, Copy path format (`Raw` / `Quoted` / `Forward slashes`), optional Explorer-style KB file sizes, smart archive extraction (avoids double `foo/foo/` nesting), and automatic navigation up to the nearest existing parent when the open folder is deleted externally.
- **Safe Disk Cleanup with Before → After report:** bounded cleanup plan (up to 2,000 items), pre-delete symlink/metadata verification, JSONL cleanup log, and a summary card showing freed space and drive free space before → after.

### Performance, Windows & Security

- **Windows installer & WinGet reliability:** static CRT (`+crt-static`) for `folderfox-setup.exe` (no VCRedist dependency), fixed `--uninstall --silent` self-delete exit code, and added GitHub build provenance attestations (`gh attestation verify`).
- **Windows rendering & transfer speed:** modern DWM Acrylic (`DWMWA_SYSTEMBACKDROP_TYPE = 3`) on Windows 11 22H2+ with move/resize pause on 21H2, seek-penalty-aware `fastcopy` thread scaling (HDD: 1 thread, SSD↔SSD: 4–12 threads), and 4-thread parallel small-file copy over SMB/network shares.
- **Security hardening:** archive extraction blocks symlink directory traversal (`create_dir_all_no_symlink`), checks free disk space, and caps ZIP entries to their declared uncompressed size; Markdown preview confirms non-`http(s)` links; WebDAV blocks `https → http` downgrade and cross-host redirects and filters unsafe entry names; Windows Fast Recycle Bin verifies `$Recycle.Bin\<SID>` is not a reparse point and matches owner SID; 7-Zip/WinRAR drag-and-drop protects temporary files before OLE drop completes; auto-updater falls back to `releases/latest` redirect when GitHub API is rate-limited (403/429) and ignores SemVer `+build` metadata.

## [0.5.0] - 2026-12-14

### Interface & Power-User Features

- **Warm Carbon theme, tabular typography & visual polish:** refreshed the default Carbon palette with warm graphite surfaces and a terracotta fox accent (`#E5714A`, WCAG AA verified), monospaced/tabular numbers in file sizes, dates, disk usage, and drive capacity, separate selection and keyboard-cursor outlines, adaptive contrast labels on disk treemap blocks, unified 4 px bar heights, Lucide icons in Git actions, shared `ui::kbd()` keycaps on Home and Command Palette, and cleaner status copy.
- **Design, scaling and anti-slop cleanup:** fixed View popover overflow (3×2 grid), scaled titlebar/tabs/sliders/tree indents with `ui::s()`, rebuilt the Git dialog header and compact single-row sidebar tool dock with a "Tools" overflow menu, fixed `disk:///` double-slash breadcrumbs, duplicate Preview Size row, phantom Details right border, and double status bar on `disk:///`, enabled 2-line Grid captions, made Settings navigation scrollable and indexed "Appearance" in Settings search, showed exact filenames in permanent delete and pre-selected filename stem in `F2`, added WCAG AA contrast indicator in Settings → Custom colors, removed the broken duplicate `theme_studio.rs` and marketing workspace modes, and gated `collections_ui`/`custom_actions_ui` behind `--features dev`.
- **Power-user navigation & selection:** added **Open in new tab** (`Ctrl+Enter`) and expanded tab context menu (Duplicate, Close others, Close to the right, Reopen closed, including per-pane tabs), dual-pane **Swap panes** (`Ctrl+U`), **Sync other pane** (`Alt+O`), **Open in other pane** (`Ctrl+Alt+Enter`), plus **Invert selection** (`Ctrl+Shift+I`), **Select same extension** (`Ctrl+Shift+E`), and **Copy names**.

### Fixes & Reliability

- **Safer file moves, undo/redo and conflict replacement:** `ops_queue` uses a unified O(1) ownership log (`Done`) with colliding-root guards and cross-job history invalidation; cross-volume moves verify both source and published destination (stamp + SHA-256) before unlinking; Windows `rename_no_replace` enforces strict same-volume `MoveFileExW` without silent cross-device fallback; Undo/Redo uses a generation counter (`record_gen`) and `MoveMergeBack` so concurrent operations never resurrect stale redo entries or lose retry targets; symlink copy Undo verifies raw link targets.
- **Cloud, downloader, updater and IPC hardening:** S3 XML responses are bounded and validated to EOF with `x-amz-copy-source-if-match` and exact rollback; remote empty-dir pruning uses non-recursive `delete_empty_dir` (never recursive WebDAV `DELETE`); cloud downloads use exclusive `create_new` `.part` files with size + fsync verification; downloader restarts cleanly when a redirected/changed URL moves; updater reports every `.bak` restore failure and marks `rollback_failed`; settings import uses atomic `.tmp-<pid>` staging with a `.ready` manifest; Linux clipboard helper validates request framing and size limits; cloud dirty tracking uses a monotonic revision per window; Quick Compare re-stamps files after SHA-256 and handles non-UTF-8 Unix names; search index streams changes + blocks with visibility filtering before `limit`; preview worker aborts cleanly if watchdog thread spawn fails.

### Performance

- **Non-blocking UI & bounded caches:** `ops::run` routing, address-bar path resolution, and `DiskView` filtering run off the GPUI thread; `DiskView` caches duplicate sets and sorted child rows; `Timeline` scrubber uses binary search (`partition_point`); `IconCache` bounds icon-pack textures (`8192`) and pending loads (`512`) with proper `drop_image`; `watch_jobs` avoids idle 4 Hz redraws when a finished error remains in the ops panel; `index::refresh_dirs` performs filesystem listing outside the `CHANGES` lock.

## [0.4.1] - 2026-12-13

### Fixes & Reliability

- **Extracting from a RAR no longer deletes a file that was already there.** When the name was taken, the copy was written as "name (2)" but cancelling or a failure removed the original, and a successful extraction pointed at the old file.
- **A replace Windows refuses leaves the old file exactly as it was.** A read-only target keeps its attribute, and no hidden partial copy stays behind (a read-only source made it undeletable).
- **Batch rename never overwrites a file.** A new name taken in the meantime fails only that item; when an item cannot get its old name back (a half-done swap), it is kept next to it under a free name and the notification says where.
- **Opening several files reports the ones that failed** in one notification: how many, and the first reason.
- **The splitters move at once in a compact window.** With a saved split or preview height that the window had to shrink, a drag started from the saved value and the border stood still until the pointer covered the difference.
- **Security and safety hardening:** blocked `sshfs` option injection and `..` mountpoint traversal; enforced plugin revocation on launch and auto-resume; removed in-process COM preview handler fallback; added root/OS directory guards and proper Windows NTFS junction handling in permanent delete; verified client PID and rejected remote clients on the Windows dialog pipe; bounded LocalSend connections/request lines, atomic `.part` placement, query encoding, and non-symlink send walk; prevented `.obj` `mtllib` external reads, glTF node cycles, RAW JPEG limit bypasses, RAR extraction bombs, `known_hosts` injection/ReDoS, and installer UAC argument quoting bugs.
- **Performance, memory and cross-platform fixes:** cached grid line layouts and drag selection paths across frames; avoided per-frame `clouds.json` reads and UI-thread synchronous `TextStream` reads; removed per-file `sync_all()` from bulk copies; fixed multi-window GPU texture disposal in `ThumbCache` and `DiskView` plus idle-tray cleanup and `ByteLruCache` compaction; fixed Linux Trash and cross-device Move on FAT32/exFAT/NTFS/SMB; stopped `index` live-watcher symlink recursion and released watched drives on Windows USB safe removal; fixed Windows tray icon loading (`MAKEINTRESOURCEW(1)`), `TaskbarCreated` recovery, File Chooser `Escape`, QuickLook cursor priority, type-ahead double letters, loading/filter hints, and modal live search.
- **Atomic file publishing, Move safety and durable transfers:** default copy/move/cloud/downloader publishing uses non-replacing atomic renames and checks file identity (`FileStamp` + SHA-256) before replacing targets or unlinking Move sources; cross-device Linux moves flush file data and parent directories cleanly (handling symlink destination dirs and rejecting `EROFS`); symlink moves read targets before touching destination; folder moves prune only exact planned source directories; cloud moves strictly verify remote file size before deleting sources; LocalSend verifies received/sent sizes and bounds HTTP response headers.
- **Safer Undo / Redo:** Undo and Redo execute strictly in FIFO order across windows without racing on intermediate paths; Copy Undo (including partial/interrupted copies) uses `CopyManifest` with size/mtime/SHA-256 checks so user-edited files are preserved and only newly created empty folders are removed; merged folder moves and empty-directory moves undo and redo cleanly while preserving foreign files.
- **Archive extraction & creation hardening:** ZIP extraction reserves the shared byte budget atomically before each chunk, cleans only its own newly created partial file on error (never touching pre-existing files), and reports `file_done` only for accepted files; selective ISO extraction enforces the caller byte limit; archive collection and TAR creation never follow symlinks; reopening edited files from an archive preserves edits in a separate working copy.
- **Installer, plugins and Windows integration:** `folderfox-setup` rollback reports every restore error and preserves `.folderfox-old` backups when targets are locked; Windows dialog self-healing never disrupts another working installation's live COM registration and invokes `%SystemRoot%\System32\icacls.exe`; plugin upgrades recover `.old-<id>` backups automatically; Windows file-watcher updates match mixed-case names cleanly.
- **Compare & Quick Compare:** dual-pane Compare counts unique differing pairs without double-counting, flags file-vs-folder name collisions, and clearly states top-level size/date scope; Quick Compare reports read/metadata/SHA-256 errors with a Retry button, adds a Differences-only filter + counter, and virtualizes lists past 300 rows.
- **Interface, accessibility & large-folder responsiveness:** added `Ctrl+F6` / `Ctrl+Shift+F6` region focus cycling (preserving `F6` for Move) and accessible names across icon-only toolbar, tab, rail, sidebar, command-bar, job-card and keymap buttons; disambiguated similar long filenames cut in the middle; wrapped full filenames in HoverCard and removed overlapping row tooltips; made the first `Escape` clear an active filter; compacted deep breadcrumbs on narrow windows and aligned command-palette list height to whole rows; moved large-directory (`>= 20 000`) watcher patches off the UI thread with lossless event coalescing and decoupled from filter/sort rebuilds; proactively released retired GPU textures in `Preview`, `IconCache`, and `icon_theme`.

## [0.4.0] - 2026-12-12

### Interface

- **The lists keep their room in a small window or at a large scale.** Each list wants 240 px (after the interface scale); short of it the sidebar folds into the icon strip, then the preview moves under the lists, only for as long as the window is that narrow. Under the lists it never takes more than leaves them their headers and three rows (the saved height stays), and a saved 15/85 split still gives each side its 240 px when both fit. The column headers always match the rows. A narrow list drops whole columns, the type first, then the date, then the size, so the name is never cut to a few letters.
- **The splitter between two panes follows the pointer** whatever sits left of it (sidebar, icon strip or nothing): it measures the panes instead of guessing.
- **It is clear which side F5/F6 copy from.** The other pane keeps its selection, dimmed and without the accent edge; the side headers say "● source" and "F5/F6 target"; the folder's own name always shows in the header, and a two-pane tab is named after both folders, so it no longer changes on Tab.
- **The "already exists" dialog** names its rows "From folder …" and "In folder …", shows times to the second, calls neither file newer when they differ by less than a second, warns when "Replace" would delete a newer file, and says what name "Keep both" gives.
- **The command palette fits a small window**: only its list scrolls, the field and the hints stay.
- **Dimmed text reads on every theme**: five palettes (Slate, Graphite, Paper, Frost, Mint) got a darker or lighter grey, and a test checks it on the background, the panel and the hover colour.
- **Home and other pages of the app have names, not internal addresses**, in the header of a pane, and no "Items: 0" under them.
- **The view size is shown as icon size in px**, apart from the interface scale; Ctrl+0 is "Automatic interface scale" and says the scale it chose.
- **A cancelled operation is not shown as done or failed**: no full bar, "cancelled, nothing changed" or how much was done; errors carry a sign as well as the colour; waiting for a conflict decision and checking the copy of a move are stages of their own.
- **Long names**: the whole name on hover, and the rename dialog shows the whole old name.
- **Filter and search say where they work**: "Filter this folder", "Search in …" for the folder walk, "Search the index" for an index; the status bar shows an active filter, and Esc in the list (with nothing selected) clears it.
- **Permanent delete stands apart** at the end of the context menu with a warning sign; the quick strip reads "Copy", "Rename", "To the bin", each with its full caption on hover. The Recycle Bin keeps its place at the end of the sidebar's tool row.
- **Panel and module sets show what they turn on and hide** before "Apply", and the previous set can be brought back. A set changes only the module switches: the disk view, download messages and other own choices stay.
- **Git** groups the repository's commands under their own caption; **the disk map** shows the share of the hovered or chosen block.
- **Screen readers** get the file rows (name, selection, the cursor row), the conflict dialog's checkbox and the context menu's quick strip. Icon-only buttons stay unnamed for now: the UI kit does not take a name for them yet.

### Fixes

- **Opening a program (or another file) on Windows could crash FolderFox** (0.3.3, 0.3.4): when Windows showed SmartScreen, UAC or a compatibility prompt, its message loop ran on the window's thread while the app was busy. The launch now runs on a thread of its own and the window does not wait for it; a failure is reported when it comes.
- **A move to another drive on Linux now goes in three stages**: `cp -a` copies to a hidden name (the source is not touched, so a cancel or an error only removes that copy), the whole copy is renamed to the target, and only then is the source deleted, and only files that have not changed since before the copy began (same device, inode, change time, size and time; hard links are followed) and whose contents still equal the copy's, read again from both sides and checked once more after the comparison, so a save during a long read or a pause is not lost. This makes a cross-drive move read the data once more, but a file another program wrote or replaced meanwhile, in the source or in the copy, stays, and the operation says how much of the source is left; undo then brings back only what really moved. The whole copy is read through before anything is deleted, so an unreadable folder in it stops the move with the source intact; a cancel or pause stops the deleting at once.
- **A failed undo says where the item is now** and remembers it, so the next undo finds it; redo after that puts it where you had moved it, not in the hidden folder.
- **The name dialog is closed by its own id**: a rename that finishes late no longer closes another dialog on top, such as a conflict question, nor takes its focus; Cancel and Esc forget it at once.
- **Esc in the "file already exists" dialog cancels the operation**, and Enter decides nothing. Before, Esc closed the dialog without an answer: the operation waited forever and no window asked about conflicts any more.
- **The conflict dialog opens at once on a slow share**: sizes and times of both files are read by the operation, not the window.
- **The offline banner of a network folder shows the real number of items** ("20 000 of 50 000"); 0.3.4 showed 0.
- **A network folder is read again every 30 seconds on a beat of its own**, also when watching it failed, and once more when watching works again; changes in the folder no longer put it off.
- **Permanent delete needs a click on its button**: Enter no longer confirms it.
- **Cancel at the last conflict of a cloud copy cancels**, as it does for local files.
- **A rename that finishes after its dialog was closed** no longer closes the next dialog.
- **Pause and cancel work inside one folder of very many files**, while a move to another drive on Linux counts the source, and right before it starts.
- **Undo of "keep both" across drives** brings the item back under its own name.
- **Thumbnails count against the decode memory budget until they are small**, also when decoded from memory.
- **Each window's taskbar button shows only its own operations.**
- A release is published only when the tests passed.

## [0.3.4] - 2026-12-12

- **Permanent delete always asks first**, on Windows too: Shift+Delete there used to delete at once, counting on a question of Windows that never came. The question names the folder and the number of items.
- **A move to another drive on Linux keeps a copy of unknown state under its temporary name** when the source stops answering (a disk pulled out): it used to be given its final name as if it were whole. The error tells where it is.
- **What an operation did before an error can be undone**: a move of several items that fails on the second one keeps the first in the history. A move to another drive is undone by a real move, not by a rename that cannot cross drives.
- **Cancel during the last "file already exists" question cancels**: the operation used to end as done, and so did one cancelled in a dialog of Windows.
- **Errors of a copy say which file and which step**: reading the source, writing the copy, or replacing the target (with "the old file is kept" when that is so), and where a partial copy is left.
- **The "file already exists" dialog compares the two files** (size, time, which is newer), has three actions, "Apply to the other conflicts" and "Cancel the operation".
- **Speed and time left of an operation** count the last seconds of work, not the time in the queue or paused; a skipped file no longer stays in the total of the bar.
- **Rename and new folder or file no longer stop the window** on a slow share or a phone: done in the background, Enter again waits. On Linux spaces at the ends of a name are kept as typed.
- **A folder whose watching failed is watched again** (after a while, or on refresh); a burst of changes no longer piles up in memory; a network folder is also read again every 30 seconds, as shares may not tell of changes.
- **Pause and cancel work while a big tree is counted** and while its folders are made.
- **Two names that show the same** (old encodings on Linux) are separate rows that can be selected on their own.
- **Long names are cut in the middle** ("Trip pl…an.md"), keeping the extension in sight (Settings > General > File list, can be turned off).
- **An empty list says why** — an empty folder, a filter that hides all, only hidden files, no search results — with a button for what to do; an error to open a folder has Retry and Back (can be turned off).
- **An offline snapshot of a big network folder says how much it shows** ("20 000 of 50 000 shown"), or that its completeness is unknown.
- **With two panes the status bar says where F5 copies**; a third press of the same letter still goes through the names on that letter.
- **Thumbnails of big photos no longer take gigabytes at once**: decodes share one memory budget.
- **The taskbar progress on Windows** shows the window's own operations at most four times a second, also when another window is in front.
- Names like "COM¹" and "LPT²", which Windows reserves, are refused.
- Tests run on Linux and Windows for every change in CI.
- **A running operation keeps its height** in the operations list: its name and its numbers are two lines of their own, so the row no longer jumps when the speed or the time left changes.

## [0.3.3] - 2026-12-12

- **Plugins are updated on their own**: each plugin version is a release of its own, so a fix of the Downloader no longer waits for a release of FolderFox. Once a day FolderFox fetches the signed list of plugin versions and installs a new one when the plugin has nothing to do; "Update plugins by themselves" in Settings → Plugins turns it off, "Check for updates" there looks at once. A version with a known hole is withdrawn by the list and does not start. Plugins installed with FolderFox 0.3.2 keep working until they update.

## [0.3.2] - 2026-12-11

- **Downloads are easy to see**: the status bar shows the name, percent and speed of what the Downloader plugin loads, a click opens the list. On Windows the taskbar button shows the progress too.
- **Messages about downloads**: when one starts, ends or fails. While you are in the browser, the system shows the message; a click on it opens the folder. Both can be turned off in Settings.
- **Downloads tab** (Ctrl+J): every download with its progress, parts, speed graph and history. From there: pause, resume, try again, open, show in the folder, download again, count the SHA-256 and compare it with the clipboard. Can be turned off in Settings.
- **Whole accounts**: all photos, or photos and videos, of an account on X (Twitter), Instagram, Bluesky, Reddit, DeviantArt, Flickr and other sites gallery-dl knows. A link to one post is enough. Files that are there already are skipped. X and Instagram need a sign-in: send the page from the browser extension with "Send the cookies of the site too" on.
- **The downloader adapts to the site**: when a site refuses more connections, the download goes on with fewer and the limit is remembered for a day. Near the end, a free connection takes half of the largest rest, so the last part no longer crawls.
- **New link for an old download**: when a link has expired, insert a fresh one and the download goes on from the same place.
- **SHA-256 check**: give the sum together with the link, and the file is compared with it after the download.
- **Videos from m3u8 and mpd playlists** are saved as one video, with a choice of quality.
- **Browser extension**: a list of the videos, sound and files of the page, and a small "Download" button over videos. Both are off until you switch them on in the window of the extension, and ask for access to the sites only then.

## [0.3.1] - 2026-12-11

- **The Downloader plugin works on Windows**: every command ended with "the list is in use by another FolderFox". After the update, press "Update" for the plugin in Settings → Plugins.
- **Updates on slow connections**: the package was given 15 seconds to load and failed on anything slower than about 30 Mbit/s. It now takes as long as it needs, goes on after a break and shows how much is loaded. From 0.1.1 or 0.3.0 on a slow line, install this version by hand once.
- **You see that an update is there**: a button in the status bar restarts FolderFox into the new version. Where it cannot update itself (Program Files, system packages), the button opens the download page.
- **Check for updates** is also in Settings → About.
- A program that stays in the tray looks for updates every day, not only after a start.
- "What's new" opens the list of changes in the language of the program.
- The release no longer has the single `.exe`: without the files next to it documents had no preview. The portable version is the `.zip`.
- **JPEG XL, AVIF and JPEG 2000**: shown in the preview and as thumbnails without extra codecs. Pictures can be saved as AVIF, JPEG XL (lossless; lossy when ffmpeg is there) and lossy WebP. Camera RAW (the picture the camera embedded), SVG, EXR, HDR, DDS and PNM can be converted too.
- **More options for converting pictures**: "Convert to → Advanced…" has format, quality, size, rotation, black and white, the color behind transparent parts, EXIF and the folder for the results. A picture can be saved in its own format, for a smaller copy. Converted photos keep their colors, wide-gamut ones too.
- The outline of the search and filter fields in the title bar is no longer cut off at the corners.
- "Terminal here" and commands in the address bar now work from disk usage, the start page, the trash and inside archives. Before, the terminal did not start there.

## [0.3.0] - 2026-12-11

- **Context menu icons work again**: the cut, copy, paste, rename and delete icons at the top of the menu did nothing when clicked.
- **Folders refresh after copying**: every pane and tab that shows a changed folder is read again when an operation ends, including archives and network folders.
- **Paste into archives**: Ctrl+V adds files to an open zip or tar.
- **Details view on wide windows**: date, type and size stand next to the name instead of at the far edge. Every column, the name included, can be resized; double-click an edge for the normal width, drag a header to reorder. The columns are remembered. The old look: Settings, "Table columns next to the name".
- **Folder sizes in the list**, like those of files. They are counted in the background and remembered, so they are there at once the next time; after that only changed folders are counted again. Can be turned off in Settings.
- **Immich "All photos"**: the whole library, newest first, including photos that are in no album.
- The search and filter fields have a × button; clearing the search returns to the folder.
- Saving a file from another program: the file type is chosen from a list, and the extension in the name follows it.
- The outline on the active sidebar item is gone.
- **Command bar** over the files instead of the folder title: New, cut, copy, paste, rename, share, delete, Sort, View and "…" for the rest. It acts on the active pane.
- **View menu**: table, list, cards, grid and columns, the size, and switches for hidden files, name extensions, folder sizes, the second pane, the preview and the shelf. List and Columns (parent folders side by side) are new. Optionally folders of photos and videos open as a grid.
- **File operations behind a button** next to the address, with the overall progress on it. Finished operations stay in the list until cleared, errors included.
- **The Recycle Bin opens as a folder** in a tab: where each item was and when it was deleted, sorting, search by name, restore, delete for good, empty. Files dropped on it are moved to the bin. On Linux it also shows the trash of other drives.
- **Name extensions can be hidden** everywhere in the list. On Windows, system files such as desktop.ini have their own switch, and folders show their localized names as in Explorer.
- **Ultrawide windows** (21:9 and wider): the preview opens by itself; a second pane can be opened too.
- **Photo timeline**: photos by day in rows that keep their shape, "N years ago" on top, the years along the right edge (drag to jump), the length on videos. Immich photo folders and albums open this way; any folder with photos can, from the View menu, by the date in the photo itself. Ctrl+wheel changes the size.
- **Quick look fits the file**: the window takes the shape of the picture or video without black bars, can be moved, plays videos and music at once, and shows the details behind a button. Icons of programs are no longer huge.
- **"Open with" lists the programs for the file type** with their icons; any other program is one step further.
- **Archives**: new 7z archives with the choice of dictionary size, splitting zip, 7z and rar into parts, a password for 7z. The format follows the typed extension. Creating any archive shows its progress and can be cancelled. Split zip and 7z archives open as folders. A wrong password for a 7z is asked for again instead of showing an error.
- **New disk analyzer** in a tab of its own: a map with folder names or rings, coloured by contents or by age; double-click goes into a folder, back and the address bar work as usual. A filter (`*.mp4|*.mkv >1GB >2y :duplicates`), suggestions of what could go (caches, node_modules, temporary files, big and long untouched files, identical files), several items deleted at once with 10 seconds to undo. The result is kept: the next time it is there at once, and on NTFS only changed folders are read again. A start page with all drives, WSL and virtual machine disks.
- **Glass and metal**: the window can be see-through, with eleven looks from clear glass to brushed aluminium, plus your own tint, opacity, blur and shine. Text stays readable over any desktop. Off by default: Settings → Appearance.
- **Short animations** for menus, tabs, pages and folders, and smooth scrolling with the mouse wheel. They follow the system's "reduce motion" setting and can be turned off.
- **Report a problem**: Settings → About makes a zip with the version, a short log and the settings, without file names, addresses or logins. Nothing is sent by itself.
- **Settings in one file**: export and import under Settings → System & integration. Accounts, servers and passwords are left out; the settings replaced by an import are kept.
- **Portable mode** is a switch: the settings live next to the program.
- The chosen theme and accent now also colour buttons, check boxes and dialogs; the selected button of a group is easy to tell. The two densest list sizes no longer cut the text.
- When a file cannot be deleted or moved on Windows, the message names the programs that use it.
- **Plugins**: programs of their own that add commands, options and downloads to FolderFox. They are installed in Settings → Plugins, with one click or from a file, and started only when used. Only packages signed with the key of FolderFox are installed, also from a file, and the files are compared with the signed package before every start: a replaced program or an added library is not run. Before installing you see what the plugin does.
- **Programs** (Settings → Programs): which optional programs FolderFox found and what they are for. On Windows libmpv, ffmpeg and fzf are downloaded with one click; their versions and checksums are fixed in FolderFox, so a replaced file is refused. On Linux the page gives the command that installs the missing packages.
- The context menu opens at once: the programs for a file type are looked up while the pointer rests on a file (can be turned off).
- **Downloader**, the first plugin: files, videos, sound, pictures and torrents by link, into the open folder or into folders by type. Downloads are in the operations list, can be paused, and go on after a restart. It uses yt-dlp, gallery-dl and aria2 and fetches them when they are needed. An extension for Chrome, Edge and Firefox sends links from the browser.
- **Git window, made anew**: the whole history with a branch graph and a search by message, author, file or contents of a change; changes side by side, with single parts of a file staged on their own; the history of a file and the authors of its lines from the context menu; revert, cherry-pick, a branch or tag from any commit, amending the last one; lists of stashes, tags and worktrees; conflicts resolved in place by taking the current side, the incoming one or both.
- **Private Git repositories**: when Git or SSH needs a login, a token, the passphrase of a key or a yes to a new server, FolderFox asks in a window. The answer goes to Git only and is not saved by FolderFox. Can be turned off in Settings.
- **Untrusted Git repositories**: more settings that can start programs are recognised (merge drivers, credential helpers and others), and Git cannot slip into another repository above the open folder. Such a repository asks once for "Trust this repository".
- **S3 storage** (Amazon, MinIO, Cloudflare R2, Backblaze B2 and others) opens as a folder, like the other clouds.
- **SFTP through other servers**: `ProxyJump` from `~/.ssh/config` works on Windows and Linux, and the hosts of that file are one click away in the account form.
- **Settings in order**: fewer, clearer pages, rare options behind "More", a search over all of them, and links to the settings that belong together. The context menu can be arranged row by row: shown, under "More" or hidden.
- Each of these can be turned off in Settings; the previous title, toolbar and progress row come back.
- **One language everywhere**: errors of archives, clouds, network transfers and the system, names of date groups and tags, the tray menu, the Git buttons and the installer follow the language of the program. Dates and decimal signs do too.
- **Fixed**: the "Save as" window closed when an existing file was double-clicked; pasted screenshots were shifted by three pixels; a paste that failed said nothing; copying a folder with a named pipe hung; links that cannot be copied on Windows are now named; deleting a folder another program was cleaning stopped half-way; on Linux, files with names in old encodings can be opened, copied and deleted; a file restored from the bin of another drive keeps its date.
- Text in SVG files without a font name is shown on Linux.
- Removing a cloud account asks first. If the settings cannot be saved, the settings page says why.
- Updated the libraries that read zip, zstd, XML and JSON and talk FTP and SSH, with the security fixes of their authors.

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

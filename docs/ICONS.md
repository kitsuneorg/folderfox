# Icons & Icon Packs

FolderFox resolves file and folder icons through `src/icon_theme.rs`,
`src/icon_fd.rs`, and `src/icons.rs`. The `icon_pack` field in `general.json`
selects the source; Settings writes it for you.

## Config paths

Where `<config>` is the FolderFox config directory:

| Platform | Default `<config>` |
| --- | --- |
| Linux | `$XDG_CONFIG_HOME/FolderFox` (usually `~/.config/FolderFox`) |
| Windows | `%APPDATA%\FolderFox` |

Portable mode wins over the default: if `portable`, `portable.txt`, or
`general.json` sits next to the executable, `<config>` is `<exe dir>/config`;
if a `folderfox-config` directory sits next to it, that directory is used.
`FOLDERFOX_CONFIG_DIR` overrides all of the above.

## Resolution modes

`icon_theme::parse_setting` maps the stored `icon_pack` string to one mode:

| Value | Mode | Behaviour |
| --- | --- | --- |
| `""` (default) | platform default | Linux: current freedesktop theme (`system`). Windows: built-in. |
| `"builtin"` | built-in | Built-in vector icons (Lucide via `gpui-kit`) for UI chrome and as the fallback when no bitmap icon exists. On Windows, file and folder icons come from the Windows shell (`SHGetFileInfoW`) until/unless a built-in vector fallback is drawn. On Linux, nothing native is loaded, so the built-in vectors are what you see. |
| `"system"` | freedesktop | Linux: the desktop's current freedesktop icon theme. |
| `"theme:<id>"` | freedesktop | Linux: the installed freedesktop theme whose directory is `<id>`. |
| anything else | folder pack | A FolderFox folder pack named `<value>` under `<config>/themes/<value>/icons/`. |

Settings offers `System theme` and installed freedesktop themes on Linux only;
`Built-in` and folder packs are offered on both platforms.

Resolution order in `IconCache::get_sized`:

1. If a freedesktop mode is active, try the Linux freedesktop loader.
2. If a folder pack is the active mode, look up the pack icon for folders and
   file extensions (loaded off the UI thread).
3. Fall back to the platform source (Windows shell icons) or built-in vector
   icons (`IconName::Folder`, `IconName::File`, …).

## Linux freedesktop themes

Search roots (`icon_fd::icon_roots`), in priority order:

1. `$XDG_DATA_HOME/icons` (default `~/.local/share/icons`)
2. `~/.icons`
3. `<dir>/icons` for each colon-separated directory in `$XDG_DATA_DIRS`
   (default `/usr/local/share:/usr/share`)

Loose pixmap fallbacks are also searched: `<data dir>/pixmaps` from
`$XDG_DATA_DIRS` and `/usr/share/pixmaps`.

What the loader reads:

- `<root>/<id>/index.theme`: `[Icon Theme]` (`Name`, `Hidden`, `Inherits`,
  `Directories`, `ScaledDirectories`) and one section per directory
  (`Size`, `Scale`, `Type=Fixed|Scalable|Threshold`, `MinSize`, `MaxSize`,
  `Threshold`). The `Inherits` chain is followed depth-first (max 32 entries,
  duplicates ignored) and always ends with `hicolor`.
- Directory selection matches the requested pixel size and scale
  (`dir_distance`), preferring a scalable directory and then `.svg` over
  `.png`. Only `.svg` and `.png` icon files are recognised.
- File MIME types come from shared-mime-info `mime/globs2` and
  `mime/generic-icons` (plus FolderFox's own `apps::ext_mime` fallback). Icon
  names are tried in order: `<media>-<subtype>` (e.g. `application-pdf`), the
  MIME generic icon, `<media>-x-generic`, `unknown`, `text-x-generic`.
- Folder icon names: the special-folder name first, then `folder`. Special
  names come from `~/.config/user-dirs.dirs` (`XDG_*_DIR`), home
  (`user-home`), `~/.local/share/Trash` (`user-trash`), and `/`
  (`drive-harddisk`). XDG mappings: Desktop → `user-desktop`, Downloads →
  `folder-download`, Documents → `folder-documents`, Music → `folder-music`,
  Pictures → `folder-pictures`, Videos → `folder-videos`, Templates →
  `folder-templates`, Public → `folder-publicshare`. Missing XDG entries fall
  back to the standard `~/Desktop`, `~/Downloads`, etc. paths.
- The current desktop theme is detected from KDE `kdeglobals` (`[Icons]
  Theme`), GTK 3 `settings.ini` (`gtk-icon-theme-name`), or
  `gsettings get org.gnome.desktop.interface icon-theme`; if none is found,
  `hicolor` is used.
- SVG icons are parsed and rasterised in-process by `resvg` through
  `viewers::svg::parse` with external `image` hrefs disabled. PNGs are resized
  and centred to the requested square size, with premultiplied BGRA output.
  Icons are rendered at 2× the logical size for sharp scaled displays.

To add your own freedesktop theme, create
`~/.local/share/icons/<id>/index.theme` and icon directories, then press
`Rescan` in Settings.

## FolderFox folder packs (cross-platform)

A folder pack is a directory containing an `icons/` subdirectory:

| Platform | Pack path |
| --- | --- |
| Linux | `~/.config/FolderFox/themes/<pack>/icons/` |
| Windows | `%APPDATA%\FolderFox\themes\<pack>\icons\` |

(Replace the config root if portable mode or `FOLDERFOX_CONFIG_DIR` is used.)

```text
~/.config/FolderFox/themes/my-pack/
└── icons/
    ├── folder.svg      # default folder icon
    ├── file.svg        # generic file fallback
    ├── pdf.svg         # per-extension icons (lowercase extension)
    ├── rs.svg
    └── zip.png         # .png, .ico, .webp are also accepted
```

Naming and lookup rules:

- Folders: `folder.<ext>`.
- Files: `<lowercase extension>.<ext>`, then `file.<ext>` as fallback. For
  example `pdf.svg` for `.pdf`, and `file.svg` for anything without its own
  icon. The extension is lowercased before lookup; icons are looked up by
  exact lowercase filename, so name files `pdf.svg`, not `PDF.svg`.
- Within one stem, formats are tried in this fixed order: `.svg`, `.png`,
  `.ico`, `.webp`. Only `.svg` is preferred per stem; the first existing
  readable file wins.
- Every icon is rasterised to **32×32** pixels. SVG is parsed by `resvg` with
  external `image` hrefs disabled and scaled to fit; raster images are resized
  with `resize_exact(32, 32)`. Icons are decoded off the UI thread and cached
  per `(is_dir, lowercase extension)`, with the `file` fallback cached separately.

### The 11-sample preview

The Settings preview and `icon_theme::preview_images` use
`icon_theme::SAMPLES` (11 logical 32 px slots):

1. Folder
2. Home (`user-home`)
3. Downloads (`folder-download`)
4. PNG image (`png`)
5. Video (`mp4`)
6. Audio (`mp3`)
7. Archive (`zip`)
8. PDF (`pdf`)
9. Text (`txt`)
10. Rust source (`rs`)
11. Shell script (`sh`)

For a folder pack, each sample looks up its own stem (`folder`, `png`, `pdf`,
…) and falls back to `file`. Missing samples are shown as dimmed built-in
placeholders; the built-in pack shows the two built-in Folder/File icons
instead of a strip.

### Testing a pack locally

1. Create `<config>/themes/<pack>/icons/` (Linux:
   `~/.config/FolderFox/themes/<pack>/icons/`; Windows:
   `%APPDATA%\FolderFox\themes\<pack>\icons\`) and add your icons.
2. Open **Settings → Appearance → Scale & icon pack** (`Масштаб и набор
   иконок`).
3. Press **Rescan** (`Обновить список`) if the pack is not listed yet. The
   pack appears as a button named after its folder; hover or select it to
   view the 11-sample strip. **Open packs folder** opens the Linux freedesktop
   user icons folder on Linux, and `<config>/themes` on Windows.
4. Select the pack; FolderFox stores its name in `general.json` under
   `icon_pack` and refreshes the icon cache immediately.

## Community icon catalog

FolderFox includes a built-in online icon catalog client in `src/icon_store.rs`
for `kitsuneorg/folderfox-community` (`icons/`), mirroring the `theme_store` trust model:
user-initiated downloads only, HTTPS, size limits, SHA-256 verification before
opening an archive, and bounded safe extraction.

### Repository layout

```text
kitsuneorg/folderfox-community/
└── icons/
    ├── index.json
    └── packs/
        ├── my-pack.zip
        └── another-pack.zip
```

`index.json`:

```json
{
  "version": 1,
  "packs": [
    {
      "id": "my-pack",
      "name": "My Pack",
      "author": "alice",
      "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/my-pack.zip",
      "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      "count": 42,
      "preview": "https://example.com/preview.png"
    }
  ]
}
```

- `id`: 1–48 ASCII letters, digits, `-` or `_`; must be unique. Entries with
  malformed or duplicate IDs are skipped.
- `name`: 1–40 characters. Optional `author` defaults to `community` and is
  capped at 48 characters. Unknown fields are ignored.
- `sha256`: 64 hex characters, normalized to lowercase.
- `url`: must pass the official `https://` prefix/allowlist below, or the
  same origin as a loopback `FOLDERFOX_ICON_CATALOG_URL` override.
- Optional `count` (icon count shown in Settings) and `preview` are preserved
  when valid.

### Limits and URL allowlist

- Index download: at most **1 MiB** (`MAX_INDEX_BYTES`).
- Pack download: at most **16 MiB** (`MAX_PACK_BYTES`).
- Archive entries: at most **2048**; extracted payload: at most **32 MiB**
  (`MAX_EXTRACTED_BYTES`).
- Timeout: 15 seconds; redirects are disabled (`max_redirects(0)`).
- Default URLs:
  - Index: `https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/index.json`
  - Packs prefix: `https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/icons/packs/`
- Unless overridden, installs require the exact pack URL prefix above and a
  basename ending in `.zip` with no `/`, `\`, `..`, `?`, `#` or control
  characters.
- `FOLDERFOX_ICON_CATALOG_URL` overrides the index URL for local testing. It
  must pass structural origin parsing: `https://` with a valid hostname, or
  `http://` with the exact loopback host `127.0.0.1` or `[::1]` and a valid
  port (`1..=65535`), with no userinfo (`@`) or whitespace. When set, pack
  URLs must have the exact same scheme, host and port as that catalog URL,
  with a path ending in `.zip` and containing no `..`, `\`, `?` or `#`.
- The last successfully fetched catalog is cached at
  `<config>/icon-catalog-cache.json`.

### Safe archive extraction and install path

1. Download the `.zip` (bounded by 16 MiB), then verify the SHA-256 of the
   exact downloaded bytes **before** opening it as a ZIP archive.
2. Extract **only** flat icon files with `.svg`, `.png`, `.ico` or `.webp`
   extensions, named `<stem>.<ext>` or `icons/<stem>.<ext>`. File names are
   normalized to lowercase so lookup works on case-sensitive Linux filesystems.
3. Directory entries and macOS `__MACOSX/` entries are ignored. Symbolic links,
   absolute paths, `..`, backslashes, drive-like `:`, nested subdirectories,
   unrecognized extensions, duplicate normalized names, duplicate raw ZIP
   central-directory names (checked with `ZipArchive::has_duplicate_names`),
   too many entries and over-budget payloads are rejected. At least one valid
   icon file is required.
4. Files are written into a temporary directory
   `<config>/themes/.tmp-catalog-<id>-<pid>` together with an ownership marker
   `.folderfox-catalog.json` (`{"id": "<id>", "sha256": "<sha256>"}`), then
   swapped into `<config>/themes/catalog-<id>/icons/`. A previous
   catalog-owned install of the same ID (recognized by the marker) is replaced;
   if `<config>/themes/catalog-<id>/` already exists without the marker (for
   example a user-created pack), installation is refused and its contents are
   untouched. After an interrupted swap that left `catalog-<id>` missing and an
   `.old-catalog-<id>-*` backup behind, the backup is recovered first and
   stale backups are removed only once the new target is in place. On failure
   the temporary directory is removed.
5. `icon_theme::rescan()` refreshes the installed pack list and resets the
   active folder-pack icon cache so reinstalling the currently active
   `catalog-<id>` pack loads the fresh icons from disk. Settings refreshes
   `icon_packs`, stores `catalog-<id>` in `icon_pack`, clears the icon cache and
   redraws windows.

### Settings UI

In **Settings → Appearance → Scale & icon pack** (`Масштаб и набор иконок`),
press **Icon catalog** (`Каталог иконок`) to expand the collapsible catalog
panel. Opening it or pressing **Refresh** (`Обновить`) loads the disk cache
and fetches `index.json` on a background thread. The panel lists each pack's
name, author and optional icon count, with an **Install** / **Reinstall**
(`Установить` / `Переустановить`) button; download, SHA-256 verification,
extraction and disk writes all run off the UI thread. The catalog is never
fetched automatically at startup or when Settings opens.

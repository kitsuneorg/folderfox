# Color Themes & Theme Catalog

FolderFox builds its palette from six base colors plus an accent, on top of
`gpui-kit`'s light/dark themes. Built-in presets, user theme files, and the
opt-in online catalog all use the same roles.

## Config paths

| Platform | Default `<config>` |
| --- | --- |
| Linux | `$XDG_CONFIG_HOME/FolderFox` (usually `~/.config/FolderFox`) |
| Windows | `%APPDATA%\FolderFox` |

Portable mode and `FOLDERFOX_CONFIG_DIR` replace the config root; see
[ICONS.md](ICONS.md#config-paths).

- User themes: `<config>/themes/*.json` (also `.tdesktop-theme`,
  `.tdesktop-palette`, `.attheme`)
- Theme selection and accent: `<config>/appearance.json`
- Catalog cache: `<config>/theme-catalog-cache.json`
- Icon packs live in the same `themes/` folder as
  `themes/<pack>/icons/` (see [ICONS.md](ICONS.md)).

## Built-in themes and appearance

`src/themes.rs` defines the six base roles in order:

| Role | Meaning |
| --- | --- |
| `bg` | Main background |
| `panel` | Sidebar, title/status bars, menus, tables |
| `fg` | Primary text |
| `muted` | Dimmed/secondary text |
| `border` | Borders and dividers |
| `hover` | Hover/selection surfaces |

`accent` is an additional color used for primary actions, active pane, focus,
and selection accents. The rest of the `gpui-kit` theme is derived from these
seven values (`themes::apply`, `mark_chosen`).

`PRESETS` contains original built-in presets (`carbon`, `slate`, `graphite`,
`midnight`, `oled`, `forest`, `coffee`, `plum` for dark; `carbon-light`,
`paper`, `frost`, `mint`, `contrast` for light) and community presets
(Catppuccin, Tokyo Night, Dracula, Nord, Gruvbox, One Dark, Rosé Pine,
Kanagawa, Everforest, Solarized, Monokai Pro, Ayu, GitHub, Flexoki, Vesper,
…). Built-in tests enforce WCAG contrast for text and accents (the `contrast`
preset targets AAA 7:1 for accents).

Select a theme in **Settings → Appearance → Theme and palette** (`Тема и
палитра`). User themes are shown under "User" (`Пользовательские`) with the
key `user:<name>`. `appearance.json` stores `dark_preset` and `light_preset`
as a preset key or `user:<name>`; `accent` may also be a hex color or
`"system"`. Custom per-mode colors, radius, glass/motion settings live in the
same file.

## User theme files

Put theme files directly in `<config>/themes/`:

- Linux: `~/.config/FolderFox/themes/`
- Windows: `%APPDATA%\FolderFox\themes\`

The folder is scanned when Settings opens (up to 200 entries). Recognized
extensions are `.json`, `.tdesktop-theme`, `.tdesktop-palette`, `.attheme`.
Two files with the same `name` and same mode are reported as duplicates and
the later one is skipped. Invalid files produce short error lines in Settings.

### Native JSON theme (v0, six roles)

```json
{
  "name": "Nord",
  "mode": "dark",
  "colors": {
    "bg": "#2e3440",
    "panel": "#292e39",
    "fg": "#eceff4",
    "muted": "#b8c0cc",
    "border": "#434c5e",
    "hover": "#3b4252",
    "accent": "#88c0d0"
  }
}
```

- `name`: required, trimmed, max 40 characters.
- `mode`: required, `"dark"` or `"light"`.
- `colors`: optional object. Each color is a hex string with optional `#`
  and exactly 6 hex digits. Omitted roles (`bg`, `panel`, `fg`, `muted`,
  `border`, `hover`) come from the first built-in preset of that mode
  (`carbon` for dark, `carbon-light` for light). `accent` is optional.

### Theme Schema v2 (FolderFox 0.9.0)

Add `"design_version": 2` to a palette with `name`, `mode`, `colors` and optional `author`. Omit `schema_version`, which selects the separate v1 parser. Older clients can still use the palette. Names are limited to 40 characters. The following optional objects control the design.

- `surface` accepts a mode of `solid`, `blur`, `mica` or `wallpaper`, opacity and rim from 0 to 1, hex colors for `tint_top` and `tint_bottom`, a boolean `solid_files`, and a `contrast_policy` of `warn`, `protect` or `high_contrast`.
- `layout` accepts a radius from 0 to 14, `islands_gap` from 0 to 12, density (`compact`, `normal`, `cozy`), `border_style` (`none`, `hairline`, `crisp`), `selection_style` (`fill`, `outline`, `left_bar`, `pill`) and `tab_style` (`attached`, `underline`, `pill`).
- `states` requires all three colors `raised`, `selection` and `danger`.

See the [Dense Pro theme](https://github.com/kitsuneorg/folderfox-community/blob/main/themes/dense-pro.json) for a complete example. Unknown v2 fields are rejected.

### Versioned JSON theme (v1, `schema_version`)

If the top-level object contains `schema_version`, it is parsed as a v1
theme instead of the v0 format:

```json
{
  "schema_version": 1,
  "name": "Carbon Custom",
  "dark": true,
  "canvas": "#111111",
  "surface": "#1c1c1c",
  "raised": "#252525",
  "border": "#333333",
  "text": "#eeeeee",
  "muted": "#aaaaaa",
  "accent": "#e5714a",
  "selection": "#38251e",
  "danger": "#f08b8b",
  "hover": "#23201e"
}
```

- `schema_version` must be `1`; `name` is 1–64 characters; `dark` is a
  boolean.
- Required colors: `canvas`, `surface`, `raised`, `border`, `text`, `muted`,
  `accent`, `selection`, `danger`. `hover` is optional; when missing it is
  derived from `canvas` and `text` (6.5% mix). Hex values are 6 hex digits,
  `#` optional.
- v1 JSON files are capped at 64 KiB (`MAX_THEME_FILE_BYTES`); a `.json`
  theme over 64 KiB is rejected.

### Import formats

**Import…** in Settings copies a file into `<config>/themes/` and
rescans. **Export theme…** writes the current theme as
`<config>/themes/<name>.json` (filename-safe name: letters, digits,
`-`, `_`, spaces kept, others replaced with `_`; exported v1 themes preserve
`states`/`hover`). Import supports:

- FolderFox native JSON (v0 or v1).
- Zed JSON theme files: `{"themes":[{"name":"…","appearance":"dark"|"light",
  "style":{...}}]}`. Reads `background`, `surface.background` /
  `panel.background` / `elevated_surface.background`, `text`, `text.muted`,
  `border`, `element.hover`, `text.accent` / `element.selected`; derives
  missing roles.
- Telegram Desktop `.tdesktop-palette` (text `key: value;` palette with hex,
  `#RRGGBBAA` colors and variable references; max 256 KiB), `.tdesktop-theme`
  (ZIP up to 32 MiB; reads `colors.tdesktop-theme` or a `.tdesktop-palette`
  entry, max 2 MiB), and Android `.attheme` (signed ARGB `key=value` lines;
  max 256 KiB).

## Online community catalog (implemented)

The opt-in catalog lives in `kitsuneorg/folderfox-community` and is driven by
`src/theme_store.rs`. Network requests are user-initiated only (opening the
catalog or refreshing it), never at startup.

- Catalog index: `https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/index.json`
- Default submit endpoint:
  `https://folderfox-theme-submit.kitsuneorg.workers.dev/submit`
- Environment overrides (must be `https://` with a valid host, or plain `http://` only on exact loopback `127.0.0.1` / `[::1]`; custom catalog theme files must share the catalog origin):
  - `FOLDERFOX_THEME_CATALOG_URL` — index URL (also used for local testing)
  - `FOLDERFOX_THEME_SUBMIT_URL` — submit endpoint (an invalid non-empty value fails closed rather than falling back to the public endpoint)
- Requests use `User-Agent: FolderFox/<version>`, a 15 s timeout, no redirects
  (`max_redirects = 0`), and bounded reads: 1 MiB for `index.json`, 16 KiB
  for a theme file. The last successfully parsed index is cached at
  `<config>/theme-catalog-cache.json`.

### `index.json`

```json
{
  "version": 1,
  "themes": [
    {
      "id": "midnight-fox",
      "name": "Midnight Fox",
      "author": "kitsuneorg",
      "dark": true,
      "colors": ["#10141c", "#171d28", "#e6ebf5", "#94a0b8", "#273145", "#1f2838"],
      "accent": "#e5714a",
      "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/midnight-fox.json",
      "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
    }
  ]
}
```

Parser rules (`parse_catalog`):

- `version` is conventional (`1`); top-level and entry parsers ignore unknown
  fields. Malformed entries are skipped rather than failing the whole catalog.
- `id`: non-empty, unique (first entry wins); `name`: non-empty, max 40
  characters; `author`: optional, trimmed, max 48 characters, defaults to
  `community`.
- `dark`: boolean. `colors`: exactly 6 hex strings (each 6 hex digits, `#`
  optional) in the role order `bg, panel, fg, muted, border, hover`.
- `accent`: hex string; `sha256`: 64 hex characters (validated, normalized to
  lowercase); `url`: must start with `https://`.
- Install-time URL allowlist: the URL must start with the exact prefix
  `https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/themes/`,
  with a non-empty remainder ending in `.json` and containing no `/`, `\`,
  `..`, `?`, or `#`. This allowlist is skipped only when
  `FOLDERFOX_THEME_CATALOG_URL` is set for local testing.
- 1-click install (`install_theme`) downloads the theme file, verifies the
  SHA-256 of the exact bytes, verifies that the parsed theme's `dark` and
  six `colors` match the index card, then saves it as
  `<config>/themes/catalog-<id>.json` without overwriting an
  unrelated local theme. If a local theme already has the same `(name, dark)`,
  the catalog copy is renamed `<name> (catalog)`. The user themes scan is
  refreshed afterwards.
- In Settings → Appearance → Theme and palette, **Theme catalog** loads the
  cached index first and then fetches the latest from the network; **Refresh**
  re-fetches. Cards show a 5-stripe preview (`bg`, `panel`, `fg`, `hover`,
  `accent`), name, dark/light badge, author, and **Install** /
  **Reinstall**. The catalog can be filtered by name or author.

### Publishing from the app (1-click PR)

**Publish…** opens an author field. Submitting sends the current palette (the
app's current dark/light theme and accent) to the submit URL as JSON:

```json
{
  "name": "My Fox",
  "author": "alice",
  "mode": "dark",
  "colors": {
    "bg": "#10141c",
    "panel": "#171d28",
    "fg": "#e6ebf5",
    "muted": "#94a0b8",
    "border": "#273145",
    "hover": "#1f2838",
    "accent": "#e5714a"
  }
}
```

- `name` is 1–40 characters with no control characters; `author` is trimmed,
  control characters stripped, truncated to 48 characters, and defaults to
  `anonymous` when empty. An empty UI name uses the generated "My theme N"
  name.
- The Cloudflare Worker opens a pull request against
  `kitsuneorg/folderfox-community` for maintainer review. Expected response:
  `{"ok": true, "pr_url": "...", "pr_number": 42}`; on failure
  `{"ok": false, "error": "..."}`.
- `pr_url` is shown only if it matches
  `https://github.com/kitsuneorg/folderfox-community/pull/<digits>` (digits only,
  no query/fragment).

### Manual PR / local testing

To add a theme by hand, put the theme JSON at
`themes/<id>.json` in `kitsuneorg/folderfox-community`. Run `node scripts/build-index.mjs --check`. CI builds the index with SHA-256, publication date and design version after merge.
Test locally by running a local HTTP server on `127.0.0.1` and pointing
`FOLDERFOX_THEME_CATALOG_URL` (and optionally
`FOLDERFOX_THEME_SUBMIT_URL`) at it; the custom catalog URL also bypasses the
URL prefix allowlist for theme downloads.

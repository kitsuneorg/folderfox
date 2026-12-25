# Languages & Translations

FolderFox has two translation layers: compiled-in languages in `i18n/*.tsv`
and user language packs in `<config>/FolderFox/i18n/<code>.json`. All UI
strings are keyed by their Russian source text.

## Config paths

| Platform | Default `<config>` | Language packs |
| --- | --- | --- |
| Linux | `$XDG_CONFIG_HOME/FolderFox` (usually `~/.config/FolderFox`) | `~/.config/FolderFox/i18n/` |
| Windows | `%APPDATA%\FolderFox` | `%APPDATA%\FolderFox\i18n\` |

Portable mode and `FOLDERFOX_CONFIG_DIR` replace the config root as described
in [ICONS.md](ICONS.md#config-paths).

## Layer 1: built-in languages

`src/i18n.rs` compiles four tables from `i18n/`:

| Code | Language | File |
| --- | --- | --- |
| `ru` | Русский | Russian source strings in code (no `.tsv`) |
| `en` | English | `i18n/en.tsv` |
| `de` | Deutsch | `i18n/de.tsv` |
| `zh` | 中文 (简体) | `i18n/zh.tsv` |

TSV format:

```text
# Russian<TAB>English. Lines starting with # are comments.
Открыть	Open
Файлов: {}	Files: {}
```

- Each line is `russian<TAB>translation`; blank keys, blank translations,
  and lines without a tab are ignored.
- `#` comments are allowed at the start of a line (leading whitespace is
  ignored).
- `de.tsv` and `zh.tsv` may omit keys: any missing key falls back to English,
  then to the Russian source. `en.tsv` is the English table and must cover
  every `tr(...)` / `trf(...)` literal in `src/` and the checkable static
  tables.
- On first start, the language is picked from the OS locale: `ru` → Russian,
  `de` → German, `zh` → Chinese, everything else → English (`ru`/`de`/`zh`
  are detected from `LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, `LANG` on Linux and
  `GetUserDefaultUILanguage` on Windows).

## Layer 2: user language packs

User packs live in `<config>/FolderFox/i18n/<code>.json`:

```json
{
  "name": "Deutsch (eigene)",
  "strings": {
    "Открыть": "Öffnen",
    "Файлов: {}": "Dateien: {}"
  }
}
```

Rules enforced by `i18n.rs` when scanning/loading:

- Filename code = file stem: 1–32 characters, ASCII letters, digits, `-`, or
  `_`. `template.json` is ignored as a language and reserved for the export
  template.
- The file must be a regular UTF-8 file no larger than **4 MiB**
  (`MAX_FILE = 4 << 20`).
- `name` must be a non-empty string; it is trimmed and truncated to 40
  characters. `strings` must be a JSON object. Entries with non-string keys or
  values, empty keys, empty values, or values longer than **8192 bytes**
  (`MAX_STRING_LEN`) are silently dropped; at most **50,000** entries are kept
  (`MAX_STRINGS`).
- At most 200 directory entries are examined (`user_languages`); sorting and
  display use `(code, name)`. Invalid files are skipped and listed as short
  errors in Settings.
- Valid user languages appear in **Settings → General → Язык / Language**
  after the four built-ins, sorted by code.

### Precedence and edge cases

- Lookup for a string is: active user table (if a user language is active) →
  English table → Russian source. For built-in German/Chinese the lookup is:
  built-in table → English → Russian.
- User files take precedence over the compiled-in `de` and `zh` tables: when
  the active language is `de` or `zh`, `set_language` tries to load
  `<code>.json` first and uses it instead of the built-in table. Because
  built-in codes are filtered out of the user language list, such an override
  is not shown as a separate entry; it silently replaces that built-in
  language.
- `ru` and `en` always use their compiled-in sources; `ru.json` / `en.json`
  are ignored as user languages.
- If a user code is unknown or the user JSON is broken, `set_language` falls
  back to Russian.

## Translator workflow

### 1. Export the template

Open **Settings → General → Язык / Language** and press **Export translation
template** (`Экспорт шаблона перевода`). This writes
`<config>/FolderFox/i18n/template.json` containing every key from `en.tsv`
with English pre-filled:

```json
{
  "name": "My language",
  "strings": {
    "Открыть": "Open",
    "Файлов: {}": "Files: {}"
  }
}
```

`template.json` itself is skipped by the language scanner, so copy it first.
For example, copy it to `fr.json`, set `"name": "Français"`, and translate the
values. The template export overwrites an existing `template.json`.

### 2. Follow placeholder rules

- `{}` consumes the next positional value. Use exactly as many as the
  Russian source has.
- `{0}`, `{1}`, … address a specific argument by zero-based index and may be
  reordered by the translation. Example: a `trf` call passes
  `&["3", "5"]`; translation `"{1} из {0}"` renders `5 из 3`.
- `{{` and `}}` are literal braces in the output; do not use them as
  placeholders.
- Placeholder count and ordering matter: a missing `{}` drops a value, and an
  out-of-range `{N}` is rendered literally as `{N}` instead of being filled.
- Built-in `.tsv` entries are test-checked: the translation must have the
  same number of `{}` occurrences and the same total `{` count as the
  Russian key (and no tabs or newlines). User JSON packs are not rejected for
  placeholder mismatches at load time, so verify your translations manually.

### 3. Test locally

1. Save the file as `<config>/FolderFox/i18n/<code>.json` (use a new stock
   code like `fr` or a two-letter code of your choice; avoid `template`).
2. Open **Settings → General → Язык / Language**. Language files are re-read
   whenever Settings opens; the new language appears at the bottom of the
   list. Errors from malformed files are shown in the Settings error lines.
3. Select the language; you can also set `"language"` to the code in
   `general.json` and restart. Check long strings, dialogs, errors, and
   placeholder-heavy messages in the UI.

### 4. Submit a built-in translation

Built-in languages are maintained in this repository:

1. Add or edit `i18n/en.tsv` first. Every new Russian string in
   `tr(...)` / `trf(...)` needs an English line with matching placeholders.
2. Optionally add German/Chinese lines to `i18n/de.tsv` / `i18n/zh.tsv`.
   Missing entries fall back to English at runtime, but present entries must
   keep the same placeholder counts.
3. Run the i18n checks before opening a PR to `kitsuneorg/folderfox`:

   ```bash
   cargo test --bin folderfox i18n
   cargo test --workspace
   ```

   Key checks include `english_covers_the_sources`,
   `builtin_languages_entries_are_valid_and_keep_placeholders`,
   `english_covers_the_settings_pages`, `english_covers_static_tables`,
   `no_russian_without_english`, and `no_english_error_without_russian`.
4. Keep one logical change per PR and describe the language/strings updated.

## Community language catalog

FolderFox includes a built-in online language catalog client in
`src/lang_store.rs` for `kitsuneorg/folderfox-community` (`languages/`), mirroring the
`theme_store`/`icon_store` trust model: user-initiated downloads only, HTTPS,
size limits, SHA-256 verification before parsing, and atomic install into the
local language folder.

### Repository layout

```text
kitsuneorg/folderfox-community/
└── languages/
    ├── index.json
    └── files/
        ├── fr.json
        └── de.json
```

`index.json`:

```json
{
  "version": 1,
  "languages": [
    {
      "code": "fr",
      "name": "Français",
      "author": "alice",
      "url": "https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/fr.json",
      "sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
      "coverage": 87
    }
  ]
}
```

- `code`: 1–32 ASCII letters, digits, `-` or `_`; unique (deduplicated
  case-insensitively). Reserved codes `ru`, `en` and `template` are rejected
  case-insensitively (built-in `ru`/`en` cannot be installed and `template` is
  reserved). Existing codes such as `de` or `zh` may be listed as
  community-maintained overrides; new codes such as `fr`, `es`, `ja`, `uk` or
  `pl` are allowed. Malformed or duplicate entries are skipped.
- `name`: 1–40 characters. Optional `author` defaults to `community` and is
  capped at 48 characters. Unknown fields are ignored.
- `sha256`: 64 hex characters, normalized to lowercase.
- `url`: must pass the official `https://` prefix/allowlist below, or the
  same origin as a loopback `FOLDERFOX_LANGUAGE_CATALOG_URL` override.
- Optional `coverage` is an integer percentage `0..=100`; entries outside that
  range are skipped.

### Limits and URL allowlist

- Index download: at most **1 MiB** (`MAX_INDEX_BYTES`).
- Language file download: at most **4 MiB** (`MAX_LANG_BYTES`, matching
  `i18n::MAX_FILE`).
- Timeout: 15 seconds; redirects are disabled (`max_redirects(0)`).
- Default URLs:
  - Index: `https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/index.json`
  - Language files prefix: `https://raw.githubusercontent.com/kitsuneorg/folderfox-community/main/languages/files/`
- Unless overridden, installs require the exact language URL prefix above and
  a basename ending in `.json` with no `/`, `\`, `..`, `?`, `#` or control
  characters.
- `FOLDERFOX_LANGUAGE_CATALOG_URL` overrides the index URL for local testing.
  It must pass structural origin parsing: `https://` with a valid hostname, or
  `http://` with the exact loopback host `127.0.0.1` or `[::1]` and a valid
  port (`1..=65535`), with no userinfo (`@`) or whitespace. When set, language
  URLs must have the exact same scheme, host and port as that catalog URL,
  with a path ending in `.json` and containing no `..`, `\`, `?` or `#`.
- The last successfully fetched catalog is cached at
  `<config>/lang-catalog-cache.json`.

### Install model

1. Download the JSON file (bounded by 4 MiB), then verify the SHA-256 of the
   downloaded bytes **before** parsing.
2. Parse with the same rules as `i18n::parse_lang` (`name`, `strings`, at most
   50,000 entries, values at most 8192 bytes); an empty `strings` object is
   rejected.
3. Write the verified bytes atomically via `util::write_bytes_atomic` to
   `<config>/i18n/<code>.json` (creating `<config>/i18n/` if needed). Catalog
   installs are tracked in `<config>/i18n/.catalog-manifest.json`, mapping each
   lowercase code to the installed file's SHA-256. If `<code>.json` already
   exists, it is overwritten only when the manifest records that exact current
   SHA-256 (an unmodified catalog file); a user-created file or a locally
   edited catalog file is left untouched and the install fails with a clear
   error. After a successful write the manifest is updated atomically too. All
   downloads are user-initiated, bounded by timeout and size, and only
   declarative JSON strings are accepted; no code is executed.
4. Return `(code, parsed.name)` and refresh the user language list in Settings.
   The verified table is preloaded off the UI thread so selecting the installed
   language calls `i18n::set_language` without synchronous disk I/O on the UI
   thread and stores the code in `general.json` under `language`. Because
   runtime lookup prefers a user file for `de`/`zh`, installing a catalog
   `de.json` or `zh.json` replaces the compiled-in table while that built-in
   language is active; new codes appear as additional choices after the
   built-ins.

### Settings UI

In **Settings → General → Language** (`Язык / Language`), press **Language
catalog** (`Каталог языков`) to expand the collapsible catalog panel. Opening
it or pressing **Refresh** (`Обновить`) loads the disk cache and fetches
`index.json` on a background thread. Each row shows the language name and code,
author and optional coverage percentage, with an **Install** / **Update**
(`Установить` / `Обновить`) button. Downloading, SHA-256 verification, parsing
and writing all run off the UI thread; after a successful install the user
language list is reloaded, the language is activated and the catalog is
refreshed. The catalog is never fetched automatically at startup or when
Settings opens.

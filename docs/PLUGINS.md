# Plugins & Developer Mode

FolderFox plugins are separate programs that extend the file manager without
linking into its process. They speak a small JSON-lines protocol over standard
input/output and can contribute context-menu actions, semantic search, previews,
extra file-list columns, virtual file systems, and explicit host actions.

Plugins shipped by KitsuneOrg are signed and verified before every launch.
Unsigned local plugins are supported through the opt-in **Developer Mode**
for development and private use.

## 1. Architecture & Security Model

- **Process isolation (not an OS sandbox).** FolderFox starts a plugin as a
  separate child process on demand and talks to it over `stdin`/`stdout` one
  JSON object per line. Process separation keeps plugin crashes and FolderFox's
  in-memory state/protocol isolated — FolderFox never passes its cloud
  credentials or session secrets over the plugin protocol — **but the child
  process still runs under your OS user account**, so the OS does not prevent
  it from reading files or secrets accessible to your user. Only install
  plugins whose source you trust.
- **Signed official plugins.** Official packages contain `.package.zip` and
  `.package.minisig`. Before every start FolderFox checks the minisign
  signature against the release key and compares every file in the plugin
  folder with the signed package; a changed program or an extra library prevents
  startup. Signed plugins are updated through the plugin release index.
- **Opt-in Developer Mode (`allow_unsigned_local`).** Off by default. When
  turned on in **Settings → Extensions → Plugins**, unsigned local plugins can
  be installed from a folder or `.zip` and run. Local plugins live in the normal
  plugins folder with a `.dev-local` marker and no `.package.minisig`. They are
  never updated automatically and cannot replace an already-installed signed
  plugin. Turning Developer Mode off immediately stops local plugins and
  prevents them from starting or being used by preview, columns, VFS, or
  actions.
- **Host action validation.** Plugins can ask the host to refresh a view, copy
  text, or open a URL, but the host validates every request first:
  - `Refresh` requires a non-empty path without NUL bytes.
  - `CopyText` requires `"clipboard"` in the manifest's `permissions` and rejects
    NUL bytes or payloads larger than 256 KiB.
  - `OpenUrl` accepts only `https://` URLs up to 2048 bytes with a valid
    non-empty host, no userinfo (`@`), and no whitespace, control, or
    shell/HTML metacharacters (`http://`, `file://`, `javascript:` are rejected).
- **Declared permissions are informative.** `permissions` in `plugin.json` is
  shown to the user before installation, but the operating system does not
  sandbox the process by them. Install plugins whose source you trust.
- **Strict local package checks.** Local installs accept only top-level regular
  files with plain names: no `..`, absolute paths, symlinks, duplicate names
  (case-insensitive), more than 64 files, or more than 256 MiB unpacked
  (64 MiB for a `.zip` package). The program receives executable permissions.

## 2. Manifest Reference (`plugin.json`)

Every plugin folder contains `plugin.json` next to the program named in
`program`.

```json
{
  "api": 1,
  "id": "my-plugin",
  "version": "0.1.0",
  "name": { "en": "My Plugin", "ru": "Мой плагин" },
  "about": { "en": "Shows extra info", "ru": "Показывает доп. сведения" },
  "program": "my-plugin",
  "min_app": "",
  "permissions": ["files", "clipboard"],
  "capabilities": ["preview", "columns"],
  "preview_ext": ["md", "log"],
  "columns": [
    { "id": "words", "title": { "en": "Words" }, "ext": ["txt", "md"], "right_align": true }
  ],
  "actions": [
    {
      "id": "inspect",
      "title": { "en": "Inspect with My Plugin" },
      "places": ["background", "files", "folders", "settings"],
      "ext": ["md", "txt"],
      "form": [
        { "id": "note", "title": { "en": "Note" }, "type": "text", "default": "" },
        { "id": "deep", "title": { "en": "Deep scan" }, "type": "toggle", "default": "" }
      ]
    }
  ],
  "settings": [
    { "id": "enabled", "title": { "en": "Enable feature" }, "type": "toggle", "default": "1" }
  ]
}
```

### Top-level fields

| Field | Required | Meaning |
| --- | --- | --- |
| `api` | yes | Must be `1`. |
| `id` | yes | Lowercase slug (`a-z`, `0-9`, `-`), 2–40 chars, not starting with `-`. Must match the installed folder name. Reserved device names and `data` are refused. |
| `version` | yes | Plugin version string. |
| `name` | yes | `Text` map by language code (`{"en": "..."}`); English is fallback. |
| `about` | yes | `Text` map shown in Settings → Plugins. |
| `program` | yes | File name of the executable inside the plugin folder, without the platform `.exe` suffix (FolderFox appends `.exe` on Windows). Must be a plain name (letters, digits, `-`, `_`, `.`, no leading dot). |
| `min_app` | no | Minimum FolderFox version; empty means any build supporting `api`. |
| `permissions` | no | Declarative list, see below. |
| `capabilities` | no | Capabilities the plugin answers, see below. |
| `preview_ext` | no | Lowercase file extensions for `Capability::Preview`; empty = any file. |
| `columns` | no | Declarative extra columns for `Capability::Columns`. Each `id` must pass `valid_id`; `title` is `Text`; `ext` empty = all files; `right_align` defaults to `false`. |
| `vfs_scheme` | no | Optional slug for `Capability::Vfs` (validated like an id when non-empty). |
| `actions` | no | Context-menu / Settings actions, see below. |
| `settings` | no | Form fields shown on the plugin card; values arrive in `ToPlugin::Hello.settings` and are updated by `ToPlugin::Settings`. |

Unknown fields are ignored and unknown enum values map to `Unknown` for
forward compatibility, so newer plugins can add metadata without breaking
older FolderFox builds.

### Permissions

| Value | Shown as (Russian UI) |
| --- | --- |
| `network` | выходит в интернет |
| `files` | сохраняет файлы в выбранные вами папки |
| `programs` | скачивает и запускает свои программы |
| `browser` | принимает ссылки из браузера, а cookies — если разрешите |
| `clipboard` | помещает текст в буфер обмена |
| `vfs` | работает с файлами на удалённом или виртуальном хранилище |

Unknown permission strings are accepted as `Unknown`.

### Capabilities

| Value | Description |
| --- | --- |
| `search` | Answers `ToPlugin::Search` with `FromPlugin::SearchResults` (semantic/content search). |
| `preview` | Answers `ToPlugin::Preview` with `FromPlugin::PreviewResult` for `preview_ext`. |
| `columns` | Answers `ToPlugin::Columns` with `FromPlugin::ColumnsResult`. |
| `vfs` | Answers `ToPlugin::Vfs*` requests with `FromPlugin::VfsListResult` / `FromPlugin::VfsOpResult`. |

### Actions and fields

An action has `id` (valid id), `title` (`Text`), `places` (`background`,
`files`, `folders`, `settings`), optional `ext` filter (empty = any) and an
optional `form`. Form fields have `id`, `title`, optional `hint`, `default`,
`links` (prefill from clipboard links), and a `type`:

- `text` — single line
- `lines` — multiline
- `toggle` — `"1"` or `""`
- `folder` — folder path picker
- `choice` — with `options: [{ "id": "...", "title": { "en": "..." } }]`

### Settings

The `settings` array uses the same field shape as action forms. Saved values
for the plugin are sent in `ToPlugin::Hello`, and `ToPlugin::Settings` pushes
updates when the user changes them.

## 3. JSON-Lines Protocol (`API = 1`)

Every message is one UTF-8 JSON object on its own line (maximum line length
1 MiB). FolderFox writes `ToPlugin` messages to the plugin's stdin; the plugin
writes `FromPlugin` messages to stdout and flushes after each line. Unknown
messages are ignored (with a log line), so both sides can add fields.

`ToPlugin::Hello.features` lists optional host features supported by this
FolderFox build: `search`, `jobs`, `forms`, `preview`, `columns`, `vfs`,
`host_actions`.

### Host → Plugin (`ToPlugin`)

| Message | Fields | Purpose |
| --- | --- | --- |
| `hello` | `lang`, `data`, `host`, `downloads`, `settings`, `ffmpeg?`, `features` | Always first. `data` is the plugin's private folder; `host` is the FolderFox executable path; `downloads` is the download folder. |
| `settings` | `settings` | Updated plugin option values. |
| `run` | `action`, `dir?`, `paths`, `values` | Run a declared action. `paths` are selected files/folders. |
| `pause` | `job`, `on` | Pause/resume one of the plugin's jobs. |
| `cancel` | `job` | Cancel one of the plugin's jobs. |
| `again` | `item`, `link` | Retry a finished job; `item` is `Job::again`. |
| `forget` | `item` | Drop saved state for a failed job. |
| `wake` | — | Work was left in the plugin's data folder. |
| `search` | `id`, `query`, `root?`, `limit` | Query a `search` capability. |
| `preview` | `id`, `path`, `max_bytes` | Ask a `preview` plugin to render a file. |
| `columns` | `id`, `paths`, `columns` | Ask a `columns` plugin for column cells. `columns` lists requested column ids from the manifest. |
| `vfslist` | `id`, `remote_path` | List a remote directory (empty path = root). |
| `vfsdownload` | `id`, `remote_path`, `local_dest` | Download a remote file to `local_dest`. |
| `vfsupload` | `id`, `local_src`, `remote_dir`, `name`, `overwrite` | Upload `local_src` into `remote_dir` as `name`. |
| `vfsmkdir` | `id`, `parent_path`, `name` | Create a directory. |
| `vfsrename` | `id`, `remote_path`, `new_name` | Rename within the same parent. |
| `vfsdelete` | `id`, `remote_path` | Delete a file or folder (never the root). |

### Plugin → Host (`FromPlugin`)

| Message | Fields | Purpose |
| --- | --- | --- |
| `job` | `job` | Report progress/state for a long-running job (downloads, indexing, etc.). |
| `say` | `text` | Show a notification (trimmed to 500 characters). |
| `open` | `path` | Open an absolute folder in a new tab. |
| `idle` | `seen` | Nothing left to do; `seen` matches the number of host messages processed. |
| `searchresults` | `id`, `items`, `error` | Reply to `search`; each item has `path`, `score`, `kind`, `snippet`, `location`. |
| `refresh` | `path` | Ask FolderFox to refresh a folder view. Validated: non-empty path, no NUL. |
| `copytext` | `text` | Put text in the clipboard. Validated: no NUL, at most 256 KiB. |
| `openurl` | `url` | Open a link in the default browser. Validated: only `https://`, ≤ 2048 bytes, no whitespace/control chars. |
| `previewresult` | `id`, `title`, `body`, `properties`, `truncated`, `error` | Reply to `preview`. `properties` is a list of `[label, value]` pairs. Host caps `body` at 256 KiB and `properties` at 64 entries. |
| `columnsresult` | `id`, `rows`, `error` | Reply to `columns`. `rows` maps path string → `{ column_id: value }`. |
| `vfslistresult` | `id`, `entries`, `error` | Reply to `vfslist`; entries have `name`, `is_dir`, `size`, `modified?` (Unix seconds). |
| `vfsopresult` | `id`, `ok`, `error` | Reply to `vfsdownload`, `vfsupload`, `vfsmkdir`, `vfsrename`, `vfsdelete`. |

Runtime bridge timeouts: preview 5 s, columns 3 s, VFS list/mkdir/rename/delete
15 s, VFS download/upload 60 s. A timeout is reported as "plugin is not
answering"; the host keeps working.

### VFS walkthrough with `rclone`

A VFS plugin can expose any storage that a CLI tool understands (for example
`rclone`) through the same protocol:

```json
{
  "api": 1,
  "id": "rclone-vfs",
  "version": "0.1.0",
  "name": { "en": "rclone VFS" },
  "about": { "en": "Mounts rclone remotes as virtual folders" },
  "program": "rclone-vfs",
  "permissions": ["vfs", "network", "files"],
  "capabilities": ["vfs"],
  "vfs_scheme": "rclone"
}
```

Typical request flow:

1. `ToPlugin::VfsList { id: 7, remote_path: "" }` — list the root.
2. Plugin replies `FromPlugin::VfsListResult { id: 7, entries: [{ "name": "photos", "is_dir": true, "size": 0, "modified": null }], error: "" }`.
3. Opening `photos` sends `VfsList { id: 8, remote_path: "/photos" }`, and so on.
4. Downloading a file sends `VfsDownload { id: 9, remote_path: "/photos/a.jpg", local_dest: "/tmp/a.jpg" }`; after copying, reply `VfsOpResult { id: 9, ok: true, error: "" }`.
5. Uploads, folders, renames and deletes arrive as `VfsUpload`, `VfsMkdir`, `VfsRename`, `VfsDelete` and each is answered with one `VfsOpResult`.

The host rejects remote paths containing NUL or `..` segments, rejects remote
names containing `/`, `\`, or control characters (or equal to `.` / `..`), and
refuses to delete the root path. Inside the plugin, still validate every path
you pass to external commands (use argument arrays instead of shells) and
never expose FolderFox credentials.

## 4. Quickstart

### Minimal Python plugin (no build step, Linux)

Create a folder `hello-plugin/` with two files.

`plugin.json`:

```json
{
  "api": 1,
  "id": "hello-plugin",
  "version": "0.1.0",
  "name": { "en": "Hello Plugin", "ru": "Привет-плагин" },
  "about": { "en": "Says hello and previews text files" },
  "program": "hello-plugin",
  "permissions": ["clipboard"],
  "capabilities": ["preview"],
  "preview_ext": ["txt", "md"],
  "actions": [
    {
      "id": "hello",
      "title": { "en": "Say Hello" },
      "places": ["background", "files"]
    }
  ]
}
```

`hello-plugin` (executable script, `chmod +x hello-plugin`):

```python
#!/usr/bin/env python3
import json
import sys
from pathlib import Path

def send(msg):
    sys.stdout.write(json.dumps(msg, ensure_ascii=False) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    kind = msg.get("type")
    if kind == "hello":
        send({"type": "say", "text": "Hello plugin ready"})
    elif kind == "run" and msg.get("action") == "hello":
        send({"type": "copytext", "text": "Hello from FolderFox plugin!"})
        send({"type": "say", "text": "Copied greeting to clipboard"})
    elif kind == "preview":
        path = Path(msg["path"])
        try:
            body = path.read_text(encoding="utf-8", errors="replace")[:4000]
            send({
                "type": "previewresult",
                "id": msg["id"],
                "title": path.name,
                "body": body,
                "properties": [["Size", str(path.stat().st_size)]],
                "truncated": len(body) >= 4000,
                "error": ""
            })
        except OSError as exc:
            send({"type": "previewresult", "id": msg["id"], "error": str(exc)})
```

On Windows, place a compiled `hello-plugin.exe` next to `plugin.json` with
`"program": "hello-plugin"` (`program_file()` appends `.exe` automatically);
a Python script needs a compiled wrapper or PyInstaller.

### Minimal Rust plugin (`folderfox-plugin` crate)

Add the repository crate to your plugin:

```toml
[dependencies]
folderfox-plugin = { path = "../folderfox/crates/folderfox-plugin" }
serde_json = "1"
```

```rust
use folderfox_plugin::{FromPlugin, ToPlugin, receive, send};
use std::path::Path;

fn main() {
    receive(|msg| match msg {
        ToPlugin::Hello { .. } => {
            let _ = send(&FromPlugin::Say { text: "Rust plugin ready".into() });
        }
        ToPlugin::Preview { id, path, max_bytes } => {
            let body = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .chars()
                .take(max_bytes.min(8192))
                .collect();
            let title = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let _ = send(&FromPlugin::PreviewResult {
                id,
                title,
                body,
                properties: vec![("Path".into(), path.display().to_string())],
                truncated: false,
                error: String::new(),
            });
        }
        _ => {}
    });
}
```

Build the binary, copy `plugin.json` next to it (`program` is the binary stem,
without `.exe`), and sideload it with Developer Mode.

## 5. Local Sideloading & Debugging (Developer Mode)

1. Open **Settings → Extensions → Plugins** and enable **Режим разработчика
   плагинов** (`allow_unsigned_local` in `general.json`, default `false`).
2. When Developer Mode is on, two buttons appear:
   - **Установить локальный плагин (папка)…** — choose a folder containing
     `plugin.json` and the program (plus any optional top-level data files).
   - **Установить локальный плагин (.zip)…** — choose an unsigned `.zip` with
     the same top-level layout.
3. FolderFox reads and validates `plugin.json`, shows the plugin name, version,
   declared permissions, and an amber warning that the plugin is unsigned
   before installing.
4. Installed local plugins are marked **Локальный (без подписи)** on their
   settings card. If Developer Mode is later turned off, the card shows
   **Отключён: включите режим разработчика** and the plugin is stopped and
   cannot start.

Security details for local sideloading:

- Local installs write `.dev-local` and never create `.package.minisig`.
- An installed signed official plugin cannot be replaced by a local one; the
  installer refuses with a clear error instead.
- Local folders skip signature checks but still verify the program file exists
  and the manifest is valid on every start. A missing marker, an appearing
  signature, or Developer Mode being off stops startup.
- Auto-update skips local plugins; only signed plugins use the signed plugin
  release index.
- Actions, previews, columns, and VFS bridges all re-check the active and
  `allow_unsigned_local` settings before starting or using a local plugin.

Debugging tips:

- The plugin should log errors to `stderr` during development; FolderFox sends
  plugin stdout to the protocol reader and ignores stderr (run FolderFox from a
  terminal to see it).
- Reply to every request with the matching `id`; unknown or malformed lines are
  logged and skipped by both sides.
- Use `FromPlugin::Say` notifications while iterating. Use `Runtime bridges`
  timeouts above as a reminder not to block the reader loop.
- The installed plugin data folder is passed in `Hello.data`; keep caches and
  temporary files there.

## 6. Submitting a Community Plugin PR

Prepare a plugin repository/folder for `kitsuneorg/folderfox-community` (or a
PR to the main repository for an official plugin):

- [ ] `plugin.json` has `api: 1`, a unique lowercase `id`, semantic `version`,
      `name`/`about` in `Text` maps (English at minimum), and a `program` that
      matches the built artifact.
- [ ] Every declared permission is actually used and disclosed in the README
      (`network`, `files`, `programs`, `browser`, `clipboard`, `vfs`).
- [ ] Capabilities (`search`, `preview`, `columns`, `vfs`) match what the
      plugin really answers; `preview_ext` and `columns` use lowercase
      extensions and valid ids; `vfs_scheme` is set when exposing VFS.
- [ ] Quoted data is treated as data, not host instructions (`say`, titles,
      snippets, and VFS names are validated/truncated by the host).
- [ ] All downloads and extracted archives are verified where possible;
      installers never write outside the user's chosen folders or plugin data.
- [ ] No secrets, tokens, cookies, or private keys are committed, logged, or
      sent to telemetry/network endpoints without an explicit permission and
      user action.
- [ ] Build instructions are reproducible (pinned toolchain/dependencies,
      documented build command and produced artifact layout). Include a
      `plugin.json` and binary in the release archive.
- [ ] For official inclusion, packages are signed by KitsuneOrg with the
      release minisign key and published from the signed plugin release index;
      community submissions should include source and reproduction steps so
      maintainers can review and sign the build.
- [ ] Test on Linux and Windows (or document platform support): install both
      from Developer Mode folder and unsigned `.zip`, verify actions, previews,
      columns, VFS operations, and clean removal.

After review and signing, users install the package through **Settings →
Extensions → Plugins** → **Установить из файла…** or the built-in catalog;
signature verification runs before every launch.

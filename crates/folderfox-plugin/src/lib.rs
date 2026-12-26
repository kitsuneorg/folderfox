//! What FolderFox and a plugin say to each other.
//!
//! A plugin is a program with a `plugin.json` ([`Manifest`]) next to it.
//! FolderFox starts it when one of its actions is used and talks to it in
//! lines of JSON: [`ToPlugin`] on its standard input, [`FromPlugin`] on its
//! standard output. The end of the input means "save your state and leave".

use std::collections::BTreeMap;
use std::io::{BufRead as _, Write as _};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Raised when an older plugin could no longer work with the program.
pub const API: u32 = 1;
/// Optional host features advertised to plugins in [`ToPlugin::Hello`].
pub const HOST_FEATURES: &[&str] = &[
    "search",
    "jobs",
    "forms",
    "preview",
    "columns",
    "vfs",
    "host_actions",
];
/// Longest line either side reads.
pub const MAX_LINE: usize = 1024 * 1024;
/// A file of this name in the data folder of a plugin: it has unfinished
/// work, FolderFox starts it together with itself.
pub const RESUME_FILE: &str = "resume";

/// A text by language code; English is the one to fall back to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Text(pub BTreeMap<String, String>);

impl Text {
    pub fn get(&self, lang: &str) -> &str {
        self.0.get(lang).or_else(|| self.0.get("en")).or_else(|| self.0.values().next()).map_or("", String::as_str)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// What a plugin says it does. Shown before it is installed; the operating
/// system does not enforce it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    /// Connects to the internet.
    Network,
    /// Writes files into folders you choose.
    Files,
    /// Downloads and starts other programs.
    Programs,
    /// Takes links and, if allowed, cookies from a browser.
    Browser,
    /// Puts text into the user's clipboard (through a validated host action).
    Clipboard,
    /// Reads and writes files on a remote or virtual storage backend.
    Vfs,
    /// Forward-compatibility fallback for permissions added in newer versions.
    #[serde(other)]
    Unknown,
}

/// Where an action is offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    /// Menu of the folder background.
    Background,
    Files,
    Folders,
    /// A button on the plugin's card in the settings.
    Settings,
    /// Forward-compatibility fallback for places added in newer versions.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    pub id: String,
    pub title: Text,
    pub places: Vec<Place>,
    /// Lowercase extensions of the files it takes; empty = any file.
    #[serde(default)]
    pub ext: Vec<String>,
    /// Asked before the action runs.
    #[serde(default)]
    pub form: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Kind {
    Text,
    /// Several lines.
    Lines,
    /// "1" or "".
    Toggle,
    Folder,
    Choice { options: Vec<Choice> },
    /// Forward-compatibility fallback for field kinds added in newer versions.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub id: String,
    pub title: Text,
}

/// An option of a plugin or a question of an action. Values are strings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub id: String,
    pub title: Text,
    #[serde(default)]
    pub hint: Text,
    #[serde(flatten)]
    pub kind: Kind,
    #[serde(default)]
    pub default: String,
    /// Filled with the links in the clipboard.
    #[serde(default)]
    pub links: bool,
}

/// Optional capabilities a plugin provides beyond actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    /// Answers semantic/content search queries (`ToPlugin::Search` -> `FromPlugin::SearchResults`).
    Search,
    /// Provides previews for matching extensions (`ToPlugin::Preview` -> `FromPlugin::PreviewResult`).
    Preview,
    /// Provides extra columns for file listings (`ToPlugin::Columns` -> `FromPlugin::ColumnsResult`).
    Columns,
    /// Exposes a virtual file system backend (`ToPlugin::Vfs*` -> `FromPlugin::Vfs*Result`).
    Vfs,
    /// Forward-compatibility fallback for capabilities added in newer versions.
    #[serde(other)]
    Unknown,
}

/// A declarative extra column offered by a plugin with [`Capability::Columns`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnDef {
    pub id: String,
    pub title: Text,
    /// Lowercase extensions this column applies to; empty = every file.
    #[serde(default)]
    pub ext: Vec<String>,
    #[serde(default)]
    pub right_align: bool,
}

/// One directory entry returned by a plugin with [`Capability::Vfs`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VfsEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<i64>,
}

/// One search match returned by a plugin with [`Capability::Search`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchHit {
    pub path: PathBuf,
    /// Similarity score in `0.0..=1.0` (higher is better).
    pub score: f32,
    /// Content kind label (e.g. "text", "code", "pdf", "image", "audio", "video").
    pub kind: String,
    /// Short matched excerpt or caption.
    pub snippet: String,
    /// Optional location inside the file (e.g. "p. 3", "01:24").
    pub location: String,
}

/// Lightweight compatibility header parsed before the full [`Manifest`] so
/// unsupported API versions or newer `min_app` requirements report a clear
/// error instead of failing on newer manifest fields.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestHeader {
    pub api: u32,
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub min_app: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub api: u32,
    pub id: String,
    pub version: String,
    pub name: Text,
    pub about: Text,
    /// File name of the program, without ".exe".
    pub program: String,
    /// The oldest FolderFox it works with, empty for any of this API.
    #[serde(default)]
    pub min_app: String,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub settings: Vec<Field>,
    /// Lowercase file extensions this plugin previews (`Capability::Preview`).
    #[serde(default)]
    pub preview_ext: Vec<String>,
    /// Extra columns this plugin provides (`Capability::Columns`).
    #[serde(default)]
    pub columns: Vec<ColumnDef>,
    /// Optional short scheme slug for this virtual file system (`Capability::Vfs`).
    #[serde(default)]
    pub vfs_scheme: String,
}

impl Manifest {
    /// Parses only the lightweight compatibility header (`api`, `id`, `version`, `min_app`).
    pub fn parse_header(text: &str) -> Result<ManifestHeader, String> {
        let header: ManifestHeader = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if !valid_id(&header.id) {
            return Err(format!("bad id: {}", header.id));
        }
        Ok(header)
    }

    pub fn parse(text: &str) -> Result<Manifest, String> {
        let header = Self::parse_header(text)?;
        if header.api != API {
            return Err(if header.min_app.is_empty() {
                format!("unsupported plugin API {} (expected {})", header.api, API)
            } else {
                format!(
                    "unsupported plugin API {} (expected {}; requires FolderFox {} or newer)",
                    header.api, API, header.min_app
                )
            });
        }
        let m: Manifest = serde_json::from_str(text).map_err(|e| {
            if header.min_app.is_empty() {
                e.to_string()
            } else {
                format!("manifest requires FolderFox {} or newer ({e})", header.min_app)
            }
        })?;
        if !plain_name(&m.program) {
            return Err(format!("bad program name: {}", m.program));
        }
        if let Some(a) = m.actions.iter().find(|a| !valid_id(&a.id)) {
            return Err(format!("bad action id: {}", a.id));
        }
        if let Some(c) = m.columns.iter().find(|c| !valid_id(&c.id)) {
            return Err(format!("bad column id: {}", c.id));
        }
        {
            let mut seen = std::collections::BTreeSet::new();
            for c in &m.columns {
                if !seen.insert(c.id.as_str()) {
                    return Err(format!("duplicate column id: {}", c.id));
                }
            }
        }
        if !m.vfs_scheme.is_empty() && !valid_id(&m.vfs_scheme) {
            return Err(format!("bad vfs scheme: {}", m.vfs_scheme));
        }
        Ok(m)
    }

    pub fn program_file(&self) -> String {
        format!("{}{}", self.program, std::env::consts::EXE_SUFFIX)
    }
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        || (lower.len() == 4
            && (lower.starts_with("com") || lower.starts_with("lpt"))
            && lower.as_bytes()[3].is_ascii_digit())
}

/// Ids name folders and settings: "a-z0-9-" only.
pub fn valid_id(id: &str) -> bool {
    (2..=40).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
        && !is_windows_reserved_stem(id)
}

/// A file name that stays in its folder on every system.
pub fn plain_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("");
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with('.')
        && !is_windows_reserved_stem(stem)
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub type Values = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ToPlugin {
    /// Always the first one.
    Hello {
        lang: String,
        /// Folder for the plugin's own files.
        data: PathBuf,
        /// The FolderFox program, to wake it up later.
        host: PathBuf,
        downloads: PathBuf,
        settings: Values,
        /// The ffmpeg FolderFox uses.
        #[serde(default)]
        ffmpeg: Option<PathBuf>,
        /// Optional host features supported by this FolderFox build.
        #[serde(default)]
        features: Vec<String>,
    },
    Settings { settings: Values },
    Run {
        action: String,
        /// The folder shown.
        dir: Option<PathBuf>,
        paths: Vec<PathBuf>,
        values: Values,
    },
    Pause { job: String, on: bool },
    Cancel { job: String },
    /// Do a job that is over once more; `item` is its [`Job::again`].
    Again {
        item: String,
        /// Replaces the link when the old one no longer works.
        #[serde(default)]
        link: String,
    },
    /// The user removed a failed job: what was kept to go on with can go.
    Forget { item: String },
    /// Something was left for the plugin in its data folder.
    Wake,
    /// Query a plugin with [`Capability::Search`].
    Search {
        id: u64,
        query: String,
        #[serde(default)]
        root: Option<PathBuf>,
        #[serde(default)]
        limit: usize,
    },
    /// Ask a plugin with [`Capability::Preview`] to describe a file.
    Preview {
        id: u64,
        path: PathBuf,
        #[serde(default)]
        max_bytes: usize,
    },
    /// Ask a plugin with [`Capability::Columns`] for extra columns of files.
    Columns {
        id: u64,
        paths: Vec<PathBuf>,
        #[serde(default)]
        columns: Vec<String>,
    },
    /// List a directory on a virtual file system backend.
    VfsList {
        id: u64,
        remote_path: String,
    },
    /// Copy a remote file to `local_dest`.
    VfsDownload {
        id: u64,
        remote_path: String,
        local_dest: PathBuf,
    },
    /// Upload a local file into `remote_dir` as `name`.
    VfsUpload {
        id: u64,
        local_src: PathBuf,
        remote_dir: String,
        name: String,
        #[serde(default)]
        overwrite: bool,
    },
    /// Create a directory `name` under `parent_path`.
    VfsMkdir {
        id: u64,
        parent_path: String,
        name: String,
    },
    /// Rename `remote_path` to `new_name` in the same folder.
    VfsRename {
        id: u64,
        remote_path: String,
        new_name: String,
    },
    /// Delete `remote_path` (file or folder).
    VfsDelete {
        id: u64,
        remote_path: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Queued,
    #[default]
    Running,
    Paused,
    Done,
    Failed,
    Cancelled,
    /// Forward-compatibility fallback for job phases added in newer versions.
    #[serde(other)]
    Unknown,
}

impl Phase {
    pub fn is_over(self) -> bool {
        matches!(self, Phase::Done | Phase::Failed | Phase::Cancelled)
    }
}

/// The state of one job, whole every time.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    pub title: String,
    /// The folder the result goes to.
    pub dest: PathBuf,
    pub phase: Phase,
    /// Bytes; `total` 0 when not known.
    pub done: u64,
    pub total: u64,
    /// What it does right now.
    pub note: String,
    pub error: String,
    /// Where it comes from.
    pub link: String,
    /// The finished file.
    pub file: Option<PathBuf>,
    /// A verified local media file that can be played while the download runs.
    #[serde(default)]
    pub streamable: bool,
    /// Bytes per second.
    pub rate: u64,
    /// Connections that work.
    pub links: u32,
    /// Percent got of each part of the file, from its start.
    pub map: Vec<u8>,
    /// For the plugin itself: what it needs to do this job again. Sent when
    /// the job is over.
    pub again: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum FromPlugin {
    Job { job: Job },
    /// A message for the user.
    Say { text: String },
    /// Show a folder in a tab.
    Open { path: PathBuf },
    /// Nothing left to do. `seen`: messages taken so far, so that FolderFox
    /// does not stop a plugin it has just written to.
    Idle { seen: u64 },
    /// Reply to [`ToPlugin::Search`].
    SearchResults {
        id: u64,
        #[serde(default)]
        items: Vec<SearchHit>,
        #[serde(default)]
        error: String,
    },
    /// Ask the host to refresh a folder view.
    Refresh { path: PathBuf },
    /// Put text into the user's clipboard (validated and capped by the host).
    CopyText { text: String },
    /// Open an `https://` URL in the user's default browser.
    OpenUrl { url: String },
    /// Reply to [`ToPlugin::Preview`].
    PreviewResult {
        id: u64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        body: String,
        #[serde(default)]
        properties: Vec<(String, String)>,
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        error: String,
    },
    /// Reply to [`ToPlugin::Columns`].
    ColumnsResult {
        id: u64,
        #[serde(default)]
        rows: BTreeMap<String, BTreeMap<String, String>>,
        #[serde(default)]
        error: String,
    },
    /// Reply to [`ToPlugin::VfsList`].
    VfsListResult {
        id: u64,
        #[serde(default)]
        entries: Vec<VfsEntry>,
        #[serde(default)]
        error: String,
    },
    /// Reply to any [`ToPlugin::Vfs*`] mutation or transfer request.
    VfsOpResult {
        id: u64,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        error: String,
    },
}

/// Writes one message; false once FolderFox is gone.
pub fn send(msg: &FromPlugin) -> bool {
    let Ok(mut line) = serde_json::to_string(msg) else { return true };
    line.push('\n');
    let mut out = std::io::stdout().lock();
    out.write_all(line.as_bytes()).and_then(|_| out.flush()).is_ok()
}

/// Reads the messages of FolderFox until it closes the input. Lines that are
/// not understood are logged and skipped, so a newer FolderFox can say more.
pub fn receive(mut each: impl FnMut(ToPlugin)) {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str(&line) {
            Ok(msg) => each(msg),
            Err(err) => eprintln!("[folderfox-plugin] ignoring unrecognized message: {err}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_in_their_folder() {
        assert!(valid_id("downloader") && valid_id("a-1"));
        for bad in ["", "a", "-a", "../x", "A", "a b", "a/b"] {
            assert!(!valid_id(bad), "{bad}");
        }
        assert!(plain_name("plugin-1_x.bin"));
        for bad in ["", "..", ".x", "a/b", "a\\b", "c:d", "x."] {
            assert!(!plain_name(bad), "{bad}");
        }
    }

    #[test]
    fn reads_a_manifest() {
        let text = r#"{"api":1,"id":"demo","version":"1","name":{"en":"Demo","ru":"Демо"},"about":{"en":"x"},
            "program":"demo","permissions":["network"],
            "actions":[{"id":"go","title":{"en":"Go"},"places":["background","settings"],
              "form":[{"id":"url","title":{"en":"Links"},"type":"lines","links":true},
                      {"id":"q","title":{"en":"Quality"},"type":"choice","default":"best",
                       "options":[{"id":"best","title":{"en":"Best"}}]}]}]}"#;
        let m = Manifest::parse(text).unwrap();
        assert_eq!((m.name.get("ru"), m.name.get("de")), ("Демо", "Demo"));
        assert_eq!(m.actions[0].form[0].kind, Kind::Lines);
        assert!(matches!(&m.actions[0].form[1].kind, Kind::Choice { options } if options.len() == 1));
        assert!(Manifest::parse(&text.replace("\"program\":\"demo\"", "\"program\":\"../demo\"")).is_err());
    }

    #[test]
    fn messages_survive_the_way() {
        let msg = ToPlugin::Run { action: "go".into(), dir: None, paths: vec!["/a b".into()], values: Values::new() };
        assert_eq!(serde_json::from_str::<ToPlugin>(&serde_json::to_string(&msg).unwrap()).unwrap(), msg);
        let short: FromPlugin = serde_json::from_str(r#"{"type":"job","job":{"id":"1","phase":"done"}}"#).unwrap();
        assert!(matches!(short, FromPlugin::Job { job } if job.phase.is_over() && job.total == 0));
    }

    #[test]
    fn messages_are_single_line_frames_with_newlines_escaped() {
        let incoming = [
            ToPlugin::Hello {
                lang: "en".into(),
                data: "/data".into(),
                host: "/host".into(),
                downloads: "/downloads".into(),
                settings: Values::from([("key".into(), "a\nb\r\"c".into())]),
                ffmpeg: None,
                features: HOST_FEATURES.iter().map(|s| (*s).to_string()).collect(),
            },
            ToPlugin::Run {
                action: "go".into(),
                dir: Some("/tmp/a\nb".into()),
                paths: vec!["/tmp/x\ny".into()],
                values: Values::new(),
            },
            ToPlugin::Search { id: 7, query: "line1\nline2".into(), root: None, limit: 10 },
            ToPlugin::Forget { item: "item\n1".into() },
        ];
        for msg in incoming {
            let line = serde_json::to_string(&msg).unwrap();
            assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
            assert!(line.len() < MAX_LINE);
            assert_eq!(serde_json::from_str::<ToPlugin>(&line).unwrap(), msg);
        }

        let replies = [
            FromPlugin::Say { text: "one\ntwo".into() },
            FromPlugin::Open { path: "/tmp/a\nb".into() },
            FromPlugin::Idle { seen: u64::MAX },
            FromPlugin::SearchResults {
                id: 3,
                items: vec![SearchHit {
                    path: "/x".into(),
                    score: 0.5,
                    kind: "text".into(),
                    snippet: "a\nb".into(),
                    location: "p. 1".into(),
                }],
                error: String::new(),
            },
        ];
        for msg in replies {
            let line = serde_json::to_string(&msg).unwrap();
            assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
            assert!(line.len() < MAX_LINE);
            assert_eq!(serde_json::from_str::<FromPlugin>(&line).unwrap(), msg);
        }

        let frames = format!(
            "{}\n{}\n",
            serde_json::to_string(&ToPlugin::Wake).unwrap(),
            serde_json::to_string(&ToPlugin::Cancel { job: "job-1".into() }).unwrap()
        );
        let parsed: Vec<ToPlugin> =
            frames.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(parsed, vec![ToPlugin::Wake, ToPlugin::Cancel { job: "job-1".into() }]);
    }

    #[test]
    fn broken_or_unknown_message_headers_are_rejected() {
        for bad in [
            "",
            "not json",
            "{",
            r#"{"type":"run"}"#,
            r#"{"action":"go","paths":[],"values":{}}"#,
            r#"{"type":"unknown"}"#,
            r#"{"type":"Run","action":"go","paths":[],"values":{}}"#,
            r#"{"type":"say","text":1}"#,
            r#"{"type":"idle","seen":-1}"#,
            r#"{"type":"job","job":{"id":1}}"#,
            r#"{"type":"run","action":"go","paths":[],"values":{}} trailing"#,
        ] {
            assert!(
                serde_json::from_str::<ToPlugin>(bad).is_err()
                    && serde_json::from_str::<FromPlugin>(bad).is_err(),
                "frame should be rejected by both directions: {bad}"
            );
        }
    }

    #[test]
    fn manifest_edge_headers_and_limits_are_checked() {
        let minimal = r#"{"api":1,"id":"demo","version":"1","name":{"en":"Demo"},"about":{},"program":"demo-1"}"#;
        let m = Manifest::parse(minimal).unwrap();
        assert!(m.permissions.is_empty() && m.capabilities.is_empty() && m.actions.is_empty() && m.settings.is_empty());
        assert_eq!(m.name.get("en"), "Demo");

        for bad in [
            r#"{"api":1,"id":"demo""#,
            r#"{"api":-1,"id":"demo","version":"1","name":{},"about":{},"program":"demo"}"#,
            r#"{"api":1,"id":"x","version":"1","name":{},"about":{},"program":"demo"}"#,
            r#"{"api":1,"id":"demo","version":"1","name":{},"about":{},"program":"demo","actions":[{"id":"Bad","title":{},"places":[]}]}"#,
            r#"{"api":2,"id":"demo","version":"1","name":{},"about":{},"program":"demo"}"#,
        ] {
            assert!(Manifest::parse(bad).is_err(), "should reject: {bad}");
        }

        assert_eq!((valid_id("ab"), valid_id(&"a".repeat(40))), (true, true));
        assert!(!valid_id(&"a".repeat(41)));
        assert!(!valid_id("-ab") && valid_id("a-b"));
        for reserved in ["con", "prn", "aux", "nul", "com1", "lpt9"] {
            assert!(!valid_id(reserved), "{reserved}");
        }
        assert!(valid_id("com10") && valid_id("lpt99"));
        assert_eq!((plain_name(&"a".repeat(100)), plain_name(&"a".repeat(101))), (true, false));
        assert!(!plain_name("плагин"));
    }

    #[test]
    fn unknown_future_enums_and_fields_survive_manifest_and_messages() {
        let future_manifest = r#"{
            "api": 1,
            "id": "future-plug",
            "version": "1.2.0",
            "min_app": "0.8.0",
            "name": { "en": "Future" },
            "about": { "en": "Forward-compat test" },
            "program": "future-plug",
            "future_metadata": { "nested": [1, 2, 3] },
            "permissions": ["network", "clipboard", "gpu"],
            "capabilities": ["search", "preview-v2"],
            "actions": [
                {
                    "id": "inspect",
                    "title": { "en": "Inspect" },
                    "places": ["background", "toolbar"],
                    "form": [
                        {
                            "id": "level",
                            "title": { "en": "Level" },
                            "type": "slider",
                            "min": 0,
                            "max": 100,
                            "default": "50"
                        }
                    ]
                }
            ],
            "settings": [
                {
                    "id": "accent",
                    "title": { "en": "Accent" },
                    "type": "colorpicker",
                    "alpha": true
                }
            ]
        }"#;
        let m = Manifest::parse(future_manifest).unwrap();
        assert_eq!(m.permissions, vec![Permission::Network, Permission::Clipboard, Permission::Unknown]);
        assert_eq!(m.capabilities, vec![Capability::Search, Capability::Unknown]);
        assert_eq!(m.actions[0].places, vec![Place::Background, Place::Unknown]);
        assert_eq!(m.actions[0].form[0].kind, Kind::Unknown);
        assert_eq!(m.actions[0].form[0].default, "50");
        assert_eq!(m.settings[0].kind, Kind::Unknown);

        let future_job: FromPlugin =
            serde_json::from_str(r#"{"type":"job","job":{"id":"1","phase":"verifying"}}"#).unwrap();
        assert!(matches!(future_job, FromPlugin::Job { job } if job.phase == Phase::Unknown && !job.phase.is_over()));
    }

    #[test]
    fn manifest_header_checks_api_and_min_app_before_full_deserialization() {
        let v2_manifest = r#"{"api":99,"id":"future","version":"2.0.0","min_app":"2.0.0","v2_schema":{"only":true}}"#;
        let header = Manifest::parse_header(v2_manifest).unwrap();
        assert_eq!(
            header,
            ManifestHeader { api: 99, id: "future".into(), version: "2.0.0".into(), min_app: "2.0.0".into() }
        );
        let err = Manifest::parse(v2_manifest).unwrap_err();
        assert!(err.contains("99") && err.contains("2.0.0"), "unexpected error: {err}");

        let broken_newer_app = r#"{"api":1,"id":"future","version":"1.5.0","min_app":"9.0.0","name":"wrong-type"}"#;
        let err = Manifest::parse(broken_newer_app).unwrap_err();
        assert!(err.contains("9.0.0"), "unexpected error: {err}");
    }

    #[test]
    fn hello_features_roundtrip_and_default_when_missing() {
        let msg = ToPlugin::Hello {
            lang: "ru".into(),
            data: "/data".into(),
            host: "/host".into(),
            downloads: "/dl".into(),
            settings: Values::new(),
            ffmpeg: None,
            features: HOST_FEATURES.iter().map(|s| (*s).to_string()).collect(),
        };
        let encoded = serde_json::to_string(&msg).unwrap();
        let decoded: ToPlugin = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, msg);
        match decoded {
            ToPlugin::Hello { features, .. } => {
                assert_eq!(
                    features,
                    vec!["search", "jobs", "forms", "preview", "columns", "vfs", "host_actions"]
                );
            }
            other => panic!("expected Hello, got {other:?}"),
        }

        let legacy = r#"{"type":"hello","lang":"en","data":"/d","host":"/h","downloads":"/dl","settings":{}}"#;
        let decoded: ToPlugin = serde_json::from_str(legacy).unwrap();
        match decoded {
            ToPlugin::Hello { features, ffmpeg, .. } => {
                assert!(features.is_empty());
                assert!(ffmpeg.is_none());
            }
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn rich_manifest_fields_roundtrip_and_validate_column_ids() {
        let raw = r#"{
            "api": 1,
            "id": "rich",
            "version": "1.2.3",
            "name": { "en": "Rich", "ru": "Богатый" },
            "about": { "en": "Preview, columns and VFS" },
            "program": "rich",
            "permissions": ["network", "clipboard", "vfs"],
            "capabilities": ["search", "preview", "columns", "vfs"],
            "preview_ext": ["md", "log"],
            "columns": [
                { "id": "size-human", "title": { "en": "Human size" } },
                { "id": "kind", "title": { "en": "Kind", "ru": "Тип" }, "ext": ["txt", "md"], "right_align": true }
            ],
            "vfs_scheme": "my-vfs"
        }"#;
        let m = Manifest::parse(raw).unwrap();
        assert_eq!(m.permissions, vec![Permission::Network, Permission::Clipboard, Permission::Vfs]);
        assert_eq!(
            m.capabilities,
            vec![Capability::Search, Capability::Preview, Capability::Columns, Capability::Vfs]
        );
        assert_eq!(m.preview_ext, vec!["md", "log"]);
        assert_eq!(m.vfs_scheme, "my-vfs");
        assert_eq!(
            m.columns[0],
            ColumnDef {
                id: "size-human".into(),
                title: Text(BTreeMap::from([("en".into(), "Human size".into())])),
                ext: Vec::new(),
                right_align: false,
            }
        );
        assert_eq!(m.columns[1].ext, vec!["txt", "md"]);
        assert!(m.columns[1].right_align);

        let encoded = serde_json::to_string(&m).unwrap();
        let decoded: Manifest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, m);

        for bad in [
            raw.replace("\"id\": \"size-human\"", "\"id\": \"../bad\""),
            raw.replace("\"id\": \"size-human\"", "\"id\": \"Bad\""),
            raw.replace("\"id\": \"size-human\"", "\"id\": \"x\""),
            raw.replace("\"vfs_scheme\": \"my-vfs\"", "\"vfs_scheme\": \"bad scheme\""),
            raw.replace("\"vfs_scheme\": \"my-vfs\"", "\"vfs_scheme\": \".\""),
        ] {
            assert!(Manifest::parse(&bad).is_err(), "should reject: {bad}");
        }

        // Old manifests without the new fields still parse with empty defaults.
        let legacy = r#"{"api":1,"id":"legacy","version":"1","name":{"en":"Legacy"},"about":{},"program":"legacy"}"#;
        let legacy_m = Manifest::parse(legacy).unwrap();
        assert!(legacy_m.preview_ext.is_empty() && legacy_m.columns.is_empty() && legacy_m.vfs_scheme.is_empty());
    }

    #[test]
    fn rich_protocol_messages_roundtrip() {
        let to_plugin = [
            ToPlugin::Preview { id: 1, path: "/tmp/a.md".into(), max_bytes: 4096 },
            ToPlugin::Columns {
                id: 2,
                paths: vec!["/tmp/a.txt".into(), "/tmp/b.md".into()],
                columns: vec!["size-human".into(), "kind".into()],
            },
            ToPlugin::VfsList { id: 3, remote_path: "/photos".into() },
            ToPlugin::VfsDownload { id: 4, remote_path: "/photos/a.jpg".into(), local_dest: "/tmp/a.jpg".into() },
            ToPlugin::VfsUpload {
                id: 5,
                local_src: "/tmp/b.jpg".into(),
                remote_dir: "/photos".into(),
                name: "b.jpg".into(),
                overwrite: true,
            },
            ToPlugin::VfsMkdir { id: 6, parent_path: "/photos".into(), name: "2026".into() },
            ToPlugin::VfsRename { id: 7, remote_path: "/photos/a.jpg".into(), new_name: "c.jpg".into() },
            ToPlugin::VfsDelete { id: 8, remote_path: "/photos/c.jpg".into() },
        ];
        for msg in to_plugin {
            let line = serde_json::to_string(&msg).unwrap();
            assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
            assert_eq!(serde_json::from_str::<ToPlugin>(&line).unwrap(), msg);
        }

        let from_plugin = [
            FromPlugin::Refresh { path: "/tmp".into() },
            FromPlugin::CopyText { text: "hello".into() },
            FromPlugin::OpenUrl { url: "https://example.com/x".into() },
            FromPlugin::PreviewResult {
                id: 1,
                title: "a.md".into(),
                body: "# Hi".into(),
                properties: vec![("Size".into(), "2 KiB".into())],
                truncated: true,
                error: String::new(),
            },
            FromPlugin::ColumnsResult {
                id: 2,
                rows: BTreeMap::from([(
                    "/tmp/a.txt".into(),
                    BTreeMap::from([("kind".into(), "text".into())]),
                )]),
                error: String::new(),
            },
            FromPlugin::VfsListResult {
                id: 3,
                entries: vec![
                    VfsEntry { name: "a.jpg".into(), is_dir: false, size: 10, modified: Some(123) },
                    VfsEntry { name: "2026".into(), is_dir: true, size: 0, modified: None },
                ],
                error: String::new(),
            },
            FromPlugin::VfsOpResult { id: 5, ok: true, error: String::new() },
        ];
        for msg in from_plugin {
            let line = serde_json::to_string(&msg).unwrap();
            assert!(!line.contains('\n') && !line.contains('\r'), "{line}");
            assert_eq!(serde_json::from_str::<FromPlugin>(&line).unwrap(), msg);
        }

        // Defaults for optional fields on the wire.
        let minimal: FromPlugin = serde_json::from_str(r#"{"type":"previewresult","id":9}"#).unwrap();
        assert_eq!(
            minimal,
            FromPlugin::PreviewResult {
                id: 9,
                title: String::new(),
                body: String::new(),
                properties: Vec::new(),
                truncated: false,
                error: String::new(),
            }
        );
        let minimal: ToPlugin = serde_json::from_str(r#"{"type":"preview","id":9,"path":"/a"}"#).unwrap();
        assert_eq!(minimal, ToPlugin::Preview { id: 9, path: "/a".into(), max_bytes: 0 });
        let minimal: ToPlugin =
            serde_json::from_str(r#"{"type":"vfsupload","id":9,"local_src":"/a","remote_dir":"/r","name":"a"}"#).unwrap();
        assert_eq!(
            minimal,
            ToPlugin::VfsUpload {
                id: 9,
                local_src: "/a".into(),
                remote_dir: "/r".into(),
                name: "a".into(),
                overwrite: false,
            }
        );
    }
}

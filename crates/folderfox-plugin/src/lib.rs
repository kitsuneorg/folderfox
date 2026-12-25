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
pub const HOST_FEATURES: &[&str] = &["search", "jobs", "forms"];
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
    /// Forward-compatibility fallback for capabilities added in newer versions.
    #[serde(other)]
    Unknown,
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
        Ok(m)
    }

    pub fn program_file(&self) -> String {
        format!("{}{}", self.program, std::env::consts::EXE_SUFFIX)
    }
}

/// Ids name folders and settings: "a-z0-9-" only.
pub fn valid_id(id: &str) -> bool {
    (2..=40).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
        // Names of devices on Windows.
        && !matches!(id, "con" | "prn" | "aux" | "nul")
        && !(id.len() == 4 && (id.starts_with("com") || id.starts_with("lpt")) && id.ends_with(|c: char| c.is_ascii_digit()))
}

/// A file name that stays in its folder on every system.
pub fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && !name.ends_with('.')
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
        assert_eq!(m.permissions, vec![Permission::Network, Permission::Unknown, Permission::Unknown]);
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
                assert_eq!(features, vec!["search", "jobs", "forms"]);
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
}

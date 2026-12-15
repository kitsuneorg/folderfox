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
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let m: Manifest = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if !valid_id(&m.id) {
            return Err(format!("bad id: {}", m.id));
        }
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
/// not understood are skipped, so a newer FolderFox can say more.
pub fn receive(mut each: impl FnMut(ToPlugin)) {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if let Ok(msg) = serde_json::from_str(&line) {
            each(msg);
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
}

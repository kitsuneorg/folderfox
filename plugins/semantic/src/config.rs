//! Plugin settings and bilingual message helper.

use std::collections::BTreeSet;
use std::path::PathBuf;

use folderfox_plugin::Values;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Auto,
    Cpu,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub lang: String,
    pub data: PathBuf,
    pub ffmpeg: Option<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub exclude: BTreeSet<String>,
    pub include_media: bool,
    pub device: Device,
    pub threads: Option<usize>,
}

impl Config {
    pub fn from_hello(lang: String, data: PathBuf, ffmpeg: Option<PathBuf>, settings: &Values) -> Self {
        let mut cfg = Self {
            lang,
            data,
            ffmpeg,
            folders: Vec::new(),
            exclude: default_excludes(),
            include_media: true,
            device: Device::Auto,
            threads: None,
        };
        cfg.apply(settings);
        cfg
    }

    pub fn apply(&mut self, settings: &Values) {
        if let Some(raw) = settings.get("folders") {
            self.folders = raw
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .collect();
        }
        if let Some(raw) = settings.get("exclude") {
            let parsed: BTreeSet<String> = raw
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_lowercase())
                .collect();
            self.exclude = if parsed.is_empty() { default_excludes() } else { parsed };
        }
        if let Some(raw) = settings.get("include_media") {
            self.include_media = raw == "1" || raw.eq_ignore_ascii_case("true");
        }
        if let Some(raw) = settings.get("device") {
            self.device = if raw == "cpu" { Device::Cpu } else { Device::Auto };
        }
        if let Some(raw) = settings.get("threads") {
            self.threads = raw.parse::<usize>().ok().filter(|&n| (1..=64).contains(&n));
        }
    }

    pub fn is_ru(&self) -> bool {
        self.lang.starts_with("ru")
    }

    pub fn t<'a>(&self, en: &'a str, ru: &'a str) -> &'a str {
        if self.is_ru() { ru } else { en }
    }

    pub fn models_dir(&self) -> PathBuf {
        self.data.join("models")
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.data.join("runtime")
    }

    pub fn index_path(&self) -> PathBuf {
        self.data.join("index.bin")
    }

    pub fn extra_folders_path(&self) -> PathBuf {
        self.data.join("extra_folders.json")
    }
}

fn default_excludes() -> BTreeSet<String> {
    ["node_modules", "target", ".git", "build", "dist", "__pycache__", ".venv"]
        .into_iter()
        .map(String::from)
        .collect()
}

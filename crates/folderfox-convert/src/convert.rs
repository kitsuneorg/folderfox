//! "Convert to" for the file context menu: documents, spreadsheets and
//! images through `convert_craft` (storytold craft-libs), audio and video
//! through an installed ffmpeg. Results go next to the source under a free
//! name; nothing is ever overwritten.

use std::io::{BufRead as _, BufReader};
use std::sync::atomic::AtomicU64;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::i18n::{tr, trf};

/// ffmpeg options, part of `general.json` (`"convert": {...}`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ConvertConfig {
    /// Path to ffmpeg; empty = look it up in PATH.
    pub ffmpeg: String,
    /// x264/x265 CRF: 18 high quality ... 28 small files.
    pub video_crf: u8,
    /// Largest output height in pixels; 0 = keep the source size.
    pub max_height: u32,
    /// Audio bitrate for lossy audio, kbit/s.
    pub audio_kbps: u32,
    /// GIF width in pixels and frame rate.
    pub gif_width: u32,
    pub gif_fps: u32,
    /// Last choices of the "Convert…" dialog.
    pub advanced: Advanced,
    /// The same for pictures.
    pub photo: Photo,
}

impl Default for ConvertConfig {
    fn default() -> Self {
        Self {
            ffmpeg: String::new(),
            video_crf: 23,
            max_height: 0,
            audio_kbps: 192,
            gif_width: 480,
            gif_fps: 12,
            advanced: Advanced::default(),
            photo: Photo::default(),
        }
    }
}

/// The "Convert…" dialog: every ffmpeg choice spelled out. Codec names are
/// our own keys (`h264`, `aac`, ...), mapped to encoders in `advanced_args`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Advanced {
    pub container: String,
    pub vcodec: String,
    /// CRF on the x264 scale (0..51); other encoders get it shifted.
    pub crf: u8,
    /// "fast" | "medium" | "slow".
    pub speed: String,
    /// Largest output height; 0 = source.
    pub height: u32,
    /// Output frame rate; 0 = source.
    pub fps: u32,
    pub acodec: String,
    pub abitrate: u32,
    /// Hz; 0 = source.
    pub sample_rate: u32,
    /// 0 = source, 1 = mono, 2 = stereo.
    pub channels: u8,
    /// Keep subtitle streams (MKV only; MP4/WebM cannot take bitmap ones).
    pub keep_subs: bool,
    /// Trim, `[[h:]m:]s[.frac]`; empty = from the start / to the end.
    pub start: String,
    pub end: String,
}

impl Default for Advanced {
    fn default() -> Self {
        Self {
            container: "mp4".into(),
            vcodec: "h264".into(),
            crf: 23,
            speed: "medium".into(),
            height: 0,
            fps: 0,
            acodec: "aac".into(),
            abitrate: 192,
            sample_rate: 0,
            channels: 0,
            keep_subs: false,
            start: String::new(),
            end: String::new(),
        }
    }
}

/// The "Convert…" dialog for pictures.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Photo {
    /// One of `PHOTO_FORMATS`.
    pub format: String,
    /// Quality of the lossy formats, 1..=100.
    pub quality: u8,
    /// WebP and JPEG XL: every pixel as it was.
    pub lossless: bool,
    /// PNG: "fast" | "medium" | "best"; the picture is the same.
    pub packing: String,
    /// Longest side in pixels; 0 = as it is. Never made larger.
    pub side: u32,
    /// Clockwise: 0, 90, 180 or 270.
    pub turn: u16,
    pub gray: bool,
    /// Behind transparent parts in a JPEG.
    pub black: bool,
    /// Keep date, camera and place (EXIF).
    pub exif: bool,
}

impl Default for Photo {
    fn default() -> Self {
        Self {
            format: "jpg".into(),
            quality: 85,
            lossless: false,
            packing: "medium".into(),
            side: 0,
            turn: 0,
            gray: false,
            black: false,
            exif: false,
        }
    }
}

pub const PHOTO_FORMATS: &[&str] = &["jpg", "png", "webp", "avif", "jxl", "tiff", "bmp", "ico"];

impl Photo {
    /// A settings file can hold anything.
    pub fn normalize(&mut self) {
        if !PHOTO_FORMATS.contains(&self.format.as_str()) {
            self.format = "jpg".into();
        }
        self.quality = self.quality.clamp(1, 100);
    }

    /// EXIF has a place in these formats.
    pub fn takes_exif(&self) -> bool {
        matches!(self.format.as_str(), "jpg" | "png" | "webp" | "avif" | "jxl")
    }
}

pub const VIDEO_CONTAINERS: &[&str] = &["mp4", "mkv", "webm", "mov", "gif"];
pub const AUDIO_CONTAINERS: &[&str] = &["mp3", "m4a", "opus", "ogg", "flac", "wav"];

/// Video codecs a container takes; empty = no video stream (audio, GIF).
pub fn vcodecs_for(container: &str) -> &'static [&'static str] {
    match container {
        "mp4" => &["h264", "h265", "av1", "copy"],
        "mkv" => &["h264", "h265", "vp9", "av1", "copy"],
        "webm" => &["vp9", "av1"],
        "mov" => &["h264", "h265", "copy"],
        _ => &[],
    }
}

/// Audio codecs a container takes; "none" drops the sound.
pub fn acodecs_for(container: &str) -> &'static [&'static str] {
    match container {
        "mp4" => &["aac", "mp3", "copy", "none"],
        "mkv" => &["aac", "opus", "mp3", "flac", "copy", "none"],
        "webm" => &["opus", "vorbis", "none"],
        "mov" => &["aac", "copy", "none"],
        "mp3" => &["mp3"],
        "m4a" => &["aac"],
        "opus" => &["opus"],
        "ogg" => &["vorbis", "opus"],
        "flac" => &["flac"],
        "wav" => &["pcm"],
        _ => &[],
    }
}

/// Codecs whose size is set by a bitrate.
pub fn acodec_has_bitrate(c: &str) -> bool {
    matches!(c, "aac" | "opus" | "mp3" | "vorbis")
}

pub fn codec_label(c: &str) -> String {
    match c {
        "h264" => "H.264".into(),
        "h265" => "H.265 (HEVC)".into(),
        "vp9" => "VP9".into(),
        "av1" => "AV1".into(),
        "aac" => "AAC".into(),
        "opus" => "Opus".into(),
        "mp3" => "MP3".into(),
        "vorbis" => "Vorbis".into(),
        "flac" => "FLAC".into(),
        "pcm" => "PCM".into(),
        "copy" => tr("Без перекодирования").to_string(),
        "none" => tr("Без звука").to_string(),
        other => other.to_uppercase(),
    }
}

impl Advanced {
    /// Makes the choices consistent: a container the source can have, codecs
    /// that container takes.
    pub fn normalize(&mut self, video_source: bool) {
        let known = |c: &str| AUDIO_CONTAINERS.contains(&c) || (video_source && VIDEO_CONTAINERS.contains(&c));
        if !known(&self.container) {
            self.container = if video_source { "mp4" } else { "mp3" }.into();
        }
        let v = vcodecs_for(&self.container);
        if !v.is_empty() && !v.contains(&self.vcodec.as_str()) {
            self.vcodec = v[0].into();
        }
        let a = acodecs_for(&self.container);
        if !a.is_empty() && !a.contains(&self.acodec.as_str()) {
            self.acodec = a[0].into();
        }
        // An audio-only source has no stream to copy as video.
        if !video_source && self.acodec == "copy" {
            self.acodec = a.first().copied().unwrap_or("aac").into();
        }
    }
}

/// `[[h:]m:]s[.frac]` → milliseconds; empty → None.
pub fn parse_time(s: &str) -> Result<Option<u64>, String> {
    let s = s.trim().replace(',', ".");
    if s.is_empty() {
        return Ok(None);
    }
    let bad = || trf("Неверное время: {}", &[&s]);
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() > 3 {
        return Err(bad());
    }
    let mut ms: f64 = 0.;
    for (i, p) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        let v: f64 = if last { p.parse().map_err(|_| bad())? } else { p.parse::<u32>().map_err(|_| bad())? as f64 };
        if !v.is_finite() || v < 0. || (!last && i > 0 && v >= 60.) || (last && parts.len() > 1 && v >= 60.) {
            return Err(bad());
        }
        ms = ms * 60. + v;
    }
    Ok(Some((ms * 1000.).round() as u64))
}

fn secs(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

/// What one advanced run needs: options before `-i` (seeking), options
/// between input and output, the output extension and the expected output
/// length for the progress bar (when trimmed).
#[derive(Clone, Debug, PartialEq)]
pub struct Recipe {
    pub ext: String,
    pub pre: Vec<String>,
    pub args: Vec<String>,
    pub length_ms: Option<u64>,
}

pub fn advanced_args(a: &Advanced, cfg: &ConvertConfig) -> Result<Recipe, String> {
    let start = parse_time(&a.start)?;
    let end = parse_time(&a.end)?;
    let mut pre = Vec::new();
    let mut args: Vec<String> = Vec::new();
    let push = |args: &mut Vec<String>, items: &[&str]| args.extend(items.iter().map(|s| s.to_string()));
    let mut length_ms = None;
    if let Some(st) = start {
        pre.extend(["-ss".to_string(), secs(st)]);
    }
    match (start, end) {
        (Some(st), Some(en)) if en <= st => return Err(tr("Конец обрезки раньше начала").to_string()),
        (st, Some(en)) => {
            let len = en - st.unwrap_or(0);
            push(&mut args, &["-t", &secs(len)]);
            length_ms = Some(len);
        }
        _ => {}
    }
    let container = a.container.as_str();
    let crf = a.crf.min(51);
    let gif = container == "gif";
    let video = !gif && !vcodecs_for(container).is_empty();
    if gif {
        let fps = if a.fps > 0 { a.fps } else { cfg.gif_fps }.clamp(1, 50);
        let vf = format!(
            "fps={fps},scale={}:-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
            cfg.gif_width.clamp(64, 1920)
        );
        push(&mut args, &["-vf", &vf, "-an", "-sn", "-loop", "0"]);
        return Ok(Recipe { ext: "gif".into(), pre, args, length_ms });
    }
    if video {
        let x26 = match a.speed.as_str() {
            "fast" => "veryfast",
            "slow" => "slow",
            _ => "medium",
        };
        match a.vcodec.as_str() {
            "copy" => push(&mut args, &["-c:v", "copy"]),
            "h265" => {
                push(&mut args, &["-c:v", "libx265", "-preset", x26, "-crf", &crf.to_string(), "-pix_fmt", "yuv420p"]);
                if matches!(container, "mp4" | "mov") {
                    push(&mut args, &["-tag:v", "hvc1"]);
                }
            }
            "vp9" => {
                let cpu = match a.speed.as_str() {
                    "fast" => "4",
                    "slow" => "1",
                    _ => "2",
                };
                let q = (u32::from(crf) + 10).min(63).to_string();
                push(&mut args, &["-c:v", "libvpx-vp9", "-crf", &q, "-b:v", "0", "-row-mt", "1", "-deadline", "good", "-cpu-used", cpu]);
            }
            "av1" => {
                let preset = match a.speed.as_str() {
                    "fast" => "10",
                    "slow" => "5",
                    _ => "8",
                };
                let q = (u32::from(crf) + 12).min(63).to_string();
                push(&mut args, &["-c:v", "libsvtav1", "-preset", preset, "-crf", &q, "-pix_fmt", "yuv420p"]);
            }
            _ => push(&mut args, &["-c:v", "libx264", "-preset", x26, "-crf", &crf.to_string(), "-pix_fmt", "yuv420p"]),
        }
        if a.vcodec != "copy" {
            let mut vf: Vec<String> = Vec::new();
            if a.height > 0 {
                vf.push(format!("scale=-2:'min({},ih)'", a.height.min(8640)));
            }
            if a.fps > 0 {
                vf.push(format!("fps={}", a.fps.min(240)));
            }
            if !vf.is_empty() {
                push(&mut args, &["-vf", &vf.join(",")]);
            }
        }
    } else {
        push(&mut args, &["-vn"]);
    }
    let abr = format!("{}k", a.abitrate.clamp(32, 512));
    match a.acodec.as_str() {
        "none" => push(&mut args, &["-an"]),
        "copy" => push(&mut args, &["-c:a", "copy"]),
        c => {
            let enc = match c {
                "opus" => "libopus",
                "mp3" => "libmp3lame",
                "vorbis" => "libvorbis",
                "flac" => "flac",
                "pcm" => "pcm_s16le",
                _ => "aac",
            };
            push(&mut args, &["-c:a", enc]);
            if acodec_has_bitrate(c) {
                push(&mut args, &["-b:a", &abr]);
            }
            if a.sample_rate > 0 {
                push(&mut args, &["-ar", &a.sample_rate.to_string()]);
            }
            if a.channels > 0 {
                push(&mut args, &["-ac", &a.channels.min(8).to_string()]);
            }
        }
    }
    if video {
        if a.keep_subs && container == "mkv" {
            // All streams (also extra audio tracks and subtitles); the codec
            // options above apply to every stream of their kind.
            push(&mut args, &["-map", "0", "-c:s", "copy"]);
        } else {
            push(&mut args, &["-sn"]);
        }
        if matches!(container, "mp4" | "mov") {
            push(&mut args, &["-movflags", "+faststart"]);
        }
    }
    Ok(Recipe { ext: container.to_string(), pre, args, length_ms })
}

/// One conversion job's work for every file.
#[derive(Clone, Debug)]
pub enum Plan {
    Craft { ext: &'static str },
    Photo(Photo),
    Ffmpeg(Recipe),
}

impl Plan {
    pub fn ext(&self) -> &str {
        match self {
            Plan::Craft { ext } => ext,
            Plan::Photo(o) => &o.format,
            Plan::Ffmpeg(r) => &r.ext,
        }
    }

    pub fn of_offer(o: &Offer, cfg: &ConvertConfig) -> Plan {
        match o.engine {
            Engine::Craft => Plan::Craft { ext: o.ext },
            Engine::Ffmpeg(p) => Plan::Ffmpeg(preset_recipe(p, o.ext, cfg)),
        }
    }
}

/// The preset menu entries as a `Recipe`.
pub fn preset_recipe(preset: Preset, ext: &str, cfg: &ConvertConfig) -> Recipe {
    Recipe { ext: ext.to_string(), pre: Vec::new(), args: preset_args(preset, cfg), length_ms: None }
}

/// The command line shown in the dialog (`<in>`/`<out>` for the files).
pub fn command_preview(r: &Recipe) -> String {
    let mut v = vec!["ffmpeg".to_string()];
    v.extend(r.pre.iter().cloned());
    v.extend(["-i".into(), "<in>".into()]);
    v.extend(r.args.iter().cloned());
    v.push(format!("<out>.{}", r.ext));
    v.join(" ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    Craft,
    Ffmpeg(Preset),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    H264,
    H265,
    Vp9,
    Remux,
    Gif,
    Mp3,
    Aac,
    Opus,
    Vorbis,
    Flac,
    Wav,
}

/// One "Convert to" entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub ext: &'static str,
    pub label: String,
    /// The result keeps less than the source (shown as a hint).
    pub lossy: bool,
    pub engine: Engine,
}

const VIDEO: &[&str] = &["mp4", "mkv", "webm", "mov", "avi", "m4v", "wmv", "flv", "ts", "mts", "m2ts", "mpg", "mpeg", "3gp"];
const AUDIO: &[&str] = &["mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "aac", "wma", "aiff", "aif", "alac", "ape"];

pub fn is_video(ext: &str) -> bool {
    VIDEO.contains(&ext)
}

pub fn ext_of(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

fn ffmpeg_offers(src_ext: &str) -> Vec<Offer> {
    let o = |ext: &'static str, label: &str, lossy: bool, p: Preset| Offer { ext, label: label.to_string(), lossy, engine: Engine::Ffmpeg(p) };
    let mut out = Vec::new();
    if VIDEO.contains(&src_ext) {
        out.push(o("mp4", "MP4 (H.264)", true, Preset::H264));
        out.push(o("mp4", "MP4 (H.265)", true, Preset::H265));
        out.push(o("webm", "WebM (VP9)", true, Preset::Vp9));
        if src_ext != "mkv" {
            out.push(o("mkv", tr("MKV (без перекодирования)"), false, Preset::Remux));
        }
        out.push(o("gif", "GIF", true, Preset::Gif));
        out.push(o("mp3", tr("MP3 (только звук)"), true, Preset::Mp3));
        out.push(o("m4a", tr("M4A (только звук)"), true, Preset::Aac));
    } else if AUDIO.contains(&src_ext) {
        out.push(o("mp3", "MP3", true, Preset::Mp3));
        out.push(o("m4a", "M4A (AAC)", true, Preset::Aac));
        out.push(o("opus", "Opus", true, Preset::Opus));
        out.push(o("ogg", "OGG (Vorbis)", true, Preset::Vorbis));
        out.push(o("flac", "FLAC", false, Preset::Flac));
        out.push(o("wav", "WAV", false, Preset::Wav));
    }
    out
}

/// Entries offered for a selection: those every file can take. Mixed kinds
/// (a video and a document) get none.
///
/// Callers pass files only (folders are filtered by the menu); this reads no
/// disk, so it is safe on the UI thread.
pub fn offers(paths: &[PathBuf], ffmpeg_found: bool) -> Vec<Offer> {
    let mut common: Option<Vec<Offer>> = None;
    for p in paths {
        let ext = ext_of(p);
        let mut mine: Vec<Offer> = crate::convert_craft::targets(&ext)
            .into_iter()
            .map(|t| Offer { ext: t.ext, label: t.label.to_string(), lossy: t.lossy, engine: Engine::Craft })
            .collect();
        if ffmpeg_found {
            mine.extend(ffmpeg_offers(&ext));
        }
        common = Some(match common {
            None => mine,
            Some(prev) => prev.into_iter().filter(|o| mine.contains(o)).collect(),
        });
    }
    common.unwrap_or_default()
}

/// `dir/stem.ext`, or `dir/stem (2).ext`... when taken.
pub fn free_target(src: &Path, ext: &str) -> PathBuf {
    free_target_in(src.parent().unwrap_or(Path::new(".")), src, ext)
}

fn is_same_file_name(dir: &Path, src: &Path, candidate: &Path) -> bool {
    if candidate == src {
        return true;
    }
    if cfg!(any(windows, target_os = "macos"))
        && let (Some(src_dir), Some(src_name), Some(cand_name)) =
            (src.parent(), src.file_name(), candidate.file_name())
    {
        let src_dir = if src_dir.as_os_str().is_empty() { Path::new(".") } else { src_dir };
        let dst_dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        if src_dir == dst_dir && src_name.to_string_lossy().eq_ignore_ascii_case(&cand_name.to_string_lossy()) {
            return true;
        }
    }
    false
}

/// Like `free_target`, in `dir`.
pub fn free_target_in(dir: &Path, src: &Path, ext: &str) -> PathBuf {
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let first = dir.join(format!("{stem}.{ext}"));
    if first.symlink_metadata().is_err() && !is_same_file_name(dir, src, &first) {
        return first;
    }
    (2..10_000)
        .map(|n| dir.join(format!("{stem} ({n}).{ext}")))
        .find(|p| p.symlink_metadata().is_err() && !is_same_file_name(dir, src, p))
        .unwrap_or_else(|| dir.join(format!("{stem} ({}).{ext}", std::process::id())))
}

/// True when `ffmpeg_offers` has anything for this extension.
pub fn wants_ffmpeg(ext: &str) -> bool {
    !ffmpeg_offers(ext).is_empty()
}

/// Arguments of the headless conversion CLI (`folderfox convert ...`).
#[derive(Clone, Debug, PartialEq)]
pub struct CliArgs {
    pub to: String,
    pub out: Option<PathBuf>,
    pub inputs: Vec<PathBuf>,
    pub help: bool,
}

const CLI_USAGE: &str = "Usage: folderfox convert --to <ext> [--out <dir>] <files...>

Options:
  -t, --to <ext>    Target format: file extension without dot (e.g. json, md, html, png)
  -o, --out <dir>   Output directory (default: next to each input file)
  -h, --help        Show this help
";

/// The headless CLI talks English only, like the other command-line modes.
fn cli_error(message: impl Into<String>) -> String {
    message.into()
}

fn normalize_cli_target(s: &str) -> Result<String, String> {
    let t = s.trim().trim_start_matches('.').to_ascii_lowercase();
    if t.is_empty() {
        return Err(cli_error("empty target format"));
    }
    if t.contains(['/', '\\']) || t.contains("..") {
        return Err(cli_error(format!("invalid target format: {s}")));
    }
    let t = match t.as_str() {
        "htm" => "html",
        "markdown" => "md",
        "tsv" => "csv",
        "jpeg" => "jpg",
        other => other,
    };
    Ok(t.to_string())
}

/// Parses `folderfox convert` arguments without touching the filesystem.
pub fn parse_cli_args<I, S>(args: I) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = S>,
    S: Into<std::ffi::OsString>,
{
    let mut it = args.into_iter().map(Into::into);
    let mut to: Option<String> = None;
    let mut out: Option<PathBuf> = None;
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut help = false;
    let mut only_paths = false;
    while let Some(arg) = it.next() {
        let text = arg.to_str().map(str::to_string);
        if !only_paths
            && let Some(s) = text.as_deref()
        {
            match s {
                "--help" | "-h" => {
                    help = true;
                    continue;
                }
                "--" => {
                    only_paths = true;
                    continue;
                }
                "--to" | "-t" => {
                    let v = it.next().ok_or_else(|| cli_error("missing value for --to"))?;
                    let v = v.to_str().ok_or_else(|| cli_error("target format is not valid UTF-8"))?;
                    to = Some(normalize_cli_target(v)?);
                    continue;
                }
                "--out" | "-o" => {
                    let v = it.next().ok_or_else(|| cli_error("missing value for --out"))?;
                    if v.is_empty() {
                        return Err(cli_error("empty --out directory"));
                    }
                    out = Some(PathBuf::from(v));
                    continue;
                }
                _ if s.starts_with("--to=") => {
                    to = Some(normalize_cli_target(&s[5..])?);
                    continue;
                }
                _ if s.starts_with("--out=") => {
                    let dir = &s[6..];
                    if dir.is_empty() {
                        return Err(cli_error("empty --out directory"));
                    }
                    out = Some(PathBuf::from(dir));
                    continue;
                }
                _ if s.starts_with('-') && s != "-" => return Err(cli_error(format!("unknown option: {s}"))),
                _ => {}
            }
        }
        inputs.push(PathBuf::from(arg));
    }
    if help {
        return Ok(CliArgs { to: String::new(), out, inputs, help: true });
    }
    let to = to.ok_or_else(|| cli_error("missing required --to <ext>"))?;
    if inputs.is_empty() {
        return Err(cli_error("no input files"));
    }
    Ok(CliArgs { to, out, inputs, help })
}

/// Runs one headless conversion and returns the destination path.
fn convert_cli_one(
    src: &Path,
    args: &CliArgs,
    cfg: &ConvertConfig,
    ffmpeg_cache: &mut Option<Option<PathBuf>>,
    cancel: &AtomicBool,
) -> Result<PathBuf, String> {
    let out_dir = match &args.out {
        Some(d) => d.clone(),
        None => src.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf(),
    };
    if let Some(d) = &args.out {
        std::fs::create_dir_all(d).map_err(|e| cli_error(format!("cannot create output directory {}: {e}", d.display())))?;
        if !d.is_dir() {
            return Err(cli_error(format!("output path is not a directory: {}", d.display())));
        }
    }
    let src_ext = ext_of(src);
    let target = args.to.as_str();
    if crate::convert_craft::targets(&src_ext).iter().any(|t| t.ext == target) {
        let dst = free_target_in(&out_dir, src, target);
        crate::convert_craft::convert(src, &dst, cancel)?;
        return Ok(dst);
    }
    let ffmpeg = ffmpeg_cache.get_or_insert_with(|| ffmpeg_path(cfg)).clone();
    if let Some(ffmpeg) = ffmpeg {
        let path = src.to_path_buf();
        let offers = offers(std::slice::from_ref(&path), true);
        if let Some(offer) = offers.iter().find(|o| o.ext == target)
            && let Plan::Ffmpeg(recipe) = Plan::of_offer(offer, cfg)
        {
            let dst = free_target_in(&out_dir, src, target);
            run_ffmpeg(&ffmpeg, src, &dst, &recipe, cancel, |_| {})?;
            return Ok(dst);
        }
    }
    Err(cli_error(format!("conversion from \"{src_ext}\" to \"{target}\" is not supported")))
}

/// Headless CLI entry point (`folderfox convert --to <ext> [--out <dir>] <files...>`).
/// Prints each produced path to stdout and errors to stderr; returns the process exit code.
pub fn run_cli<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<std::ffi::OsString>,
{
    let parsed = match parse_cli_args(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("folderfox convert: {e}");
            eprintln!("{}", CLI_USAGE.trim_end());
            return 2;
        }
    };
    if parsed.help {
        print!("{CLI_USAGE}");
        return 0;
    }
    let cancel = AtomicBool::new(false);
    let cfg = ConvertConfig::default();
    let mut ffmpeg_cache: Option<Option<PathBuf>> = None;
    let mut failures = 0u32;
    for src in &parsed.inputs {
        match convert_cli_one(src, &parsed, &cfg, &mut ffmpeg_cache, &cancel) {
            Ok(dst) => println!("{}", dst.display()),
            Err(e) => {
                eprintln!("folderfox convert: {}: {e}", src.display());
                failures += 1;
            }
        }
    }
    if failures == 0 { 0 } else { 1 }
}

/// How long a lookup result is trusted (PATH entries can be slow network
/// drives on Windows, so the menu and settings must not stat them per frame).
const LOOKUP_TTL: Duration = Duration::from_secs(30);

static FFMPEG: Mutex<Option<(String, Instant, Option<PathBuf>)>> = Mutex::new(None);

/// One was downloaded or removed.
pub fn forget_ffmpeg() {
    *FFMPEG.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The ffmpeg to run: the configured path, else one found in PATH. Cached
/// per configured value for `LOOKUP_TTL`.
pub fn ffmpeg_path(cfg: &ConvertConfig) -> Option<PathBuf> {
    let key = cfg.ffmpeg.trim().to_string();
    let cache = &FFMPEG;
    if let Ok(g) = cache.lock()
        && let Some((k, at, found)) = g.as_ref()
        && *k == key
        && at.elapsed() < LOOKUP_TTL
    {
        return found.clone();
    }
    let found = lookup_ffmpeg(&key);
    if let Ok(mut g) = cache.lock() {
        *g = Some((key, Instant::now(), found.clone()));
    }
    found
}

fn lookup_ffmpeg(set: &str) -> Option<PathBuf> {
    if !set.is_empty() {
        let p = PathBuf::from(set);
        return p.is_file().then_some(p);
    }
    crate::util::find_executable("ffmpeg")
}

/// ffmpeg arguments between the input and the output file.
fn preset_args(p: Preset, cfg: &ConvertConfig) -> Vec<String> {
    let crf = cfg.video_crf.min(51);
    let abr = format!("{}k", cfg.audio_kbps.clamp(32, 512));
    let scale = (cfg.max_height > 0).then(|| format!("scale=-2:'min({},ih)'", cfg.max_height));
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));
    match p {
        Preset::H264 | Preset::H265 => {
            let codec = if p == Preset::H264 { "libx264" } else { "libx265" };
            push(&["-c:v", codec, "-preset", "medium", "-crf", &crf.to_string(), "-pix_fmt", "yuv420p"]);
            if p == Preset::H265 {
                push(&["-tag:v", "hvc1"]);
            }
            // -sn: bitmap subtitles (PGS) cannot go into MP4 and fail the run.
            push(&["-c:a", "aac", "-b:a", &abr, "-sn", "-movflags", "+faststart"]);
            if let Some(s) = &scale {
                push(&["-vf", s]);
            }
        }
        Preset::Vp9 => {
            // VP9's CRF scale runs higher than x264's for a similar size.
            let vp9 = (u32::from(crf) + 10).min(63).to_string();
            push(&["-c:v", "libvpx-vp9", "-crf", &vp9, "-b:v", "0", "-row-mt", "1", "-c:a", "libopus", "-b:a", &abr, "-sn"]);
            if let Some(s) = &scale {
                push(&["-vf", s]);
            }
        }
        Preset::Remux => push(&["-map", "0", "-c", "copy"]),
        Preset::Gif => {
            let vf = format!(
                "fps={},scale={}:-1:flags=lanczos,split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
                cfg.gif_fps.clamp(1, 50),
                cfg.gif_width.clamp(64, 1920)
            );
            push(&["-vf", &vf, "-an", "-sn", "-loop", "0"]);
        }
        Preset::Mp3 => push(&["-vn", "-c:a", "libmp3lame", "-b:a", &abr]),
        Preset::Aac => push(&["-vn", "-c:a", "aac", "-b:a", &abr]),
        Preset::Opus => push(&["-vn", "-c:a", "libopus", "-b:a", &abr]),
        Preset::Vorbis => push(&["-vn", "-c:a", "libvorbis", "-q:a", "6"]),
        Preset::Flac => push(&["-vn", "-c:a", "flac"]),
        Preset::Wav => push(&["-vn", "-c:a", "pcm_s16le"]),
    }
    a
}

/// "Duration: 00:01:23.45," in ffmpeg's banner → milliseconds.
fn parse_duration(line: &str) -> Option<u64> {
    let rest = line.trim_start().strip_prefix("Duration:")?.trim();
    let t = rest.split(',').next()?.trim();
    let mut parts = t.split(':');
    let (h, m, s) = (parts.next()?.parse::<u64>().ok()?, parts.next()?.parse::<u64>().ok()?, parts.next()?.parse::<f64>().ok()?);
    Some(h * 3_600_000 + m * 60_000 + (s * 1000.) as u64)
}

/// Runs ffmpeg for one file; `progress` gets 0..=100 while it works.
pub fn run_ffmpeg(
    ffmpeg: &Path,
    src: &Path,
    dst: &Path,
    recipe: &Recipe,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u32),
) -> Result<(), String> {
    if dst.symlink_metadata().is_ok() {
        return Err(tr("Файл с таким именем уже есть").to_string());
    }
    let ext = dst.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    // ffmpeg picks the container by extension, so the output keeps it. It
    // writes into a freshly created private directory next to dst (same
    // filesystem for the final rename), so it cannot follow a planted symlink.
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = dst.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let tmp_dir = {
        let mut chosen = None;
        for _ in 0..1000 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let cand = parent.join(format!(".folderfox-conv-{}-{seq}", std::process::id()));
            match std::fs::create_dir(&cand) {
                Ok(()) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt as _;
                        let _ = std::fs::set_permissions(&cand, std::fs::Permissions::from_mode(0o700));
                    }
                    chosen = Some(cand);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        chosen.ok_or_else(|| tr("Не удалось запустить ffmpeg").to_string())?
    };
    let tmp_name = if ext.is_empty() { "out".to_string() } else { format!("out.{ext}") };
    let tmp = tmp_dir.join(tmp_name);
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-nostdin", "-y"])
        .args(&recipe.pre)
        .arg("-i")
        .arg(src)
        .args(&recipe.args)
        .args(["-progress", "pipe:1", "-nostats"])
        .arg(&tmp)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        format!("{}: {e}", tr("Не удалось запустить ffmpeg"))
    })?;
    // A trimmed run knows its length up front; otherwise the banner tells.
    let duration = std::sync::Arc::new(AtomicU64::new(recipe.length_ms.unwrap_or(0)));
    let fixed_length = recipe.length_ms.is_some();
    let stderr = child.stderr.take();
    let dur = duration.clone();
    // The banner (duration) and the error text arrive on stderr. Tags are
    // printed raw (often not UTF-8), so read bytes, decode lossily and drain
    // to EOF: a reader that stops would let ffmpeg block on a full pipe.
    let err_reader = std::thread::spawn(move || {
        let mut tail: Vec<String> = Vec::new();
        if let Some(e) = stderr {
            for raw in BufReader::new(e).split(b'\n') {
                let Ok(raw) = raw else { break };
                let line = String::from_utf8_lossy(&raw).trim_end().to_string();
                if let Some(ms) = parse_duration(&line).filter(|_| !fixed_length) {
                    dur.store(ms, Ordering::Relaxed);
                }
                tail.push(line);
                if tail.len() > 8 {
                    tail.remove(0);
                }
            }
        }
        tail
    });
    // Progress lines go through a channel so cancel is checked on a timer,
    // also while ffmpeg prints nothing (probing a slow share, stalled muxer).
    let (tx, rx) = std::sync::mpsc::channel::<u64>();
    let out_reader = child.stdout.take().map(|out| {
        std::thread::spawn(move || {
            for raw in BufReader::new(out).split(b'\n') {
                let Ok(raw) = raw else { break };
                let line = String::from_utf8_lossy(&raw);
                if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<u64>().ok())
                    && tx.send(us).is_err()
                {
                    break;
                }
            }
        })
    });
    let mut cancelled = false;
    let status = loop {
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(us) => {
                let total = duration.load(Ordering::Relaxed);
                if total > 0 {
                    progress(((us / 1000) * 100 / total).min(99) as u32);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break child.wait(),
        }
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            let _ = child.kill();
            break child.wait();
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {}
            Err(e) => break Err(e),
        }
    };
    if let Some(t) = out_reader {
        let _ = t.join();
    }
    let tail = err_reader.join().unwrap_or_default();
    let fail = |msg: String| {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        Err(msg)
    };
    if cancelled || cancel.load(Ordering::Relaxed) {
        return fail(tr("отменено").to_string());
    }
    match status {
        Ok(s) if s.success() => {}
        _ => {
            let why = tail.iter().rev().find(|l| !l.trim().is_empty()).cloned().unwrap_or_default();
            return fail(format!("{}: {why}", tr("ffmpeg завершился с ошибкой")));
        }
    }
    // Never replaces a file that appeared meanwhile.
    if let Err(e) = folderfox_core::fsmove::rename_no_replace(&tmp, dst) {
        return fail(if e.kind() == std::io::ErrorKind::AlreadyExists {
            tr("Файл с таким именем уже есть").to_string()
        } else {
            e.to_string()
        });
    }
    let _ = std::fs::remove_dir_all(&tmp_dir);
    progress(100);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_parse() {
        assert_eq!(parse_time(""), Ok(None));
        assert_eq!(parse_time("90"), Ok(Some(90_000)));
        assert_eq!(parse_time("1:30"), Ok(Some(90_000)));
        assert_eq!(parse_time("01:02:03,5"), Ok(Some(3_723_500)));
        assert!(parse_time("1:75").is_err());
        assert!(parse_time("abc").is_err());
        assert!(parse_time("1:2:3:4").is_err());
    }

    #[test]
    fn advanced_trim_and_codecs() {
        let cfg = ConvertConfig::default();
        let a = Advanced { start: "10".into(), end: "1:00".into(), height: 720, fps: 30, ..Advanced::default() };
        let r = advanced_args(&a, &cfg).unwrap();
        assert_eq!(r.pre, ["-ss", "10.000"]);
        assert_eq!(r.length_ms, Some(50_000));
        let line = r.args.join(" ");
        assert!(line.contains("-t 50.000") && line.contains("libx264") && line.contains("scale=-2:'min(720,ih)',fps=30"));
        assert!(line.contains("-sn") && line.contains("+faststart"));
        let bad = Advanced { start: "20".into(), end: "10".into(), ..Advanced::default() };
        assert!(advanced_args(&bad, &cfg).is_err());
        let copy = Advanced { container: "mkv".into(), vcodec: "copy".into(), acodec: "copy".into(), keep_subs: true, height: 720, ..Advanced::default() };
        let line = advanced_args(&copy, &cfg).unwrap().args.join(" ");
        assert_eq!(line, "-c:v copy -c:a copy -map 0 -c:s copy");
        let audio = Advanced { container: "flac".into(), acodec: "flac".into(), channels: 1, ..Advanced::default() };
        assert_eq!(advanced_args(&audio, &cfg).unwrap().args.join(" "), "-vn -c:a flac -ac 1");
    }

    #[test]
    fn normalize_fixes_codecs() {
        let mut a = Advanced { container: "webm".into(), vcodec: "h264".into(), acodec: "aac".into(), ..Advanced::default() };
        a.normalize(true);
        assert_eq!((a.vcodec.as_str(), a.acodec.as_str()), ("vp9", "opus"));
        let mut b = Advanced::default();
        b.normalize(false);
        assert_eq!(b.container, "mp3");
        assert_eq!(b.acodec, "mp3");
    }

    #[test]
    fn duration_parses() {
        assert_eq!(parse_duration("  Duration: 00:01:23.45, start: 0.000000, bitrate: 128 kb/s"), Some(83_450));
        assert_eq!(parse_duration("Duration: N/A, bitrate: N/A"), None);
        assert_eq!(parse_duration("Stream #0:0"), None);
    }

    #[test]
    fn ffmpeg_offers_by_kind() {
        let v: Vec<_> = ffmpeg_offers("mkv").iter().map(|o| o.ext).collect();
        assert!(v.contains(&"mp4") && v.contains(&"gif") && !v.contains(&"mkv"));
        let mp4: Vec<_> = ffmpeg_offers("mp4").iter().map(|o| o.ext).collect();
        assert!(mp4.contains(&"mp4") && mp4.contains(&"webm"));
        let a: Vec<_> = ffmpeg_offers("mp3").iter().map(|o| o.ext).collect();
        assert!(a.contains(&"flac") && a.contains(&"mp3"));
        assert!(ffmpeg_offers("txt").is_empty());
    }

    #[test]
    fn same_format_free_target_never_matches_source() {
        let dir = fresh_dir("same-fmt");
        let missing = dir.join("song.mp3");
        // Even if the source does not exist on disk yet, never return the same path.
        assert_eq!(free_target(&missing, "mp3"), dir.join("song (2).mp3"));
        std::fs::write(&missing, b"x").unwrap();
        assert_eq!(free_target(&missing, "mp3"), dir.join("song (2).mp3"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn preset_args_follow_config() {
        let cfg = ConvertConfig { max_height: 720, video_crf: 20, ..Default::default() };
        let a = preset_args(Preset::H264, &cfg).join(" ");
        assert!(a.contains("-crf 20") && a.contains("min(720,ih)"));
        let gif = preset_args(Preset::Gif, &cfg).join(" ");
        assert!(gif.contains("fps=12") && gif.contains("scale=480"));
        assert!(!preset_args(Preset::Mp3, &cfg).join(" ").contains("-crf"));
    }

    #[test]
    fn free_target_skips_taken_names() {
        let dir = std::env::temp_dir().join(format!("folderfox-convert-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("clip.mkv");
        std::fs::write(&src, b"x").unwrap();
        assert_eq!(free_target(&src, "mp4"), dir.join("clip.mp4"));
        std::fs::write(dir.join("clip.mp4"), b"x").unwrap();
        assert_eq!(free_target(&src, "mp4"), dir.join("clip (2).mp4"));
        assert_eq!(free_target(&src, "mkv"), dir.join("clip (2).mkv"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fresh_dir(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("folderfox-convert-cli-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_cli_args_works() {
        let a = parse_cli_args(["--to", ".JSON", "--out", "out", "a.csv", "b.csv"]).unwrap();
        assert_eq!(a.to, "json");
        assert_eq!(a.out.as_deref(), Some(Path::new("out")));
        assert_eq!(a.inputs, [PathBuf::from("a.csv"), PathBuf::from("b.csv")]);
        assert!(!a.help);
        let b = parse_cli_args(["-t", "Markdown", "-o", "dest", "x.md"]).unwrap();
        assert_eq!(b.to, "md");
        assert_eq!(b.out.as_deref(), Some(Path::new("dest")));
        assert_eq!(b.inputs, [PathBuf::from("x.md")]);
        let c = parse_cli_args(["--to=html", "--out=dir", "--", "-odd.md"]).unwrap();
        assert_eq!(c.to, "html");
        assert_eq!(c.out.as_deref(), Some(Path::new("dir")));
        assert_eq!(c.inputs, [PathBuf::from("-odd.md")]);
        let help = parse_cli_args(["--help"]).unwrap();
        assert!(help.help);
        assert!(parse_cli_args(["-h"]).unwrap().help);
        assert!(parse_cli_args(["a.csv"]).is_err());
        assert!(parse_cli_args(["--to", "json"]).is_err());
        assert!(parse_cli_args(["--to"]).is_err());
        assert!(parse_cli_args(["--to", "json", "--out"]).is_err());
        assert!(parse_cli_args(["--to", "json", "--bogus", "a.csv"]).is_err());
        assert!(parse_cli_args(["--to", ".", "a.csv"]).is_err());
    }

    #[test]
    fn cli_converts_and_avoids_collisions() {
        crate::init_hooks();
        let dir = fresh_dir("run");
        let csv = dir.join("data.csv");
        std::fs::write(&csv, "name,qty\napple,3\nbanana,2.5\n").unwrap();
        let out = dir.join("out");
        let out_s = out.to_str().unwrap();
        let csv_s = csv.to_str().unwrap();
        assert_eq!(run_cli(["--to", "json", "--out", out_s, csv_s]), 0);
        let json = out.join("data.json");
        assert!(json.is_file());
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(v[0]["name"], "apple");
        assert_eq!(v[0]["qty"], 3);
        assert_eq!(v[1]["qty"], 2.5);
        // Running again never overwrites the first result.
        assert_eq!(run_cli(["--to", "json", "--out", out_s, csv_s]), 0);
        assert!(out.join("data (2).json").is_file());
        // Markdown -> HTML into the same folder, plus collision naming in place.
        let md = dir.join("page.md");
        std::fs::write(&md, "# Title\n\nSome text.\n").unwrap();
        let md_s = md.to_str().unwrap();
        assert_eq!(run_cli(["--to", "html", "--out", out_s, md_s]), 0);
        let html = out.join("page.html");
        assert!(html.is_file());
        assert!(std::fs::read_to_string(&html).unwrap().contains("Some text."));
        assert_eq!(run_cli(["--to", "html", "--out", out_s, md_s]), 0);
        assert!(out.join("page (2).html").is_file());
        // Default output directory = next to the source.
        assert_eq!(run_cli(["--to", "md", csv_s]), 0);
        assert!(dir.join("data.md").is_file());
        // Unsupported target fails without writing anything.
        let before = std::fs::read_dir(&out).unwrap().count();
        assert_ne!(run_cli(["--to", "xyz", "--out", out_s, csv_s]), 0);
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), before);
        // Help returns success.
        assert_eq!(run_cli(["--help"]), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Desktop wallpaper discovery, bounded decoding, accent extraction, blur and
//! GPU-safe `RenderImage` caching for the experimental Wallpaper Glass engine.
//!
//! All heavy work (`prepare_wallpaper`, `extract_accent_from_wallpaper`) runs
//! off the GPUI UI thread. `RenderImage`s are always handed to `App::drop_image`
//! when replaced, released, or discarded because their load became stale.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::*;

/// Upper bound for reading a wallpaper image from disk (32 MiB).
const MAX_WALLPAPER_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Longest edge of the decoded/blurred wallpaper texture.
const MAX_LONG_EDGE: u32 = 1280;

/// A wallpaper image prepared (decoded, downscaled, blurred, swizzled) for GPU use.
#[derive(Clone, Debug)]
pub struct PreparedWallpaper {
    #[allow(dead_code)]
    pub source_path: PathBuf,
    pub image: Arc<gpui_kit::RenderImage>,
    pub accent: Option<u32>,
    #[allow(dead_code)]
    pub blur_radius: u32,
    #[allow(dead_code)]
    pub saturation: f32,
}

/// Finds the current desktop wallpaper path for the active appearance.
pub fn discover_system_wallpaper(dark: bool) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        let _ = dark;
        folderfox_win::wallpaper::current_wallpaper_path()
    }
    #[cfg(all(not(windows), target_os = "linux"))]
    {
        discover_linux_wallpaper(dark)
    }
    #[cfg(all(not(windows), not(target_os = "linux")))]
    {
        let _ = dark;
        None
    }
}

#[cfg(target_os = "linux")]
fn discover_linux_wallpaper(dark: bool) -> Option<PathBuf> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    if let Some(path) = gnome_wallpaper(dark, deadline) {
        return Some(path);
    }
    if let Some(path) = kde_wallpaper() {
        return Some(path);
    }
    hyprpaper_wallpaper()
}

/// Extracts a legible accent colour (`0xRRGGBB`) from decoded RGBA pixels.
///
/// Implements Smooth's 36-bin HSL hue histogram: weighted by saturation and a
/// mid-lightness bell, picking the dominant hue plus its neighbouring bins.
/// Must be called on RGBA pixels before the BGRA swizzle.
pub fn extract_accent(rgba: &image::RgbaImage) -> Option<u32> {
    let pixels = rgba.as_raw();
    let pixel_count = pixels.len() / 4;
    if pixel_count == 0 {
        return None;
    }
    // Bound the sample count so even a 1280px image finishes well under 2 ms.
    let step = (pixel_count / 16_384).max(1);
    let mut weights = [0.0f32; 36];
    let mut sat_sum = [0.0f32; 36];
    let mut light_sum = [0.0f32; 36];
    let mut sin_sum = [0.0f32; 36];
    let mut cos_sum = [0.0f32; 36];

    for i in (0..pixel_count).step_by(step) {
        let offset = i * 4;
        let alpha = pixels[offset + 3];
        if alpha < 128 {
            continue;
        }
        let r = pixels[offset] as f32 / 255.0;
        let g = pixels[offset + 1] as f32 / 255.0;
        let b = pixels[offset + 2] as f32 / 255.0;
        let (h, s, l) = rgb_to_hsl(r, g, b);
        if s < 0.18 || l < 0.10 || l > 0.90 {
            continue;
        }
        let weight = s * (1.0 - (2.0 * l - 1.0).abs());
        if weight <= 0.0 {
            continue;
        }
        let bin = ((h / 10.0).floor() as usize).min(35);
        let radians = h.to_radians();
        weights[bin] += weight;
        sat_sum[bin] += s * weight;
        light_sum[bin] += l * weight;
        sin_sum[bin] += radians.sin() * weight;
        cos_sum[bin] += radians.cos() * weight;
    }

    let mut best_bin = 0usize;
    let mut best_score = 0.0f32;
    for i in 0..36 {
        let score = weights[i] + 0.5 * (weights[(i + 35) % 36] + weights[(i + 1) % 36]);
        if score > best_score {
            best_score = score;
            best_bin = i;
        }
    }
    if best_score <= 0.0 {
        return None;
    }

    let mut total = 0.0f32;
    let mut sum_s = 0.0f32;
    let mut sum_l = 0.0f32;
    let mut sum_sin = 0.0f32;
    let mut sum_cos = 0.0f32;
    for idx in [(best_bin + 35) % 36, best_bin, (best_bin + 1) % 36] {
        total += weights[idx];
        sum_s += sat_sum[idx];
        sum_l += light_sum[idx];
        sum_sin += sin_sum[idx];
        sum_cos += cos_sum[idx];
    }
    if total <= 0.0 {
        return None;
    }
    let hue = sum_sin.atan2(sum_cos).to_degrees().rem_euclid(360.0);
    let saturation = (sum_s / total).clamp(0.45, 0.88);
    let lightness = (sum_l / total).clamp(0.45, 0.68);
    Some(hsl_to_rgb(hue, saturation, lightness))
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let delta = max - min;
    if delta <= 1e-6 {
        return (0.0, 0.0, l);
    }
    let denom = 1.0 - (2.0 * l - 1.0).abs();
    let s = if denom <= 1e-6 { 0.0 } else { delta / denom };
    let h = if max == r {
        60.0 * (((g - b) / delta) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / delta + 2.0)
    } else {
        60.0 * ((r - g) / delta + 4.0)
    };
    (h.rem_euclid(360.0), s.clamp(0.0, 1.0), l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> u32 {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c * 0.5;
    let channel = |v: f32| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u32;
    (channel(r) << 16) | (channel(g) << 8) | channel(b)
}

/// Swaps R and B channels in place, preserving straight alpha for GPUI.
pub fn rgba_to_bgra_straight(img: &mut image::RgbaImage) {
    for px in img.pixels_mut() {
        px.0.swap(0, 2);
    }
}

/// Decodes, downscales, extracts the accent, saturates and blurs a wallpaper.
///
/// Must run off the UI thread.
pub fn prepare_wallpaper(
    custom_path: Option<&Path>,
    dark: bool,
    blur_radius: u32,
    saturation: f32,
) -> Result<PreparedWallpaper, String> {
    let path = resolve_input_path(custom_path, dark)?;
    let bytes = crate::util::read_limited(&path, MAX_WALLPAPER_FILE_BYTES)?;
    let decoded = image::load_from_memory(&bytes)
        .map_err(|e| format!("не удалось декодировать обои: {e}"))?;
    let mut rgba = decoded.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    if width == 0 || height == 0 {
        return Err("файл обоев пуст".into());
    }
    let long = width.max(height);
    if long > MAX_LONG_EDGE {
        let scale = MAX_LONG_EDGE as f32 / long as f32;
        let new_width = ((width as f32 * scale).round() as u32).max(1);
        let new_height = ((height as f32 * scale).round() as u32).max(1);
        rgba = image::imageops::resize(
            &rgba,
            new_width,
            new_height,
            image::imageops::FilterType::Triangle,
        );
    }

    // Extract the accent from the original unblurred, unswizzled RGBA pixels.
    let accent = extract_accent(&rgba);
    let blur = blur_radius.clamp(0, 48);
    let sat = saturation.clamp(0.0, 2.5);
    apply_saturation(&mut rgba, sat);
    if blur > 0 {
        // Three box passes approximate a Gaussian of sigma ~= radius in O(W*H).
        for _ in 0..3 {
            rgba = box_blur_pass(&rgba, blur);
        }
    }
    rgba_to_bgra_straight(&mut rgba);
    let image = Arc::new(gpui_kit::RenderImage::new(vec![image::Frame::new(rgba)]));
    Ok(PreparedWallpaper {
        source_path: path,
        image,
        accent,
        blur_radius: blur,
        saturation: sat,
    })
}

/// Lightweight accent extraction for the 1-click "Акцент из обоев" button.
///
/// Downscales to at most 256px and skips saturation, blur and GPU allocation.
pub fn extract_accent_from_wallpaper(
    custom_path: Option<&Path>,
    dark: bool,
) -> Result<u32, String> {
    let path = resolve_input_path(custom_path, dark)?;
    let bytes = crate::util::read_limited(&path, MAX_WALLPAPER_FILE_BYTES)?;
    let decoded = image::load_from_memory(&bytes)
        .map_err(|e| format!("не удалось декодировать обои: {e}"))?;
    let mut rgba = decoded.to_rgba8();
    let long = rgba.width().max(rgba.height());
    if long > 256 {
        let scale = 256.0 / long as f32;
        let new_width = ((rgba.width() as f32 * scale).round() as u32).max(1);
        let new_height = ((rgba.height() as f32 * scale).round() as u32).max(1);
        rgba = image::imageops::resize(
            &rgba,
            new_width,
            new_height,
            image::imageops::FilterType::Triangle,
        );
    }
    extract_accent(&rgba).ok_or_else(|| "не удалось определить акцент из обоев".into())
}

fn resolve_input_path(custom_path: Option<&Path>, dark: bool) -> Result<PathBuf, String> {
    if let Some(path) = custom_path.filter(|p| !p.as_os_str().is_empty()) {
        validate_local_file(path)?;
        Ok(path.to_path_buf())
    } else {
        discover_system_wallpaper(dark).ok_or_else(|| "не удалось найти обои рабочего стола".to_string())
    }
}

fn validate_local_file(path: &Path) -> Result<(), String> {
    let text = path.to_string_lossy();
    if text.trim().is_empty() || text.contains("://") {
        return Err("не удалось открыть файл обоев".into());
    }
    if !path.is_file() {
        return Err("файл обоев не найден".into());
    }
    #[cfg(windows)]
    if folderfox_win::syncroots::is_placeholder_path(path) {
        return Err("файл обоев недоступен: облачный плейсхолдер".into());
    }
    Ok(())
}

fn apply_saturation(rgba: &mut image::RgbaImage, saturation: f32) {
    let sat = saturation.clamp(0.0, 2.5);
    if (sat - 1.0).abs() < 0.001 {
        return;
    }
    for px in rgba.pixels_mut() {
        let [r, g, b, a] = px.0;
        let (rf, gf, bf) = (r as f32, g as f32, b as f32);
        let luma = 0.2126 * rf + 0.7152 * gf + 0.0722 * bf;
        let map = |v: f32| (luma + (v - luma) * sat).clamp(0.0, 255.0).round() as u8;
        px.0 = [map(rf), map(gf), map(bf), a];
    }
}

fn box_blur_pass(src: &image::RgbaImage, radius: u32) -> image::RgbaImage {
    let (w, h) = (src.width() as usize, src.height() as usize);
    if w == 0 || h == 0 || radius == 0 {
        return src.clone();
    }
    let r = radius as usize;
    let len = (2 * r + 1) as u32;
    let input = src.as_raw();
    let max_x = w as isize - 1;
    let max_y = h as isize - 1;
    let mut horizontal = vec![0u8; w * h * 4];

    for y in 0..h {
        let row = y * w * 4;
        let mut sum = [0u32; 4];
        for k in 0..=2 * r {
            let sx = (k as isize - r as isize).clamp(0, max_x) as usize;
            let p = row + sx * 4;
            for c in 0..4 {
                sum[c] += input[p + c] as u32;
            }
        }
        for x in 0..w {
            let p = row + x * 4;
            for c in 0..4 {
                horizontal[p + c] = (sum[c] / len) as u8;
            }
            let out_x = (x as isize - r as isize).clamp(0, max_x) as usize;
            let in_x = (x as isize + r as isize + 1).clamp(0, max_x) as usize;
            let po = row + out_x * 4;
            let pi = row + in_x * 4;
            for c in 0..4 {
                sum[c] = sum[c] + input[pi + c] as u32 - input[po + c] as u32;
            }
        }
    }

    let mut out = vec![0u8; w * h * 4];
    for x in 0..w {
        let mut sum = [0u32; 4];
        for k in 0..=2 * r {
            let sy = (k as isize - r as isize).clamp(0, max_y) as usize;
            let p = (sy * w + x) * 4;
            for c in 0..4 {
                sum[c] += horizontal[p + c] as u32;
            }
        }
        for y in 0..h {
            let p = (y * w + x) * 4;
            for c in 0..4 {
                out[p + c] = (sum[c] / len) as u8;
            }
            let out_y = (y as isize - r as isize).clamp(0, max_y) as usize;
            let in_y = (y as isize + r as isize + 1).clamp(0, max_y) as usize;
            let po = (out_y * w + x) * 4;
            let pi = (in_y * w + x) * 4;
            for c in 0..4 {
                sum[c] = sum[c] + horizontal[pi + c] as u32 - horizontal[po + c] as u32;
            }
        }
    }
    match image::RgbaImage::from_raw(w as u32, h as u32, out) {
        Some(img) => img,
        None => src.clone(),
    }
}

#[cfg(any(target_os = "linux", test))]
fn strip_quotes(raw: &str) -> &str {
    let text = raw.trim();
    for quote in ['\'', '"'] {
        if let Some(inner) = text.strip_prefix(quote).and_then(|v| v.strip_suffix(quote)) {
            return inner.trim();
        }
    }
    text
}

#[cfg(any(target_os = "linux", test))]
fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

#[cfg(any(target_os = "linux", test))]
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", test))]
fn decode_local_path(raw: &str) -> Option<PathBuf> {
    let value = strip_quotes(raw);
    if value.is_empty() || value.contains("://") {
        return None;
    }
    let decoded = percent_decode(value)?;
    if decoded.is_empty() {
        return None;
    }
    Some(PathBuf::from(decoded))
}

#[cfg(any(target_os = "linux", test))]
fn decode_path_value(raw: &str) -> Option<PathBuf> {
    let value = strip_quotes(raw);
    if value.is_empty() {
        return None;
    }
    if value.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        decode_file_uri(value)
    } else if value.contains("://") {
        None
    } else {
        decode_local_path(value)
    }
}

/// Decodes a local `file:///...` URI (optionally wrapped in GNOME quotes).
///
/// Rejects remote authorities and any non-file scheme.
#[cfg(any(target_os = "linux", test))]
fn decode_file_uri(raw: &str) -> Option<PathBuf> {
    let uri = strip_quotes(raw);
    if !uri.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        return None;
    }
    let rest = &uri[7..];
    let path_text = if rest.starts_with('/') {
        std::borrow::Cow::Borrowed(rest)
    } else if let Some(after) = rest.strip_prefix("localhost/") {
        std::borrow::Cow::Owned(format!("/{after}"))
    } else {
        return None;
    };
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut decoded = percent_decode(&path_text)?;
    if decoded.is_empty() {
        return None;
    }
    #[cfg(windows)]
    {
        // `file:///C:/...` decodes to `/C:/...`; strip the leading slash on Windows.
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            decoded.remove(0);
        }
    }
    Some(PathBuf::from(decoded))
}

#[cfg(target_os = "linux")]
fn parse_gnome_wallpaper(out: &str) -> Option<PathBuf> {
    let value = strip_quotes(out);
    if value.is_empty() {
        return None;
    }
    if value.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("file://")) {
        decode_file_uri(value)
    } else if value.starts_with('/') {
        decode_local_path(value)
    } else {
        None
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_kde_wallpaper(text: &str) -> Option<PathBuf> {
    let mut in_wallpaper_section = false;
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_wallpaper_section = line.contains("[Wallpaper]");
            continue;
        }
        if !in_wallpaper_section {
            continue;
        }
        let Some(rest) = line.strip_prefix("Image") else { continue };
        let Some(value) = rest.trim_start().strip_prefix('=') else { continue };
        if let Some(path) = decode_path_value(value) {
            found = Some(path);
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn parse_hyprpaper_wallpaper(text: &str) -> Option<PathBuf> {
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            if let Some(path) = decode_path_value(line) {
                found = Some(path);
            }
            continue;
        };
        let raw = match key.trim() {
            "preload" => value.trim(),
            "wallpaper" => value
                .split_once(',')
                .map_or(value.trim(), |(_, image)| image.trim()),
            _ => continue,
        };
        if let Some(path) = decode_path_value(raw) {
            found = Some(path);
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn gnome_wallpaper(dark: bool, deadline: std::time::Instant) -> Option<PathBuf> {
    let keys: &[&str] = if dark {
        &["picture-uri-dark", "picture-uri"]
    } else {
        &["picture-uri"]
    };
    for key in keys {
        if std::time::Instant::now() >= deadline {
            break;
        }
        let Some(out) = run_with_deadline(
            "gsettings",
            &["get", "org.gnome.desktop.background", key],
            deadline,
        ) else {
            continue;
        };
        if let Some(path) = parse_gnome_wallpaper(&out)
            && is_wallpaper_file(&path)
        {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn run_with_deadline(
    prog: &str,
    args: &[&str],
    deadline: std::time::Instant,
) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    if std::time::Instant::now() >= deadline {
        return None;
    }
    let found = std::env::var_os("PATH")
        .is_some_and(|path| {
            std::env::split_paths(&path).any(|dir| dir.is_absolute() && dir.join(prog).is_file())
        });
    if !found {
        return None;
    }
    let mut child = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return Some(out);
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })
}

#[cfg(target_os = "linux")]
fn state_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|home| {
                PathBuf::from(home)
                    .join(".local")
                    .join("state")
            })
        })
}

#[cfg(target_os = "linux")]
fn kde_wallpaper() -> Option<PathBuf> {
    let config = config_dir()?;
    let text = std::fs::read_to_string(
        config.join("plasma-org.kde.plasma.desktop-appletsrc"),
    )
    .ok()?;
    let path = parse_kde_wallpaper(&text)?;
    resolve_image_candidate(path)
}

#[cfg(target_os = "linux")]
fn hyprpaper_wallpaper() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(config) = config_dir() {
        candidates.push(config.join("hypr").join("hyprpaper.conf"));
    }
    if let Some(state) = state_dir() {
        candidates.push(state.join("hyprpaper").join("hyprpaper.conf"));
        candidates.push(state.join("hyprpaper").join("wallpaper"));
    }
    for candidate in candidates {
        let Ok(text) = std::fs::read_to_string(&candidate) else { continue };
        let Some(path) = parse_hyprpaper_wallpaper(&text) else { continue };
        if let Some(path) = resolve_image_candidate(path) {
            return Some(path);
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn resolve_image_candidate(path: PathBuf) -> Option<PathBuf> {
    if is_wallpaper_file(&path) {
        return Some(path);
    }
    if path.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&path)
            .ok()?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|entry| entry.is_file() && is_image_extension(entry))
            .collect();
        entries.sort();
        return entries.into_iter().next();
    }
    None
}

#[cfg(target_os = "linux")]
fn is_wallpaper_file(path: &Path) -> bool {
    path.is_file() && !path.to_string_lossy().contains("://")
}

#[cfg(target_os = "linux")]
fn is_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["png", "jpg", "jpeg", "webp", "bmp", "gif"]
                .iter()
                .any(|expected| ext.eq_ignore_ascii_case(expected))
        })
}

/// Debounce interval before spawning a background decode/blur job while a
/// slider is being dragged.
const WALLPAPER_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(90);

type WallpaperRequest = (Option<PathBuf>, bool, u32, f32);

/// Process-wide cache of the prepared wallpaper texture.
#[derive(Default)]
pub struct WallpaperCache {
    pub image: Option<Arc<gpui_kit::RenderImage>>,
    pub key: Option<(Option<PathBuf>, bool, u32, u32)>,
    pub accent: Option<u32>,
    pub error: Option<String>,
    pub loading: bool,
    pub generation: u64,
    /// True while a background `prepare_wallpaper` worker is actively running.
    worker_active: bool,
    /// Latest queued request waiting for the current worker to finish.
    pending: Option<(u64, WallpaperRequest)>,
}

impl Global for WallpaperCache {}

/// Currently cached wallpaper image, if ready.
pub fn current_image(cx: &App) -> Option<Arc<gpui_kit::RenderImage>> {
    cx.try_global::<WallpaperCache>().and_then(|cache| cache.image.clone())
}

/// Last wallpaper preparation error for the current key, if any.
pub fn current_error(cx: &App) -> Option<String> {
    cx.try_global::<WallpaperCache>().and_then(|cache| cache.error.clone())
}

/// Whether a wallpaper preparation is currently in flight.
pub fn is_loading(cx: &App) -> bool {
    cx.try_global::<WallpaperCache>().is_some_and(|cache| cache.loading)
}

/// Ensures the wallpaper for `key` is queued and cached, dropping stale textures.
/// Debounces rapid slider updates and caps background preparation to one active
/// worker at a time, coalescing intermediate updates into the latest request.
pub fn ensure_loaded(
    custom_path: Option<PathBuf>,
    dark: bool,
    blur_radius: u32,
    saturation: f32,
    cx: &mut App,
) {
    if !cx.has_global::<WallpaperCache>() {
        cx.set_global(WallpaperCache::default());
    }
    let custom = custom_path.filter(|path| !path.as_os_str().is_empty());
    let blur = blur_radius.clamp(0, 48);
    let sat = saturation.clamp(0.0, 2.5);
    let key = (custom.clone(), dark, blur, sat.to_bits());
    let (generation, immediate) = cx.update_global::<WallpaperCache, (Option<u64>, bool)>(|cache, _| {
        if cache.key.as_ref() == Some(&key)
            && (cache.image.is_some() || cache.loading)
        {
            return (None, false);
        }
        let first_load = cache.image.is_none() && !cache.worker_active;
        cache.generation = cache.generation.wrapping_add(1);
        cache.key = Some(key.clone());
        cache.accent = None;
        cache.error = None;
        cache.loading = true;
        if cache.worker_active {
            // A worker is already decoding/blurring: coalesce into `pending`
            // so dragging sliders never spawns parallel decode storms.
            cache.pending = Some((cache.generation, (custom.clone(), dark, blur, sat)));
            return (None, false);
        }
        cache.pending = None;
        (Some(cache.generation), first_load)
    });
    let Some(generation) = generation else {
        return;
    };
    let req = (custom, dark, blur, sat);
    cx.spawn(async move |cx| {
        if !immediate {
            cx.background_executor().timer(WALLPAPER_DEBOUNCE).await;
        }
        let should_run = cx.update(|cx| {
            if !cx.has_global::<WallpaperCache>() {
                return false;
            }
            cx.update_global::<WallpaperCache, bool>(|cache, _| {
                if cache.generation != generation {
                    return false;
                }
                if cache.worker_active {
                    cache.pending = Some((generation, req.clone()));
                    return false;
                }
                cache.worker_active = true;
                true
            })
        });
        if !should_run {
            return;
        }
        let (task_path, dark, blur, sat) = req;
        let result = cx
            .background_spawn(async move {
                prepare_wallpaper(task_path.as_deref(), dark, blur, sat)
            })
            .await;
        cx.update(|cx| finish_load(generation, result, cx));
    })
    .detach();
}

fn spawn_pending_worker(generation: u64, req: WallpaperRequest, cx: &mut App) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(WALLPAPER_DEBOUNCE).await;
        let should_run = cx.update(|cx| {
            if !cx.has_global::<WallpaperCache>() {
                return false;
            }
            cx.update_global::<WallpaperCache, bool>(|cache, _| {
                if cache.generation != generation || cache.worker_active {
                    return false;
                }
                cache.worker_active = true;
                true
            })
        });
        if !should_run {
            return;
        }
        let (task_path, dark, blur, sat) = req;
        let result = cx
            .background_spawn(async move {
                prepare_wallpaper(task_path.as_deref(), dark, blur, sat)
            })
            .await;
        cx.update(|cx| finish_load(generation, result, cx));
    })
    .detach();
}

fn finish_load(
    generation: u64,
    result: Result<PreparedWallpaper, String>,
    cx: &mut App,
) {
    if !cx.has_global::<WallpaperCache>() {
        if let Ok(prepared) = result {
            cx.drop_image(prepared.image, None);
        }
        return;
    }
    let (old, stale_new, changed, next_pending) = cx.update_global::<
        WallpaperCache,
        (
            Option<Arc<gpui_kit::RenderImage>>,
            Option<Arc<gpui_kit::RenderImage>>,
            bool,
            Option<(u64, WallpaperRequest)>,
        ),
    >(|cache, _| {
        cache.worker_active = false;
        let next_pending = cache.pending.take().filter(|(g, _)| *g == cache.generation);
        if cache.generation != generation {
            return match result {
                Ok(prepared) => (None, Some(prepared.image), false, next_pending),
                Err(_) => (None, None, false, next_pending),
            };
        }
        cache.loading = next_pending.is_some();
        match result {
            Ok(prepared) => {
                let old = cache.image.replace(prepared.image);
                cache.accent = prepared.accent;
                cache.error = None;
                (old, None, true, next_pending)
            }
            Err(error) => {
                let old = cache.image.take();
                cache.accent = None;
                cache.error = Some(error);
                (old, None, true, next_pending)
            }
        }
    });
    if let Some(image) = old {
        cx.drop_image(image, None);
    }
    if let Some(image) = stale_new {
        cx.drop_image(image, None);
    }
    if let Some((next_gen, req)) = next_pending {
        spawn_pending_worker(next_gen, req, cx);
    }
    if changed {
        cx.refresh_windows();
    }
}

/// Drops the cached wallpaper texture and invalidates any in-flight load.
pub fn release_gpu_memory(cx: &mut App) {
    if !cx.has_global::<WallpaperCache>() {
        return;
    }
    let old = cx.update_global::<
        WallpaperCache,
        Option<Arc<gpui_kit::RenderImage>>,
    >(|cache, _| {
        cache.generation = cache.generation.wrapping_add(1);
        cache.key = None;
        cache.accent = None;
        cache.error = None;
        cache.loading = false;
        cache.pending = None;
        cache.image.take()
    });
    if let Some(image) = old {
        cx.drop_image(image, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn extract_accent_finds_blue_and_terracotta_and_rejects_gray() {
        let mut blue = image::RgbaImage::from_pixel(64, 64, image::Rgba([30, 90, 220, 255]));
        let accent = extract_accent(&blue).expect("blue accent");
        let (r, g, b) = ((accent >> 16) & 0xff, (accent >> 8) & 0xff, accent & 0xff);
        assert!(b > r && b > g, "expected blue-dominant accent, got #{accent:06x}");

        for pixel in blue.pixels_mut() {
            *pixel = image::Rgba([210, 110, 80, 255]);
        }
        let accent = extract_accent(&blue).expect("terracotta accent");
        let (r, g, b) = ((accent >> 16) & 0xff, (accent >> 8) & 0xff, accent & 0xff);
        assert!(r > g && r > b, "expected terracotta-dominant accent, got #{accent:06x}");

        let gray = image::RgbaImage::from_pixel(32, 32, image::Rgba([128, 128, 128, 255]));
        assert_eq!(extract_accent(&gray), None);
        let empty = image::RgbaImage::new(0, 0);
        assert_eq!(extract_accent(&empty), None);
    }

    #[test]
    fn rgba_to_bgra_straight_swaps_red_and_blue_only() {
        let mut img = image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 40]));
        img.put_pixel(1, 0, image::Rgba([1, 2, 3, 4]));
        rgba_to_bgra_straight(&mut img);
        assert_eq!(img.get_pixel(0, 0).0, [30, 20, 10, 40]);
        assert_eq!(img.get_pixel(1, 0).0, [3, 2, 1, 4]);
        assert_eq!(img.get_pixel(2, 1).0, [30, 20, 10, 40]);
    }

    #[test]
    fn decode_file_uri_handles_quotes_and_percent_escaping() {
        assert_eq!(
            decode_file_uri("'file:///home/user/My%20Wall.png'"),
            Some(PathBuf::from("/home/user/My Wall.png"))
        );
        assert_eq!(
            decode_file_uri("file://localhost/tmp/a%2Db.png"),
            Some(PathBuf::from("/tmp/a-b.png"))
        );
        assert_eq!(decode_file_uri("'http://example.com/wall.png'"), None);
        assert_eq!(decode_file_uri("file://server/share/wall.png"), None);
        assert_eq!(decode_file_uri("''"), None);
        assert_eq!(decode_file_uri("relative/path.png"), None);
    }

    #[test]
    fn parse_kde_wallpaper_reads_image_line() {
        let config = "\
[Containments][1][Wallpaper][org.kde.image][General]
Image=file:///home/user/Plasma%20Wall.jpg
[Containments][2][Applets][15][Configuration][General]
Image=file:///home/user/applet-decoy.png
";
        assert_eq!(
            parse_kde_wallpaper(config),
            Some(PathBuf::from("/home/user/Plasma Wall.jpg"))
        );
        assert_eq!(
            parse_kde_wallpaper("[Containments][1][Wallpaper][org.kde.image][General]\nImage=/home/user/light.png\n"),
            Some(PathBuf::from("/home/user/light.png"))
        );
        assert_eq!(
            parse_kde_wallpaper("[General]\nImage=/home/user/not-a-wallpaper.png\n"),
            None
        );
        assert_eq!(
            parse_kde_wallpaper("[Containments][1][Wallpaper][org.kde.image][General]\nImage=file://other/path.png\n"),
            None
        );
        assert_eq!(
            parse_kde_wallpaper("[Containments][1][Wallpaper][org.kde.image][General]\nImage=http://example.com/x.png\n"),
            None
        );
        assert_eq!(
            parse_kde_wallpaper("[Containments][1][Wallpaper][org.kde.image][General]\nNoImage=file:///tmp/x.png\n"),
            None
        );
    }

    #[test]
    fn prepare_wallpaper_downscales_extracts_accent_before_swizzle_and_blurs() {
        let mut source = image::RgbaImage::from_pixel(1600, 900, image::Rgba([30, 90, 220, 255]));
        for y in 0..100 {
            for x in 0..1600 {
                source.put_pixel(x, y, image::Rgba([240, 240, 240, 255]));
            }
        }
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "folderfox-wallpaper-test-{}-{unique}.png",
            std::process::id()
        ));
        source.save(&path).expect("save test wallpaper");
        let result = prepare_wallpaper(Some(&path), true, 8, 1.35);
        let _ = std::fs::remove_file(&path);
        let prepared = result.expect("prepare wallpaper");
        assert_eq!(prepared.source_path, path);
        assert_eq!(prepared.blur_radius, 8);
        assert!((prepared.saturation - 1.35).abs() < 1e-6);
        let size = prepared.image.size(0);
        assert_eq!(size.width.0, 1280);
        assert_eq!(size.height.0, 720);
        let bytes = prepared.image.as_bytes(0).expect("render image bytes");
        assert_eq!(bytes.len(), 1280 * 720 * 4);
        let accent = prepared.accent.expect("dominant blue accent");
        let (r, g, b) = ((accent >> 16) & 0xff, (accent >> 8) & 0xff, accent & 0xff);
        assert!(
            b > r && b > g,
            "accent must be extracted before BGRA swizzle, got #{accent:06x}"
        );
    }
}

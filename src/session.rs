//! Tabs and panes saved between runs, in `%APPDATA%\FolderFox\session.json`:
//!
//! ```json
//! {"active":0,"tabs":[{"left":"C:\\Users\\x","right":null,"right_active":false}],"preview":false}
//! ```

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    pub active: usize,
    pub tabs: Vec<SessionTab>,
    #[serde(default)]
    pub preview: bool,
    /// The preview was closed by hand on an ultrawide window: it does not
    /// open there by itself again.
    #[serde(default)]
    pub wide_preview_off: bool,
    /// Widths of the sidebar and preview, and the dual-pane split (0..1).
    #[serde(default)]
    pub sidebar_w: Option<f32>,
    #[serde(default)]
    pub preview_w: Option<f32>,
    #[serde(default)]
    pub split: Option<f32>,
    #[serde(default)]
    pub pins: Vec<PathBuf>,
    #[serde(default)]
    pub recent_net: Vec<PathBuf>,
    #[serde(default)]
    pub ui_scale: Option<f32>,
    /// Auto UI scale (from the display size). `None` = a session saved before
    /// the setting existed: auto unless the slider was moved off 100%.
    #[serde(default)]
    pub ui_scale_auto: Option<bool>,
    #[serde(default)]
    pub recent: Vec<PathBuf>,
    /// The preview under the panes instead of on the right, and its height.
    #[serde(default)]
    pub preview_bottom: bool,
    #[serde(default)]
    pub preview_h: Option<f32>,
    /// The sidebar shows the folder tree instead of quick access.
    #[serde(default)]
    pub sidebar_tree: bool,
    /// Left navigation collapsed into the slim 48px FolderFox Rail.
    #[serde(default)]
    pub rail_collapsed: bool,
    /// Each pane has its own tabs (dual mode): the tabs of each side and
    /// which one is open.
    #[serde(default)]
    pub per_pane: bool,
    #[serde(default)]
    pub side_tabs: [Vec<PathBuf>; 2],
    #[serde(default)]
    pub side_active: [usize; 2],
    #[serde(default)]
    pub window_bounds: Option<[f32; 4]>,
    #[serde(default)]
    pub maximized: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionTab {
    pub left: PathBuf,
    pub right: Option<PathBuf>,
    #[serde(default)]
    pub right_active: bool,
    /// Old view zoom: index into the 9 levels older builds had. Still
    /// written (rounded) so an older build can load the file.
    #[serde(default)]
    pub zoom: Option<u8>,
    /// View zoom position (continuous); preferred over `zoom`.
    #[serde(default)]
    pub zoom_f: Option<f32>,
    /// "list" or "columns"; other views follow from the zoom.
    #[serde(default)]
    pub view: Option<String>,
    #[serde(default)]
    pub sort_col: Option<usize>,
    #[serde(default)]
    pub sort_desc: Option<bool>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub custom_title: Option<String>,
}

impl SessionTab {
    /// The saved view zoom position: the new field, else the old index.
    pub fn zoom_level(&self) -> Option<f32> {
        self.zoom_f
            .filter(|z| z.is_finite())
            .map(crate::pane::clamp_zoom)
            .or(self.zoom.map(crate::pane::zoom_from_old))
    }
}

fn file() -> Option<PathBuf> {
    crate::util::config_dir().map(|dir| dir.join("session.json"))
}

pub fn load() -> Option<Session> {
    let text = std::fs::read_to_string(file()?).ok()?;
    serde_json::from_str(&text).ok()
}

/// Writes atomically (temp file + rename) so a crash never leaves half a file.
pub fn save(session: &Session) -> std::io::Result<()> {
    // The file-chooser window must not overwrite the main window's tabs.
    if crate::picker::active() {
        return Ok(());
    }
    // Nor a window opened for one folder (`folderfox <dir>` with single-instance
    // off): it did not restore the session either. The primary instance
    // restores and saves normally, the folder is just one more tab.
    if crate::instance::has_start_args() && !crate::instance::is_primary() {
        return Ok(());
    }
    let path = file().ok_or_else(|| std::io::Error::other("no config dir"))?;
    crate::util::write_json_atomic(&path, session, false)
}

/// The manual UI scale a session asks for; `None` = automatic.
pub fn manual_scale(ui_scale: Option<f32>, auto: Option<bool>) -> Option<f32> {
    let manual = ui_scale.filter(|v| v.is_finite()).map(|v| v.clamp(crate::ui::SCALE_MIN, crate::ui::SCALE_MAX));
    match auto {
        Some(true) => None,
        Some(false) => Some(manual.unwrap_or(1.)),
        None => manual.filter(|v| (v - 1.).abs() > 0.001),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_setting_compat() {
        // Old sessions: no flag. Untouched slider (1.0 or missing) = auto.
        let old: Session = serde_json::from_str(r#"{"active":0,"tabs":[],"ui_scale":1.0}"#).unwrap();
        assert_eq!(manual_scale(old.ui_scale, old.ui_scale_auto), None);
        let old: Session = serde_json::from_str(r#"{"active":0,"tabs":[]}"#).unwrap();
        assert_eq!(manual_scale(old.ui_scale, old.ui_scale_auto), None);
        let old: Session = serde_json::from_str(r#"{"active":0,"tabs":[],"ui_scale":1.25}"#).unwrap();
        assert_eq!(manual_scale(old.ui_scale, old.ui_scale_auto), Some(1.25));
        // New sessions keep an explicit manual 100%.
        assert_eq!(manual_scale(Some(1.), Some(false)), Some(1.));
        assert_eq!(manual_scale(Some(1.4), Some(true)), None);
        assert_eq!(manual_scale(Some(9.), Some(false)), Some(2.0));
    }

    #[test]
    fn zoom_setting_compat() {
        let tab = |json: &str| -> SessionTab { serde_json::from_str(json).unwrap() };
        // Old file: only the u8 index (old level 4 = the 36 px rows).
        let old = tab(r#"{"left":"/a","right":null,"zoom":4}"#);
        assert_eq!(old.zoom_f, None);
        assert_eq!(old.zoom_level(), Some(crate::pane::zoom_from_old(4)));
        // No zoom at all.
        assert_eq!(tab(r#"{"left":"/a","right":null}"#).zoom_level(), None);
        // The new field wins over the old index.
        let new = tab(r#"{"left":"/a","right":null,"zoom":3,"zoom_f":4.5}"#);
        assert_eq!(new.zoom_level(), Some(4.5));
        // Garbage is clamped / ignored.
        let big = tab(r#"{"left":"/a","right":null,"zoom_f":99.0}"#);
        assert_eq!(big.zoom_level(), Some(crate::pane::ZOOM_MAX));
        // A fractional position is written back as the nearest old index and
        // an older build (unknown field ignored) still loads the file.
        let json = serde_json::to_string(&SessionTab {
            view: None,
            left: "/a".into(),
            right: None,
            right_active: false,
            zoom: Some(crate::pane::zoom_to_old(4.5)),
            zoom_f: Some(4.5),
            sort_col: None,
            sort_desc: None,
            pinned: false,
            custom_title: None,
        })
        .unwrap();
        assert!(json.contains(&format!("\"zoom\":{}", crate::pane::zoom_to_old(4.5))), "{json}");
        let back = tab(&json);
        assert_eq!(back.zoom_level(), Some(4.5));
    }

    #[test]
    fn roundtrip_and_defaults() {
        let s: Session =
            serde_json::from_str(r#"{"active":1,"tabs":[{"left":"/a","right":"/b"}]}"#).unwrap();
        assert_eq!(s.active, 1);
        assert!(!s.preview);
        assert!(!s.tabs[0].right_active);
        assert_eq!(s.tabs[0].right.as_deref(), Some(std::path::Path::new("/b")));
        let back: Session = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.tabs.len(), 1);
    }
}

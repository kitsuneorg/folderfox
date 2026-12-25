//! Columns of the Details view: widths and order, shared by every pane and
//! saved in `general.json`. Pure layout, no UI.
//!
//! On a wide window the columns stand next to the name and the rest of the
//! row stays empty; stretching the name instead would put the date and the
//! size a whole screen away from it.

use crate::pane::{COL_LINK_TARGET, COL_MODIFIED, COL_NAME, COL_SIZE, COL_TYPE};

/// Optional cloud-status column (Windows Cloud Files).
pub const COL_CLOUD_STATUS: usize = 5;

/// Least width of any column (design px).
const MIN_W: f32 = 50.;
/// Least width of the name column.
const NAME_MIN: f32 = 160.;
/// Default width of the optional link-target column.
const LINK_DEFAULT: f32 = 160.;
/// Default width of the optional cloud-status column.
const CLOUD_DEFAULT: f32 = 128.;
const DEFAULT: [f32; 4] = [0., 156., 130., 96.];

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Columns {
    /// Columns next to the name; off = the name takes all free width.
    pub compact: bool,
    /// Widths by column in design px; 0 for the name = by its contents.
    pub widths: [f32; 4],
    /// Order of the columns after the name.
    pub order: Vec<usize>,
    /// Width of the link-target column in design px; 0 = default.
    #[serde(default)]
    pub link_width: f32,
    /// The optional "Link target" column is shown (off by default).
    #[serde(default)]
    pub show_link_target: bool,
    /// Width of the cloud-status column in design px; 0 = default.
    #[serde(default)]
    pub cloud_width: f32,
    /// The optional "Cloud status" column is shown (off by default).
    #[serde(default)]
    pub show_cloud_status: bool,
    /// Least width of the type column where it shows a folder (search
    /// results, the Recycle Bin). Set by the pane, never saved.
    #[serde(skip)]
    pub type_min: f32,
    /// Measured for the current locale, font and zoom. Never persisted.
    #[serde(skip)]
    pub date_width: f32,
}

impl Default for Columns {
    fn default() -> Self {
        Self {
            compact: true,
            widths: DEFAULT,
            order: vec![COL_MODIFIED, COL_TYPE, COL_SIZE, COL_LINK_TARGET, COL_CLOUD_STATUS],
            link_width: 0.,
            show_link_target: false,
            cloud_width: 0.,
            show_cloud_status: false,
            type_min: 0.,
            date_width: 0.,
        }
    }
}

impl Columns {
    /// Whether `col` is part of the Details view. All built-in columns are
    /// always on except the optional link-target and cloud-status columns.
    #[cfg(test)]
    pub fn shown(&self, col: usize) -> bool {
        match col {
            COL_LINK_TARGET => self.show_link_target,
            COL_CLOUD_STATUS => self.show_cloud_status,
            _ => true,
        }
    }

    /// Columns after the name, each exactly once whatever the file says.
    /// Older files with only the three standard columns keep their order and
    /// get newer optional columns at the end.
    #[cfg(test)]
    pub fn order(&self) -> [usize; 4] {
        let all = self.order_all();
        let mut out = [0; 4];
        let mut n = 0;
        for col in all {
            if col != COL_CLOUD_STATUS {
                out[n] = col;
                n += 1;
            }
        }
        out
    }

    /// All columns after the name, including the optional cloud-status column,
    /// preserving the order from 3-, 4- or 5-column saved settings.
    pub fn order_all(&self) -> [usize; 5] {
        const ALL: [usize; 5] = [COL_MODIFIED, COL_TYPE, COL_SIZE, COL_LINK_TARGET, COL_CLOUD_STATUS];
        const OLD4: [usize; 4] = [COL_MODIFIED, COL_TYPE, COL_SIZE, COL_LINK_TARGET];
        const OLD3: [usize; 3] = [COL_MODIFIED, COL_TYPE, COL_SIZE];
        let mut out = ALL;
        let mut sorted = self.order.clone();
        sorted.sort_unstable();
        if sorted == OLD3 {
            out[..3].copy_from_slice(&self.order[..3]);
        } else if sorted == OLD4 {
            out[..4].copy_from_slice(&self.order[..4]);
        } else if sorted == ALL {
            out.copy_from_slice(&self.order[..5]);
        }
        out
    }

    pub fn width(&self, col: usize) -> f32 {
        if col == COL_LINK_TARGET {
            let w = self.link_width;
            return if w.is_finite() && w >= MIN_W { w } else { LINK_DEFAULT };
        }
        if col == COL_CLOUD_STATUS {
            let w = self.cloud_width;
            return if w.is_finite() && w >= MIN_W { w } else { CLOUD_DEFAULT };
        }
        let w = self.widths[col];
        if col == COL_NAME {
            NAME_MIN
        } else if col == COL_MODIFIED && w == DEFAULT[col] {
            w.max(self.date_width)
        } else if col == COL_TYPE && self.type_min > w {
            self.type_min
        } else if w.is_finite() && w >= MIN_W {
            w
        } else {
            DEFAULT[col]
        }
    }

    /// Width of the name column when it does not fill the row. `avail` is
    /// the list's width, `rest` all other columns, `longest` the number of
    /// characters of the longest name shown.
    pub fn name_width(&self, avail: f32, rest: f32, longest: usize) -> Option<f32> {
        if !self.compact || avail <= 0. {
            return None;
        }
        let set = self.widths[COL_NAME];
        let want = if set.is_finite() && set >= NAME_MIN { set } else { auto_name_width(longest) };
        (want + rest < avail).then_some(want)
    }

    pub fn resize(&mut self, col: usize, w: f32) {
        if col == COL_LINK_TARGET {
            self.link_width = w.max(MIN_W);
        } else if col == COL_CLOUD_STATUS {
            self.cloud_width = w.max(MIN_W);
        } else {
            self.widths[col] = w.max(if col == COL_NAME { NAME_MIN } else { MIN_W });
        }
    }

    /// Double click on a column's edge.
    pub fn reset_width(&mut self, col: usize) {
        if col == COL_LINK_TARGET {
            self.link_width = 0.;
        } else if col == COL_CLOUD_STATUS {
            self.cloud_width = 0.;
        } else {
            self.widths[col] = DEFAULT[col];
        }
    }

    /// Puts `col` at the place of `target` (a drop on its header).
    pub fn move_to(&mut self, col: usize, target: usize) {
        if col == COL_NAME || col == target {
            return;
        }
        let mut order = self.order_all().to_vec();
        let Some(from) = order.iter().position(|c| *c == col) else { return };
        let to = order.iter().position(|c| *c == target);
        order.remove(from);
        // Dropped on the name: first after it.
        order.insert(to.unwrap_or(0), col);
        self.order = order;
    }
}

/// In steps, so that the columns do not shift a little in every folder.
fn auto_name_width(longest: usize) -> f32 {
    let need = longest as f32 * 8.4 + 60.;
    ((need / 80.).ceil() * 80.).clamp(400., 720.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_fit_the_font_until_the_user_resizes_the_column() {
        let mut cols = Columns { date_width: 184., ..Columns::default() };
        assert_eq!(cols.width(COL_MODIFIED), 184.);
        assert_eq!(serde_json::to_value(&cols).unwrap(), serde_json::to_value(Columns::default()).unwrap());
        cols.resize(COL_MODIFIED, 104.);
        assert_eq!(cols.width(COL_MODIFIED), 104.);
        cols.reset_width(COL_MODIFIED);
        assert_eq!(cols.width(COL_MODIFIED), 184.);
    }

    #[test]
    fn wide_list_keeps_columns_next_to_the_name() {
        let c = Columns::default();
        assert_eq!(c.name_width(2000., 400., 20), Some(400.));
        assert_eq!(c.name_width(2000., 400., 500), Some(720.));
        // Not enough room, or not laid out yet: the name fills the row.
        assert_eq!(c.name_width(700., 400., 20), None);
        assert_eq!(c.name_width(0., 400., 20), None);
        assert_eq!(Columns { compact: false, ..c }.name_width(2000., 400., 20), None);
    }

    #[test]
    fn resizing_and_reset() {
        let mut c = Columns::default();
        c.resize(COL_NAME, 10.);
        assert_eq!(c.name_width(2000., 400., 20), Some(NAME_MIN));
        c.reset_width(COL_NAME);
        assert_eq!(c.name_width(2000., 400., 20), Some(400.));
        c.resize(COL_SIZE, 1.);
        assert_eq!(c.width(COL_SIZE), MIN_W);
        c.type_min = 260.;
        assert_eq!(c.width(COL_TYPE), 260.);
        c.resize(COL_TYPE, 300.);
        assert_eq!(c.width(COL_TYPE), 300.);
    }

    #[test]
    fn reordering_survives_bad_files() {
        let mut c = Columns::default();
        c.move_to(COL_SIZE, COL_MODIFIED);
        assert_eq!(c.order(), [COL_SIZE, COL_MODIFIED, COL_TYPE, COL_LINK_TARGET]);
        c.move_to(COL_SIZE, COL_TYPE);
        assert_eq!(c.order(), [COL_MODIFIED, COL_TYPE, COL_SIZE, COL_LINK_TARGET]);
        c.move_to(COL_TYPE, COL_NAME);
        assert_eq!(c.order(), [COL_TYPE, COL_MODIFIED, COL_SIZE, COL_LINK_TARGET]);
        c.order = vec![7, 7];
        assert_eq!(c.order(), [COL_MODIFIED, COL_TYPE, COL_SIZE, COL_LINK_TARGET]);
        // Orders saved before the link-target column keep their own order.
        c.order = vec![COL_SIZE, COL_MODIFIED, COL_TYPE];
        assert_eq!(c.order(), [COL_SIZE, COL_MODIFIED, COL_TYPE, COL_LINK_TARGET]);
    }

    #[test]
    fn link_target_column_is_opt_in_and_keeps_old_settings() {
        let mut c = Columns::default();
        assert!(!c.show_link_target && !c.shown(COL_LINK_TARGET));
        assert_eq!(c.width(COL_LINK_TARGET), LINK_DEFAULT);
        c.show_link_target = true;
        assert!(c.shown(COL_LINK_TARGET));
        c.resize(COL_LINK_TARGET, 10.);
        assert_eq!(c.width(COL_LINK_TARGET), MIN_W);
        c.resize(COL_LINK_TARGET, 220.);
        assert_eq!(c.width(COL_LINK_TARGET), 220.);
        c.reset_width(COL_LINK_TARGET);
        assert_eq!(c.width(COL_LINK_TARGET), LINK_DEFAULT);

        let mut ordered = Columns::default();
        ordered.move_to(COL_LINK_TARGET, COL_MODIFIED);
        assert_eq!(ordered.order(), [COL_LINK_TARGET, COL_MODIFIED, COL_TYPE, COL_SIZE]);
        let json = serde_json::to_string(&ordered).unwrap();
        let back: Columns = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ordered);

        // A settings file from before the column existed still loads.
        let old: Columns = serde_json::from_str(r#"{"widths":[0,120,140,90],"order":[3,1,2]}"#).unwrap();
        assert!(!old.show_link_target);
        assert!(!old.show_cloud_status);
        assert_eq!(old.order(), [COL_SIZE, COL_MODIFIED, COL_TYPE, COL_LINK_TARGET]);
        assert_eq!(
            old.order_all(),
            [COL_SIZE, COL_MODIFIED, COL_TYPE, COL_LINK_TARGET, COL_CLOUD_STATUS]
        );
    }

    #[test]
    fn cloud_status_column_is_opt_in_and_keeps_old_settings() {
        let mut c = Columns::default();
        assert!(!c.show_cloud_status && !c.shown(COL_CLOUD_STATUS));
        assert_eq!(c.width(COL_CLOUD_STATUS), CLOUD_DEFAULT);
        c.show_cloud_status = true;
        assert!(c.shown(COL_CLOUD_STATUS));
        c.resize(COL_CLOUD_STATUS, 10.);
        assert_eq!(c.width(COL_CLOUD_STATUS), MIN_W);
        c.resize(COL_CLOUD_STATUS, 220.);
        assert_eq!(c.width(COL_CLOUD_STATUS), 220.);
        c.reset_width(COL_CLOUD_STATUS);
        assert_eq!(c.width(COL_CLOUD_STATUS), CLOUD_DEFAULT);

        let json = serde_json::to_string(&c).unwrap();
        let back: Columns = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);

        c.move_to(COL_CLOUD_STATUS, COL_MODIFIED);
        assert_eq!(
            c.order_all(),
            [COL_CLOUD_STATUS, COL_MODIFIED, COL_TYPE, COL_SIZE, COL_LINK_TARGET]
        );
        assert_eq!(c.order(), [COL_MODIFIED, COL_TYPE, COL_SIZE, COL_LINK_TARGET]);
        c.move_to(COL_CLOUD_STATUS, COL_LINK_TARGET);
        assert_eq!(
            c.order_all(),
            [COL_MODIFIED, COL_TYPE, COL_SIZE, COL_LINK_TARGET, COL_CLOUD_STATUS]
        );

        // A 4-column order saved before the cloud-status column existed keeps
        // its order and appends cloud status at the end.
        let old4: Columns =
            serde_json::from_str(r#"{"widths":[0,120,140,90],"order":[4,3,1,2]}"#).unwrap();
        assert_eq!(
            old4.order_all(),
            [COL_LINK_TARGET, COL_SIZE, COL_MODIFIED, COL_TYPE, COL_CLOUD_STATUS]
        );
        assert_eq!(old4.order(), [COL_LINK_TARGET, COL_SIZE, COL_MODIFIED, COL_TYPE]);

        // A 5-column order round-trips as saved.
        let old5: Columns =
            serde_json::from_str(r#"{"widths":[0,120,140,90],"order":[5,2,4,1,3]}"#).unwrap();
        assert_eq!(old5.order_all(), [COL_CLOUD_STATUS, COL_TYPE, COL_LINK_TARGET, COL_MODIFIED, COL_SIZE]);
        assert_eq!(old5.order(), [COL_TYPE, COL_LINK_TARGET, COL_MODIFIED, COL_SIZE]);
    }
}

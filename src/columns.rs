//! Columns of the Details view: widths and order, shared by every pane and
//! saved in `general.json`. Pure layout, no UI.
//!
//! On a wide window the columns stand next to the name and the rest of the
//! row stays empty; stretching the name instead would put the date and the
//! size a whole screen away from it.

use crate::pane::{COL_MODIFIED, COL_NAME, COL_SIZE, COL_TYPE};

/// Least width of any column (design px).
const MIN_W: f32 = 50.;
/// Least width of the name column.
const NAME_MIN: f32 = 160.;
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
        Self { compact: true, widths: DEFAULT, order: vec![COL_MODIFIED, COL_TYPE, COL_SIZE], type_min: 0., date_width: 0. }
    }
}

impl Columns {
    /// Columns after the name, each exactly once whatever the file says.
    pub fn order(&self) -> [usize; 3] {
        let mut out = [COL_MODIFIED, COL_TYPE, COL_SIZE];
        let mut sorted = self.order.clone();
        sorted.sort_unstable();
        if sorted == out {
            out.copy_from_slice(&self.order);
        }
        out
    }

    pub fn width(&self, col: usize) -> f32 {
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
        self.widths[col] = w.max(if col == COL_NAME { NAME_MIN } else { MIN_W });
    }

    /// Double click on a column's edge.
    pub fn reset_width(&mut self, col: usize) {
        self.widths[col] = DEFAULT[col];
    }

    /// Puts `col` at the place of `target` (a drop on its header).
    pub fn move_to(&mut self, col: usize, target: usize) {
        if col == COL_NAME || col == target {
            return;
        }
        let mut order = self.order().to_vec();
        let from = order.iter().position(|c| *c == col);
        let to = order.iter().position(|c| *c == target);
        if let Some(from) = from {
            order.remove(from);
            // Dropped on the name: first after it.
            order.insert(to.unwrap_or(0), col);
            self.order = order;
        }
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
        assert_eq!(c.order(), [COL_SIZE, COL_MODIFIED, COL_TYPE]);
        c.move_to(COL_SIZE, COL_TYPE);
        assert_eq!(c.order(), [COL_MODIFIED, COL_TYPE, COL_SIZE]);
        c.move_to(COL_TYPE, COL_NAME);
        assert_eq!(c.order(), [COL_TYPE, COL_MODIFIED, COL_SIZE]);
        c.order = vec![7, 7];
        assert_eq!(c.order(), [COL_MODIFIED, COL_TYPE, COL_SIZE]);
    }
}

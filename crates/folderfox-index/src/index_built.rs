//! An index collected drive by drive by the elevated MFT builder, in the
//! format that is turned on. A child of `index`.

use super::fast_format::{NONE, Tree};
use super::*;
use crate::ntfs_scan::{Meta, Mft};

pub(crate) struct Built {
    fast: bool,
    records: Records,
    tree: Tree,
}

impl Built {
    pub(crate) fn new(fast: bool) -> Self {
        Self { fast, records: Records::default(), tree: Tree::default() }
    }

    /// A drive read from its MFT: names, sizes and dates.
    pub(crate) fn add_mft(&mut self, root: &str, mft: &Mft, skip: &[PathBuf]) {
        let skip_build = config().skip_build_dirs;
        if !keeps_with_opts(root, skip, skip_build, true) {
            return;
        }
        let top = if self.fast { self.tree.push(NONE, root, true, mft.root_meta()) } else { 0 };
        if !self.fast {
            self.records.push(true, root);
        }
        mft.for_each(root, top, |parent, name, path, is_dir, meta: Meta| {
            if !keeps_with_opts(path, skip, skip_build, is_dir) {
                return None;
            }
            PROGRESS.fetch_add(1, Ordering::Relaxed);
            if self.fast {
                Some(self.tree.push(parent, name, is_dir, meta))
            } else {
                self.records.push(is_dir, path);
                Some(0)
            }
        });
    }

    /// A drive of which only names are known: `list` hands out every full
    /// path, the root apart.
    pub(crate) fn add_names(&mut self, root: &str, skip: &[PathBuf], list: impl FnOnce(&mut dyn FnMut(&str, bool))) {
        let skip_build = config().skip_build_dirs;
        let mut own = Records::default();
        let records = if self.fast { &mut own } else { &mut self.records };
        if keeps_with_opts(root, skip, skip_build, true) {
            records.push(true, root);
        }
        list(&mut |path, is_dir| {
            if keeps_with_opts(path, skip, skip_build, is_dir) {
                records.push(is_dir, path);
            }
        });
        if self.fast {
            own.sort();
            self.tree.extend_records(&own);
        }
    }

    /// Drives without a usable MFT are walked.
    pub(crate) fn walk(&mut self, roots: &[PathBuf], skip: &[PathBuf]) {
        let cancel = AtomicBool::new(false);
        let mut times = Vec::new();
        for root in roots {
            if self.fast {
                walk_tree(root, skip, &mut self.tree, None, &mut times, &cancel);
            } else {
                walk(root, skip, &mut self.records, &mut times, &cancel);
            }
        }
    }

    /// Writes the index and starts the change layer at the given journal
    /// positions.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn write(self, journals: HashMap<String, (u64, i64)>) -> Result<(), String> {
        self.write_at(&index_file().ok_or("no data dir")?, journals)
    }

    pub(super) fn write_at(mut self, file: &Path, journals: HashMap<String, (u64, i64)>) -> Result<(), String> {
        let layer = |built, _: &Changes| Ok(initial_layer(built, journals));
        if self.fast {
            write_fast(&self.tree, file, layer)
        } else {
            self.records.sort();
            write_index(&self.records, file, layer)
        }
        .map_err(|e| e.to_string())
    }
}

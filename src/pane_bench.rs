//! Name sort and type-to-filter of a folder's rows (`compute_rows`).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use core::prelude::v1::test;

use super::*;
use crate::bench::{Rng, measure_with};

/// Names in random order, a tenth of them folders.
fn entries(count: usize) -> Arc<Vec<Entry>> {
    let mut rng = Rng::new(count as u64);
    let exts = ["txt", "jpg", "rs", "pdf", "zip"];
    let mut out: Vec<Entry> = (0..count)
        .map(|i| {
            let is_dir = i % 10 == 0;
            let name = if is_dir {
                format!("Folder {i}")
            } else {
                format!("Report_{}_{i}.{}", rng.next() % 1000, exts[i % exts.len()])
            };
            Entry::new(name, is_dir, false, rng.next() % 1_000_000, None)
        })
        .collect();
    for i in (1..out.len()).rev() {
        out.swap(i, (rng.next() % (i as u64 + 1)) as usize);
    }
    Arc::new(out)
}

fn input(entries: &Arc<Vec<Entry>>, filter: &str, sort_col: usize) -> RebuildInput {
    RebuildInput {
        entries: entries.clone(),
        filter: filter.into(),
        tag_query: None,
        tags: None,
        base_path: PathBuf::new(),
        spec: FilterSpec::default(),
        group: Group::None,
        collapsed: HashSet::new(),
        dir_sizes: HashMap::new(),
        show_hidden: false,
        show_system: false,
        parent_row: false,
        sort_col,
        sort_desc: false,
        sort_secondary: None,
        folder_sort: crate::settings::FolderSortMode::AlwaysFirst,
        freeze: false,
        sorted: None,
    }
}

#[test]
#[ignore = "benchmark"]
fn bench_rows() {
    for (label, count, n) in [("10k", 10_000, 30), ("100k", 100_000, 10)] {
        let entries = entries(count);
        measure_with(&format!("rows_sort_name_{label}"), n, None, || input(&entries, "", COL_NAME), compute_rows);
        measure_with(&format!("rows_sort_size_{label}"), n, None, || input(&entries, "", COL_SIZE), compute_rows);
        // What each keystroke of a filter costs as it gets narrower, after
        // the folder has been shown unfiltered.
        let sorted = compute_rows(input(&entries, "", COL_NAME)).sorted;
        for (step, filter) in [(1, "r"), (2, "rep"), (3, "report_42")] {
            measure_with(
                &format!("rows_filter_key{step}_{label}"),
                n,
                None,
                || RebuildInput { sorted: sorted.clone(), ..input(&entries, filter, COL_NAME) },
                compute_rows,
            );
        }
    }
}

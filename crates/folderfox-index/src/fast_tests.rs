//! Tests of the fast index format, of switching formats, and the benches
//! that compare the two. Everything lives in temporary folders.

use super::fast_format::{NONE, Segment, Tree};
use super::*;
use core::prelude::v1::test;

/// The segment read last is one slot for the whole process: tests that open
/// fast indexes run one at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

fn never() -> bool {
    false
}

struct Case {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    /// `index.bin` of an index folder outside the tree.
    file: PathBuf,
}

impl Case {
    fn new() -> Case {
        let tmp = tempfile::tempdir().unwrap();
        let (root, dir) = (tmp.path().join("Tree"), tmp.path().join("index"));
        std::fs::create_dir_all(&dir).unwrap();
        for (path, size) in [
            ("a/Report.PDF", 50),
            ("a/report-2.pdf", 7),
            ("a/x/y/deep.txt", 900),
            ("a/x/yy/other.txt", 1),
            ("a.b/x/y", 12),
            ("Проекты/ОТЧЁТ.docx", 33),
            ("Проекты/ΟΔΟΣ.txt", 34),
            ("İstanbul/city.txt", 35),
            ("empty.txt", 0),
            ("sp ace/n[1].txt", 5),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![b'x'; size]).unwrap();
        }
        std::fs::create_dir(root.join("empty dir")).unwrap();
        for i in 0..700 {
            std::fs::create_dir_all(root.join(format!("many/{}", i % 9))).unwrap();
            std::fs::write(root.join(format!("many/{}/file{i}.txt", i % 9)), vec![0; i]).unwrap();
        }
        Case { root, file: dir.join("index.bin"), _tmp: tmp }
    }

    fn build(&self, fast: bool) {
        build_at(&self.file, std::slice::from_ref(&self.root), &[], fast, &AtomicBool::new(false)).unwrap();
    }

    fn dir(&self) -> &Path {
        self.file.parent().unwrap()
    }

    /// Index files (without the change layer and the folder times).
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| !["publish.lock", "changes.json", "dirs.tsv"].contains(&n.as_str()))
            .collect();
        names.sort();
        names
    }

    fn segment(&self) -> std::sync::Arc<Segment> {
        fast_format::current(self.dir()).unwrap().expect("a fast index")
    }

    fn search(&self, query: &str, limit: usize, order: Option<Order>) -> Vec<PathBuf> {
        let live = open_live(&self.file).unwrap();
        let layer = read_layer(&self.file, live.built());
        search_live(live, &layer, query, limit, order)
    }
}

fn search_live(live: Snapshot, layer: &Changes, query: &str, limit: usize, order: Option<Order>) -> Vec<PathBuf> {
    let hits = match live {
        Snapshot::Compact(mut idx) => {
            let raw = query.trim();
            let q = crate::fold::fold_for_search(raw);
            let mut found = search_compact(&mut idx, layer, &q, limit, &never).unwrap();
            if found.is_empty()
                && let Some(flipped) = crate::fold::flip_en_ru_layout(raw)
            {
                let fq = crate::fold::fold_for_search(&flipped);
                if !fq.is_empty() && fq != q {
                    found = search_compact(&mut idx, layer, &fq, limit, &never).unwrap();
                }
            }
            found
        }
        Snapshot::Fast(seg) => fast_query::search(&seg, layer, query, limit, order, &never),
    };
    hits.into_iter().map(|h| h.0).collect()
}

fn sorted(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.sort();
    paths
}

/// Every entry: path, folder flag, size and date.
type Entries = Vec<(PathBuf, bool, Option<(u64, u32)>)>;

fn entries(seg: &Segment) -> Entries {
    let mut all: Entries = (0..seg.len()).map(|i| (seg.path(i), seg.is_dir(i), seg.meta(i))).collect();
    all.sort();
    all
}

const QUERIES: &[&str] = &[
    "r", "e", "re", "txt", "report", "REPORT", ".pdf", "отчёт", "ОТЧ", "οδος", "οδοσ", "i̇st", "file69", "zzz", "ace", "[1]",
    "*.txt", "file?.txt", "*", "???", "rep*2*", "*отч*", "?", "x/y", "x/y/", "/x/y", "a/x", "a.b/", "/", "tree/a", "/tree/",
    "y/deep.txt", "проекты/от", "x\\y", "*/x/*", "*tree/many/3/*.txt", "many/?/file1*", " space", "sp ace/n", "//", "empty",
];

#[test]
fn round_trip_keeps_every_entry_with_size_and_date() {
    let _one = serial();
    let case = Case::new();
    case.build(true);
    let seg = case.segment();
    let mut disk = vec![case.root.clone()];
    let mut stack = disk.clone();
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            }
            disk.push(e.path());
        }
    }
    let mut expected: Entries = disk
        .into_iter()
        .map(|p| {
            let m = std::fs::symlink_metadata(&p).unwrap();
            (p, m.is_dir(), Some(meta_of(&m)))
        })
        .collect();
    expected.sort();
    assert_eq!(entries(&seg), expected);
    for i in 0..seg.len() {
        assert_eq!(seg.find(&seg.path(i)), Some(i));
        assert!(seg.children(i).all(|c| seg.parent(c) == Some(i)));
    }
    assert_eq!(seg.find(&case.root.join("a/missing")), None);
    assert_eq!(seg.find(Path::new("/elsewhere")), None);
    assert_eq!(seg.child_dirs(&case.root.join("a")), HashSet::from(["x".to_string()]));
    // Diacritics, ё->е, and EN<->RU layout fallback work on fast segments.
    assert!(!case.search("отчет", 10, None).is_empty());
    assert!(!case.search("jnxtn", 10, None).is_empty());
    assert!(!case.search("istanbul", 10, None).is_empty());
    // The sweep keeps working from the same list as before.
    #[cfg(not(windows))]
    assert!(std::fs::read_to_string(case.dir().join("dirs.tsv")).unwrap().contains("Tree/a/x/y"));
}

#[test]
fn both_formats_find_the_same() {
    let _one = serial();
    let (compact, fast) = (Case::new(), Case::new());
    compact.build(false);
    fast.build(true);
    let below = |case: &Case, hits: Vec<PathBuf>| {
        sorted(hits.into_iter().map(|p| p.strip_prefix(&case.root).unwrap().to_path_buf()).collect())
    };
    let compare = |when: &str, layers: Option<(&Changes, &Changes)>| {
        // Off Windows the compact index never matched a query with `\`.
        for q in QUERIES.iter().filter(|q| cfg!(windows) || !q.contains('\\')) {
            let run = |case: &Case, layer: Option<&Changes>, order| {
                let live = open_live(&case.file).unwrap();
                let empty = Changes::default();
                below(case, search_live(live, layer.unwrap_or(&empty), q, 100_000, order))
            };
            let expected = run(&compact, layers.map(|l| l.0), None);
            assert_eq!(run(&fast, layers.map(|l| l.1), None), expected, "{when}: {q:?}");
            for by in [SortBy::Name, SortBy::Size, SortBy::Modified] {
                let order = Some(Order { by, desc: true });
                assert_eq!(run(&fast, layers.map(|l| l.1), order), expected, "{when}: {q:?} by {by:?}");
            }
        }
    };
    compare("snapshot", None);

    // The same changes on both disks, listed as the watcher does it.
    let layer = |case: &Case, with_meta: bool| {
        let root = &case.root;
        std::fs::remove_file(root.join("a/report-2.pdf")).unwrap();
        std::fs::rename(root.join("a/x"), root.join("a/renamed")).unwrap();
        std::fs::write(root.join("a/new report.txt"), b"1234").unwrap();
        std::fs::remove_dir_all(root.join("many/3")).unwrap();
        let mut live = open_live(&case.file).unwrap();
        let mut known = |d: &Path, base: bool| match &mut live {
            _ if !base => HashSet::new(),
            Snapshot::Compact(idx) => base_child_dirs(idx, &mut RefreshBlocks::default(), d),
            Snapshot::Fast(seg) => seg.child_dirs(d),
        };
        let mut c = Changes::new(1);
        let dirs = vec![root.join("a"), root.join("many"), root.join("many/3")];
        c.apply_states(catchup::list_changed(dirs, Vec::new(), &mut known, &|_| false, with_meta));
        c
    };
    let (a, b) = (layer(&compact, false), layer(&fast, true));
    assert_eq!(a.len(), b.len());
    compare("with changes", Some((&a, &b)));
    let new = b.listed().find(|(p, _)| p.ends_with("new report.txt")).unwrap();
    assert_eq!(new.1.meta.unwrap().0, 4);
}

#[test]
fn order_covers_all_hits_and_not_only_the_first() {
    let _one = serial();
    let case = Case::new();
    case.build(true);
    let names = |limit, by, desc| -> Vec<String> {
        let hits = case.search("file", limit, Some(Order { by, desc }));
        hits.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
    };
    assert_eq!(names(3, SortBy::Size, true), ["file699.txt", "file698.txt", "file697.txt"]);
    assert_eq!(names(2, SortBy::Size, false), ["file0.txt", "file1.txt"]);
    assert_eq!(names(3, SortBy::Name, false), ["file0.txt", "file1.txt", "file10.txt"]);
    assert_eq!(names(2, SortBy::Name, true), ["file99.txt", "file98.txt"]);
    let all: Vec<String> = (0..700).rev().map(|i| format!("file{i}.txt")).collect();
    assert_eq!(names(5000, SortBy::Size, true), all);

    // Hits hidden by the change layer do not use up the limit, new entries
    // are sorted in, and folders have no size.
    let seg = case.segment();
    let mut c = Changes::new(1);
    let child = |name: &str, is_dir, meta| crate::index_changes::Child { name: name.into(), is_dir, meta };
    for dir in 0..9 {
        let path = case.root.join(format!("many/{dir}"));
        let mut children = vec![child("file5.txt", false, Some((5, 0)))];
        if dir == 4 {
            children.extend([child("file-big", false, Some((10_000, 9))), child("file-dir", true, Some((0, 9)))]);
            children.push(child("file-unread", false, None));
        }
        crate::index_changes::sort_children(&mut children);
        c.apply_states(vec![(crate::index_changes::key(&path.to_string_lossy()), path, 1, Some(children))]);
    }
    for desc in [true, false] {
        let order = Some(Order { by: SortBy::Size, desc });
        let hits = fast_query::search(&seg, &c, "file", 5000, order, &never);
        assert_eq!(hits.len(), 12);
        assert!(hits[hits.len() - 2..].iter().all(|h| h.0.ends_with("file-dir") || h.0.ends_with("file-unread")));
        assert!(hits[if desc { 0 } else { 9 }].0.ends_with("file-big"));
    }
}

#[test]
fn a_rescan_gives_what_a_full_build_gives() {
    let _one = serial();
    let case = Case::new();
    case.build(true);
    let cancel = AtomicBool::new(false);
    std::fs::rename(case.root.join("a/x"), case.root.join("a/z")).unwrap();
    std::fs::write(case.root.join("a/z/y/deep.txt"), b"longer now, or shorter").unwrap();
    std::fs::remove_file(case.root.join("a/Report.PDF")).unwrap();
    let old = case.segment();
    let rescan = |dir: &Path, skip: &[PathBuf]| {
        rescan_fast(&case.file, Some(&case.segment()), &[dir.to_path_buf()], skip, &cancel).unwrap();
        entries(&case.segment())
    };
    let after = rescan(&case.root.join("a"), &[]);
    // The segment replaced meanwhile stays readable for who still has it.
    assert!(old.find(&case.root.join("a/Report.PDF")).is_some());
    let fresh = Case { root: case.root.clone(), file: case.dir().join("other/index.bin"), _tmp: tempfile::tempdir().unwrap() };
    fresh.build(true);
    assert_eq!(after, entries(&fresh.segment()));
    // Left out, and taken back; then a folder that is new to the index.
    let many = case.root.join("many");
    assert!(!rescan(&many, std::slice::from_ref(&many)).iter().any(|e| e.0.starts_with(&many)));
    assert_eq!(rescan(&many, &[]), after);
    let other = case._tmp.path().join("other root");
    std::fs::create_dir_all(other.join("sub")).unwrap();
    assert_eq!(rescan(&other, &[]).len(), after.len() + 2);
    assert_eq!(case.search("other root/s", 9, None), [other.join("sub")]);
    assert_eq!(rescan(case._tmp.path(), &[case.dir().to_path_buf()]).iter().filter(|e| e.0.ends_with("other root")).count(), 1);
    // A layer of another generation is not merged.
    drop(old);
    cancel.store(true, Ordering::Relaxed);
    let before = case.files();
    assert!(rescan_fast(&case.file, Some(&case.segment()), &[many], &[], &cancel).is_err());
    assert_eq!(case.files(), before);
}

#[test]
fn records_without_sizes_make_the_same_tree() {
    let _one = serial();
    let case = Case::new();
    let mut rec = Records::default();
    walk(&case.root, &[], &mut rec, &mut Vec::new(), &AtomicBool::new(false));
    rec.sort();
    write_fast(&Tree::from_records(&rec), &case.file, |built, _| Ok(Changes::new(built))).unwrap();
    let names = entries(&case.segment());
    assert!(names.iter().all(|e| e.2.is_none()));
    case.build(true);
    let full = entries(&case.segment());
    assert_eq!(
        names.into_iter().map(|e| (e.0, e.1)).collect::<Vec<_>>(),
        full.into_iter().map(|e| (e.0, e.1)).collect::<Vec<_>>()
    );
}

#[test]
fn every_damaged_byte_and_every_cut_is_refused() {
    let _one = serial();
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("seg");
    let mut tree = Tree::default();
    let root = tree.push(NONE, "/", true, None);
    tree.push(root, "Some File.txt", false, Some((7, 9)));
    tree.write(&file, 5).unwrap();
    assert_eq!(Segment::open(&file).unwrap().len(), 2);
    let good = std::fs::read(&file).unwrap();
    let bad = tmp.path().join("bad");
    for i in 0..good.len() {
        let mut data = good.clone();
        data[i] ^= 0x10;
        std::fs::write(&bad, &data).unwrap();
        assert!(Segment::open(&bad).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData), "byte {i}");
        std::fs::write(&bad, &good[..i]).unwrap();
        assert!(Segment::open(&bad).is_err(), "cut at {i}");
    }
    std::fs::write(&bad, [&good[..], b"tail"].concat()).unwrap();
    assert!(Segment::open(&bad).is_err());
    // An empty index is a valid one.
    let empty = tmp.path().join("empty");
    Tree::default().write(&empty, 1).unwrap();
    let seg = Segment::open(&empty).unwrap();
    assert!(fast_query::search(&seg, &Changes::new(1), "a", 9, None, &never).is_empty());
    assert_eq!(seg.find(Path::new("/")), None);
}

#[test]
fn switching_leaves_only_the_new_format() {
    let _one = serial();
    let case = Case::new();
    case.build(false);
    assert_eq!(case.files(), ["index.bin"]);
    assert!(!needs_rebuild_as(&case.file, false));
    assert!(needs_rebuild_as(&case.file, true));
    let first = live_built(&case.file);
    case.build(true);
    assert_eq!(case.files(), ["c-000001.seg", "fast.json"]);
    assert!(live_built(&case.file) > first);
    assert!(!needs_rebuild_as(&case.file, true));
    assert!(needs_rebuild_as(&case.file, false));
    case.build(true);
    assert_eq!(case.files(), ["c-000002.seg", "fast.json"]);
    case.build(false);
    assert_eq!(case.files(), ["index.bin"]);
    assert_eq!(read_layer(&case.file, live_built(&case.file)).built, live_built(&case.file));
}

#[test]
fn cancelled_or_failed_builds_keep_the_index_in_use() {
    let _one = serial();
    let case = Case::new();
    case.build(false);
    let built = live_built(&case.file);
    let roots = std::slice::from_ref(&case.root);
    assert!(build_at(&case.file, roots, &[], true, &AtomicBool::new(true)).is_err());
    // The changes cannot be stored, so the new index is not put in use.
    let tree = Tree::default();
    assert!(write_fast(&tree, &case.file, |_, _| Err(io::ErrorKind::WouldBlock.into())).is_err());
    // Nor when the manifest cannot be written.
    std::fs::create_dir(case.dir().join("fast.json")).unwrap();
    assert!(write_fast(&tree, &case.file, |built, _| Ok(Changes::new(built))).is_err());
    std::fs::remove_dir(case.dir().join("fast.json")).unwrap();
    assert_eq!(case.files(), ["index.bin"]);
    assert_eq!(live_built(&case.file), built);
    assert_eq!(case.search("deep.txt", 9, None).len(), 1);
}

/// Every state a crash can leave while the fast index replaces the compact one.
#[test]
fn interrupted_publication_always_leaves_an_index() {
    let _one = serial();
    let case = Case::new();
    case.build(false);
    let compact = live_built(&case.file);
    // The files of the finished fast index, taken from another folder.
    let next = Case { root: case.root.clone(), file: case.dir().join("next/index.bin"), _tmp: tempfile::tempdir().unwrap() };
    let mut tree = Tree::default();
    let root = tree.push(NONE, "/new", true, None);
    tree.push(root, "only in the new one", false, Some((1, 1)));
    std::fs::create_dir_all(next.dir()).unwrap();
    std::fs::copy(&case.file, &next.file).unwrap();
    write_fast(&tree, &next.file, |built, _| Ok(initial_layer(built, HashMap::from([("v".into(), (1, 2))])))).unwrap();
    let built = live_built(&next.file);
    let old_is_used = |step: &str| {
        assert_eq!(live_built(&case.file), compact, "{step}");
        assert_eq!(case.search("deep.txt", 9, None).len(), 1, "{step}");
    };
    let whole = std::fs::read(next.dir().join("c-000001.seg")).unwrap();
    std::fs::write(case.dir().join("fast.part.1"), &whole[..whole.len() / 2]).unwrap();
    old_is_used("half written");
    std::fs::copy(next.dir().join("changes.json"), staged_changes(&case.file, built)).unwrap();
    old_is_used("changes staged");
    std::fs::copy(next.dir().join("c-000001.seg"), case.dir().join("c-000001.seg")).unwrap();
    old_is_used("segment in place, no manifest");
    // The manifest makes it current, with its own changes.
    std::fs::copy(next.dir().join("fast.json"), case.dir().join("fast.json")).unwrap();
    assert_eq!(live_built(&case.file), built);
    assert_eq!(read_layer(&case.file, built).journals["v"], (1, 2));
    assert_eq!(case.search("only in", 9, None).len(), 1);
    // The next start clears what is left; an unfinished file may still be
    // written by another process.
    assert!(!needs_rebuild_as(&case.file, true));
    let part = "fast.part.1".to_string();
    assert!(case.files().contains(&part) && !case.files().contains(&"index.bin".to_string()));
    let old = SystemTime::now() - STALE_AFTER - Duration::from_secs(60);
    std::fs::File::options().write(true).open(case.dir().join(&part)).unwrap().set_modified(old).unwrap();
    needs_rebuild_as(&case.file, true);
    assert!(!case.files().contains(&part));

    // The other way round: the compact one is newer, the fast one still there.
    std::fs::copy(case.dir().join("c-000001.seg"), next.dir().join("keep.seg")).unwrap();
    std::fs::copy(case.dir().join("fast.json"), next.dir().join("keep.json")).unwrap();
    case.build(false);
    std::fs::copy(next.dir().join("keep.seg"), case.dir().join("c-000001.seg")).unwrap();
    std::fs::copy(next.dir().join("keep.json"), case.dir().join("fast.json")).unwrap();
    assert_eq!(case.search("deep.txt", 9, None).len(), 1);
    assert!(!needs_rebuild_as(&case.file, false));
    assert!(!case.dir().join("fast.json").exists() && !case.dir().join("c-000001.seg").exists());
}

#[test]
fn a_damaged_fast_index_gives_way_and_is_built_again() {
    let _one = serial();
    let case = Case::new();
    case.build(false);
    let compact = std::fs::read(&case.file).unwrap();
    case.build(true);
    assert!(fast_format::looks_present(case.dir()));
    let seg = case.dir().join("c-000001.seg");
    let good = std::fs::read(&seg).unwrap();
    let manifest = case.dir().join("fast.json");
    let good_manifest = std::fs::read(&manifest).unwrap();
    // Another file, as after a restart: the mapped one must not change.
    let damage = |data: Option<&[u8]>| {
        fast_format::forget_cached();
        std::fs::remove_file(&seg).unwrap();
        if let Some(data) = data {
            std::fs::write(&seg, data).unwrap();
        }
        // A new manifest, or the segment already checked would be used.
        let mut m: serde_json::Value = serde_json::from_slice(&good_manifest).unwrap();
        m["built"] = (m["built"].as_u64().unwrap() + data.map_or(0, |d| d.len() as u64)).into();
        std::fs::write(&manifest, m.to_string()).unwrap();
    };
    for data in [Some(&good[..good.len() - 1]), Some(&good[..10]), Some(&[][..]), Some(&good[..])] {
        damage(data);
        assert!(open_live(&case.file).is_err());
        assert!(!fast_format::looks_present(case.dir()));
        assert!(needs_rebuild_as(&case.file, true));
        // Not deleted before there is something better.
        assert!(manifest.exists());
    }
    std::fs::write(&manifest, b"{ not json").unwrap();
    assert!(needs_rebuild_as(&case.file, true) && open_live(&case.file).is_err());
    // A compact index that is still there takes over.
    std::fs::write(&case.file, compact).unwrap();
    assert_eq!(case.search("deep.txt", 9, None).len(), 1);
    assert!(needs_rebuild_as(&case.file, true));
    case.build(true);
    assert_eq!(case.search("deep.txt", 9, None).len(), 1);
    assert_eq!(case.files(), ["c-000001.seg", "fast.json"]);
    // And without any index left, a build starts from nothing.
    fast_format::forget_cached();
    std::fs::remove_file(&seg).unwrap();
    std::fs::write(&manifest, b"").unwrap();
    case.build(true);
    assert_eq!(case.search("deep.txt", 9, None).len(), 1);
}

#[test]
fn the_default_config_is_written_as_before() {
    let json = |c: &Config| serde_json::to_string(c).unwrap();
    assert_eq!(json(&Config::default()), r#"{"excluded":[]}"#);
    let old: Config = serde_json::from_str(r#"{"excluded":["/x"]}"#).unwrap();
    assert!(!old.fast);
    let c = Config { fast: true, ..old };
    assert_eq!(serde_json::from_str::<Config>(&json(&c)).unwrap(), c);
}

// ------------------------------------------------------------ folder totals

/// Totals of the index as it is on disk now.
fn totals(case: &Case, layer: Changes, skip: Vec<PathBuf>) -> Option<IndexSizes> {
    IndexSizes::of_snapshot(open_live(&case.file).unwrap(), layer, skip)
}

/// Every folder under `root`: the index says what a walk says.
fn assert_totals_match(index: &IndexSizes, root: &Path) {
    let stop = AtomicBool::new(false);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        assert_eq!(index.total(&dir, &stop), crate::folder_sizes::measure(&dir, &stop), "{dir:?}");
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            }
        }
    }
}

#[test]
fn folder_totals_equal_the_walk() {
    let _one = serial();
    let case = Case::new();
    let root = &case.root;
    std::fs::write(root.join("a/.hidden"), [0; 11]).unwrap();
    std::fs::hard_link(root.join("a/x/y/deep.txt"), root.join("a/x/hard link")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("many"), root.join("a/to a folder")).unwrap();
        std::os::unix::fs::symlink(root.join("a/x/y/deep.txt"), root.join("a/to a file")).unwrap();
    }
    case.build(true);
    let index = totals(&case, Changes::default(), Vec::new()).unwrap();
    assert_totals_match(&index, root);
    let stop = AtomicBool::new(false);
    assert_eq!(index.total(&root.join("a/x"), &stop), Some(1801));
    assert_eq!(index.total(&root.join("nothing"), &stop), None);
    assert_eq!(index.total(&root.join("empty.txt"), &stop), None);

    // Names changed since, listed into the layer as the watcher does it.
    std::fs::remove_file(root.join("a/x/y/deep.txt")).unwrap();
    std::fs::rename(root.join("a/x/yy"), root.join("a/x/moved")).unwrap();
    std::fs::remove_dir_all(root.join("many/3")).unwrap();
    std::fs::create_dir_all(root.join("a/new/deeper")).unwrap();
    std::fs::write(root.join("a/new/deeper/f"), [0; 77]).unwrap();
    let seg = case.segment();
    let mut known = |d: &Path, base: bool| if base { seg.child_dirs(d) } else { HashSet::new() };
    let mut layer = Changes::new(seg.built);
    let changed = ["a", "a/x", "a/x/y", "many", "many/3"].map(|d| root.join(d)).to_vec();
    layer.apply_states(catchup::list_changed(changed, Vec::new(), &mut known, &|_| false, true));
    let index = totals(&case, layer.clone(), Vec::new()).unwrap();
    assert_totals_match(&index, root);
    assert_eq!(index.total(&root.join("many/3"), &stop), None);

    // Something inside is left out: no total for it and the folders above.
    let index = totals(&case, layer.clone(), vec![root.join("a/x")]).unwrap();
    for dir in [root.clone(), root.join("a"), root.join("a/x"), root.join("a/x/moved")] {
        assert_eq!(index.total(&dir, &stop), None, "{dir:?}");
    }
    assert!(index.total(&root.join("many"), &stop).is_some());
    // Stopped, overflowed, or the compact format.
    assert_eq!(index.total(&root.join("many"), &AtomicBool::new(true)), None);
    layer.overflow = true;
    assert!(totals(&case, layer, Vec::new()).is_none());
    case.build(false);
    assert!(totals(&case, Changes::default(), Vec::new()).is_none());
}

#[test]
fn names_without_sizes_give_no_total() {
    let _one = serial();
    let case = Case::new();
    let mut rec = Records::default();
    walk(&case.root, &[], &mut rec, &mut Vec::new(), &AtomicBool::new(false));
    rec.sort();
    write_fast(&Tree::from_records(&rec), &case.file, |built, _| Ok(Changes::new(built))).unwrap();
    let index = totals(&case, Changes::default(), Vec::new()).unwrap();
    assert_eq!(index.total(&case.root.join("a"), &AtomicBool::new(false)), None);
}

// ----------------------------------------------------------------- benches

use folderfox_core::bench;

/// Private and file-backed memory of this process in KiB, and the peak.
#[cfg(target_os = "linux")]
fn memory() -> [u64; 3] {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    ["RssAnon:", "RssFile:", "VmHWM:"].map(|key| {
        let line = text.lines().find_map(|l| l.strip_prefix(key)).unwrap_or("0");
        line.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0)
    })
}
#[cfg(not(target_os = "linux"))]
fn memory() -> [u64; 3] {
    [0; 3]
}

/// Paths like those of a home folder: words, numbers, a few extensions.
fn synthetic(entries: usize) -> Vec<(String, bool, (u64, u32))> {
    const WORDS: [&str; 24] = [
        "report", "Invoice", "photo", "IMG", "src", "module", "index", "test", "backup", "Project", "notes", "video",
        "cache", "config", "readme", "library", "Музыка", "Документ", "data", "export", "draft", "final", "icon", "theme",
    ];
    const EXT: [&str; 10] = ["txt", "jpg", "rs", "json", "PDF", "png", "mp4", "docx", "js", "so"];
    let mut rng = bench::Rng::new(7);
    let mut dirs = vec!["/data".to_string()];
    let mut out = vec![(dirs[0].clone(), true, (0, 1))];
    while out.len() < entries {
        let r = rng.next();
        let dir = &dirs[(rng.next() % dirs.len() as u64) as usize];
        let word = |n: u64| WORDS[(n % 24) as usize];
        let meta = (r >> 40, (r >> 32) as u32);
        // About one folder in eight, not too deep.
        if r >> 61 == 0 && dir.len() < 110 {
            let path = format!("{dir}/{}_{:x}", word(r), r >> 48 & 0xfff);
            dirs.push(path.clone());
            out.push((path, true, (0, meta.1)));
        } else {
            let ext = EXT[(r >> 8) as usize % 10];
            out.push((format!("{dir}/{}-{}_{:05}.{ext}", word(r), word(r >> 16), r >> 24 & 0xffff), false, meta));
        }
    }
    out
}

fn tree_of(paths: &[(String, bool, (u64, u32))]) -> Tree {
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let mut tree = Tree::default();
    for (path, is_dir, meta) in paths {
        let (parent, name) = path.rsplit_once('/').unwrap();
        let id = match ids.get(parent) {
            Some(&p) => tree.push(p, name, *is_dir, Some(*meta)),
            None => tree.push(NONE, path, *is_dir, Some(*meta)),
        };
        if *is_dir {
            ids.insert(path, id);
        }
    }
    tree
}

fn bench_queries(tag: &str, file: &Path, n: usize) {
    let layer = Changes::new(1);
    // Found often and hardly or never, for each length.
    let queries = [
        ("1_common", "e"), ("1_rare", "ж"), ("2_common", "re"), ("2_rare", "жж"), ("3_common", "rep"), ("3_rare", "qzx"),
        ("8_word", "invoice-"), ("8_rare", "report-q"), ("wild", "*_0123*.pdf"), ("path", "5/report"),
    ];
    let run = |q: &str, order| search_live(open_live(file).unwrap(), &layer, q, 2000, order).len();
    let fast = matches!(open_live(file).unwrap(), Snapshot::Fast(_));
    for (name, q) in queries {
        println!("\nBENCH-INFO index_{tag}_query_{name}_{n} hits={}", run(q, None));
        bench::measure(&format!("index_{tag}_query_{name}_{n}"), 30, None, || run(q, None));
    }
    for (name, by) in [("name", SortBy::Name), ("size", SortBy::Size), ("date", SortBy::Modified)] {
        for (len, q) in [("1", "e"), ("3", "rep"), ("8", "invoice-")] {
            if fast {
                let order = Some(Order { by, desc: true });
                bench::measure(&format!("index_{tag}_sort_{name}_{len}_{n}"), 15, None, || run(q, order));
            }
        }
    }
}

/// Entries of the synthetic tree (`FOLDERFOX_BENCH_ENTRIES`, a million).
fn bench_size() -> usize {
    std::env::var("FOLDERFOX_BENCH_ENTRIES").ok().and_then(|n| n.parse().ok()).unwrap_or(1_000_000)
}

/// One format per process, or the memory numbers mix.
fn bench_format(fast: bool) {
    let tag = if fast { "fast" } else { "compact" };
    let n = bench_size();
    let dir = bench::Dir::new("index");
    let file = dir.path().join("index.bin");
    let paths = synthetic(n);
    let raw: u64 = paths.iter().map(|p| p.0.len() as u64).sum();
    println!("\nBENCH-INFO index_{tag}_{n} mean_path={} mean_name={}", raw / n as u64, {
        paths.iter().map(|p| p.0.len() - p.0.rfind('/').unwrap() - 1).sum::<usize>() / n
    });
    bench::measure(&format!("index_{tag}_write_{n}"), 3, None, || {
        let layer = |built, _: &Changes| Ok(Changes::new(built));
        if fast {
            write_fast(&tree_of(&paths), &file, layer).unwrap();
        } else {
            let mut rec = Records::default();
            paths.iter().for_each(|(p, d, _)| rec.push(*d, p));
            rec.sort();
            write_index(&rec, &file, layer).unwrap();
        }
    });
    let bytes: u64 = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| ["bin", "seg"].iter().any(|x| e.path().extension().is_some_and(|y| y == *x)))
        .map(|e| e.metadata().unwrap().len())
        .sum();
    println!("\nBENCH-INFO index_{tag}_{n} disk_bytes={bytes}");
    drop(paths);
    let before = memory();
    bench_queries(tag, &file, n);
    let after = memory();
    println!("\nBENCH-INFO index_{tag}_{n} after_queries anon_kib={} (before {}) file_kib={} (before {})", after[0], before[0], after[1], before[1]);
}

#[test]
#[ignore]
fn bench_index_compact() {
    bench_format(false);
}

#[test]
#[ignore]
fn bench_index_fast() {
    bench_format(true);
}

/// A folder total from the index against the walk of the same files.
#[test]
#[ignore]
fn bench_folder_total() {
    let dir = bench::Dir::new("index-total");
    let root = dir.path().join("tree");
    let (files, bytes) = bench::text_tree(&root);
    let file = dir.path().join("index").join("index.bin");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    build_at(&file, std::slice::from_ref(&root), &[], true, &AtomicBool::new(false)).unwrap();
    let index = IndexSizes::of_snapshot(open_live(&file).unwrap(), Changes::default(), Vec::new()).unwrap();
    let stop = AtomicBool::new(false);
    bench::measure(&format!("index_folder_total_{}k_files", files / 1000), 30, None, || {
        assert_eq!(index.total(&root, &stop), Some(bytes));
    });
    crate::folder_sizes::set_enabled(false);
    bench::measure(&format!("walk_folder_total_{}k_files", files / 1000), 10, None, || {
        assert_eq!(crate::folder_sizes::measure(&root, &stop), Some(bytes));
    });
}

/// Real files: the walk with and without reading sizes and dates.
#[test]
#[ignore]
fn bench_index_walk() {
    let dir = bench::Dir::new("index-walk");
    let root = dir.path().join("tree");
    let n = bench_size().min(100_000);
    for (path, is_dir, _) in synthetic(n) {
        let path = root.join(path.trim_start_matches('/'));
        if is_dir {
            let _ = std::fs::create_dir_all(path);
        } else {
            let _ = std::fs::File::create(path);
        }
    }
    for (tag, fast) in [("compact", false), ("fast", true)] {
        let file = dir.path().join(tag).join("index.bin");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        bench::measure(&format!("index_{tag}_build_{n}"), 5, None, || {
            build_at(&file, std::slice::from_ref(&root), &[], fast, &AtomicBool::new(false)).unwrap();
        });
    }
}

/// Reads an index written by another process and searches it: what a fresh
/// start costs. `FOLDERFOX_BENCH_INDEX` is its folder; without it, one is made.
#[test]
#[ignore]
fn bench_index_memory() {
    let Some(dir) = std::env::var_os("FOLDERFOX_BENCH_INDEX").map(PathBuf::from) else {
        return println!("\nBENCH-SKIP index_memory: FOLDERFOX_BENCH_INDEX is not set");
    };
    let file = dir.join("index.bin");
    if let Some(format) = std::env::var_os("FOLDERFOX_BENCH_WRITE") {
        let paths = synthetic(bench_size());
        let layer = |built, _: &Changes| Ok(Changes::new(built));
        let source = memory();
        if format == "fast" {
            let tree = tree_of(&paths);
            drop(paths);
            write_fast(&tree, &file, layer).unwrap();
        } else {
            let mut rec = Records::default();
            paths.iter().for_each(|(p, d, _)| rec.push(*d, p));
            drop(paths);
            rec.sort();
            write_index(&rec, &file, layer).unwrap();
        }
        println!("\nBENCH-INFO index_write_memory source_anon_kib={} peak_kib={}", source[0], memory()[2]);
        return;
    }
    let start = memory();
    let t = std::time::Instant::now();
    let live = open_live(&file).unwrap();
    let opened = t.elapsed();
    drop(live);
    let open = memory();
    for _ in 0..100 {
        search_live(open_live(&file).unwrap(), &Changes::new(1), "rep", 2000, None);
    }
    let end = memory();
    println!(
        "\nBENCH-INFO index_memory open_ms={:.1} anon_kib start={} open={} after_100_queries={} file_kib start={} open={} after={} peak_kib={}",
        opened.as_secs_f64() * 1e3, start[0], open[0], end[0], start[1], open[1], end[1], end[2]
    );
}

// ------------------------------------------------------------ MFT builds

#[test]
fn an_mft_build_fills_both_formats_and_unknown_sizes_claim_no_total() {
    use super::built::Built;
    let _one = serial();
    let sep = std::path::MAIN_SEPARATOR;
    let tmp = tempfile::tempdir().unwrap();
    let walked = tmp.path().join("walked");
    std::fs::create_dir_all(&walked).unwrap();
    std::fs::write(walked.join("w.txt"), b"abc").unwrap();
    let root = format!("{sep}mftvol");
    let names = format!("{sep}namesvol");
    let mft = crate::ntfs_scan::sample();
    for fast in [true, false] {
        let file = tmp.path().join(format!("{fast}")).join("index.bin");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let skip = [PathBuf::from(format!("{root}{sep}skipped"))];
        let mut out = Built::new(fast);
        out.add_mft(&root, &mft, &skip);
        out.add_names(&names, &[], |push| {
            push(&format!("{names}{sep}d{sep}f"), false);
            push(&format!("{names}{sep}d"), true);
        });
        out.walk(std::slice::from_ref(&walked), &[]);
        out.write_at(&file, HashMap::new()).unwrap();
        let idx = open_live(&file).unwrap();
        let Snapshot::Fast(seg) = idx else {
            assert!(!fast);
            assert_eq!(Index::open(&file).unwrap().meta.records, 9);
            continue;
        };
        assert!(fast);
        let entry = |p: String| seg.find(Path::new(&p)).map(|i| seg.meta(i));
        assert_eq!(entry(format!("{root}{sep}d{sep}a")), Some(Some((10, 300))));
        assert_eq!(entry(format!("{root}{sep}nodata")), Some(None));
        assert_eq!(entry(format!("{root}{sep}skipped{sep}x")), None);
        assert_eq!(entry(format!("{names}{sep}d{sep}f")), Some(None));
        assert!(entry(format!("{}{sep}w.txt", walked.display())).unwrap().is_some());
        // The change layer takes the figure of the walk's own time of build.
        let sizes = IndexSizes::of_snapshot(Snapshot::Fast(seg), Changes::new(1), Vec::new()).unwrap();
        let stop = AtomicBool::new(false);
        assert_eq!(sizes.total(Path::new(&format!("{root}{sep}d")), &stop), Some(10));
        assert_eq!(sizes.total(Path::new(&root), &stop), None, "one size is not known");
        assert_eq!(sizes.total(Path::new(&names), &stop), None);
    }
}

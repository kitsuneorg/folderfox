//! Tests of the file index.

use super::*;

/// Snapshot hits without the entries that are gone, plus the matching
/// entries of changed folders (first, as they are the newest).
fn merge_changes(
    base: Vec<(PathBuf, bool)>,
    query: &str,
    limit: usize,
    changes: &Changes,
    cancelled: &dyn Fn() -> bool,
) -> Vec<(PathBuf, bool)> {
    let q = crate::fold::fold_for_search(query.trim());
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }
    let whole_path = q.contains(['/', '\\']);
    let wild = q.contains(['*', '?']);
    let q_norm = if whole_path { q.replace('\\', "/") } else { q };
    let mut out = Vec::with_capacity(base.len().min(limit));
    let mut seen: HashSet<String> = HashSet::new();
    for (n, (path, is_dir)) in changes.entries().enumerate() {
        if out.len() >= limit || (n % 4096 == 0 && cancelled()) {
            return out;
        }
        if path_matches_query(&path.to_string_lossy(), &q_norm, whole_path, wild)
            && seen.insert(crate::index_changes::key(&path.to_string_lossy()))
        {
            out.push((path, is_dir));
        }
    }
    for (path, is_dir) in base {
        if out.len() >= limit {
            break;
        }
        if changes.visible(&path) && seen.insert(crate::index_changes::key(&path.to_string_lossy())) {
            out.push((path, is_dir));
        }
    }
    out
}

fn search_in(idx: &mut Index, query: &str, limit: usize, cancelled: &dyn Fn() -> bool) -> Result<Vec<(PathBuf, bool)>, String> {
    let q = crate::fold::fold_for_search(query.trim());
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let whole_path = q.contains(['/', '\\']);
    let wild = q.contains(['*', '?']);
    let q_norm = if whole_path { q.replace('\\', "/") } else { q.clone() };
    let mut candidates = candidate_blocks(idx, &q)?;
    if cfg!(windows) && whole_path && q.contains('/') {
        let q_bs = q.replace('/', "\\");
        let extra = candidate_blocks(idx, &q_bs)?;
        if !extra.is_empty() {
            candidates.extend(extra);
            candidates.sort_unstable();
            candidates.dedup();
        }
    }
    let mut out = Vec::new();
    for b in candidates {
        if cancelled() {
            break;
        }
        let raw = idx.block(b as usize).map_err(|e| e.to_string())?;
        for rec in raw.split(|&x| x == 0).filter(|r| r.len() > 1) {
            let path = String::from_utf8_lossy(&rec[1..]);
            if path_matches_query(&path, &q_norm, whole_path, wild) {
                out.push((PathBuf::from(path.into_owned()), rec[0] == b'd'));
                if out.len() >= limit {
                    return Ok(out);
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::{merge_changes, search_in};
    use core::prelude::v1::test;

    fn records(paths: &[(&str, bool)]) -> Records {
        let mut r = Records::default();
        for (p, d) in paths {
            r.push(*d, p);
        }
        r.sort();
        r
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn rename_subtree_cleanup_keeps_siblings_and_dedup_in_sync() {
        let mut watched_inodes: HashMap<PathBuf, (u64, u64)> = HashMap::new();
        let mut watched_set: HashSet<(u64, u64)> = HashSet::new();
        let root = PathBuf::from("/tmp/watch/dir");
        let child = root.join("sub");
        let sibling = PathBuf::from("/tmp/watch/dir2");
        watched_inodes.insert(root.clone(), (1, 10));
        watched_inodes.insert(child.clone(), (1, 11));
        watched_inodes.insert(sibling.clone(), (1, 12));
        watched_set.extend([(1, 10), (1, 11), (1, 12)]);

        let (removed, dropped) = remove_watched_subtree(&root, &mut watched_inodes, &mut watched_set);
        assert_eq!(dropped, 2);
        assert_eq!(removed.len(), 2);
        assert!(!watched_inodes.contains_key(&root));
        assert!(!watched_inodes.contains_key(&child));
        assert!(!watched_set.contains(&(1, 10)));
        assert!(!watched_set.contains(&(1, 11)));
        // Component-wise prefix check must not drop `/tmp/watch/dir2`.
        assert_eq!(watched_inodes.get(&sibling), Some(&(1, 12)));
        assert!(watched_set.contains(&(1, 12)));

        // Re-removing the same prefix or a missing path is a no-op.
        let (removed2, dropped2) = remove_watched_subtree(&root, &mut watched_inodes, &mut watched_set);
        assert!(removed2.is_empty());
        assert_eq!(dropped2, 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn handle_rename_watches_retracks_moved_directory_and_replaces_stale_dest() {
        let tmp = tempfile::tempdir().unwrap();
        let from = tmp.path().join("from");
        let from_sub = from.join("sub");
        let to = tmp.path().join("to");
        std::fs::create_dir_all(&from_sub).unwrap();
        std::fs::create_dir_all(&to).unwrap();

        let (tx, _rx) = std::sync::mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        })
        .unwrap();
        let mut watched_inodes: HashMap<PathBuf, (u64, u64)> = HashMap::new();
        let mut watched_set: HashSet<(u64, u64)> = HashSet::new();
        let before_watched = WATCHED.load(Ordering::Relaxed);
        watch_tree(&mut watcher, tmp.path(), &mut watched_inodes, &mut watched_set);
        let from_ino = path_dev_ino(&from).unwrap();
        let sub_ino = path_dev_ino(&from_sub).unwrap();
        let old_to_ino = path_dev_ino(&to).unwrap();
        assert_eq!(watched_inodes.get(&from), Some(&from_ino));
        assert_eq!(watched_inodes.get(&from_sub), Some(&sub_ino));
        assert_eq!(watched_inodes.get(&to), Some(&old_to_ino));

        // Simulate `mv from to` (replacing empty `to`).
        std::fs::remove_dir(&to).unwrap();
        std::fs::rename(&from, &to).unwrap();
        let to_sub = to.join("sub");

        handle_rename_watches(
            notify::event::RenameMode::Both,
            &[from.clone(), to.clone()],
            &mut watcher,
            &mut watched_inodes,
            &mut watched_set,
        );
        assert!(!watched_inodes.contains_key(&from));
        assert!(!watched_inodes.contains_key(&from_sub));
        assert!(!watched_set.contains(&old_to_ino));
        assert_eq!(watched_inodes.get(&to), Some(&from_ino));
        assert_eq!(watched_inodes.get(&to_sub), Some(&sub_ino));
        assert!(watched_set.contains(&from_ino));
        assert!(watched_set.contains(&sub_ino));

        // Cleanup global counter change from this test.
        let (_, dropped) = remove_watched_subtree(tmp.path(), &mut watched_inodes, &mut watched_set);
        decrement_watched(dropped);
        let _ = before_watched;
    }

    #[test]
    fn publishes_layer_only_after_successful_rename() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.bin");
        let records = records(&[("/child", false)]);
        let journals = HashMap::from([("volume".to_string(), (111, 222))]);
        write_index(&records, &file, |built, _| Ok(initial_layer(built, journals.clone()))).unwrap();
        let built = Index::open(&file).unwrap().meta.built;
        let next = initial_layer(built + 1, HashMap::from([("volume".to_string(), (111, 333))]));
        assert!(publish_index(&file, &dir.path().join("missing"), &next).is_err());
        assert_eq!(Index::open(&file).unwrap().meta.built, built);
        assert_eq!(read_layer(&file, built).journals, journals);
        assert!(!staged_changes(&file, next.built).exists());
    }

    #[test]
    fn another_process_can_load_journals_before_layer_promotion() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.bin");
        let journals = HashMap::from([("volume".to_string(), (555, 777))]);
        // Force promotion to fail after a successful index rename.
        std::fs::create_dir(dir.path().join("changes.json")).unwrap();
        write_index(&Records::default(), &file, |built, _| Ok(initial_layer(built, journals.clone()))).unwrap();
        let built = Index::open(&file).unwrap().meta.built;
        assert_eq!(read_layer(&file, built).journals, journals);
        std::fs::remove_dir(dir.path().join("changes.json")).unwrap();
        write_changes(&dir.path().join("changes.json"), &Changes::new(built - 1)).unwrap();
        assert_eq!(read_layer(&file, built).journals, journals);
        std::fs::rename(staged_changes(&file, built), dir.path().join("changes.json")).unwrap();
        assert_eq!(read_layer(&file, built).journals, journals);
    }

    #[test]
    fn failed_layer_staging_keeps_previous_index_and_journals() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.bin");
        let journals = HashMap::from([("volume".to_string(), (111, 222))]);
        write_index(&Records::default(), &file, |built, _| Ok(initial_layer(built, journals.clone()))).unwrap();
        let built = Index::open(&file).unwrap().meta.built;
        let tmp = dir.path().join("temporary");
        std::fs::write(&tmp, b"new").unwrap();
        std::fs::create_dir(staged_changes(&file, built + 1)).unwrap();
        assert!(publish_index(&file, &tmp, &Changes::new(built + 1)).is_err());
        assert_eq!(Index::open(&file).unwrap().meta.built, built);
        assert_eq!(read_layer(&file, built).journals, journals);
    }

    #[test]
    fn rejects_unrepresentable_build_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.bin");
        write_index(&Records::default(), &file, |built, _| Ok(Changes::new(built))).unwrap();
        let mut data = std::fs::read(&file).unwrap();
        data[24..32].copy_from_slice(&u64::MAX.to_le_bytes());
        std::fs::write(&file, data).unwrap();
        assert!(Index::open(&file).is_err_and(|e| e.kind() == io::ErrorKind::InvalidData));
    }

    #[cfg(not(windows))]
    #[test]
    fn rescan_replaces_only_its_own_sweep_entries() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("dirs.tsv");
        write_dir_times(&f, None, &[(1, "/a".into()), (1, "/a/old".into()), (5, "/abc".into())]).unwrap();
        write_dir_times(&f, Some(Path::new("/a")), &[(2, "/a".into()), (3, "/a/new".into())]).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "5\t/abc\n2\t/a\n3\t/a/new\n");
        write_dir_times(&f, Some(Path::new("/a")), &[]).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "5\t/abc\n");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fsevents_never_starts_at_the_system_root() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(default_roots().as_slice(), std::slice::from_ref(&home));
        assert_ne!(home, Path::new("/"));
        assert!(skip_dir(&home.join(".Trash/old"), &pruned_paths()));
        assert!(!skip_dir(&home.join("Documents"), &pruned_paths()));
    }

    #[cfg(windows)]
    #[test]
    fn watcher_skips_system_subtrees() {
        assert!(skip_dir(Path::new(r"C:\$RECYCLE.bin\S-1-5\nested"), &[]));
        assert!(skip_dir(Path::new("C:/System Volume Information/sub"), &[]));
        assert!(!skip_dir(Path::new(r"C:\Users\Me\$Recycle.Bin.backup"), &[]));
    }

    #[test]
    fn refresh_blocks_reuse_and_evict() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.bin");
        let mut r = records(&[("/alpha/sub", true), ("/alpha/sub/deep", true), ("/alpha/file", false), ("/beta/other", true)]);
        for i in 0..BLOCK * RefreshBlocks::LIMIT {
            r.push(false, &format!("/z/{i:05}"));
        }
        r.sort();
        write_index(&r, &file, |built, _| Ok(Changes::new(built))).unwrap();
        let mut idx = Index::open(&file).unwrap();
        let mut cache = RefreshBlocks::default();
        for (dir, child) in [("/alpha", "sub"), ("/beta", "other"), ("/alpha/", "sub")] {
            assert_eq!(base_child_dirs(&mut idx, &mut cache, Path::new(dir)), HashSet::from([child.to_owned()]));
        }
        assert_eq!(cache.recent.len(), 1);
        for id in 1..RefreshBlocks::LIMIT {
            cache.read(&mut idx, id).unwrap();
        }
        cache.read(&mut idx, 0).unwrap();
        cache.read(&mut idx, RefreshBlocks::LIMIT).unwrap();
        assert_eq!(cache.recent.len(), RefreshBlocks::LIMIT);
        assert!(cache.recent.iter().all(|(id, _)| *id != 1));
        assert!(cache.read(&mut idx, usize::MAX).is_err());
        assert_eq!(cache.read(&mut idx, 0).unwrap().as_ref(), idx.block(0).unwrap());
        assert_eq!(cache.bytes, cache.recent.iter().map(|(_, raw)| raw.capacity()).sum::<usize>());
    }

    #[test]
    fn refresh_blocks_sparse() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.bin");
        let mut r = Records::default();
        for i in 0..257 * BLOCK {
            r.push(i % BLOCK == 0, &format!("/tree/{i:06}"));
        }
        write_index(&r, &file, |built, _| Ok(Changes::new(built))).unwrap();
        let mut idx = Index::open(&file).unwrap();
        let mut cache = RefreshBlocks::default();
        // A coprime stride visits every block twice, with adjacent hits.
        for i in 0..514 {
            let id = (i * 73) % 257;
            let expected = idx.block(id).unwrap();
            for _ in 0..2 {
                assert_eq!(cache.read(&mut idx, id).unwrap().as_ref(), expected);
            }
            assert!(cache.bytes <= RefreshBlocks::MAX_BYTES);
            assert!(cache.recent.len() <= RefreshBlocks::LIMIT);
        }
        let expected = (0..257).map(|i| format!("{:06}", i * BLOCK)).collect::<HashSet<_>>();
        assert_eq!(base_child_dirs(&mut idx, &mut cache, Path::new("/tree")), expected);
    }

    #[test]
    fn refresh_blocks_errors_and_oversize() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.bin");
        let mut r = Records::default();
        for size in [5000, 5000, 9000] {
            let path = "x".repeat(size);
            for _ in 0..BLOCK {
                r.push(false, &path);
            }
        }
        write_index(&r, &file, |built, _| Ok(Changes::new(built))).unwrap();
        let mut idx = Index::open(&file).unwrap();
        let mut cache = RefreshBlocks::default();
        cache.read(&mut idx, 0).unwrap();
        let bytes = cache.bytes;
        assert!(bytes > 0 && bytes <= RefreshBlocks::MAX_BYTES);
        // A short read must leave the LRU intact and allow a retry.
        let empty = tempfile::tempfile().unwrap();
        let original = std::mem::replace(&mut idx.file, empty);
        assert_eq!(cache.read(&mut idx, 1).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(cache.bytes, bytes);
        assert_eq!(cache.recent[0].0, 0);
        assert!(cache.read(&mut idx, 0).is_ok());
        idx.file = original;
        assert_eq!(cache.read(&mut idx, 1).unwrap().as_ref(), idx.block(1).unwrap());
        assert_eq!(cache.recent.len(), 1);
        assert_eq!(cache.recent[0].0, 1);
        let large = cache.read(&mut idx, 2).unwrap();
        assert!(matches!(large, std::borrow::Cow::Owned(_)));
        assert_eq!(large.as_ref(), idx.block(2).unwrap());
        assert_eq!(cache.recent.len(), 1);
        assert_eq!(cache.recent[0].0, 1);
        assert_eq!(cache.bytes, cache.recent[0].1.capacity());
    }

    #[test]
    fn varints_round_trip() {
        let mut b = Vec::new();
        for v in [0, 1, 127, 128, 300, u32::MAX] {
            varint(&mut b, v);
        }
        let mut pos = 0;
        let back: Vec<u32> = std::iter::from_fn(|| read_varint(&b, &mut pos)).collect();
        assert_eq!(back, [0, 1, 127, 128, 300, u32::MAX]);
    }

    #[test]
    fn builds_and_searches() {
        let dir = std::env::temp_dir().join(format!("folderfox-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("index.bin");
        // Enough paths for many blocks.
        let mut paths: Vec<(String, bool)> = (0..2000).map(|i| (format!("/data/set{}/file{i}.txt", i % 7), false)).collect();
        paths.push(("/home/me/Проекты/FolderFox".into(), true));
        paths.push(("/home/me/Проекты/FolderFox/README.md".into(), false));
        paths.push(("/home/me/notes/folderfox-ideas.txt".into(), false));
        let refs: Vec<(&str, bool)> = paths.iter().map(|(p, d)| (p.as_str(), *d)).collect();
        write_index(&records(&refs), &file, |built, _| Ok(Changes::new(built))).unwrap();
        let mut idx = Index::open(&file).unwrap();
        assert_eq!(idx.meta.records, 2003);
        let never = || false;
        let names = |r: Vec<(PathBuf, bool)>| r.into_iter().map(|(p, _)| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
        let found = names(search_in(&mut idx, "FOLDERFOX", 100, &never).unwrap());
        assert_eq!(found, ["/home/me/notes/folderfox-ideas.txt", "/home/me/Проекты/FolderFox"]);
        let found = search_in(&mut idx, "folderfox", 100, &never).unwrap();
        assert!(found.iter().any(|(p, d)| *d && p.ends_with("FolderFox")));
        // Whole-path query, Cyrillic, wildcard, short query, missing trigram.
        assert_eq!(names(search_in(&mut idx, "проекты/folderfox/read", 10, &never).unwrap()), ["/home/me/Проекты/FolderFox/README.md"]);
        assert_eq!(search_in(&mut idx, "file1999.txt", 10, &never).unwrap().len(), 1);
        assert_eq!(search_in(&mut idx, "*.md", 10, &never).unwrap().len(), 1);
        assert_eq!(search_in(&mut idx, "e1", 5, &never).unwrap().len(), 5);
        assert!(search_in(&mut idx, "zzzqqq", 10, &never).unwrap().is_empty());
        // Compressed: well below the raw size of the paths.
        let raw: usize = paths.iter().map(|(p, _)| p.len() + 2).sum();
        assert!(std::fs::metadata(&file).unwrap().len() < raw as u64, "not compressed");
        // Rewriting from the index itself keeps everything.
        let all = idx.all_records().unwrap();
        assert_eq!(all.spans.len(), 2003);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `cargo test index_real -- --ignored --nocapture`: speed and size on /usr.
    #[test]
    #[ignore]
    fn index_real_tree() {
        let dir = std::env::temp_dir().join(format!("folderfox-index-real-{}", std::process::id()));
        let file = dir.join("index.bin");
        let t = std::time::Instant::now();
        let mut rec = Records::default();
        walk(Path::new("/usr"), &[], &mut rec, &mut Vec::new(), &AtomicBool::new(false));
        let walked = t.elapsed();
        rec.sort();
        write_index(&rec, &file, |built, _| Ok(Changes::new(built))).unwrap();
        let built = t.elapsed();
        let raw: usize = rec.data.len() + rec.spans.len();
        let size = std::fs::metadata(&file).unwrap().len();
        let mut idx = Index::open(&file).unwrap();
        let t2 = std::time::Instant::now();
        let hits = search_in(&mut idx, "python", 2000, &|| false).unwrap().len();
        let q1 = t2.elapsed();
        let t3 = std::time::Instant::now();
        let hits2 = search_in(&mut idx, "libssl", 2000, &|| false).unwrap().len();
        let q2 = t3.elapsed();
        eprintln!(
            "paths {} walk {walked:?} total {built:?} raw {raw} index {size} ({:.0}%) | python {hits} in {q1:?} | libssl {hits2} in {q2:?}",
            rec.spans.len(),
            size as f64 * 100.0 / raw as f64
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn under_matches_whole_components() {
        assert!(under("/a/b", "/a"));
        assert!(under("/a", "/a/"));
        assert!(!under("/ab", "/a"));
        #[cfg(windows)]
        assert!(under("C:\\x\\y", "C:\\x"));
    }

    #[test]
    fn walks_with_exclusions() {
        let dir = std::env::temp_dir().join(format!("folderfox-index-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("keep/sub")).unwrap();
        std::fs::create_dir_all(dir.join("skip/sub")).unwrap();
        std::fs::write(dir.join("keep/sub/a.txt"), "").unwrap();
        std::fs::write(dir.join("skip/sub/b.txt"), "").unwrap();
        let mut rec = Records::default();
        walk(&dir, &[dir.join("skip")], &mut rec, &mut Vec::new(), &AtomicBool::new(false));
        let all: Vec<String> = (0..rec.spans.len()).map(|i| String::from_utf8_lossy(&rec.get(i)[1..]).into_owned()).collect();
        assert!(all.iter().any(|p| p.ends_with("a.txt")));
        assert!(!all.iter().any(|p| p.contains("skip")), "{all:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mft_paths_follow_exclusions() {
        let skip = vec![PathBuf::from("/data/skip")];
        assert!(keeps("/data/keep/a.txt", &skip));
        assert!(!keeps("/data/skip", &skip));
        assert!(!keeps("/data/skip/sub/b.txt", &skip));
        assert!(keeps("/data/skipped.txt", &skip));
        if cfg!(windows) {
            assert!(!keeps(r"C:\$Recycle.Bin\x", &[]));
        }
    }

    #[test]
    fn open_rejects_corrupt_and_truncated_buffers() {
        let dir = std::env::temp_dir().join(format!("folderfox-index-bad-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        for (name, bytes) in [
            ("short.bin", b"FNR".as_slice()),
            ("bad-magic.bin", b"XXXX\x01\x00\x00\x00\x00\x00\x00\x00".as_slice()),
            ("bad-footer.bin", b"FNRI\x02\x00\x00\x00\xff\xff\xff\xff\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00".as_slice()),
        ] {
            let p = dir.join(name);
            std::fs::write(&p, bytes).unwrap();
            assert!(Index::open(&p).is_err(), "{name} should fail cleanly");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changes_hide_gone_hits_and_add_new_ones() {
        use crate::index_changes::{Child, DirState, key};
        let base = vec![(PathBuf::from("/g/old.dem"), false), (PathBuf::from("/g/deleted.dem"), false)];
        let mut c = Changes::new(1);
        c.dirs.insert(
            key("/g"),
            DirState {
                path: "/g".into(),
                mtime: 0,
                children: Some(vec![
                    Child { name: "new.dem".into(), is_dir: false, meta: None },
                    Child { name: "old.dem".into(), is_dir: false, meta: None },
                ]),
            },
        );
        let hits = merge_changes(base, ".dem", 10, &c, &|| false);
        let paths: Vec<_> = hits.iter().map(|h| h.0.clone()).collect();
        assert!(paths.contains(&PathBuf::from("/g/new.dem")));
        assert!(paths.contains(&PathBuf::from("/g/old.dem")));
        assert!(!paths.contains(&PathBuf::from("/g/deleted.dem")));
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn compact_index_matches_diacritics_and_yo() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("index.bin");
        let r = records(&[
            ("/docs/Café Résumé.pdf", false),
            ("/docs/Отчёт за год.docx", false),
            ("/docs/привет мир.txt", false),
        ]);
        write_index(&r, &file, |built, _| Ok(Changes::new(built))).unwrap();
        let mut idx = Index::open(&file).unwrap();
        let never = || false;

        let hits = search_in(&mut idx, "cafe resume", 10, &never).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].0.ends_with("Café Résumé.pdf"));

        let hits = search_in(&mut idx, "отчет", 10, &never).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].0.ends_with("Отчёт за год.docx"));

        let flipped = crate::fold::flip_en_ru_layout("ghbdtn").unwrap();
        let hits = search_in(&mut idx, &flipped, 10, &never).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].0.ends_with("привет мир.txt"));
    }

    #[test]
    fn skip_build_dirs_toggle_controls_walk_and_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let target = dir.path().join("target");
        let node_modules = dir.path().join("node_modules");
        let git = dir.path().join(".git");
        let dist = dir.path().join("dist");
        let build = dir.path().join("build");
        let venv = dir.path().join(".venv");
        let pycache = dir.path().join("__pycache__");
        for d in [&src, &target, &node_modules, &git, &dist, &build, &venv, &pycache] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("item.txt"), b"x").unwrap();
        }
        // Regular file named `build` must still be indexed even when skip_build_dirs is true.
        std::fs::write(src.join("build"), b"script").unwrap();

        let mut with_builds = Records::default();
        walk_with_opts(dir.path(), &[], false, &mut with_builds, &mut Vec::new(), &AtomicBool::new(false));
        let all_paths: Vec<String> = (0..with_builds.spans.len())
            .map(|i| String::from_utf8_lossy(&with_builds.get(i)[1..]).into_owned())
            .collect();
        assert!(all_paths.iter().any(|p| p.contains("target")));
        assert!(all_paths.iter().any(|p| p.contains("node_modules")));
        assert!(all_paths.iter().any(|p| p.contains("__pycache__")));

        let mut without_builds = Records::default();
        walk_with_opts(dir.path(), &[], true, &mut without_builds, &mut Vec::new(), &AtomicBool::new(false));
        let filtered_paths: Vec<String> = (0..without_builds.spans.len())
            .map(|i| String::from_utf8_lossy(&without_builds.get(i)[1..]).into_owned())
            .collect();
        assert!(filtered_paths.iter().any(|p| p.ends_with("src/item.txt") || p.ends_with("src\\item.txt")));
        assert!(filtered_paths.iter().any(|p| p.ends_with("src/build") || p.ends_with("src\\build")));
        for name in BUILD_DIR_NAMES {
            assert!(
                !filtered_paths.iter().any(|p| p.ends_with(&format!("{name}/item.txt")) || p.ends_with(&format!("{name}\\item.txt"))),
                "should skip dir {name}: {filtered_paths:?}"
            );
        }

        assert!(keeps_with_opts("/proj/node_modules/a.js", &[], false, false));
        assert!(!keeps_with_opts("/proj/node_modules/a.js", &[], true, false));
        assert!(keeps_with_opts("/proj/src/main.rs", &[], true, false));
        assert!(keeps_with_opts("/proj/src/build", &[], true, false));
        assert!(!keeps_with_opts("/proj/src/build", &[], true, true));
    }

    #[test]
    fn windows_default_exclusions_leave_user_folders_searchable() {
        let excluded = pruned_paths_for_windows(
            Some(Path::new("C:/Windows")),
            Some(Path::new("C:/ProgramData")),
            Some(Path::new("C:/Users/Alice/AppData/Local")),
        );
        assert!(excluded.iter().any(|p| p.ends_with("Prefetch")));
        assert!(excluded.iter().any(|p| p.ends_with("WinSxS")));
        assert!(excluded.iter().any(|p| p.ends_with("SoftwareDistribution")));
        assert!(excluded.iter().any(|p| p.ends_with("Temp")));
        assert!(excluded.iter().any(|p| p.ends_with("Caches")));
        for user_dir in [
            "C:/Users/Alice/Documents/report.pdf",
            "C:/Users/Alice/Desktop/notes.txt",
            "C:/Users/Alice/Downloads/archive.zip",
        ] {
            assert!(!excluded.iter().any(|e| Path::new(user_dir).starts_with(e)), "{user_dir} should stay indexed");
        }
    }

    #[test]
    fn config_skip_build_dirs_defaults_false_on_missing_field() {
        let cfg: Config = serde_json::from_str(r#"{"excluded":[]}"#).unwrap();
        assert!(!cfg.skip_build_dirs);
        let cfg: Config = serde_json::from_str(r#"{"excluded":[],"skip_build_dirs":true}"#).unwrap();
        assert!(cfg.skip_build_dirs);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod inotify_budget_tests {
    use super::super::*;

    #[test]
    fn inotify_budget_env_and_limit() {
        // Environment override wins when positive and is capped at 1M.
        assert_eq!(inotify_budget_from(Some("1000"), Some("524288")), 1000);
        assert_eq!(inotify_budget_from(Some("5000000"), Some("524288")), 1_000_000);
        // Invalid env values fall back to the quarter-of-system-limit rule.
        assert_eq!(inotify_budget_from(Some("0"), Some("65536")), 16_384);
        assert_eq!(inotify_budget_from(Some("-5"), Some("65536")), 16_384);
        assert_eq!(inotify_budget_from(Some("abc"), Some("65536")), 16_384);
        // Quarter of max_user_watches, clamped to 512..=65536.
        assert_eq!(inotify_budget_from(None, Some("65536")), 16_384);
        assert_eq!(inotify_budget_from(None, Some("10000")), 2500);
        assert_eq!(inotify_budget_from(None, Some("1000")), 512);
        assert_eq!(inotify_budget_from(None, Some("524288")), 65_536);
        // Unreadable/unparsable file falls back to 8192.
        assert_eq!(inotify_budget_from(None, None), 8192);
        assert_eq!(inotify_budget_from(None, Some("garbage")), 8192);
    }
}

#[cfg(test)]
mod watch_cmd_tests {
    use super::super::*;

    #[test]
    fn watch_cmd_unwatch_and_rewatch_real_notify_watcher() {
        let dir = std::env::temp_dir().join(format!("folderfox-watch-cmd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let (tx, rx) = std::sync::mpsc::channel::<WatchCmd>();
        let worker = std::thread::spawn(move || {
            let mut watcher = notify::recommended_watcher(|_| {}).expect("recommended_watcher");
            while let Ok(cmd) = rx.recv() {
                handle_watch_cmd(&mut watcher, cmd);
            }
        });

        // Unwatching a drive that was never watched (e.g. USB connected before startup) must return Ok
        // so Windows safe removal is never blocked by WatchNotFound.
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_secs(2)).is_ok());

        // Attach real OS watcher -> detach (USB eject) -> idempotent repeat detach -> re-attach (USB reconnect).
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Watch(dir.clone(), d), Duration::from_secs(2)).is_ok());
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_secs(2)).is_ok());
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_secs(2)).is_ok());
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Watch(dir.clone(), d), Duration::from_secs(2)).is_ok());
        assert!(send_watch_cmd(&tx, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_secs(2)).is_ok());

        // Real watcher errors (e.g. watching a nonexistent path) are still surfaced.
        let missing = dir.join("does-not-exist");
        assert!(matches!(
            send_watch_cmd(&tx, |d| WatchCmd::Watch(missing, d), Duration::from_secs(2)),
            Err(WatchCmdErr::Watcher(_))
        ));
        drop(tx);
        worker.join().unwrap();

        // Timeout handling when watcher thread stalls / never acknowledges.
        let (tx2, _rx2) = std::sync::mpsc::channel::<WatchCmd>();
        let err = send_watch_cmd(&tx2, |d| WatchCmd::Unwatch(dir.clone(), d), Duration::from_millis(20)).unwrap_err();
        assert_eq!(err, WatchCmdErr::TimedOut);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The one test that uses the index of the process (in the test folder).
    #[test]
    fn a_late_agent_and_the_app_both_keep_their_changes() {
        let file = index_file().unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // Beside the test binary: the system's temporary folder is not indexed.
        let beside = std::env::current_exe().unwrap();
        let root = tempfile::tempdir_in(beside.parent().unwrap()).unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let mut r = Records::default();
        for dir in [&a, &b] {
            r.push(true, dir.to_str().unwrap());
        }
        r.sort();
        write_index(&r, &file, |built, _| Ok(Changes::new(built))).unwrap();

        hold_saves();
        std::fs::write(b.join("from-app"), b"x").unwrap();
        assert!(refresh_dirs(vec![b.clone()], Vec::new()));
        assert!(changes().dirty, "the app has a change of its own");
        save_changes(&mut changes());
        assert!(load_changes().dirs.is_empty(), "the app waits for the agent to have written");

        std::fs::write(a.join("from-agent"), b"x").unwrap();
        let mut theirs = Changes::new(built_secs());
        let mut none = |_: &Path, _: bool| HashSet::new();
        theirs.apply_states(catchup::list_changed(vec![a.clone()], Vec::new(), &mut none, &|_| false, false));
        write_changes(&file.with_file_name("changes.json"), &theirs).unwrap();

        agent_left_late();
        // As a restart reads it.
        let on_disk: Vec<PathBuf> = load_changes().entries().map(|(p, _)| p).collect();
        assert!(on_disk.contains(&a.join("from-agent")), "{on_disk:?}");
        assert!(on_disk.contains(&b.join("from-app")), "{on_disk:?}");
    }
}

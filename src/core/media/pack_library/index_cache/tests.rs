// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::core::archive::npk::encrypt_npk_name;
use crate::core::media::ImagePackLibrary;

struct Fixture {
    root: PathBuf,
    cache: PathBuf,
    _temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("client/ImagePacks2");
        fs::create_dir_all(&root).unwrap();
        Self {
            root,
            cache: temp.path().join("cache"),
            _temp: temp,
        }
    }

    fn pack(&self, file: &str, entries: &[(&str, &[u8])]) -> PathBuf {
        let mut bytes = b"NeoplePack_Bill\0".to_vec();
        bytes.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        let mut off = 20 + 264 * entries.len() as u32;
        for &(name, payload) in entries {
            bytes.extend_from_slice(&off.to_le_bytes());
            bytes.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&encrypt_npk_name(name));
            off += payload.len() as u32;
        }
        for &(_, payload) in entries {
            bytes.extend_from_slice(payload);
        }
        let path = self.root.join(file);
        fs::write(&path, bytes).unwrap();
        path
    }

    fn open(&self) -> ImagePackLibrary {
        ImagePackLibrary::open_with_cache(&self.root, Some(self.cache.clone())).unwrap()
    }

    fn index(&self) -> PathBuf {
        slot(&self.cache, &self.root).unwrap().0
    }
}

#[test]
fn lazy_prefix_then_full_preserves_duplicate_empty_and_candidate_priority() {
    let f = Fixture::new();
    let direct = "sprite/item/direct.img";
    let shared = "sprite/item/shared.img";
    let empty = "sprite/item/missing.img";
    let payload = b"PAYLOAD-NOT-FOR-THE-INDEX";
    f.pack(
        "sprite_item.npk",
        &[
            (direct, b""),
            (direct, payload),
            (direct, b"other"),
            (empty, b""),
        ],
    );
    f.pack("sprite_item_z.npk", &[(shared, b"winner"), (shared, b"")]);
    f.pack(
        "a.npk",
        &[
            (shared, b"outside"),
            (direct, b"loser"),
            ("sprite/other.ani", b"data"),
        ],
    );
    fs::write(f.root.join("bad.npk"), b"bad").unwrap();
    for warm in [false, true] {
        let lib = f.open();
        assert_eq!(
            lib.index_cache_stats(),
            IndexCacheStats {
                enabled: true,
                ..Default::default()
            }
        );
        assert_eq!(&**lib.read_img_blob(direct).unwrap().0, payload);
        assert_eq!(
            lib.index_cache_stats().hits + lib.index_cache_stats().scanned,
            0
        );
        assert_eq!(f.cache.exists(), warm);
        assert_eq!(&**lib.read_img_blob(shared).unwrap().0, b"winner");
        assert_eq!(lib.failed_index_count(), 0);
        let prefix = lib.index_cache_stats();
        assert_eq!(
            (prefix.hits, prefix.scanned),
            if warm { (2, 0) } else { (0, 2) }
        );
        assert_eq!(
            lib.search_img_paths("", 100),
            [
                (direct.into(), "sprite_item.npk".into()),
                (shared.into(), "sprite_item_z.npk".into())
            ]
        );
        assert_eq!(lib.failed_index_count(), 1);
        assert!(
            lib.decode_img_frame(empty, 0, false)
                .unwrap_err()
                .contains("0 字节")
        );
        assert_eq!(&**lib.read_img_blob("sprite/other.ani").unwrap().0, b"data");
        let stats = lib.index_cache_stats();
        assert_eq!(
            (stats.hits, stats.misses, stats.writes),
            if warm { (3, 1, 0) } else { (0, 4, 2) }
        );
        assert_eq!(stats.errors, 0);
    }
    let bytes = fs::read(f.index()).unwrap();
    assert!(!bytes.windows(payload.len()).any(|w| w == payload));
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 4);
}

#[test]
fn fresh_manifest_and_whole_table_detect_equal_length_and_time_edits() {
    let f = Fixture::new();
    let a = "sprite/item/old.img";
    let b = "sprite/item/new.img";
    let c = "sprite/item/now.img";
    let mut entries = vec![("sprite/dup.img", &b"x"[..]); 128];
    entries[74].0 = a;
    let file = f.pack("x.npk", &entries);
    let time = file.metadata().unwrap().modified().unwrap();
    let deleted = f.pack("delete.npk", &[("delete.img", b"x")]);
    f.pack("keep.npk", &[("keep.img", b"x")]);
    assert_eq!(f.open().search_img_paths("", 100).len(), 4);
    let link = f.cache.join("other-name");
    fs::hard_link(&file, &link).unwrap();
    entries[74].0 = b;
    f.pack("x.npk", &entries);
    File::options()
        .write(true)
        .open(&link)
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert_eq!(file.metadata().unwrap().modified().unwrap(), time);
    fs::remove_file(deleted).unwrap();
    f.pack("added.npk", &[("added.img", b"x")]);
    let lib = f.open();
    let hits = lib.search_img_paths("", 100);
    assert_eq!(
        hits.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["sprite/added.img", "sprite/dup.img", b, "sprite/keep.img"]
    );
    let stats = lib.index_cache_stats();
    assert_eq!((stats.hits, stats.misses, stats.writes), (1, 2, 1));
    fs::remove_file(&file).unwrap();
    entries[74].0 = c;
    let replacement = f.pack("x.npk", &entries);
    File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert_eq!(f.open().search_img_paths("item", 1)[0].0, c);
    fs::write(&replacement, b"bad index").unwrap();
    let lib = f.open();
    assert!(lib.search_img_paths("item", 1).is_empty());
    assert_eq!(lib.failed_index_count(), 1);
}

#[test]
fn stale_version_corruption_truncation_and_oversize_are_repaired() {
    let f = Fixture::new();
    f.pack("a.npk", &[("item/a.img", b"x")]);
    let expected = f.open().search_img_paths("", 1);
    let path = f.index();
    let original = fs::read(&path).unwrap();
    for case in 0..5 {
        let mut bytes = original.clone();
        match case {
            0 => bytes[7] ^= 1,
            1 => *bytes.last_mut().unwrap() ^= 1,
            2 => bytes.truncate(HEADER - 1),
            3 => {
                // Invalid row size even with a valid outer CRC.
                let offset = HEADER + 2 + "a.npk".len() + 8 + 4;
                bytes[offset..offset + 2].fill(255);
                let crc = crc32fast::hash(&bytes[HEADER..]);
                bytes[16..HEADER].copy_from_slice(&crc.to_le_bytes());
            }
            _ => (),
        }
        fs::write(&path, bytes).unwrap();
        if case == 4 {
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(MAX_BYTES as u64 + 1)
                .unwrap();
        }
        let lib = f.open();
        assert_eq!(lib.search_img_paths("", 1), expected);
        let s = lib.index_cache_stats();
        assert_eq!((s.errors, s.hits, s.scanned, s.writes), (1, 0, 1, 1));
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}

#[test]
fn disabled_unwritable_and_client_destinations_do_not_affect_lookup() {
    let f = Fixture::new();
    f.pack("x.npk", &[("ok.img", b"x")]);
    let lib = ImagePackLibrary::open_with_cache(&f.root, None).unwrap();
    let expected = lib.search_img_paths("", 1);
    assert_eq!(
        lib.index_cache_stats(),
        IndexCacheStats {
            scanned: 1,
            ..Default::default()
        }
    );
    assert!(!f.cache.exists());
    fs::write(&f.cache, b"not a directory").unwrap();
    for dir in [
        f.cache.clone(),
        f.root.join("index"),
        f.root.parent().unwrap().join("cache"),
    ] {
        let lib = ImagePackLibrary::open_with_cache(&f.root, Some(dir.clone())).unwrap();
        assert_eq!(lib.search_img_paths("", 1), expected);
        let s = lib.index_cache_stats();
        assert!(s.errors > 0);
        assert_eq!((s.hits, s.scanned, s.writes), (0, 1, 0));
        assert!(!dir.is_dir());
    }
    assert_eq!(fs::read(&f.cache).unwrap(), b"not a directory");
}

#[test]
fn concurrent_prefix_writers_merge_and_readers_never_see_partial_snapshots() {
    let f = Fixture::new();
    for i in 0..48 {
        f.pack(&format!("sprite_{i:02}_alt.npk"), &[("shared.img", b"x")]);
    }
    let barrier = std::sync::Barrier::new(5);
    let published = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..5)
            .map(|i| {
                let (f, barrier) = (&f, &barrier);
                scope.spawn(move || {
                    let lib = f.open();
                    barrier.wait();
                    assert!(lib.ensure_index(Some(&format!("sprite_{i}")), None));
                    let stats = lib.index_cache_stats();
                    assert_eq!(stats.errors, 0);
                    assert_eq!(stats.writes + stats.busy, 1);
                    assert_eq!(stats.scanned, if i == 4 { 8 } else { 10 });
                    stats.writes == 1
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    // A slow system can exhaust the bounded wait. Verify *exactly* the
    // prefixes whose writers succeeded, then rebuild only the missing rows.
    assert!(published.iter().any(|&ok| ok));
    let (path, id) = slot(&f.cache, &f.root).unwrap();
    let snapshot = Snapshot::load(&path, id, None, &|| true).unwrap();
    for i in 0..48 {
        assert_eq!(
            snapshot
                .records
                .contains_key(&format!("sprite_{i:02}_alt.npk")),
            published[i / 10]
        );
    }
    let lib = f.open();
    assert_eq!(lib.search_img_paths("", 1)[0].1, "sprite_00_alt.npk");
    let stats = lib.index_cache_stats();
    assert_eq!(stats.hits, snapshot.records.len());
    assert_eq!(stats.scanned, 48 - stats.hits);
    assert_eq!(stats.writes, usize::from(stats.scanned != 0));
    assert_eq!((stats.errors, stats.busy), (0, 0));
    let warm = f.open();
    warm.search_img_paths("", 1);
    assert_eq!(warm.index_cache_stats().hits, 48);
    assert_eq!(warm.index_cache_stats().writes, 0);
}

#[test]
fn slots_fill_before_evicting_and_never_reuse_another_root() {
    let f = Fixture::new();
    let mut slots = HashMap::new();
    for i in 0..=SLOTS {
        let root = f.root.join(i.to_string());
        fs::create_dir(&root).unwrap();
        f.pack(&format!("{i}/x.npk"), &[("same.img", b"x")]);
        let lib = ImagePackLibrary::open_with_cache(&root, Some(f.cache.clone())).unwrap();
        assert_eq!(lib.search_img_paths("", 1).len(), 1);
        assert_eq!(lib.index_cache_stats().hits, 0);
        let (path, id) = slot(&f.cache, &root).unwrap();
        if let Some(old) = slots.insert(path.clone(), id) {
            assert_eq!(i, SLOTS);
            assert!(
                Snapshot::load(&path, old, None, &|| true)
                    .unwrap()
                    .records
                    .is_empty()
            );
        }
    }
    assert_eq!(slots.len(), SLOTS as usize);
    assert!(fs::read_dir(&f.cache).unwrap().count() <= 2 * SLOTS as usize);
}

#[test]
fn blocked_publication_preserves_last_good_snapshot_and_retries() {
    let f = Fixture::new();
    f.pack("a.npk", &[("old.img", b"x")]);
    f.open().search_img_paths("", 1);
    let path = f.index();
    let before = fs::read(&path).unwrap();
    f.pack("a.npk", &[("new.img", b"x")]);
    let held = writer_lock(&f.cache.join("npk-index.lock"), &|| true)
        .unwrap()
        .unwrap();
    let lib = f.open();
    assert_eq!(lib.search_img_paths("", 1)[0].0, "sprite/new.img");
    assert_eq!(lib.index_cache_stats().errors, 0);
    assert_eq!(lib.index_cache_stats().busy, 1);
    assert_eq!(lib.index_cache_stats().writes, 0);
    assert_eq!(fs::read(&path).unwrap(), before);
    drop(held);
    let recovered = f.open();
    assert_eq!(recovered.search_img_paths("", 1)[0].0, "sprite/new.img");
    assert_eq!(recovered.index_cache_stats().writes, 1);
    assert_ne!(fs::read(&path).unwrap(), before);
}

#[test]
fn snapshot_budget_and_row_bounds_are_checked_before_insertion() {
    let row = Row {
        path: "x".repeat(MAX_NAME),
        empty: true,
    };
    let record = Record::encode(0, &[row], &|| true).unwrap();
    assert!(record.decode(0, &|| true).is_none());
    assert!(record.decode(1, &|| true).unwrap()[0].empty);
    let mut snapshot = Snapshot {
        size: MAX_BYTES - HEADER - 14 - 1 - record.rows.len(),
        ..Default::default()
    };
    snapshot.insert("x", record).unwrap();
    assert_eq!(snapshot.size + HEADER, MAX_BYTES);
    assert!(
        snapshot
            .insert("y", Record::encode(1, &[], &|| true).unwrap())
            .is_err()
    );
    assert_eq!(snapshot.records.len(), 1);
    let f = Fixture::new();
    let path = f.root.join("invalid.idx");
    for payload in [
        &[255, 255][..],
        &[1, 0, b'a', 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255],
    ] {
        let bytes = [
            &MAGIC[..],
            &0u64.to_le_bytes(),
            &crc32fast::hash(payload).to_le_bytes(),
            payload,
        ]
        .concat();
        fs::write(&path, bytes).unwrap();
        assert!(Snapshot::load(&path, 0, None, &|| true).is_err());
    }
}

#[cfg(any(unix, windows))]
#[test]
fn retargeted_pack_link_uses_live_rows() {
    #[cfg(unix)]
    use std::os::unix::fs::{symlink as symlink_file, symlink as symlink_dir};
    #[cfg(windows)]
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let f = Fixture::new();
    let a = f.pack("a.data", &[("old.img", b"x")]);
    let b = f.pack("b.data", &[("new.img", b"y")]);
    let path = f.root.join("linked.npk");
    // Use hard links on Windows hosts that prohibit symbolic link creation.
    let symbolic = match symlink_file(&a, &path) {
        Ok(()) => true,
        Err(e) if cfg!(windows) && e.raw_os_error() == Some(1314) => {
            fs::hard_link(&a, &path).unwrap();
            false
        }
        Err(e) => panic!("{e}"),
    };
    assert_eq!(f.open().search_img_paths("", 1)[0].0, "sprite/old.img");
    fs::remove_file(&path).unwrap();
    if symbolic {
        symlink_file(&b, &path).unwrap();
    } else {
        fs::hard_link(&b, &path).unwrap();
    }
    let lib = f.open();
    assert_eq!(lib.search_img_paths("", 1)[0].0, "sprite/new.img");
    assert_eq!(lib.index_cache_stats().misses, 1);
    if !symbolic {
        return;
    }
    let alias = f.cache.join("alias");
    symlink_dir(&f.root, &alias).unwrap();
    let lib = ImagePackLibrary::open_with_cache(&f.root, Some(alias.join("cache"))).unwrap();
    assert_eq!(lib.search_img_paths("", 1)[0].0, "sprite/new.img");
    assert!(!f.root.join("cache").exists());
    assert_eq!(lib.index_cache_stats().errors, 1);
}

#[cfg(unix)]
#[test]
fn a_looping_pack_link_does_not_hide_valid_siblings_or_prevent_refresh() {
    let f = Fixture::new();
    f.pack("one.npk", &[("a.img", b"a")]);
    std::os::unix::fs::symlink("loop.npk", f.root.join("loop.npk")).unwrap();
    let first = f.open();
    assert_eq!(first.npk_count(), 1);
    f.pack("two.npk", &[("b.img", b"b")]);
    let second = first.changed_generation().unwrap().unwrap();
    assert_eq!(second.search_img_paths("", 10).len(), 2);
}

#[test]
fn unchanged_table_reuses_names_but_never_stale_payloads() {
    let f = Fixture::new();
    let path = f.pack("opaque.npk", &[("item/p.img", b"old")]);
    let time = path.metadata().unwrap().modified().unwrap();
    assert_eq!(&**f.open().read_img_blob("item/p.img").unwrap().0, b"old");
    f.pack("opaque.npk", &[("item/p.img", b"new")]);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let lib = f.open();
    assert_eq!(&**lib.read_img_blob("item/p.img").unwrap().0, b"new");
    assert_eq!(lib.index_cache_stats().hits, 1);
}

#[test]
fn two_roots_claiming_the_same_empty_slot_both_survive_publication() {
    let f = Fixture::new();
    let mut seen = HashMap::new();
    let (a, b) = (0..=SLOTS)
        .find_map(|i| {
            let root = f.root.join(i.to_string());
            fs::create_dir(&root).unwrap();
            f.pack(&format!("{i}/x.npk"), &[("same.img", b"x")]);
            let path = slot(&f.cache, &root).unwrap().0;
            seen.insert(path, root.clone()).map(|other| (other, root))
        })
        .unwrap();
    // Both scans start before either writer can publish.
    let mut stats = IndexCacheStats::default();
    let scans =
        [&a, &b].map(|root| Scan::begin(&f.cache, root, None, &|| true, &mut stats).unwrap());
    assert_eq!(scans[0].path, scans[1].path);
    for (scan, root) in scans.into_iter().zip([&a, &b]) {
        let pack = root.join("x.npk");
        assert!(
            PackRows::read(Some(&scan), "x.npk", &pack, &|| true)
                .unwrap()
                .rows
                .is_some()
        );
        scan.finish(
            &HashMap::from([("x.npk".into(), Arc::from(pack))]),
            &|| true,
            &mut stats,
        );
    }
    assert_eq!(stats.writes, 2);
    for root in [a, b] {
        let lib = ImagePackLibrary::open_with_cache(&root, Some(f.cache.clone())).unwrap();
        assert_eq!(lib.search_img_paths("", 1).len(), 1);
        assert_eq!(lib.index_cache_stats().hits, 1);
    }
}

#[test]
fn a_missing_or_truncated_slot_does_not_hide_a_displaced_snapshot() {
    let f = Fixture::new();
    f.pack("example.npk", &[("item/ok.img", b"x")]);
    let expected = f.open().search_img_paths("", 1);
    let (home, id) = slot(&f.cache, &f.root).unwrap();
    let displaced = f.cache.join(format!("npk-{:02x}.idx", (id + 1) % SLOTS));
    fs::rename(&home, &displaced).unwrap();
    for truncated in [false, true] {
        if truncated {
            fs::write(&home, b"short").unwrap();
        }
        let lib = f.open();
        assert_eq!(lib.search_img_paths("", 1), expected);
        let stats = lib.index_cache_stats();
        assert_eq!((stats.hits, stats.scanned, stats.writes), (1, 0, 0));
    }
}

#[test]
fn cancelled_fallback_never_caches_a_miss_or_marks_a_partial_index_complete() {
    for (prefix, count) in [("sprite_item_", 5), ("other_", 5), ("other_", 128)] {
        let f = Fixture::new();
        for i in 0..count {
            f.pack(&format!("{prefix}{i:03}.npk"), &[("item/goal.img", b"hit")]);
        }
        let lib = f.open();
        let norm = "sprite/item/goal.img";
        // The first merged row withdraws interest, including from parallel readers.
        let active = || lib.index_cache_stats().scanned == 0;
        assert!(lib.read_img_asset(norm, Some(&active)).is_none());
        let stats = lib.index_cache_stats();
        assert!((1..count).contains(&stats.scanned));
        assert_eq!(stats.writes, 0);
        {
            let cache = lib.cache.read().unwrap();
            assert!(!cache.full_index_built && !cache.missing.contains(norm));
            if prefix.starts_with("sprite_item") {
                assert!(!cache.indexed_prefixes.contains("sprite_item"));
            }
        }
        let (bytes, pack) = lib.read_img_blob(norm).unwrap();
        assert_eq!(&**bytes, b"hit");
        assert_eq!(pack, format!("{prefix}000.npk"));
        assert_eq!(lib.search_img_paths("goal", 1).len(), 1);
        assert_eq!(lib.index_cache_stats().scanned, count);
    }
}

#[test]
fn unusable_slot_is_left_alone_without_disabling_other_slots() {
    let f = Fixture::new();
    f.pack("example.npk", &[("item/ok.img", b"x")]);
    let home = f.index();
    fs::create_dir_all(&home).unwrap();
    let first = f.open();
    let expected = first.search_img_paths("", 1);
    assert_eq!(first.index_cache_stats().writes, 1);
    let second = f.open();
    assert_eq!(second.search_img_paths("", 1), expected);
    assert_eq!(second.index_cache_stats().hits, 1);
    assert!(home.is_dir());
}
#[cfg(windows)]
#[test]
fn denied_replacement_leaves_old_snapshot_and_no_temporary_files() {
    use std::os::windows::fs::OpenOptionsExt;
    let f = Fixture::new();
    f.pack("x.npk", &[("old.img", b"x")]);
    f.open().search_img_paths("", 1);
    let path = f.index();
    let before = fs::read(&path).unwrap();
    let reader = File::options()
        .read(true)
        .share_mode(1)
        .open(&path)
        .unwrap();
    f.pack("x.npk", &[("new.img", b"x")]);
    let lib = f.open();
    assert_eq!(lib.search_img_paths("", 1)[0].0, "sprite/new.img");
    let stats = lib.index_cache_stats();
    assert_eq!((stats.writes, stats.busy, stats.errors), (0, 0, 1));
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::read_dir(&f.cache).unwrap().count(), 2);
    drop(reader);
    let next = f.open();
    assert_eq!(next.search_img_paths("", 1)[0].0, "sprite/new.img");
    assert_eq!(next.index_cache_stats().writes, 1);
}

#[test]
fn cancellation_inside_one_large_pack_discards_unfinished_work_and_resumes() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let f = Fixture::new();
    let last = "item/wanted.img";
    let mut rows = vec![("item/a.img", &b"x"[..]); 4096];
    rows.push((last, b"goal"));
    let file = f.pack("other.npk", &rows);
    for warm in [false, true] {
        if warm {
            assert_eq!(f.open().search_img_paths("", 20).len(), 2);
        }
        let prior = fs::read(f.index()).ok();
        let lib = f.open();
        let checks = AtomicUsize::new(0);
        let active = || checks.fetch_add(1, Ordering::Relaxed) < 18;
        assert!(!lib.ensure_index(None, Some(&active)));
        assert_eq!(lib.failed_index_count(), 0);
        assert_eq!(
            lib.index_cache_stats(),
            IndexCacheStats {
                enabled: true,
                ..Default::default()
            }
        );
        assert_eq!(fs::read(f.index()).ok(), prior);
        assert!(lib.cache.read().unwrap().indexed_packs.is_empty());
        assert_eq!(lib.search_img_paths("wanted", 1).len(), 1);
        assert_eq!(lib.index_cache_stats().hits, usize::from(warm));
    }
    let lib = f.open();
    let checks = AtomicUsize::new(0);
    let active = || checks.fetch_add(1, Ordering::Relaxed) < 2;
    assert!(lib.open_archive(&file, Some(&active)).is_none());
    assert!(lib.cache.read().unwrap().archives.is_empty());
    assert_eq!(
        lib.open_archive(&file, None)
            .unwrap()
            .read_slice("sprite/item/wanted.img"),
        Some(&b"goal"[..])
    );
}

#[test]
fn cancellation_counts_raw_invalid_rows_and_stops_both_snapshot_codecs() {
    // A predicate on *decoded* rows alone would miss the entire first batch.
    fn one_batch() -> impl Fn() -> bool {
        let first = std::cell::Cell::new(true);
        move || first.replace(false)
    }
    let f = Fixture::new();
    let path = f.pack("large.npk", &[("item/ok.img", &b"x"[..]); 513]);
    let mut bytes = fs::read(&path).unwrap();
    for row in bytes[20..].as_chunks_mut::<264>().0.iter_mut().take(256) {
        row[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    }
    fs::write(&path, bytes).unwrap();
    let table = AssetTable::read(&path, &|| true).unwrap();
    assert_eq!(table.rows(&one_batch()).count(), 0);
    let rows: Vec<_> = table
        .rows(&|| true)
        .map(|entry| Row {
            path: entry.path_lower,
            empty: false,
        })
        .collect();
    assert_eq!(rows.len(), 257);
    assert!(Record::encode(0, &rows, &one_batch()).is_none());
    let record = Record::encode(0, &rows, &|| true).unwrap();
    assert!(record.decode(table.count(), &one_batch()).is_none());
    assert_eq!(
        record.decode(table.count(), &|| true).unwrap().len(),
        rows.len()
    );
}

#[test]
fn cancelled_waiter_leaves_before_the_foreground_scan_unlocks() {
    let f = Fixture::new();
    f.pack("one.npk", &[("item/a.img", b"a")]);
    let lib = f.open();
    let held = lib.index_scan.lock().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let active = std::sync::atomic::AtomicBool::new(true);
        let lib = &lib;
        scope.spawn(move || {
            let result = lib.ensure_index(
                None,
                Some(&|| active.swap(false, std::sync::atomic::Ordering::Relaxed)),
            );
            let _ = tx.send(result);
        });
        let early = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(held);
        assert_eq!(early, Ok(false));
    });
    assert_eq!(lib.index_cache_stats().scanned, 0);
    assert_eq!(lib.search_img_paths("", 1).len(), 1);
}

#[test]
fn cancellation_interrupts_writer_contention_and_large_snapshot_rows() {
    let f = Fixture::new();
    fs::create_dir(&f.cache).unwrap();
    let lock = f.cache.join("npk-index.lock");
    let _held = writer_lock(&lock, &|| true).unwrap().unwrap();
    let tries = std::cell::Cell::new(0);
    let err = writer_lock(&lock, &|| tries.replace(tries.get() + 1) == 0).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::ConnectionAborted);
    assert_eq!(tries.get(), 2);

    let (path, id) = slot(&f.cache, &f.root).unwrap();
    let mut snapshot = Snapshot::default();
    snapshot
        .insert(
            "big.npk",
            Record {
                fingerprint: 0,
                rows: vec![1; IO_CHUNK * 4],
            },
        )
        .unwrap();
    // A large record must poll within the row data, not just before the
    // record and before rename. Directory file sizes can lag on Windows.
    let checks = std::cell::Cell::new(0);
    let active = || checks.replace(checks.get() + 1) < 4;
    assert_eq!(
        snapshot
            .publish(&path, id, None, &active)
            .unwrap_err()
            .kind(),
        ErrorKind::ConnectionAborted
    );
    assert!(!path.exists());
    assert_eq!(fs::read_dir(&f.cache).unwrap().count(), 1);
}

#[test]
fn cancellation_during_publication_discards_temp_file_and_preserves_previous_snapshot() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let f = Fixture::new();
    f.pack("one.npk", &[("item/a.img", b"a")]);
    f.open().search_img_paths("", 10);
    let (path, id) = slot(&f.cache, &f.root).unwrap();
    let old = fs::read(&path).unwrap();
    f.pack("two.npk", &[("item/b.img", b"b")]);
    let lib = f.open();
    let cancelled = AtomicBool::new(false);
    let active = || {
        // The lock file and old snapshot already exist. Cancel only once
        // a new temporary snapshot is present, without racing a timer.
        if fs::read_dir(&f.cache).unwrap().count() > 2 {
            cancelled.store(true, Ordering::Relaxed);
        }
        !cancelled.load(Ordering::Relaxed)
    };
    assert!(!lib.ensure_index(None, Some(&active)));
    assert!(cancelled.load(Ordering::Relaxed));
    assert_eq!(fs::read(&path).unwrap(), old);
    assert_eq!(fs::read_dir(&f.cache).unwrap().count(), 2);
    {
        let cache = lib.cache.read().unwrap();
        assert!(!cache.full_index_built && cache.missing.is_empty());
        assert_eq!(
            (cache.stats.writes, cache.stats.busy, cache.stats.errors),
            (0, 0, 0)
        );
        assert_eq!(cache.failed_packs, 0);
    }
    assert_eq!(lib.search_img_paths("", 10).len(), 2);
    assert_eq!(lib.index_cache_stats().scanned, 1);
    assert_eq!(f.open().search_img_paths("", 10).len(), 2);
    assert_eq!(
        Snapshot::load(&path, id, None, &|| true)
            .unwrap()
            .records
            .len(),
        2
    );
}

#[test]
fn streamed_prefix_validates_skipped_rows_and_rejects_partial_merges() {
    let f = Fixture::new();
    f.pack("sprite_item.npk", &[("item/a.img", b"x")]);
    f.pack("other.npk", &vec![("other.img", &b"x"[..]); 8192]);
    f.open().search_img_paths("", 10);
    let (path, id) = slot(&f.cache, &f.root).unwrap();
    let prefix = Snapshot::load(&path, id, Some("sprite_item"), &|| true).unwrap();
    assert_eq!(prefix.records.len(), 1);
    assert!(prefix.records.contains_key("sprite_item.npk"));
    let mut bytes = fs::read(&path).unwrap();
    let pos = bytes.windows(9).position(|w| w == b"other.img").unwrap();
    bytes[pos] ^= 1;
    fs::write(&path, &bytes).unwrap();
    assert!(Snapshot::load(&path, id, Some("sprite_item"), &|| true).is_err());
    let lib = f.open();
    assert!(
        prefix
            .publish(&path, id, Some(&lib.name_index), &|| true)
            .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read_dir(&f.cache).unwrap().count(), 2);
}

#[test]
fn new_generation_drops_failed_missing_and_mapped_entries_and_survives_empty_root() {
    let f = Fixture::new();
    let bad = f.root.join("broken.npk");
    fs::write(&bad, b"bad").unwrap();
    let old = f.pack("sprite_item.npk", &[("item/a.img", b"old")]);
    let first = f.open();
    assert_eq!(&**first.read_img_blob("item/a.img").unwrap().0, b"old");
    assert!(first.read_img_blob("item/b.img").is_none());
    assert_eq!(first.failed_index_count(), 1);
    fs::write(f.root.join("ignored.tmp"), b"not a pack").unwrap();
    assert!(first.changed_generation().unwrap().is_none());
    fs::rename(&old, f.root.join("old.data")).unwrap();
    f.pack("sprite_item.npk", &[("item/a.img", b"new payload")]);
    f.pack("broken.npk", &[("item/b.img", b"repaired")]);
    let second = first.changed_generation().unwrap().unwrap();
    assert_eq!(
        &**second.read_img_blob("item/a.img").unwrap().0,
        b"new payload"
    );
    assert_eq!(
        &**second.read_img_blob("item/b.img").unwrap().0,
        b"repaired"
    );
    assert_eq!(second.failed_index_count(), 0);
    fs::rename(old, f.root.join("replaced.data")).unwrap();
    fs::rename(bad, f.root.join("repaired.data")).unwrap();
    let empty = second.changed_generation().unwrap().unwrap();
    assert_eq!(empty.npk_count(), 0);
    assert!(empty.search_img_paths("", 1).is_empty());
    f.pack("again.NPK", &[("item/c.img", b"back")]);
    let restored = empty.changed_generation().unwrap().unwrap();
    assert_eq!(restored.search_img_paths("", 10)[0].0, "sprite/item/c.img");
}

#[test]
fn cancelled_merge_replays_the_same_pack_without_double_counting_or_caching_misses() {
    let f = Fixture::new();
    // A real lookup can lose interest after the workers have finished reading
    // and encoding a pack, while the ordered index is still being populated.
    let names: Vec<_> = (0..1025).map(|i| format!("item/{i:04}.img")).collect();
    let entries: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), &b"x"[..]))
        .collect();
    f.pack("other.npk", &entries);
    let lib = f.open();
    let active = || lib.cache.read().unwrap().img_to_npk.is_empty();
    assert!(
        lib.read_img_asset("sprite/item/1024.img", Some(&active))
            .is_none()
    );
    {
        let cache = lib.cache.read().unwrap();
        assert_eq!(cache.img_to_npk.len(), 256);
        assert!(cache.missing.is_empty() && cache.indexed_packs.is_empty());
        assert!(!cache.full_index_built);
        assert_eq!(
            (cache.stats.scanned, cache.stats.writes, cache.failed_packs),
            (0, 0, 0)
        );
    }
    assert!(!f.index().exists());
    assert_eq!(lib.search_img_paths("1024", 1)[0].0, "sprite/item/1024.img");
    assert_eq!(lib.cache.read().unwrap().img_to_npk.len(), entries.len());
    assert_eq!(lib.index_cache_stats().scanned, 1);
    assert_eq!(lib.index_cache_stats().writes, 1);
}

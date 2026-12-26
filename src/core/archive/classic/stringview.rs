// SPDX-License-Identifier: GPL-3.0-only
//! `n_string.lst` and automatic `.str` group string-link table (`<strid::strname>`)
//! with per-file and per-line intelligent mixed CJK decoding.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use hashbrown::HashTable;
use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::core::archive::classic::tables::StringTable;
use crate::core::archive::crypto::{normalize_archive_path, read_i32_le};
use crate::core::archive::lcg::serial_read;
use crate::core::archive::search::{BuildGate, RetryCache, SearchCancel};
use crate::core::catalog::is_classic_script_magic;
use crate::core::text::encoding::TextEncoding;
use crate::core::text::mixed::{GBK_MARKER_STR, TextCodec, decode_text_fast, map_str_chunks};
use crate::core::text::search::KeywordMatcher;
use crate::core::text::str_profile::is_str_key_bytes;

const DEFAULT_STR_GROUPS: &[(i32, &[&str])] = &[
    (0, &["character/character"]),
    (1, &["common/common"]),
    (2, &["dungeon/dungeon"]),
    (3, &["equipment/equipment"]),
    (4, &["etc/etc"]),
    (5, &["itemshop/itemshop"]),
    (6, &["map/map"]),
    (7, &["monster/monster"]),
    (8, &["npc/npc"]),
    (9, &["passiveobject/passiveobject"]),
    (10, &["pet/pet"]),
    (11, &["n_quest/quest", "quest/quest"]),
    (12, &["skill/skill"]),
    (13, &["stackable/stackable"]),
    (14, &["town/town"]),
    (15, &["worldmap/worldmap"]),
    (16, &["creature/creature"]),
    (17, &["aicharacter/aicharacter"]),
    (18, &["n_quest/epicquest", "quest/epicquest"]),
    (19, &["region/region"]),
    (20, &["ui/ui"]),
    (21, &["pvp_mission/mission"]),
    (
        22,
        &["etc/randomoption/randomoption", "etc/act_display_repair"],
    ),
    (23, &["event/event"]),
    (24, &["chatemoticon/chatemoticon"]),
    (25, &["clientonly/clientonly"]),
    (26, &["etc/equipmenteffect/equipmenteffect"]),
];

const KNOWN_STR_SUFFIXES: &[&str] = &[
    ".chn.str", ".twn.str", ".jpn.str", ".usa.str", ".uv.str", ".kor.str", ".str",
];

/// Memory budget for lazy per-group `.str` table LRU cache (bytes) during interactive use.
const LAZY_STR_LRU_BUDGET_BYTES: usize = 96 * 1024 * 1024;
/// Minimum resident `.str` tables kept in LRU so a large primary + fallback pair never thrash.
const LAZY_STR_MIN_RESIDENT: usize = 2;
/// Safety hard cap for `.str` tables while a [`BulkStrCachePin`] is active (bytes).
/// Note: concurrent interactive `.str` lookups share this elevated budget while a background
/// index build holds a pin, and are reclaimed once the pin drops and transient caches are trimmed.
const LAZY_STR_BULK_HARD_CAP_BYTES: usize = 1024 * 1024 * 1024;

/// RAII guard that temporarily raises `.str` LRU eviction to [`LAZY_STR_BULK_HARD_CAP_BYTES`]
/// during bulk indexing passes so every referenced `.str` table is decoded at most once;
/// callers release transient caches and reclaim allocator memory once loading completes.
pub(crate) struct BulkStrCachePin {
    counter: Arc<AtomicUsize>,
}

impl BulkStrCachePin {
    pub(crate) fn acquire(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self {
            counter: Arc::clone(counter),
        }
    }
}

impl Drop for BulkStrCachePin {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) const STRING_LINK_LST_CANDIDATES: [&str; 6] = [
    "list/n_string.lst",
    "n_string.lst",
    "list/string.lst",
    "string.lst",
    "list/n_string_cnkr.lst",
    "n_string_cnkr.lst",
];

pub(crate) fn is_string_link_table(path: &str) -> bool {
    path.ends_with(".str") || STRING_LINK_LST_CANDIDATES.contains(&path)
}

fn group_id_for_folder(dir: &str) -> Option<i32> {
    DEFAULT_STR_GROUPS.iter().find_map(|&(id, stems)| {
        stems
            .iter()
            .any(|s| s.split_once('/').is_some_and(|(d, _)| d == dir))
            .then_some(id)
    })
}

fn strip_known_str_suffix(path: &str) -> Option<(&str, &'static str)> {
    KNOWN_STR_SUFFIXES
        .iter()
        .find_map(|&suf| path.strip_suffix(suf).map(|stem| (stem, suf)))
}

/// Candidate stems for deriving a language fallback from an explicit `n_string.lst` primary.
///
/// Always checks the primary's own stem first, then `string/<leaf>`, and finally canonical
/// `DEFAULT_STR_GROUPS` stems for `group_id` whose leaf matches `stem`'s leaf (preventing
/// collisions when a group ID is repurposed, e.g. group 26 `StoryBookQuest` vs `equipmenteffect`).
fn explicit_fallback_stems<'a>(group_id: i32, stem: &'a str) -> Vec<Cow<'a, str>> {
    let mut stems = vec![Cow::Borrowed(stem)];
    let leaf = stem.rsplit('/').next().unwrap_or(stem);
    let in_string_dir = format!("string/{leaf}");
    if in_string_dir != stem {
        stems.push(Cow::Owned(in_string_dir));
    }
    if let Some(&(_, default_stems)) = DEFAULT_STR_GROUPS.iter().find(|&&(id, _)| id == group_id) {
        for &ds in default_stems {
            if ds != stem
                && ds.rsplit('/').next() == Some(leaf)
                && !stems.iter().any(|s| s.as_ref() == ds)
            {
                stems.push(Cow::Borrowed(ds));
            }
        }
    }
    stems
}

#[cfg(test)]
fn scan_str_text_key_hashes(text: &str, out: &mut Vec<u64>) {
    let text = text.trim_start_matches('\u{feff}');
    for line in text.split(['\r', '\n']) {
        if line.is_empty() || line.trim_start().starts_with("//") {
            continue;
        }
        if let Some((key, _)) = line.split_once('>')
            && is_str_key_bytes(key.as_bytes())
        {
            out.push(FxBuildHasher.hash_one(key.as_bytes()));
        }
    }
}

pub(crate) struct StrScanJob<'a> {
    pub path: &'a str,
    pub offset: usize,
    pub size: usize,
    pub utf16: bool,
    pub hashes: &'a mut Vec<u64>,
}

/// One read per group, with each output slot borrowed by just one job. A cache
/// initializer may already have the entire search pool waiting for its result,
/// so helpers must be independent of Rayon, including inside the group reader.
pub(crate) fn scan_str_groups(
    groups: FxHashMap<usize, Vec<StrScanJob<'_>>>,
    encoding: TextEncoding,
    cancel: SearchCancel<'_>,
    read: impl Fn(usize) -> Option<Vec<u8>> + Sync,
) {
    if groups.is_empty() || cancel.is_cancelled() {
        return;
    }
    let mut groups: Vec<_> = groups.into_iter().collect();
    let size = |jobs: &[StrScanJob<'_>]| {
        jobs.iter()
            .fold(0usize, |sum, job| sum.saturating_add(job.size))
    };
    groups.sort_unstable_by_key(|(_, jobs)| size(jobs));
    // Start the longest jobs first. Bound simultaneous decompressed buffers,
    // and don't pay thread startup for small archives or a single group.
    let helpers = if groups.len() > 1 && size(&groups.last().unwrap().1) >= 4 * 1024 * 1024 {
        std::thread::available_parallelism()
            .map_or(0, |n| n.get() - 1)
            .min(2)
            .min(groups.len() - 1)
    } else {
        0
    };
    let queue = Mutex::new(groups);
    let scan = || {
        serial_read(|| {
            while !cancel.is_cancelled() {
                let next = queue.lock().unwrap().pop();
                let Some((group, jobs)) = next else {
                    break;
                };
                let Some(data) = read(group) else {
                    continue;
                };
                for job in jobs {
                    if cancel.is_cancelled() {
                        break;
                    }
                    if let Some(raw) = data.get(job.offset..job.offset.saturating_add(job.size)) {
                        scan_str_raw_key_hashes(
                            job.path, raw, job.utf16, encoding, job.hashes, cancel,
                        );
                    }
                }
            }
        })
    };
    std::thread::scope(|scope| {
        for _ in 0..helpers {
            // If thread creation fails the caller still drains the queue.
            let _ = std::thread::Builder::new().spawn_scoped(scope, scan);
        }
        scan();
    });
}

// Decode only the key, never the whole value. Even a table with no line
// breaks should yield to cancellation. Type 3 is little-endian without a
// required BOM; ordinary text may carry either BOM.
fn scan_wide_keys<const BE: bool>(raw: &[u8], out: &mut Vec<u64>, cancel: SearchCancel<'_>) {
    let unit = |u| {
        if BE {
            u16::from_be_bytes(u)
        } else {
            u16::from_le_bytes(u)
        }
    };
    let mut units = raw.as_chunks::<2>().0;
    while units.first().is_some_and(|&u| unit(u) == 0xfeff) {
        if cancel.is_cancelled() {
            return;
        }
        units = &units[1..];
    }
    const BLOCK: usize = 16 * 1024;
    const MAX_KEY: usize = 128; // Same byte limit as is_str_key_bytes.
    let mut key_buf = [0u8; MAX_KEY];
    let mut record = |line: &[[u8; 2]]| {
        // The parsed table rejects keys over 128 UTF-8 bytes. A UTF-16 unit
        // contributes at least one UTF-8 byte, including surrogate pairs.
        let Some(gt) = line
            .iter()
            .take(MAX_KEY + 1)
            .position(|&u| unit(u) == b'>' as u16)
        else {
            return;
        };
        let key = &line[..gt];
        let encoding = if BE {
            encoding_rs::UTF_16BE
        } else {
            encoding_rs::UTF_16LE
        };
        let decoded;
        let bytes = if key.iter().all(|&u| unit(u) < 128) {
            for (dst, &u) in key_buf.iter_mut().zip(key) {
                *dst = unit(u) as u8;
            }
            &key_buf[..gt]
        } else {
            decoded = encoding.decode_without_bom_handling(key.as_flattened()).0;
            if decoded.trim_start().starts_with("//") {
                return;
            }
            decoded.as_bytes()
        };
        if !bytes.trim_ascii_start().starts_with(b"//") && is_str_key_bytes(bytes) {
            out.push(FxBuildHasher.hash_one(bytes));
        }
    };
    let mut start = 0;
    // A separator or line end is always a full code unit, even if its low
    // byte also occurs inside a non-ASCII character.
    for (chunk_idx, chunk) in units.chunks(BLOCK).enumerate() {
        if cancel.is_cancelled() {
            return;
        }
        for (i, &u) in chunk.iter().enumerate() {
            if matches!(unit(u), 10 | 13) {
                let end = chunk_idx * BLOCK + i;
                record(&units[start..end]);
                start = end + 1;
            }
        }
    }
    record(&units[start..]);
}

/// Fast key-hash scanner over raw `.str` bytes for building `CrossKeyIndex` without decoding CJK
/// values or running Korean mojibake repair.
pub(crate) fn scan_str_raw_key_hashes(
    path: &str,
    raw: &[u8],
    is_utf16_type3: bool,
    base_enc: TextEncoding,
    out: &mut Vec<u64>,
    cancel: SearchCancel<'_>,
) {
    if raw.is_empty() || cancel.is_cancelled() {
        return;
    }
    if is_utf16_type3 || raw.starts_with(&[0xFF, 0xFE]) {
        return scan_wide_keys::<false>(raw, out, cancel);
    }
    if raw.starts_with(&[0xFE, 0xFF]) {
        return scan_wide_keys::<true>(raw, out, cancel);
    }

    let body = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    let mut pos = 0usize;
    while pos < body.len() {
        if cancel.is_cancelled() {
            return;
        }
        let end = memchr::memchr2(b'\r', b'\n', &body[pos..]).map_or(body.len(), |rel| pos + rel);
        let line = &body[pos..end];
        pos = if end < body.len() {
            end + 1
        } else {
            body.len()
        };
        if line.is_empty() {
            continue;
        }
        let Some(gt) = memchr::memchr(b'>', line) else {
            continue;
        };
        let raw_key = &line[..gt];
        if raw_key.is_ascii() {
            if !raw_key.trim_ascii_start().starts_with(b"//") && is_str_key_bytes(raw_key) {
                out.push(FxBuildHasher.hash_one(raw_key));
            }
        } else {
            let codec = TextCodec {
                base: base_enc,
                comment: base_enc,
            };
            let decoded = decode_text_fast(path, line, codec);
            if !decoded.trim_start().starts_with("//")
                && let Some((key, _)) = decoded.split_once('>')
                && is_str_key_bytes(key.as_bytes())
            {
                out.push(FxBuildHasher.hash_one(key.as_bytes()));
            }
        }
    }
}

fn has_exact_str_suffix(path: &str, suffix: &str) -> bool {
    strip_known_str_suffix(path).is_some_and(|(_, s)| s == suffix)
}

fn dominant_suffix_from_counts(
    counts: &FxHashMap<&'static str, usize>,
    default_order: &[&'static str],
) -> Option<&'static str> {
    let mut best: Option<(&'static str, usize)> = None;
    for &suf in default_order {
        if let Some(&count) = counts.get(suf)
            && best.is_none_or(|(_, best_count)| count > best_count)
        {
            best = Some((suf, count));
        }
    }
    best.map(|(suf, _)| suf)
}

fn pick_str_suffix_order(
    str_paths: &FxHashSet<&str>,
    base: TextEncoding,
    suffix_counts: &FxHashMap<&'static str, usize>,
) -> Vec<&'static str> {
    let has_usa = str_paths.iter().any(|p| p.ends_with(".usa.str"));
    let has_uv = str_paths.iter().any(|p| p.ends_with(".uv.str"));
    let has_chn = str_paths.iter().any(|p| p.ends_with(".chn.str"));
    let has_twn = str_paths.iter().any(|p| p.ends_with(".twn.str"));
    let has_jpn = str_paths.iter().any(|p| p.ends_with(".jpn.str"));
    let has_kor = str_paths.iter().any(|p| p.ends_with(".kor.str"));

    let default_order: &[&'static str] = match base {
        TextEncoding::JP => &[
            ".jpn.str", ".kor.str", ".str", ".chn.str", ".twn.str", ".usa.str", ".uv.str",
        ],
        TextEncoding::CN => &[
            ".chn.str", ".kor.str", ".str", ".twn.str", ".jpn.str", ".usa.str", ".uv.str",
        ],
        TextEncoding::TW => &[
            ".twn.str", ".chn.str", ".kor.str", ".str", ".jpn.str", ".usa.str", ".uv.str",
        ],
        TextEncoding::KR | TextEncoding::UTF8 | TextEncoding::Unicode => {
            if has_usa && !has_chn && !has_twn {
                &[
                    ".usa.str", ".uv.str", ".kor.str", ".str", ".jpn.str", ".chn.str", ".twn.str",
                ]
            } else if has_uv && !has_chn && !has_twn {
                &[
                    ".uv.str", ".usa.str", ".kor.str", ".str", ".jpn.str", ".chn.str", ".twn.str",
                ]
            } else if has_chn {
                &[
                    ".chn.str", ".kor.str", ".str", ".jpn.str", ".twn.str", ".usa.str", ".uv.str",
                ]
            } else if has_twn {
                &[
                    ".twn.str", ".chn.str", ".kor.str", ".str", ".jpn.str", ".usa.str", ".uv.str",
                ]
            } else if has_jpn && !has_kor {
                &[
                    ".jpn.str", ".str", ".kor.str", ".chn.str", ".twn.str", ".usa.str", ".uv.str",
                ]
            } else {
                &[
                    ".kor.str", ".str", ".jpn.str", ".usa.str", ".uv.str", ".chn.str", ".twn.str",
                ]
            }
        }
    };

    let dominant_primary_suffix = dominant_suffix_from_counts(suffix_counts, default_order);
    let mut order = Vec::with_capacity(default_order.len() + 1);
    if let Some(dom) = dominant_primary_suffix {
        order.push(dom);
    }
    for &suf in default_order {
        if !order.contains(&suf) {
            order.push(suf);
        }
    }
    order
}

/// Compact arena-backed key->value table for a single `.str` file.
///
/// Stores all UTF-8 keys and values in a single contiguous byte buffer with a flat
/// `(key_start, key_len, val_start, val_len)` table and an open-addressed `HashTable<u32>`,
/// eliminating millions of per-entry heap allocations.
#[derive(Clone, Debug, Default)]
pub(crate) struct CompactStrTable {
    blob: Box<[u8]>,
    entries: Box<[(u32, u32, u32, u32)]>,
    index: HashTable<u32>,
}

impl CompactStrTable {
    pub(crate) fn from_text(text: &str) -> Self {
        parse_str_chunk(text, true).table
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn approx_bytes(&self) -> usize {
        self.blob.len()
            + self.entries.len() * std::mem::size_of::<(u32, u32, u32, u32)>()
            + self.index.allocation_size()
    }

    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        let key_bytes = key.as_bytes();
        let hash = FxBuildHasher.hash_one(key_bytes);
        let &slot = self.index.find(hash, |&idx| {
            let (ks, kl, _, _) = self.entries[idx as usize];
            let start = ks as usize;
            &self.blob[start..start + kl as usize] == key_bytes
        })?;
        let (_, _, vs, vl) = self.entries[slot as usize];
        let start = vs as usize;
        std::str::from_utf8(&self.blob[start..start + vl as usize]).ok()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().filter_map(|&(ks, kl, vs, vl)| {
            let k = std::str::from_utf8(&self.blob[ks as usize..ks as usize + kl as usize]).ok()?;
            let v = std::str::from_utf8(&self.blob[vs as usize..vs as usize + vl as usize]).ok()?;
            Some((k, v))
        })
    }
}

#[derive(Default)]
struct CompactStrTableBuilder {
    blob: Vec<u8>,
    entries: Vec<(u32, u32, u32, u32)>,
    index: HashTable<u32>,
    hasher: FxBuildHasher,
}

impl CompactStrTableBuilder {
    fn with_capacity(text_bytes: usize) -> Self {
        let est_entries = (text_bytes / 48).max(16);
        Self {
            blob: Vec::with_capacity(text_bytes.min(64 * 1024 * 1024)),
            entries: Vec::with_capacity(est_entries),
            index: HashTable::with_capacity(est_entries),
            hasher: FxBuildHasher,
        }
    }

    fn insert(&mut self, key: &str, value: &str) -> u32 {
        let key_bytes = key.as_bytes();
        let val_bytes = value.as_bytes();
        let hash = self.hasher.hash_one(key_bytes);
        if let Some(&slot) = self.index.find(hash, |&idx| {
            let (ks, kl, _, _) = self.entries[idx as usize];
            let start = ks as usize;
            &self.blob[start..start + kl as usize] == key_bytes
        }) {
            let val_start = self.blob.len() as u32;
            self.blob.extend_from_slice(val_bytes);
            let entry = &mut self.entries[slot as usize];
            entry.2 = val_start;
            entry.3 = val_bytes.len() as u32;
            return slot;
        }
        let key_start = self.blob.len() as u32;
        self.blob.extend_from_slice(key_bytes);
        let val_start = self.blob.len() as u32;
        self.blob.extend_from_slice(val_bytes);
        let slot = self.entries.len() as u32;
        self.entries.push((
            key_start,
            key_bytes.len() as u32,
            val_start,
            val_bytes.len() as u32,
        ));
        let blob = &self.blob;
        let entries = &self.entries;
        let hasher = &self.hasher;
        self.index.insert_unique(hash, slot, |&idx| {
            let (ks, kl, _, _) = entries[idx as usize];
            let start = ks as usize;
            hasher.hash_one(&blob[start..start + kl as usize])
        });
        slot
    }

    fn relocate_if_not_at_tail(&mut self, slot: u32) {
        let (_, _, vs, vl) = self.entries[slot as usize];
        let start = vs as usize;
        let end = start + vl as usize;
        if end != self.blob.len() {
            let new_start = self.blob.len() as u32;
            self.blob.extend_from_within(start..end);
            self.entries[slot as usize].2 = new_start;
        }
    }

    fn append_continuation_line(&mut self, slot: u32, line: &str) {
        self.relocate_if_not_at_tail(slot);
        self.blob.push(b'\n');
        self.blob.extend_from_slice(line.as_bytes());
        self.entries[slot as usize].3 += 1 + line.len() as u32;
    }

    fn append_raw_suffix(&mut self, slot: u32, suffix: &str) {
        if suffix.is_empty() {
            return;
        }
        self.relocate_if_not_at_tail(slot);
        self.blob.extend_from_slice(suffix.as_bytes());
        self.entries[slot as usize].3 += suffix.len() as u32;
    }

    fn finish(mut self) -> CompactStrTable {
        self.blob.shrink_to_fit();
        self.entries.shrink_to_fit();
        let blob = &self.blob;
        let entries = &self.entries;
        let hasher = &self.hasher;
        self.index.shrink_to_fit(|&idx| {
            let (ks, kl, _, _) = entries[idx as usize];
            let start = ks as usize;
            hasher.hash_one(&blob[start..start + kl as usize])
        });
        CompactStrTable {
            blob: self.blob.into_boxed_slice(),
            entries: self.entries.into_boxed_slice(),
            index: self.index,
        }
    }
}

/// Lightweight path-only plan mapping string group IDs to primary and fallback `.str` paths.
///
/// Consumes only a few KiB regardless of how large the `.str` files are.
#[derive(Clone, Debug, Default)]
pub(crate) struct LazyStrPlan {
    primary: BTreeMap<i32, Box<str>>,
    fallbacks: BTreeMap<i32, Vec<Box<str>>>,
    extra_paths: Vec<Box<str>>,
}

impl LazyStrPlan {
    pub(crate) fn build(
        pairs: Vec<(i32, String)>,
        str_paths: &FxHashSet<&str>,
        base: TextEncoding,
    ) -> Self {
        let mut primary: BTreeMap<i32, Box<str>> = BTreeMap::new();
        let mut fallbacks: BTreeMap<i32, Vec<Box<str>>> = BTreeMap::new();
        let mut extra_paths: Vec<Box<str>> = Vec::new();
        let mut claimed: FxHashSet<String> = FxHashSet::default();
        let mut suffix_counts: FxHashMap<&'static str, usize> = FxHashMap::default();

        for (id, name) in pairs {
            let norm = normalize_archive_path(&name);
            if str_paths.contains(norm.as_str()) {
                if let Some((_, suf)) = strip_known_str_suffix(&norm) {
                    *suffix_counts.entry(suf).or_insert(0) += 1;
                }
                claimed.insert(norm.clone());
                primary.insert(id, norm.into_boxed_str());
            }
        }

        if str_paths.is_empty() {
            return Self {
                primary,
                fallbacks,
                extra_paths,
            };
        }

        let suffixes = pick_str_suffix_order(str_paths, base, &suffix_counts);
        let primary_suffix = suffixes[0];

        // 1. For groups explicitly supplied by `n_string.lst`, derive at most one language fallback
        //    from the group's own stem (or matching canonical leaf) rather than colliding with
        //    repurposed `DEFAULT_STR_GROUPS` entries (e.g. group 26).
        let explicit_primaries: Vec<(i32, Box<str>)> =
            primary.iter().map(|(&id, p)| (id, p.clone())).collect();
        for (group_id, prim_path) in explicit_primaries {
            if let Some((stem, _)) = strip_known_str_suffix(&prim_path) {
                let cand_stems = explicit_fallback_stems(group_id, stem);
                'pick_fallback: for &suf in &suffixes {
                    for cand_stem in &cand_stems {
                        let cand = format!("{cand_stem}{suf}");
                        if str_paths.contains(cand.as_str()) && !claimed.contains(&cand) {
                            claimed.insert(cand.clone());
                            fallbacks
                                .entry(group_id)
                                .or_default()
                                .push(cand.into_boxed_str());
                            break 'pick_fallback;
                        }
                    }
                }
            }
        }

        // 2. Supplement missing canonical groups only when `n_string.lst` did not supply them.
        for &(group_id, stems) in DEFAULT_STR_GROUPS {
            if primary.contains_key(&group_id) {
                continue;
            }
            let mut found_primary = false;
            let mut picked_fallback = false;
            for &suf in &suffixes {
                for &stem in stems {
                    let leaf = stem.rsplit('/').next().unwrap_or(stem);
                    for cand in [format!("{stem}{suf}"), format!("string/{leaf}{suf}")] {
                        if !str_paths.contains(cand.as_str()) || claimed.contains(&cand) {
                            continue;
                        }
                        if !found_primary {
                            claimed.insert(cand.clone());
                            primary.insert(group_id, cand.into_boxed_str());
                            found_primary = true;
                        } else if !picked_fallback {
                            claimed.insert(cand.clone());
                            fallbacks
                                .entry(group_id)
                                .or_default()
                                .push(cand.into_boxed_str());
                            picked_fallback = true;
                        }
                    }
                }
            }
        }

        // 3. Any remaining unclaimed primary-language `.str` files are registered as lazy fallbacks/extras.
        let mut ordered_paths: Vec<&str> = str_paths.iter().copied().collect();
        ordered_paths.sort_unstable();
        for p in ordered_paths {
            if claimed.contains(p) || !has_exact_str_suffix(p, primary_suffix) {
                continue;
            }
            claimed.insert(p.to_owned());
            if let Some((dir, _)) = p.split_once('/')
                && let Some(group_id) = group_id_for_folder(dir)
            {
                fallbacks.entry(group_id).or_default().push(p.into());
            } else {
                extra_paths.push(p.into());
            }
        }

        Self {
            primary,
            fallbacks,
            extra_paths,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.primary.is_empty() && self.fallbacks.is_empty() && self.extra_paths.is_empty()
    }

    #[cfg(feature = "gui")]
    pub(crate) fn has_group(&self, strid: i32) -> bool {
        self.primary.contains_key(&strid) || self.fallbacks.contains_key(&strid)
    }

    pub(crate) fn all_paths(&self) -> Vec<&str> {
        let mut seen = FxHashSet::default();
        let mut out = Vec::with_capacity(self.primary.len() + self.extra_paths.len());
        for p in self.primary.values() {
            if seen.insert(p.as_ref()) {
                out.push(p.as_ref());
            }
        }
        for list in self.fallbacks.values() {
            for p in list {
                if seen.insert(p.as_ref()) {
                    out.push(p.as_ref());
                }
            }
        }
        for p in &self.extra_paths {
            if seen.insert(p.as_ref()) {
                out.push(p.as_ref());
            }
        }
        out
    }
}

struct CachedStrTable {
    table: Arc<CompactStrTable>,
    bytes: usize,
    last_tick: AtomicU64,
}

#[derive(Default)]
struct LazyStrCache {
    tables: FxHashMap<Box<str>, CachedStrTable>,
    total_bytes: usize,
}

impl LazyStrCache {
    fn evict_to_budget(&mut self, budget: usize, keep: Option<&str>) {
        if self.total_bytes <= budget || self.tables.len() <= LAZY_STR_MIN_RESIDENT {
            return;
        }
        // An interactive insert typically needs just one victim. Avoid building
        // a heap for that case, and never evict the table we just loaded.
        if let Some(keep) = keep {
            let oldest = self
                .tables
                .iter()
                .filter(|(k, _)| k.as_ref() != keep)
                .min_by_key(|(_, table)| table.last_tick.load(Ordering::Relaxed))
                .map(|(key, _)| key.clone());
            if let Some(key) = oldest
                && let Some(table) = self.tables.remove(&key)
            {
                self.total_bytes = self.total_bytes.saturating_sub(table.bytes);
            }
            if self.total_bytes <= budget || self.tables.len() <= LAZY_STR_MIN_RESIDENT {
                return;
            }
        }
        // A search can leave hundreds of tables above the interactive budget.
        // Heapify once rather than rescanning the entire cache for each eviction.
        let candidates: Vec<_> = self
            .tables
            .iter()
            .filter(|(key, _)| Some(key.as_ref()) != keep)
            .map(|(key, table)| {
                (
                    std::cmp::Reverse(table.last_tick.load(Ordering::Relaxed)),
                    key.as_ref(),
                    table.bytes,
                )
            })
            .collect();
        let mut oldest = std::collections::BinaryHeap::from(candidates);
        let mut victims = Vec::new();
        while self.total_bytes > budget && self.tables.len() - victims.len() > LAZY_STR_MIN_RESIDENT
        {
            let Some((_, key, bytes)) = oldest.pop() else {
                break;
            };
            victims.push(key.to_owned());
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
        for key in victims {
            self.tables.remove(key.as_str());
        }
    }
}

// Splitting by hash keeps each sort interruptible between small buckets.
type KeyBucket = Vec<(u64, u32)>;
struct CrossKeyIndex {
    paths: Box<[(Option<i32>, Box<str>)]>,
    buckets: Box<[KeyBucket]>,
}

/// On-demand, byte-budgeted LRU string-link resolver for NKPI and Protected archives.
///
/// Only parses `.str` groups that are actually queried and never eagerly loads `.kor.str`
/// fallbacks or unaccessed groups (cinematics, events, UI).
pub(crate) struct LazyStringLinks {
    plan: LazyStrPlan,
    clock: AtomicU64,
    bulk_pins: Arc<AtomicUsize>,
    load_gates: Mutex<FxHashMap<Box<str>, Arc<BuildGate>>>,
    cache: RwLock<LazyStrCache>,
    cross_index: RetryCache<CrossKeyIndex>,
}

impl LazyStringLinks {
    #[cfg(test)]
    pub(crate) fn new(plan: LazyStrPlan) -> Self {
        Self::new_with_pin(plan, Arc::new(AtomicUsize::new(0)))
    }

    pub(crate) fn new_with_pin(plan: LazyStrPlan, bulk_pins: Arc<AtomicUsize>) -> Self {
        Self {
            plan,
            clock: AtomicU64::new(1),
            bulk_pins,
            load_gates: Mutex::new(FxHashMap::default()),
            cache: RwLock::new(LazyStrCache::default()),
            cross_index: RetryCache::new(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.plan.is_empty()
    }

    /// Leave recent tables warm after a search, without retaining the bulk budget.
    pub(crate) fn restore_interactive_budget(&self) {
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        if self.bulk_pins.load(Ordering::Acquire) == 0 {
            cache.evict_to_budget(LAZY_STR_LRU_BUDGET_BYTES, None);
        }
    }

    pub(crate) fn trim_lru(&self) {
        if self.bulk_pins.load(Ordering::Acquire) > 0 {
            return;
        }
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        // A search may have acquired its pin while we waited for the writer lock.
        if self.bulk_pins.load(Ordering::Acquire) > 0 {
            return;
        }
        guard.tables.clear();
        guard.tables.shrink_to_fit();
        guard.total_bytes = 0;
    }

    fn next_tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed)
    }

    // Scan one immutable table outside the LRU lock. Misses on unrelated
    // paths can then publish without waiting for a full key or value scan.
    fn cached_table(&self, path: &str) -> Option<Arc<CompactStrTable>> {
        let cache = self.cache.read().unwrap_or_else(|e| e.into_inner());
        cache.tables.get(path).map(|entry| Arc::clone(&entry.table))
    }

    fn build_cross_index(
        &self,
        scan_uncached: &impl Fn(&[&str]) -> Vec<Vec<u64>>,
        cancel: SearchCancel<'_>,
    ) -> Result<CrossKeyIndex, ()> {
        cancel.check()?;
        let mut seen: FxHashSet<&str> = FxHashSet::default();
        let mut paths: Vec<(Option<i32>, Box<str>)> =
            Vec::with_capacity(self.plan.primary.len() + self.plan.extra_paths.len());
        for (&id, p) in &self.plan.primary {
            if seen.insert(p.as_ref()) {
                paths.push((Some(id), p.clone()));
            }
        }
        for list in self.plan.fallbacks.values() {
            for p in list {
                if seen.insert(p.as_ref()) {
                    paths.push((None, p.clone()));
                }
            }
        }
        for p in &self.plan.extra_paths {
            if seen.insert(p.as_ref()) {
                paths.push((None, p.clone()));
            }
        }

        let mut buckets = vec![KeyBucket::new(); 256];
        let mut uncached: Vec<(u32, &str)> = Vec::new();
        for (idx, (_, path)) in paths.iter().enumerate() {
            cancel.check()?;
            let path_idx = idx as u32;
            if let Some(table) = self.cached_table(path) {
                for &(start, len, _, _) in &table.entries {
                    cancel.check()?;
                    let key = &table.blob[start as usize..start as usize + len as usize];
                    let hash = FxBuildHasher.hash_one(key);
                    buckets[hash as u8 as usize].push((hash, path_idx));
                }
            } else {
                uncached.push((path_idx, path.as_ref()));
            }
        }
        if !uncached.is_empty() {
            cancel.check()?;
            let uncached_paths: Vec<&str> = uncached.iter().map(|&(_, p)| p).collect();
            let batch = serial_read(|| scan_uncached(&uncached_paths));
            for ((path_idx, _), hashes) in uncached.into_iter().zip(batch) {
                for h in hashes {
                    cancel.check()?;
                    buckets[h as u8 as usize].push((h, path_idx));
                }
            }
        }
        for bucket in &mut buckets {
            cancel.check()?;
            bucket.sort_unstable();
            bucket.dedup();
            bucket.shrink_to_fit();
        }
        Ok(CrossKeyIndex {
            paths: paths.into_boxed_slice(),
            buckets: buckets.into_boxed_slice(),
        })
    }

    fn lookup_in_path(
        &self,
        path: &str,
        key: &str,
        load_text: &impl Fn(&str) -> Option<String>,
        cancel: SearchCancel<'_>,
    ) -> Option<String> {
        cancel.check().ok()?;
        // Fast path: concurrent read-only hit without blocking other reader threads.
        {
            let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = guard.tables.get(path) {
                entry.last_tick.store(self.next_tick(), Ordering::Relaxed);
                return entry.table.get(key).map(str::to_owned);
            }
        }

        // Slow path: serialize misses per path so parallel workers loading different `.str`
        // files do not block each other, while duplicate misses for the same file load once.
        let gate = {
            let mut gates = self.load_gates.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = gates.get(path) {
                Arc::clone(existing)
            } else {
                let g = Arc::new(BuildGate::default());
                gates.insert(path.into(), Arc::clone(&g));
                g
            }
        };

        // Keep gate cleanup outside the fallible load, even on cancellation.
        let found = (|| {
            let _gate = gate.enter(cancel).ok()?;
            let cached_hit = {
                let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
                guard.tables.get(path).map(|entry| {
                    entry.last_tick.store(self.next_tick(), Ordering::Relaxed);
                    entry.table.get(key).map(str::to_owned)
                })
            };
            if let Some(val) = cached_hit {
                val
            } else {
                cancel.check().ok()?;
                let table = match serial_read(|| load_text(path)) {
                    Some(text) => parse_str_chunk_checked(&text, true, cancel)?.table,
                    None => CompactStrTable::default(),
                };
                cancel.check().ok()?;
                let found = table.get(key).map(str::to_owned);
                let bytes = table.approx_bytes();
                let tick = self.next_tick();

                let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
                cancel.check().ok()?;
                if let Some(old) = guard.tables.insert(
                    path.into(),
                    CachedStrTable {
                        table: Arc::new(table),
                        bytes,
                        last_tick: AtomicU64::new(tick),
                    },
                ) {
                    guard.total_bytes = guard.total_bytes.saturating_sub(old.bytes);
                }
                guard.total_bytes = guard.total_bytes.saturating_add(bytes);

                let budget = if self.bulk_pins.load(Ordering::Acquire) > 0 {
                    LAZY_STR_BULK_HARD_CAP_BYTES
                } else {
                    LAZY_STR_LRU_BUDGET_BYTES
                };
                guard.evict_to_budget(budget, Some(path));

                found
            }
        })();

        {
            let mut gates = self.load_gates.lock().unwrap_or_else(|e| e.into_inner());
            // Release our reference under the registry lock. Otherwise two
            // departing waiters can each observe the other and strand the gate.
            drop(gate);
            if let Some(existing) = gates.get(path)
                && Arc::strong_count(existing) == 1
            {
                gates.remove(path);
            }
        }

        found
    }

    fn lookup_raw(
        &self,
        strid: i32,
        strname: &str,
        load_text: &impl Fn(&str) -> Option<String>,
        scan_uncached: &impl Fn(&[&str]) -> Vec<Vec<u64>>,
        cancel: SearchCancel<'_>,
    ) -> Option<(String, Option<i32>)> {
        let own_primary = self.plan.primary.get(&strid).map(Box::as_ref);
        if let Some(path) = own_primary
            && let Some(val) = self.lookup_in_path(path, strname, load_text, cancel)
        {
            return Some((val, None));
        }
        let own_fallbacks = self
            .plan
            .fallbacks
            .get(&strid)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for path in own_fallbacks {
            cancel.check().ok()?;
            if let Some(val) = self.lookup_in_path(path, strname, load_text, cancel) {
                return Some((val, None));
            }
        }

        // Deterministic cross-group / extra lookup via a lazily built compact key-hash index.
        cancel.check().ok()?;
        let cross = self
            .cross_index
            .get_or_try_init(cancel, || self.build_cross_index(scan_uncached, cancel))
            .ok()?;
        let key_hash = FxBuildHasher.hash_one(strname.as_bytes());
        let bucket = &cross.buckets[key_hash as u8 as usize];
        let start = bucket.partition_point(|&(h, _)| h < key_hash);
        for &(h, path_idx) in &bucket[start..] {
            if h != key_hash {
                break;
            }
            let (group_tag, ref path) = cross.paths[path_idx as usize];
            if own_primary == Some(path.as_ref())
                || own_fallbacks.iter().any(|p| p.as_ref() == path.as_ref())
            {
                continue;
            }
            if let Some(val) = self.lookup_in_path(path, strname, load_text, cancel) {
                let cross_id = group_tag.filter(|&id| id != strid);
                return Some((val, cross_id));
            }
        }

        None
    }

    pub(crate) fn lookup_title(
        &self,
        id: i32,
        key: &str,
        load: impl Fn(&str) -> Option<String>,
        scan: impl Fn(&[&str]) -> Vec<Vec<u64>>,
        cancel: SearchCancel<'_>,
    ) -> Option<String> {
        let (value, _) = self.lookup_raw(id, key, &load, &scan, cancel)?;
        let value = clean_str_display_owned(value);
        if value.trim_ascii() == key
            && is_numeric_title_key(key)
            && let Some(primary) = self.plan.primary.get(&id)
        {
            for path in self.plan.fallbacks.get(&id).into_iter().flatten() {
                if same_table_language_variant(primary, path)
                    && let Some(other) = self.lookup_in_path(path, key, &load, cancel)
                    && usable_title(key, &other)
                {
                    return Some(clean_str_display_owned(other));
                }
            }
        }
        Some(value)
    }

    pub(crate) fn lookup_str_opt(
        &self,
        strid: i32,
        strname: &str,
        load_text: impl Fn(&str) -> Option<String>,
        scan_uncached: impl Fn(&[&str]) -> Vec<Vec<u64>>,
    ) -> Option<String> {
        self.lookup_raw(
            strid,
            strname,
            &load_text,
            &scan_uncached,
            Default::default(),
        )
        .map(|(val, _)| clean_str_display_owned(val))
    }

    #[cfg(feature = "gui")]
    pub(crate) fn get_str_text(
        &self,
        strid: i32,
        strname: &str,
        load_text: impl Fn(&str) -> Option<String>,
        scan_uncached: impl Fn(&[&str]) -> Vec<Vec<u64>>,
    ) -> String {
        if let Some((val, cross_id)) = self.lookup_raw(
            strid,
            strname,
            &load_text,
            &scan_uncached,
            Default::default(),
        ) {
            let clean = clean_str_display(&val);
            return match cross_id {
                Some(other) => format!("{clean}（来自组 #{other}）"),
                None => clean,
            };
        }
        if !self.plan.has_group(strid) {
            return format!("未找到字符串组 #{strid}（键 {strname}）");
        }
        format!("未找到字符串链接::{strname}")
    }

    /// Streams over all planned `.str` tables in parallel without inflating the LRU cache.
    pub(crate) fn matching_str_keys(
        &self,
        keyword: &str,
        start_match: bool,
        use_like: bool,
        load_text: impl Fn(&str) -> Option<String> + Sync,
    ) -> (usize, HashSet<String>) {
        let matcher = KeywordMatcher::new(keyword, start_match, use_like);
        let paths = self.plan.all_paths();
        let per_path: Vec<(usize, Vec<String>)> = paths
            .par_iter()
            .map(|&path| {
                let mut local_count = 0usize;
                let mut local_keys = HashSet::new();
                if let Some(table) = self.cached_table(path) {
                    for (k, v) in table.iter() {
                        let clean = v.strip_prefix(GBK_MARKER_STR).unwrap_or(v);
                        if matcher.matches(clean) {
                            local_count += 1;
                            local_keys.insert(k.to_owned());
                        }
                    }
                } else if let Some(text) = load_text(path) {
                    local_count += match_str_text_streaming(&text, &matcher, &mut local_keys);
                }
                (local_count, local_keys.into_iter().collect())
            })
            .collect();
        let mut count = 0usize;
        let mut keys = HashSet::new();
        for (c, ks) in per_path {
            count += c;
            keys.extend(ks);
        }
        (count, keys)
    }
}

/// Streams `.str` text line-by-line to find keys whose final (post-overwrite, post-continuation)
/// display value matches `matcher`, avoiding allocating a full `CompactStrTable` for uncached files.
fn match_str_text_streaming<'a>(
    text: &'a str,
    matcher: &KeywordMatcher,
    out_keys: &mut HashSet<String>,
) -> usize {
    let text = text.trim_start_matches('\u{feff}');
    let mut cur_key: Option<&'a str> = None;
    let mut cur_val = String::new();
    let mut file_matched: FxHashSet<&'a str> = FxHashSet::default();
    let flush = |key: &'a str, val: &str, matched: &mut FxHashSet<&'a str>| {
        let clean = val.strip_prefix(GBK_MARKER_STR).unwrap_or(val);
        if matcher.matches(clean) {
            matched.insert(key);
        } else {
            matched.remove(key);
        }
    };
    for line in text.split(['\r', '\n']) {
        if line.is_empty() || line.trim_start().starts_with("//") {
            continue;
        }
        if let Some((key, value)) = line.split_once('>')
            && is_str_key_bytes(key.as_bytes())
        {
            if let Some(prev_key) = cur_key.replace(key) {
                flush(prev_key, &cur_val, &mut file_matched);
            }
            cur_val.clear();
            cur_val.push_str(value);
        } else if cur_key.is_some() {
            cur_val.push('\n');
            cur_val.push_str(line);
        }
    }
    if let Some(prev_key) = cur_key {
        flush(prev_key, &cur_val, &mut file_matched);
    }
    let matched_count = file_matched.len();
    for k in file_matched {
        out_keys.insert(k.to_owned());
    }
    matched_count
}

#[derive(Clone, Debug, Default)]
pub struct StringView {
    files: BTreeMap<i32, StrListFile>,
    fallbacks: BTreeMap<i32, Vec<StrListFile>>,
    extra_files: Vec<StrListFile>,
    mapped_paths: HashSet<String>,
}

#[derive(Clone, Debug)]
struct StrListFile {
    file_name_lower: String,
    entries: CompactStrTable,
}

enum DecodeJob {
    Primary(i32, String, Vec<u8>),
    Fallback(i32, String, Vec<u8>),
    Extra(String, Vec<u8>),
}

fn decode_jobs<T: Send, U: Send>(
    jobs: Vec<T>,
    parallel: bool,
    decode: impl Fn(T) -> U + Sync + Send,
) -> Vec<U> {
    if parallel {
        jobs.into_par_iter().map(decode).collect()
    } else {
        jobs.into_iter().map(decode).collect()
    }
}

impl StringView {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.fallbacks.is_empty() && self.extra_files.is_empty()
    }

    /// Loads `n_string.lst` (both Classic `0xB0 0xD0` binary and plain-text formats).
    pub fn load<'a, F>(
        &mut self,
        lst_data: &[u8],
        lst_len: usize,
        strtable: &StringTable,
        codec: TextCodec,
        parallel: bool,
        mut read_file: F,
    ) -> usize
    where
        F: FnMut(&str) -> Option<Cow<'a, [u8]>>,
    {
        self.files.clear();
        self.fallbacks.clear();
        self.extra_files.clear();
        self.mapped_paths.clear();
        if lst_len == 0 || lst_data.is_empty() {
            return 0;
        }

        let pairs = if lst_len >= 12 && is_classic_script_magic(lst_data) {
            parse_binary_n_string_lst(lst_data, lst_len, strtable)
        } else {
            let text = decode_text_fast(
                "n_string.lst",
                &lst_data[..lst_len.min(lst_data.len())],
                codec,
            );
            parse_text_n_string_lst(&text)
        };

        let mut work: Vec<(i32, String, Vec<u8>)> = Vec::with_capacity(pairs.len());
        for (id, name) in pairs {
            self.mapped_paths.insert(normalize_archive_path(&name));
            if let Some(raw) = read_file(&name) {
                work.push((id, name, raw.into_owned()));
            }
        }

        let parsed = decode_jobs(work, parallel, |(id, file_name, raw)| {
            let entries = decode_str_entries(&file_name, &raw, codec, parallel);
            (
                id,
                StrListFile {
                    file_name_lower: normalize_archive_path(&file_name),
                    entries,
                },
            )
        });

        let loaded = parsed.len();
        for (id, file) in parsed {
            self.files.insert(id, file);
        }
        loaded
    }

    /// Auto-indexes `.str` files directly from the archive path list when `n_string.lst`
    /// is missing or supplements missing canonical groups & secondary language fallbacks.
    pub fn auto_index_from_paths<F>(
        &mut self,
        all_paths_lower: &[String],
        codec: TextCodec,
        parallel: bool,
        mut read_file: F,
    ) -> usize
    where
        F: FnMut(&str) -> Option<Vec<u8>>,
    {
        let str_paths: FxHashSet<&str> = all_paths_lower
            .iter()
            .map(String::as_str)
            .filter(|p| p.ends_with(".str"))
            .collect();
        if str_paths.is_empty() {
            return 0;
        }

        let mut suffix_counts: FxHashMap<&'static str, usize> = FxHashMap::default();
        for f in self.files.values() {
            if let Some((_, suf)) = strip_known_str_suffix(&f.file_name_lower) {
                *suffix_counts.entry(suf).or_insert(0) += 1;
            }
        }
        let suffixes = pick_str_suffix_order(&str_paths, codec.base, &suffix_counts);
        let primary_suffix = suffixes[0];

        let mut jobs: Vec<DecodeJob> = Vec::new();
        let mut claimed: HashSet<String> = self
            .files
            .values()
            .map(|f| f.file_name_lower.clone())
            .collect();

        for (&group_id, file) in &self.files {
            if let Some((stem, _)) = strip_known_str_suffix(&file.file_name_lower) {
                let cand_stems = explicit_fallback_stems(group_id, stem);
                'pick_fallback: for &suf in &suffixes {
                    for cand_stem in &cand_stems {
                        let cand = format!("{cand_stem}{suf}");
                        if str_paths.contains(cand.as_str())
                            && !claimed.contains(&cand)
                            && let Some(raw) = read_file(&cand)
                        {
                            claimed.insert(cand.clone());
                            jobs.push(DecodeJob::Fallback(group_id, cand, raw));
                            break 'pick_fallback;
                        }
                    }
                }
            }
        }

        for &(group_id, stems) in DEFAULT_STR_GROUPS {
            if self.files.contains_key(&group_id) {
                continue;
            }
            let mut found_primary = false;
            let mut picked_fallback = false;
            for &suf in &suffixes {
                for &stem in stems {
                    let leaf = stem.rsplit('/').next().unwrap_or(stem);
                    for cand in [format!("{stem}{suf}"), format!("string/{leaf}{suf}")] {
                        if !str_paths.contains(cand.as_str()) || claimed.contains(&cand) {
                            continue;
                        }
                        if let Some(raw) = read_file(&cand) {
                            claimed.insert(cand.clone());
                            if !found_primary {
                                jobs.push(DecodeJob::Primary(group_id, cand, raw));
                                found_primary = true;
                            } else if !picked_fallback {
                                jobs.push(DecodeJob::Fallback(group_id, cand, raw));
                                picked_fallback = true;
                            }
                        }
                    }
                }
            }
        }

        let mut ordered_paths: Vec<_> = str_paths.iter().copied().collect();
        ordered_paths.sort_unstable();
        for p in ordered_paths {
            if claimed.contains(p) || !has_exact_str_suffix(p, primary_suffix) {
                continue;
            }
            if let Some(raw) = read_file(p) {
                claimed.insert(p.to_owned());
                if let Some((dir, _)) = p.split_once('/')
                    && let Some(group_id) = group_id_for_folder(dir)
                {
                    jobs.push(DecodeJob::Fallback(group_id, p.to_owned(), raw));
                } else {
                    jobs.push(DecodeJob::Extra(p.to_owned(), raw));
                }
            }
        }

        let results = decode_jobs(jobs, parallel, |job| match job {
            DecodeJob::Primary(id, name, raw) => {
                let entries = decode_str_entries(&name, &raw, codec, parallel);
                (
                    Some((true, id)),
                    StrListFile {
                        file_name_lower: normalize_archive_path(&name),
                        entries,
                    },
                )
            }
            DecodeJob::Fallback(id, name, raw) => {
                let entries = decode_str_entries(&name, &raw, codec, parallel);
                (
                    Some((false, id)),
                    StrListFile {
                        file_name_lower: normalize_archive_path(&name),
                        entries,
                    },
                )
            }
            DecodeJob::Extra(name, raw) => {
                let entries = decode_str_entries(&name, &raw, codec, parallel);
                (
                    None,
                    StrListFile {
                        file_name_lower: normalize_archive_path(&name),
                        entries,
                    },
                )
            }
        });

        let mut added = 0usize;
        for (slot, file) in results {
            match slot {
                Some((true, id)) => {
                    self.files.entry(id).or_insert_with(|| {
                        added += 1;
                        file
                    });
                }
                Some((false, id)) => self.fallbacks.entry(id).or_default().push(file),
                None => self.extra_files.push(file),
            }
        }
        added
    }

    pub(super) fn is_mapped_path(&self, path: &str) -> bool {
        self.mapped_paths.contains(path)
    }

    pub(super) fn reload_str_file(&mut self, file_name_lower: &str, raw: &[u8], codec: TextCodec) {
        let mut slots = self
            .files
            .values_mut()
            .chain(self.fallbacks.values_mut().flatten())
            .chain(self.extra_files.iter_mut())
            .filter(|slot| slot.file_name_lower == file_name_lower);
        if let Some(first) = slots.next() {
            first.entries = decode_str_entries(file_name_lower, raw, codec, false);
            for slot in slots {
                slot.entries.clone_from(&first.entries);
            }
        }
    }

    fn lookup_raw(&self, strid: i32, strname: &str) -> Option<(&str, Option<i32>)> {
        if let Some(val) = self.files.get(&strid).and_then(|f| f.entries.get(strname)) {
            return Some((val, None));
        }
        if let Some(extras) = self.fallbacks.get(&strid) {
            for file in extras {
                if let Some(val) = file.entries.get(strname) {
                    return Some((val, None));
                }
            }
        }
        for (&other_id, file) in &self.files {
            if other_id != strid
                && let Some(val) = file.entries.get(strname)
            {
                return Some((val, Some(other_id)));
            }
        }
        for (&other_id, extras) in &self.fallbacks {
            if other_id != strid {
                for file in extras {
                    if let Some(val) = file.entries.get(strname) {
                        return Some((val, None));
                    }
                }
            }
        }
        for file in &self.extra_files {
            if let Some(val) = file.entries.get(strname) {
                return Some((val, None));
            }
        }
        None
    }

    pub(crate) fn lookup_title(&self, id: i32, key: &str) -> Option<String> {
        let value = self.lookup_str_opt(id, key)?;
        if value.trim_ascii() == key
            && is_numeric_title_key(key)
            && let Some(primary) = self.files.get(&id)
        {
            for file in self.fallbacks.get(&id).into_iter().flatten() {
                if same_table_language_variant(&primary.file_name_lower, &file.file_name_lower)
                    && let Some(other) = file.entries.get(key)
                    && usable_title(key, other)
                {
                    return Some(clean_str_display(other));
                }
            }
        }
        Some(value)
    }

    /// Resolves `<strid::strname>`, returning `None` if absent across all tables.
    pub fn lookup_str_opt(&self, strid: i32, strname: &str) -> Option<String> {
        self.lookup_raw(strid, strname)
            .map(|(val, _)| clean_str_display(val))
    }

    pub fn get_str_text(&self, strid: i32, strname: &str) -> String {
        if let Some((val, cross_id)) = self.lookup_raw(strid, strname) {
            let clean = clean_str_display(val);
            return match cross_id {
                Some(other) => format!("{clean}（来自组 #{other}）"),
                None => clean,
            };
        }
        if !self.files.contains_key(&strid) && !self.fallbacks.contains_key(&strid) {
            return format!("未找到字符串组 #{strid}（键 {strname}）");
        }
        format!("未找到字符串链接::{strname}")
    }

    pub fn search_in_files(
        &self,
        out: &mut HashSet<(i32, i32)>,
        strtable: &StringTable,
        keyword: &str,
        start_match: bool,
        use_like: bool,
    ) {
        let matcher = KeywordMatcher::new(keyword, start_match, use_like);
        let mut scan_group = |group_id: i32, file: &StrListFile| {
            for (k, v) in file.entries.iter() {
                let clean = v.strip_prefix(GBK_MARKER_STR).unwrap_or(v);
                if matcher.matches(clean)
                    && let Some(num) = strtable.get_index(k)
                    && let Ok(idx) = i32::try_from(num)
                {
                    out.insert((group_id, idx));
                }
            }
        };
        for (&group_id, file) in &self.files {
            scan_group(group_id, file);
        }
        for (&group_id, extras) in &self.fallbacks {
            for file in extras {
                scan_group(group_id, file);
            }
        }
    }

    /// Collects `.str` keys whose cleaned display value matches `keyword`
    /// (used for reverse-matching `<id::key>` links in plain-text Classic PVF scripts).
    pub fn matching_str_keys(
        &self,
        keyword: &str,
        start_match: bool,
        use_like: bool,
    ) -> (usize, HashSet<String>) {
        let matcher = KeywordMatcher::new(keyword, start_match, use_like);
        let mut count = 0usize;
        let mut keys = HashSet::new();
        let all_files = self
            .files
            .values()
            .chain(self.fallbacks.values().flatten())
            .chain(self.extra_files.iter());
        for file in all_files {
            for (k, v) in file.entries.iter() {
                let clean = v.strip_prefix(GBK_MARKER_STR).unwrap_or(v);
                if matcher.matches(clean) {
                    count += 1;
                    keys.insert(k.to_owned());
                }
            }
        }
        (count, keys)
    }
}

// Some localized tables map a numeric title key literally to itself. Only
// borrow a real title from a language sibling, never from an unrelated group.
fn is_numeric_title_key(key: &str) -> bool {
    ["name_", "name2_", "equip_name_"].iter().any(|prefix| {
        key.strip_prefix(prefix)
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn same_table_language_variant(primary: &str, other: &str) -> bool {
    let Some((stem, suffix)) = strip_known_str_suffix(primary) else {
        return false;
    };
    strip_known_str_suffix(other)
        .is_some_and(|(other_stem, other_suffix)| stem == other_stem && suffix != other_suffix)
}

fn usable_title(key: &str, value: &str) -> bool {
    let value = value.strip_prefix(GBK_MARKER_STR).unwrap_or(value).trim();
    !value.is_empty()
        && value != key
        && !is_numeric_title_key(value)
        && !value.contains('\u{fffd}')
        && !value.starts_with('<')
}

fn clean_str_display_owned(val: String) -> String {
    match val.strip_prefix(GBK_MARKER_STR) {
        Some(clean) => clean.to_owned(),
        None => val,
    }
}

fn clean_str_display(val: &str) -> String {
    val.strip_prefix(GBK_MARKER_STR).unwrap_or(val).to_owned()
}

fn parse_binary_n_string_lst(
    lst_data: &[u8],
    lst_len: usize,
    strtable: &StringTable,
) -> Vec<(i32, String)> {
    let mut out = Vec::new();
    let limit = lst_len.min(lst_data.len());
    let mut i = 2usize;
    while i + 5 <= limit {
        if lst_data[i] == 11 && i + 6 <= limit && lst_data[i + 1] == 7 {
            i += 6;
            continue;
        }
        if i + 10 <= limit && lst_data[i] == 2 && matches!(lst_data[i + 5], 6..=8) {
            let lst_id = read_i32_le(lst_data, i + 1);
            let str_idx = read_i32_le(lst_data, i + 6);
            if let Some(name) = strtable.get_str(str_idx)
                && !name.is_empty()
            {
                out.push((lst_id, name.to_owned()));
            }
            i += 10;
            continue;
        }
        i += 5;
    }
    out
}

pub fn parse_text_n_string_lst(text: &str) -> Vec<(i32, String)> {
    let mut out = Vec::new();
    let mut pending_id: Option<i32> = None;
    for raw_line in text.trim_start_matches('\u{feff}').split(['\r', '\n']) {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(bt_start) = line.find('`')
            && let Some(bt_rel) = line[bt_start + 1..].find('`')
        {
            let before = line[..bt_start].trim();
            let path = line[bt_start + 1..bt_start + 1 + bt_rel].trim();
            if let Ok(id) = before.parse::<i32>() {
                out.push((id, path.to_owned()));
                pending_id = None;
            } else if let Some(id) = pending_id.take() {
                out.push((id, path.to_owned()));
            }
            continue;
        }
        if let Ok(id) = line.parse::<i32>() {
            pending_id = Some(id);
        }
    }
    out
}

fn decode_str_entries(
    file_name: &str,
    raw: &[u8],
    codec: TextCodec,
    parallel: bool,
) -> CompactStrTable {
    let path = file_name.to_ascii_lowercase();
    if parallel && let Some(parts) = map_str_chunks(&path, raw, codec, parse_str_chunk) {
        let est_bytes: usize = parts.iter().map(|part| part.table.blob.len()).sum();
        let mut builder = CompactStrTableBuilder::with_capacity(est_bytes);
        let mut last_slot: Option<u32> = None;
        for part in parts {
            // Attach continuations before overwriting any duplicate keys. A run
            // of continuation-only chunks still belongs to the last real key.
            if !part.leading.is_empty()
                && let Some(prev) = last_slot
            {
                builder.append_raw_suffix(prev, &part.leading);
            }
            let mut next_last = last_slot;
            for (idx, (k, v)) in part.table.iter().enumerate() {
                let slot = builder.insert(k, v);
                if part.last_slot == Some(idx as u32) {
                    next_last = Some(slot);
                }
            }
            last_slot = next_last;
        }
        return builder.finish();
    }
    CompactStrTable::from_text(&decode_text_fast(&path, raw, codec))
}

#[derive(Default)]
struct StrChunk {
    leading: String,
    table: CompactStrTable,
    last_slot: Option<u32>,
}

fn parse_str_chunk(text: &str, first: bool) -> StrChunk {
    parse_str_chunk_checked(text, first, Default::default()).expect("uncancellable parse")
}

fn parse_str_chunk_checked(text: &str, first: bool, cancel: SearchCancel<'_>) -> Option<StrChunk> {
    cancel.check().ok()?;
    let text = if first {
        text.trim_start_matches('\u{feff}')
    } else {
        text
    };
    let mut leading = String::new();
    let mut builder = CompactStrTableBuilder::with_capacity(text.len());
    let mut last_slot: Option<u32> = None;
    for line in text.split(['\r', '\n']) {
        cancel.check().ok()?;
        if line.is_empty() || line.trim_start().starts_with("//") {
            continue;
        }
        if let Some((key, value)) = line.split_once('>')
            && is_str_key_bytes(key.as_bytes())
        {
            last_slot = Some(builder.insert(key, value));
        } else if let Some(slot) = last_slot {
            builder.append_continuation_line(slot, line);
        } else if !first {
            leading.push('\n');
            leading.push_str(line);
        }
    }
    Some(StrChunk {
        leading,
        table: builder.finish(),
        last_slot,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn to_map(table: &CompactStrTable) -> HashMap<String, String> {
        table
            .iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    #[test]
    fn chunked_links_join_continuation_only_chunks_and_strip_only_the_initial_bom() {
        let codec = TextCodec {
            base: TextEncoding::JP,
            comment: TextEncoding::KR,
        };
        let long = "x".repeat(70_000);
        let text = format!(
            "\u{feff}\u{feff}first>initial\r\ndup>old\rfirst>last\n//{long}\r\n\
             {long}\n// ignored\r{long}\r\n>more\n//{long}\n\u{feff}inside>value\rdup>new\rtail"
        );
        for raw in [
            text.as_bytes().to_vec(),
            [b"\xff\xfe".as_slice(), &TextEncoding::Unicode.encode(&text)].concat(),
        ] {
            let path = "strings/test.STR";
            let serial = decode_str_entries(path, &raw, codec, false);
            let parallel = decode_str_entries(path, &raw, codec, true);
            assert_eq!(to_map(&parallel), to_map(&serial));
            assert_eq!(parallel.len(), 3);
            assert_eq!(
                parallel.get("first"),
                Some(format!("last\n{long}\n{long}\n>more").as_str())
            );
            assert_eq!(parallel.get("\u{feff}inside"), Some("value"));
            assert_eq!(parallel.get("dup"), Some("new\ntail"));
        }
    }

    #[test]
    fn chunked_links_keep_continuations_and_last_duplicate_in_source_order() {
        let codec = TextCodec {
            base: TextEncoding::KR,
            comment: TextEncoding::KR,
        };
        let mut bytes = b"key>original\r\n".to_vec();
        bytes.extend_from_slice(&TextEncoding::KR.encode("other>문자열\r\n").repeat(30_000));
        bytes.extend_from_slice(b"key>last\r\n// ignored\r\n continued\nmore");
        let serial = decode_str_entries("a.kor.str", &bytes, codec, false);
        let parallel = decode_str_entries("a.kor.str", &bytes, codec, true);
        assert_eq!(to_map(&parallel), to_map(&serial));
        assert_eq!(parallel.get("key"), Some("last\n continued\nmore"));
    }

    #[test]
    fn lazy_plan_respects_uv_suffix_and_group_26_without_default_collision() {
        let pairs = vec![
            (3, "String/equipment.uv.str".to_owned()),
            (26, "String/StoryBookQuest.uv.str".to_owned()),
        ];
        let str_paths: FxHashSet<&str> = [
            "string/equipment.uv.str",
            "string/equipment.kor.str",
            "string/storybookquest.uv.str",
            "string/storybookquest.kor.str",
            "string/equipmenteffect.kor.str",
            "string/cinematic.uv.str",
            "string/cinematic.kor.str",
        ]
        .into_iter()
        .collect();
        let plan = LazyStrPlan::build(pairs, &str_paths, TextEncoding::KR);
        assert_eq!(
            plan.primary.get(&3).map(Box::as_ref),
            Some("string/equipment.uv.str")
        );
        assert_eq!(
            plan.fallbacks
                .get(&3)
                .map(|v| v.iter().map(Box::as_ref).collect::<Vec<_>>()),
            Some(vec!["string/equipment.kor.str"])
        );
        assert_eq!(
            plan.primary.get(&26).map(Box::as_ref),
            Some("string/storybookquest.uv.str")
        );
        assert_eq!(
            plan.fallbacks
                .get(&26)
                .map(|v| v.iter().map(Box::as_ref).collect::<Vec<_>>()),
            Some(vec!["string/storybookquest.kor.str"])
        );
        assert!(
            !plan.extra_paths.iter().any(|p| p.ends_with(".kor.str")),
            "unclaimed .kor.str files must not pollute extra_paths when .uv.str is primary"
        );
    }

    #[test]
    fn lazy_matching_str_keys_streaming_handles_overwrites_and_continuations() {
        let pairs = vec![(3, "string/equipment.chn.str".to_owned())];
        let str_paths: FxHashSet<&str> = ["string/equipment.chn.str"].into_iter().collect();
        let plan = LazyStrPlan::build(pairs, &str_paths, TextEncoding::CN);
        let links = LazyStringLinks::new(plan);
        let text = "\u{feff}k_over>旧词\r\nk_keep>第一行\n含目标词的续行\r\nk_over>不含\r\n";
        let (count, keys) =
            links.matching_str_keys("旧词", false, false, |_| Some(text.to_owned()));
        assert_eq!(count, 0);
        assert!(keys.is_empty());

        let (count2, keys2) =
            links.matching_str_keys("目标词", false, false, |_| Some(text.to_owned()));
        assert_eq!(count2, 1);
        assert!(keys2.contains("k_keep"));
    }

    #[test]
    fn lazy_plan_plain_str_dominant_does_not_pull_other_language_files() {
        let pairs = vec![
            (3, "string/equipment.str".to_owned()),
            (5, "string/itemshop.str".to_owned()),
        ];
        let str_paths: FxHashSet<&str> = [
            "string/equipment.str",
            "string/itemshop.str",
            "string/extra_plain.str",
            "string/unclaimed_other.kor.str",
            "equipment/unclaimed_equip.jpn.str",
        ]
        .into_iter()
        .collect();
        let plan = LazyStrPlan::build(pairs, &str_paths, TextEncoding::CN);
        assert!(
            !plan
                .fallbacks
                .values()
                .flatten()
                .any(|p| p.ends_with(".kor.str") || p.ends_with(".jpn.str")),
            "unclaimed tagged language files must not be added to fallbacks when plain .str is dominant: {:?}",
            plan.fallbacks
        );
        assert!(
            !plan
                .extra_paths
                .iter()
                .any(|p| p.ends_with(".kor.str") || p.ends_with(".jpn.str")),
            "unclaimed tagged language files must not be added to extra_paths when plain .str is dominant: {:?}",
            plan.extra_paths
        );
        assert!(
            plan.extra_paths
                .iter()
                .any(|p| p.as_ref() == "string/extra_plain.str")
        );
    }

    #[test]
    fn grouped_scans_preserve_slots_and_never_dispatch_nested_reads() {
        use crate::core::archive::lcg::serial_read_active;
        use std::sync::atomic::AtomicBool;
        let mut results = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        let mut groups = FxHashMap::default();
        for (i, hashes) in results.iter_mut().enumerate() {
            groups
                .entry(i % 3)
                .or_insert_with(Vec::new)
                .push(StrScanJob {
                    path: "a.str",
                    offset: if i == 3 { 4 } else { 0 },
                    size: if i == 2 { 4 * 1024 * 1024 } else { 4 },
                    utf16: false,
                    hashes,
                });
        }
        let calls = AtomicUsize::new(0);
        let stopped = AtomicBool::new(true);
        scan_str_groups(groups, TextEncoding::CN, SearchCancel::default(), |group| {
            assert!(serial_read_active());
            calls.fetch_add(1, Ordering::Relaxed);
            match group {
                0 => Some(b"a>x\nb>y\n".to_vec()),
                1 => None,
                _ => Some(b"short".to_vec()),
            }
        });
        assert!(!serial_read_active());
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        assert_eq!(results[0], [FxBuildHasher.hash_one(b"a".as_slice())]);
        assert_eq!(results[3], [FxBuildHasher.hash_one(b"b".as_slice())]);
        assert!(results[1].is_empty() && results[2].is_empty());
        let mut groups = FxHashMap::default();
        groups.insert(0, Vec::new());
        scan_str_groups(
            groups,
            TextEncoding::CN,
            SearchCancel(Some(&stopped)),
            |_| panic!("cancelled group read"),
        );
    }

    #[test]
    fn cancelled_waiter_leaves_a_shared_table_load_running() {
        use std::sync::{atomic::AtomicBool, mpsc};
        use std::time::{Duration, Instant};

        let path = "string/equipment.chn.str";
        let links = LazyStringLinks::new(LazyStrPlan::build(
            vec![(3, path.into())],
            &[path].into_iter().collect(),
            TextEncoding::CN,
        ));
        let flag = AtomicBool::new(false);
        let timeout = Duration::from_secs(3);
        std::thread::scope(|scope| {
            let (ready, started) = mpsc::channel();
            let (release, held) = mpsc::channel();
            let (done, result) = mpsc::channel();
            let shared = &links;
            let builder = scope.spawn(move || {
                shared.lookup_in_path(
                    path,
                    "a",
                    &|_| {
                        ready.send(()).unwrap();
                        held.recv().unwrap();
                        Some("a>primary".into())
                    },
                    Default::default(),
                )
            });
            started.recv_timeout(timeout).unwrap();
            let cancel = SearchCancel(Some(&flag));
            scope.spawn(move || {
                let value = shared.lookup_in_path(path, "a", &|_| unreachable!(), cancel);
                done.send(value).unwrap();
            });
            // Registry, builder and waiter must all own the same gate before cancelling.
            let start = Instant::now();
            while Arc::strong_count(&links.load_gates.lock().unwrap()[path]) != 3 {
                assert!(start.elapsed() < timeout);
                std::thread::yield_now();
            }
            flag.store(true, Ordering::Relaxed);
            let cancelled = result.recv_timeout(timeout);
            release.send(()).unwrap();
            assert_eq!(builder.join().unwrap().as_deref(), Some("primary"));
            assert_eq!(cancelled, Ok(None));
        });
        assert!(links.load_gates.lock().unwrap().is_empty());
        assert_eq!(
            links
                .lookup_in_path(path, "a", &|_| unreachable!(), Default::default())
                .as_deref(),
            Some("primary")
        );
    }

    #[test]
    fn cancelled_table_and_cross_index_builds_can_retry() {
        use crate::core::archive::lcg::serial_read_active;
        use std::sync::atomic::AtomicBool;
        let flag = AtomicBool::new(false);
        let cancel = SearchCancel(Some(&flag));
        let primary = "string/equipment.chn.str";
        let other = "string/itemshop.chn.str";
        let paths = [primary, other].into_iter().collect();
        let plan = LazyStrPlan::build(
            vec![(3, primary.into()), (5, other.into())],
            &paths,
            TextEncoding::CN,
        );
        let links = LazyStringLinks::new(plan);
        let load = |p: &str| {
            Some(
                if p == primary {
                    "a>primary"
                } else {
                    "b>secondary"
                }
                .to_owned(),
            )
        };
        let interrupted = links.lookup_title(
            3,
            "a",
            |p| {
                assert!(serial_read_active());
                flag.store(true, Ordering::Relaxed);
                load(p)
            },
            |_| unreachable!(),
            cancel,
        );
        assert!(!serial_read_active());
        assert!(interrupted.is_none());
        assert!(links.load_gates.lock().unwrap().is_empty());
        assert!(links.cache.read().unwrap().tables.is_empty());
        flag.store(false, Ordering::Relaxed);
        assert_eq!(
            links
                .lookup_title(3, "a", load, |_| unreachable!(), cancel)
                .as_deref(),
            Some("primary")
        );
        assert!(
            links
                .lookup_title(
                    3,
                    "b",
                    load,
                    |_| {
                        assert!(serial_read_active());
                        flag.store(true, Ordering::Relaxed);
                        Vec::new()
                    },
                    cancel
                )
                .is_none()
        );
        assert!(!serial_read_active());
        assert!(links.cross_index.get().is_none());
        flag.store(false, Ordering::Relaxed);
        let scan = |paths: &[&str]| {
            assert_eq!(paths, &[other]);
            let mut hashes = Vec::new();
            scan_str_text_key_hashes(&load(other).unwrap(), &mut hashes);
            vec![hashes]
        };
        assert_eq!(
            links.lookup_title(3, "b", load, scan, cancel).as_deref(),
            Some("secondary")
        );
    }

    #[test]
    fn only_title_lookups_replace_numeric_self_links_from_the_same_table() {
        let primary = "string/equipment.chn.str";
        let sibling = "string/equipment.kor.str";
        let unrelated = "equipment/other.chn.str";
        let paths = [primary, sibling, unrelated].into_iter().collect();
        let plan = LazyStrPlan::build(vec![(3, primary.into())], &paths, TextEncoding::CN);
        let load = |p: &str| {
            Some(
                match p {
                    p if p == primary => {
                        "name_1>name_1\nname_2>首选\nname_3>name_3\nname_4>name_4\nname_5>name_5  \nkind>kind"
                    }
                    p if p == sibling => "name_1>장비\nname_2>대체\nname_3>name_33\nname_5>제목\nkind>其它",
                    _ => "name_4>不相关",
                }
                .to_owned(),
            )
        };
        let file = |p: &str| StrListFile {
            file_name_lower: p.into(),
            entries: CompactStrTable::from_text(&load(p).unwrap()),
        };
        let mut classic = StringView::new();
        classic.files.insert(3, file(primary));
        classic
            .fallbacks
            .insert(3, vec![file(unrelated), file(sibling)]);
        let links = LazyStringLinks::new(plan);
        for (key, expected) in [
            ("name_1", "장비"),
            ("name_2", "首选"),
            ("name_3", "name_3"),
            ("name_4", "name_4"),
            ("name_5", "제목"),
            ("kind", "kind"),
        ] {
            assert_eq!(classic.lookup_title(3, key).as_deref(), Some(expected));
            assert_eq!(
                links
                    .lookup_title(3, key, load, |_| unreachable!(), Default::default())
                    .as_deref(),
                Some(expected)
            );
        }
        assert_eq!(
            classic.lookup_str_opt(3, "name_1").as_deref(),
            Some("name_1")
        );
        assert_eq!(
            links
                .lookup_str_opt(3, "name_1", load, |_| unreachable!())
                .as_deref(),
            Some("name_1")
        );
    }

    #[test]
    fn lazy_cross_group_and_extra_lookups_are_deterministic_when_cold() {
        let pairs = vec![
            (3, "string/equipment.chn.str".to_owned()),
            (5, "string/itemshop.chn.str".to_owned()),
        ];
        let str_paths: FxHashSet<&str> = [
            "string/equipment.chn.str",
            "string/itemshop.chn.str",
            "string/bonus.chn.str",
        ]
        .into_iter()
        .collect();
        let plan = LazyStrPlan::build(pairs, &str_paths, TextEncoding::CN);
        let links = LazyStringLinks::new(plan);

        let files: HashMap<&str, String> = HashMap::from([
            ("string/equipment.chn.str", "k_eq>装备值\r\n".to_owned()),
            ("string/itemshop.chn.str", "k_shop>商店值\r\n".to_owned()),
            ("string/bonus.chn.str", "k_extra>额外值\r\n".to_owned()),
        ]);
        let loader = |p: &str| files.get(p).cloned();
        let scanner = |paths: &[&str]| {
            paths
                .iter()
                .map(|p| {
                    let mut hashes = Vec::new();
                    if let Some(text) = files.get(*p) {
                        scan_str_text_key_hashes(text, &mut hashes);
                    }
                    hashes
                })
                .collect()
        };

        // Cold cross-group lookup: key exists only in group 5, queried via group 3.
        assert_eq!(
            links
                .lookup_str_opt(3, "k_shop", loader, scanner)
                .as_deref(),
            Some("商店值")
        );
        // Cold extra-path lookup when group 3 exists in plan.
        assert_eq!(
            links
                .lookup_str_opt(3, "k_extra", loader, scanner)
                .as_deref(),
            Some("额外值")
        );
        // Missing key returns None.
        assert_eq!(links.lookup_str_opt(3, "k_missing", loader, scanner), None);
    }

    #[test]
    fn raw_str_key_hash_scanner_matches_full_decode_across_utf8_gbk_and_utf16() {
        // 1. UTF-8 with BOM, comments, value containing `>`, continuation line, and non-ASCII key.
        let utf8_text =
            "\u{feff}// comment>ignored\r\nk_ascii>中文>含大于号\r\n续行内容\r\n한글키>값\r\n";
        let utf8_raw = utf8_text.as_bytes();
        let mut utf8_raw_hashes = Vec::new();
        scan_str_raw_key_hashes(
            "equipment/equipment.chn.str",
            utf8_raw,
            false,
            TextEncoding::CN,
            &mut utf8_raw_hashes,
            Default::default(),
        );
        utf8_raw_hashes.sort_unstable();
        let mut utf8_expected: Vec<u64> = CompactStrTable::from_text(utf8_text)
            .iter()
            .map(|(k, _)| FxBuildHasher.hash_one(k.as_bytes()))
            .collect();
        utf8_expected.sort_unstable();
        assert_eq!(utf8_raw_hashes, utf8_expected);

        // 2. GBK-encoded `.chn.str` with CJK values and non-ASCII key.
        let mut gbk_raw = Vec::new();
        gbk_raw.extend_from_slice(b"item_1>");
        gbk_raw.extend_from_slice(&TextEncoding::CN.encode("太初>光剑"));
        gbk_raw.extend_from_slice(b"\r\n");
        gbk_raw.extend_from_slice(&TextEncoding::CN.encode("中文键>测试值\r\n"));
        let mut gbk_hashes = Vec::new();
        scan_str_raw_key_hashes(
            "equipment/equipment.chn.str",
            &gbk_raw,
            false,
            TextEncoding::CN,
            &mut gbk_hashes,
            Default::default(),
        );
        gbk_hashes.sort_unstable();
        let decoded_gbk = decode_text_fast(
            "equipment/equipment.chn.str",
            &gbk_raw,
            TextCodec {
                base: TextEncoding::CN,
                comment: TextEncoding::CN,
            },
        );
        let mut gbk_expected: Vec<u64> = CompactStrTable::from_text(&decoded_gbk)
            .iter()
            .map(|(k, _)| FxBuildHasher.hash_one(k.as_bytes()))
            .collect();
        gbk_expected.sort_unstable();
        assert_eq!(gbk_hashes, gbk_expected);

        // 3. UTF-16LE (`data_type == 3`) with BOM, trailing NULs, comments, and non-ASCII key.
        let mut utf16_raw = vec![0xFF, 0xFE];
        for u in "// ignored>key\r\nname_100>테스트>값\r\n속행\r\n한글>값\r\n\0\0".encode_utf16()
        {
            utf16_raw.extend_from_slice(&u.to_le_bytes());
        }
        let mut utf16_hashes = Vec::new();
        scan_str_raw_key_hashes(
            "equipment/equipment.kor.str",
            &utf16_raw,
            true,
            TextEncoding::KR,
            &mut utf16_hashes,
            Default::default(),
        );
        utf16_hashes.sort_unstable();
        let (decoded_u16, _) = encoding_rs::UTF_16LE.decode_with_bom_removal(&utf16_raw);
        let mut utf16_expected: Vec<u64> =
            CompactStrTable::from_text(decoded_u16.trim_end_matches('\0'))
                .iter()
                .map(|(k, _)| FxBuildHasher.hash_one(k.as_bytes()))
                .collect();
        utf16_expected.sort_unstable();
        assert_eq!(utf16_hashes, utf16_expected);

        // Big-endian values spanning many blocks must not be decoded just to index a key.
        let text = format!(
            "\u{feff}{}>{}\r\n한글>값\n{}>no\nlast>yes",
            "a".repeat(128),
            "中".repeat(40000),
            "z".repeat(129)
        );
        let be: Vec<_> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut expected = Vec::new();
        scan_str_text_key_hashes(&text, &mut expected);
        let mut found = Vec::new();
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        scan_str_raw_key_hashes(
            "a.str",
            &be,
            false,
            TextEncoding::CN,
            &mut found,
            SearchCancel(Some(&cancelled)),
        );
        assert!(found.is_empty());
        scan_str_raw_key_hashes(
            "a.str",
            &be,
            false,
            TextEncoding::CN,
            &mut found,
            Default::default(),
        );
        assert_eq!(found, expected);
    }

    #[test]
    fn cross_folder_str_fallback_matches_without_colliding_repurposed_groups() {
        let pairs = vec![
            (3, "string/equipment.chn.str".to_owned()),
            (13, "stackable/stackable.chn.str".to_owned()),
            (26, "etc/storybook/storybookquest.chn.str".to_owned()),
        ];
        let str_paths: FxHashSet<&str> = [
            "string/equipment.chn.str",
            "equipment/equipment.kor.str",
            "stackable/stackable.chn.str",
            "string/stackable.kor.str",
            "etc/storybook/storybookquest.chn.str",
            "etc/equipmenteffect/equipmenteffect.kor.str",
        ]
        .into_iter()
        .collect();

        let plan = LazyStrPlan::build(pairs, &str_paths, TextEncoding::CN);
        assert_eq!(
            plan.fallbacks
                .get(&3)
                .map(|v| v.iter().map(Box::as_ref).collect::<Vec<_>>()),
            Some(vec!["equipment/equipment.kor.str"])
        );
        assert_eq!(
            plan.fallbacks
                .get(&13)
                .map(|v| v.iter().map(Box::as_ref).collect::<Vec<_>>()),
            Some(vec!["string/stackable.kor.str"])
        );
        assert!(
            !plan.fallbacks.contains_key(&26),
            "repurposed group 26 must not pull unrelated equipmenteffect.kor.str: {:?}",
            plan.fallbacks.get(&26)
        );

        let mut sv = StringView::new();
        let lst_text = "3\t`string/equipment.chn.str`\r\n13\t`stackable/stackable.chn.str`\r\n26\t`etc/storybook/storybookquest.chn.str`\r\n";
        let files: HashMap<&str, &[u8]> = HashMap::from([
            ("string/equipment.chn.str", b"k_cn>CN\r\n".as_slice()),
            ("equipment/equipment.kor.str", b"k_kr>KR_EQ\r\n".as_slice()),
            ("stackable/stackable.chn.str", b"k_s_cn>SCN\r\n".as_slice()),
            ("string/stackable.kor.str", b"k_s_kr>KR_STK\r\n".as_slice()),
            (
                "etc/storybook/storybookquest.chn.str",
                b"k_sb>STORY\r\n".as_slice(),
            ),
            (
                "etc/equipmenteffect/equipmenteffect.kor.str",
                b"k_eff>EFF\r\n".as_slice(),
            ),
        ]);
        let codec = TextCodec {
            base: TextEncoding::CN,
            comment: TextEncoding::CN,
        };
        sv.load(
            lst_text.as_bytes(),
            lst_text.len(),
            &StringTable::new(TextEncoding::CN),
            codec,
            false,
            |p| files.get(p).map(|b| Cow::Borrowed(*b)),
        );
        let all_paths: Vec<String> = str_paths.iter().map(|s| (*s).to_owned()).collect();
        sv.auto_index_from_paths(&all_paths, codec, false, |p| {
            files.get(p).map(|b| b.to_vec())
        });
        assert_eq!(sv.lookup_str_opt(3, "k_kr").as_deref(), Some("KR_EQ"));
        assert_eq!(sv.lookup_str_opt(13, "k_s_kr").as_deref(), Some("KR_STK"));
        assert_eq!(sv.lookup_str_opt(26, "k_eff"), None);
    }

    #[test]
    fn bulk_eviction_keeps_the_newest_tables_and_the_current_insert() {
        let mut cache = LazyStrCache::default();
        for tick in 0..100 {
            cache.tables.insert(
                tick.to_string().into_boxed_str(),
                CachedStrTable {
                    table: Arc::default(),
                    bytes: 10,
                    last_tick: AtomicU64::new(tick),
                },
            );
            cache.total_bytes += 10;
        }
        cache.evict_to_budget(30, Some("0"));
        assert_eq!(cache.total_bytes, 30);
        assert_eq!(cache.tables.len(), 3);
        assert!(
            ["0", "98", "99"]
                .iter()
                .all(|&k| cache.tables.contains_key(k))
        );
        cache.evict_to_budget(0, None);
        assert_eq!(cache.total_bytes, LAZY_STR_MIN_RESIDENT * 10);
        assert!(!cache.tables.contains_key("0"));
    }

    #[test]
    fn bulk_pin_suspends_eviction_and_trim_reclaims() {
        let specs = [
            (3, "string/equipment.chn.str"),
            (13, "string/stackable.chn.str"),
            (11, "string/quest.chn.str"),
            (8, "string/npc.chn.str"),
            (12, "string/skill.chn.str"),
            (2, "string/dungeon.chn.str"),
        ];
        let pairs: Vec<(i32, String)> = specs.iter().map(|&(id, p)| (id, p.to_owned())).collect();
        let str_paths: FxHashSet<&str> = specs.iter().map(|&(_, p)| p).collect();
        let plan = LazyStrPlan::build(pairs, &str_paths, TextEncoding::CN);
        let pin_counter = Arc::new(AtomicUsize::new(0));
        let links = LazyStringLinks::new_with_pin(plan, Arc::clone(&pin_counter));
        let loads = std::sync::atomic::AtomicUsize::new(0);
        let load_text = |path: &str| -> Option<String> {
            loads.fetch_add(1, Ordering::Relaxed);
            Some(format!("k_{path}>V_{path}\n"))
        };
        let scan_uncached = |paths: &[&str]| -> Vec<Vec<u64>> { vec![Vec::new(); paths.len()] };

        {
            let _pin = BulkStrCachePin::acquire(&pin_counter);
            assert_eq!(pin_counter.load(Ordering::Acquire), 1);
            // Exceed interactive budget while staying under the bulk hard cap: pin prevents eviction.
            links.cache.write().unwrap().total_bytes = LAZY_STR_LRU_BUDGET_BYTES + 1;
            for &(id, path) in &specs[..5] {
                let key = format!("k_{path}");
                assert_eq!(
                    links.lookup_str_opt(id, &key, load_text, scan_uncached),
                    Some(format!("V_{path}"))
                );
            }
            assert_eq!(links.cache.read().unwrap().tables.len(), 5);
            assert_eq!(loads.load(Ordering::Relaxed), 5);
            links.restore_interactive_budget();
            assert_eq!(links.cache.read().unwrap().tables.len(), 5);
            // Concurrent trim_lru() must not evict tables while a bulk pin is held.
            links.trim_lru();
            assert_eq!(links.cache.read().unwrap().tables.len(), 5);
            drop(_pin);
            links.cache.write().unwrap().total_bytes = LAZY_STR_LRU_BUDGET_BYTES + 1;
            links.restore_interactive_budget();
            assert!(links.cache.read().unwrap().total_bytes <= LAZY_STR_LRU_BUDGET_BYTES);
            assert_eq!(links.cache.read().unwrap().tables.len(), 4);
            let _pin = BulkStrCachePin::acquire(&pin_counter);
            // Exceeding the 1 GiB safety hard cap still evicts down to LAZY_STR_MIN_RESIDENT.
            links.cache.write().unwrap().total_bytes = LAZY_STR_BULK_HARD_CAP_BYTES + 1_000_000;
            let (id, path) = specs[5];
            let key = format!("k_{path}");
            assert_eq!(
                links.lookup_str_opt(id, &key, load_text, scan_uncached),
                Some(format!("V_{path}"))
            );
            assert_eq!(
                links.cache.read().unwrap().tables.len(),
                LAZY_STR_MIN_RESIDENT
            );
        }
        assert_eq!(pin_counter.load(Ordering::Acquire), 0);
        links.trim_lru();
        assert_eq!(links.cache.read().unwrap().tables.len(), 0);
        assert_eq!(links.cache.read().unwrap().total_bytes, 0);
    }
}

// SPDX-License-Identifier: GPL-3.0-only
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::BuildHasher;

use hashbrown::HashTable;
#[cfg(feature = "gui")]
use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::core::{archive::Source, catalog::normalize_rel_path};

use super::cash_shop::{is_catalog, is_shop_file};
use super::item::{ItemFastTagTable, PackedItemSummary, extract_item_name_and_summary};
use super::script::{Atom, Script, Value};
use super::{
    Awakening, Icon, ShopFormat, SkillBranch, SkillContext, SkillLearning, SkillPreview, image_ref,
    name, shop, skill_learning,
};

#[cfg(all(test, feature = "gui"))]
const ITEM_NAME_BATCH_SIZE: usize = 4096;

#[cfg(feature = "gui")]
#[derive(Default)]
pub(crate) struct IndexProgress {
    phase: std::sync::atomic::AtomicU8,
    done: std::sync::atomic::AtomicUsize,
    total: std::sync::atomic::AtomicUsize,
}

#[cfg(feature = "gui")]
impl IndexProgress {
    pub(crate) fn set_phase(&self, phase: u8, total: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.done.store(0, Relaxed);
        self.total.store(total, Relaxed);
        self.phase.store(phase, Relaxed);
    }

    pub(crate) fn add_done(&self, delta: usize) {
        self.done
            .fetch_add(delta, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> (&'static str, usize, usize) {
        use std::sync::atomic::Ordering::Relaxed;
        let phase = self.phase.load(Relaxed);
        let done = self.done.load(Relaxed);
        let total = self.total.load(Relaxed);
        let label = match phase {
            0 => "正在扫描封包目录与列表…",
            1 => "正在初始化字符串表与全局注册表…",
            2 => "正在解析商店、NPC 与技能目录…",
            3 => "正在批量解析任务、物品与副本名称…",
            _ => "正在构建即时检索加速索引…",
        };
        (label, done.min(total), total)
    }
}

const EQUIPMENT_LISTS: [&str; 3] = [
    "equipment/equipment",
    "equipment/equipment_expire",
    "equipment/equipment_avatar_expire",
];
const STACKABLE_LISTS: [&str; 2] = ["stackable/stackable", "stackable/stackable_expire"];
const ITEM_LISTS: [(&str, &str); 5] = [
    ("equipment/equipment", ".equ"),
    ("equipment/equipment_expire", ".equ"),
    ("equipment/equipment_avatar_expire", ".equ"),
    ("stackable/stackable", ".stk"),
    ("stackable/stackable_expire", ".stk"),
];

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: Option<i32>,
    pub path: String,
    pub listed: bool,
}

#[cfg(feature = "gui")]
impl Entry {
    pub(crate) fn item_category(&self) -> usize {
        if self.path.ends_with(".equ") {
            if self.path.contains("/weapon/") { 1 } else { 2 }
        } else if self.path.ends_with(".stk") {
            3
        } else {
            0
        }
    }
}

/// A substring must contain all its adjacent byte pairs. Hash collisions
/// only cause extra exact checks; one-byte queries deliberately pass through.
#[cfg(feature = "gui")]
pub(crate) fn search_mask(text: &str) -> u128 {
    text.as_bytes().windows(2).fold(0, |bits, pair| {
        let hash = pair[0].wrapping_mul(31).wrapping_add(pair[1]);
        bits | (1u128 << (hash & 127))
    })
}

#[cfg(feature = "gui")]
const SEARCH_FLAG_CAT_MASK: u8 = 0b0000_0011;
#[cfg(feature = "gui")]
const SEARCH_FLAG_CANONICAL: u8 = 1 << 2;
#[cfg(feature = "gui")]
const SEARCH_FLAG_UNICODE_CASE: u8 = 1 << 3;
#[cfg(feature = "gui")]
const SEARCH_FLAG_HAS_FOLDED: u8 = 1 << 4;

#[cfg(feature = "gui")]
#[inline]
fn needs_lowercase(s: &str) -> bool {
    s.chars().any(|c| {
        if c.is_ascii() {
            c.is_ascii_uppercase()
        } else if matches!(
            c,
            '\u{3000}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}'
        ) {
            false
        } else {
            let mut lower = c.to_lowercase();
            lower.next() != Some(c) || lower.next().is_some()
        }
    })
}

#[derive(Clone, Debug)]
pub struct SkillGroup {
    pub job: String,
    pub skills: Vec<Entry>,
    pub trees: Vec<String>,
    pub growtypes: Vec<SkillJob>,
    pub(super) inferred_growtypes: bool,
}

#[derive(Clone, Debug)]
pub struct SkillJob {
    pub slot: usize,
    pub name: String,
    pub awakenings: [Option<String>; 3],
    pub grants: [Vec<(i32, i32)>; 3],
    pub stages: [bool; 3],
}

impl SkillGroup {
    pub fn branch_slot(&self, branch: &SkillBranch) -> Option<usize> {
        branch.slot.or_else(|| {
            let key = growtype_key(&branch.key);
            if key == "none" || key == "common" {
                return Some(0);
            }
            let atpriest_miko = self.job.eq_ignore_ascii_case("atpriest") && key == "miko";
            let mut matches = self.growtypes.iter().filter(|job| {
                let job_key = growtype_key(&job.name);
                job_key == key || (atpriest_miko && job_key == "exorcist")
            });
            let slot = matches.next()?.slot;
            matches.next().is_none().then_some(slot)
        })
    }

    pub fn growtype(&self, slot: usize) -> Option<&SkillJob> {
        self.growtypes.iter().find(|job| job.slot == slot)
    }

    pub fn granted_rank(&self, context: SkillContext, id: i32) -> Option<i32> {
        self.growtype(context.growtype?)?
            .granted_rank(context.awakening, id)
    }
}

impl SkillJob {
    pub fn awakening_name(&self, stage: Awakening) -> Option<&str> {
        self.awakenings
            .get(stage.stage().checked_sub(1)?)?
            .as_deref()
    }

    pub fn supports(&self, stage: Awakening) -> bool {
        stage == Awakening::None || self.stages[stage.stage() - 1]
    }

    pub fn granted_rank(&self, stage: Awakening, id: i32) -> Option<i32> {
        self.grants[..stage.stage()]
            .iter()
            .flatten()
            .filter_map(|&(skill, rank)| (id == skill).then_some(rank))
            .max()
    }
}

pub struct NpcSummary {
    pub name: String,
    pub portraits: Vec<Icon>,
}

pub struct ShopSummary {
    pub(super) log_only: bool,
    pub npc: Option<i32>,
    pub goods: usize,
}

impl ShopSummary {
    fn from_bytes(source: &Source, path: &str, raw: &[u8], nkpi_type: Option<i32>) -> Option<Self> {
        let script = Script::parse_with_type(source, path, raw, nkpi_type)?;
        let goods = shop(&script, 0, ShopFormat::Auto).map_or(0, |shop| {
            shop.tabs
                .iter()
                .flat_map(|tab| &tab.slots)
                .filter(|(id, _)| *id > 0)
                .count()
        });
        Some(Self {
            log_only: script.first("log item").is_some()
                && [
                    "sell item",
                    "sell info",
                    "sell item list",
                    "tab",
                    "one a day item",
                ]
                .iter()
                .all(|key| script.first(key).is_none()),
            npc: script.field("npc").first().and_then(Atom::int),
            goods,
        })
    }

    fn read(source: &Source, path: &str) -> Option<Self> {
        let raw = source.read_file(path);
        Self::from_bytes(source, path, &raw, None)
    }
}

pub struct SkillSummary {
    pub name: String,
    pub icon: Option<Icon>,
    pub learning: SkillLearning,
}

impl SkillSummary {
    fn from_bytes(source: &Source, path: &str, raw: &[u8], nkpi_type: Option<i32>) -> Option<Self> {
        let script = Script::parse_with_type(source, path, raw, nkpi_type)?;
        let SkillPreview { name, icon } = SkillPreview::from_script(&script, path);
        Some(Self {
            name,
            icon,
            learning: skill_learning(&script),
        })
    }

    fn read(source: &Source, path: &str) -> Option<Self> {
        let raw = source.read_file(path);
        Self::from_bytes(source, path, &raw, None)
    }
}

const MAP_LISTS: [(&str, &str); 2] = [
    ("passiveobject/passiveobject", ".obj"),
    ("monster/monster", ".mob"),
];

/// The tile preview only needs two registries, not an item/skill/shop index.
#[cfg(feature = "gui")]
#[derive(Default)]
pub(crate) struct MapRegistry {
    pub objects: BTreeMap<i32, String>,
    pub monsters: BTreeMap<i32, String>,
}

#[cfg(feature = "gui")]
impl MapRegistry {
    pub fn read(source: &Source) -> Self {
        let lists = matching_list_paths(source, &MAP_LISTS);
        let [objects, monsters] = MAP_LISTS.map(|(stem, ext)| {
            read_indexed_entries(
                source,
                &lists,
                stem,
                ext,
                |_| true,
                |p| source.entry_size(p).is_some(),
            )
            .into_iter()
            .filter_map(|entry| Some((entry.id?, entry.path)))
            .collect()
        });
        Self { objects, monsters }
    }
}

#[derive(Clone, Debug)]
pub struct PartSetSlot {
    pub name: String,
    pub part: String,
}

#[derive(Clone, Debug)]
pub struct PartSetEntry {
    pub id: i32,
    pub path: String,
    pub slots: Vec<PartSetSlot>,
}

#[derive(Default)]
pub struct GameIndex {
    pub quests: Vec<Entry>,
    pub quest_info: HashMap<String, super::QuestSummary>,
    pub quest_graph: HashMap<String, super::QuestNode>,
    pub shops: Vec<Entry>,
    pub cash_shops: Vec<Entry>,
    pub drops: Vec<String>,
    pub skills: Vec<SkillGroup>,
    pub part_sets: BTreeMap<i32, PartSetEntry>,
    pub shop_rows: Option<usize>,
    pub npcs: BTreeMap<i32, String>,
    pub monsters: BTreeMap<i32, String>,
    pub passive_objects: BTreeMap<i32, String>,
    pub dungeons: BTreeMap<i32, String>,
    pub apcs: BTreeMap<i32, String>,
    pub npc_info: HashMap<i32, NpcSummary>,
    pub dungeon_names: HashMap<i32, String>,
    pub apc_names: HashMap<i32, String>,
    pub shop_info: HashMap<String, ShopSummary>,
    pub skill_info: HashMap<String, SkillSummary>,
    pub trainers: BTreeMap<String, BTreeMap<i32, Vec<String>>>,
    pub items: Vec<Entry>,
    pub has_unlisted_items: bool,
    item_name_offs: Box<[u32]>,
    item_name_blob: Box<str>,
    item_name_overrides: FxHashMap<u32, Option<Box<str>>>,
    item_summaries: Box<[PackedItemSummary]>,
    item_by_path: HashTable<u32>,
    visual_path_hashes: FxHashSet<u64>,
    equipment_count: usize,
    listed_item_count: usize,
    quest_by_root_id: HashMap<Box<str>, HashMap<i32, usize>>,
    quest_by_id: HashMap<i32, Option<usize>>,
    pub quest_grade_mask: u64,
    #[cfg(feature = "gui")]
    search_masks: Box<[u128]>,
    #[cfg(feature = "gui")]
    search_flags: Box<[u8]>,
    #[cfg(feature = "gui")]
    folded_names: FxHashMap<u32, Box<str>>,
}

impl GameIndex {
    pub fn build(source: &Source) -> Self {
        let str_pin = source.pin_bulk_str_cache();
        let scan = CatalogPaths::scan(source);
        let (mut index, characters) = Self::build_registries(source, &scan);
        let cache_key = super::index_cache::ArchiveCacheKey::from_source(source);
        let manifest_digest = super::index_cache::index_manifest_digest(
            &index.shops,
            &index.npcs,
            &index.skills,
            &characters,
            &index.dungeons,
            &index.apcs,
            &index.items,
            &index.quests,
        );
        if let Some(ref key) = cache_key
            && let Some(snap) = super::index_cache::load_index(
                key,
                manifest_digest,
                index.items.len(),
                index.skills.len(),
            )
        {
            index.apply_index_snapshot(snap);
            #[cfg(feature = "gui")]
            index.prepare_search();
            drop(str_pin);
            source.trim_transient_caches();
            crate::core::archive::source::reclaim_allocator_memory();
            return index;
        }
        Self::populate_metadata_sync(source, &mut index, &characters);
        Self::populate_heavy_sync(source, &mut index);
        if let Some(ref key) = cache_key {
            super::index_cache::store_index(key, manifest_digest, index.snapshot_ref());
        }
        #[cfg(feature = "gui")]
        index.prepare_search();
        drop(str_pin);
        source.trim_transient_caches();
        crate::core::archive::source::reclaim_allocator_memory();
        index
    }

    #[cfg(all(test, feature = "gui"))]
    pub(crate) fn build_background(
        source: &std::sync::RwLock<Source>,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Option<Self> {
        Self::build_background_with_progress(source, cancelled, &IndexProgress::default())
    }

    #[cfg(feature = "gui")]
    pub(crate) fn build_background_with_progress(
        source: &std::sync::RwLock<Source>,
        cancelled: &std::sync::atomic::AtomicBool,
        progress: &IndexProgress,
    ) -> Option<Self> {
        use std::sync::atomic::Ordering::Relaxed;

        if cancelled.load(Relaxed) {
            return None;
        }
        let lock = || source.read().unwrap_or_else(|error| error.into_inner());

        // Phase 0: single borrowed pass over archive paths (zero 4.5M String clones).
        progress.set_phase(0, 0);
        let scan = {
            let guard = lock();
            if cancelled.load(Relaxed) {
                return None;
            }
            CatalogPaths::scan(&guard)
        };
        if cancelled.load(Relaxed) {
            return None;
        }

        // Phase 1: read ~50-100 `.lst` registries in one coalesced batch (pin `.str` cache so
        // bulk loading never thrashes; transient tables are trimmed immediately after loading).
        progress.set_phase(1, 0);
        let (mut index, characters, cache_key, start_epoch, str_pin) = {
            let guard = lock();
            if cancelled.load(Relaxed) {
                return None;
            }
            let str_pin = guard.pin_bulk_str_cache();
            let (index, characters) = Self::build_registries(&guard, &scan);
            let key = super::index_cache::ArchiveCacheKey::from_source(&guard);
            let epoch = guard.mutation_epoch();
            (index, characters, key, epoch, str_pin)
        };
        let cleanup_transient =
            |str_pin: Option<crate::core::archive::classic::stringview::BulkStrCachePin>| {
                drop(str_pin);
                {
                    let guard = lock();
                    guard.trim_transient_caches();
                }
                crate::core::archive::source::reclaim_allocator_memory();
            };
        if cancelled.load(Relaxed) {
            cleanup_transient(str_pin);
            return None;
        }

        let manifest_digest = super::index_cache::index_manifest_digest(
            &index.shops,
            &index.npcs,
            &index.skills,
            &characters,
            &index.dungeons,
            &index.apcs,
            &index.items,
            &index.quests,
        );

        // Unified v3 LZ4 cache check: skips Phase 2, Phase 3, and all `.str` table loads on hit.
        if let Some(ref key) = cache_key {
            progress.set_phase(3, 1);
            if let Some(snap) = super::index_cache::load_index(
                key,
                manifest_digest,
                index.items.len(),
                index.skills.len(),
            ) {
                index.apply_index_snapshot(snap);
                progress.add_done(1);
                progress.set_phase(4, index.items.len());
                if cancelled.load(Relaxed) {
                    cleanup_transient(str_pin);
                    return None;
                }
                index.prepare_search();
                progress.add_done(index.items.len());
                cleanup_transient(str_pin);
                return (!cancelled.load(Relaxed)).then_some(index);
            }
        }

        // Phase 2: micro-batched group-coalesced read of shops, NPCs, characters, and skills.
        if !Self::populate_metadata_background(source, &mut index, &characters, cancelled, progress)
        {
            cleanup_transient(str_pin);
            return None;
        }

        // Phase 3: single-pass streaming scan of dungeons, APCs, quests, and items (names + summaries).
        if !Self::populate_heavy_background(source, &mut index, cancelled, progress) {
            cleanup_transient(str_pin);
            return None;
        }

        if !cancelled.load(Relaxed)
            && let Some(ref key) = cache_key
        {
            let still_clean = {
                let guard = lock();
                guard.mutation_epoch() == start_epoch
                    && super::index_cache::ArchiveCacheKey::from_source(&guard).as_ref()
                        == Some(key)
            };
            if still_clean {
                super::index_cache::store_index(key, manifest_digest, index.snapshot_ref());
            }
        }
        // Release transient `.str` LRU tables and decoded wide-pool blocks faulted in during cold build,
        // then reclaim cross-thread allocator pages *after* dropping `RwLock<Source>`.
        cleanup_transient(str_pin);

        // Phase 4: parallel search-index preparation (unlocked, on throttled bg pool).
        progress.set_phase(4, index.items.len());
        if cancelled.load(Relaxed) {
            return None;
        }
        index.prepare_search();
        progress.add_done(index.items.len());
        (!cancelled.load(Relaxed)).then_some(index)
    }

    pub(super) fn snapshot_ref(&self) -> super::index_cache::IndexSnapshotRef<'_> {
        super::index_cache::IndexSnapshotRef {
            shop_info: &self.shop_info,
            npc_info: &self.npc_info,
            skill_info: &self.skill_info,
            trainers: &self.trainers,
            skills: &self.skills,
            dungeon_names: &self.dungeon_names,
            apc_names: &self.apc_names,
            quest_info: &self.quest_info,
            item_name_offs: &self.item_name_offs,
            item_name_blob: &self.item_name_blob,
            item_summaries: &self.item_summaries,
        }
    }

    fn apply_index_snapshot(&mut self, snap: super::index_cache::IndexSnapshot) {
        self.shop_info = snap.shop_info;
        self.npc_info = snap.npc_info;
        self.skill_info = snap.skill_info;
        self.trainers = snap.trainers;
        for (group, (inferred, growtypes)) in self.skills.iter_mut().zip(snap.skill_growtypes) {
            group.inferred_growtypes = inferred;
            group.growtypes = growtypes;
        }
        self.shops
            .retain(|e| !self.shop_info.get(&e.path).is_some_and(|s| s.log_only));
        self.dungeon_names = snap.dungeon_names;
        self.apc_names = snap.apc_names;
        self.quest_info = snap.quest_info;
        self.item_name_offs = snap.item_name_offs;
        self.item_name_blob = snap.item_name_blob;
        self.item_name_overrides.clear();
        self.item_summaries = snap.item_summaries;
        self.quest_graph = super::quest::graph(&self.quests, &self.quest_info);
        self.recompute_quest_grade_mask();
        self.rebuild_visual_path_hashes();
    }

    fn rebuild_visual_path_hashes(&mut self) {
        let cap = self.quests.len()
            + self.shops.len()
            + self.cash_shops.len()
            + self.npcs.len()
            + self.drops.len()
            + self
                .skills
                .iter()
                .map(|g| g.skills.len() + g.trees.len())
                .sum::<usize>();
        let mut hashes = FxHashSet::with_capacity_and_hasher(cap, FxBuildHasher);
        for e in &self.quests {
            hashes.insert(FxBuildHasher.hash_one(e.path.as_bytes()));
        }
        for e in &self.shops {
            hashes.insert(FxBuildHasher.hash_one(e.path.as_bytes()));
        }
        for e in &self.cash_shops {
            hashes.insert(FxBuildHasher.hash_one(e.path.as_bytes()));
        }
        for p in self.npcs.values() {
            hashes.insert(FxBuildHasher.hash_one(p.as_bytes()));
        }
        for g in &self.skills {
            for e in &g.skills {
                hashes.insert(FxBuildHasher.hash_one(e.path.as_bytes()));
            }
            for t in &g.trees {
                hashes.insert(FxBuildHasher.hash_one(t.as_bytes()));
            }
        }
        for p in &self.drops {
            hashes.insert(FxBuildHasher.hash_one(p.as_bytes()));
        }
        self.visual_path_hashes = hashes;
    }

    pub fn contains_visual_path(&self, path_lower: &str) -> bool {
        if path_lower.ends_with(".equ") || path_lower.ends_with(".stk") {
            return self.item_index_by_path(path_lower).is_some();
        }
        // Uses 64-bit FxHash lookup for O(1) per-frame checks (accepted 2^-64 false-positive rate).
        let h = FxBuildHasher.hash_one(path_lower.as_bytes());
        if path_lower.ends_with(".qst") {
            return self.quest_info.contains_key(path_lower)
                || self.visual_path_hashes.contains(&h);
        }
        if path_lower.ends_with(".shp") {
            return self.visual_path_hashes.contains(&h);
        }
        if path_lower.ends_with(".npc") {
            return self.visual_path_hashes.contains(&h);
        }
        if path_lower.ends_with(".skl") {
            return self.skill_info.contains_key(path_lower)
                || self.visual_path_hashes.contains(&h);
        }
        if path_lower.ends_with(".co") {
            return self.visual_path_hashes.contains(&h);
        }
        self.visual_path_hashes.contains(&h) || self.item_index_by_path(path_lower).is_some()
    }

    pub fn quest_entry_in_root(&self, root: &str, id: i32) -> Option<&Entry> {
        self.quest_by_root_id
            .get(root)
            .and_then(|map| map.get(&id))
            .copied()
            .or_else(|| self.quest_by_id.get(&id).copied().flatten())
            .and_then(|idx| self.quests.get(idx))
    }

    #[cfg(feature = "gui")]
    fn compute_search_row(&self, i: usize, entry: &Entry) -> (u128, u8, Option<Box<str>>) {
        let name = self.item_name_at(i);
        let mut flags = (entry.item_category() as u8) & SEARCH_FLAG_CAT_MASK;
        if entry
            .id
            .is_some_and(|id| id > 0 && self.item_index(id) == Some(i))
        {
            flags |= SEARCH_FLAG_CANONICAL;
        }
        if needs_lowercase(name) {
            let folded = name.to_lowercase();
            let unicode_case = !name.eq_ignore_ascii_case(&folded);
            let mut mask = search_mask(&folded) | search_mask(&entry.path);
            if unicode_case {
                mask |= search_mask(name);
                flags |= SEARCH_FLAG_UNICODE_CASE;
            }
            flags |= SEARCH_FLAG_HAS_FOLDED;
            (mask, flags, Some(folded.into_boxed_str()))
        } else {
            let mask = search_mask(name) | search_mask(&entry.path);
            (mask, flags, None)
        }
    }

    #[cfg(feature = "gui")]
    fn prepare_search(&mut self) {
        let n = self.items.len();
        let rows: Vec<(u128, u8, Option<Box<str>>)> = if n >= 16_384 {
            crate::core::archive::source::bg_pool().install(|| {
                self.items
                    .par_iter()
                    .enumerate()
                    .map(|(i, entry)| self.compute_search_row(i, entry))
                    .collect()
            })
        } else {
            self.items
                .iter()
                .enumerate()
                .map(|(i, entry)| self.compute_search_row(i, entry))
                .collect()
        };
        let mut masks = Vec::with_capacity(n);
        let mut flags = Vec::with_capacity(n);
        let mut folded = FxHashMap::default();
        for (i, (m, f, opt_name)) in rows.into_iter().enumerate() {
            masks.push(m);
            flags.push(f);
            if let Some(s) = opt_name {
                folded.insert(i as u32, s);
            }
        }
        self.search_masks = masks.into_boxed_slice();
        self.search_flags = flags.into_boxed_slice();
        self.folded_names = folded;
    }

    #[cfg(feature = "gui")]
    fn update_search_row(&mut self, i: usize) {
        if i >= self.search_masks.len() {
            return;
        }
        let (mask, flags, opt_folded) = self.compute_search_row(i, &self.items[i]);
        self.search_masks[i] = mask;
        self.search_flags[i] = flags;
        if let Some(s) = opt_folded {
            self.folded_names.insert(i as u32, s);
        } else {
            self.folded_names.remove(&(i as u32));
        }
    }

    #[cfg(feature = "gui")]
    pub(crate) fn folded_item_name(&self, i: usize) -> &str {
        if self.search_flags[i] & SEARCH_FLAG_HAS_FOLDED != 0
            && let Some(folded) = self.folded_names.get(&(i as u32))
        {
            return folded;
        }
        self.item_name_at(i)
    }

    #[cfg(feature = "gui")]
    pub(crate) fn matching_items<'a>(
        &'a self,
        category: usize,
        query: &'a str,
        id: Option<i32>,
    ) -> impl Iterator<Item = usize> + 'a {
        let mask = search_mask(query);
        self.search_masks
            .iter()
            .zip(self.search_flags.iter())
            .enumerate()
            .filter_map(move |(i, (&row_mask, &row_flags))| {
                if category != 0 && ((row_flags & SEARCH_FLAG_CAT_MASK) as usize) != category {
                    return None;
                }
                let entry = &self.items[i];
                if query.is_empty() || (id.is_some() && entry.id == id) {
                    return Some(i);
                }
                if row_mask & mask != mask {
                    return None;
                }
                let folded = self.folded_item_name(i);
                let matches = entry.path.contains(query)
                    || if row_flags & SEARCH_FLAG_UNICODE_CASE != 0 {
                        // The atlas only applies Unicode folding to names that also
                        // contain an ASCII capital. Product pickers always fold.
                        let name = self.item_name_at(i);
                        name.contains(query)
                            || (name.bytes().any(|b| b.is_ascii_uppercase())
                                && folded.contains(query))
                    } else {
                        folded.contains(query)
                    };
                matches.then_some(i)
            })
    }

    #[cfg(feature = "gui")]
    pub(crate) fn matching_listing_items<'a>(
        &'a self,
        query: &'a str,
    ) -> impl Iterator<Item = usize> + 'a {
        let mask = search_mask(query);
        self.search_masks
            .iter()
            .zip(self.search_flags.iter())
            .enumerate()
            .filter_map(move |(i, (&row_mask, &row_flags))| {
                (row_flags & SEARCH_FLAG_CANONICAL != 0
                    && row_mask & mask == mask
                    && self.folded_item_name(i).contains(query))
                .then_some(i)
            })
    }

    fn build_registries(source: &Source, scan: &CatalogPaths) -> (Self, HashMap<String, String>) {
        // Match PVF revisions verified against their client layouts. Some later
        // clients keep the old shop window sprites without using their grid.
        let shop_rows = match source {
            Source::Classic(pack) if pack.guid == b"Script/" && pack.version == 161_573 => Some(7),
            Source::Legacy(pack)
                if pack.format_name() == "DNF_SCRIPT_PACK"
                    && (pack.file_count, pack.tree_length) == (48_326, 3_618_328) =>
            {
                Some(6)
            }
            _ => None,
        };
        let mut index = Self {
            shop_rows,
            ..Self::default()
        };

        // Pre-read only the `.lst` registries actually queried by `GameIndex` plus
        // `etc/equipmentpartset.etc` in one coalesced pass (avoiding unrelated `.lst` files
        // like `animation.lst`, `sound.lst`, `sqr/*.lst` in solid archives).
        let wanted_stems: &[&str] = &[
            "equipment/equipment",
            "equipment/equipment_expire",
            "equipment/equipment_avatar_expire",
            "stackable/stackable",
            "stackable/stackable_expire",
            "quest/quest",
            "n_quest/quest",
            "n_quest/n_quest",
            "itemshop/itemshop",
            "cashshop/cashshop",
            "npc/npc",
            "passiveobject/passiveobject",
            "monster/monster",
            "dungeon/dungeon",
            "aicharacter/aicharacter",
            "character/character",
        ];
        let fallback_stems: Vec<String> = wanted_stems
            .iter()
            .filter_map(|stem| list_fallback_stem(stem))
            .collect();
        let mut pre_read_paths: Vec<String> = scan
            .lists
            .iter()
            .filter(|p| {
                let p = p.as_str();
                wanted_stems
                    .iter()
                    .any(|stem| p.strip_prefix(stem).and_then(list_rank).is_some())
                    || fallback_stems
                        .iter()
                        .any(|stem| p.strip_prefix(stem.as_str()).and_then(list_rank).is_some())
                    || (p.starts_with("skill/") && !p["skill/".len()..].contains('/'))
                    || p.strip_prefix("list/").is_some_and(|rel| {
                        !rel.contains('/')
                            && rel
                                .split('.')
                                .next()
                                .is_some_and(|s| s.ends_with("skill") || s == "knight")
                    })
            })
            .cloned()
            .collect();
        if source.entry_size("etc/equipmentpartset.etc").is_some() {
            pre_read_paths.push("etc/equipmentpartset.etc".to_owned());
        }
        let mut pre_read_raw: FxHashMap<String, (Vec<u8>, Option<i32>)> =
            FxHashMap::with_capacity_and_hasher(pre_read_paths.len(), FxBuildHasher);
        source.par_visit_paths_sync(
            &pre_read_paths,
            String::as_str,
            |_idx, _path, raw, nkpi_type| Some((raw.to_vec(), nkpi_type)),
            |batch| {
                for (idx, pair) in batch {
                    pre_read_raw.insert(pre_read_paths[idx].clone(), pair);
                }
            },
        );

        let exists = |p: &str| source.entry_size(p).is_some();
        let read_list = |stem: &str, ext: &str| -> Vec<Entry> {
            read_indexed_entries_raw(
                source,
                &scan.lists,
                &pre_read_raw,
                stem,
                ext,
                |_| true,
                exists,
            )
        };

        let quest_kinds = [
            ("quest/quest", ".qst"),
            ("n_quest/quest", ".qst"),
            ("n_quest/n_quest", ".qst"),
        ];
        let mut seen_quests = FxHashSet::default();
        for (stem, ext) in quest_kinds {
            for entry in read_list(stem, ext) {
                if seen_quests.insert(entry.path.clone()) {
                    index.quests.push(entry);
                }
            }
        }
        for p in &scan.qst_files {
            if !seen_quests.contains(p.as_str()) {
                index.quests.push(Entry {
                    id: None,
                    path: p.clone(),
                    listed: false,
                });
            }
        }

        let mut equip_by_id = BTreeMap::new();
        for stem in EQUIPMENT_LISTS {
            for entry in read_list(stem, ".equ") {
                if let Some(id) = entry.id {
                    equip_by_id.entry(id).or_insert(entry);
                }
            }
        }
        index.equipment_count = equip_by_id.len();
        index.items.extend(equip_by_id.into_values());

        let mut stack_by_id = BTreeMap::new();
        for stem in STACKABLE_LISTS {
            for entry in read_list(stem, ".stk") {
                if let Some(id) = entry.id {
                    stack_by_id.entry(id).or_insert(entry);
                }
            }
        }
        index.items.extend(stack_by_id.into_values());
        index.listed_item_count = index.items.len();

        let mut item_by_path = HashTable::<u32>::with_capacity(index.items.len());
        for (i, entry) in index.items.iter().enumerate() {
            let hash = FxBuildHasher.hash_one(entry.path.as_str());
            if item_by_path
                .find(hash, |&row| index.items[row as usize].path == entry.path)
                .is_none()
            {
                item_by_path.insert_unique(hash, i as u32, |&row| {
                    FxBuildHasher.hash_one(index.items[row as usize].path.as_str())
                });
            }
        }
        let mut unlisted_items = Vec::new();
        {
            let items_ref = &index.items;
            let mut check_item = |p: &str| {
                if is_unlisted_item_path(p) {
                    let hash = FxBuildHasher.hash_one(p);
                    if item_by_path
                        .find(hash, |&row| items_ref[row as usize].path == p)
                        .is_none()
                    {
                        unlisted_items.push(p.to_owned());
                    }
                }
            };
            if let Some(compact) = source.compact_paths() {
                let mut scratch = String::with_capacity(96);
                compact.for_each_row_parts(|dir, name, row| {
                    let maybe = (name.ends_with(".equ")
                        && (dir == "equipment"
                            || dir.starts_with("equipment/")
                            || dir == "contents"
                            || dir.starts_with("contents/")
                            || dir == "live"
                            || dir.starts_with("live/")))
                        || (name.ends_with(".stk")
                            && (dir == "stackable"
                                || dir.starts_with("stackable/")
                                || dir == "contents"
                                || dir.starts_with("contents/")
                                || dir == "live"
                                || dir.starts_with("live/")));
                    if maybe {
                        compact.write_path(row, &mut scratch);
                        check_item(&scratch);
                    }
                });
            } else {
                source.for_each_path(|p| check_item(p));
            }
        }
        unlisted_items.sort_unstable();
        unlisted_items.dedup();
        for p in unlisted_items {
            let idx = index.items.len() as u32;
            let hash = FxBuildHasher.hash_one(p.as_str());
            index.items.push(Entry {
                id: None,
                path: p,
                listed: false,
            });
            item_by_path.insert_unique(hash, idx, |&row| {
                FxBuildHasher.hash_one(index.items[row as usize].path.as_str())
            });
        }
        index.item_by_path = item_by_path;
        index.has_unlisted_items = index.items.len() > index.listed_item_count;

        index.shops = read_list("itemshop/itemshop", ".shp");
        let listed_shops: FxHashSet<&str> = index.shops.iter().map(|e| e.path.as_str()).collect();
        let extra_shops: Vec<Entry> = scan
            .shop_files
            .iter()
            .filter(|p| !listed_shops.contains(p.as_str()))
            .map(|p| Entry {
                id: None,
                path: p.clone(),
                listed: false,
            })
            .collect();
        index.shops.extend(extra_shops);

        index.cash_shops = read_list("cashshop/cashshop", ".shp");
        let listed_cash: FxHashSet<&str> =
            index.cash_shops.iter().map(|e| e.path.as_str()).collect();
        let extra_cash: Vec<Entry> = scan
            .cash_catalogs
            .iter()
            .chain(
                scan.cash_shop_files
                    .iter()
                    .filter(|p| !listed_cash.contains(p.as_str())),
            )
            .map(|path| Entry {
                id: None,
                path: path.clone(),
                listed: false,
            })
            .collect();
        index.cash_shops.extend(extra_cash);

        let registry = |stem, ext| -> BTreeMap<i32, String> {
            read_list(stem, ext)
                .into_iter()
                .filter_map(|entry| Some((entry.id?, entry.path)))
                .collect()
        };
        index.npcs = registry("npc/npc", ".npc");
        [index.passive_objects, index.monsters] = MAP_LISTS.map(|(stem, ext)| registry(stem, ext));
        index.dungeons = registry("dungeon/dungeon", ".dgn");
        index.apcs = registry("aicharacter/aicharacter", ".aic");

        index.drops = scan.drops.clone();
        index.drops.sort_by_key(|p| p != "etc/worlddrop.etc");

        let characters: HashMap<String, String> = read_list("character/character", ".chr")
            .into_iter()
            .filter_map(|entry| {
                let stem = entry
                    .path
                    .rsplit('/')
                    .next()?
                    .strip_suffix(".chr")?
                    .to_owned();
                Some((stem, entry.path))
            })
            .collect();

        let mut skill_jobs: BTreeSet<String> = BTreeSet::new();
        for p in &scan.skill_dir_lists {
            let Some(relative) = p.strip_prefix("skill/").or_else(|| p.strip_prefix("list/"))
            else {
                continue;
            };
            let Some(dot) = relative.find('.') else {
                continue;
            };
            let (stem, suffix) = relative.split_at(dot);
            if list_rank(suffix).is_none() || stem.is_empty() {
                continue;
            }
            if let Some(job) = stem.strip_suffix("skill") {
                if !job.is_empty() {
                    skill_jobs.insert(job.to_owned());
                }
            } else if characters.contains_key(stem) || stem == "knight" {
                skill_jobs.insert(stem.to_owned());
            }
        }
        // Pre-read any `list/<char_stem>.lst*` skill lists discovered via `characters` that were
        // not matched by the `*skill` heuristic above.
        let extra_skill_lists: Vec<String> = scan
            .lists
            .iter()
            .filter(|p| {
                !pre_read_raw.contains_key(p.as_str())
                    && p.strip_prefix("list/").is_some_and(|rel| {
                        !rel.contains('/')
                            && rel.split_once('.').is_some_and(|(stem, suf)| {
                                list_rank(&format!(".{suf}")).is_some()
                                    && (characters.contains_key(stem) || stem == "knight")
                            })
                    })
            })
            .cloned()
            .collect();
        if !extra_skill_lists.is_empty() {
            source.par_visit_paths_sync(
                &extra_skill_lists,
                String::as_str,
                |_idx, _path, raw, nkpi_type| Some((raw.to_vec(), nkpi_type)),
                |batch| {
                    for (idx, pair) in batch {
                        pre_read_raw.insert(extra_skill_lists[idx].clone(), pair);
                    }
                },
            );
        }
        let read_list = |stem: &str, ext: &str| -> Vec<Entry> {
            read_indexed_entries_raw(
                source,
                &scan.lists,
                &pre_read_raw,
                stem,
                ext,
                |_| true,
                exists,
            )
        };
        for job in skill_jobs {
            let mut skills = read_list(&format!("skill/{job}skill"), ".skl");
            if skills.is_empty() {
                skills = read_list(&format!("skill/{job}"), ".skl");
            }
            if skills.is_empty() {
                continue;
            }
            let tree_job = match job.as_str() {
                "dsswordman" => "demonicswordman",
                "creatormage" => "creator",
                "lancer" => "demoniclancer",
                "agent" => "gunblader",
                _ => job.as_str(),
            };
            let tree_prefix = format!("clientonly/skilltree/{tree_job}");
            let trees: Vec<String> = scan
                .skill_trees
                .range(tree_prefix.clone()..)
                .map_while(|p| Some((p, p.strip_prefix(&tree_prefix)?)))
                .filter_map(|(p, suffix)| {
                    (suffix == ".co" || suffix.starts_with('_') && suffix.ends_with(".co"))
                        .then_some(p)
                })
                .filter(|p| source.entry_size(p) != Some(0))
                .cloned()
                .collect();
            index.skills.push(SkillGroup {
                job,
                skills,
                trees,
                inferred_growtypes: true,
                growtypes: Vec::new(),
            });
        }

        if let Some((raw, dt)) = pre_read_raw.get("etc/equipmentpartset.etc")
            && let Some(script) =
                Script::parse_with_type(source, "etc/equipmentpartset.etc", raw, *dt)
        {
            index.part_sets = parse_part_sets_from_script(&script, exists);
        }
        let mut quest_by_root_id: HashMap<Box<str>, HashMap<i32, usize>> = HashMap::new();
        for (i, e) in index.quests.iter().enumerate() {
            if let Some(id) = e.id {
                let root = e.path.split('/').next().unwrap_or("");
                if let Some(map) = quest_by_root_id.get_mut(root) {
                    map.insert(id, i);
                } else {
                    let mut map = HashMap::new();
                    map.insert(id, i);
                    quest_by_root_id.insert(root.into(), map);
                }
            }
        }
        index.quest_by_root_id = quest_by_root_id;
        let mut quest_by_id: HashMap<i32, Option<usize>> = HashMap::new();
        for (i, e) in index.quests.iter().enumerate() {
            if let Some(id) = e.id {
                quest_by_id
                    .entry(id)
                    .and_modify(|v| *v = None)
                    .or_insert(Some(i));
            }
        }
        index.quest_by_id = quest_by_id;
        index.rebuild_visual_path_hashes();

        (index, characters)
    }

    fn build_meta_jobs(index: &Self, characters: &HashMap<String, String>) -> Vec<MetaJob> {
        let mut jobs = Vec::with_capacity(
            index.shops.len()
                + index.npcs.len()
                + index.skills.len()
                + index.skills.iter().map(|g| g.skills.len()).sum::<usize>(),
        );
        for entry in &index.shops {
            jobs.push(MetaJob::Shop(entry.path.clone()));
        }
        for (&id, path) in &index.npcs {
            jobs.push(MetaJob::Npc(id, path.clone()));
        }
        for (group_idx, group) in index.skills.iter().enumerate() {
            let job_alias = match group.job.as_str() {
                "demonicswordman" => Some("dsswordman"),
                "dsswordman" => Some("demonicswordman"),
                "creator" => Some("creatormage"),
                "creatormage" => Some("creator"),
                "lancer" => Some("demoniclancer"),
                "demoniclancer" => Some("lancer"),
                "agent" => Some("gunblader"),
                "gunblader" => Some("agent"),
                _ => None,
            };
            if let Some(char_path) = characters
                .get(&group.job)
                .or_else(|| job_alias.and_then(|alias| characters.get(alias)))
            {
                jobs.push(MetaJob::Character(group_idx, char_path.clone()));
            }
            for entry in &group.skills {
                jobs.push(MetaJob::Skill(entry.path.clone()));
            }
        }
        jobs
    }

    fn apply_meta_results(&mut self, results: Vec<(usize, MetaResult)>) {
        // Process NPC trainers in deterministic BTreeMap NPC-ID order by collecting NPC scripts first.
        type NpcMetaEntry = (String, NpcSummary, Vec<(String, Vec<i32>)>);
        let mut npc_entries: BTreeMap<i32, NpcMetaEntry> = BTreeMap::new();
        for (_, res) in results {
            match res {
                MetaResult::Shop(path, summary) => {
                    self.shop_info.insert(path, summary);
                }
                MetaResult::Npc(id, path, summary, trainer_skills) => {
                    npc_entries.insert(id, (path, summary, trainer_skills));
                }
                MetaResult::Character(group_idx, growtypes) => {
                    if let Some(group) = self.skills.get_mut(group_idx) {
                        group.inferred_growtypes = growtypes.is_empty();
                        group.growtypes = growtypes;
                    }
                }
                MetaResult::Skill(path, summary) => {
                    self.skill_info.insert(path, summary);
                }
            }
        }
        for (id, (path, summary, trainer_skills)) in npc_entries {
            self.npc_info.insert(id, summary);
            for (job, skill_ids) in trainer_skills {
                let skills = self.trainers.entry(job).or_default();
                for sid in skill_ids {
                    let trainers = skills.entry(sid).or_default();
                    if trainers.last() != Some(&path) {
                        trainers.push(path.clone());
                    }
                }
            }
        }
        // Purchase logs share the extension and directory, not the shelf schema.
        self.shops
            .retain(|e| !self.shop_info.get(&e.path).is_some_and(|s| s.log_only));
        for group in &mut self.skills {
            update_skill_group(group, &self.skill_info);
        }
        self.rebuild_visual_path_hashes();
    }

    fn populate_metadata_sync(
        source: &Source,
        index: &mut Self,
        characters: &HashMap<String, String>,
    ) {
        let jobs = Self::build_meta_jobs(index, characters);
        let mut results = Vec::with_capacity(jobs.len());
        source.par_visit_paths_sync(
            &jobs,
            MetaJob::path,
            |_, job, raw, dt| eval_meta_job(source, job, raw, dt),
            |batch| results.extend(batch),
        );
        index.apply_meta_results(results);
    }

    #[cfg(feature = "gui")]
    fn populate_metadata_background(
        source: &std::sync::RwLock<Source>,
        index: &mut Self,
        characters: &HashMap<String, String>,
        cancelled: &std::sync::atomic::AtomicBool,
        progress: &IndexProgress,
    ) -> bool {
        let jobs = Self::build_meta_jobs(index, characters);
        progress.set_phase(2, jobs.len());
        let Some(results) = Source::par_map_paths_background(
            source,
            &jobs,
            cancelled,
            |delta| progress.add_done(delta),
            MetaJob::path,
            |guard, _, job, raw, dt| eval_meta_job(guard, job, raw, dt),
        ) else {
            return false;
        };
        index.apply_meta_results(results);
        true
    }

    fn build_non_item_heavy_jobs(&self) -> Vec<(String, u8)> {
        let mut flags_by_path: FxHashMap<&str, u8> = FxHashMap::default();
        flags_by_path.reserve(self.dungeons.len() + self.apcs.len() + self.quests.len());
        for path in self.dungeons.values() {
            *flags_by_path.entry(path.as_str()).or_default() |= HEAVY_NEED_NAME;
        }
        for path in self.apcs.values() {
            *flags_by_path.entry(path.as_str()).or_default() |= HEAVY_NEED_NAME;
        }
        for entry in &self.quests {
            *flags_by_path.entry(entry.path.as_str()).or_default() |= HEAVY_NEED_QUEST;
        }
        flags_by_path
            .into_iter()
            .map(|(p, f)| (p.to_owned(), f))
            .collect()
    }

    fn apply_non_item_heavy_results(
        &mut self,
        jobs: &[(String, u8)],
        results: Vec<(usize, HeavyEval)>,
    ) {
        let mut names_by_path: FxHashMap<&str, String> = FxHashMap::default();
        names_by_path.reserve(self.dungeons.len() + self.apcs.len());
        self.quest_info.reserve(self.quests.len());
        for (idx, (script_name, quest_summary)) in results {
            let path = &jobs[idx].0;
            if let Some(q) = quest_summary {
                self.quest_info.insert(path.clone(), q);
            }
            if let Some(nm) = script_name {
                names_by_path.insert(path.as_str(), nm);
            }
        }
        for (&id, path) in &self.dungeons {
            if let Some(nm) = names_by_path.get(path.as_str()) {
                self.dungeon_names.insert(id, nm.clone());
            }
        }
        for (&id, path) in &self.apcs {
            if let Some(nm) = names_by_path.get(path.as_str()) {
                self.apc_names.insert(id, nm.clone());
            }
        }
        self.quest_graph = super::quest::graph(&self.quests, &self.quest_info);
        self.recompute_quest_grade_mask();
    }

    /// Splits `self.items` into unique canonical row indices (zero path clones!) and any
    /// duplicate-path `(dup_row, canonical_row)` pairs.
    fn partition_unique_item_rows(&self) -> (Vec<u32>, Vec<(u32, u32)>) {
        let mut unique = Vec::with_capacity(self.items.len());
        let mut dups = Vec::new();
        for (i, entry) in self.items.iter().enumerate() {
            if let Some(canon) = self.item_index_by_path(&entry.path) {
                if canon == i {
                    unique.push(i as u32);
                } else {
                    dups.push((i as u32, canon as u32));
                }
            }
        }
        (unique, dups)
    }

    fn finalize_columnar_items(
        &mut self,
        raw_blob: Vec<u8>,
        mut spans: Vec<(u32, u32)>,
        mut summaries: Vec<PackedItemSummary>,
        dups: &[(u32, u32)],
    ) {
        for &(dup, canon) in dups {
            spans[dup as usize] = spans[canon as usize];
            summaries[dup as usize] = summaries[canon as usize];
        }
        let n = self.items.len();
        let mut offs = Vec::with_capacity(n + 1);
        let mut blob = Vec::with_capacity(raw_blob.len());
        offs.push(0u32);
        for &(start, len) in &spans {
            if len > 0 {
                let s = start as usize;
                let e = s + len as usize;
                blob.extend_from_slice(&raw_blob[s..e]);
            }
            offs.push(blob.len() as u32);
        }
        blob.shrink_to_fit();
        self.item_name_offs = offs.into_boxed_slice();
        self.item_name_blob = String::from_utf8(blob)
            .expect("item name blob only contains UTF-8 slices")
            .into_boxed_str();
        self.item_name_overrides.clear();
        self.item_summaries = summaries.into_boxed_slice();
    }

    fn recompute_quest_grade_mask(&mut self) {
        let mut mask = 0u64;
        for q in self.quest_info.values() {
            let g = q.grade.min(super::quest::OTHER_GRADE);
            mask |= 1u64 << g;
        }
        if self.quests.len() > self.quest_info.len() {
            mask |= 1u64 << super::quest::OTHER_GRADE;
        }
        self.quest_grade_mask = mask;
    }

    #[cfg(all(test, feature = "gui"))]
    pub(super) fn item_names_map(&self) -> HashMap<String, String> {
        let mut map = HashMap::with_capacity(self.items.len());
        for (i, entry) in self.items.iter().enumerate() {
            if let Some(name) = self.item_name_raw(i) {
                map.entry(entry.path.clone())
                    .or_insert_with(|| name.to_owned());
            }
        }
        map
    }

    fn populate_heavy_sync(source: &Source, index: &mut Self) {
        let non_item_jobs = index.build_non_item_heavy_jobs();
        let mut non_item_res = Vec::with_capacity(non_item_jobs.len());
        source.par_visit_paths_sync(
            &non_item_jobs,
            |(p, _)| p.as_str(),
            |_, (path, flags), raw, dt| eval_heavy_job(source, path, *flags, raw, dt),
            |batch| non_item_res.extend(batch),
        );
        index.apply_non_item_heavy_results(&non_item_jobs, non_item_res);

        let item_count = index.items.len();
        let (unique_rows, dup_rows) = index.partition_unique_item_rows();
        let mut summaries: Vec<PackedItemSummary> = index
            .items
            .iter()
            .map(|e| PackedItemSummary::from_summary(super::ItemSummary::from_path_only(&e.path)))
            .collect();
        let mut spans: Vec<(u32, u32)> = vec![(0, 0); item_count];
        let mut raw_blob: Vec<u8> = Vec::with_capacity(item_count.saturating_mul(24));

        let tags = ItemFastTagTable::for_source(source);
        {
            let unique_refs: Vec<(u32, &str)> = unique_rows
                .iter()
                .map(|&row| (row, index.items[row as usize].path.as_str()))
                .collect();
            source.par_visit_paths_sync(
                &unique_refs,
                |(_, p)| *p,
                |_, &(row, path), raw, dt| {
                    Some((
                        row,
                        extract_item_name_and_summary(source, &tags, path, raw, dt),
                    ))
                },
                |batch| {
                    for (_, (row, (opt_name, summary))) in batch {
                        let row = row as usize;
                        summaries[row] = summary;
                        if let Some(name) = opt_name
                            && !name.is_empty()
                            && let Ok(start) = u32::try_from(raw_blob.len())
                            && let Ok(len) = u32::try_from(name.len())
                        {
                            raw_blob.extend_from_slice(name.as_bytes());
                            spans[row] = (start, len);
                        }
                    }
                },
            );
        }
        index.finalize_columnar_items(raw_blob, spans, summaries, &dup_rows);
    }

    #[cfg(feature = "gui")]
    fn populate_heavy_background(
        source: &std::sync::RwLock<Source>,
        index: &mut Self,
        cancelled: &std::sync::atomic::AtomicBool,
        progress: &IndexProgress,
    ) -> bool {
        use std::sync::atomic::Ordering::Relaxed;

        let non_item_jobs = index.build_non_item_heavy_jobs();
        let (unique_rows, dup_rows) = index.partition_unique_item_rows();
        let total_work = non_item_jobs.len() + unique_rows.len();
        progress.set_phase(3, total_work);

        let Some(non_item_res) = Source::par_map_paths_background(
            source,
            &non_item_jobs,
            cancelled,
            |delta| progress.add_done(delta),
            |(p, _)| p.as_str(),
            |guard, _, (path, flags), raw, dt| eval_heavy_job(guard, path, *flags, raw, dt),
        ) else {
            return false;
        };
        index.apply_non_item_heavy_results(&non_item_jobs, non_item_res);

        let item_count = index.items.len();
        let mut summaries: Vec<PackedItemSummary> = index
            .items
            .iter()
            .map(|e| PackedItemSummary::from_summary(super::ItemSummary::from_path_only(&e.path)))
            .collect();
        let mut spans: Vec<(u32, u32)> = vec![(0, 0); item_count];
        let mut raw_blob: Vec<u8> = Vec::with_capacity(item_count.saturating_mul(24));

        let tags = {
            let guard = source.read().unwrap_or_else(|e| e.into_inner());
            if cancelled.load(Relaxed) {
                return false;
            }
            ItemFastTagTable::for_source(&guard)
        };
        let ok = {
            let unique_refs: Vec<(u32, &str)> = unique_rows
                .iter()
                .map(|&row| (row, index.items[row as usize].path.as_str()))
                .collect();
            Source::par_visit_paths_background(
                source,
                &unique_refs,
                cancelled,
                |delta| progress.add_done(delta),
                |(_, p)| *p,
                |guard, _, &(row, path), raw, dt| {
                    Some((
                        row,
                        extract_item_name_and_summary(guard, &tags, path, raw, dt),
                    ))
                },
                |batch| {
                    for (_, (row, (opt_name, summary))) in batch {
                        let row = row as usize;
                        summaries[row] = summary;
                        if let Some(name) = opt_name
                            && !name.is_empty()
                            && let Ok(start) = u32::try_from(raw_blob.len())
                            && let Ok(len) = u32::try_from(name.len())
                        {
                            raw_blob.extend_from_slice(name.as_bytes());
                            spans[row] = (start, len);
                        }
                    }
                },
            )
        };
        if !ok {
            return false;
        }
        index.finalize_columnar_items(raw_blob, spans, summaries, &dup_rows);
        true
    }

    /// Refreshes an entry whose path and existence are unchanged.
    pub fn refresh_entry(&mut self, source: &Source, path: &str) -> bool {
        if path.ends_with(".qst")
            && self.quests.iter().any(|e| e.path == path)
            && source.entry_size(path).is_some()
        {
            refresh_summary(
                &mut self.quest_info,
                path,
                super::QuestSummary::load(source, path),
            );
            self.quest_graph = super::quest::graph(&self.quests, &self.quest_info);
            self.recompute_quest_grade_mask();
            return true;
        }
        if source.affects_script_names(path) {
            return false;
        }
        if is_catalog(path) || is_shop_file(path) {
            return true;
        }
        if path.ends_with(".equ") || path.ends_with(".stk") {
            if self.item_index_by_path(path).is_some() {
                let raw = source.read_file(path);
                let new_name = source.script_name_from_bytes_typed(path, &raw, None);
                let new_summary = PackedItemSummary::from_summary(super::ItemSummary::from_bytes(
                    source, path, &raw, None,
                ));
                let matching: Vec<usize> = self
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| (e.path == path).then_some(i))
                    .collect();
                for i in matching {
                    self.item_name_overrides
                        .insert(i as u32, new_name.as_deref().map(Box::from));
                    if i < self.item_summaries.len() {
                        self.item_summaries[i] = new_summary;
                    }
                    #[cfg(feature = "gui")]
                    self.update_search_row(i);
                }
            }
        } else if path.ends_with(".shp")
            && (path.starts_with("itemshop/")
                || path.contains("/itemshop/")
                || self.shop_info.contains_key(path))
        {
            let summary = ShopSummary::read(source, path);
            if summary.as_ref().is_some_and(|s| s.log_only)
                != self.shop_info.get(path).is_some_and(|s| s.log_only)
            {
                return false;
            }
            refresh_summary(&mut self.shop_info, path, summary);
        } else if path.ends_with(".skl") {
            let mut groups = self
                .skills
                .iter_mut()
                .filter(|group| group.skills.iter().any(|entry| entry.path == path))
                .peekable();
            if groups.peek().is_none() {
                return false;
            }
            refresh_summary(&mut self.skill_info, path, SkillSummary::read(source, path));
            for group in groups {
                update_skill_group(group, &self.skill_info);
            }
        } else if path.ends_with(".dgn") {
            let ids: Vec<i32> = self
                .dungeons
                .iter()
                .filter(|(_, p)| p.as_str() == path)
                .map(|(&id, _)| id)
                .collect();
            if !ids.is_empty() {
                let title = source.script_name(path);
                for id in ids {
                    if let Some(ref title) = title {
                        self.dungeon_names.insert(id, title.clone());
                    } else {
                        self.dungeon_names.remove(&id);
                    }
                }
            }
        } else if path.ends_with(".aic") {
            let ids: Vec<i32> = self
                .apcs
                .iter()
                .filter(|(_, p)| p.as_str() == path)
                .map(|(&id, _)| id)
                .collect();
            if !ids.is_empty() {
                let title = source.script_name(path);
                for id in ids {
                    if let Some(ref title) = title {
                        self.apc_names.insert(id, title.clone());
                    } else {
                        self.apc_names.remove(&id);
                    }
                }
            }
        } else if !(path.starts_with("clientonly/skilltree/") && path.ends_with(".co")) {
            return false;
        }
        true
    }

    /// Equipment and stackables can share IDs. Each list is sorted separately
    /// by read_indexed_entries, before appending the unregistered files.
    pub fn equipment(&self, id: i32) -> Option<&Entry> {
        let entries = self.items.get(..self.equipment_count)?;
        let i = entries.binary_search_by_key(&Some(id), |e| e.id).ok()?;
        entries.get(i)
    }

    pub fn stackable(&self, id: i32) -> Option<&Entry> {
        let entries = self
            .items
            .get(self.equipment_count..self.listed_item_count)?;
        let i = entries.binary_search_by_key(&Some(id), |e| e.id).ok()?;
        entries.get(i)
    }

    pub fn item(&self, id: i32) -> Option<&Entry> {
        self.item_index(id).map(|i| &self.items[i])
    }

    pub(crate) fn listed_items(source: &Source, accepts_id: impl Fn(i32) -> bool) -> Vec<Entry> {
        let lists = matching_list_paths(source, &ITEM_LISTS);
        let mut equip_by_id = BTreeMap::new();
        for stem in EQUIPMENT_LISTS {
            for entry in read_indexed_entries(source, &lists, stem, ".equ", &accepts_id, |path| {
                source.entry_size(path).is_some()
            }) {
                if let Some(id) = entry.id {
                    equip_by_id.entry(id).or_insert(entry);
                }
            }
        }
        let mut stack_by_id = BTreeMap::new();
        for stem in STACKABLE_LISTS {
            for entry in read_indexed_entries(source, &lists, stem, ".stk", &accepts_id, |path| {
                source.entry_size(path).is_some()
            }) {
                if let Some(id) = entry.id {
                    stack_by_id.entry(id).or_insert(entry);
                }
            }
        }
        equip_by_id
            .into_values()
            .chain(stack_by_id.into_values())
            .collect()
    }

    pub fn listed_quests(source: &Source) -> Vec<Entry> {
        let kinds = [
            ("quest/quest", ".qst"),
            ("n_quest/quest", ".qst"),
            ("n_quest/n_quest", ".qst"),
        ];
        let lists = matching_list_paths(source, &kinds);
        let mut seen = HashSet::new();
        kinds
            .into_iter()
            .flat_map(|(stem, ext)| {
                read_indexed_entries(
                    source,
                    &lists,
                    stem,
                    ext,
                    |_| true,
                    |p| source.entry_size(p).is_some(),
                )
            })
            .filter(|e| seen.insert(e.path.clone()))
            .collect()
    }

    pub(super) fn cash_shop_is_listed(source: &Source, path: &str) -> bool {
        let lists = matching_list_paths(source, &[("cashshop/cashshop", ".shp")]);
        read_indexed_entries(
            source,
            &lists,
            "cashshop/cashshop",
            ".shp",
            |_| true,
            |p| source.entry_size(p).is_some(),
        )
        .iter()
        .any(|entry| entry.path == path)
    }

    pub(crate) fn item_index(&self, id: i32) -> Option<usize> {
        // Stackables take precedence on equipment/stackable ID collision.
        if let Some(stackables) = self.items.get(self.equipment_count..self.listed_item_count)
            && let Ok(rel) = stackables.binary_search_by_key(&Some(id), |e| e.id)
        {
            return Some(self.equipment_count + rel);
        }
        if let Some(equips) = self.items.get(..self.equipment_count)
            && let Ok(idx) = equips.binary_search_by_key(&Some(id), |e| e.id)
        {
            return Some(idx);
        }
        None
    }

    pub fn item_index_by_path(&self, path: &str) -> Option<usize> {
        let hash = FxBuildHasher.hash_one(path);
        self.item_by_path
            .find(hash, |&row| self.items[row as usize].path == path)
            .map(|&row| row as usize)
    }

    pub fn item_by_path(&self, path: &str) -> Option<&Entry> {
        self.item_index_by_path(path).map(|i| &self.items[i])
    }

    pub(crate) fn item_name_raw(&self, i: usize) -> Option<&str> {
        if let Some(ov) = self.item_name_overrides.get(&(i as u32)) {
            return ov.as_deref();
        }
        let start = *self.item_name_offs.get(i)? as usize;
        let end = *self.item_name_offs.get(i + 1)? as usize;
        if start >= end {
            return None;
        }
        self.item_name_blob.get(start..end)
    }

    pub fn item_name_at(&self, i: usize) -> &str {
        self.item_name_raw(i).unwrap_or_else(|| {
            let path = self.items[i].path.as_str();
            path.rsplit('/').next().unwrap_or(path)
        })
    }

    pub fn item_name<'a>(&'a self, entry: &'a Entry) -> &'a str {
        if let Some(i) = self.item_index_by_path(&entry.path)
            && let Some(name) = self.item_name_raw(i)
        {
            return name;
        }
        entry.path.rsplit('/').next().unwrap_or(&entry.path)
    }

    pub fn item_summary(&self, i: usize) -> super::ItemSummary {
        self.item_summaries
            .get(i)
            .copied()
            .map(PackedItemSummary::to_summary)
            .unwrap_or_else(|| super::ItemSummary::from_path_only(&self.items[i].path))
    }

    #[cfg(feature = "gui")]
    pub(crate) fn item_summaries_packed(&self) -> &[PackedItemSummary] {
        &self.item_summaries
    }

    pub fn npc_name(&self, id: i32) -> Option<&str> {
        self.npc_info
            .get(&id)
            .map(|npc| npc.name.as_str())
            .filter(|name| !name.is_empty())
    }

    pub fn dungeon_name(&self, id: i32) -> Option<&str> {
        self.dungeon_names
            .get(&id)
            .map(String::as_str)
            .filter(|name| !name.is_empty())
    }

    pub fn apc_name(&self, id: i32) -> Option<&str> {
        self.apc_names
            .get(&id)
            .map(String::as_str)
            .filter(|name| !name.is_empty())
    }

    /// Resolve `(job_key, skill_id)` to `(skill_group_idx, &Entry, Option<&str> skill_name)`.
    pub fn find_skill(
        &self,
        job_raw: &str,
        skill_id: i32,
    ) -> Option<(usize, &Entry, Option<&str>)> {
        let key = super::item::normalize_job_key(job_raw)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                job_raw
                    .trim()
                    .trim_matches(['[', ']', '`'])
                    .replace([' ', '_', '-'], "")
                    .to_ascii_lowercase()
            });
        let alt_key = match key.as_str() {
            "all" => Some("common"),
            "common" => Some("all"),
            "demonicswordman" => Some("dsswordman"),
            "dsswordman" => Some("demonicswordman"),
            "creatormage" => Some("creator"),
            "creator" => Some("creatormage"),
            "lancer" => Some("demoniclancer"),
            "demoniclancer" => Some("lancer"),
            "gunblader" => Some("agent"),
            "agent" => Some("gunblader"),
            _ => None,
        };
        for (group_idx, group) in self.skills.iter().enumerate() {
            let g = group.job.to_ascii_lowercase();
            if (g == key || alt_key.is_some_and(|a| g == a))
                && let Some(entry) = group.skills.iter().find(|e| e.id == Some(skill_id))
            {
                let title = self
                    .skill_info
                    .get(&entry.path)
                    .map(|s| s.name.as_str())
                    .filter(|s| !s.is_empty());
                return Some((group_idx, entry, title));
            }
        }
        None
    }
}

fn parse_part_sets_from_script(
    script: &Script,
    exists: impl Fn(&str) -> bool,
) -> BTreeMap<i32, PartSetEntry> {
    let mut map = BTreeMap::new();
    for sec in script.all("equipment part set") {
        let data = script.data(sec);
        let Some(id) = data.first().and_then(Atom::int) else {
            continue;
        };
        let Some(raw_rel) = data.get(1).and_then(Atom::text) else {
            continue;
        };
        let norm = normalize_rel_path(raw_rel);
        let full = if exists(&norm) {
            norm
        } else {
            format!("equipment/{norm}")
        };
        let mut slots = Vec::new();
        let mut i = 2;
        while i + 1 < data.len() {
            if let (Some(slot_name), Some(slot_part)) = (data[i].text(), data[i + 1].text()) {
                let clean_name = super::item::clean_display_text(slot_name);
                let part_key = slot_part.trim_matches(['[', ']']).to_owned();
                if !clean_name.is_empty() {
                    slots.push(PartSetSlot {
                        name: clean_name,
                        part: part_key,
                    });
                }
                i += 2;
                // Skip trailing slot integers (e.g. `2 0`)
                while i < data.len() && data[i].int().is_some() {
                    i += 1;
                }
            } else {
                i += 1;
            }
        }
        map.insert(
            id,
            PartSetEntry {
                id,
                path: full,
                slots,
            },
        );
    }
    map
}

const HEAVY_NEED_NAME: u8 = 1;
const HEAVY_NEED_QUEST: u8 = 2;

enum MetaJob {
    Shop(String),
    Npc(i32, String),
    Character(usize, String),
    Skill(String),
}

impl MetaJob {
    fn path(&self) -> &str {
        match self {
            Self::Shop(p) | Self::Npc(_, p) | Self::Character(_, p) | Self::Skill(p) => p,
        }
    }
}

enum MetaResult {
    Shop(String, ShopSummary),
    Npc(i32, String, NpcSummary, Vec<(String, Vec<i32>)>),
    Character(usize, Vec<SkillJob>),
    Skill(String, SkillSummary),
}

fn eval_meta_job(
    source: &Source,
    job: &MetaJob,
    raw: &[u8],
    nkpi_type: Option<i32>,
) -> Option<MetaResult> {
    match job {
        MetaJob::Shop(path) => Some(MetaResult::Shop(
            path.clone(),
            ShopSummary::from_bytes(source, path, raw, nkpi_type)?,
        )),
        MetaJob::Npc(id, path) => {
            let script = Script::parse_with_type(source, path, raw, nkpi_type)?;
            let summary = NpcSummary {
                name: name(&script, path, &["name", "field name"]),
                portraits: ["big face", "popup face", "small face"]
                    .into_iter()
                    .filter_map(|tag| image_ref(&script, tag))
                    .collect(),
            };
            let mut trainer_skills = Vec::new();
            for trainer in script.sections.iter().filter(|s| s.name == "skill") {
                if let Some(job_raw) = script.data(trainer).first().and_then(Atom::text) {
                    let job = match job_raw {
                        "검사" => "swordman",
                        "거너" => "gunner",
                        "격투가" => "fighter",
                        "마법사" => "mage",
                        "공통" => "common",
                        _ => job_raw,
                    }
                    .trim_matches(['[', ']'])
                    .replace([' ', '_'], "")
                    .to_ascii_lowercase();
                    let ids: Vec<i32> = script
                        .data(trainer)
                        .iter()
                        .skip(1)
                        .filter_map(Atom::int)
                        .collect();
                    if !ids.is_empty() {
                        trainer_skills.push((job, ids));
                    }
                }
            }
            Some(MetaResult::Npc(*id, path.clone(), summary, trainer_skills))
        }
        MetaJob::Character(group_idx, path) => {
            let script = Script::parse_with_type(source, path, raw, nkpi_type)?;
            Some(MetaResult::Character(*group_idx, read_growtypes(&script)))
        }
        MetaJob::Skill(path) => Some(MetaResult::Skill(
            path.clone(),
            SkillSummary::from_bytes(source, path, raw, nkpi_type)?,
        )),
    }
}

type HeavyEval = (Option<String>, Option<super::QuestSummary>);

fn eval_heavy_job(
    source: &Source,
    path: &str,
    flags: u8,
    raw: &[u8],
    nkpi_type: Option<i32>,
) -> Option<HeavyEval> {
    let script_name = if flags & HEAVY_NEED_NAME != 0 {
        source.script_name_from_bytes_typed(path, raw, nkpi_type)
    } else {
        None
    };
    let quest_summary = if flags & HEAVY_NEED_QUEST != 0 {
        super::QuestSummary::from_bytes(source, path, raw, nkpi_type)
    } else {
        None
    };
    (script_name.is_some() || quest_summary.is_some()).then_some((script_name, quest_summary))
}

#[inline]
fn is_list_name(name: &str) -> bool {
    name.ends_with(".lst")
        || (name.len() >= 8
            && name.as_bytes()[name.len() - 8..name.len() - 3] == *b".lst."
            && name.as_bytes()[name.len() - 3..]
                .iter()
                .all(u8::is_ascii_lowercase))
}

#[inline]
fn is_unlisted_item_path(p: &str) -> bool {
    (p.ends_with(".equ")
        && (p.starts_with("equipment/") || p.starts_with("contents/") || p.starts_with("live/")))
        || (p.ends_with(".stk")
            && (p.starts_with("stackable/")
                || p.starts_with("contents/")
                || p.starts_with("live/")))
}

#[derive(Default)]
struct CatalogPaths {
    lists: BTreeSet<String>,
    qst_files: Vec<String>,
    shop_files: Vec<String>,
    cash_catalogs: Vec<String>,
    cash_shop_files: Vec<String>,
    drops: Vec<String>,
    skill_dir_lists: Vec<String>,
    skill_trees: BTreeSet<String>,
}

impl CatalogPaths {
    fn scan(source: &Source) -> Self {
        let mut out = Self::default();
        let mut visit_path = |p: &str| {
            if is_list_name(p) {
                let owned = p.to_owned();
                if p.strip_prefix("skill/")
                    .or_else(|| p.strip_prefix("list/"))
                    .is_some_and(|rel| !rel.contains('/'))
                {
                    out.skill_dir_lists.push(owned.clone());
                }
                out.lists.insert(owned);
            }
            if p.ends_with(".qst") {
                out.qst_files.push(p.to_owned());
            } else if p.ends_with(".shp")
                && (p.starts_with("itemshop/") || p.contains("/itemshop/"))
            {
                out.shop_files.push(p.to_owned());
            } else if p.starts_with("clientonly/skilltree/") && p.ends_with(".co") {
                out.skill_trees.insert(p.to_owned());
            } else if p == "event/eventworlddrop.etc"
                || (p.starts_with("etc/")
                    && p.ends_with(".etc")
                    && p.rsplit('/')
                        .next()
                        .is_some_and(|name| name.contains("worlddrop")))
            {
                out.drops.push(p.to_owned());
            }
            if is_catalog(p) {
                out.cash_catalogs.push(p.to_owned());
            }
            if is_shop_file(p) {
                out.cash_shop_files.push(p.to_owned());
            }
        };
        if let Some(compact) = source.compact_paths() {
            let mut scratch = String::with_capacity(96);
            compact.for_each_row_parts(|dir, name, row| {
                let maybe = is_list_name(name)
                    || name.ends_with(".qst")
                    || name.ends_with(".shp")
                    || (name.ends_with(".co") && dir.starts_with("clientonly/skilltree"))
                    || (name.ends_with(".etc")
                        && (dir == "event" || dir == "etc" || dir.starts_with("etc/")))
                    || ((dir == "etc" || dir == "etc/eventcharacter") && name.contains(".etc"));
                if maybe {
                    compact.write_path(row, &mut scratch);
                    visit_path(&scratch);
                }
            });
        } else {
            source.for_each_path(visit_path);
        }
        // Preserve sorted deterministic order matching the previous `BTreeSet<String>` scan.
        out.qst_files.sort_unstable();
        out.qst_files.dedup();
        out.shop_files.sort_unstable();
        out.shop_files.dedup();
        out.cash_catalogs.sort_unstable();
        out.cash_catalogs.dedup();
        out.cash_shop_files.sort_unstable();
        out.cash_shop_files.dedup();
        out.drops.sort_unstable();
        out.drops.dedup();
        out.skill_dir_lists.sort_unstable();
        out.skill_dir_lists.dedup();
        out
    }
}

fn refresh_summary<T>(summaries: &mut HashMap<String, T>, path: &str, summary: Option<T>) {
    if let Some(summary) = summary {
        summaries.insert(path.to_owned(), summary);
    } else {
        summaries.remove(path);
    }
}

fn update_skill_group(group: &mut SkillGroup, skills: &HashMap<String, SkillSummary>) {
    if group.inferred_growtypes {
        let slots = group
            .skills
            .iter()
            .filter_map(|entry| skills.get(&entry.path))
            .map(|skill| {
                let learning = &skill.learning;
                let regular = learning.growtype_caps.as_ref().map_or(0, Vec::len);
                regular.max(learning.awakening_slot_count())
            })
            .max()
            .unwrap_or_default();
        group.growtypes = (0..slots.max(1))
            .map(|slot| empty_skill_job(slot, ""))
            .collect();
    }
    for job in &mut group.growtypes {
        if job.slot == 0 {
            continue;
        }
        for stage in 0..3 {
            // Old character files may predeclare a later name and an empty
            // stage block. Require skill data before offering that stage.
            job.stages[stage] = !job.grants[stage].is_empty()
                || (stage == 0 && job.awakenings[stage].is_some())
                || group.skills.iter().any(|entry| {
                    let Some(skill) = skills.get(&entry.path) else {
                        return false;
                    };
                    let Some(cap) = skill.learning.awakening_cap(job.slot, stage) else {
                        return false;
                    };
                    let stage0_cap = skill.learning.awakening_cap(job.slot, 0).unwrap_or(0);
                    cap > 0 && (stage == 0 || stage0_cap == 0 || job.awakenings[stage].is_some())
                });
        }
        job.stages[1] |= job.stages[2];
        job.stages[0] |= job.stages[1];
    }
}

fn empty_skill_job(slot: usize, name: &str) -> SkillJob {
    let name = if let Some(name) = display_job(name) {
        name.to_owned()
    } else if slot == 0 {
        "基础职业".into()
    } else {
        format!("转职 #{slot}")
    };
    SkillJob {
        slot,
        name,
        awakenings: [None, None, None],
        grants: [Vec::new(), Vec::new(), Vec::new()],
        stages: [false; 3],
    }
}

fn display_job(name: &str) -> Option<&str> {
    let name = name.trim();
    (!name.is_empty()
        && !name.starts_with('<')
        && !name.starts_with("//")
        && !matches!(
            growtype_key(name).as_str(),
            "none" | "noneyet" | "미정" | "未定" | "暂未开放"
        ))
    .then_some(name)
}

fn read_growtypes(script: &Script) -> Vec<SkillJob> {
    let names = script.field("growtype name");
    let mut jobs: BTreeMap<_, _> = names
        .iter()
        .enumerate()
        .filter_map(|(slot, atom)| {
            let name = atom.text().unwrap_or_default();
            (slot == 0
                || (!name.trim().is_empty()
                    && names
                        .first()
                        .and_then(Atom::text)
                        .is_none_or(|base| base.trim() != name.trim())))
            .then(|| (slot, empty_skill_job(slot, name)))
        })
        .collect();
    let mut growtype = None;
    let mut stage = None;
    for section in &script.sections {
        if let Some(id) = section
            .name
            .strip_prefix("growtype ")
            .and_then(|s| s.parse::<usize>().ok())
        {
            growtype = id.checked_sub(1);
            stage = None;
            if names.is_empty()
                && let Some(slot) = growtype
            {
                jobs.entry(slot)
                    .or_insert_with(|| empty_skill_job(slot, ""));
            }
        }
        let Some(job) = growtype.and_then(|slot| jobs.get_mut(&slot)) else {
            continue;
        };
        match section.name.as_str() {
            "awakening name" => {
                let start = stage.map_or(0, |stage| stage + 1);
                for (i, atom) in script
                    .data(section)
                    .iter()
                    .enumerate()
                    .take(3usize.saturating_sub(start))
                {
                    let index = start + i;
                    let name = atom.text().and_then(display_job).map(str::to_owned);
                    if index == 0 || name != job.awakenings[0] {
                        job.awakenings[index] = name;
                    }
                }
            }
            "awakening 1" => stage = Some(0),
            "awakening 2" => stage = Some(1),
            "awakening 3" => stage = Some(2),
            s if s.starts_with("awakening ")
                && !matches!(
                    s,
                    "awakening skill" | "awakening name" | "awakening name translation"
                ) =>
            {
                stage = None;
            }
            "awakening skill" if stage.is_some() => {
                let grants = script
                    .data(section)
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .filter_map(|pair| {
                        let (id, rank) = (pair[0].int()?, pair[1].int()?);
                        (id >= 0 && rank > 0).then_some((id, rank))
                    });
                if let Some(stage) = stage {
                    job.grants[stage].extend(grants);
                }
            }
            _ => {}
        }
    }
    jobs.into_values().collect()
}

fn growtype_key(name: &str) -> String {
    let key = name
        .trim()
        .trim_matches(['[', ']'])
        .replace([' ', '_', '-'], "")
        .to_ascii_lowercase();
    match key.as_str() {
        "レインジャー" | "レンジャー" | "레인저" | "漫游枪手" | "遊俠" => {
            "ranger"
        }
        "ランチャー" | "런처" | "枪炮师" | "重炮手" => "launcher",
        "メカニック" | "메카닉" | "机械师" | "機械師" => "mechanic",
        "スピッドファイア" | "スピットファイア" | "스핏파이어" | "弹药专家" | "魔彈射手" => {
            "spitfire"
        }
        "ネンマスター" | "넨마스터" | "气功师" | "鬥氣師" => "nenmaster",
        "ストライカー" | "스트라이커" | "散打" | "武鬥" => "striker",
        "喧嘩屋" | "스트리트파이터" | "街霸" | "brawler" => "streetfighter",
        "グラップラー" | "그래플러" | "柔道家" => "grappler",
        "ウェポンマスタ" | "ウェポンマスター" | "웨펀마스터" | "剑魂" | "劍魂" => {
            "weaponmaster"
        }
        "ソウルブリンガー" | "소울브링어" | "鬼泣" | "噬魂者" => "soulbringer",
        "バーサーカー" | "버서커" | "狂战士" | "狂戰士" => "berserker",
        "阿修羅" | "阿修罗" | "아수라" => "asura",
        "ソードマスター" | "소드마스터" | "驭剑士" => "swordmaster",
        "ダークテンプラー" | "다크템플러" | "暗殿骑士" | "darktemplar" => {
            "darktempler"
        }
        "デーモンスレイヤー" | "데몬슬레이어" | "契魔者" => "demonslayer",
        "バガボンド" | "베가본드" | "流浪武士" | "vagabond" => "vegabond",
        "エレメンタルマスター" | "엘레멘탈마스터" | "元素师" | "元素使" => {
            "elementalmaster"
        }
        "サモナー" | "소환사" | "召唤师" | "召喚士" => "summoner",
        "バトルメイジ" | "배틀메이지" | "战斗法师" | "魔鬥士" => "battlemage",
        "魔道学者" | "마도학자" | "魔道學者" => "witch",
        "エレメンタルボマー" | "엘레멘탈바머" | "元素爆破师" | "元素爆破師" => {
            "elementalbomber"
        }
        "氷結師" | "빙결사" | "冰结师" | "冰結師" => "glacialmaster",
        "血法师" | "猩红法师" => "bloodmage",
        "逐风者" => "swiftmaster",
        "次元行者" => "dimensionwalker",
        "クルセイダー" | "크루세이더" | "圣骑士" | "聖騎士" | "光明骑士" => {
            "crusader"
        }
        "インファイター" | "인파이터" | "蓝拳圣使" | "藍拳聖使" | "蓝拳使者" => {
            "infighter"
        }
        "退魔士" | "퇴마사" | "驱魔师" | "驅魔師" => "exorcist",
        "アベンジャー" | "어벤저" | "复仇者" | "復仇者" | "惩戒者" => "avenger",
        "异端审判者" | "正义审判者" => "inquisitor",
        "巫女" => "miko",
        "诱魔者" | "除恶者" => "temptress",
        "ローグ" | "로그" | "刺客" | "暗行御史" | "暗星" => "rogue",
        "死霊術師" | "사령술사" | "死灵术士" | "死靈術士" | "黑夜术士" => {
            "necromancer"
        }
        "クノイチ" | "쿠노이치" | "忍者" => "kunoichi",
        "シャドーダンサー" | "섀도우댄서" | "影舞者" | "影武者" => {
            "shadowdancer"
        }
        "エルブンナイト" | "엘븐나이트" | "精灵骑士" => "elvenknight",
        "カオス" | "카오스" | "混沌魔灵" => "chaos",
        "帕拉丁" | "팔라딘" => "paladin",
        "龙骑士" | "드래곤나이트" => "dragonknight",
        "征战者" => "vanguard",
        "决战者" => "duelist",
        "狩猎者" => "dragonianlancer",
        "暗枪士" => "darklancer",
        "暗刃" => "hitman",
        "特工" => "agent",
        "战线佣兵" => "troubleshooter",
        "源能专家" => "specialist",
        "剑影" | "검귀" => "swordghost",
        "刃影" | "블레이드" => "blade",
        "合金战士" | "어썰트" => "assault",
        "小魔女" | "인챈트리스" => "enchantress",
        "缪斯" | "뮤즈" => "muse",
        "旅人" | "트래블러" => "traveler",
        "猎人" | "헌터" => "hunter",
        "妖护使" | "비질란테" => "vigilante",
        _ => &key,
    }
    .to_owned()
}

fn list_rank(suffix: &str) -> Option<i32> {
    match suffix {
        ".lst" => Some(0),
        _ if suffix
            .strip_prefix('.')
            .and_then(|s| s.strip_suffix(".lst").or_else(|| s.strip_prefix("lst.")))
            .is_some_and(|s| s.len() == 3 && s.bytes().all(|b| b.is_ascii_lowercase())) =>
        {
            Some(1)
        }
        _ => None,
    }
}

fn list_fallback_stem(stem: &str) -> Option<String> {
    let (dir, leaf) = stem.rsplit_once('/')?;
    if dir == "list" || leaf.is_empty() {
        return None;
    }
    Some(format!("list/{leaf}"))
}

fn matching_list_paths(source: &Source, list_kinds: &[(&str, &str)]) -> BTreeSet<String> {
    let fallbacks: Vec<String> = list_kinds
        .iter()
        .filter_map(|(stem, _)| list_fallback_stem(stem))
        .collect();
    let matches = |path: &str| {
        list_kinds
            .iter()
            .any(|(stem, _)| path.strip_prefix(stem).and_then(list_rank).is_some())
            || fallbacks.iter().any(|stem| {
                path.strip_prefix(stem.as_str())
                    .and_then(list_rank)
                    .is_some()
            })
    };
    match source {
        Source::Nkpi(arc) => arc
            .lst_paths()
            .iter()
            .filter(|p| matches(p.as_str()))
            .cloned()
            .collect(),
        Source::Protected(arc) => arc
            .lst_paths()
            .iter()
            .filter(|p| matches(p.as_str()))
            .cloned()
            .collect(),
        _ => source.matching_paths(matches).into_iter().collect(),
    }
}

fn read_indexed_entries_raw(
    source: &Source,
    paths: &BTreeSet<String>,
    raw_map: &FxHashMap<String, (Vec<u8>, Option<i32>)>,
    stem: &str,
    ext: &str,
    accepts_id: impl Fn(i32) -> bool,
    exists: impl Fn(&str) -> bool,
) -> Vec<Entry> {
    let dir = stem.rsplit_once('/').map_or("", |(dir, _)| dir);
    let mut lists: Vec<(i32, u8, &String)> = paths
        .range(stem.to_owned()..)
        .take_while(|p| p.starts_with(stem))
        .filter_map(|p| Some((list_rank(p.strip_prefix(stem)?)?, 0u8, p)))
        .collect();
    if let Some(fb) = list_fallback_stem(stem) {
        lists.extend(
            paths
                .range(fb.clone()..)
                .take_while(|p| p.starts_with(fb.as_str()))
                .filter_map(|p| Some((list_rank(p.strip_prefix(fb.as_str())?)?, 1u8, p))),
        );
    }
    lists.sort();
    let mut entries = BTreeMap::new();
    for (_, _, path) in lists {
        let Some((raw, nkpi_type)) = raw_map.get(path.as_str()) else {
            continue;
        };
        collect_list_entries_from_raw(
            source,
            path,
            raw,
            *nkpi_type,
            dir,
            ext,
            &accepts_id,
            &exists,
            &mut entries,
        );
    }
    entries.into_values().collect()
}

enum FastLstAtom {
    Int(i32),
    StrId(i32),
    Text(String),
    Other,
}

#[inline]
fn try_consume_list_pair(
    id: i32,
    raw: &str,
    dir: &str,
    ext: &str,
    accepts_id: &impl Fn(i32) -> bool,
    exists: &impl Fn(&str) -> bool,
    entries: &mut BTreeMap<i32, Entry>,
) -> bool {
    let bytes = raw.trim().trim_matches(['/', '\\']).as_bytes();
    let suffix = &bytes[bytes.len().saturating_sub(ext.len())..];
    if id < 0 || !suffix.eq_ignore_ascii_case(ext.as_bytes()) {
        return false;
    }
    if accepts_id(id) && !entries.contains_key(&id) {
        let path = normalize_rel_path(raw);
        let resolved = if exists(&path) {
            Some(path)
        } else {
            let joined = format!("{dir}/{path}");
            exists(&joined).then_some(joined)
        };
        if let Some(path) = resolved {
            entries.insert(
                id,
                Entry {
                    id: Some(id),
                    path,
                    listed: true,
                },
            );
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn step_fast_lst_atom(
    prev: &mut Option<FastLstAtom>,
    cur: FastLstAtom,
    resolve: &impl Fn(i32) -> String,
    dir: &str,
    ext: &str,
    accepts_id: &impl Fn(i32) -> bool,
    exists: &impl Fn(&str) -> bool,
    entries: &mut BTreeMap<i32, Entry>,
) {
    let Some(first) = prev.take() else {
        *prev = Some(cur);
        return;
    };
    let consumed = match (&first, &cur) {
        (FastLstAtom::Int(id), FastLstAtom::StrId(sid))
        | (FastLstAtom::StrId(sid), FastLstAtom::Int(id))
            if *id >= 0 =>
        {
            let text = resolve(*sid);
            try_consume_list_pair(*id, &text, dir, ext, accepts_id, exists, entries)
        }
        (FastLstAtom::Int(id), FastLstAtom::Text(text))
        | (FastLstAtom::Text(text), FastLstAtom::Int(id))
            if *id >= 0 =>
        {
            try_consume_list_pair(*id, text, dir, ext, accepts_id, exists, entries)
        }
        _ => false,
    };
    if !consumed {
        *prev = Some(cur);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_nkpi_binary_list_entries(
    raw: &[u8],
    resolve: impl Fn(i32) -> String,
    resolve_link: impl Fn(i32, &str) -> Option<String>,
    dir: &str,
    ext: &str,
    accepts_id: &impl Fn(i32) -> bool,
    exists: &impl Fn(&str) -> bool,
    entries: &mut BTreeMap<i32, Entry>,
) -> bool {
    use crate::core::archive::nkpi::decompiler::{combine_i64, split_token_stream};
    use crate::core::script::syntax::parse_string_link;

    let Some((_, tokens)) = split_token_stream(raw) else {
        return false;
    };
    let mut prev: Option<FastLstAtom> = None;
    let mut i = 0usize;
    while i < tokens.len() {
        let [op, b0, b1, b2, b3] = tokens[i];
        let n = i32::from_le_bytes([b0, b1, b2, b3]);
        let atom = if op == 9 && i + 1 < tokens.len() && tokens[i + 1][0] == 9 {
            let lo = i32::from_le_bytes(tokens[i + 1][1..5].try_into().unwrap());
            let v64 = combine_i64(n, lo);
            i += 2;
            i32::try_from(v64)
                .map(FastLstAtom::Int)
                .unwrap_or_else(|_| FastLstAtom::Text(v64.to_string()))
        } else {
            i += 1;
            match op {
                0 | 1 => FastLstAtom::Int(n),
                5..=7 => FastLstAtom::StrId(n),
                8 => {
                    let raw_s = resolve(n);
                    let resolved = parse_string_link(&raw_s)
                        .and_then(|(id, key)| resolve_link(id, key))
                        .map(|s| s.replace("\\n", "\n"));
                    FastLstAtom::Text(resolved.unwrap_or(raw_s))
                }
                10 => FastLstAtom::Text(format!("{{{}}}", resolve(n))),
                _ => FastLstAtom::Other,
            }
        };
        step_fast_lst_atom(
            &mut prev, atom, &resolve, dir, ext, accepts_id, exists, entries,
        );
    }
    true
}

fn collect_classic_binary_list_entries(
    pack: &crate::core::archive::classic::pack::ClassicPack,
    raw: &[u8],
    dir: &str,
    ext: &str,
    accepts_id: &impl Fn(i32) -> bool,
    exists: &impl Fn(&str) -> bool,
    entries: &mut BTreeMap<i32, Entry>,
) -> bool {
    // Verify exact byte-length framing up front so malformed streams return cleanly
    // (matching `Script::parse_with_type` which returns `None` if `offset != raw.len()`).
    let mut scan_off = 2usize;
    while let Some(token) = raw.get(scan_off..scan_off + 5) {
        if token.starts_with(&[11, 7]) && scan_off + 6 <= raw.len() {
            scan_off += 6;
        } else {
            scan_off += 5;
        }
    }
    if scan_off != raw.len() {
        return true;
    }

    let resolve = |n: i32| pack.strtable.get(n);
    let mut prev: Option<FastLstAtom> = None;
    let mut link_group: Option<i32> = None;
    let mut offset = 2usize;
    while let Some(token) = raw.get(offset..offset + 5) {
        if token.starts_with(&[11, 7]) && offset + 6 <= raw.len() {
            step_fast_lst_atom(
                &mut prev,
                FastLstAtom::Other,
                &resolve,
                dir,
                ext,
                accepts_id,
                exists,
                entries,
            );
            offset += 6;
            continue;
        }
        let n = i32::from_le_bytes([token[1], token[2], token[3], token[4]]);
        let atom = match token[0] {
            2 => FastLstAtom::Int(n),
            6..=8 => FastLstAtom::StrId(n),
            9 if raw.get(offset + 5) == Some(&10) => {
                link_group = Some(n);
                offset += 5;
                continue;
            }
            10 => {
                let key = pack.strtable.get(n);
                let text = link_group.take().map_or(key.clone(), |group| {
                    pack.strview.get_str_text(group, &key).replace("\\n", "\n")
                });
                FastLstAtom::Text(text)
            }
            _ => FastLstAtom::Other,
        };
        offset += 5;
        step_fast_lst_atom(
            &mut prev, atom, &resolve, dir, ext, accepts_id, exists, entries,
        );
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn collect_list_entries_from_raw(
    source: &Source,
    path: &str,
    raw: &[u8],
    known_nkpi_type: Option<i32>,
    dir: &str,
    ext: &str,
    accepts_id: &impl Fn(i32) -> bool,
    exists: &impl Fn(&str) -> bool,
    entries: &mut BTreeMap<i32, Entry>,
) {
    if raw.is_empty() {
        return;
    }
    let nkpi_type = known_nkpi_type.or_else(|| match source {
        Source::Nkpi(pack) => pack.find(path).map(|entry| entry.data_type),
        Source::Protected(pack) => pack.find(path).map(|rec| rec.data_type as i32),
        _ => None,
    });
    if matches!(source, Source::Nkpi(_) | Source::Protected(_)) && matches!(nkpi_type, Some(2 | 4))
    {
        return;
    }
    let has_magic = raw.starts_with(&[0xb0, 0xd0]);
    let handled = match source {
        Source::Classic(pack) if has_magic => {
            collect_classic_binary_list_entries(pack, raw, dir, ext, accepts_id, exists, entries)
        }
        Source::Nkpi(pack) if nkpi_type == Some(1) => collect_nkpi_binary_list_entries(
            raw,
            |n| pack.resolve_string(n),
            |id, key| pack.lookup_string_link(id, key),
            dir,
            ext,
            accepts_id,
            exists,
            entries,
        ),
        Source::Protected(pack)
            if nkpi_type == Some(1)
                || (nkpi_type != Some(3)
                    && (has_magic
                        || crate::core::archive::nkpi::decompiler::is_nkpi_script(raw))) =>
        {
            collect_nkpi_binary_list_entries(
                raw,
                |n| pack.resolve_string(n),
                |id, key| pack.lookup_string_link(id, key),
                dir,
                ext,
                accepts_id,
                exists,
                entries,
            )
        }
        _ => false,
    };
    if !handled && let Some(script) = Script::parse_with_type(source, path, raw, nkpi_type) {
        collect_list_entries(&script, dir, ext, accepts_id, exists, entries);
    }
}

fn collect_list_entries(
    script: &Script,
    dir: &str,
    ext: &str,
    accepts_id: &impl Fn(i32) -> bool,
    exists: &impl Fn(&str) -> bool,
    entries: &mut BTreeMap<i32, Entry>,
) {
    let mut atoms = script.atoms.iter().peekable();
    while let Some(first) = atoms.next() {
        let Some(second) = atoms.peek() else { break };
        let pair = [first, *second];
        let (id, raw) = match (&pair[0].value, &pair[1].value) {
            (Value::Int(n), Value::Text(s)) | (Value::Text(s), Value::Int(n)) => (*n, s),
            _ => continue,
        };
        if try_consume_list_pair(id, raw, dir, ext, accepts_id, exists, entries) {
            atoms.next();
        }
    }
}

fn read_indexed_entries(
    source: &Source,
    paths: &BTreeSet<String>,
    stem: &str,
    ext: &str,
    accepts_id: impl Fn(i32) -> bool,
    exists: impl Fn(&str) -> bool,
) -> Vec<Entry> {
    let dir = stem.rsplit_once('/').map_or("", |(dir, _)| dir);
    let mut lists: Vec<(i32, u8, &String)> = paths
        .range(stem.to_owned()..)
        .take_while(|p| p.starts_with(stem))
        .filter_map(|p| Some((list_rank(p.strip_prefix(stem)?)?, 0u8, p)))
        .collect();
    if let Some(fb) = list_fallback_stem(stem) {
        lists.extend(
            paths
                .range(fb.clone()..)
                .take_while(|p| p.starts_with(fb.as_str()))
                .filter_map(|p| Some((list_rank(p.strip_prefix(fb.as_str())?)?, 1u8, p))),
        );
    }
    lists.sort();
    let mut entries = BTreeMap::new();
    for (_, _, path) in lists {
        let raw = source.read_file(path);
        collect_list_entries_from_raw(
            source,
            path,
            &raw,
            None,
            dir,
            ext,
            &accepts_id,
            &exists,
            &mut entries,
        );
    }
    entries.into_values().collect()
}

#[cfg(all(test, feature = "gui"))]
mod tests {
    use std::sync::{RwLock, atomic::AtomicBool};

    use super::*;
    use crate::core::{
        archive::{
            classic::{ClassicPack, compiler::compile, tables::StringTable},
            crypto::CLASSIC_XOR_KEY,
        },
        text::TextEncoding,
    };

    #[test]
    fn indexed_item_filters_match_catalog_order_case_categories_and_refresh() {
        let path = "equipment/unit/weapon/test.equ";
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"index".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                (
                    "equipment/equipment.lst",
                    b"123\t`unit/weapon/test.equ`\n124\t`ring.equ`\n",
                ),
                (path, b"[name]\n`Bronze Sword`\n"),
                ("equipment/ring.equ", "[name]\n`铁环`\n".as_bytes()),
                ("stackable/stackable.lst", b"123\t`test.stk`\n"),
                ("stackable/test.stk", "[name]\n`Épée`\n".as_bytes()),
                ("stackable/loose.stk", b"[name]\n`Loose`\n"),
            ],
        ));
        let mut index = GameIndex::build(&source);
        for category in 0..=3 {
            for query in ["", "swo", "123", "12", "unit/", "test.", "铁", "é", "loose"] {
                let id = query.parse().ok();
                let expected = index
                    .items
                    .iter()
                    .enumerate()
                    .filter_map(|(i, entry)| {
                        let name = index.item_name(entry);
                        let hit = entry.path.contains(query)
                            || id.is_some() && entry.id == id
                            || name.contains(query)
                            || name.bytes().any(|b| b.is_ascii_uppercase())
                                && name.to_lowercase().contains(query);
                        (hit && (category == 0 || category == entry.item_category())).then_some(i)
                    })
                    .collect::<Vec<_>>();
                assert_eq!(
                    index
                        .matching_items(category, query, id)
                        .collect::<Vec<_>>(),
                    expected
                );
            }
        }
        assert_eq!(index.matching_items(0, "123", Some(123)).count(), 2);
        assert_eq!(
            index.matching_listing_items("é").next(),
            index.item_index(123)
        );
        assert_eq!(index.matching_listing_items("swo").count(), 0);
        assert_eq!(index.matching_listing_items("loose").count(), 0);
        source
            .replace_entry(path, b"[name]\n`Silver Axe`\n")
            .unwrap();
        assert!(index.refresh_entry(&source, path));
        assert_eq!(index.matching_items(1, "swo", None).count(), 0);
        assert_eq!(index.matching_items(1, "axe", None).count(), 1);
    }

    #[test]
    fn background_index_keeps_item_names_across_batches() {
        let mut table = StringTable::new(TextEncoding::UTF8);
        let item = compile(&mut table, "#PVF_File\n[name]\n`Item name`\n").unwrap();
        let strings = table.create_string_table();
        let paths: Vec<_> = (0..=ITEM_NAME_BATCH_SIZE)
            .map(|i| format!("stackable/{i:05}.stk"))
            .collect();
        let mut files: Vec<_> = paths
            .iter()
            .map(|path| (path.as_str(), item.as_slice()))
            .collect();
        files.push(("stringtable.bin", &strings));
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"game-data".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &files,
        ));
        let expected = GameIndex::build(&source);
        assert_eq!(expected.item_names_map().len(), paths.len());
        let actual = GameIndex::build_background(&RwLock::new(source), &AtomicBool::new(false));
        assert_eq!(actual.unwrap().item_names_map(), expected.item_names_map());
    }

    #[test]
    fn game_index_supports_list_dir_registries_and_knight_skill_lst() {
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"idx-110".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("equipment/equipment.lst.chi", b""),
                (
                    "list/equipment.lst",
                    b"10018\t`equipment/character/vest.equ`\n",
                ),
                ("equipment/character/vest.equ", b"[name]\n`Wool Vest`\n"),
                ("list/character.lst", b"10\t`character/knight/knight.chr`\n"),
                (
                    "character/knight/knight.chr",
                    b"[growtype name]\n`Knight`\n",
                ),
                ("skill/knight.lst", b"7\t`knight/shield.skl`\n"),
                ("skill/knight/shield.skl", b"[name]\n`Shield`\n"),
            ],
        ));
        let index = GameIndex::build(&source);
        assert_eq!(
            index.equipment(10018).map(|e| e.path.as_str()),
            Some("equipment/character/vest.equ")
        );
        let knight = index
            .skills
            .iter()
            .find(|g| g.job == "knight")
            .expect("knight skills");
        assert_eq!(knight.skills.len(), 1);
        assert_eq!(knight.skills[0].id, Some(7));
        assert_eq!(knight.skills[0].path, "skill/knight/shield.skl");
    }

    #[test]
    fn supports_110_sell_item_list_third_awakening_stage_major_caps_and_harmonized_growtypes() {
        let shop_text = "\
[NPC]
1
[type]
`[weapon shop]`
[sell info]
[tab]
`其他`
[category entry]
[id]
0
[sell item list]
[item]
0
[index]
3175
[/item]
[item]
1
[index]
3161
[/item]
[/sell item list]
[/category entry]
[/tab]
[tab]
`空栏`
[sell item list]
[/sell item list]
[/tab]
[/sell info]
";
        let archer_chr = "\
[growtype name]
`弓箭手`
`缪斯`
`旅人`
`//(后续确认)测试`
[growtype 2]
[awakening name]
`灵韵乐姬`
`时律之音`
`聆风·缪斯`
[awakening 1]
[awakening skill]
57 1
[/awakening skill]
[awakening 2]
[awakening skill]
61 1
[/awakening skill]
[awakening 3]
[awakening skill]
66 1
[/awakening skill]
";
        let archer_skl = "\
[name]
`人马座星云`
[required level]
100
[required level range]
5
[maximum level]
50
[growtype maximum level]
0 0 0 0 0 0
[awakening maximum level]
0 0 0 0 0 0 0 0 0 0 0 0 0 0 40 0 0 0
[/awakening maximum level]
";
        let atpriest_chr = "\
[growtype name]
`圣职者`
`光明骑士`
`正义审判者`
`驱魔师`
`除恶者`
";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"v110-gd".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("list/itemshop.lst", b"1\t`live/event/shop.shp`\n"),
                ("live/event/shop.shp", shop_text.as_bytes()),
                (
                    "list/character.lst",
                    b"14\t`character/atpriest/atpriest.chr`\n16\t`character/archer/archer.chr`\n",
                ),
                ("character/archer/archer.chr", archer_chr.as_bytes()),
                ("character/atpriest/atpriest.chr", atpriest_chr.as_bytes()),
                ("skill/archerskill.lst", b"33\t`archer/sagittarius.skl`\n"),
                ("skill/archer/sagittarius.skl", archer_skl.as_bytes()),
                ("skill/atpriestskill.lst", b"1\t`atpriest/base.skl`\n"),
                ("skill/atpriest/base.skl", b"[name]\n`Base`\n"),
            ],
        ));
        let index = GameIndex::build(&source);

        // 1. 110CN [sell item list] shop parsing
        let summary = index
            .shop_info
            .get("live/event/shop.shp")
            .expect("shop summary");
        assert_eq!(summary.goods, 2);
        let doc =
            super::super::Document::load(&source, "live/event/shop.shp", super::super::View::Shop)
                .expect("load 110 shop");
        let super::super::Detail::Shop(parsed_shop) = doc.detail else {
            panic!("expected shop detail");
        };
        assert_eq!(parsed_shop.tabs.len(), 2);
        assert_eq!(parsed_shop.tabs[0].category, Some(0));
        assert_eq!(parsed_shop.tabs[0].slots[0].0, 3175);
        assert_eq!(parsed_shop.tabs[0].slots[1].0, 3161);
        assert_eq!(parsed_shop.tabs[1].slots.len(), 0);

        // 2. 3rd awakening names, grants, // placeholder filtering, and stage-major caps
        let archer = index
            .skills
            .iter()
            .find(|g| g.job == "archer")
            .expect("archer group");
        let muse = archer.growtype(1).expect("muse");
        assert_eq!(muse.name, "缪斯");
        assert_eq!(muse.awakening_name(Awakening::Third), Some("聆风·缪斯"));
        assert!(muse.supports(Awakening::Third));
        assert_eq!(muse.granted_rank(Awakening::Third, 66), Some(1));
        assert_eq!(muse.granted_rank(Awakening::Second, 66), None);
        assert_eq!(archer.growtype(3).unwrap().name, "转职 #3");

        let skill_info = index
            .skill_info
            .get("skill/archer/sagittarius.skl")
            .expect("sagittarius");
        assert_eq!(
            skill_info
                .learning
                .limits(SkillContext {
                    growtype: Some(2),
                    awakening: Awakening::Second,
                })
                .cap,
            Some(0)
        );
        assert_eq!(
            skill_info
                .learning
                .limits(SkillContext {
                    growtype: Some(2),
                    awakening: Awakening::Third,
                })
                .cap,
            Some(40)
        );

        // 3. Female Priest harmonized "驱魔师" -> miko branch matching
        let atpriest = index
            .skills
            .iter()
            .find(|g| g.job == "atpriest")
            .expect("atpriest group");
        let miko_branch = SkillBranch {
            name: "miko".into(),
            key: "miko".into(),
            slot: None,
            nodes: Vec::new(),
        };
        assert_eq!(atpriest.branch_slot(&miko_branch), Some(3));
    }

    #[test]
    fn indexes_expire_item_lists_and_modern_contents_paths() {
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"expire".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("list/equipment.lst", b"100\t`ring.equ`\n"),
                ("equipment/ring.equ", b"[name]\n`Base Ring`\n"),
                (
                    "list/equipment_expire.lst",
                    b"50\t`title/octopus_hunter.equ`\n100\t`title/dup.equ`\n",
                ),
                (
                    "equipment/title/octopus_hunter.equ",
                    b"[name]\n`Octopus Hunter`\n",
                ),
                ("equipment/title/dup.equ", b"[name]\n`Dup`\n"),
                (
                    "list/equipment_avatar_expire.lst",
                    b"108551077\t`character/archer/avatar/108551077.equ`\n",
                ),
                (
                    "equipment/character/archer/avatar/108551077.equ",
                    b"[name]\n`Expire Avatar`\n",
                ),
                ("list/stackable.lst", b"200\t`potion.stk`\n"),
                ("stackable/potion.stk", b"[name]\n`Potion`\n"),
                ("list/stackable_expire.lst", b"7804\t`event/box.stk`\n"),
                ("stackable/event/box.stk", b"[name]\n`Event Box`\n"),
                ("contents/2024/event/item.stk", b"[name]\n`Unlisted`\n"),
                (
                    "contents/2022/dungeonandlife/itemshop/farmshop.shp",
                    b"[sell item list]\n200\n[/sell item list]\n",
                ),
                (
                    "character/archer/custom/vigilante_body.equ",
                    b"[name]\n`Dummy Body`\n",
                ),
            ],
        ));
        let index = GameIndex::build(&source);
        // Binary search on equipment() works across merged base + expire lists
        assert_eq!(
            index.equipment(50).map(|e| e.path.as_str()),
            Some("equipment/title/octopus_hunter.equ")
        );
        assert_eq!(
            index.equipment(100).map(|e| e.path.as_str()),
            Some("equipment/ring.equ")
        );
        assert_eq!(
            index.equipment(108551077).map(|e| e.path.as_str()),
            Some("equipment/character/archer/avatar/108551077.equ")
        );
        assert_eq!(
            index.item(7804).map(|e| e.path.as_str()),
            Some("stackable/event/box.stk")
        );
        // listed_items includes expire-only entries
        let listed = GameIndex::listed_items(&source, |id| matches!(id, 50 | 7804 | 108551077));
        assert_eq!(listed.len(), 3);
        // Unlisted contents/ items & shops are discovered; character/ custom body .equ is excluded
        assert!(
            index
                .item_index_by_path("contents/2024/event/item.stk")
                .is_some()
        );
        assert!(
            index
                .item_index_by_path("character/archer/custom/vigilante_body.equ")
                .is_none()
        );
        assert!(
            index
                .shop_info
                .contains_key("contents/2022/dungeonandlife/itemshop/farmshop.shp")
        );
    }

    #[test]
    fn contains_visual_path_matches_all_collections_in_o1() {
        let mut index = GameIndex::default();
        index.quests.push(Entry {
            id: Some(1),
            path: "n_quest/epic/q1.qst".into(),
            listed: true,
        });
        index.shops.push(Entry {
            id: None,
            path: "itemshop/seria.shp".into(),
            listed: true,
        });
        index.cash_shops.push(Entry {
            id: None,
            path: "cashshop/catalog.shp".into(),
            listed: true,
        });
        index.npcs.insert(10, "npc/seria.npc".into());
        index.drops.push("etc/worlddrop.etc".into());
        index.skills.push(SkillGroup {
            job: "swordman".into(),
            skills: vec![Entry {
                id: Some(1),
                path: "skill/swordman/slash.skl".into(),
                listed: true,
            }],
            trees: vec!["skill/swordman/tree.co".into()],
            inferred_growtypes: false,
            growtypes: Vec::new(),
        });
        index.rebuild_visual_path_hashes();

        for path in [
            "n_quest/epic/q1.qst",
            "itemshop/seria.shp",
            "cashshop/catalog.shp",
            "npc/seria.npc",
            "etc/worlddrop.etc",
            "skill/swordman/slash.skl",
            "skill/swordman/tree.co",
        ] {
            assert!(index.contains_visual_path(path), "expected true for {path}");
        }
        for missing in [
            "nonexistent/foo.qst",
            "nonexistent/foo.shp",
            "nonexistent/foo.npc",
            "nonexistent/foo.skl",
            "nonexistent/foo.co",
            "nonexistent/foo.etc",
        ] {
            assert!(
                !index.contains_visual_path(missing),
                "expected false for {missing}"
            );
        }
    }
}

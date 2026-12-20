// SPDX-License-Identifier: GPL-3.0-only
//! Unified `.lst` registry lookup, reference scanning, and lossless surgical editing
//! across Classic binary (`0xB0 0xD0`), plain-text (Classic / `DNF_SCRIPT_PACK` / Fixed),
//! and NKPI / Protected containers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex};

use crate::core::archive::classic::tables::{
    StringDelta, is_backup_lst_path, is_lst_file_path, is_non_file_index_lst, is_regional_lst_path,
};
use crate::core::archive::crypto::{normalize_archive_path, read_i32_le};
use crate::core::archive::nkpi::decompiler::{is_nkpi_script, split_token_stream};
use crate::core::archive::{DecompileMode, Rendered, Source};
use crate::core::catalog::{is_classic_script_magic, normalize_rel_path};
use crate::core::script::paths::looks_like_path;

/// Resolved `.lst` registration for a single archive entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LstCodeHit {
    pub code: i32,
    pub extra_codes: Vec<i32>,
    pub lst_path: String,
}

impl LstCodeHit {
    pub fn all_codes(&self) -> Vec<i32> {
        let mut out = Vec::with_capacity(1 + self.extra_codes.len());
        out.push(self.code);
        out.extend_from_slice(&self.extra_codes);
        out
    }

    pub fn formatted_codes(&self) -> String {
        if self.extra_codes.is_empty() {
            self.code.to_string()
        } else {
            self.all_codes()
                .into_iter()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        }
    }
}

/// One proposed modification to an entry inside a `.lst` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LstChangeKind {
    /// Update the relative path stored for `code` in-place.
    Rename {
        code: i32,
        old_rel: String,
        new_rel: String,
        resolved_old: String,
    },
    /// Target moved outside the `.lst`'s base directory, so relative registration cannot point to it.
    OutOfScope {
        code: i32,
        old_rel: String,
        new_path: String,
        resolved_old: String,
    },
    /// Remove the registration row for a deleted file.
    Remove {
        code: i32,
        old_rel: String,
        resolved_old: String,
    },
}

/// All planned synchronization changes for one `.lst` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LstSyncFile {
    pub lst_path: String,
    pub is_regional_or_backup: bool,
    pub editable: bool,
    pub edit_note: Option<String>,
    pub changes: Vec<LstChangeKind>,
}

/// Suggested `.lst` file, relative path, and unused numeric ID when creating or cloning a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LstRegistrationHint {
    pub lst_path: String,
    pub rel_path: String,
    pub suggested_code: i32,
}

/// Parsed entry from a `.lst` file with optional spans for lossless surgical patching.
#[derive(Clone, Debug)]
struct ParsedLstEntry {
    code: i32,
    raw_rel: String,
    resolved: String,
    /// Binary: byte range of the full 10-byte `(id, str)` pair.
    /// Text: UTF-8 byte range of the entry (single line or two-line pair) including trailing EOL.
    entry_span: Range<usize>,
    /// Binary: byte offset of the 4-byte `str_idx` inside the string token.
    /// Text: UTF-8 byte range of the path characters strictly inside `` `...` `` or `"..."`.
    path_span: Range<usize>,
    /// Whether the source text entry placed the path on a separate line after the numeric ID.
    multiline: bool,
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn list_dir_matches_target(lst_path: &str, target: &str) -> bool {
    if parent_dir(lst_path) != "list" {
        return false;
    }
    let fname = lst_path.rsplit('/').next().unwrap_or(lst_path);
    let stem = fname.split('.').next().unwrap_or("");
    if stem.is_empty() {
        return false;
    }
    let top = target.split('/').next().unwrap_or("");
    if stem == top
        || (stem == "quest" && top == "n_quest")
        || list_registry_domain_dirs(lst_path).contains(&top)
    {
        return true;
    }
    let ext = target.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "equ" => stem.starts_with("equipment"),
        "stk" => stem.starts_with("stackable"),
        "shp" => {
            stem == "itemshop"
                || stem.starts_with("itemshop_")
                || stem == "cashshop"
                || stem.starts_with("cashshop_")
        }
        "qst" => {
            stem == "quest"
                || stem == "n_quest"
                || stem.starts_with("quest_")
                || stem.starts_with("n_quest_")
        }
        "dgn" => stem.starts_with("dungeon"),
        "mob" => stem.starts_with("monster"),
        "npc" => stem == "npc" || stem.starts_with("npc_"),
        "obj" => stem == "passiveobject" || stem.starts_with("passiveobject_"),
        "aic" => {
            stem == "aicharacter"
                || stem.starts_with("aicharacter_")
                || stem.starts_with("apc")
                || stem == "debugchar"
        }
        "chr" => stem == "character" || stem.starts_with("character_") || stem == "eventcharacter",
        "skl" => stem == "skill" || stem.starts_with("skill_"),
        "etc" => stem == "etc" || stem.starts_with("etc_"),
        "str" => matches!(stem, "n_string" | "string" | "n_string_cnkr"),
        "twn" => stem == "town" || stem.starts_with("town_"),
        "rgn" => stem == "region" || stem.starts_with("region_"),
        "wdm" => stem.starts_with("worldmap"),
        "map" => stem == "map" || stem.starts_with("map_"),
        "cre" => stem == "creature" || stem.starts_with("creature_"),
        "apd" | "apn" => stem == "appendage" || stem.starts_with("appendage_"),
        "ora" => stem == "aura" || stem.starts_with("aura_"),
        "evt" => stem == "event" || stem.starts_with("event_"),
        "cmt" => stem == "cinematic",
        "emo" => stem == "chatemoticon",
        "skn" => stem == "skin",
        "msn" => stem == "mission",
        "exj" => stem == "expertjob",
        "co" => matches!(
            stem,
            "hardcoreguide"
                | "characterplayguide"
                | "characterplayguidealarm"
                | "satisfactionsurvey"
        ),
        _ => false,
    }
}

fn lst_priority(lst_path: &str) -> (u8, &str) {
    let dir = parent_dir(lst_path);
    let fname = lst_path.rsplit('/').next().unwrap_or(lst_path);
    let leaf = dir.rsplit('/').next().unwrap_or(dir);
    let is_canonical = (!leaf.is_empty() && fname == format!("{leaf}.lst"))
        || (dir == "n_quest" && fname == "quest.lst")
        || (dir == "list"
            && lst_path.ends_with(".lst")
            && !is_regional_lst_path(lst_path)
            && !is_backup_lst_path(lst_path));
    let rank = if is_canonical {
        0
    } else if is_backup_lst_path(lst_path) {
        3
    } else if is_regional_lst_path(lst_path) {
        2
    } else {
        1
    };
    (rank, lst_path)
}

/// Maps centralized `list/<stem>.lst` registries to their canonical domain directories so
/// domain-relative entries (e.g. `title/foo.equ` inside `list/equipment_expire.lst`) resolve.
pub(crate) fn list_registry_domain_dirs(lst_path_lower: &str) -> &'static [&'static str] {
    let Some(file_name) = lst_path_lower.strip_prefix("list/") else {
        return &[];
    };
    if file_name.contains('/') {
        return &[];
    }
    let stem = file_name
        .split_once(".lst")
        .map_or(file_name, |(s, _)| s)
        .trim_end_matches(|c: char| c.is_ascii_digit());
    if stem == "equipment" || stem.starts_with("equipment_") || stem.starts_with("equipment.") {
        &["equipment"]
    } else if stem == "stackable"
        || stem.starts_with("stackable_")
        || stem.starts_with("stackable.")
    {
        &["stackable"]
    } else if stem == "n_quest"
        || stem == "quest"
        || stem.starts_with("quest_")
        || stem.starts_with("n_quest_")
    {
        &["n_quest", "quest"]
    } else if stem == "monster" || stem.starts_with("monster_") {
        &["monster"]
    } else if stem == "aicharacter" || stem.starts_with("aicharacter_") || stem.starts_with("apc") {
        &["aicharacter"]
    } else if stem == "skill" || stem.starts_with("skill_") {
        &["skill"]
    } else if stem == "dungeon" || stem.starts_with("dungeon_") {
        &["dungeon"]
    } else if stem == "itemshop" || stem.starts_with("itemshop_") {
        &["itemshop"]
    } else if stem == "cashshop" || stem.starts_with("cashshop_") {
        &["cashshop"]
    } else if stem == "creature" || stem.starts_with("creature_") {
        &["creature"]
    } else if stem == "etc" || stem.starts_with("etc_") {
        &["etc"]
    } else {
        &[]
    }
}

fn list_registry_rel_for_entry<'a>(
    lst_path: &str,
    existing_raw_rel: &str,
    new_full: &'a str,
) -> &'a str {
    let existing_norm = normalize_rel_path(existing_raw_rel);
    for domain in list_registry_domain_dirs(lst_path) {
        let already_prefixed = existing_norm
            .strip_prefix(domain)
            .is_some_and(|rest| rest.starts_with('/'));
        if !already_prefixed
            && let Some(stripped) = new_full
                .strip_prefix(domain)
                .and_then(|rest| rest.strip_prefix('/'))
        {
            return stripped;
        }
    }
    new_full
}

fn list_registry_rel_for_new<'a>(
    lst_path: &str,
    existing: &[ParsedLstEntry],
    new_full: &'a str,
) -> &'a str {
    if existing.is_empty() {
        return new_full;
    }
    for domain in list_registry_domain_dirs(lst_path) {
        let Some(stripped) = new_full
            .strip_prefix(domain)
            .and_then(|rest| rest.strip_prefix('/'))
        else {
            continue;
        };
        let mut domain_rel_count = 0usize;
        let mut root_rel_count = 0usize;
        for entry in existing {
            let norm = normalize_rel_path(&entry.raw_rel);
            if norm
                .strip_prefix(domain)
                .is_some_and(|rest| rest.starts_with('/'))
            {
                root_rel_count += 1;
            } else if entry
                .resolved
                .strip_prefix(domain)
                .is_some_and(|rest| rest.starts_with('/'))
            {
                domain_rel_count += 1;
            }
        }
        if domain_rel_count > root_rel_count {
            return stripped;
        }
    }
    new_full
}

fn resolve_entry_path(
    lst_path: &str,
    lst_dir: &str,
    raw_rel: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    let norm_rel = normalize_rel_path(raw_rel);
    if norm_rel.is_empty() {
        return None;
    }
    if lst_dir.is_empty() {
        return Some(norm_rel);
    }
    if lst_dir == "list" {
        if exists(&norm_rel) {
            return Some(norm_rel);
        }
        for domain in list_registry_domain_dirs(lst_path) {
            let domain_joined = format!("{domain}/{norm_rel}");
            if exists(&domain_joined) {
                return Some(domain_joined);
            }
        }
        let joined = format!("{lst_dir}/{norm_rel}");
        if exists(&joined) {
            return Some(joined);
        }
        return Some(norm_rel);
    }
    let joined = format!("{lst_dir}/{norm_rel}");
    if exists(&joined) {
        return Some(joined);
    }
    let mut ancestor = lst_dir;
    while let Some((parent, _)) = ancestor.rsplit_once('/') {
        if parent.is_empty() {
            break;
        }
        let anc_joined = format!("{parent}/{norm_rel}");
        if exists(&anc_joined) {
            return Some(anc_joined);
        }
        ancestor = parent;
    }
    if exists(&norm_rel) {
        return Some(norm_rel);
    }
    if let Some((_, leaf_dir)) = lst_dir.rsplit_once('/')
        && !leaf_dir.is_empty()
    {
        let leaf_joined = format!("{leaf_dir}/{norm_rel}");
        if exists(&leaf_joined) {
            return Some(leaf_joined);
        }
    }
    Some(joined)
}

/// Lazy per-directory `.lst` index cached on non-Classic archives (`Legacy`, `Nkpi`, `Protected`).
/// Directory discovery uses only in-memory paths (< 1 ms); individual `.lst` payloads are parsed
/// on demand only for the queried target's ancestor directories or matching `list/*.lst` registry.
#[derive(Default)]
pub(crate) struct LstLookupIndex {
    pub(crate) lst_paths: Vec<String>,
    primary_by_dir: HashMap<String, Vec<String>>,
    parsed_dirs: Mutex<HashMap<String, Arc<HashMap<String, LstCodeHit>>>>,
    parsed_files: Mutex<HashMap<String, Arc<HashMap<String, LstCodeHit>>>>,
}

fn collect_ordered_lst_paths(source: &Source) -> Vec<String> {
    let mut lsts: Vec<String> = match source {
        Source::Nkpi(arc) => arc
            .lst_paths()
            .iter()
            .filter(|p| is_lst_file_path(p) && !is_non_file_index_lst(p))
            .cloned()
            .collect(),
        Source::Protected(arc) => arc
            .lst_paths()
            .iter()
            .filter(|p| is_lst_file_path(p) && !is_non_file_index_lst(p))
            .cloned()
            .collect(),
        _ => {
            let mut out = Vec::new();
            source.for_each_path(|p| {
                if is_lst_file_path(p) && !is_non_file_index_lst(p) {
                    out.push(p.to_owned());
                }
            });
            out
        }
    };
    lsts.sort_by(|a, b| {
        let da = parent_dir(a);
        let db = parent_dir(b);
        let depth_a = if da.is_empty() {
            0
        } else {
            da.matches('/').count() + 1
        };
        let depth_b = if db.is_empty() {
            0
        } else {
            db.matches('/').count() + 1
        };
        depth_b
            .cmp(&depth_a)
            .then_with(|| da.cmp(db))
            .then_with(|| lst_priority(a).cmp(&lst_priority(b)))
    });
    lsts.dedup();
    lsts
}

fn build_lst_lookup_index(source: &Source) -> LstLookupIndex {
    let lst_paths = collect_ordered_lst_paths(source);
    let mut primary_by_dir: HashMap<String, Vec<String>> = HashMap::new();
    for lst_path in &lst_paths {
        // Only canonical/secondary `.lst` populate primary ID lookups (skip `.lst.chi`/etc. overlays).
        if !lst_path.ends_with(".lst") {
            continue;
        }
        primary_by_dir
            .entry(parent_dir(lst_path).to_owned())
            .or_default()
            .push(lst_path.clone());
    }
    LstLookupIndex {
        lst_paths,
        primary_by_dir,
        parsed_dirs: Mutex::new(HashMap::new()),
        parsed_files: Mutex::new(HashMap::new()),
    }
}

fn solid_chunk_order(source: &Source, lst_path: &str) -> usize {
    match source {
        Source::Nkpi(arc) => arc.find(lst_path).map_or(usize::MAX, |e| e.chunk_index),
        Source::Protected(arc) => arc
            .find(lst_path)
            .map_or(usize::MAX, |r| r.group_index as usize),
        _ => 0,
    }
}

impl LstLookupIndex {
    fn dir_map(&self, source: &Source, dir: &str) -> Option<Arc<HashMap<String, LstCodeHit>>> {
        let lsts = self.primary_by_dir.get(dir)?;
        {
            let guard = self.parsed_dirs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.get(dir) {
                return Some(Arc::clone(cached));
            }
        }
        // Read solid-container `.lst` files grouped by chunk/group index to avoid thrashing the
        // decompressed chunk cache, then merge in canonical priority order.
        let mut read_order: Vec<usize> = (0..lsts.len()).collect();
        if matches!(source, Source::Nkpi(_) | Source::Protected(_)) && lsts.len() > 1 {
            read_order.sort_by_key(|&i| solid_chunk_order(source, &lsts[i]));
        }
        let mut parsed_list: Vec<Option<ParsedLst>> = (0..lsts.len()).map(|_| None).collect();
        for i in read_order {
            parsed_list[i] = parse_lst_file(source, &lsts[i]);
        }

        let mut by_target: HashMap<String, LstCodeHit> = HashMap::new();
        for (lst_path, parsed_opt) in lsts.iter().zip(parsed_list) {
            let Some(parsed) = parsed_opt else {
                continue;
            };
            let entries = parsed.entries();
            if entries.is_empty() {
                continue;
            }
            for entry in entries {
                use std::collections::hash_map::Entry;
                match by_target.entry(entry.resolved.clone()) {
                    Entry::Vacant(v) => {
                        v.insert(LstCodeHit {
                            code: entry.code,
                            extra_codes: Vec::new(),
                            lst_path: lst_path.clone(),
                        });
                    }
                    Entry::Occupied(mut o) => {
                        let hit = o.get_mut();
                        if hit.lst_path == *lst_path
                            && hit.code != entry.code
                            && !hit.extra_codes.contains(&entry.code)
                        {
                            hit.extra_codes.push(entry.code);
                        }
                    }
                }
            }
        }
        let map = Arc::new(by_target);
        let mut guard = self.parsed_dirs.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(dir.to_owned(), Arc::clone(&map));
        Some(map)
    }

    fn file_map(
        &self,
        source: &Source,
        lst_path: &str,
    ) -> Option<Arc<HashMap<String, LstCodeHit>>> {
        {
            let guard = self.parsed_files.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.get(lst_path) {
                return Some(Arc::clone(cached));
            }
        }
        let parsed = parse_lst_file(source, lst_path)?;
        let mut by_target: HashMap<String, LstCodeHit> = HashMap::new();
        for entry in parsed.entries() {
            use std::collections::hash_map::Entry;
            match by_target.entry(entry.resolved.clone()) {
                Entry::Vacant(v) => {
                    v.insert(LstCodeHit {
                        code: entry.code,
                        extra_codes: Vec::new(),
                        lst_path: lst_path.to_owned(),
                    });
                }
                Entry::Occupied(mut o) => {
                    let hit = o.get_mut();
                    if hit.code != entry.code && !hit.extra_codes.contains(&entry.code) {
                        hit.extra_codes.push(entry.code);
                    }
                }
            }
        }
        let map = Arc::new(by_target);
        let mut guard = self.parsed_files.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(lst_path.to_owned(), Arc::clone(&map));
        Some(map)
    }
}

fn non_classic_lst_index(source: &Source) -> Option<&LstLookupIndex> {
    match source {
        Source::Legacy(arc) => Some(arc.lst_cache.get_or_init(|| build_lst_lookup_index(source))),
        Source::Nkpi(arc) => Some(arc.lst_cache.get_or_init(|| build_lst_lookup_index(source))),
        Source::Protected(arc) => {
            Some(arc.lst_cache.get_or_init(|| build_lst_lookup_index(source)))
        }
        Source::Classic(_) | Source::Npk(_) => None,
    }
}

/// Collects `.lst` files in all ancestor directories of `target_paths`, ordered by directory depth
/// (deepest first) and canonical priority.
fn candidate_lst_paths_for_targets(source: &Source, targets: &[&str]) -> Vec<String> {
    let mut dirs: HashSet<&str> = HashSet::new();
    let mut include_root = false;
    for &target in targets {
        if target.ends_with(".str") {
            include_root = true;
        }
        let mut dir = parent_dir(target);
        while !dir.is_empty() {
            if !dirs.insert(dir) {
                break;
            }
            dir = parent_dir(dir);
        }
    }
    if dirs.is_empty() && !include_root {
        return Vec::new();
    }

    let mut by_dir: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let all_lsts: &[String] = match source {
        Source::Classic(pack) => &pack.list_table.all_lst_paths,
        Source::Npk(_) => &[],
        _ => non_classic_lst_index(source).map_or(&[], |idx| idx.lst_paths.as_slice()),
    };
    for p in all_lsts {
        if is_non_file_index_lst(p) {
            continue;
        }
        let d = parent_dir(p);
        if (d.is_empty() && include_root)
            || (!d.is_empty() && dirs.contains(d))
            || (d == "list" && targets.iter().any(|t| list_dir_matches_target(p, t)))
        {
            by_dir.entry(d.to_owned()).or_default().push(p.clone());
        }
    }

    // Order deepest directories first, and canonical `.lst` before secondary/regional/backup.
    let mut dir_list: Vec<(usize, String, Vec<String>)> = by_dir
        .into_iter()
        .map(|(d, mut files)| {
            files.sort_by(|a, b| lst_priority(a).cmp(&lst_priority(b)));
            files.dedup();
            let depth = if d.is_empty() {
                0
            } else {
                d.matches('/').count() + 1
            };
            (depth, d, files)
        })
        .collect();
    dir_list.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    dir_list
        .into_iter()
        .flat_map(|(_, _, files)| files)
        .collect()
}

fn parse_classic_binary_lst(
    raw: &[u8],
    lst_path: &str,
    lst_dir: &str,
    resolve_str: impl Fn(i32) -> Option<String>,
    exists: impl Fn(&str) -> bool,
) -> Vec<ParsedLstEntry> {
    let mut out = Vec::new();
    if raw.len() < 12 || !is_classic_script_magic(raw) {
        return out;
    }
    let mut i = 2usize;
    while i + 5 <= raw.len() {
        if raw[i] == 11 && i + 6 <= raw.len() && raw[i + 1] == 7 {
            i += 6;
            continue;
        }
        if i + 10 <= raw.len() && raw[i] == 2 && matches!(raw[i + 5], 6..=8) {
            let code = read_i32_le(raw, i + 1);
            let str_idx = read_i32_le(raw, i + 6);
            if let Some(raw_rel) = resolve_str(str_idx)
                && let Some(resolved) = resolve_entry_path(lst_path, lst_dir, &raw_rel, &exists)
            {
                out.push(ParsedLstEntry {
                    code,
                    raw_rel,
                    resolved,
                    entry_span: i..i + 10,
                    path_span: (i + 6)..(i + 10),
                    multiline: false,
                });
            }
            i += 10;
            continue;
        }
        i += 5;
    }
    out
}

fn parse_nkpi_binary_lst(
    raw: &[u8],
    lst_path: &str,
    lst_dir: &str,
    resolve_str: impl Fn(i32) -> String,
    exists: impl Fn(&str) -> bool,
) -> Vec<ParsedLstEntry> {
    let mut out = Vec::new();
    let Some((has_magic, tokens)) = split_token_stream(raw) else {
        return out;
    };
    let base = if has_magic { 2 } else { 0 };
    let mut i = 0usize;
    while i + 1 < tokens.len() {
        let [op0, b0 @ ..] = tokens[i];
        let [op1, b1 @ ..] = tokens[i + 1];
        if matches!(op0, 0 | 1) && matches!(op1, 5..=8) {
            let code = i32::from_le_bytes(b0);
            let str_idx = i32::from_le_bytes(b1);
            let raw_rel = resolve_str(str_idx);
            if let Some(resolved) = resolve_entry_path(lst_path, lst_dir, &raw_rel, &exists) {
                let start = base + i * 5;
                out.push(ParsedLstEntry {
                    code,
                    raw_rel,
                    resolved,
                    entry_span: start..start + 10,
                    path_span: (start + 6)..(start + 10),
                    multiline: false,
                });
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    out
}

enum LineToken<'a> {
    Int(i32, Range<usize>),
    Path {
        raw: &'a str,
        token_span: Range<usize>,
        inner_span: Range<usize>,
    },
}

/// Tokenizes one `.lst` code line (before `//`) into numeric IDs and path literals
/// supporting backticks `` `...` ``, double quotes `"..."`, single quotes `'...'`, and unquoted paths.
fn scan_text_lst_line_tokens(line: &str) -> Vec<LineToken<'_>> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();
    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            break;
        }
        let b = bytes[i];
        if matches!(b, b'`' | b'"' | b'\'') {
            let start = i;
            if let Some(rel) = bytes[i + 1..].iter().position(|&c| c == b) {
                let close = i + 1 + rel;
                let end = close + 1;
                tokens.push(LineToken::Path {
                    raw: &line[start + 1..close],
                    token_span: start..end,
                    inner_span: (start + 1)..close,
                });
                i = end;
                continue;
            }
            break;
        }
        let start = i;
        while i < len && !bytes[i].is_ascii_whitespace() {
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
                break;
            }
            if matches!(bytes[i], b'`' | b'"' | b'\'') {
                break;
            }
            i += 1;
        }
        if i == start {
            i += 1;
            continue;
        }
        let word = &line[start..i];
        if word.starts_with('#') {
            break;
        }
        if let Ok(id) = word.parse::<i32>() {
            tokens.push(LineToken::Int(id, start..i));
        } else if looks_like_path(word) {
            tokens.push(LineToken::Path {
                raw: word,
                token_span: start..i,
                inner_span: start..i,
            });
        }
    }
    tokens
}

fn expand_inline_span(line: &str, span: Range<usize>) -> Range<usize> {
    let bytes = line.as_bytes();
    let mut start = span.start.min(bytes.len());
    let mut end = span.end.min(bytes.len());
    let mut left = start;
    while left > 0 && matches!(bytes[left - 1], b' ' | b'\t') {
        left -= 1;
    }
    if left < start && left > 0 {
        start = left;
    } else {
        while end < bytes.len() && matches!(bytes[end], b' ' | b'\t') {
            end += 1;
        }
    }
    start..end
}

/// Parses plain-text `.lst` entries while recording exact byte ranges for surgical edits.
/// Supports `id path`, `path id`, two-line `id\npath`, inline multi-pair lines, and
/// backtick / double-quoted / single-quoted / unquoted path forms.
fn parse_text_lst_entries(
    text: &str,
    lst_path: &str,
    lst_dir: &str,
    exists: impl Fn(&str) -> bool,
) -> Vec<ParsedLstEntry> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut pending_id: Option<(i32, usize)> = None;

    while pos < bytes.len() {
        let line_start = pos;
        let mut line_content_end = pos;
        while line_content_end < bytes.len()
            && bytes[line_content_end] != b'\n'
            && bytes[line_content_end] != b'\r'
        {
            line_content_end += 1;
        }
        let mut line_end = line_content_end;
        if bytes.get(line_end) == Some(&b'\r') {
            line_end += 1;
        }
        if bytes.get(line_end) == Some(&b'\n') {
            line_end += 1;
        }
        pos = line_end;

        let line = &text[line_start..line_content_end];
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }

        let tokens = scan_text_lst_line_tokens(line);
        if tokens.is_empty() {
            pending_id = None;
            continue;
        }

        // First collect all `(code, raw_rel, inner_rel_span, pair_rel_span, multiline_start)` on this line.
        type LinePair<'a> = (i32, &'a str, Range<usize>, Range<usize>, Option<usize>);
        let mut line_pairs: Vec<LinePair<'_>> = Vec::new();
        let mut ti = 0usize;
        while ti < tokens.len() {
            match (&tokens[ti], tokens.get(ti + 1)) {
                (
                    LineToken::Int(id, id_span),
                    Some(LineToken::Path {
                        raw,
                        token_span,
                        inner_span,
                    }),
                ) => {
                    pending_id = None;
                    let pair_span =
                        id_span.start.min(token_span.start)..id_span.end.max(token_span.end);
                    line_pairs.push((*id, raw, inner_span.clone(), pair_span, None));
                    ti += 2;
                }
                (
                    LineToken::Path {
                        raw,
                        token_span,
                        inner_span,
                    },
                    Some(LineToken::Int(id, id_span)),
                ) => {
                    pending_id = None;
                    let pair_span =
                        id_span.start.min(token_span.start)..id_span.end.max(token_span.end);
                    line_pairs.push((*id, raw, inner_span.clone(), pair_span, None));
                    ti += 2;
                }
                (
                    LineToken::Path {
                        raw,
                        token_span,
                        inner_span,
                    },
                    _,
                ) => {
                    if let Some((id, id_line_start)) = pending_id.take() {
                        line_pairs.push((
                            id,
                            raw,
                            inner_span.clone(),
                            token_span.clone(),
                            Some(id_line_start),
                        ));
                    }
                    ti += 1;
                }
                (LineToken::Int(id, _), None) if tokens.len() == 1 => {
                    pending_id = Some((*id, line_start));
                    ti += 1;
                }
                _ => {
                    pending_id = None;
                    ti += 1;
                }
            }
        }

        let shared_line = line_pairs.len() > 1;
        for (code, raw_rel, inner_span, pair_span, multi_start) in line_pairs {
            let Some(resolved) = resolve_entry_path(lst_path, lst_dir, raw_rel, &exists) else {
                continue;
            };
            let (entry_span, multiline) = if let Some(id_line_start) = multi_start {
                (id_line_start..line_end, true)
            } else if shared_line {
                let exp = expand_inline_span(line, pair_span);
                ((line_start + exp.start)..(line_start + exp.end), false)
            } else {
                (line_start..line_end, false)
            };
            out.push(ParsedLstEntry {
                code,
                raw_rel: raw_rel.to_owned(),
                resolved,
                entry_span,
                path_span: (line_start + inner_span.start)..(line_start + inner_span.end),
                multiline,
            });
        }
    }
    out
}

enum ParsedLst {
    ClassicBinary {
        raw: Vec<u8>,
        entries: Vec<ParsedLstEntry>,
    },
    NkpiBinary {
        entries: Vec<ParsedLstEntry>,
    },
    PlainText {
        raw: Vec<u8>,
        text: String,
        lossless: bool,
        entries: Vec<ParsedLstEntry>,
    },
}

impl ParsedLst {
    fn entries(&self) -> &[ParsedLstEntry] {
        match self {
            Self::ClassicBinary { entries, .. }
            | Self::NkpiBinary { entries }
            | Self::PlainText { entries, .. } => entries,
        }
    }
}

fn parse_lst_file(source: &Source, lst_path: &str) -> Option<ParsedLst> {
    let raw = source.read_file(lst_path);
    if raw.is_empty() {
        return None;
    }
    let lst_dir = parent_dir(lst_path);
    let exists = |p: &str| {
        source.entry_size(p).is_some()
            || (!p.starts_with('/') && source.entry_size(&format!("/{p}")).is_some())
    };

    match source {
        Source::Classic(pack) if is_classic_script_magic(&raw) => {
            let entries = parse_classic_binary_lst(
                &raw,
                lst_path,
                lst_dir,
                |idx| pack.strtable.get_str(idx).map(str::to_owned),
                exists,
            );
            Some(ParsedLst::ClassicBinary { raw, entries })
        }
        Source::Nkpi(arc)
            if arc.find(lst_path).is_some_and(|e| e.data_type == 1) || is_nkpi_script(&raw) =>
        {
            let entries = parse_nkpi_binary_lst(
                &raw,
                lst_path,
                lst_dir,
                |idx| arc.resolve_string(idx),
                exists,
            );
            Some(ParsedLst::NkpiBinary { entries })
        }
        Source::Protected(arc)
            if arc.find(lst_path).is_some_and(|r| r.data_type == 1) || is_nkpi_script(&raw) =>
        {
            let entries = parse_nkpi_binary_lst(
                &raw,
                lst_path,
                lst_dir,
                |idx| arc.resolve_string(idx),
                exists,
            );
            Some(ParsedLst::NkpiBinary { entries })
        }
        Source::Npk(_) => None,
        _ => {
            let rendered = source.render_bytes(lst_path, &raw, DecompileMode::Compatible, false);
            let Rendered::Text { text, lossless, .. } = rendered else {
                return None;
            };
            let entries = parse_text_lst_entries(&text, lst_path, lst_dir, exists);
            Some(ParsedLst::PlainText {
                raw,
                text,
                lossless,
                entries,
            })
        }
    }
}

/// Looks only at the canonical registry locations for a category.
fn scoped_registry_paths(category: &str) -> [Option<String>; 3] {
    let key = normalize_rel_path(category);
    if key.is_empty() {
        return [None, None, None];
    }
    if is_lst_file_path(&key) {
        return [Some(key), None, None];
    }
    let leaf = key.rsplit('/').next().unwrap_or(&key);
    [
        format!("{key}/{leaf}.lst"),
        format!("list/{key}.lst"),
        format!("{key}.lst"),
    ]
    .map(Some)
}

pub(crate) fn lookup_scoped_code(
    source: &Source,
    category: &str,
    code: i32,
) -> Vec<(String, String)> {
    let mut hits = Vec::new();
    for registry in scoped_registry_paths(category).into_iter().flatten() {
        let Some(parsed) = parse_lst_file(source, &registry) else {
            continue;
        };
        hits.extend(
            parsed
                .entries()
                .iter()
                .filter(|entry| entry.code == code)
                .map(|entry| (registry.clone(), entry.resolved.clone())),
        );
    }
    hits.sort_unstable();
    hits.dedup();
    hits
}

pub(crate) fn suggest_scoped_code(
    source: &Source,
    category: &str,
    min_code: Option<i32>,
) -> Option<i32> {
    let mut used = HashSet::new();
    let mut max_used = None;
    for registry in scoped_registry_paths(category).into_iter().flatten() {
        if source.entry_size(&registry).is_none() {
            continue;
        }
        let parsed = parse_lst_file(source, &registry)?;
        let entries = parsed.entries();
        if entries.is_empty() {
            return None;
        }
        if min_code.is_some() {
            used.extend(entries.iter().map(|entry| entry.code));
        } else {
            max_used = max_used.max(entries.iter().map(|entry| entry.code).max());
        }
    }
    let Some(mut id) = min_code else {
        return max_used?.checked_add(1);
    };
    if used.is_empty() {
        return None;
    }
    while used.contains(&id) {
        id = id.checked_add(1)?;
    }
    Some(id)
}

/// Looks up the `.lst` numeric ID (and any duplicate IDs in the same `.lst`) for `path_lower`
/// across ALL supported archive formats.
pub fn lookup_lst_code(source: &Source, path_lower: &str) -> Option<LstCodeHit> {
    let key = normalize_archive_path(path_lower);
    if key.is_empty() || matches!(source, Source::Npk(_)) {
        return None;
    }
    if let Source::Classic(pack) = source {
        if let Some((code, extra_codes, lst_path)) = pack.list_table.get_codes_with_lst_by_key(&key)
        {
            return Some(LstCodeHit {
                code,
                extra_codes,
                lst_path: lst_path.to_owned(),
            });
        }
        // Fall back to parsing candidate `.lst` files for meta `.lst`/`.str` targets (skipped by
        // `ListFileTable`) or plain-text `.lst` files inside a Classic PVF.
        let want_meta_lst = key.ends_with(".lst");
        let allow_binary_scan = want_meta_lst || key.ends_with(".str");
        for lst_path in candidate_lst_paths_for_targets(source, &[&key]) {
            if lst_path == key {
                continue;
            }
            if !allow_binary_scan
                && parent_dir(&lst_path) != "list"
                && pack
                    .file_data_by_path(&lst_path)
                    .is_some_and(|d| is_classic_script_magic(&d))
            {
                continue;
            }
            let Some(parsed) = parse_lst_file(source, &lst_path) else {
                continue;
            };
            let entries = parsed.entries();
            if entries.is_empty() {
                continue;
            }
            let all_lst_targets = entries.iter().all(|e| e.resolved.ends_with(".lst"));
            if all_lst_targets && !want_meta_lst {
                continue;
            }
            let mut codes = Vec::new();
            for e in entries {
                if e.resolved == key && !codes.contains(&e.code) {
                    codes.push(e.code);
                }
            }
            if let Some((&first, rest)) = codes.split_first() {
                return Some(LstCodeHit {
                    code: first,
                    extra_codes: rest.to_vec(),
                    lst_path,
                });
            }
        }
        return None;
    }

    let idx = non_classic_lst_index(source)?;
    let mut dir = parent_dir(&key);
    loop {
        if !dir.is_empty()
            && let Some(map) = idx.dir_map(source, dir)
            && let Some(hit) = map.get(&key)
        {
            return Some(hit.clone());
        }
        if dir.is_empty() {
            break;
        }
        dir = parent_dir(dir);
    }
    if let Some(list_files) = idx.primary_by_dir.get("list") {
        for lst_path in list_files {
            if list_dir_matches_target(lst_path, &key)
                && let Some(map) = idx.file_map(source, lst_path)
                && let Some(hit) = map.get(&key)
            {
                return Some(hit.clone());
            }
        }
    }
    if key.ends_with(".str")
        && let Some(map) = idx.dir_map(source, "")
        && let Some(hit) = map.get(&key)
    {
        return Some(hit.clone());
    }
    None
}

/// Cached `.lst` references for a fixed source file or directory (used by Rename/Move preview so
/// typing a new destination path projects changes in O(matched entries) without re-parsing `.lst`).
#[derive(Clone, Debug)]
pub(crate) struct CachedLstRefFile {
    pub lst_path: String,
    pub is_regional_or_backup: bool,
    pub editable: bool,
    pub edit_note: Option<String>,
    pub entries: Vec<(i32, String, String)>, // (code, raw_rel, resolved_old)
}

/// Scans all relevant `.lst` files ONCE for references to `old_paths`.
pub(crate) fn scan_lst_source_refs(source: &Source, old_paths: &[String]) -> Vec<CachedLstRefFile> {
    if old_paths.is_empty() || matches!(source, Source::Npk(_)) {
        return Vec::new();
    }
    let old_set: HashSet<&str> = old_paths.iter().map(String::as_str).collect();
    let old_keys: Vec<&str> = old_paths.iter().map(String::as_str).collect();
    let candidates = candidate_lst_paths_for_targets(source, &old_keys);

    let mut out = Vec::new();
    for lst_path in candidates {
        let Some(parsed) = parse_lst_file(source, &lst_path) else {
            continue;
        };
        let mut matched = Vec::new();
        for entry in parsed.entries() {
            if old_set.contains(entry.resolved.as_str()) {
                matched.push((entry.code, entry.raw_rel.clone(), entry.resolved.clone()));
            }
        }
        if matched.is_empty() {
            continue;
        }
        let (editable, edit_note) = match (&parsed, source) {
            (ParsedLst::ClassicBinary { .. }, Source::Classic(pack)) => {
                if pack.get_file_index("stringtable.bin").is_some() {
                    (true, None)
                } else {
                    (
                        false,
                        Some("封包缺少 stringtable.bin，无法回写二进制 .lst".into()),
                    )
                }
            }
            (ParsedLst::PlainText { lossless, .. }, _) => {
                if !source.can_edit() {
                    (false, Some("当前封包为只读".into()))
                } else if *lossless {
                    (true, None)
                } else {
                    (
                        false,
                        Some("该 .lst 含非标准编码字节，无法安全自动回写".into()),
                    )
                }
            }
            _ => (false, Some("当前格式不支持自动更新此 .lst".into())),
        };
        out.push(CachedLstRefFile {
            is_regional_or_backup: is_regional_lst_path(&lst_path) || is_backup_lst_path(&lst_path),
            lst_path,
            editable,
            edit_note,
            entries: matched,
        });
    }
    out
}

/// Projects cached source `.lst` references onto new target paths in O(matched entries).
pub(crate) fn project_lst_sync_files(
    cached: &[CachedLstRefFile],
    ops: &[(String, Option<String>)],
) -> Vec<LstSyncFile> {
    let old_map: HashMap<&str, Option<&str>> = ops
        .iter()
        .map(|(old, new)| (old.as_str(), new.as_deref()))
        .collect();
    let mut out = Vec::new();
    for file in cached {
        if old_map
            .get(file.lst_path.as_str())
            .is_some_and(Option::is_none)
        {
            continue;
        }
        let lst_dir = parent_dir(&file.lst_path);
        let mut changes = Vec::new();
        for (code, raw_rel, resolved_old) in &file.entries {
            let Some(&new_opt) = old_map.get(resolved_old.as_str()) else {
                continue;
            };
            match new_opt {
                Some(new_full) => {
                    let new_rel = if lst_dir.is_empty() {
                        Some(new_full)
                    } else if lst_dir == "list" {
                        Some(list_registry_rel_for_entry(
                            &file.lst_path,
                            raw_rel,
                            new_full,
                        ))
                    } else {
                        new_full
                            .strip_prefix(lst_dir)
                            .and_then(|rest| rest.strip_prefix('/'))
                    };
                    if let Some(new_rel) = new_rel {
                        if normalize_rel_path(raw_rel) != new_rel {
                            changes.push(LstChangeKind::Rename {
                                code: *code,
                                old_rel: raw_rel.clone(),
                                new_rel: new_rel.to_owned(),
                                resolved_old: resolved_old.clone(),
                            });
                        }
                    } else {
                        changes.push(LstChangeKind::OutOfScope {
                            code: *code,
                            old_rel: raw_rel.clone(),
                            new_path: new_full.to_owned(),
                            resolved_old: resolved_old.clone(),
                        });
                    }
                }
                None => {
                    changes.push(LstChangeKind::Remove {
                        code: *code,
                        old_rel: raw_rel.clone(),
                        resolved_old: resolved_old.clone(),
                    });
                }
            }
        }
        if !changes.is_empty() {
            out.push(LstSyncFile {
                lst_path: file.lst_path.clone(),
                is_regional_or_backup: file.is_regional_or_backup,
                editable: file.editable,
                edit_note: file.edit_note.clone(),
                changes,
            });
        }
    }
    out
}

/// Scans all relevant `.lst` files for references to `ops`:
/// `(old_path_lower, Some(new_path_lower))` for rename/move, or `(old_path_lower, None)` for delete.
pub fn find_lst_references(source: &Source, ops: &[(String, Option<String>)]) -> Vec<LstSyncFile> {
    if ops.is_empty() || matches!(source, Source::Npk(_)) {
        return Vec::new();
    }
    let old_map: HashMap<&str, Option<&str>> = ops
        .iter()
        .map(|(old, new)| (old.as_str(), new.as_deref()))
        .collect();
    let old_keys: Vec<&str> = ops.iter().map(|(old, _)| old.as_str()).collect();
    let candidates = candidate_lst_paths_for_targets(source, &old_keys);

    let mut out = Vec::new();
    for lst_path in candidates {
        // Skip any `.lst` file that is itself being deleted.
        if old_map.get(lst_path.as_str()).is_some_and(Option::is_none) {
            continue;
        }
        let Some(parsed) = parse_lst_file(source, &lst_path) else {
            continue;
        };
        let lst_dir = parent_dir(&lst_path);
        let mut changes = Vec::new();
        for entry in parsed.entries() {
            let Some(&new_opt) = old_map.get(entry.resolved.as_str()) else {
                continue;
            };
            match new_opt {
                Some(new_full) => {
                    let new_rel = if lst_dir.is_empty() {
                        Some(new_full)
                    } else if lst_dir == "list" {
                        Some(list_registry_rel_for_entry(
                            &lst_path,
                            &entry.raw_rel,
                            new_full,
                        ))
                    } else {
                        new_full
                            .strip_prefix(lst_dir)
                            .and_then(|rest| rest.strip_prefix('/'))
                    };
                    if let Some(new_rel) = new_rel {
                        if normalize_rel_path(&entry.raw_rel) != new_rel {
                            changes.push(LstChangeKind::Rename {
                                code: entry.code,
                                old_rel: entry.raw_rel.clone(),
                                new_rel: new_rel.to_owned(),
                                resolved_old: entry.resolved.clone(),
                            });
                        }
                    } else {
                        changes.push(LstChangeKind::OutOfScope {
                            code: entry.code,
                            old_rel: entry.raw_rel.clone(),
                            new_path: new_full.to_owned(),
                            resolved_old: entry.resolved.clone(),
                        });
                    }
                }
                None => {
                    changes.push(LstChangeKind::Remove {
                        code: entry.code,
                        old_rel: entry.raw_rel.clone(),
                        resolved_old: entry.resolved.clone(),
                    });
                }
            }
        }
        if changes.is_empty() {
            continue;
        }

        let (editable, edit_note) = match (&parsed, source) {
            (ParsedLst::ClassicBinary { .. }, Source::Classic(pack)) => {
                if pack.get_file_index("stringtable.bin").is_some() {
                    (true, None)
                } else {
                    (
                        false,
                        Some("封包缺少 stringtable.bin，无法回写二进制 .lst".into()),
                    )
                }
            }
            (ParsedLst::PlainText { lossless, .. }, _) => {
                if !source.can_edit() {
                    (false, Some("当前封包为只读".into()))
                } else if *lossless {
                    (true, None)
                } else {
                    (
                        false,
                        Some("该 .lst 含非标准编码字节，无法安全自动回写".into()),
                    )
                }
            }
            _ => (false, Some("当前格式不支持自动更新此 .lst".into())),
        };

        out.push(LstSyncFile {
            is_regional_or_backup: is_regional_lst_path(&lst_path) || is_backup_lst_path(&lst_path),
            lst_path,
            editable,
            edit_note,
            changes,
        });
    }
    out
}

/// Suggests the default `.lst` file, relative entry path, and next free numeric ID for a newly
/// created or cloned file path.
pub fn suggest_lst_registration(
    source: &Source,
    new_path_raw: &str,
) -> Option<LstRegistrationHint> {
    let new_path = normalize_rel_path(new_path_raw);
    if new_path.is_empty() || new_path.ends_with(".lst") || !new_path.contains('/') {
        return None;
    }
    let candidates = candidate_lst_paths_for_targets(source, &[&new_path]);
    if candidates.is_empty() {
        return None;
    }

    // For `skill/<job>/...`, prefer `skill/<job>skill.lst` or `skill/<job>.lst` when present.
    let preferred_skill_lst = new_path
        .strip_prefix("skill/")
        .and_then(|rest| rest.split_once('/').map(|(job, _)| job))
        .and_then(|job| {
            let a = format!("skill/{job}skill.lst");
            let b = format!("skill/{job}.lst");
            candidates.iter().find(|c| **c == a || **c == b).cloned()
        });

    let ordered: Vec<String> = preferred_skill_lst.into_iter().chain(candidates).collect();

    let mut seen = HashSet::new();
    for lst_path in ordered {
        if !seen.insert(lst_path.clone()) {
            continue;
        }
        if is_backup_lst_path(&lst_path) {
            continue;
        }
        let lst_dir = parent_dir(&lst_path);
        let Some(parsed) = parse_lst_file(source, &lst_path) else {
            continue;
        };
        let entries = parsed.entries();
        let rel_path = if lst_dir.is_empty() {
            new_path.clone()
        } else if lst_dir == "list" {
            list_registry_rel_for_new(&lst_path, entries, &new_path).to_owned()
        } else {
            let Some(rel) = new_path
                .strip_prefix(lst_dir)
                .and_then(|r| r.strip_prefix('/'))
            else {
                continue;
            };
            rel.to_owned()
        };
        if !entries.is_empty() && entries.iter().all(|e| e.resolved.ends_with(".lst")) {
            continue;
        }
        // Only suggest editable `.lst` targets.
        let editable = match (&parsed, source) {
            (ParsedLst::ClassicBinary { .. }, Source::Classic(pack)) => {
                pack.get_file_index("stringtable.bin").is_some()
            }
            (ParsedLst::PlainText { lossless: true, .. }, _) => source.can_edit(),
            _ => false,
        };
        if !editable {
            continue;
        }

        let next_id = entries
            .iter()
            .map(|e| e.code)
            .max()
            .and_then(|m| m.checked_add(1))
            .unwrap_or(1);
        return Some(LstRegistrationHint {
            lst_path,
            rel_path,
            suggested_code: next_id.max(1),
        });
    }
    None
}

/// Validated bytes and optional string-table delta for one `.lst` file in a batch sync.
pub(crate) struct PreparedLstPatch {
    pub lst_path: String,
    pub after_bytes: Vec<u8>,
    pub delta: Option<StringDelta>,
    pub change_count: usize,
}

/// Prepares updated bytes for multiple `.lst` files inside a single `StringTable` transaction
/// snapshot so sequential `StringDelta`s form one continuous chain with zero duplicate strings.
pub(crate) fn prepare_lst_patches(
    source: &mut Source,
    lst_paths: &[String],
    ops: &[(String, Option<String>)],
    remove_out_of_scope: bool,
) -> Result<Vec<PreparedLstPatch>, String> {
    let old_map: HashMap<&str, Option<&str>> = ops
        .iter()
        .map(|(old, new)| (old.as_str(), new.as_deref()))
        .collect();

    enum BinEdit {
        Rename { str_id_off: usize, new_rel: String },
        Remove { span: Range<usize> },
    }
    enum Pending {
        ClassicBinary {
            lst_path: String,
            raw: Vec<u8>,
            edits: Vec<BinEdit>,
        },
        PlainText {
            lst_path: String,
            after_bytes: Vec<u8>,
            change_count: usize,
        },
    }

    let mut pending = Vec::new();
    for lst_path in lst_paths {
        let Some(parsed) = parse_lst_file(source, lst_path) else {
            return Err(format!("无法解析 .lst 文件：{lst_path}"));
        };
        let lst_dir = parent_dir(lst_path);
        match parsed {
            ParsedLst::ClassicBinary { raw, entries } => {
                let Source::Classic(pack) = &*source else {
                    return Err("非经典 PVF 无法编辑经典二进制 .lst".into());
                };
                if pack.get_file_index("stringtable.bin").is_none() {
                    return Err("封包缺少 stringtable.bin，无法回写二进制 .lst".into());
                }
                let mut edits = Vec::new();
                for entry in &entries {
                    let Some(&new_opt) = old_map.get(entry.resolved.as_str()) else {
                        continue;
                    };
                    match new_opt {
                        Some(new_full) => {
                            let new_rel = if lst_dir.is_empty() {
                                Some(new_full)
                            } else if lst_dir == "list" {
                                Some(list_registry_rel_for_entry(
                                    lst_path,
                                    &entry.raw_rel,
                                    new_full,
                                ))
                            } else {
                                new_full
                                    .strip_prefix(lst_dir)
                                    .and_then(|r| r.strip_prefix('/'))
                            };
                            if let Some(new_rel) = new_rel {
                                if normalize_rel_path(&entry.raw_rel) != new_rel {
                                    edits.push(BinEdit::Rename {
                                        str_id_off: entry.path_span.start,
                                        new_rel: new_rel.to_owned(),
                                    });
                                }
                            } else if remove_out_of_scope {
                                edits.push(BinEdit::Remove {
                                    span: entry.entry_span.clone(),
                                });
                            }
                        }
                        None => {
                            edits.push(BinEdit::Remove {
                                span: entry.entry_span.clone(),
                            });
                        }
                    }
                }
                if !edits.is_empty() {
                    pending.push(Pending::ClassicBinary {
                        lst_path: lst_path.clone(),
                        raw,
                        edits,
                    });
                }
            }
            ParsedLst::PlainText {
                raw,
                mut text,
                lossless,
                entries,
            } => {
                if !lossless {
                    return Err(format!("{lst_path} 含非标准编码字节，无法安全自动回写"));
                }
                enum TextEdit {
                    Rename { span: Range<usize>, new_rel: String },
                    Remove { span: Range<usize> },
                }
                let mut edits = Vec::new();
                for entry in &entries {
                    let Some(&new_opt) = old_map.get(entry.resolved.as_str()) else {
                        continue;
                    };
                    match new_opt {
                        Some(new_full) => {
                            let new_rel = if lst_dir.is_empty() {
                                Some(new_full)
                            } else if lst_dir == "list" {
                                Some(list_registry_rel_for_entry(
                                    lst_path,
                                    &entry.raw_rel,
                                    new_full,
                                ))
                            } else {
                                new_full
                                    .strip_prefix(lst_dir)
                                    .and_then(|r| r.strip_prefix('/'))
                            };
                            if let Some(new_rel) = new_rel {
                                if normalize_rel_path(&entry.raw_rel) != new_rel {
                                    edits.push(TextEdit::Rename {
                                        span: entry.path_span.clone(),
                                        new_rel: new_rel.to_owned(),
                                    });
                                }
                            } else if remove_out_of_scope {
                                edits.push(TextEdit::Remove {
                                    span: entry.entry_span.clone(),
                                });
                            }
                        }
                        None => {
                            edits.push(TextEdit::Remove {
                                span: entry.entry_span.clone(),
                            });
                        }
                    }
                }
                if edits.is_empty() {
                    continue;
                }
                let change_count = edits.len();
                edits.sort_by_key(|edit| match edit {
                    TextEdit::Rename { span, .. } | TextEdit::Remove { span } => {
                        (span.start, span.end)
                    }
                });
                let mut rebuilt = String::with_capacity(text.len());
                let mut cursor = 0usize;
                for edit in edits {
                    match edit {
                        TextEdit::Rename { span, new_rel } => {
                            let start = span.start.min(text.len());
                            let end = span.end.min(text.len());
                            if start < cursor || start > end {
                                continue;
                            }
                            rebuilt.push_str(&text[cursor..start]);
                            rebuilt.push_str(&new_rel);
                            cursor = end;
                        }
                        TextEdit::Remove { span } => {
                            let start = span.start.min(text.len()).max(cursor);
                            let end = span.end.min(text.len());
                            if start >= end {
                                continue;
                            }
                            rebuilt.push_str(&text[cursor..start]);
                            cursor = end;
                        }
                    }
                }
                rebuilt.push_str(&text[cursor..]);
                text = rebuilt;
                let after_bytes = source.encode_entry_text(lst_path, &text, &raw)?;
                pending.push(Pending::PlainText {
                    lst_path: lst_path.clone(),
                    after_bytes,
                    change_count,
                });
            }
            ParsedLst::NkpiBinary { .. } => {
                return Err(format!("当前格式不支持自动更新 .lst：{lst_path}"));
            }
        }
    }

    let has_binary = pending
        .iter()
        .any(|p| matches!(p, Pending::ClassicBinary { .. }));
    if !has_binary {
        return Ok(pending
            .into_iter()
            .map(|p| match p {
                Pending::PlainText {
                    lst_path,
                    after_bytes,
                    change_count,
                } => PreparedLstPatch {
                    lst_path,
                    after_bytes,
                    delta: None,
                    change_count,
                },
                Pending::ClassicBinary { .. } => unreachable!(),
            })
            .collect());
    }

    let Source::Classic(pack) = source else {
        return Err("非经典 PVF 无法编辑经典二进制 .lst".into());
    };
    pack.strtable.without_changes(|table| {
        let mut results = Vec::with_capacity(pending.len());
        for item in pending {
            match item {
                Pending::PlainText {
                    lst_path,
                    after_bytes,
                    change_count,
                } => results.push(PreparedLstPatch {
                    lst_path,
                    after_bytes,
                    delta: None,
                    change_count,
                }),
                Pending::ClassicBinary {
                    lst_path,
                    mut raw,
                    edits,
                } => {
                    let change_count = edits.len();
                    let cp = table.checkpoint();
                    for edit in edits.into_iter().rev() {
                        match edit {
                            BinEdit::Rename {
                                str_id_off,
                                new_rel,
                            } => {
                                let id = table.intern(&new_rel)?;
                                raw[str_id_off..str_id_off + 4].copy_from_slice(&id.to_le_bytes());
                            }
                            BinEdit::Remove { span } => {
                                raw.drain(span);
                            }
                        }
                    }
                    let delta = table.additions_since(cp);
                    results.push(PreparedLstPatch {
                        lst_path,
                        after_bytes: raw,
                        delta,
                        change_count,
                    });
                }
            }
        }
        Ok(results)
    })
}

#[cfg(test)]
type SingleLstPatch = (Vec<u8>, Option<StringDelta>, usize);

/// Convenience wrapper for patching a single `.lst` file.
#[cfg(test)]
pub(crate) fn prepare_lst_patch(
    source: &mut Source,
    lst_path: &str,
    ops: &[(String, Option<String>)],
    remove_out_of_scope: bool,
) -> Result<Option<SingleLstPatch>, String> {
    let mut patches =
        prepare_lst_patches(source, &[lst_path.to_owned()], ops, remove_out_of_scope)?;
    Ok(patches
        .pop()
        .map(|p| (p.after_bytes, p.delta, p.change_count)))
}

/// Prepares updated bytes for `lst_path` with a new `(code, rel_path)` entry appended,
/// without mutating `source`.
pub(crate) fn prepare_lst_append(
    source: &mut Source,
    lst_path: &str,
    code: i32,
    new_full_path: &str,
) -> Result<(Vec<u8>, Option<StringDelta>, String), String> {
    if code < 0 {
        return Err("lst ID 不能为负数".into());
    }
    let new_full_norm = normalize_rel_path(new_full_path);
    let lst_dir = parent_dir(lst_path);
    let Some(parsed) = parse_lst_file(source, lst_path) else {
        return Err(format!("无法读取或解析 .lst 文件：{lst_path}"));
    };
    let rel_path = if lst_dir.is_empty() {
        new_full_norm.clone()
    } else if lst_dir == "list" {
        list_registry_rel_for_new(lst_path, parsed.entries(), &new_full_norm).to_owned()
    } else {
        new_full_norm
            .strip_prefix(lst_dir)
            .and_then(|r| r.strip_prefix('/'))
            .ok_or_else(|| {
                format!(
                    "文件路径 `{new_full_path}` 不在 `{lst_dir}/` 目录下，无法登记到 `{lst_path}`"
                )
            })?
            .to_owned()
    };
    if rel_path.is_empty() || rel_path.contains(['`', '\r', '\n']) {
        return Err(format!("无效的 .lst 相对路径：`{rel_path}`"));
    }
    if parsed.entries().iter().any(|e| e.code == code) {
        return Err(format!("ID {code} 在 {lst_path} 中已被占用"));
    }
    if parsed.entries().iter().any(|e| e.resolved == new_full_norm) {
        return Err(format!("路径 {rel_path} 在 {lst_path} 中已登记"));
    }

    match parsed {
        ParsedLst::ClassicBinary { mut raw, .. } => {
            let Source::Classic(pack) = source else {
                return Err("非经典 PVF 无法编辑经典二进制 .lst".into());
            };
            if pack.get_file_index("stringtable.bin").is_none() {
                return Err("封包缺少 stringtable.bin，无法写入二进制 .lst".into());
            }
            let delta = pack
                .strtable
                .without_changes(|table| -> Result<_, String> {
                    let cp = table.checkpoint();
                    let str_id = table.intern(&rel_path)?;
                    raw.push(2);
                    raw.extend_from_slice(&code.to_le_bytes());
                    raw.push(7);
                    raw.extend_from_slice(&str_id.to_le_bytes());
                    Ok(table.additions_since(cp))
                })?;
            Ok((raw, delta, rel_path))
        }
        ParsedLst::PlainText {
            raw,
            mut text,
            lossless,
            entries,
        } => {
            if !lossless {
                return Err(format!("{lst_path} 含非标准编码字节，无法安全自动登记"));
            }
            let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
            let multiline = entries.iter().rev().take(8).any(|e| e.multiline)
                && entries.iter().rev().take(8).all(|e| e.multiline);
            if !text.is_empty() && !text.ends_with('\n') && !text.ends_with('\r') {
                text.push_str(eol);
            }
            if multiline {
                text.push_str(&format!("{code}{eol}`{rel_path}`{eol}"));
            } else {
                text.push_str(&format!("{code}\t`{rel_path}`{eol}"));
            }
            let encoded = source.encode_entry_text(lst_path, &text, &raw)?;
            Ok((encoded, None, rel_path))
        }
        ParsedLst::NkpiBinary { .. } => Err(format!("当前格式不支持自动登记 .lst：{lst_path}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::archive::classic::{ClassicPack, compiler::compile, tables::StringTable};
    use crate::core::archive::crypto::CLASSIC_XOR_KEY;
    use crate::core::text::TextEncoding;

    #[test]
    fn text_lst_supports_same_line_multiline_comments_and_surgical_edits() {
        let src_text = "\u{feff}// 注释 `fake.stk`\r\n1\t`coin.stk`\t// 코인\r\n2\r\n`cash/ade_mana.stk`\r\n3\t`jade_mana.stk`\r\n";
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"lst-text".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("stackable/stackable.lst", src_text.as_bytes()),
                ("stackable/coin.stk", b"[name]\n`Coin`\n"),
                ("stackable/cash/ade_mana.stk", b"[name]\n`Mana`\n"),
                ("stackable/jade_mana.stk", b"[name]\n`Jade`\n"),
            ],
        ));

        assert_eq!(
            lookup_lst_code(&source, "stackable/cash/ade_mana.stk"),
            Some(LstCodeHit {
                code: 2,
                extra_codes: vec![],
                lst_path: "stackable/stackable.lst".into()
            })
        );
        assert_eq!(
            lookup_lst_code(&source, "stackable/coin.stk").map(|h| h.code),
            Some(1)
        );

        let ops = vec![(
            "stackable/cash/ade_mana.stk".to_owned(),
            Some("stackable/1.stk".to_owned()),
        )];
        let refs = find_lst_references(&source, &ops);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].changes.len(), 1);

        let (patched, delta, count) =
            prepare_lst_patch(&mut source, "stackable/stackable.lst", &ops, false)
                .unwrap()
                .unwrap();
        assert!(delta.is_none());
        assert_eq!(count, 1);
        let updated = String::from_utf8(patched).unwrap();
        assert!(updated.contains("// 注释 `fake.stk`"));
        assert!(updated.contains("1\t`coin.stk`\t// 코인"));
        assert!(updated.contains("2\r\n`1.stk`\r\n"));
        assert!(updated.contains("3\t`jade_mana.stk`\r\n"));
    }

    #[test]
    fn binary_lst_supports_nested_lookup_rename_delete_and_append() {
        let mut table = StringTable::new(TextEncoding::UTF8);
        let lst_bytes = compile(
            &mut table,
            "#PVF_File\n10\t`Options/a.etc`\n11\t`Options/b.etc`\n",
        )
        .unwrap();
        let st_bytes = table.create_string_table();
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"lst-bin".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("stringtable.bin", &st_bytes),
                ("etc/randomoption/randomoption.lst", &lst_bytes),
                ("etc/randomoption/options/a.etc", b""),
                ("etc/randomoption/options/b.etc", b""),
            ],
        ));

        assert_eq!(
            lookup_lst_code(&source, "etc/randomoption/options/a.etc"),
            Some(LstCodeHit {
                code: 10,
                extra_codes: vec![],
                lst_path: "etc/randomoption/randomoption.lst".into()
            })
        );
        let hint = suggest_lst_registration(&source, "etc/randomoption/options/c.etc").unwrap();
        assert_eq!(hint.lst_path, "etc/randomoption/randomoption.lst");
        assert_eq!(hint.rel_path, "options/c.etc");
        assert_eq!(hint.suggested_code, 12);

        // Append
        let (appended, delta, rel) = prepare_lst_append(
            &mut source,
            "etc/randomoption/randomoption.lst",
            12,
            "etc/randomoption/options/c.etc",
        )
        .unwrap();
        assert_eq!(rel, "options/c.etc");
        if let Source::Classic(pack) = &mut source {
            if let Some(d) = delta.as_ref() {
                pack.strtable
                    .apply_deltas(std::iter::once(d), false)
                    .unwrap();
            }
            pack.write_file_by_path("etc/randomoption/randomoption.lst", &appended);
            pack.try_upsert_file_by_path("etc/randomoption/options/c.etc", b"")
                .unwrap();
        }
        assert_eq!(
            lookup_lst_code(&source, "etc/randomoption/options/c.etc").map(|h| h.code),
            Some(12)
        );

        // Rename + Delete
        let ops = vec![
            (
                "etc/randomoption/options/a.etc".to_owned(),
                Some("etc/randomoption/options/renamed.etc".to_owned()),
            ),
            ("etc/randomoption/options/b.etc".to_owned(), None),
        ];
        let (patched, delta, count) = prepare_lst_patch(
            &mut source,
            "etc/randomoption/randomoption.lst",
            &ops,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(count, 2);
        if let Source::Classic(pack) = &mut source {
            if let Some(d) = delta.as_ref() {
                pack.strtable
                    .apply_deltas(std::iter::once(d), false)
                    .unwrap();
            }
            pack.write_file_by_path("etc/randomoption/randomoption.lst", &patched);
        }
        assert_eq!(
            lookup_lst_code(&source, "etc/randomoption/options/renamed.etc").map(|h| h.code),
            Some(10)
        );
        assert_eq!(
            lookup_lst_code(&source, "etc/randomoption/options/b.etc"),
            None
        );
        assert_eq!(
            lookup_lst_code(&source, "etc/randomoption/options/c.etc").map(|h| h.code),
            Some(12)
        );
    }

    #[test]
    fn cross_directory_move_reports_out_of_scope_instead_of_broken_relative_path() {
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"lst-scope".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("stackable/stackable.lst", b"5\t`potion.stk`\n"),
                ("stackable/potion.stk", b""),
            ],
        ));
        let ops = vec![(
            "stackable/potion.stk".to_owned(),
            Some("equipment/potion.stk".to_owned()),
        )];
        let refs = find_lst_references(&source, &ops);
        assert_eq!(refs.len(), 1);
        assert!(matches!(
            &refs[0].changes[0],
            LstChangeKind::OutOfScope { code: 5, .. }
        ));
        // Without remove_out_of_scope, nothing is rewritten.
        assert!(
            prepare_lst_patch(&mut source, "stackable/stackable.lst", &ops, false)
                .unwrap()
                .is_none()
        );
        // With remove_out_of_scope, the stale registration is cleanly removed.
        let (patched, _, count) =
            prepare_lst_patch(&mut source, "stackable/stackable.lst", &ops, true)
                .unwrap()
                .unwrap();
        assert_eq!(count, 1);
        assert!(String::from_utf8(patched).unwrap().trim().is_empty());
    }

    #[test]
    fn text_lst_handles_single_quotes_unquoted_multi_pair_inline_and_multi_ids() {
        let orig = "100\t'a.stk'\t101\t'b.stk'\n102\ta.stk\n";
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"lst-multi".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("stackable/stackable.lst", orig.as_bytes()),
                ("stackable/a.stk", b""),
                ("stackable/b.stk", b""),
            ],
        ));
        let hit = lookup_lst_code(&source, "stackable/a.stk").expect("hit");
        assert_eq!(hit.all_codes(), vec![100, 102]);
        assert_eq!(hit.formatted_codes(), "100, 102");

        // Removing only `b.stk` on the shared line must keep `100\t'a.stk'` intact.
        let ops = vec![("stackable/b.stk".to_owned(), None)];
        let (patched, _, count) =
            prepare_lst_patch(&mut source, "stackable/stackable.lst", &ops, true)
                .unwrap()
                .unwrap();
        assert_eq!(count, 1);
        let text = String::from_utf8(patched).unwrap();
        assert!(text.contains("100\t'a.stk'"));
        assert!(!text.contains("101"));
        assert!(!text.contains("b.stk"));
        assert!(text.contains("102\ta.stk"));
    }

    #[test]
    fn list_directory_root_relative_entries_resolve_for_110_registries() {
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"lst-110".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                (
                    "list/equipment.lst",
                    b"10018\t`equipment/character/vest_owool.equ`\n",
                ),
                ("equipment/equipment.lst.chi", b""),
                ("equipment/character/vest_owool.equ", b"[name]\n`Vest`\n"),
                (
                    "list/monster.lst",
                    b"90001\t`contents/2024/raid/monster/boss.mob`\n",
                ),
                ("contents/2024/raid/monster/boss.mob", b"[name]\n`Boss`\n"),
                (
                    "list/itemshop.lst",
                    b"500\t`live/event/2024/event_shop.shp`\n",
                ),
                ("live/event/2024/event_shop.shp", b"[NPC]\n1\n"),
            ],
        ));
        let hit = lookup_lst_code(&source, "equipment/character/vest_owool.equ").expect("hit");
        assert_eq!(hit.code, 10018);
        assert_eq!(hit.lst_path, "list/equipment.lst");

        let mob_hit =
            lookup_lst_code(&source, "contents/2024/raid/monster/boss.mob").expect("mob hit");
        assert_eq!(mob_hit.code, 90001);
        assert_eq!(mob_hit.lst_path, "list/monster.lst");

        let shop_hit =
            lookup_lst_code(&source, "live/event/2024/event_shop.shp").expect("shop hit");
        assert_eq!(shop_hit.code, 500);
        assert_eq!(shop_hit.lst_path, "list/itemshop.lst");
    }

    #[test]
    fn list_registry_domain_relative_and_shared_line_multi_delete_are_safe() {
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                (
                    "list/equipment_expire.lst",
                    b"100\t`title/a.equ`\t101\t`title/b.equ`\n",
                ),
                ("equipment/title/a.equ", b"[name]\n`A`\n"),
                ("equipment/title/b.equ", b"[name]\n`B`\n"),
                ("equipment/title/c.equ", b"[name]\n`C`\n"),
            ],
        ));
        let hit = lookup_lst_code(&source, "equipment/title/a.equ").expect("domain-relative hit");
        assert_eq!(hit.code, 100);
        assert_eq!(hit.lst_path, "list/equipment_expire.lst");

        // Append to `list/*.lst` must succeed.
        let (appended, _, _) = prepare_lst_append(
            &mut source,
            "list/equipment_expire.lst",
            102,
            "equipment/title/c.equ",
        )
        .expect("append to list/*.lst");
        let appended_text = String::from_utf8(appended).unwrap();
        assert!(appended_text.contains("102"));
        assert!(appended_text.contains("`title/c.equ`"));

        // Deleting both entries on the same multi-pair line must not panic.
        let ops = [
            ("equipment/title/a.equ".to_owned(), None),
            ("equipment/title/b.equ".to_owned(), None),
        ];
        let patches = prepare_lst_patches(
            &mut source,
            &["list/equipment_expire.lst".into()],
            &ops,
            true,
        )
        .expect("multi-delete on shared line");
        assert_eq!(patches.len(), 1);
        let after = String::from_utf8(patches[0].after_bytes.clone()).unwrap();
        assert!(
            after.trim().is_empty(),
            "expected empty after deleting both: {after:?}"
        );
    }
}

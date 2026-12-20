// SPDX-License-Identifier: GPL-3.0-only
//! Three-tier tag comment library (`PvfTabComments.bin` -> TSV), FileType voting,
//! clean bookmark summary formatting, and scoped user bookmark resolution.

use std::collections::{HashMap, HashSet};

use super::annotations::{UserTagRule, normalize_ext};
use super::dict::{extract_path_ext, get_prase_dic, infer_file_type_from_path};
use crate::core::text::app_config_dir;

const BUNDLED_TSV: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/tag_comments.tsv"
));

#[derive(Clone, Debug)]
pub struct TagEntry {
    pub section: String,
    pub comment_type: u8,
    pub file_type: Option<i32>,
    pub comment: String,
    pub authors: String,
}

#[derive(Clone, Debug)]
pub struct NativeComment {
    pub lang: &'static str,
    pub text: String,
    pub count: usize,
}

#[derive(Clone, Debug)]
pub struct ResolvedTag {
    pub tag: String,
    pub norm: String,
    pub user_comment: Option<String>,
    pub library_comment: Option<String>,
    pub prase_comment: Option<String>,
    pub native_comments: Vec<NativeComment>,
}

impl ResolvedTag {
    /// Returns the highest-priority original Korean PVF comment (`lang == "韩"`), if any.
    pub fn korean_comment(&self) -> Option<&str> {
        self.native_comments
            .iter()
            .find(|n| n.lang == "韩" && !n.text.trim().is_empty())
            .map(|n| n.text.as_str())
    }

    /// Returns the best harvested native PVF comment, prioritizing Korean (`"韩"`) first.
    pub fn best_native_comment(&self) -> Option<&NativeComment> {
        self.native_comments
            .iter()
            .find(|n| n.lang == "韩" && !n.text.trim().is_empty())
            .or_else(|| {
                self.native_comments
                    .iter()
                    .find(|n| !n.text.trim().is_empty())
            })
    }

    /// Returns the highest-priority comment using the canonical default order:
    /// user custom bookmark > original Korean/native PVF comment > bundled library > `PraseInfo.xml`.
    pub fn primary_comment(&self) -> Option<&str> {
        self.primary_comment_with_pref(true)
    }

    /// Returns the highest-priority comment honoring user preference for native Korean/PVF comments.
    /// Explicit user bookmarks always remain top priority.
    pub fn primary_comment_with_pref(&self, prefer_native: bool) -> Option<&str> {
        self.primary_annotation(prefer_native).map(|(_, text)| text)
    }

    /// Identifies the same selected annotation used for the displayed comment.
    pub fn primary_source(&self, prefer_native: bool) -> &'static str {
        self.primary_annotation(prefer_native)
            .map_or("none", |(source, _)| source)
    }

    fn primary_annotation(&self, prefer_native: bool) -> Option<(&'static str, &str)> {
        let native = self.best_native_comment().map(|n| {
            (
                if n.lang == "韩" {
                    "korean_native"
                } else {
                    "native"
                },
                n.text.as_str(),
            )
        });
        self.user_comment
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| ("user", s))
            .or_else(|| prefer_native.then_some(native).flatten())
            .or_else(|| {
                self.library_comment
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| ("library", s))
            })
            .or_else(|| {
                self.prase_comment
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| ("prase_info", s))
            })
            .or(native)
    }
}

/// Normalizes a section/tag name for dictionary lookup:
/// trims whitespace & `[]`, strips leading `/`, replaces `\t`, `\u{00A0}`, `'·'` with space,
/// collapses consecutive spaces, and lowercases.
pub fn normalize_tag(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(inner) = s.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        s = inner.trim();
    } else {
        s = s.trim_matches(|c| c == '[' || c == ']').trim();
    }
    if let Some(stripped) = s.strip_prefix('/') {
        s = stripped.trim();
    }
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        let mapped = match ch {
            '\t' | '\u{00A0}' | '·' | ' ' => ' ',
            c => c,
        };
        if mapped == ' ' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in mapped.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[derive(Clone, Debug)]
pub struct TagStore {
    /// `normalized_tag` -> entries from bundled + optional exe-sibling `tag_comments.tsv`.
    library: HashMap<String, Vec<TagEntry>>,
    /// Bitmask of `FileType` IDs (0..=63) present in `library` for O(1) checks.
    known_file_types_mask: u64,
    /// Scoped user rules indexed by normalized tag name (zero-alloc lookup).
    user_tags: HashMap<String, Vec<UserTagRule>>,
}

impl Default for TagStore {
    fn default() -> Self {
        Self::load()
    }
}

impl TagStore {
    /// Loads the 3-layer tag store:
    /// 1. Bundled `assets/tag_comments.tsv`
    /// 2. Optional exe-sibling `tag_comments.tsv` (overrides matching keys)
    /// 3. Optional legacy `%APPDATA%\arad-forge\user_tags.tsv` (for one-way migration to JSON)
    pub fn load() -> Self {
        let mut store = Self::from_tsv(BUNDLED_TSV);

        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            let sibling = dir.join("tag_comments.tsv");
            if let Ok(text) = std::fs::read_to_string(&sibling) {
                store.apply_override_tsv(&text);
            }
        }

        if let Some(p) = app_config_dir().map(|d| d.join("user_tags.tsv"))
            && let Ok(text) = std::fs::read_to_string(&p)
        {
            store.load_legacy_user_tsv(&text);
        }

        store
    }

    pub fn from_tsv(tsv: &str) -> Self {
        let mut library: HashMap<String, Vec<TagEntry>> = HashMap::with_capacity(5000);
        for line in tsv.lines() {
            if let Some((norm, entry)) = parse_library_line(line) {
                library.entry(norm).or_default().push(entry);
            }
        }
        let known_file_types_mask = compute_file_types_mask(&library);
        Self {
            library,
            known_file_types_mask,
            user_tags: HashMap::new(),
        }
    }

    fn apply_override_tsv(&mut self, tsv: &str) {
        let mut grouped: HashMap<String, Vec<TagEntry>> = HashMap::new();
        for line in tsv.lines() {
            if let Some((norm, entry)) = parse_library_line(line) {
                grouped.entry(norm).or_default().push(entry);
            }
        }
        for (norm, entries) in grouped {
            self.library.insert(norm, entries);
        }
        self.known_file_types_mask = compute_file_types_mask(&self.library);
    }

    fn load_legacy_user_tsv(&mut self, tsv: &str) {
        for line in tsv.lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 3 {
                continue;
            }
            let vk = unescape_tsv(parts[0]);
            let norm = normalize_tag(&unescape_tsv(parts[1]));
            let cmt = unescape_tsv(parts[2]);
            if !vk.is_empty() && !norm.is_empty() && !cmt.is_empty() {
                self.user_tags
                    .entry(norm.clone())
                    .or_default()
                    .push(UserTagRule {
                        tag: norm,
                        scope: vk,
                        file_type: None,
                        comment: cmt,
                    });
            }
        }
    }

    pub fn library_entries(&self) -> &HashMap<String, Vec<TagEntry>> {
        &self.library
    }

    /// Exports loaded user rules (used to migrate legacy `user_tags.tsv` into `annotations.json`).
    pub fn export_user_rules(&self) -> Vec<UserTagRule> {
        let mut out: Vec<UserTagRule> = self.user_tags.values().flatten().cloned().collect();
        out.sort_by(|a, b| {
            a.tag
                .cmp(&b.tag)
                .then_with(|| a.scope.cmp(&b.scope))
                .then_with(|| a.file_type.cmp(&b.file_type))
        });
        out
    }

    /// Replaces in-memory user tag rules with those from an `AnnotationProfile`.
    pub fn sync_user_rules(&mut self, rules: &[UserTagRule]) {
        self.user_tags.clear();
        for r in rules {
            let trimmed = r.comment.trim();
            if !r.tag.is_empty() && !trimmed.is_empty() {
                let mut clean = r.clone();
                clean.comment = trimmed.to_owned();
                self.user_tags.entry(r.tag.clone()).or_default().push(clean);
            }
        }
    }

    /// Resolves the highest-precedence user bookmark for `(version_key, file_ext, norm)`.
    /// Priority: `(vk, Some(ext))` > `(vk, None)` > `("*", Some(ext))` > `("*", None)`.
    pub fn lookup_user_comment(
        &self,
        version_key: &str,
        file_ext: Option<&str>,
        norm: &str,
    ) -> Option<String> {
        self.lookup_user_rule(version_key, file_ext, norm)
            .map(|rule| rule.comment.clone())
    }

    pub fn lookup_user_rule(
        &self,
        version_key: &str,
        file_ext: Option<&str>,
        norm: &str,
    ) -> Option<&UserTagRule> {
        let rules = self.user_tags.get(norm)?;
        let ext_norm = file_ext.and_then(normalize_ext);
        let find_match = |scope: &str, ft: Option<&str>| {
            rules
                .iter()
                .find(|r| r.scope == scope && r.file_type.as_deref() == ft)
        };
        if let Some(ref ext) = ext_norm
            && let Some(hit) = find_match(version_key, Some(ext.as_str()))
        {
            return Some(hit);
        }
        if let Some(hit) = find_match(version_key, None) {
            return Some(hit);
        }
        if let Some(ref ext) = ext_norm
            && let Some(hit) = find_match("*", Some(ext.as_str()))
        {
            return Some(hit);
        }
        find_match("*", None)
    }

    pub fn library_tag_count(&self) -> usize {
        self.library.len()
    }

    pub fn library_entry_count(&self) -> usize {
        self.library.values().map(Vec::len).sum()
    }

    pub fn has_library_entry(&self, tag: &str) -> bool {
        let norm = normalize_tag(tag);
        self.library.contains_key(&norm)
    }

    fn has_library_file_type(&self, ft: i32) -> bool {
        if (0..64).contains(&ft) {
            (self.known_file_types_mask & (1u64 << ft)) != 0
        } else {
            self.library
                .values()
                .any(|v| v.iter().any(|e| e.file_type == Some(ft)))
        }
    }

    /// Votes for the dominant `FileType` among all tags appearing in a file.
    pub fn vote_file_type(&self, tags: &[String]) -> Option<i32> {
        let mut votes: HashMap<i32, usize> = HashMap::new();
        for tag in tags {
            let norm = normalize_tag(tag);
            let Some(entries) = self.library.get(&norm) else {
                continue;
            };
            let mut distinct_ft: Option<i32> = None;
            let mut ambiguous = false;
            for e in entries {
                if let Some(ft) = e.file_type {
                    match distinct_ft {
                        None => distinct_ft = Some(ft),
                        Some(prev) if prev == ft => {}
                        Some(_) => {
                            ambiguous = true;
                            break;
                        }
                    }
                }
            }
            if !ambiguous && let Some(ft) = distinct_ft {
                *votes.entry(ft).or_insert(0) += 1;
            }
        }
        votes
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(ft, _)| ft)
    }

    fn pick_library_comment(
        &self,
        norm: &str,
        dominant_ft: Option<i32>,
        ext: Option<&str>,
    ) -> Option<String> {
        if norm == "tile" && ext == Some("bm") {
            return Some("棋盘路线，按顺序每两个整数为一格：格子 ID、参数。".into());
        }
        if let Some(ft) = dominant_ft
            && let Some(curated) = curated_file_type_comment(norm, ft)
        {
            return Some(curated.to_owned());
        }
        let entries = self.library.get(norm)?;
        if let Some(ft) = dominant_ft {
            if let Some(hit) = best_entry(
                entries
                    .iter()
                    .filter(|e| e.file_type == Some(ft) && !is_dirty_library_entry(norm, ft, e)),
            ) {
                return Some(hit.comment.clone());
            }
            if let Some(hit) = best_entry(entries.iter().filter(|e| e.file_type.is_none())) {
                return Some(hit.comment.clone());
            }
            return None;
        }
        if let Some(hit) = best_entry(entries.iter().filter(|e| e.file_type.is_none())) {
            return Some(hit.comment.clone());
        }
        best_entry(entries.iter()).map(|e| e.comment.clone())
    }

    /// Resolves comments for all tags in a specific file using path-inferred + voted FileType.
    pub fn resolve_for_file(
        &self,
        path_lower: &str,
        version_key: &str,
        tags: &[String],
        native_map: &HashMap<String, Vec<NativeComment>>,
    ) -> Vec<ResolvedTag> {
        self.resolve_for_file_with(path_lower, version_key, tags, |norm| {
            native_map.get(norm).cloned().unwrap_or_default()
        })
    }

    /// Same as `resolve_for_file`, accepting an extension-scoped native comment lookup.
    pub fn resolve_for_file_with(
        &self,
        path_lower: &str,
        version_key: &str,
        tags: &[String],
        native_for_tag: impl Fn(&str) -> Vec<NativeComment>,
    ) -> Vec<ResolvedTag> {
        let path_ext = extract_path_ext(path_lower);
        let path_ft =
            infer_file_type_from_path(path_lower).filter(|&ft| self.has_library_file_type(ft));
        let dominant_ft = path_ft.or_else(|| self.vote_file_type(tags));
        let prase_dic = get_prase_dic(path_lower);

        let mut out = Vec::with_capacity(tags.len());
        let mut seen = HashSet::with_capacity(tags.len());

        for raw_tag in tags {
            let norm = normalize_tag(raw_tag);
            if norm.is_empty() || !seen.insert(norm.clone()) {
                continue;
            }
            let display_tag = if raw_tag.starts_with('[') && raw_tag.ends_with(']') {
                raw_tag.clone()
            } else {
                format!("[{norm}]")
            };
            let user_comment = self.lookup_user_comment(version_key, path_ext, &norm);
            let library_comment = self.pick_library_comment(&norm, dominant_ft, path_ext);
            let prase_comment = prase_dic.and_then(|dic| {
                dic.get(&display_tag)
                    .or_else(|| dic.get(raw_tag))
                    .map(|info| info.description.clone())
                    .filter(|s| !s.is_empty())
            });
            let native_comments = native_for_tag(&norm);

            out.push(ResolvedTag {
                tag: display_tag,
                norm,
                user_comment,
                library_comment,
                prase_comment,
                native_comments,
            });
        }
        out
    }

    /// Resolves a single tag in the context of an optional active file path.
    pub fn resolve_single_for_path(
        &self,
        path_lower: Option<&str>,
        version_key: &str,
        norm_or_tag: &str,
        native_comments: Vec<NativeComment>,
    ) -> ResolvedTag {
        let norm = normalize_tag(norm_or_tag);
        let display_tag = format!("[{norm}]");
        let path_ext = path_lower.and_then(extract_path_ext);
        let dominant_ft = path_lower.and_then(infer_file_type_from_path);
        let user_comment = self.lookup_user_comment(version_key, path_ext, &norm);
        let library_comment = self.pick_library_comment(&norm, dominant_ft, path_ext);
        let prase_comment = path_lower
            .and_then(get_prase_dic)
            .and_then(|dic| dic.get(&display_tag))
            .map(|info| info.description.clone())
            .filter(|s| !s.is_empty());
        ResolvedTag {
            tag: display_tag,
            norm,
            user_comment,
            library_comment,
            prase_comment,
            native_comments,
        }
    }

    /// Resolves a single tag for the archive-wide tag dictionary view.
    pub fn resolve_single(
        &self,
        version_key: &str,
        norm_or_tag: &str,
        native_map: &HashMap<String, Vec<NativeComment>>,
    ) -> ResolvedTag {
        let norm = normalize_tag(norm_or_tag);
        let native_comments = native_map.get(&norm).cloned().unwrap_or_default();
        self.resolve_single_for_path(None, version_key, &norm, native_comments)
    }
}

/// Extracts a clean, human-readable single-line summary from a tag bookmark comment,
/// skipping decorative dividers, tag echoes, and placeholder strings.
pub fn clean_bookmark_summary(s: &str, max_chars: usize) -> Option<String> {
    let chosen = s
        .split(['\r', '\n'])
        .filter(|line| super::summary::enum_row(line).is_none())
        .map(strip_leading_tag_and_slashes)
        .find(|l| !l.is_empty() && !is_divider_line(l))?;

    let cleaned = chosen
        .trim_matches(|c| matches!(c, '=' | '-' | '*' | '~' | '─' | '━'))
        .trim();
    if is_placeholder_comment(cleaned) {
        return None;
    }
    let count = cleaned.chars().count();
    if count <= max_chars {
        Some(cleaned.to_owned())
    } else {
        let mut out: String = cleaned.chars().take(max_chars).collect();
        out.push('…');
        Some(out)
    }
}

fn strip_leading_tag_and_slashes(raw: &str) -> &str {
    let mut s = raw.trim().trim_start_matches('/').trim();
    if s.starts_with('[')
        && let Some(close) = s.find(']')
        && (2..=64).contains(&close)
    {
        s = s[close + 1..].trim().trim_start_matches('/').trim();
    }
    if let Some((before, after)) = s.split_once("//") {
        let b = before.trim();
        let a = after.trim();
        if !a.is_empty() && !b.chars().any(|c| (c as u32) >= 0x2E80) {
            s = a;
        }
    }
    if is_placeholder_comment(s) {
        return "";
    }
    s
}

fn is_divider_line(line: &str) -> bool {
    let total = line.chars().count();
    if total < 4 {
        return false;
    }
    let deco = line
        .chars()
        .filter(|c| matches!(c, '=' | '-' | '_' | '*' | '~' | '─' | '━' | '═'))
        .count();
    deco * 2 >= total
}

fn compute_file_types_mask(library: &HashMap<String, Vec<TagEntry>>) -> u64 {
    let mut mask = 0u64;
    for entries in library.values() {
        for e in entries {
            if let Some(ft) = e.file_type
                && (0..64).contains(&ft)
            {
                mask |= 1u64 << ft;
            }
        }
    }
    mask
}

fn curated_file_type_comment(norm: &str, ft: i32) -> Option<&'static str> {
    match (norm, ft) {
        ("type", 15) => {
            Some("技能类型\n`[active]` 主动技能\n`[passive]` 被动技能\n`[passive object]` 被动对象")
        }
        ("type", 22) => {
            Some("商店类型\n`[etc shop]` 杂货店\n`[weapon shop]` 武器店\n`[armor shop]` 防具店")
        }
        ("type", 10) => Some("地图区域类型"),
        ("passive object", 10) => {
            Some("被动对象：编号、X、Y、Z\n编号对应被动对象索引中的 .obj 脚本。")
        }
        ("special passive object", 10) => {
            Some("特殊被动对象：编号、X、Y、Z、事件数\n事件参数随类型变化，不属于下一个对象。")
        }
        ("monster" | "monster condition", 10) => Some(
            "怪物：编号、自动等级、等级值、X、Y、Z、随机掉落次数、指定掉落次数、生成方式、类型\n自动等级开启时等级值为修正量，否则为绝对等级。\n[fixed] 固定一只；[half] 按队伍人数折半向上取整；[ratio] 按队伍人数。\n[normal] 普通；[boss] 首领；[champion] 精英和 [super champion] 超级精英后接词缀数量及列表。",
        ),
        ("npc", 10) => Some("地图 NPC：编号、朝向、X、Y、Z（早期格式可省略 Z）"),
        ("type", 0) => Some("装备效果 / 触发类型"),
        ("type", 3) => Some("消耗品类型"),
        ("type", 11) => Some("怪物类型"),
        ("type", 24) => Some("NPC 类型"),
        ("type", 30) => Some("宠物类型"),
        ("type", 6) => Some("地下城类型"),
        ("icon", 15) => Some("技能图标（NPK 中 IMG 路径与帧号）"),
        ("maximum level", 15) => Some("技能最高可学习等级"),
        ("name", 15) => Some("技能名称"),
        ("name", 11) => Some("怪物名称"),
        ("name", 24) => Some("NPC 名称"),
        ("name", 14) => Some("任务名称"),
        ("name", 6) => Some("地下城名称"),
        ("name", 30) => Some("宠物名称"),
        _ => None,
    }
}

fn is_dirty_library_entry(norm: &str, ft: i32, e: &TagEntry) -> bool {
    if is_placeholder_comment(&e.comment) {
        return true;
    }
    norm == "type" && ft != 14 && e.comment.contains("任务完成条件")
}

fn is_placeholder_comment(s: &str) -> bool {
    let t = s.trim();
    t.is_empty() || (t.contains("待翻译") && t.chars().count() <= 16)
}

fn best_entry<'a>(iter: impl Iterator<Item = &'a TagEntry>) -> Option<&'a TagEntry> {
    let mut best: Option<(&'a TagEntry, i32)> = None;
    for e in iter {
        if is_placeholder_comment(&e.comment) {
            continue;
        }
        let score = comment_quality_score(&e.section, &e.comment);
        if best.is_none_or(|(_, bs)| score > bs) {
            best = Some((e, score));
        }
    }
    best.map(|(e, _)| e)
}

fn comment_quality_score(section: &str, comment: &str) -> i32 {
    let t = comment.trim();
    if t.is_empty() {
        return -1000;
    }
    let norm_sec = normalize_tag(section);
    let norm_cmt = normalize_tag(t);
    if norm_cmt == norm_sec || norm_cmt.trim_end_matches('.') == norm_sec {
        return -100;
    }
    let cjk = t
        .chars()
        .filter(|&c| matches!(c, '\u{4E00}'..='\u{9FFF}'))
        .count() as i32;
    let ascii_alpha = t.chars().filter(|c| c.is_ascii_alphabetic()).count() as i32;
    let mut score = cjk * 4;
    if cjk > 0 {
        score += 20;
    }
    if ascii_alpha > 4 && cjk < 6 {
        score -= 12;
    }
    score + (t.chars().count().min(120) as i32 / 8)
}

fn parse_library_line(line: &str) -> Option<(String, TagEntry)> {
    if line.is_empty() {
        return None;
    }
    let parts: Vec<&str> = line.split('\t').collect();
    if parts.len() < 4 {
        return None;
    }
    let section = unescape_tsv(parts[0]);
    let norm = normalize_tag(&section);
    if norm.is_empty() {
        return None;
    }
    let comment_type = parts[1].trim().parse::<u8>().unwrap_or(0);
    let file_type = parts[2].trim().parse::<i32>().ok();
    let comment = unescape_tsv(parts[3]);
    let authors = parts.get(4).map(|s| unescape_tsv(s)).unwrap_or_default();
    Some((
        norm,
        TagEntry {
            section,
            comment_type,
            file_type,
            comment,
            authors,
        },
    ))
}

fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('n') => out.push('\n'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

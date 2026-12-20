// SPDX-License-Identifier: GPL-3.0-only
//! `.lst` registry parsing, duplicate/missing-target inspection, and lossless line fixes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;

use super::paths::looks_like_path;
use super::syntax::{TokenKind, visit_lst_line, whole_number};
use crate::core::archive::classic::tables::{
    is_backup_lst_path, is_non_file_index_lst, is_regional_lst_suffix,
};

/// Returns `true` for canonical (`*.lst`) and regional (`*.lst.chi`, `*.lst.jap`, `*.lst.kor`, etc.)
/// registry file paths. Excludes backup suffixes such as `.lst.bak` or `.lst.old`.
pub fn is_lst_path(path: &str) -> bool {
    let lower = path.trim().replace('\\', "/").to_ascii_lowercase();
    if is_backup_lst_path(&lower) {
        return false;
    }
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if name.ends_with(".lst") {
        return true;
    }
    if let Some((_, suffix)) = name.rsplit_once(".lst.") {
        return is_regional_lst_suffix(suffix);
    }
    false
}

fn looks_like_lst_file_ref(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.contains(['\r', '\n']) {
        return false;
    }
    if looks_like_path(s) {
        return true;
    }
    // Also accept any `stem.ext` with a short ASCII alphanumeric extension (e.g. `.cre`, `.shp`, `.opt`).
    if let Some((stem, ext)) = s.rsplit_once('.') {
        return !stem.is_empty()
            && !stem.contains(' ')
            && (2..=5).contains(&ext.len())
            && ext.as_bytes()[0].is_ascii_alphabetic()
            && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    }
    false
}

/// A single `(ID, path)` registration parsed from a `.lst` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LstEntry {
    pub id: i32,
    pub raw_path: String,
    /// Normalized expected archive path (lowercase, `/` separators, relative to the `.lst` dir).
    pub expected_path: String,
    pub id_line: usize,
    pub path_line: usize,
    pub id_range: Range<usize>,
    pub path_token_range: Range<usize>,
    /// Byte range of the inner path text (excluding surrounding quotes) on `path_line`.
    pub path_inner_range: Range<usize>,
    pub comment: Option<String>,
    pub shares_id_line: bool,
    pub shares_path_line: bool,
}

impl LstEntry {
    pub fn start_line(&self) -> usize {
        self.id_line.min(self.path_line)
    }

    pub fn end_line(&self) -> usize {
        self.id_line.max(self.path_line)
    }

    pub fn line_label(&self) -> String {
        if self.id_line == self.path_line {
            format!("L{}", self.path_line + 1)
        } else {
            format!("L{}-L{}", self.start_line() + 1, self.end_line() + 1)
        }
    }
}

/// A group of `.lst` entries pointing to the same normalized item/script path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicatePathGroup {
    pub expected_path: String,
    pub display_path: String,
    pub entry_indices: Vec<usize>,
    pub missing_target: bool,
}

/// A group of `.lst` entries sharing the same numeric ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateIdGroup {
    pub id: i32,
    pub entry_indices: Vec<usize>,
}

/// A `.lst` entry whose resolved target file does not exist in the opened archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingEntry {
    pub entry_index: usize,
    pub expected_path: String,
    /// First missing parent directory inside the archive, if the parent folder is also absent.
    pub missing_dir: Option<String>,
    /// Suggested relative path when the author accidentally duplicated the `.lst` directory prefix.
    pub duplicate_prefix_fix: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LstIssueSeverity {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LstLineIssue {
    pub line: usize,
    pub severity: LstIssueSeverity,
    pub message: String,
    pub badge: String,
}

/// Complete audit report for a single `.lst` file against the currently opened archive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LstAuditReport {
    pub lst_path: String,
    pub entries: Vec<LstEntry>,
    pub duplicate_paths: Vec<DuplicatePathGroup>,
    pub duplicate_ids: Vec<DuplicateIdGroup>,
    pub missing_entries: Vec<MissingEntry>,
}

impl LstAuditReport {
    pub fn has_issues(&self) -> bool {
        !self.duplicate_paths.is_empty()
            || !self.duplicate_ids.is_empty()
            || !self.missing_entries.is_empty()
    }

    pub fn extra_duplicate_path_count(&self) -> usize {
        self.duplicate_paths
            .iter()
            .map(|g| g.entry_indices.len().saturating_sub(1))
            .sum()
    }

    pub fn fixable_prefix_count(&self) -> usize {
        self.missing_entries
            .iter()
            .filter(|m| m.duplicate_prefix_fix.is_some())
            .count()
    }

    /// Compact badge label for the document bar (e.g., `"重复 1 · 缺失 1"`).
    pub fn compact_badge(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !self.duplicate_paths.is_empty() {
            parts.push(format!("重复 {}", self.duplicate_paths.len()));
        }
        if !self.missing_entries.is_empty() {
            parts.push(format!("缺失 {}", self.missing_entries.len()));
        }
        if !self.duplicate_ids.is_empty() {
            parts.push(format!("重号 {}", self.duplicate_ids.len()));
        }
        (!parts.is_empty()).then(|| parts.join(" · "))
    }

    /// Builds merged per-line diagnostic annotations for highlighting in `CodeEditor`.
    pub fn line_issues(&self) -> Vec<LstLineIssue> {
        if !self.has_issues() {
            return Vec::new();
        }
        let mut by_line: BTreeMap<usize, (LstIssueSeverity, Vec<String>, Vec<String>)> =
            BTreeMap::new();
        let mut add = |line: usize, severity: LstIssueSeverity, msg: String, badge: String| {
            let slot = by_line
                .entry(line)
                .or_insert_with(|| (severity, Vec::new(), Vec::new()));
            if severity == LstIssueSeverity::Error {
                slot.0 = LstIssueSeverity::Error;
            }
            if !slot.1.contains(&msg) {
                slot.1.push(msg);
            }
            if !badge.is_empty() && !slot.2.contains(&badge) {
                slot.2.push(badge);
            }
        };

        for missing in &self.missing_entries {
            let entry = &self.entries[missing.entry_index];
            let (msg, badge) = if let Some(fix) = &missing.duplicate_prefix_fix {
                (
                    format!(
                        "该文件/文件夹不存在：PVF 中未找到 {}（重复包含目录前缀，建议改为 {}）",
                        missing.expected_path, fix
                    ),
                    format!("该文件/文件夹不存在 · 建议改为 {fix}"),
                )
            } else if let Some(dir) = &missing.missing_dir {
                (
                    format!(
                        "该文件/文件夹不存在：PVF 中不存在目录 {} 及文件 {}",
                        dir, missing.expected_path
                    ),
                    "该文件/文件夹不存在".to_owned(),
                )
            } else {
                (
                    format!(
                        "该文件/文件夹不存在：PVF 中未找到文件 {}",
                        missing.expected_path
                    ),
                    "该文件不存在".to_owned(),
                )
            };
            if entry.id_line != entry.path_line {
                add(
                    entry.id_line,
                    LstIssueSeverity::Error,
                    msg.clone(),
                    String::new(),
                );
            }
            add(entry.path_line, LstIssueSeverity::Error, msg, badge);
        }

        for group in &self.duplicate_paths {
            let unique_ids: Vec<i32> = {
                let mut ids = Vec::new();
                for &idx in &group.entry_indices {
                    let id = self.entries[idx].id;
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
                ids
            };
            let id_list = format_id_list(&unique_ids, 6);
            let line_list = format_line_list(
                group
                    .entry_indices
                    .iter()
                    .map(|&idx| self.entries[idx].path_line + 1),
                6,
            );
            for &idx in &group.entry_indices {
                let entry = &self.entries[idx];
                let other_ids: Vec<i32> = unique_ids
                    .iter()
                    .copied()
                    .filter(|&id| id != entry.id)
                    .collect();
                let (msg, badge) = if other_ids.is_empty() {
                    (
                        format!(
                            "重复注册物品：{} 在本列表中重复出现 {} 次（ID {}，第 {} 行）",
                            group.display_path,
                            group.entry_indices.len(),
                            entry.id,
                            line_list
                        ),
                        format!("重复注册 · 共 {} 条", group.entry_indices.len()),
                    )
                } else {
                    let others = format_id_list(&other_ids, 3);
                    (
                        format!(
                            "重复注册物品：{} 注册了多个 ID（{}，第 {} 行）",
                            group.display_path, id_list, line_list
                        ),
                        if other_ids.len() == 1 {
                            format!("重复注册 · 同物品 ID {}", other_ids[0])
                        } else {
                            format!("重复注册 · 另有 ID {others}")
                        },
                    )
                };
                if entry.id_line != entry.path_line {
                    add(
                        entry.id_line,
                        LstIssueSeverity::Warning,
                        msg.clone(),
                        String::new(),
                    );
                }
                add(entry.path_line, LstIssueSeverity::Warning, msg, badge);
            }
        }

        for group in &self.duplicate_ids {
            // Skip duplicate-ID warning when every entry in this ID group points to the exact
            // same path (already reported in duplicate_paths with full context).
            let distinct_paths: HashMap<&str, ()> = group
                .entry_indices
                .iter()
                .map(|&idx| (self.entries[idx].expected_path.as_str(), ()))
                .collect();
            let line_list = format_line_list(
                group
                    .entry_indices
                    .iter()
                    .map(|&idx| self.entries[idx].path_line + 1),
                6,
            );
            for &idx in &group.entry_indices {
                let entry = &self.entries[idx];
                let msg = if distinct_paths.len() > 1 {
                    format!(
                        "重复编号：ID {} 被用于 {} 个不同路径（第 {} 行）",
                        group.id,
                        distinct_paths.len(),
                        line_list
                    )
                } else {
                    format!(
                        "重复编号：ID {} 在本列表中出现 {} 次（第 {} 行）",
                        group.id,
                        group.entry_indices.len(),
                        line_list
                    )
                };
                let badge = format!("重复 ID {}", group.id);
                if entry.id_line != entry.path_line {
                    add(
                        entry.id_line,
                        LstIssueSeverity::Error,
                        msg.clone(),
                        String::new(),
                    );
                }
                add(entry.path_line, LstIssueSeverity::Error, msg, badge);
            }
        }

        by_line
            .into_iter()
            .map(|(line, (severity, msgs, badges))| LstLineIssue {
                line,
                severity,
                message: msgs.join("\n"),
                badge: badges.join(" · "),
            })
            .collect()
    }
}

/// Audits `.lst` content lines against archive file/directory existence checks.
pub fn audit_lst_lines<S: AsRef<str>>(
    lst_path: &str,
    lines: &[S],
    exists: impl Fn(&str) -> bool,
    dir_exists: impl Fn(&str) -> bool,
) -> LstAuditReport {
    let lst_norm = normalize_archive_slash(lst_path);
    if is_non_file_index_lst(&lst_norm) {
        return LstAuditReport {
            lst_path: lst_norm,
            ..Default::default()
        };
    }
    let (lst_dir, lst_stem) = registry_location(&lst_norm);

    let Some(mut entries) = parse_lst_lines(lines) else {
        return LstAuditReport {
            lst_path: lst_norm,
            ..Default::default()
        };
    };
    if !entries.is_empty() && !entries.iter().any(|e| looks_like_lst_file_ref(&e.raw_path)) {
        return LstAuditReport {
            lst_path: lst_norm,
            ..Default::default()
        };
    }

    let mut missing_entries = Vec::new();
    let mut missing_set: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut resolved_relative_count = 0usize;
    for (idx, entry) in entries.iter_mut().enumerate() {
        let explicit_dir = entry.raw_path.ends_with(['/', '\\']);
        let target_exists = |path: &str| {
            if explicit_dir {
                dir_exists(path)
            } else {
                exists(path)
            }
        };
        let resolved = resolve_lst_target(
            lst_dir,
            lst_stem,
            &entry.raw_path,
            &target_exists,
            &dir_exists,
        );
        entry.expected_path = resolved.expected_path;
        if resolved.exists {
            if resolved.used_lst_dir {
                resolved_relative_count += 1;
            }
        } else {
            missing_set.insert(idx);
            missing_entries.push(MissingEntry {
                entry_index: idx,
                expected_path: entry.expected_path.clone(),
                missing_dir: resolved.missing_dir,
                duplicate_prefix_fix: resolved.duplicate_prefix_fix,
            });
        }
    }

    // Some modern `.lst` files placed inside a subdirectory (e.g. `dmarket/avatarsetlist.lst`)
    // intentionally store root-relative paths starting with `{lst_dir}/` for every entry rather
    // than accidentally duplicating the prefix on one row. When zero entries resolve relative to
    // `lst_dir` and all resolvable rows exist at archive root with that prefix, treat the file
    // as root-relative instead of flagging false-positive missing/prefix errors.
    let leaf_dir = lst_dir.rsplit('/').next().unwrap_or(lst_dir);
    let is_canonical_dir_lst = !leaf_dir.is_empty() && lst_stem == leaf_dir;
    let dir_prefix = format!("{lst_dir}/");
    let all_prefixed_with_lst_dir = !entries.is_empty()
        && entries.iter().all(|e| {
            let norm = normalize_rel_path(
                e.raw_path
                    .trim()
                    .replace('\\', "/")
                    .to_ascii_lowercase()
                    .trim_start_matches('/'),
            );
            norm.starts_with(&dir_prefix)
        });
    if !lst_dir.is_empty()
        && lst_dir != "list"
        && !is_canonical_dir_lst
        && resolved_relative_count == 0
        && all_prefixed_with_lst_dir
        && !missing_entries.is_empty()
        && missing_entries
            .iter()
            .any(|m| m.duplicate_prefix_fix.is_some())
    {
        let mut remaining_missing = Vec::new();
        for mut missing in missing_entries {
            let norm = normalize_rel_path(
                entries[missing.entry_index]
                    .raw_path
                    .trim()
                    .replace('\\', "/")
                    .to_ascii_lowercase()
                    .trim_start_matches('/'),
            );
            entries[missing.entry_index].expected_path = norm.clone();
            if missing.duplicate_prefix_fix.is_some() {
                missing_set.remove(&missing.entry_index);
            } else {
                missing.expected_path = norm;
                remaining_missing.push(missing);
            }
        }
        missing_entries = remaining_missing;
    }

    // Borrow `&str` from `entries` and allocate `Vec<usize>` ONLY for actual duplicates.
    let mut first_by_path: HashMap<&str, usize> = HashMap::with_capacity(entries.len());
    let mut dup_by_path: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut first_by_id: HashMap<i32, usize> = HashMap::with_capacity(entries.len());
    let mut dup_by_id: HashMap<usize, Vec<usize>> = HashMap::new();

    for (idx, entry) in entries.iter().enumerate() {
        use std::collections::hash_map::Entry;
        match first_by_path.entry(entry.expected_path.as_str()) {
            Entry::Vacant(v) => {
                v.insert(idx);
            }
            Entry::Occupied(o) => {
                let first = *o.get();
                dup_by_path
                    .entry(first)
                    .or_insert_with(|| vec![first])
                    .push(idx);
            }
        }
        match first_by_id.entry(entry.id) {
            Entry::Vacant(v) => {
                v.insert(idx);
            }
            Entry::Occupied(o) => {
                let first = *o.get();
                dup_by_id
                    .entry(first)
                    .or_insert_with(|| vec![first])
                    .push(idx);
            }
        }
    }

    let mut duplicate_paths: Vec<DuplicatePathGroup> = dup_by_path
        .into_values()
        .map(|entry_indices| {
            let first = &entries[entry_indices[0]];
            let expected_path = first.expected_path.clone();
            let display_path = first.raw_path.clone();
            let missing_target = entry_indices.iter().any(|idx| missing_set.contains(idx));
            DuplicatePathGroup {
                expected_path,
                display_path,
                entry_indices,
                missing_target,
            }
        })
        .collect();
    duplicate_paths.sort_by_key(|g| g.entry_indices[0]);

    let mut duplicate_ids: Vec<DuplicateIdGroup> = dup_by_id
        .into_values()
        .map(|entry_indices| DuplicateIdGroup {
            id: entries[entry_indices[0]].id,
            entry_indices,
        })
        .collect();
    duplicate_ids.sort_by_key(|g| g.entry_indices[0]);

    LstAuditReport {
        lst_path: lst_norm,
        entries,
        duplicate_paths,
        duplicate_ids,
        missing_entries,
    }
}

/// Convenience wrapper for auditing a raw `.lst` text string.
pub fn audit_lst_text(
    lst_path: &str,
    text: &str,
    exists: impl Fn(&str) -> bool,
    dir_exists: impl Fn(&str) -> bool,
) -> LstAuditReport {
    let lines: Vec<&str> = split_buffer_lines(text).map(|(body, _)| body).collect();
    audit_lst_lines(lst_path, &lines, exists, dir_exists)
}

/// Applies user-selected removals and duplicated-prefix path fixes to `.lst` text while
/// preserving line endings, comments, and all untouched entries.
pub fn apply_lst_fixes(
    text: &str,
    report: &LstAuditReport,
    remove_indices: &BTreeSet<usize>,
    prefix_fix_indices: &BTreeSet<usize>,
) -> String {
    if remove_indices.is_empty() && prefix_fix_indices.is_empty() {
        return text.to_owned();
    }

    // Collect whole-line removals, partial-line span removals (when multiple entries share a line),
    // and inner-path replacements.
    let mut line_entry_counts: HashMap<usize, usize> = HashMap::new();
    for entry in &report.entries {
        *line_entry_counts.entry(entry.id_line).or_default() += 1;
        if entry.path_line != entry.id_line {
            *line_entry_counts.entry(entry.path_line).or_default() += 1;
        }
    }

    let mut removed_on_line: HashMap<usize, usize> = HashMap::new();
    let mut span_removals: HashMap<usize, Vec<Range<usize>>> = HashMap::new();
    for &idx in remove_indices {
        let Some(entry) = report.entries.get(idx) else {
            continue;
        };
        *removed_on_line.entry(entry.id_line).or_default() += 1;
        if entry.path_line != entry.id_line {
            *removed_on_line.entry(entry.path_line).or_default() += 1;
        }
        if entry.id_line == entry.path_line {
            if entry.shares_id_line {
                let start = entry.id_range.start.min(entry.path_token_range.start);
                let end = entry.id_range.end.max(entry.path_token_range.end);
                span_removals
                    .entry(entry.id_line)
                    .or_default()
                    .push(start..end);
            }
        } else {
            if entry.shares_id_line {
                span_removals
                    .entry(entry.id_line)
                    .or_default()
                    .push(entry.id_range.clone());
            }
            if entry.shares_path_line {
                span_removals
                    .entry(entry.path_line)
                    .or_default()
                    .push(entry.path_token_range.clone());
            }
        }
    }

    let mut drop_lines: BTreeSet<usize> = BTreeSet::new();
    for (&line, &removed) in &removed_on_line {
        if line_entry_counts.get(&line).copied().unwrap_or(0) <= removed {
            drop_lines.insert(line);
            span_removals.remove(&line);
        }
    }

    let fix_map: HashMap<usize, &str> = report
        .missing_entries
        .iter()
        .filter(|m| {
            prefix_fix_indices.contains(&m.entry_index) && !remove_indices.contains(&m.entry_index)
        })
        .filter_map(|m| Some((m.entry_index, m.duplicate_prefix_fix.as_deref()?)))
        .collect();
    let mut line_replacements: HashMap<usize, Vec<(Range<usize>, &str)>> = HashMap::new();
    for (entry_idx, fix) in fix_map {
        if let Some(entry) = report.entries.get(entry_idx) {
            line_replacements
                .entry(entry.path_line)
                .or_default()
                .push((entry.path_inner_range.clone(), fix));
        }
    }

    let mut out = String::with_capacity(text.len());
    for (line_idx, (body, ending)) in split_buffer_lines(text).enumerate() {
        if drop_lines.contains(&line_idx) {
            continue;
        }
        let edits = line_replacements.get(&line_idx);
        let spans = span_removals.get(&line_idx);
        if edits.is_none() && spans.is_none() {
            out.push_str(body);
            out.push_str(ending);
            continue;
        }

        let mut ops: Vec<(Range<usize>, &str)> = Vec::new();
        if let Some(edits) = edits {
            ops.extend(edits.iter().cloned());
        }
        if let Some(spans) = spans {
            for span in spans {
                let expanded = expand_span_ws(body, span.clone());
                ops.push((expanded, ""));
            }
        }
        ops.sort_by_key(|(r, _)| (r.start, r.end));

        let mut rebuilt = String::with_capacity(body.len());
        let mut cursor = 0usize;
        for (range, replacement) in ops {
            let mut start = range.start.min(body.len());
            let end = range.end.min(body.len());
            if replacement.is_empty() && start < cursor && cursor < end {
                start = cursor;
            }
            if start < cursor || start > end {
                continue;
            }
            rebuilt.push_str(&body[cursor..start]);
            rebuilt.push_str(replacement);
            cursor = end;
        }
        rebuilt.push_str(&body[cursor..]);

        // If span deletion left only whitespace on a previously non-empty line, omit the line.
        if spans.is_some() && rebuilt.trim().is_empty() {
            continue;
        }
        out.push_str(rebuilt.trim_end_matches([' ', '\t']));
        out.push_str(ending);
    }

    // Handle trailing empty input cleanly.
    if text.is_empty() {
        return String::new();
    }
    out
}

/// Splits `text` into `(line_body, line_ending)` pairs using the exact `\r\n` / `\r` / `\n`
/// semantics of `TextBuffer::from_text`.
fn split_buffer_lines(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let start = pos;
        while pos < bytes.len() {
            if bytes[pos] == b'\r' {
                let body = &text[start..pos];
                pos += 1;
                if pos < bytes.len() && bytes[pos] == b'\n' {
                    pos += 1;
                    return Some((body, "\r\n"));
                }
                return Some((body, "\r"));
            }
            if bytes[pos] == b'\n' {
                let body = &text[start..pos];
                pos += 1;
                return Some((body, "\n"));
            }
            pos += 1;
        }
        done = true;
        Some((&text[start..], ""))
    })
}

fn expand_span_ws(line: &str, range: Range<usize>) -> Range<usize> {
    let bytes = line.as_bytes();
    let mut start = range.start.min(bytes.len());
    let mut end = range.end.min(bytes.len());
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

struct PendingId {
    id: i32,
    line: usize,
    range: Range<usize>,
}

struct PendingPath {
    raw: String,
    token_range: Range<usize>,
    inner_range: Range<usize>,
}

/// Fast single-pass byte scanner for the 99%+ common `.lst` lines (empty/comment/header,
/// `id \t `path` [// comment]`, standalone `id`, or standalone `` `path` `` paired with `pending_id`).
/// Returns `true` if the line was handled without needing the tokenizer.
#[inline]
fn try_parse_fast_lst_line(
    slice: &str,
    scan_start: usize,
    line_idx: usize,
    pending_id: &mut Option<PendingId>,
    entries: &mut Vec<LstEntry>,
) -> bool {
    let bytes = slice.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    if i >= len {
        return true;
    }
    // Comment-only line
    if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
        return true;
    }
    // Header `#PVF_File`
    if bytes[i] == b'#' && slice[i..].starts_with("#PVF_File") {
        let end = i + "#PVF_File".len();
        if end == len || bytes[end].is_ascii_whitespace() {
            let rest = slice[end..].trim_start();
            if rest.is_empty() || rest.starts_with("//") {
                *pending_id = None;
                return true;
            }
        }
        return false;
    }
    // A leading bracket may introduce a tag, so let the tokenizer check it.
    if bytes[i] == b'[' {
        return false;
    }

    // Case A: Starts with a backtick string `` `path` `` paired with `pending_id` (Structured 2-line layout).
    if bytes[i] == b'`' {
        let Some(rel_close) = bytes[i + 1..].iter().position(|&b| b == b'`') else {
            return false;
        };
        let q_open = i;
        let q_close = i + 1 + rel_close;
        let mut tail = q_close + 1;
        while tail < len && matches!(bytes[tail], b' ' | b'\t') {
            tail += 1;
        }
        let comment = if tail == len {
            None
        } else if bytes[tail] == b'/' && bytes.get(tail + 1) == Some(&b'/') {
            let c = slice[tail..].trim();
            (!c.is_empty()).then(|| c.to_owned())
        } else {
            // Trailing token (e.g. reversed `` `path` 10 `` or inline multi-pair) -> slow path.
            return false;
        };
        if let Some(pid) = pending_id.take() {
            let inner = &slice[q_open + 1..q_close];
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                let inner_off = inner.find(trimmed).unwrap_or(0);
                let inner_start = scan_start + q_open + 1 + inner_off;
                entries.push(LstEntry {
                    id: pid.id,
                    raw_path: trimmed.to_owned(),
                    expected_path: String::new(),
                    id_line: pid.line,
                    path_line: line_idx,
                    id_range: pid.range,
                    path_token_range: (scan_start + q_open)..(scan_start + q_close + 1),
                    path_inner_range: inner_start..(inner_start + trimmed.len()),
                    comment,
                    shares_id_line: false,
                    shares_path_line: false,
                });
            }
            return true;
        }
        return false;
    }

    // Case B: Starts with an integer `[+-]?\d+`.
    let id_start = i;
    if matches!(bytes[i], b'+' | b'-') {
        i += 1;
    }
    let digits_start = i;
    while i < len && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits_start {
        return false;
    }
    if i < len && !matches!(bytes[i], b' ' | b'\t' | b'`' | b'/') {
        return false;
    }
    let Ok(id) = slice[id_start..i].parse::<i32>() else {
        return false;
    };
    let id_end = i;
    while i < len && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    // Standalone ID line (`11` or `11 // comment`)
    if i == len || (bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/')) {
        *pending_id = Some(PendingId {
            id,
            line: line_idx,
            range: (scan_start + id_start)..(scan_start + id_end),
        });
        return true;
    }
    // Standard `id \t `path` [// comment]`
    if bytes[i] == b'`' {
        let Some(rel_close) = bytes[i + 1..].iter().position(|&b| b == b'`') else {
            return false;
        };
        let q_open = i;
        let q_close = i + 1 + rel_close;
        let mut tail = q_close + 1;
        while tail < len && matches!(bytes[tail], b' ' | b'\t') {
            tail += 1;
        }
        let comment = if tail == len {
            None
        } else if bytes[tail] == b'/' && bytes.get(tail + 1) == Some(&b'/') {
            let c = slice[tail..].trim();
            (!c.is_empty()).then(|| c.to_owned())
        } else {
            // Multiple pairs on same line -> slow path.
            return false;
        };
        *pending_id = None;
        let inner = &slice[q_open + 1..q_close];
        let trimmed = inner.trim();
        if !trimmed.is_empty() {
            let inner_off = inner.find(trimmed).unwrap_or(0);
            let inner_start = scan_start + q_open + 1 + inner_off;
            entries.push(LstEntry {
                id,
                raw_path: trimmed.to_owned(),
                expected_path: String::new(),
                id_line: line_idx,
                path_line: line_idx,
                id_range: (scan_start + id_start)..(scan_start + id_end),
                path_token_range: (scan_start + q_open)..(scan_start + q_close + 1),
                path_inner_range: inner_start..(inner_start + trimmed.len()),
                comment,
                shares_id_line: false,
                shares_path_line: false,
            });
        }
        return true;
    }
    false
}

fn parse_lst_lines<S: AsRef<str>>(lines: &[S]) -> Option<Vec<LstEntry>> {
    let mut entries = Vec::with_capacity(lines.len().min(4096));
    let mut pending_id: Option<PendingId> = None;
    let mut in_str = false;

    for (line_idx, raw_line) in lines.iter().enumerate() {
        let line = raw_line.as_ref();
        let scan_start = if line_idx == 0 {
            line.strip_prefix('\u{feff}')
                .map_or(0, |_| '\u{feff}'.len_utf8())
        } else {
            0
        };
        let slice = &line[scan_start..];
        if !in_str
            && try_parse_fast_lst_line(slice, scan_start, line_idx, &mut pending_id, &mut entries)
        {
            continue;
        }
        let mut line_comment: Option<String> = None;
        let mut pending_line_path: Option<PendingPath> = None;
        let mut pending_text: Option<Range<usize>> = None;
        let mut has_tag = false;
        let start_entries_len = entries.len();

        let next_in_str = visit_lst_line(slice, in_str, |tok| {
            let range = (tok.range.start + scan_start)..(tok.range.end + scan_start);
            let is_plain_text = tok.kind == TokenKind::Text
                || (tok.kind == TokenKind::Number && !whole_number(line, &range));
            if is_plain_text {
                if let Some(ref mut span) = pending_text
                    && span.end == range.start
                {
                    span.end = range.end;
                } else {
                    if let Some(span) = pending_text.take() {
                        let text = &line[span.clone()];
                        if !text.trim().is_empty() {
                            handle_plain_text_token(
                                text,
                                span.start,
                                line_idx,
                                &mut pending_id,
                                &mut pending_line_path,
                                &mut entries,
                            );
                        }
                    }
                    pending_text = Some(range);
                }
                return Ok(());
            }
            if let Some(span) = pending_text.take() {
                let text = &line[span.clone()];
                if !text.trim().is_empty() {
                    handle_plain_text_token(
                        text,
                        span.start,
                        line_idx,
                        &mut pending_id,
                        &mut pending_line_path,
                        &mut entries,
                    );
                }
            }
            let raw = &line[range.clone()];
            match tok.kind {
                TokenKind::Tag | TokenKind::CloseTag => {
                    has_tag = true;
                    return Err(());
                }
                TokenKind::Comment => {
                    let text = raw.trim();
                    if !text.is_empty() {
                        line_comment = Some(text.to_owned());
                    }
                }
                TokenKind::Header => {
                    pending_id = None;
                }
                TokenKind::Number => {
                    if let Ok(id) = raw.parse::<i32>() {
                        if let Some(path) = pending_line_path.take() {
                            entries.push(LstEntry {
                                id,
                                raw_path: path.raw,
                                expected_path: String::new(),
                                id_line: line_idx,
                                path_line: line_idx,
                                id_range: range,
                                path_token_range: path.token_range,
                                path_inner_range: path.inner_range,
                                comment: None,
                                shares_id_line: false,
                                shares_path_line: false,
                            });
                        } else {
                            pending_id = Some(PendingId {
                                id,
                                line: line_idx,
                                range,
                            });
                        }
                    }
                }
                TokenKind::Str => {
                    if !in_str
                        && let Some(quote) = raw.chars().next()
                        && let Some(inner) =
                            raw.strip_prefix(quote).and_then(|s| s.strip_suffix(quote))
                    {
                        let trimmed = inner.trim();
                        if !trimmed.is_empty() {
                            let inner_offset = inner.find(trimmed).unwrap_or(0);
                            let inner_start = range.start + 1 + inner_offset;
                            let inner_range = inner_start..(inner_start + trimmed.len());
                            if let Some(pid) = pending_id.take() {
                                entries.push(LstEntry {
                                    id: pid.id,
                                    raw_path: trimmed.to_owned(),
                                    expected_path: String::new(),
                                    id_line: pid.line,
                                    path_line: line_idx,
                                    id_range: pid.range,
                                    path_token_range: range,
                                    path_inner_range: inner_range,
                                    comment: None,
                                    shares_id_line: false,
                                    shares_path_line: false,
                                });
                            } else {
                                pending_line_path = Some(PendingPath {
                                    raw: trimmed.to_owned(),
                                    token_range: range,
                                    inner_range,
                                });
                            }
                        } else {
                            pending_id = None;
                        }
                    } else {
                        pending_id = None;
                    }
                }
                TokenKind::Text => unreachable!("handled above"),
                TokenKind::Link => {
                    pending_id = None;
                }
            }
            Ok(())
        });

        match next_in_str {
            Ok(quoted) => {
                if let Some(span) = pending_text.take() {
                    let text = &line[span.clone()];
                    if !text.trim().is_empty() {
                        handle_plain_text_token(
                            text,
                            span.start,
                            line_idx,
                            &mut pending_id,
                            &mut pending_line_path,
                            &mut entries,
                        );
                    }
                }
                in_str = quoted;
            }
            Err(()) if has_tag => return None,
            Err(()) => {}
        }

        if let Some(comment) = line_comment
            && entries.len() > start_entries_len
        {
            entries.last_mut().unwrap().comment = Some(comment);
        }
    }

    // Mark entries that share a physical line with another entry (rare inline multi-pair layout).
    // Entries are emitted in non-decreasing line order, so shared lines are always adjacent.
    for i in 1..entries.len() {
        let prev_id = entries[i - 1].id_line;
        let prev_path = entries[i - 1].path_line;
        let cur_id = entries[i].id_line;
        let cur_path = entries[i].path_line;
        if cur_id == prev_id || cur_id == prev_path {
            entries[i].shares_id_line = true;
            if prev_id == cur_id {
                entries[i - 1].shares_id_line = true;
            }
            if prev_path == cur_id {
                entries[i - 1].shares_path_line = true;
            }
        }
        if cur_path == prev_id || cur_path == prev_path {
            entries[i].shares_path_line = true;
            if prev_id == cur_path {
                entries[i - 1].shares_id_line = true;
            }
            if prev_path == cur_path {
                entries[i - 1].shares_path_line = true;
            }
        }
    }

    Some(entries)
}

/// Handles unquoted path tokens in plain-text `.lst` variants.
fn handle_plain_text_token(
    raw: &str,
    base_offset: usize,
    line_idx: usize,
    pending_id: &mut Option<PendingId>,
    pending_line_path: &mut Option<PendingPath>,
    entries: &mut Vec<LstEntry>,
) {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let path = &raw[start..i];
        if path.starts_with(['\'', '"']) || !looks_like_lst_file_ref(path) {
            continue;
        }
        let trimmed = path.trim();
        let trim_off = path.find(trimmed).unwrap_or(0);
        let token_range = (base_offset + start)..(base_offset + i);
        let inner_start = token_range.start + trim_off;
        let inner_range = inner_start..(inner_start + trimmed.len());
        if let Some(pid) = pending_id.take() {
            entries.push(LstEntry {
                id: pid.id,
                raw_path: trimmed.to_owned(),
                expected_path: String::new(),
                id_line: pid.line,
                path_line: line_idx,
                id_range: pid.range,
                path_token_range: token_range,
                path_inner_range: inner_range,
                comment: None,
                shares_id_line: false,
                shares_path_line: false,
            });
        } else {
            *pending_line_path = Some(PendingPath {
                raw: trimmed.to_owned(),
                token_range,
                inner_range,
            });
        }
    }
}

struct ResolvedTarget {
    expected_path: String,
    exists: bool,
    used_lst_dir: bool,
    missing_dir: Option<String>,
    duplicate_prefix_fix: Option<String>,
}

fn registry_location(path: &str) -> (&str, &str) {
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    (dir, file.split('.').next().unwrap_or(""))
}

/// Resolve one editor link with the same registry conventions as the LST checker.
pub(crate) fn resolve_lst_reference(
    lst_path: &str,
    raw: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<String> {
    let (dir, stem) = registry_location(lst_path.trim_start_matches('/'));
    let resolved = resolve_lst_target(dir, stem, raw, &exists, &|_| true);
    if resolved.exists {
        Some(resolved.expected_path)
    } else {
        // The checker can still suggest shortening a duplicated prefix.
        resolved
            .duplicate_prefix_fix
            .map(|_| normalize_rel_path(&normalize_archive_slash(raw)))
    }
}

fn resolve_lst_target(
    lst_dir: &str,
    lst_stem: &str,
    raw_path: &str,
    exists: &impl Fn(&str) -> bool,
    dir_exists: &impl Fn(&str) -> bool,
) -> ResolvedTarget {
    let raw_trimmed = raw_path.trim();
    if raw_trimmed.starts_with(['/', '\\']) {
        let expected_path = normalize_rel_path(&normalize_archive_slash(raw_trimmed));
        return ResolvedTarget {
            exists: !expected_path.is_empty() && exists(&expected_path),
            expected_path,
            used_lst_dir: false,
            missing_dir: None,
            duplicate_prefix_fix: None,
        };
    }
    let raw_bytes = raw_trimmed.as_bytes();
    let is_clean_rel = !raw_bytes.is_empty()
        && !raw_bytes.ends_with(b"/")
        && !raw_bytes.contains(&b'\\')
        && !raw_trimmed.contains("//")
        && !raw_trimmed.contains("/.")
        && !raw_trimmed.starts_with('.');
    let is_list_registry = lst_dir == "list";

    // Modern DNF/DFO archives centralize `.lst` registries under `list/` (e.g.
    // `list/aicharacter.lst`, `list/equipment_expire.lst`), whose entries are either root-relative
    // or relative to the registry's canonical domain directory (e.g. `equipment/`).
    if is_list_registry {
        let root_path = if is_clean_rel {
            raw_trimmed.to_ascii_lowercase()
        } else {
            let cleaned = raw_trimmed.replace('\\', "/").to_ascii_lowercase();
            normalize_rel_path(cleaned.trim_start_matches('/'))
        };
        if !root_path.is_empty() && exists(&root_path) {
            return ResolvedTarget {
                expected_path: root_path,
                exists: true,
                used_lst_dir: false,
                missing_dir: None,
                duplicate_prefix_fix: None,
            };
        }
        let synth_lst_path = format!("list/{lst_stem}.lst");
        for domain in crate::core::archive::lst::list_registry_domain_dirs(&synth_lst_path) {
            let domain_joined = format!("{domain}/{root_path}");
            if !root_path.is_empty() && exists(&domain_joined) {
                return ResolvedTarget {
                    expected_path: domain_joined,
                    exists: true,
                    used_lst_dir: false,
                    missing_dir: None,
                    duplicate_prefix_fix: None,
                };
            }
        }
        let joined = if root_path.is_empty() {
            String::new()
        } else {
            format!("{lst_dir}/{root_path}")
        };
        if !joined.is_empty() && exists(&joined) {
            return ResolvedTarget {
                expected_path: joined,
                exists: true,
                used_lst_dir: true,
                missing_dir: None,
                duplicate_prefix_fix: None,
            };
        }
        let missing_dir = root_path
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .filter(|dir| !dir.is_empty() && !dir_exists(dir))
            .map(str::to_owned);
        return ResolvedTarget {
            expected_path: root_path,
            exists: false,
            used_lst_dir: false,
            missing_dir,
            duplicate_prefix_fix: None,
        };
    }

    let expected_path = if is_clean_rel {
        let mut buf = String::with_capacity(if lst_dir.is_empty() {
            raw_trimmed.len()
        } else {
            lst_dir.len() + 1 + raw_trimmed.len()
        });
        if !lst_dir.is_empty() {
            buf.push_str(lst_dir);
            buf.push('/');
        }
        for ch in raw_trimmed.chars() {
            buf.push(ch.to_ascii_lowercase());
        }
        buf
    } else {
        let cleaned = raw_trimmed.replace('\\', "/").to_ascii_lowercase();
        let stripped = cleaned.trim_start_matches('/');
        if lst_dir.is_empty() {
            normalize_rel_path(stripped)
        } else if cleaned.starts_with("../") || cleaned.starts_with("./") {
            normalize_rel_path(&format!("{lst_dir}/{cleaned}"))
        } else {
            normalize_rel_path(&format!("{lst_dir}/{stripped}"))
        }
    };

    if !expected_path.is_empty() && exists(&expected_path) {
        return ResolvedTarget {
            expected_path,
            exists: true,
            used_lst_dir: !lst_dir.is_empty(),
            missing_dir: None,
            duplicate_prefix_fix: None,
        };
    }

    let cleaned = raw_trimmed.replace('\\', "/").to_ascii_lowercase();
    let stripped = cleaned.trim_start_matches('/');
    let norm_stripped = normalize_rel_path(stripped);

    // Nested `.lst` files (e.g. `etc/customability/bakalsraid/bakalsraidweapon.lst` or
    // `etc/newrandomoption/equipmentspecificity/1_activestatus.lst`) may register paths
    // relative to any ancestor directory (not just the immediate parent or top-level dir).
    if !lst_dir.is_empty() {
        let mut ancestor = lst_dir;
        while let Some((parent, _)) = ancestor.rsplit_once('/') {
            if parent.is_empty() {
                break;
            }
            let cand = normalize_rel_path(&format!("{parent}/{stripped}"));
            if !cand.is_empty() && exists(&cand) {
                return ResolvedTarget {
                    expected_path: cand,
                    exists: true,
                    used_lst_dir: false,
                    missing_dir: None,
                    duplicate_prefix_fix: None,
                };
            }
            ancestor = parent;
        }
    }

    // Companion subfolder lists (e.g. `skill/skillattackdatalist.lst` -> `skill/skillattackdata/...`,
    // `skill/skillscaledatalist.lst` -> `skill/skillscaledata/...`).
    if !lst_stem.is_empty() {
        let sub_candidates = [
            lst_stem.strip_suffix("list").filter(|s| !s.is_empty()),
            Some(lst_stem),
        ];
        for sub in sub_candidates.into_iter().flatten() {
            let cand = if lst_dir.is_empty() {
                normalize_rel_path(&format!("{sub}/{stripped}"))
            } else {
                normalize_rel_path(&format!("{lst_dir}/{sub}/{stripped}"))
            };
            if !cand.is_empty() && exists(&cand) {
                return ResolvedTarget {
                    expected_path: cand,
                    exists: true,
                    used_lst_dir: true,
                    missing_dir: None,
                    duplicate_prefix_fix: None,
                };
            }
        }
    }

    // Cross-directory root-relative references (e.g. `contents/.../map.lst` -> `Map/...`).
    // Exclude paths starting with `{lst_dir}/` so accidental duplicated-prefix mistakes inside
    // relative `.lst` files (e.g. `stackable/coin.stk` in `stackable/stackable.lst`) are still
    // caught and offered as `duplicate_prefix_fix`.
    let dir_prefix = if lst_dir.is_empty() {
        String::new()
    } else {
        format!("{lst_dir}/")
    };
    if !lst_dir.is_empty()
        && !norm_stripped.is_empty()
        && !norm_stripped.starts_with(&dir_prefix)
        && exists(&norm_stripped)
    {
        return ResolvedTarget {
            expected_path: norm_stripped,
            exists: true,
            used_lst_dir: false,
            missing_dir: None,
            duplicate_prefix_fix: None,
        };
    }

    // Nested `.lst` files whose leaf directory matches a root domain (e.g.
    // `appendage/creature/creature.lst` referencing `Faras/faras.cre` -> `creature/faras/faras.cre`).
    if let Some((_, leaf_dir)) = lst_dir.rsplit_once('/')
        && !leaf_dir.is_empty()
    {
        let leaf_cand = normalize_rel_path(&format!("{leaf_dir}/{stripped}"));
        if !leaf_cand.is_empty() && exists(&leaf_cand) {
            return ResolvedTarget {
                expected_path: leaf_cand,
                exists: true,
                used_lst_dir: false,
                missing_dir: None,
                duplicate_prefix_fix: None,
            };
        }
    }

    // Detect duplicated `.lst` directory prefix (e.g. `stackable/coin.stk` inside `stackable/stackable.lst`).
    let duplicate_prefix_fix = if !lst_dir.is_empty() {
        if norm_stripped.starts_with(&dir_prefix) && exists(&norm_stripped) {
            Some(strip_case_insensitive_prefix(raw_path.trim(), &dir_prefix))
        } else {
            None
        }
    } else {
        None
    };

    let missing_dir = expected_path
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .filter(|dir| !dir.is_empty() && !dir_exists(dir))
        .map(str::to_owned);

    ResolvedTarget {
        expected_path,
        exists: false,
        used_lst_dir: false,
        missing_dir,
        duplicate_prefix_fix,
    }
}

fn strip_case_insensitive_prefix(raw: &str, prefix_lower: &str) -> String {
    let trimmed = raw.trim_start_matches(['/', '\\']);
    let mut raw_idx = 0usize;
    let mut pref_chars = prefix_lower.chars().peekable();
    let raw_chars: Vec<(usize, char)> = trimmed.char_indices().collect();
    let mut pos = 0usize;
    while let Some(&want) = pref_chars.peek() {
        let Some(&(byte_idx, ch)) = raw_chars.get(pos) else {
            return trimmed.to_owned();
        };
        let norm = if ch == '\\' {
            '/'
        } else {
            ch.to_ascii_lowercase()
        };
        if norm == want {
            pref_chars.next();
            pos += 1;
            raw_idx = byte_idx + ch.len_utf8();
        } else {
            return trimmed.to_owned();
        }
    }
    trimmed[raw_idx..]
        .trim_start_matches(['/', '\\'])
        .to_owned()
}

fn normalize_archive_slash(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase()
}

fn normalize_rel_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn format_id_list(ids: &[i32], max_show: usize) -> String {
    if ids.len() <= max_show {
        ids.iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join("、")
    } else {
        let head = ids[..max_show]
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join("、");
        format!("{head} 等 {} 个", ids.len())
    }
}

fn format_line_list(lines: impl Iterator<Item = usize>, max_show: usize) -> String {
    let all: Vec<usize> = lines.collect();
    if all.len() <= max_show {
        all.iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("、")
    } else {
        let head = all[..max_show]
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("、");
        format!("{head} 等 {} 处", all.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn make_checker(files: &[&str]) -> (HashSet<String>, HashSet<String>) {
        let file_set: HashSet<String> = files.iter().map(|s| s.to_ascii_lowercase()).collect();
        let mut dir_set = HashSet::new();
        for f in &file_set {
            let mut cur = f.as_str();
            while let Some((dir, _)) = cur.rsplit_once('/') {
                if dir.is_empty() {
                    break;
                }
                dir_set.insert(dir.to_owned());
                cur = dir;
            }
        }
        (file_set, dir_set)
    }

    #[test]
    fn recognizes_canonical_and_regional_lst_paths() {
        for path in [
            "stackable/stackable.lst",
            "stackable/stackable.lst.chi",
            "stackable/stackable.lst.jap",
            "stackable/stackable.lst.kor",
            "equipment/equipment.kor.lst",
            "n_string.lst",
            "STACKABLE\\STACKABLE.LST",
        ] {
            assert!(is_lst_path(path), "should recognize {path}");
        }
        for path in [
            "stackable/coin.stk",
            "stackable/stackable.kor.str",
            "stackable/stackable.lst.backup",
            "stackable/stackable.lst.12",
        ] {
            assert!(!is_lst_path(path), "should ignore {path}");
        }
    }

    #[test]
    fn detects_duplicate_path_and_missing_entry_like_user_screenshot() {
        let text = "\
// 소모품 스크립트 리스트 파일 //
1\t`coin.stk`\t\t// 코인
11\t`cash/package_vacation.stk`\t//방학엔 파이터
12\t`cash/package_vacation.stk`
13\t`AAA/BBB.stk`
//12 // 무술선파이터
//13 // pc방엔파이터
14\t`cash/candle_goldwax.stk`\t// 황금밀랍초
";
        let (files, dirs) = make_checker(&[
            "stackable/coin.stk",
            "stackable/cash/package_vacation.stk",
            "stackable/cash/candle_goldwax.stk",
        ]);
        let report = audit_lst_text(
            "stackable/stackable.lst",
            text,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );

        assert_eq!(report.entries.len(), 5);
        assert_eq!(report.duplicate_paths.len(), 1);
        assert_eq!(
            report.duplicate_paths[0].expected_path,
            "stackable/cash/package_vacation.stk"
        );
        assert_eq!(report.duplicate_paths[0].entry_indices, vec![1, 2]);
        assert_eq!(report.entries[1].id, 11);
        assert_eq!(report.entries[2].id, 12);

        assert_eq!(report.missing_entries.len(), 1);
        assert_eq!(report.missing_entries[0].entry_index, 3);
        assert_eq!(
            report.missing_entries[0].expected_path,
            "stackable/aaa/bbb.stk"
        );
        assert_eq!(
            report.missing_entries[0].missing_dir.as_deref(),
            Some("stackable/aaa")
        );
        assert!(report.duplicate_ids.is_empty());

        let issues = report.line_issues();
        assert_eq!(issues.len(), 3);
        assert_eq!(issues[0].line, 2); // ID 11
        assert_eq!(issues[0].severity, LstIssueSeverity::Warning);
        assert_eq!(issues[1].line, 3); // ID 12
        assert_eq!(issues[1].severity, LstIssueSeverity::Warning);
        assert_eq!(issues[2].line, 4); // ID 13
        assert_eq!(issues[2].severity, LstIssueSeverity::Error);
        assert!(issues[2].message.contains("stackable/aaa"));
        assert!(issues[2].message.contains("stackable/aaa/bbb.stk"));

        // Remove duplicate ID 12 (entry index 2), preserving comments and other lines.
        let updated = apply_lst_fixes(text, &report, &BTreeSet::from([2]), &BTreeSet::new());
        assert!(!updated.contains("12\t`cash/package_vacation.stk`"));
        assert!(updated.contains("11\t`cash/package_vacation.stk`\t//방학엔 파이터"));
        assert!(updated.contains("13\t`AAA/BBB.stk`"));
        assert!(updated.contains("//12 // 무술선파이터"));
    }

    #[test]
    fn handles_two_line_structured_entries_and_removes_both_lines() {
        let text = "#PVF_File\n\n11\n`cash/package_vacation.stk`\n12\n`Cash\\Package_Vacation.stk`\n13\n`AAA/BBB.stk`\n";
        let (files, dirs) = make_checker(&["stackable/cash/package_vacation.stk"]);
        let report = audit_lst_text(
            "stackable/stackable.lst",
            text,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );

        assert_eq!(report.entries.len(), 3);
        assert_eq!(report.entries[1].id_line, 4);
        assert_eq!(report.entries[1].path_line, 5);
        assert_eq!(report.entries[1].line_label(), "L5-L6");
        assert_eq!(report.duplicate_paths.len(), 1);
        assert_eq!(report.missing_entries.len(), 1);

        let updated = apply_lst_fixes(text, &report, &BTreeSet::from([1]), &BTreeSet::new());
        assert_eq!(
            updated,
            "#PVF_File\n\n11\n`cash/package_vacation.stk`\n13\n`AAA/BBB.stk`\n"
        );
    }

    #[test]
    fn detects_and_fixes_duplicated_directory_prefix_preserving_crlf_and_comments() {
        let text = "1\t`stackable/coin.stk`\t// note\r\n2\t`coin.stk`\r\n";
        let (files, dirs) = make_checker(&["stackable/coin.stk"]);
        let report = audit_lst_text(
            "stackable/stackable.lst",
            text,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );

        assert_eq!(report.missing_entries.len(), 1);
        assert_eq!(
            report.missing_entries[0].duplicate_prefix_fix.as_deref(),
            Some("coin.stk")
        );

        let updated = apply_lst_fixes(text, &report, &BTreeSet::new(), &BTreeSet::from([0]));
        assert_eq!(updated, "1\t`coin.stk`\t// note\r\n2\t`coin.stk`\r\n");
    }

    #[test]
    fn supports_reversed_entries_inline_pairs_and_duplicate_ids() {
        let text = "`a.shp`\t10\n10\t`b.shp`\n20\t`a.shp`\t21\t`a.shp`\n";
        let (files, dirs) = make_checker(&["cashshop/a.shp", "cashshop/b.shp"]);
        let report = audit_lst_text(
            "cashshop/cashshop.lst",
            text,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );

        assert_eq!(report.entries.len(), 4);
        assert_eq!(report.duplicate_ids.len(), 1);
        assert_eq!(report.duplicate_ids[0].id, 10);
        assert_eq!(report.duplicate_paths.len(), 1);
        assert_eq!(report.duplicate_paths[0].entry_indices, vec![0, 2, 3]);
        assert!(report.entries[2].shares_id_line);
        assert!(report.entries[3].shares_id_line);

        // Removing only entry 3 on the shared line keeps entry 2 intact.
        let updated = apply_lst_fixes(text, &report, &BTreeSet::from([3]), &BTreeSet::new());
        assert_eq!(updated, "`a.shp`\t10\n10\t`b.shp`\n20\t`a.shp`\n");
    }

    #[test]
    fn skips_tagged_script_files_without_false_positives() {
        let text = "#PVF_File\n[name]\n\t`test`\n[level]\n\t10\n";
        let report = audit_lst_text("etc/weird.lst", text, |_| false, |_| false);
        assert!(report.entries.is_empty());
        assert!(!report.has_issues());
    }

    #[test]
    fn audits_root_level_lst_and_single_quoted_or_unquoted_paths() {
        let text = "0\t'string/100/a.str'\n1\tstring/100/a.str\n2\t`string/missing.str`\n\
                    3 'string/[ver] 12 a.str' 4 \"string//game 20 a.str\" // note\n";
        let (files, dirs) = make_checker(&[
            "string/100/a.str",
            "string/[ver] 12 a.str",
            "string/game 20 a.str",
        ]);
        let report = audit_lst_text(
            "n_string.lst",
            text,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );
        assert_eq!(report.entries.len(), 5);
        assert_eq!(report.entries[3].id, 3);
        assert_eq!(report.entries[3].expected_path, "string/[ver] 12 a.str");
        assert_eq!(report.entries[4].id, 4);
        assert_eq!(report.entries[4].expected_path, "string/game 20 a.str");
        assert_eq!(report.duplicate_paths.len(), 1);
        assert_eq!(report.duplicate_paths[0].entry_indices, vec![0, 1]);
        assert_eq!(report.missing_entries.len(), 1);
        assert_eq!(
            report.missing_entries[0].expected_path,
            "string/missing.str"
        );
        // Directory `string` exists, only the file is missing.
        assert_eq!(report.missing_entries[0].missing_dir, None);
    }

    #[test]
    fn excludes_backup_lst_and_non_file_index_lst_and_highlights_multiline_missing() {
        assert!(!is_lst_path("stackable/stackable.lst.bak"));
        assert!(!is_lst_path("stackable/stackable.lst.old"));
        assert!(is_lst_path("stackable/stackable.lst.chi"));
        assert!(is_lst_path("stackable/stackable.lst.jap"));

        // Non-file-index .lst files (jobname / operatingvalue) must yield zero false positives.
        let name_lst = "0\t`귀검사`\n1\t`격투가`\n";
        let name_report = audit_lst_text("jobname.lst", name_lst, |_| false, |_| false);
        assert!(!name_report.has_issues());

        let op_lst = "1\t`attack_speed`\n2\t`cast_speed`\n";
        let op_report = audit_lst_text(
            "aicharacter/operatingvalue.lst",
            op_lst,
            |_| false,
            |_| false,
        );
        assert!(!op_report.has_issues());

        // 2-line missing entry highlights both id_line and path_line with explicit message.
        let missing_lst = "#PVF_File\n13\n`AAA/BBB.stk`\n";
        let (files, dirs) = make_checker(&["stackable/ok.stk"]);
        let report = audit_lst_text(
            "stackable/stackable.lst",
            missing_lst,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );
        let issues = report.line_issues();
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].line, 1);
        assert!(issues[0].badge.is_empty());
        assert_eq!(issues[1].line, 2);
        assert!(issues[1].message.contains("该文件/文件夹不存在"));
        assert!(issues[1].badge.contains("该文件/文件夹不存在"));
    }

    #[test]
    fn resolves_modern_list_dir_and_cross_domain_lst_entries_without_false_positives() {
        let (files, dirs) = make_checker(&[
            "aicharacter/swordman/xeno/xeno.aic",
            "clientonly/hardcoreguide/hguide_01.co",
            "clientonly/hardcoreguide/hguide_05.co",
            "map/crackofdimension/s0.map",
            "dmarket/davatar_swordman.etc",
            "dmarket/davatar_fighter.etc",
            "creature/faras/faras.cre",
        ]);

        // 1. Modern `list/*.lst` central registries store root-relative paths.
        let aic = "#PVF_File\n605\t`AICharacter/swordman/xeno/xeno.aic`\n606\t`AICharacter/swordman/missing/missing.aic`\n";
        let report = audit_lst_text(
            "list/aicharacter.lst",
            aic,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );
        assert_eq!(
            report.entries[0].expected_path,
            "aicharacter/swordman/xeno/xeno.aic"
        );
        assert_eq!(report.missing_entries.len(), 1);
        assert_eq!(
            report.missing_entries[0].expected_path,
            "aicharacter/swordman/missing/missing.aic"
        );
        assert!(report.missing_entries[0].duplicate_prefix_fix.is_none());

        let guide = "#PVF_File\n1\t`ClientOnly/HardCoreGuide/HGuide_01.co`\n5\t`ClientOnly/HardCoreGuide/HGuide_05.co`\n";
        let guide_report = audit_lst_text(
            "list/hardcoreguide.lst",
            guide,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );
        assert!(!guide_report.has_issues());

        // 2. Nested `.lst` pointing to a root-relative cross-domain file.
        let map_lst = "#PVF_File\n36101\t`Map/Crackofdimension/s0.map`\n";
        let map_report = audit_lst_text(
            "contents/2022/ispins/dungeon/map.lst",
            map_lst,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );
        assert!(!map_report.has_issues());

        // 3. Subdirectory `.lst` whose entries are all root-relative (`dmarket/avatarsetlist.lst`).
        let dmarket_lst =
            "#PVF_File\n0\t`DMarket/DAvatar_swordman.etc`\n1\t`DMarket/DAvatar_fighter.etc`\n";
        let dmarket_report = audit_lst_text(
            "dmarket/avatarsetlist.lst",
            dmarket_lst,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );
        assert!(!dmarket_report.has_issues());

        // 4. Nested `.lst` whose leaf folder maps to root domain (`appendage/creature/creature.lst`).
        let cre_lst = "#PVF_File\n1\t`Faras/faras.cre`\n";
        let cre_report = audit_lst_text(
            "appendage/creature/creature.lst",
            cre_lst,
            |p| files.contains(p),
            |d| dirs.contains(d),
        );
        assert!(!cre_report.has_issues());

        // 5. Intermediate-ancestor relative `.lst` (`etc/customability/bakalsraid/bakalsraidweapon.lst`)
        //    and `<name>list.lst` companion subfolder (`skill/skillattackdatalist.lst`).
        let (extra_files, extra_dirs) = make_checker(&[
            "etc/customability/bakalsraid/bakalsraidweapon/1_bakalsraidweapon.etc",
            "skill/skillattackdata/skillattackdataswordman.skl",
        ]);
        let bakal_report = audit_lst_text(
            "etc/customability/bakalsraid/bakalsraidweapon.lst",
            "#PVF_File\n1\t`BakalsRaid/BakalsRaidWeapon/1_BakalsRaidWeapon.etc`\n",
            |p| extra_files.contains(p),
            |d| extra_dirs.contains(d),
        );
        assert!(!bakal_report.has_issues());

        let atk_report = audit_lst_text(
            "skill/skillattackdatalist.lst",
            "#PVF_File\n0\t`SkillAttackDataSwordman.skl`\n",
            |p| extra_files.contains(p),
            |d| extra_dirs.contains(d),
        );
        assert!(!atk_report.has_issues());
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Tag bookmark resolution, scoped CRUD, directory/file notes, JSON import/export,
//! hover card description, completion, and studio bookmark querying.

use std::borrow::Cow;
use std::collections::HashSet;
use std::ops::Range;
use std::path::Path;

use crate::core::archive::TreeRow;
use crate::core::catalog::summary::{section_symbol_value, value_bookmark_summary};
use crate::core::catalog::{
    AnnotationProfile, FileNoteSource, ResolvedTag, SummaryLanguage, UserTagRule,
    clean_bookmark_summary, extract_path_ext, normalize_tag,
};
use crate::core::script::{paths::ArchiveLink, structure::Section};
use crate::core::text::truncate_chars;

use super::{LoadedDocument, WorkspaceSession};

/// Semantic tone for a line inside a headless hover description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverTone {
    Normal,
    Muted,
    Accent,
    Warn,
}

/// UI-independent hover card payload produced by `WorkspaceSession`.
#[derive(Clone, Debug)]
pub struct HoverInfo {
    pub title: String,
    pub lines: Vec<(String, HoverTone)>,
    pub tag_norm: Option<String>,
    pub copy_text: Option<String>,
    pub can_jump_pair: bool,
    pub archive_link: Option<ArchiveLink>,
}

/// One filtered row displayed in the Bookmark Studio table.
#[derive(Clone, Debug)]
pub struct StudioBookmarkRow {
    pub tag: String,
    pub scope: String,
    pub ext: Option<String>,
    pub comment: String,
    pub is_custom: bool,
}

impl StudioBookmarkRow {
    fn from_resolved(tag: &str, comment: String, rule: Option<&UserTagRule>) -> Self {
        Self {
            tag: tag.into(),
            scope: rule.map_or("*", |r| r.scope.as_str()).into(),
            ext: rule.and_then(|r| r.file_type.clone()),
            comment,
            is_custom: rule.is_some(),
        }
    }
}

fn bilingual_summary(first: &str, second: &str, max_chars: usize) -> String {
    // The separator and both ellipses count towards the configured width.
    fn fit(text: &str, limit: usize) -> Cow<'_, str> {
        if text.chars().nth(limit).is_none() {
            Cow::Borrowed(text)
        } else if limit < 2 {
            Cow::Owned(text.chars().take(limit).collect())
        } else {
            Cow::Owned(truncate_chars(text, limit - 1))
        }
    }
    let budget = max_chars.saturating_sub(3);
    if budget < 2 {
        return fit(first, max_chars).into_owned();
    }
    // Prefer the first language, lending unused space to the other one.
    let second_share = (budget / 3).max(1).min(second.chars().count());
    let used = first.chars().count().min(budget - second_share);
    format!("{} · {}", fit(first, used), fit(second, budget - used))
}

impl WorkspaceSession {
    pub fn resolve_tag(&self, norm: &str) -> ResolvedTag {
        self.lookup_tag(norm).into_owned()
    }

    // Inlays and the outline request these on every frame. Borrow selected tags
    // rather than cloning every source comment just to display one short line.
    fn lookup_tag(&self, norm: &str) -> Cow<'_, ResolvedTag> {
        if let Some(found) = self.selected_tags.iter().find(|r| r.norm == norm) {
            return Cow::Borrowed(found);
        }
        let path_opt = self.selected_path.as_deref();
        let natives = self.tag_index.native_comments_for(path_opt, norm);
        Cow::Owned(self.tag_store.resolve_single_for_path(
            path_opt,
            &self.tag_index.version_key,
            norm,
            natives,
        ))
    }

    pub fn resolve_tag_comment_for_edit(&self, norm: &str) -> String {
        let r = self.lookup_tag(norm);
        r.primary_comment_with_pref(self.annotations.right.prefer_native_comments)
            .map(str::to_owned)
            .unwrap_or_default()
    }

    pub fn resolve_tag_summary(&self, norm: &str, max_chars: usize) -> Option<String> {
        let r = self.lookup_tag(norm);
        self.resolved_tag_summary(&r, None, max_chars)
    }

    fn automatic_tag_summary(&self, tag: &ResolvedTag, max_chars: usize) -> Option<String> {
        if let Some(primary) =
            tag.primary_comment_with_pref(self.annotations.right.prefer_native_comments)
            && let Some(clean) = clean_bookmark_summary(primary, max_chars)
        {
            return Some(clean);
        }
        tag.native_comments.first().and_then(|nat| {
            clean_bookmark_summary(&nat.text, max_chars.saturating_sub(5).max(8))
                .map(|c| format!("[{}] {c}", nat.lang))
        })
    }

    /// Resolve the live occurrence, so repeated tags and unsaved edits keep their own values.
    pub fn resolve_section_summary(
        &self,
        section: &Section,
        lines: &[String],
        max_chars: usize,
    ) -> Option<String> {
        let resolved = self.lookup_tag(&section.norm);
        let value = matches!(
            section.norm.as_str(),
            "equipment type" | "attach type" | "type" | "grade"
        )
        .then(|| section_symbol_value(section, lines))
        .flatten();
        self.resolved_tag_summary(&resolved, value, max_chars)
    }

    fn resolved_tag_summary(
        &self,
        resolved: &ResolvedTag,
        value: Option<&str>,
        max_chars: usize,
    ) -> Option<String> {
        let right = &self.annotations.right;
        let language = right.summary_language;
        if language == SummaryLanguage::Auto {
            return value
                .and_then(|v| {
                    let comment =
                        resolved.primary_comment_with_pref(right.prefer_native_comments)?;
                    value_bookmark_summary(comment, v, max_chars)
                })
                .or_else(|| self.automatic_tag_summary(resolved, max_chars));
        }

        // Classify before truncation, and parse each source at most once even
        // when looking for both languages (enum tables can be quite long).
        // Preserve the per-script Japanese evidence collected before reducing
        // a native comment to a short, potentially Han-only summary.
        let native = || {
            resolved
                .native_comments
                .iter()
                .filter(|n| n.lang != "日")
                .map(|n| n.text.as_str())
        };
        let comments = resolved
            .user_comment
            .as_deref()
            .into_iter()
            .chain(native().filter(|_| right.prefer_native_comments))
            .chain(resolved.library_comment.as_deref())
            .chain(resolved.prase_comment.as_deref())
            .chain(native().filter(|_| !right.prefer_native_comments));
        let (mut chinese, mut korean) = (None, None);
        for comment in comments {
            let Some(full) = value
                .and_then(|v| value_bookmark_summary(comment, v, usize::MAX))
                .or_else(|| clean_bookmark_summary(comment, usize::MAX))
            else {
                continue;
            };
            match crate::core::catalog::collector::classify_comment_lang(&full) {
                "中" if language != SummaryLanguage::Korean && chinese.is_none() => {
                    chinese = Some(full)
                }
                "韩" if language != SummaryLanguage::Chinese && korean.is_none() => {
                    korean = Some(full)
                }
                _ => continue,
            }
            if language != SummaryLanguage::Bilingual || chinese.is_some() && korean.is_some() {
                break;
            }
        }
        let (first, second) = if right.bilingual_korean_first {
            (korean, chinese)
        } else {
            (chinese, korean)
        };
        match (first, second) {
            (Some(first), Some(second)) => Some(bilingual_summary(&first, &second, max_chars)),
            (one, other) => one.or(other).map(|text| truncate_chars(&text, max_chars)),
        }
    }

    /// Saves or clears a user tag bookmark scoped by `(scope, file_type)` and persists `annotations.json`.
    pub fn save_tag_bookmark_scoped(
        &mut self,
        tag: &str,
        scope: &str,
        file_type: Option<&str>,
        comment: String,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        let norm = normalize_tag(tag);
        if norm.is_empty() {
            return Err("标签名称不能为空".into());
        }
        let sc = if scope.trim().is_empty() {
            "*"
        } else {
            scope.trim()
        };
        let trimmed = comment.trim().to_owned();
        let action_msg = if trimmed.is_empty() {
            self.annotations.remove_tag_rule(&norm, sc, file_type);
            format!("已清除 [{norm}] 自定义书签")
        } else if let Some(rule) = UserTagRule::normalized(&norm, sc, file_type, &trimmed) {
            self.annotations.upsert_tag_rule(rule);
            format!("已保存 [{norm}] 书签")
        } else {
            return Err("标签名称或注释无效".into());
        };
        self.tag_store
            .sync_user_rules(&self.annotations.tag_bookmarks);
        self.annotations
            .save_default()
            .inspect_err(|e| self.logs.push(format!("[错误] {e}")))?;
        self.logs.push(format!("[书签] {action_msg}"));
        let reloaded = self.refresh_selected_file();
        Ok((action_msg, reloaded))
    }

    pub fn delete_tag_bookmark_scoped(
        &mut self,
        tag: &str,
        scope: &str,
        file_type: Option<&str>,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        self.save_tag_bookmark_scoped(tag, scope, file_type, String::new())
    }

    pub fn save_annotations(&mut self) -> Result<(), String> {
        self.annotations
            .save_default()
            .inspect_err(|e| self.logs.push(format!("[错误] {e}")))
    }

    pub fn set_dir_note(&mut self, dir_path: &str, note: &str) -> Result<String, String> {
        let key = crate::core::catalog::normalize_rel_path(dir_path);
        if note.trim().is_empty()
            && self
                .tree
                .as_ref()
                .and_then(|tree| tree.directory_title_path(&key))
                .is_some()
        {
            // An empty override hides a derived title too, until the user resets it.
            self.annotations.dir_notes.insert(key, String::new());
        } else {
            self.annotations.set_dir_note(dir_path, note);
        }
        self.save_annotations()?;
        let msg = if note.trim().is_empty() {
            format!("已清空目录备注：{dir_path}")
        } else {
            format!("已更新目录备注：{dir_path}")
        };
        self.logs.push(format!("[左侧备注] {msg}"));
        Ok(msg)
    }

    pub fn set_file_note(&mut self, file_path: &str, note: &str) -> Result<String, String> {
        self.annotations.set_file_note(file_path, note);
        self.save_annotations()?;
        let msg = if note.trim().is_empty() {
            format!("已清空文件备注：{file_path}")
        } else {
            format!("已更新文件备注：{file_path}")
        };
        self.logs.push(format!("[左侧备注] {msg}"));
        Ok(msg)
    }

    pub fn toggle_pin_path(&mut self, path: &str) -> Result<(bool, String), String> {
        let pinned = self.annotations.toggle_pin(path);
        self.save_annotations()?;
        let msg = if pinned {
            format!("已置顶：{path}")
        } else {
            format!("已取消置顶：{path}")
        };
        self.logs.push(format!("[置顶] {msg}"));
        Ok((pinned, msg))
    }

    pub fn reset_dir_note_to_default(&mut self, dir_path: &str) -> Result<String, String> {
        self.annotations.reset_dir_note_to_default(dir_path);
        self.save_annotations()?;
        let msg = format!("已恢复目录默认注释：{dir_path}");
        self.logs.push(format!("[左侧备注] {msg}"));
        Ok(msg)
    }

    pub fn reset_all_dir_notes_to_default(&mut self) -> Result<String, String> {
        self.annotations.reset_all_dir_notes_to_default();
        self.save_annotations()?;
        let msg = "已恢复 38 项基础目录注释默认值".to_owned();
        self.logs.push(format!("[左侧备注] {msg}"));
        Ok(msg)
    }

    pub fn apply_builtin_dir_presets(&mut self) -> Result<String, String> {
        let count = self.annotations.apply_builtin_dir_presets();
        self.annotations.left.show_dir_notes = true;
        self.annotations.left.use_builtin_dir_notes = true;
        self.save_annotations()?;
        let msg = format!("已套用 {count} 项基础目录分类注释（可逐项编辑或隐藏）");
        self.logs.push(format!("[左侧备注] {msg}"));
        Ok(msg)
    }

    pub fn clear_all_dir_notes(&mut self) -> Result<String, String> {
        self.annotations.dir_notes.clear();
        self.annotations.left.use_builtin_dir_notes = false;
        self.save_annotations()?;
        let msg = "已清空全部目录备注（可随时重新开启基础目录注释）".to_owned();
        self.logs.push(format!("[左侧备注] {msg}"));
        Ok(msg)
    }

    pub fn reset_convenience_defaults(&mut self) -> Result<String, String> {
        let pinned = self.annotations.left.pinned_paths.clone();
        self.annotations.left = Default::default();
        self.annotations.left.pinned_paths = pinned;
        self.annotations.right = Default::default();
        self.save_annotations()?;
        let msg = "已恢复左右便利性默认配置".to_owned();
        self.logs.push(format!("[配置] {msg}"));
        Ok(msg)
    }

    /// Imports PVF tag bookmarks and/or left+right convenience configuration from a JSON file.
    pub fn import_annotations_json(
        &mut self,
        path: &Path,
        replace: bool,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("读取 JSON 失败: {e}"))?;
        let (profile, summary) = self.annotations.imported_json(&text, replace)?;
        self.install_annotations(profile, summary, replace)
    }

    pub(crate) fn install_annotations(
        &mut self,
        profile: AnnotationProfile,
        summary: crate::core::catalog::ImportSummary,
        replace: bool,
    ) -> Result<(String, Option<LoadedDocument>), String> {
        profile.save_default()?;
        self.annotations = profile;
        self.tag_store
            .sync_user_rules(&self.annotations.tag_bookmarks);
        let mode = if replace {
            "覆盖导入"
        } else {
            "合并导入"
        };
        let msg = format!(
            "已{mode}：{} 条书签 · {} 目录备注 · {} 文件备注{}",
            summary.tag_count,
            summary.dir_note_count,
            summary.file_note_count,
            if summary.updated_convenience {
                " · 已更新便利性配置"
            } else {
                ""
            }
        );
        self.logs.push(format!("[导入JSON] {msg}"));
        let reloaded = self.refresh_selected_file();
        Ok((msg, reloaded))
    }

    /// Exports user custom annotations + convenience profile (or the full effective tag library) as JSON.
    pub fn export_annotations_json(
        &mut self,
        dest: &Path,
        full_library: bool,
    ) -> Result<String, String> {
        let content = if full_library {
            self.annotations.export_full_library_json(&self.tag_store)
        } else {
            self.annotations.to_export_json_string()
        };
        std::fs::write(dest, content.as_bytes()).map_err(|e| format!("写入 JSON 失败: {e}"))?;
        let kind = if full_library {
            "完整书签库与配置"
        } else {
            "自定义书签与配置"
        };
        let msg = format!("已导出{kind} JSON：{}", dest.display());
        self.logs.push(format!("[导出JSON] {msg}"));
        Ok(msg)
    }

    pub fn resolve_tree_dir_note(&self, dir_path_lower: &str) -> Option<&str> {
        self.annotations.resolve_dir_note(dir_path_lower)
    }

    /// Resolve a file note within the current frame's native-name read budget.
    /// Returns `(note, needs_more_frames)`.
    pub fn resolve_tree_file_note(
        &mut self,
        path_lower: &str,
        budget: &mut usize,
    ) -> (Option<String>, bool) {
        self.resolve_tree_note(|_| path_lower, budget)
    }

    /// Borrow the row's path instead of cloning it on every paint.
    #[cfg(feature = "gui")]
    pub(crate) fn resolve_tree_row_note(
        &mut self,
        row: usize,
        budget: &mut usize,
    ) -> (Option<String>, bool) {
        self.resolve_tree_note(|rows| &rows[row].full_path, budget)
    }

    // Select the path after borrowing the session so a row can lend its path
    // while we update the disjoint name cache, without cloning it on a hit.
    fn resolve_tree_note<'a>(
        &'a mut self,
        path_for: impl FnOnce(&'a [TreeRow]) -> &'a str,
        budget: &mut usize,
    ) -> (Option<String>, bool) {
        let path = path_for(&self.rows);
        let left = &self.annotations.left;
        if !left.show_file_notes {
            return (None, false);
        }
        let source = left.file_note_source;
        let custom = if source == FileNoteSource::NativeOnly {
            None
        } else {
            self.annotations.custom_file_note(path)
        };
        let native = if source == FileNoteSource::CustomOnly
            || (source == FileNoteSource::CustomThenNative && custom.is_some())
            || !crate::core::catalog::dict::is_named_script_ext(path)
        {
            None
        } else if let Some(cached) = self.file_name_cache.get(path) {
            cached.clone()
        } else if *budget == 0 {
            // Even a temporary placeholder must respect NativeOnly.
            return (source.combine(custom, None), true);
        } else {
            let Ok(name) = self.try_with_source(|g| g.script_name(path)) else {
                return (source.combine(custom, None), true);
            };
            *budget -= 1;
            let name = name.flatten();
            if self.file_name_cache.len() >= 16_384 {
                self.file_name_cache.clear();
            }
            self.file_name_cache.insert(path.to_owned(), name.clone());
            name
        };
        (source.combine(custom, native), false)
    }

    /// Builds hover card content for a `[tag]` token without touching UI types.
    pub fn describe_tag_hover(
        &self,
        raw: &str,
        norm: &str,
        line: usize,
        range: &Range<usize>,
        doc_sections: &[Section],
        doc_lines: &[String],
    ) -> HoverInfo {
        let resolved = self.resolve_tag(norm);
        let prefer_native = self.annotations.right.prefer_native_comments;
        let primary_src = resolved.primary_source(prefer_native);
        let mut lines: Vec<(String, HoverTone)> = Vec::new();
        let summary = doc_sections
            .iter()
            .find(|s| s.line == line && s.col == *range)
            .and_then(|section| self.resolve_section_summary(section, doc_lines, 80));
        if let Some(summary) = &summary {
            lines.push((format!("当前字段：{summary}"), HoverTone::Accent));
        }
        let primary = resolved
            .primary_comment_with_pref(prefer_native)
            .map(str::to_owned);
        if let Some(ref p) = primary {
            let display = match primary_src {
                "korean_native" => format!("[韩原注] {p}"),
                "native" => {
                    let lang = resolved
                        .best_native_comment()
                        .map(|n| n.lang)
                        .unwrap_or("原");
                    format!("[{lang}] {p}")
                }
                _ => p.clone(),
            };
            // Keep distinct explanations and source labels, not a repeat of the inlay.
            let display = match display.split_once('\n') {
                Some((heading, detail)) if summary.as_deref() == Some(heading.trim_end()) => {
                    detail.trim_start().to_owned()
                }
                _ => display,
            };
            if !display.is_empty() && summary.as_ref() != Some(&display) {
                lines.push((display, HoverTone::Normal));
            }
        }
        if primary_src != "library"
            && let Some(ref lib) = resolved.library_comment
            && !lib.is_empty()
        {
            lines.push((format!("中文库：{lib}"), HoverTone::Muted));
        }
        if let Some(ref pr) = resolved.prase_comment
            && primary.as_deref() != Some(pr.as_str())
        {
            lines.push((format!("PraseInfo：{pr}"), HoverTone::Muted));
        }
        for nat in resolved.native_comments.iter().take(3) {
            if matches!(primary_src, "korean_native" | "native")
                && primary.as_deref() == Some(nat.text.as_str())
            {
                continue;
            }
            lines.push((format!("[{}] {}", nat.lang, nat.text), HoverTone::Muted));
        }
        if lines.is_empty() {
            lines.push(("暂无书签，按 Alt+B 或点击下方添加".into(), HoverTone::Muted));
        }
        let has_pair = doc_sections.iter().any(|s| {
            s.close.is_some()
                && ((s.line == line && s.col == *range)
                    || s.close
                        .as_ref()
                        .is_some_and(|(cl, cr)| *cl == line && *cr == *range))
        });
        let copy_text =
            primary.or_else(|| resolved.native_comments.first().map(|n| n.text.clone()));
        HoverInfo {
            title: raw.to_owned(),
            lines,
            tag_norm: Some(norm.to_owned()),
            copy_text,
            can_jump_pair: has_pair,
            archive_link: None,
        }
    }

    /// Builds hover card content for a referenced archive file or directory.
    pub fn describe_path_hover(&self, raw: &str, registry_operand: bool) -> HoverInfo {
        let archive_link = self.resolve_editor_link(raw, registry_operand);
        let (line, copy_text) = match &archive_link {
            Some(ArchiveLink::File(path)) => (
                (format!("{path}（Ctrl+点击 / F12 打开）"), HoverTone::Accent),
                path.clone(),
            ),
            Some(ArchiveLink::Directory(dir)) => (
                (
                    format!("{dir}/（Ctrl+点击 / F12 定位到文件树）"),
                    HoverTone::Accent,
                ),
                format!("{dir}/"),
            ),
            Some(ArchiveLink::ImageDirectory(dir)) => (
                (
                    format!("{dir}（Ctrl+点击 / F12 查看 NPK）"),
                    HoverTone::Accent,
                ),
                dir.clone(),
            ),
            None => {
                let line = if raw.ends_with(['/', '\\']) {
                    ("当前封包中无此目录".into(), HoverTone::Warn)
                } else if raw.to_ascii_lowercase().ends_with(".img") {
                    ("NPK 贴图资源".into(), HoverTone::Muted)
                } else {
                    ("当前封包中无此文件或目录".into(), HoverTone::Warn)
                };
                (line, raw.to_owned())
            }
        };
        HoverInfo {
            title: raw.to_owned(),
            lines: vec![line],
            tag_norm: None,
            copy_text: Some(copy_text),
            can_jump_pair: false,
            archive_link,
        }
    }

    /// Queries filtered bookmark rows for the Bookmark Studio (`source`: 0=custom, 1=current file, 2=builtin).
    pub fn query_studio_bookmarks(&self, source: usize, filter: &str) -> Vec<StudioBookmarkRow> {
        let filter_l = filter.trim().to_ascii_lowercase();
        let vk = &self.tag_index.version_key;
        let mut items = Vec::new();
        match source {
            0 => {
                for r in &self.annotations.tag_bookmarks {
                    if !filter_l.is_empty()
                        && !r.tag.contains(&filter_l)
                        && !r.comment.to_ascii_lowercase().contains(&filter_l)
                        && !r.file_type.as_deref().unwrap_or("").contains(&filter_l)
                    {
                        continue;
                    }
                    items.push(StudioBookmarkRow {
                        tag: r.tag.clone(),
                        scope: r.scope.clone(),
                        ext: r.file_type.clone(),
                        comment: r.comment.clone(),
                        is_custom: true,
                    });
                }
            }
            1 => {
                let prefer_native = self.annotations.right.prefer_native_comments;
                for r in &self.selected_tags {
                    let cmt = r
                        .primary_comment_with_pref(prefer_native)
                        .map(str::to_owned)
                        .or_else(|| r.native_comments.first().map(|n| n.text.clone()))
                        .unwrap_or_default();
                    if !filter_l.is_empty()
                        && !r.norm.contains(&filter_l)
                        && !cmt.to_ascii_lowercase().contains(&filter_l)
                    {
                        continue;
                    }
                    let ext = self.selected_path.as_deref().and_then(extract_path_ext);
                    let rule = self.tag_store.lookup_user_rule(vk, ext, &r.norm);
                    items.push(StudioBookmarkRow::from_resolved(&r.norm, cmt, rule));
                }
            }
            _ => {
                let mut keys: Vec<&String> = self
                    .tag_store
                    .library_entries()
                    .iter()
                    .filter_map(|(key, entries)| {
                        (filter_l.is_empty()
                            || key.contains(&filter_l)
                            || entries.iter().any(|entry| {
                                entry.comment.to_ascii_lowercase().contains(&filter_l)
                            }))
                        .then_some(key)
                    })
                    .collect();
                const LIMIT: usize = 400;
                if keys.len() > LIMIT {
                    keys.select_nth_unstable(LIMIT);
                    keys.truncate(LIMIT);
                }
                keys.sort_unstable();
                for k in keys {
                    let resolved =
                        self.tag_store
                            .resolve_single(vk, k, &self.tag_index.native_comments);
                    let cmt = resolved
                        .primary_comment_with_pref(self.annotations.right.prefer_native_comments)
                        .map(str::to_owned)
                        .unwrap_or_default();
                    let rule = self.tag_store.lookup_user_rule(vk, None, k);
                    items.push(StudioBookmarkRow::from_resolved(k, cmt, rule));
                }
            }
        }
        items
    }

    pub fn complete_tags(
        &self,
        prefix: &str,
        doc_section_norms: &[String],
    ) -> Vec<(String, String)> {
        let pref_l = prefix.to_ascii_lowercase();
        let mut seen = HashSet::new();
        let mut starts = Vec::new();
        let mut contains = Vec::new();

        let path_opt = self.selected_path.as_deref();
        let mut consider = |tag: &str| {
            if !seen.insert(tag.to_owned()) {
                return;
            }
            let tl = tag.to_ascii_lowercase();
            if !pref_l.is_empty() && !tl.contains(&pref_l) {
                return;
            }
            let resolved = self.tag_store.resolve_single_for_path(
                path_opt,
                &self.tag_index.version_key,
                tag,
                self.tag_index.native_comments_for(path_opt, tag),
            );
            let prefer_native = self.annotations.right.prefer_native_comments;
            let cmt = resolved
                .primary_comment_with_pref(prefer_native)
                .and_then(|c| clean_bookmark_summary(c, 36))
                .or_else(|| {
                    resolved
                        .primary_comment_with_pref(prefer_native)
                        .map(|c| truncate_chars(c, 36))
                })
                .unwrap_or_default();
            if !pref_l.is_empty() && tl.starts_with(&pref_l) {
                starts.push((tag.to_owned(), cmt));
            } else {
                contains.push((tag.to_owned(), cmt));
            }
        };

        for norm in doc_section_norms {
            consider(norm);
        }
        for t in &self.tag_index.present_tags {
            consider(t);
        }
        starts.extend(contains);
        starts.truncate(50);
        starts
    }
}

pub(super) fn invalidate_file_names(
    cache: &mut std::collections::HashMap<String, Option<String>>,
    path: &str,
    affects_linked_names: bool,
) {
    if affects_linked_names {
        cache.clear();
    } else {
        cache.remove(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contextual_japanese_title_is_not_a_chinese_summary() {
        let mut session = WorkspaceSession::new_ephemeral();
        session.annotations.right.summary_language = SummaryLanguage::Chinese;
        session.annotations.right.prefer_native_comments = true;
        let mut tag = session.lookup_tag("example").into_owned();
        tag.user_comment = None;
        tag.library_comment = Some("攻击力".into());
        for text in ["攻撃力", "[スキル] 攻撃力"] {
            tag.native_comments = vec![crate::core::catalog::NativeComment {
                lang: "日",
                text: text.into(),
                count: 1,
            }];
            assert_eq!(
                session.resolved_tag_summary(&tag, None, 30).as_deref(),
                Some("攻击力")
            );
        }
    }

    #[test]
    fn bilingual_limits_include_separator_and_ellipses() {
        for limit in 0..32 {
            let text = bilingual_summary("第一种语言的摘要", "두 번째 언어의 설명", limit);
            assert!(text.chars().count() <= limit, "{limit}: {text}");
            if limit >= 5 {
                assert!(
                    text.starts_with('第') && text.contains(" · 두"),
                    "{limit}: {text}"
                );
            }
        }
        assert_eq!(
            bilingual_summary("中文", "한국어", usize::MAX),
            "中文 · 한국어"
        );
    }

    #[cfg(feature = "gui")]
    #[test]
    fn tree_rows_and_direct_lookups_share_the_name_cache_and_read_budget() {
        use crate::core::archive::RowKind;

        let mut session = WorkspaceSession::new_ephemeral();
        session.annotations.left.file_note_source = FileNoteSource::NativeOnly;
        let path = "items/sample.equ";
        session.rows.push(TreeRow {
            depth: 1,
            kind: RowKind::File,
            label: "sample.equ".into(),
            file_count: 0,
            full_path: path.into(),
        });

        assert_eq!(session.resolve_tree_row_note(0, &mut 0), (None, true));
        assert!(session.file_name_cache.is_empty());

        // No archive is mounted: the first read caches a missing native name.
        let mut budget = 1;
        assert_eq!(session.resolve_tree_row_note(0, &mut budget), (None, false));
        assert_eq!(budget, 0);
        assert_eq!(
            session.resolve_tree_file_note(path, &mut budget),
            (None, false)
        );

        session
            .file_name_cache
            .insert(path.into(), Some("native".into()));
        assert_eq!(
            session.resolve_tree_row_note(0, &mut budget),
            (Some("native".into()), false)
        );
    }

    #[test]
    fn pending_tree_names_respect_the_selected_note_source() {
        let mut session = WorkspaceSession::new_ephemeral();
        let path = "items/sample.equ";
        session.annotations.set_file_note(path, "custom");
        for (source, note, more) in [
            (FileNoteSource::NativeOnly, None, true),
            (FileNoteSource::CustomAndNative, Some("custom"), true),
            (FileNoteSource::CustomThenNative, Some("custom"), false),
            (FileNoteSource::CustomOnly, Some("custom"), false),
        ] {
            session.annotations.left.file_note_source = source;
            let (actual, pending) = session.resolve_tree_file_note(path, &mut 0);
            assert_eq!((actual.as_deref(), pending), (note, more), "{source:?}");
        }
        assert!(session.file_name_cache.is_empty());
        session
            .file_name_cache
            .insert(path.into(), Some("native".into()));
        session.annotations.left.file_note_source = FileNoteSource::NativeOnly;
        assert_eq!(
            session.resolve_tree_file_note(path, &mut 0),
            (Some("native".into()), false)
        );
    }
}

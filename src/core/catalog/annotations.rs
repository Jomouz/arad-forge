// SPDX-License-Identifier: GPL-3.0-only
//! Portable JSON annotation & convenience profile (`annotations.json`):
//! - Scoped PVF tag bookmarks (`*` global or per-PVF version, optional file extension scope)
//! - Customizable left explorer directory notes, file notes, pinned paths & display rules
//! - Customizable right inspector & editor convenience rules (inlay hints, outline notes,
//!   minimap, hover cards, media previews, comment priority)
//! - Flexible JSON import/export (full profile schema, flat `{tag: comment}` map, or entry list)

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::core::catalog::dict::{
    CATEGORY_RULES, builtin_dir_note, file_type_id_to_ext, normalize_rel_path,
};
use crate::core::catalog::tags::{TagStore, normalize_tag};
use crate::core::text::app_config_dir;
use crate::core::text::json::{JsonValue, parse_json, to_json_pretty};

pub const ANNOTATIONS_SCHEMA: &str = "arad-forge-annotations/v1";

/// A user-defined tag bookmark entry scoped by PVF version (`"*"` = global) and optional file type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserTagRule {
    pub tag: String,
    pub scope: String,
    pub file_type: Option<String>,
    pub comment: String,
}

impl UserTagRule {
    pub(crate) fn key(&self) -> (&str, &str, Option<&str>) {
        (&self.tag, &self.scope, self.file_type.as_deref())
    }

    pub fn normalized(
        tag: &str,
        scope: &str,
        file_type: Option<&str>,
        comment: &str,
    ) -> Option<Self> {
        let norm = normalize_tag(tag);
        let cmt = comment.trim().to_owned();
        if norm.is_empty() || cmt.is_empty() {
            return None;
        }
        let sc = scope.trim();
        let scope = if sc.is_empty() {
            "*".to_owned()
        } else {
            sc.to_owned()
        };
        let ft = file_type.and_then(normalize_ext);
        Some(Self {
            tag: norm,
            scope,
            file_type: ft,
            comment: cmt,
        })
    }
}

/// Strategy for combining user custom file notes with native PVF `[name]` annotations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FileNoteSource {
    #[default]
    CustomThenNative,
    CustomAndNative,
    NativeOnly,
    CustomOnly,
}

impl FileNoteSource {
    pub(crate) fn combine(self, custom: Option<&str>, native: Option<String>) -> Option<String> {
        let native = native.filter(|s| !s.trim().is_empty());
        match self {
            Self::CustomThenNative => custom.map(str::to_owned).or(native),
            Self::CustomAndNative => match (native, custom) {
                (Some(n), Some(c)) if n != c => Some(format!("{n} · {c}")),
                (Some(n), _) => Some(n),
                (None, c) => c.map(str::to_owned),
            },
            Self::NativeOnly => native,
            Self::CustomOnly => custom.map(str::to_owned),
        }
    }

    pub const SELECT_OPTIONS: [(usize, &'static str); 4] = [
        (0, "自定义优先于原生"),
        (1, "原生 + 自定义同时显示"),
        (2, "仅显示原生 [name]"),
        (3, "仅显示自定义备注"),
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::CustomThenNative => "custom_then_native",
            Self::CustomAndNative => "custom_and_native",
            Self::NativeOnly => "native_only",
            Self::CustomOnly => "custom_only",
        }
    }

    pub fn from_str_key(s: &str) -> Self {
        match s.trim() {
            "custom_and_native" => Self::CustomAndNative,
            "native_only" => Self::NativeOnly,
            "custom_only" => Self::CustomOnly,
            _ => Self::CustomThenNative,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::CustomThenNative => 0,
            Self::CustomAndNative => 1,
            Self::NativeOnly => 2,
            Self::CustomOnly => 3,
        }
    }

    pub fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::CustomAndNative,
            2 => Self::NativeOnly,
            3 => Self::CustomOnly,
            _ => Self::CustomThenNative,
        }
    }
}

/// Hover behavior shared by the file tree, pinned paths and search results.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileHover {
    Off,
    Basic,
    #[default]
    Detailed,
}

impl FileHover {
    pub const OPTIONS: [(Self, &'static str); 3] = [
        (Self::Off, "关闭悬浮卡"),
        (Self::Basic, "仅基本信息"),
        (Self::Detailed, "含技能说明"),
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Basic => "basic",
            Self::Detailed => "detailed",
        }
    }
}

/// Left explorer convenience behavior & visibility settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftConvenienceConfig {
    pub file_hover: FileHover,
    pub file_hover_delay_ms: u32,
    pub show_dir_counts: bool,
    pub show_dir_notes: bool,
    pub use_builtin_dir_notes: bool,
    pub derive_dir_notes: bool,
    pub fold_file_prefixes: bool,
    pub show_file_notes: bool,
    pub file_note_source: FileNoteSource,
    pub show_pinned: bool,
    pub pinned_paths: Vec<String>,
}

impl Default for LeftConvenienceConfig {
    fn default() -> Self {
        Self {
            file_hover: FileHover::Detailed,
            file_hover_delay_ms: 400,
            show_dir_counts: true,
            show_dir_notes: true,
            use_builtin_dir_notes: true,
            derive_dir_notes: true,
            fold_file_prefixes: true,
            show_file_notes: true,
            file_note_source: FileNoteSource::CustomThenNative,
            show_pinned: true,
            pinned_paths: Vec::new(),
        }
    }
}

/// Language filter for displayed summaries, never for stored comments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SummaryLanguage {
    #[default]
    Auto,
    Chinese,
    Korean,
    Bilingual,
}

impl SummaryLanguage {
    pub const OPTIONS: [(Self, &'static str); 4] = [
        (Self::Auto, "自动"),
        (Self::Chinese, "仅中文"),
        (Self::Korean, "仅韩文"),
        (Self::Bilingual, "中韩双语"),
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Chinese => "zh",
            Self::Korean => "ko",
            Self::Bilingual => "zh_ko",
        }
    }
}

/// Right inspector & code editor convenience settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RightConvenienceConfig {
    pub show_inlay_bookmarks: bool,
    pub summary_language: SummaryLanguage,
    pub bilingual_korean_first: bool,
    pub show_outline_tooltips: bool,
    pub inlay_max_chars: usize,
    pub show_outline_notes: bool,
    pub outline_note_max_chars: usize,
    pub show_minimap: bool,
    pub show_indent_guides: bool,
    pub show_tab_markers: bool,
    pub word_wrap: bool,
    pub show_hover_cards: bool,
    pub hover_requires_ctrl: bool,
    pub show_media_hover: bool,
    pub prefer_native_comments: bool,
    pub default_right_tab: usize,
}

impl Default for RightConvenienceConfig {
    fn default() -> Self {
        Self {
            show_inlay_bookmarks: true,
            summary_language: SummaryLanguage::Auto,
            bilingual_korean_first: false,
            show_outline_tooltips: true,
            inlay_max_chars: 36,
            show_outline_notes: true,
            outline_note_max_chars: 22,
            show_minimap: true,
            show_indent_guides: true,
            show_tab_markers: true,
            word_wrap: true,
            show_hover_cards: true,
            hover_requires_ctrl: false,
            show_media_hover: true,
            prefer_native_comments: true,
            default_right_tab: 0,
        }
    }
}

/// Summary returned after importing a JSON annotation / configuration file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub tag_count: usize,
    pub dir_note_count: usize,
    pub file_note_count: usize,
    pub updated_convenience: bool,
}

/// Complete user annotation & convenience configuration profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnnotationProfile {
    pub tag_bookmarks: Vec<UserTagRule>,
    pub dir_notes: BTreeMap<String, String>,
    pub file_notes: BTreeMap<String, String>,
    pub left: LeftConvenienceConfig,
    pub right: RightConvenienceConfig,
    pub persist_path: Option<PathBuf>,
}

impl AnnotationProfile {
    /// Loads `%APPDATA%\arad-forge\annotations.json`, migrating any legacy `user_tags.tsv` rules
    /// on first launch if the JSON profile does not exist yet.
    pub fn load_default(legacy_rules: &[UserTagRule]) -> Self {
        let path = default_annotations_path();
        if let Some(ref p) = path
            && let Ok(text) = std::fs::read_to_string(p)
            && let Ok((mut prof, _)) = Self::from_json_str(&text)
        {
            prof.persist_path = path;
            return prof;
        }
        let mut prof = Self {
            persist_path: path,
            ..Self::default()
        };
        for r in legacy_rules {
            prof.upsert_tag_rule(r.clone());
        }
        prof
    }

    pub fn save_default(&self) -> Result<(), String> {
        let Some(ref path) = self.persist_path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("无法创建配置目录 {}: {e}", parent.display()))?;
        }
        let text = self.to_json_string();
        std::fs::write(path, text.as_bytes())
            .map_err(|e| format!("保存注释配置失败 {}: {e}", path.display()))
    }

    pub fn upsert_tag_rule(&mut self, rule: UserTagRule) {
        if let Some(existing) = self
            .tag_bookmarks
            .iter_mut()
            .find(|r| r.key() == rule.key())
        {
            existing.comment = rule.comment;
        } else {
            self.tag_bookmarks.push(rule);
            self.sort_tag_rules();
        }
    }

    pub fn remove_tag_rule(&mut self, tag: &str, scope: &str, file_type: Option<&str>) -> bool {
        let norm = normalize_tag(tag);
        let ft = file_type.and_then(normalize_ext);
        let before = self.tag_bookmarks.len();
        self.tag_bookmarks
            .retain(|r| !(r.tag == norm && r.scope == scope && r.file_type == ft));
        self.tag_bookmarks.len() != before
    }

    fn sort_tag_rules(&mut self) {
        // Stable order makes the last occurrence (including an imported
        // override of a local rule) win without sorting on every insertion.
        self.tag_bookmarks.sort_by(|a, b| a.key().cmp(&b.key()));
        self.tag_bookmarks.dedup_by(|later, earlier| {
            if later.key() != earlier.key() {
                return false;
            }
            std::mem::swap(&mut earlier.comment, &mut later.comment);
            true
        });
    }

    pub fn set_dir_note(&mut self, dir_path: &str, note: &str) {
        let key = normalize_rel_path(dir_path);
        if key.is_empty() {
            return;
        }
        let trimmed = note.trim();
        let builtin = builtin_dir_note(&key);
        if trimmed.is_empty() {
            if builtin.is_some() && self.left.use_builtin_dir_notes {
                // Explicitly suppress this specific built-in base note.
                self.dir_notes.insert(key, String::new());
            } else {
                self.dir_notes.remove(&key);
            }
        } else if builtin == Some(trimmed) && self.left.use_builtin_dir_notes {
            // Matches built-in base default; keep override map clean.
            self.dir_notes.remove(&key);
        } else {
            self.dir_notes.insert(key, trimmed.to_owned());
        }
    }

    pub fn reset_dir_note_to_default(&mut self, dir_path: &str) {
        let key = normalize_rel_path(dir_path);
        if !key.is_empty() {
            self.dir_notes.remove(&key);
        }
    }

    pub fn reset_all_dir_notes_to_default(&mut self) {
        self.dir_notes.clear();
        self.left.use_builtin_dir_notes = true;
        self.left.show_dir_notes = true;
    }

    pub fn has_dir_override(&self, dir_path_lower: &str) -> bool {
        let key = normalize_rel_path(dir_path_lower);
        self.dir_notes.contains_key(&key)
    }

    pub fn set_file_note(&mut self, file_path: &str, note: &str) {
        let key = normalize_rel_path(file_path);
        if key.is_empty() {
            return;
        }
        let trimmed = note.trim();
        if trimmed.is_empty() {
            self.file_notes.remove(&key);
        } else {
            self.file_notes.insert(key, trimmed.to_owned());
        }
    }

    pub fn toggle_pin(&mut self, path: &str) -> bool {
        let key = normalize_rel_path(path);
        if key.is_empty() {
            return false;
        }
        if let Some(pos) = self.left.pinned_paths.iter().position(|p| p == &key) {
            self.left.pinned_paths.remove(pos);
            false
        } else {
            self.left.pinned_paths.push(key);
            true
        }
    }

    pub fn is_pinned(&self, path: &str) -> bool {
        let key = normalize_rel_path(path);
        self.left.pinned_paths.iter().any(|p| p == &key)
    }

    /// Populates the 38 classic DNF top-level directory notes as editable custom notes.
    pub fn apply_builtin_dir_presets(&mut self) -> usize {
        let mut added = 0usize;
        for &(prefix, note) in CATEGORY_RULES {
            let key = normalize_rel_path(prefix);
            if !key.is_empty() {
                self.dir_notes.insert(key, note.to_owned());
                added += 1;
            }
        }
        added
    }

    pub fn resolve_dir_note(&self, dir_path_lower: &str) -> Option<&str> {
        if !self.left.show_dir_notes {
            return None;
        }
        self.effective_dir_note_ref(dir_path_lower)
    }

    /// Resolves the effective note for a directory (custom override > built-in base note),
    /// ignoring the visibility toggle so editors can always pre-fill the current base text.
    pub fn effective_dir_note_ref(&self, dir_path_lower: &str) -> Option<&str> {
        let key = normalize_rel_path(dir_path_lower);
        if let Some(val) = self.dir_notes.get(&key) {
            return (!val.is_empty()).then_some(val.as_str());
        }
        if self.left.use_builtin_dir_notes {
            return builtin_dir_note(&key);
        }
        None
    }

    /// Returns all active directory notes `(dir_key, note_text, is_custom_override)` sorted by path,
    /// combining enabled built-in base notes with user overrides (excluding suppressed entries).
    pub fn effective_dir_notes(&self) -> Vec<(String, String, bool)> {
        let mut map: BTreeMap<String, (String, bool)> = BTreeMap::new();
        if self.left.use_builtin_dir_notes {
            for &(prefix, note) in CATEGORY_RULES {
                let key = normalize_rel_path(prefix);
                if !key.is_empty() && !note.is_empty() {
                    map.insert(key, (note.to_owned(), false));
                }
            }
        }
        for (k, v) in &self.dir_notes {
            if v.is_empty() {
                map.remove(k);
            } else {
                map.insert(k.clone(), (v.clone(), true));
            }
        }
        map.into_iter().map(|(k, (v, c))| (k, v, c)).collect()
    }

    pub fn custom_file_note(&self, file_path_lower: &str) -> Option<&str> {
        if self.file_notes.is_empty() {
            return None;
        }
        let key = normalize_rel_path(file_path_lower);
        self.file_notes
            .get(&key)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    pub fn combine_file_note(
        &self,
        file_path_lower: &str,
        native_name: Option<String>,
    ) -> Option<String> {
        if !self.left.show_file_notes {
            return None;
        }
        self.left.file_note_source.combine(
            self.custom_file_note(file_path_lower),
            native_name.filter(|name| {
                crate::core::archive::script_name::display_script_name(file_path_lower, name)
                    .is_some()
            }),
        )
    }

    /// Serializes this profile as clean, human-editable pretty JSON for internal persistence
    /// (`arad-forge-annotations/v1`, keeping user overrides & suppressions minimal).
    pub fn to_json_string(&self) -> String {
        to_json_pretty(&self.to_json_value(&self.tag_bookmarks, false))
    }

    /// Serializes a portable user-editable JSON file containing all effective directory notes
    /// (built-in base notes merged with user overrides) + custom bookmarks + convenience config.
    pub fn to_export_json_string(&self) -> String {
        to_json_pretty(&self.to_json_value(&self.tag_bookmarks, true))
    }

    /// Exports the full effective bookmark dictionary (bundled library + user overrides)
    /// together with all effective left/right notes and convenience settings as editable JSON.
    pub fn export_full_library_json(&self, store: &TagStore) -> String {
        let mut combined: BTreeMap<(String, String, Option<String>), UserTagRule> = BTreeMap::new();
        for (norm, entries) in store.library_entries() {
            for e in entries {
                let cmt = e.comment.trim();
                if cmt.is_empty() {
                    continue;
                }
                let ext = e.file_type.and_then(file_type_id_to_ext).map(str::to_owned);
                let key = (norm.clone(), "*".to_owned(), ext.clone());
                // Keep the longest non-empty explanation if duplicate library rows exist for same key.
                let replace = combined
                    .get(&key)
                    .is_none_or(|prev| cmt.len() > prev.comment.len());
                if replace {
                    combined.insert(
                        key,
                        UserTagRule {
                            tag: norm.clone(),
                            scope: "*".to_owned(),
                            file_type: ext,
                            comment: cmt.to_owned(),
                        },
                    );
                }
            }
        }
        // User rules take precedence over library entries with matching keys.
        for r in &self.tag_bookmarks {
            combined.insert(
                (r.tag.clone(), r.scope.clone(), r.file_type.clone()),
                r.clone(),
            );
        }
        let all_rules: Vec<UserTagRule> = combined.into_values().collect();
        to_json_pretty(&self.to_json_value(&all_rules, true))
    }

    fn to_json_value(&self, rules: &[UserTagRule], expand_base_dirs: bool) -> JsonValue {
        let tags_arr: Vec<JsonValue> = rules
            .iter()
            .map(|r| {
                JsonValue::obj(vec![
                    ("tag", JsonValue::String(r.tag.clone())),
                    ("scope", JsonValue::String(r.scope.clone())),
                    (
                        "file_type",
                        match &r.file_type {
                            Some(ft) => JsonValue::String(ft.clone()),
                            None => JsonValue::Null,
                        },
                    ),
                    ("comment", JsonValue::String(r.comment.clone())),
                ])
            })
            .collect();

        let dir_entries: Vec<(String, JsonValue)> = if expand_base_dirs {
            self.effective_dir_notes()
                .into_iter()
                .map(|(k, v, _)| (k, JsonValue::String(v)))
                // Hidden defaults and inferred titles are explicit preferences too.
                .chain(
                    self.dir_notes
                        .iter()
                        .filter(|(_, v)| v.is_empty())
                        .map(|(k, _)| (k.clone(), JsonValue::String(String::new()))),
                )
                .collect()
        } else {
            self.dir_notes
                .iter()
                .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
                .collect()
        };
        let file_entries: Vec<(String, JsonValue)> = self
            .file_notes
            .iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect();
        let pinned_arr: Vec<JsonValue> = self
            .left
            .pinned_paths
            .iter()
            .map(|p| JsonValue::String(p.clone()))
            .collect();

        let left_obj = JsonValue::obj(vec![
            (
                "file_hover",
                JsonValue::String(self.left.file_hover.key().into()),
            ),
            (
                "file_hover_delay_ms",
                JsonValue::Number(self.left.file_hover_delay_ms as f64),
            ),
            (
                "show_dir_counts",
                JsonValue::Bool(self.left.show_dir_counts),
            ),
            ("show_dir_notes", JsonValue::Bool(self.left.show_dir_notes)),
            (
                "derive_dir_notes",
                JsonValue::Bool(self.left.derive_dir_notes),
            ),
            (
                "use_builtin_dir_notes",
                JsonValue::Bool(self.left.use_builtin_dir_notes),
            ),
            (
                "fold_file_prefixes",
                JsonValue::Bool(self.left.fold_file_prefixes),
            ),
            (
                "show_file_notes",
                JsonValue::Bool(self.left.show_file_notes),
            ),
            (
                "file_note_source",
                JsonValue::String(self.left.file_note_source.as_str().to_owned()),
            ),
            ("show_pinned", JsonValue::Bool(self.left.show_pinned)),
            ("pinned_paths", JsonValue::Array(pinned_arr)),
        ]);

        let right_obj = JsonValue::obj(vec![
            (
                "show_inlay_bookmarks",
                JsonValue::Bool(self.right.show_inlay_bookmarks),
            ),
            (
                "summary_language",
                JsonValue::String(self.right.summary_language.key().into()),
            ),
            (
                "bilingual_korean_first",
                JsonValue::Bool(self.right.bilingual_korean_first),
            ),
            (
                "show_outline_tooltips",
                JsonValue::Bool(self.right.show_outline_tooltips),
            ),
            (
                "inlay_max_chars",
                JsonValue::Number(self.right.inlay_max_chars as f64),
            ),
            (
                "show_outline_notes",
                JsonValue::Bool(self.right.show_outline_notes),
            ),
            (
                "outline_note_max_chars",
                JsonValue::Number(self.right.outline_note_max_chars as f64),
            ),
            ("show_minimap", JsonValue::Bool(self.right.show_minimap)),
            (
                "show_indent_guides",
                JsonValue::Bool(self.right.show_indent_guides),
            ),
            (
                "show_tab_markers",
                JsonValue::Bool(self.right.show_tab_markers),
            ),
            ("word_wrap", JsonValue::Bool(self.right.word_wrap)),
            (
                "hover_requires_ctrl",
                JsonValue::Bool(self.right.hover_requires_ctrl),
            ),
            (
                "show_hover_cards",
                JsonValue::Bool(self.right.show_hover_cards),
            ),
            (
                "show_media_hover",
                JsonValue::Bool(self.right.show_media_hover),
            ),
            (
                "prefer_native_comments",
                JsonValue::Bool(self.right.prefer_native_comments),
            ),
            (
                "default_right_tab",
                JsonValue::Number(self.right.default_right_tab as f64),
            ),
        ]);

        JsonValue::obj(vec![
            ("schema", JsonValue::String(ANNOTATIONS_SCHEMA.to_owned())),
            ("tag_bookmarks", JsonValue::Array(tags_arr)),
            (
                "left_notes",
                JsonValue::obj(vec![
                    ("dirs", JsonValue::Object(dir_entries)),
                    ("files", JsonValue::Object(file_entries)),
                ]),
            ),
            (
                "convenience",
                JsonValue::obj(vec![("left", left_obj), ("right", right_obj)]),
            ),
        ])
    }

    /// Parses a JSON annotation file in any of three user-friendly formats:
    /// 1. Full `arad-forge-annotations/v1` schema object (`tag_bookmarks`, `left_notes`, `convenience`)
    /// 2. Array of `{ "tag": "...", "comment": "...", "scope"?: "...", "file_type"?: "..." }`
    /// 3. Simple flat object `{ "[hp max]": "最大生命值", "consume mp": "消耗MP" }`
    pub fn from_json_str(text: &str) -> Result<(Self, ImportSummary), String> {
        Self::parse_profile(text, None)
    }

    /// Shared by the preview and direct import, including partial configuration files.
    pub(crate) fn imported_json(
        &self,
        text: &str,
        replace: bool,
    ) -> Result<(Self, ImportSummary), String> {
        let (import, summary) = Self::parse_profile(text, Some(self))?;
        let mut after = self.clone();
        after.apply_imported(import, &summary, replace);
        Ok((after, summary))
    }

    fn parse_profile(text: &str, defaults: Option<&Self>) -> Result<(Self, ImportSummary), String> {
        let root = parse_json(text)?;
        let mut prof = Self::default();
        let mut summary = ImportSummary::default();
        let tags = match &root {
            JsonValue::Array(_) => Some(&root),
            JsonValue::Object(_) => {
                let structured = [
                    "tag_bookmarks",
                    "bookmarks",
                    "left_notes",
                    "convenience",
                    "schema",
                ]
                .iter()
                .any(|key| root.get(key).is_some());
                if structured {
                    root.get("tag_bookmarks").or_else(|| root.get("bookmarks"))
                } else {
                    Some(&root)
                }
            }
            _ => return Err("JSON 根节点必须是对象或数组".into()),
        };
        prof.tag_bookmarks = match tags {
            Some(JsonValue::Array(items)) => items.iter().filter_map(parse_tag_rule_obj).collect(),
            Some(JsonValue::Object(map)) => map
                .iter()
                .filter_map(|(tag, value)| UserTagRule::normalized(tag, "*", None, value.as_str()?))
                .collect(),
            _ => Vec::new(),
        };
        prof.sort_tag_rules();
        summary.tag_count = prof.tag_bookmarks.len();

        if let Some(ln) = root.get("left_notes") {
            if let Some(dirs) = ln.get("dirs").and_then(JsonValue::as_object) {
                for (k, v) in dirs {
                    if let Some(note) = v.as_str() {
                        let key = normalize_rel_path(k);
                        if !key.is_empty() {
                            let trimmed = note.trim();
                            if trimmed.is_empty() {
                                prof.dir_notes.insert(key, String::new());
                            } else {
                                prof.dir_notes.insert(key, trimmed.to_owned());
                                summary.dir_note_count += 1;
                            }
                        }
                    }
                }
            }
            if let Some(files) = ln.get("files").and_then(JsonValue::as_object) {
                for (k, v) in files {
                    if let Some(note) = v.as_str()
                        && !note.trim().is_empty()
                    {
                        prof.set_file_note(k, note);
                    }
                }
                // Only a nonempty, normalized category may clear existing notes.
                summary.file_note_count = prof.file_notes.len();
            }
        }

        if let Some(conv) = root.get("convenience") {
            // Missing fields are not resets, even when replacing a category.
            // An explicit empty pinned_paths array can still clear the pins.
            if let Some(local) = defaults {
                prof.left.clone_from(&local.left);
                prof.right.clone_from(&local.right);
            }
            if let Some(left) = conv.get("left") {
                summary.updated_convenience = true;
                prof.left.file_hover = match left.get_str("file_hover") {
                    Some("off") => FileHover::Off,
                    Some("basic") => FileHover::Basic,
                    Some("detailed") => FileHover::Detailed,
                    _ => prof.left.file_hover,
                };
                prof.left.file_hover_delay_ms = left.get_usize_clamped(
                    "file_hover_delay_ms",
                    100,
                    1500,
                    prof.left.file_hover_delay_ms as usize,
                ) as u32;
                prof.left.show_dir_counts =
                    left.get_bool("show_dir_counts", prof.left.show_dir_counts);
                prof.left.show_dir_notes =
                    left.get_bool("show_dir_notes", prof.left.show_dir_notes);
                prof.left.derive_dir_notes =
                    left.get_bool("derive_dir_notes", prof.left.derive_dir_notes);
                prof.left.use_builtin_dir_notes =
                    left.get_bool("use_builtin_dir_notes", prof.left.use_builtin_dir_notes);
                prof.left.fold_file_prefixes =
                    left.get_bool("fold_file_prefixes", prof.left.fold_file_prefixes);
                prof.left.show_file_notes =
                    left.get_bool("show_file_notes", prof.left.show_file_notes);
                if let Some(s) = left.get_str("file_note_source") {
                    prof.left.file_note_source = FileNoteSource::from_str_key(s);
                }
                prof.left.show_pinned = left.get_bool("show_pinned", prof.left.show_pinned);
                if let Some(arr) = left.get("pinned_paths").and_then(JsonValue::as_array) {
                    prof.left.pinned_paths = arr
                        .iter()
                        .filter_map(JsonValue::as_str)
                        .map(normalize_rel_path)
                        .filter(|p| !p.is_empty())
                        .collect();
                }
            }
            if let Some(right) = conv.get("right") {
                summary.updated_convenience = true;
                prof.right.show_inlay_bookmarks =
                    right.get_bool("show_inlay_bookmarks", prof.right.show_inlay_bookmarks);
                prof.right.summary_language = match right.get_str("summary_language") {
                    Some(key) => SummaryLanguage::OPTIONS
                        .into_iter()
                        .map(|(lang, _)| lang)
                        .find(|lang| lang.key() == key)
                        .unwrap_or(prof.right.summary_language),
                    None => match right
                        .get("chinese_only_summaries")
                        .and_then(JsonValue::as_bool)
                    {
                        Some(true) => SummaryLanguage::Chinese,
                        Some(false) => SummaryLanguage::Auto,
                        None => prof.right.summary_language,
                    },
                };
                prof.right.bilingual_korean_first =
                    right.get_bool("bilingual_korean_first", prof.right.bilingual_korean_first);
                prof.right.show_outline_tooltips =
                    right.get_bool("show_outline_tooltips", prof.right.show_outline_tooltips);
                prof.right.inlay_max_chars =
                    right.get_usize_clamped("inlay_max_chars", 12, 80, prof.right.inlay_max_chars);
                prof.right.show_outline_notes =
                    right.get_bool("show_outline_notes", prof.right.show_outline_notes);
                prof.right.outline_note_max_chars = right.get_usize_clamped(
                    "outline_note_max_chars",
                    10,
                    48,
                    prof.right.outline_note_max_chars,
                );
                prof.right.show_minimap = right.get_bool("show_minimap", prof.right.show_minimap);
                prof.right.show_indent_guides =
                    right.get_bool("show_indent_guides", prof.right.show_indent_guides);
                prof.right.show_tab_markers =
                    right.get_bool("show_tab_markers", prof.right.show_tab_markers);
                prof.right.word_wrap = right.get_bool("word_wrap", prof.right.word_wrap);
                prof.right.hover_requires_ctrl = right.get_bool("hover_requires_ctrl", false);
                prof.right.show_hover_cards =
                    right.get_bool("show_hover_cards", prof.right.show_hover_cards);
                prof.right.show_media_hover =
                    right.get_bool("show_media_hover", prof.right.show_media_hover);
                prof.right.prefer_native_comments =
                    right.get_bool("prefer_native_comments", prof.right.prefer_native_comments);
                prof.right.default_right_tab = right.get_usize_clamped(
                    "default_right_tab",
                    0,
                    3,
                    prof.right.default_right_tab,
                );
            }
        }
        Ok((prof, summary))
    }

    /// Merges imported data into this profile (or replaces existing entries when `replace == true`).
    pub fn apply_imported(
        &mut self,
        mut imported: AnnotationProfile,
        summary: &ImportSummary,
        replace: bool,
    ) {
        if replace {
            if summary.tag_count > 0 {
                self.tag_bookmarks.clear();
            }
            if summary.dir_note_count > 0 {
                self.dir_notes.clear();
            }
            if summary.file_note_count > 0 {
                self.file_notes.clear();
            }
        }
        if !imported.tag_bookmarks.is_empty() {
            self.tag_bookmarks.append(&mut imported.tag_bookmarks);
            self.sort_tag_rules();
        }
        if summary.updated_convenience {
            if !replace {
                let mut merged = std::mem::take(&mut self.left.pinned_paths);
                merged.append(&mut imported.left.pinned_paths);
                imported.left.pinned_paths = merged;
            }
            let mut seen = std::collections::HashSet::new();
            imported
                .left
                .pinned_paths
                .retain(|path| seen.insert(path.clone()));
            self.left = imported.left;
            self.right = imported.right;
        }
        // set_dir_note filters redundant builtin notes according to the
        // destination configuration, which may also be part of this import.
        for (k, v) in imported.dir_notes {
            if v.is_empty() {
                self.dir_notes.insert(k, String::new());
            } else {
                self.set_dir_note(&k, &v);
            }
        }
        for (k, v) in imported.file_notes {
            self.file_notes.insert(k, v);
        }
    }
}

fn parse_tag_rule_obj(val: &JsonValue) -> Option<UserTagRule> {
    let tag = val
        .get("tag")
        .or_else(|| val.get("section"))
        .and_then(JsonValue::as_str)?;
    let comment = val
        .get("comment")
        .or_else(|| val.get("note"))
        .or_else(|| val.get("description"))
        .and_then(JsonValue::as_str)?;
    let scope = val
        .get("scope")
        .or_else(|| val.get("version"))
        .and_then(JsonValue::as_str)
        .unwrap_or("*");
    let ft_owned: Option<String> = match val.get("file_type").or_else(|| val.get("ext")) {
        Some(JsonValue::String(s)) => normalize_ext(s),
        Some(JsonValue::Number(n)) if n.is_finite() => {
            file_type_id_to_ext(*n as i32).map(str::to_owned)
        }
        _ => None,
    };
    UserTagRule::normalized(tag, scope, ft_owned.as_deref(), comment)
}

pub fn normalize_ext(raw: &str) -> Option<String> {
    let s = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    if s.is_empty() || s == "*" || s == "all" {
        None
    } else {
        Some(s)
    }
}

pub fn default_annotations_path() -> Option<PathBuf> {
    app_config_dir().map(|dir| dir.join("annotations.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_remarks_keep_meaningful_names_and_custom_notes() {
        let mut profile = AnnotationProfile::default();
        profile.left.show_file_notes = true;
        profile.left.file_note_source = FileNoteSource::CustomAndNative;
        let path = "map/church/church.map";
        for name in [
            "PVP无名",
            "PVP ノーネーム",
            "PVP 노네임",
            "map_name_485",
            "<-8::??>",
        ] {
            assert_eq!(profile.combine_file_note(path, Some(name.into())), None);
        }
        profile.set_file_note(path, "自定义备注");
        assert_eq!(
            profile
                .combine_file_note(path, Some("PVP无名".into()))
                .as_deref(),
            Some("自定义备注")
        );
        assert_eq!(
            profile
                .combine_file_note(path, Some("雪山修炼场".into()))
                .as_deref(),
            Some("雪山修炼场 · 自定义备注")
        );
    }

    #[test]
    fn partial_import_preserves_hover_and_language_unless_explicitly_changed() {
        let mut profile = AnnotationProfile::default();
        profile.left.file_hover = FileHover::Off;
        profile.right.summary_language = SummaryLanguage::Korean;
        for replace in [false, true] {
            for text in [
                r#"{"convenience":{"left":{"show_file_notes":false},"right":{"show_outline_notes":false}}}"#,
                r#"{"convenience":{"left":{"file_hover":"future"},"right":{"summary_language":"future"}}}"#,
            ] {
                let (after, _) = profile.imported_json(text, replace).unwrap();
                assert_eq!(after.left.file_hover, FileHover::Off);
                assert_eq!(after.right.summary_language, SummaryLanguage::Korean);
            }
            let (after, _) = profile.imported_json(r#"{"convenience":{"left":{"file_hover":"detailed"},"right":{"chinese_only_summaries":false}}}"#, replace).unwrap();
            assert_eq!(after.left.file_hover, FileHover::Detailed);
            assert_eq!(after.right.summary_language, SummaryLanguage::Auto);
        }
    }

    #[test]
    fn export_keeps_hidden_builtin_and_inferred_directory_titles() {
        let mut profile = AnnotationProfile::default();
        profile.set_dir_note("character", "");
        profile
            .dir_notes
            .insert("monster/dragon".into(), String::new());
        let exported = profile.to_export_json_string();
        let (restored, _) = AnnotationProfile::default()
            .imported_json(&exported, true)
            .unwrap();
        for dir in ["character", "monster/dragon"] {
            assert!(restored.has_dir_override(dir));
            assert_eq!(restored.effective_dir_note_ref(dir), None);
        }
    }

    #[test]
    fn file_prefix_folding_defaults_on_and_survives_partial_imports() {
        let old = r#"{"convenience":{"left":{"show_file_notes":false}}}"#;
        let (mut profile, _) = AnnotationProfile::from_json_str(old).unwrap();
        assert!(profile.left.fold_file_prefixes);
        profile.left.fold_file_prefixes = false;
        let (loaded, _) = AnnotationProfile::from_json_str(&profile.to_json_string()).unwrap();
        assert!(!loaded.left.fold_file_prefixes);
        let (merged, _) = loaded.imported_json(old, true).unwrap();
        assert!(!merged.left.fold_file_prefixes);
    }

    #[test]
    fn empty_file_keys_cannot_clear_notes_and_directory_defaults_follow_the_new_config() {
        let mut local = AnnotationProfile::default();
        local.set_file_note("keep.str", "keep");
        let (after, summary) = local
            .imported_json(
                r#"{
            "left_notes":{"files":{"/":"invalid"},"dirs":{"character":"角色"}},
            "convenience":{"left":{"use_builtin_dir_notes":false}}
        }"#,
                true,
            )
            .unwrap();
        assert_eq!(summary.file_note_count, 0);
        assert_eq!(after.file_notes, local.file_notes);
        assert_eq!(after.effective_dir_note_ref("character"), Some("角色"));
    }

    #[test]
    fn all_import_formats_merge_by_normalized_key_and_keep_the_last_valid_rule() {
        let (local, _) =
            AnnotationProfile::from_json_str(r#"{"hp":"old", "keep":"local"}"#).unwrap();
        for json in [
            r#"{"[hp]":"one", "hp":"two"}"#,
            r#"{"bookmarks":{"[hp]":"one", "hp":"two"}}"#,
            r#"[{"tag":"hp","comment":"one"},{"tag":"[hp]","comment":"two"},{"tag":"hp","comment":""}]"#,
        ] {
            let (merged, summary) = local.imported_json(json, false).unwrap();
            assert_eq!(summary.tag_count, 1);
            assert_eq!(merged.tag_bookmarks.len(), 2);
            assert_eq!(merged.tag_bookmarks[0].comment, "two");
            assert_eq!(merged.tag_bookmarks[1].comment, "local");
        }
        let (replaced, summary) = local
            .imported_json(
                r#"{"tag_bookmarks":[
            {"tag":"hp","comment":"global"},
            {"tag":"hp","comment":"specific","file_type":".EQU"},
            {"tag":"hp","comment":"new","file_type":"equ"},
            {"tag":"hp","comment":"other","scope":"v2"}
        ]}"#,
                true,
            )
            .unwrap();
        assert_eq!(summary.tag_count, 3);
        let values: Vec<_> = replaced
            .tag_bookmarks
            .iter()
            .map(|r| r.comment.as_str())
            .collect();
        assert_eq!(values, ["global", "new", "other"]);
    }
}

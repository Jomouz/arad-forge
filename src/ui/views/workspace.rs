// SPDX-License-Identifier: GPL-3.0-only
//! Center workspace pane: multi-file open tab strip, top-left navigation controls,
//! compact file action bar, IDE code editor host, hex viewer,
//! and compile error drawer.

mod document_bar;
mod groups;
#[cfg(test)]
mod reliability_tests;
mod restore;

use std::collections::HashMap;

use cpui::{Font, IconName, Options, Scrollbar, Style, Ui, Window};

use crate::core::archive::crypto::normalize_archive_path;
use crate::core::archive::{DecompileMode, Rendered};
use crate::core::script::buffer::Pos;
use crate::core::script::paths::ArchiveLink;
use crate::core::script::structure::Section;
use crate::core::text::{hex_line, hex_row_count};
use crate::service::{HoverInfo, HoverTone, MAX_EDITOR_BYTES, WorkspaceSession};
use crate::ui::shell::{AradForgeApp, DocumentBase};
use crate::ui::widgets::{CardStyle, CodeEditor, EditorCtx, HoverCard, HoverTarget, empty_state};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum GroupPlacement {
    #[default]
    Right,
    Below,
    Floating,
}

const LARGE_TABLE_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PreviewState {
    #[default]
    Pending,
    Deferred,
    Text,
    Hex,
}

impl PreviewState {
    fn for_bytes(len: usize, rendered: Option<&Rendered>) -> Self {
        if len > MAX_EDITOR_BYTES {
            return Self::Deferred;
        }
        match rendered {
            Some(Rendered::Script { text, .. } | Rendered::Text { text, .. }) => {
                if text.len() > MAX_EDITOR_BYTES {
                    Self::Deferred
                } else {
                    Self::Text
                }
            }
            Some(Rendered::TooLarge(_)) => Self::Deferred,
            _ => Self::Hex,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct DocumentFormat {
    encoding: usize,
    script: Option<(DecompileMode, bool)>,
}

#[derive(Default)]
struct ParkedDocument {
    path: Option<String>,
    base: DocumentBase,
    editor: CodeEditor,
    active_tab: usize,
    state: PreviewState,
    revision: u64,
    format: DocumentFormat,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct RecoveredDraft {
    path: String,
    base: DocumentBase,
    text: String,
    format: DocumentFormat,
    line: usize,
    col: usize,
}

#[derive(Default)]
pub(crate) struct DocumentGroups {
    secondary_tabs: Vec<String>,
    secondary_active: bool,
    placement: GroupPlacement,
    docked_placement: GroupPlacement,
    parked: ParkedDocument,
    drafts: HashMap<String, ParkedDocument>,
    // Clean tabs also retain their editor (scroll, caret, folds and view state).
    views: HashMap<String, ParkedDocument>,
    // Only a view installed by the shell may be paired with the session's bytes.
    installed_view: Option<(u64, u64, DocumentFormat)>,
    restored_caret: Option<(u64, Pos)>,
    split_width: f32,
    split_height: f32,
    sync_scroll: bool,
}

impl DocumentGroups {
    pub(crate) fn window() -> Window {
        Window::named("document-group")
    }

    pub(crate) fn is_floating(&self) -> bool {
        !self.secondary_tabs.is_empty() && self.placement == GroupPlacement::Floating
    }

    pub(crate) fn floating_is_active(&self) -> bool {
        self.is_floating() && self.secondary_active
    }

    pub(crate) fn has_unapplied(&self) -> bool {
        !self.drafts.is_empty()
    }

    pub(crate) fn draft_paths(&self) -> impl Iterator<Item = &str> {
        self.drafts.keys().map(String::as_str)
    }

    pub(crate) fn draft_versions(&self) -> impl Iterator<Item = u64> + '_ {
        self.drafts
            .values()
            .map(|draft| draft.editor.edit_version())
    }

    pub(crate) fn draft_version(&self, path: &str) -> Option<u64> {
        self.drafts
            .get(path)
            .map(|draft| draft.editor.edit_version())
    }

    pub(crate) fn has_draft(&self, path: &str) -> bool {
        self.drafts.contains_key(path)
    }

    pub(crate) fn discard_draft(&mut self, path: &str) {
        self.drafts.remove(path);
    }

    pub(crate) fn dock(&mut self) {
        self.placement = self.docked_placement;
    }

    pub(crate) fn contains(&self, path: &str) -> bool {
        self.secondary_tabs.iter().any(|member| member == path)
    }

    pub(crate) fn rename_paths(&mut self, pairs: &[(String, String)]) {
        if pairs.is_empty() {
            return;
        }
        let map: HashMap<&str, &str> = pairs
            .iter()
            .map(|(old, new)| (old.as_str(), new.as_str()))
            .collect();
        for tab in &mut self.secondary_tabs {
            if let Some(&next) = map.get(tab.as_str()) {
                *tab = next.to_owned();
            }
        }
        if let Some(path) = &mut self.parked.path
            && let Some(&next) = map.get(path.as_str())
        {
            *path = next.to_owned();
        }
        for cache in [&mut self.views, &mut self.drafts] {
            let old = std::mem::take(cache);
            for (path, mut snapshot) in old {
                let next = map.get(path.as_str()).copied().unwrap_or(&path).to_owned();
                snapshot.path = Some(next.clone());
                cache.insert(next, snapshot);
            }
        }
    }
}

struct DraggedTab(String);

enum TabAction {
    Activate(String),
    Close(Vec<String>),
    CloseAll,
    Move(String, GroupPlacement),
    Dock(String),
}

impl AradForgeApp {
    pub(crate) fn recovery_drafts(&self) -> Vec<RecoveredDraft> {
        let capture = |path: &str, base: &DocumentBase, editor: &CodeEditor, format| {
            let caret = editor.caret();
            RecoveredDraft {
                path: path.to_owned(),
                base: base.clone(),
                text: editor.text(),
                format,
                line: caret.line,
                col: caret.col,
            }
        };
        let mut drafts = Vec::new();
        if self.editor.is_dirty()
            && let Some(path) = &self.session.selected_path
        {
            let base = self.draft_base.as_ref().cloned().unwrap_or_else(|| {
                DocumentBase::new(
                    self.session.selected_raw.clone(),
                    self.session.rendered.as_ref(),
                )
            });
            drafts.push(capture(
                path,
                &base,
                &self.editor,
                self.current_document_format(),
            ));
        }
        drafts.extend(
            self.document_groups
                .drafts
                .iter()
                .map(|(path, draft)| capture(path, &draft.base, &draft.editor, draft.format)),
        );
        drafts
    }

    pub(crate) fn install_recovery_drafts(&mut self, drafts: Vec<RecoveredDraft>) {
        let mut first = None;
        for draft in drafts {
            if draft.path.is_empty()
                || draft.path.contains('\0')
                || normalize_archive_path(&draft.path) != draft.path
            {
                continue;
            }
            let mut editor = CodeEditor::new();
            editor.restore_draft_text(draft.text);
            let caret = Pos::new(draft.line, draft.col);
            editor.select_range(caret, caret);
            first.get_or_insert_with(|| draft.path.clone());
            if !self.session.open_tabs.contains(&draft.path) {
                self.session.open_tabs.push(draft.path.clone());
            }
            self.document_groups.drafts.insert(
                draft.path.clone(),
                ParkedDocument {
                    path: Some(draft.path),
                    base: draft.base,
                    editor,
                    format: draft.format,
                    state: PreviewState::Text,
                    ..ParkedDocument::default()
                },
            );
        }
        if let Some(path) = first {
            if self.session.selected_path.as_ref() == Some(&path) {
                if let Some((mode, links)) = self.document_groups.drafts[&path].format.script {
                    self.session.decompile_mode = mode;
                    self.session.auto_links = links;
                }
                self.refresh_selected_file();
            } else {
                self.select_file(&path);
            }
        }
    }

    pub(crate) fn render_workspace_pane(&mut self, ui: &mut Ui<'_>) {
        self.prune_document_groups();
        self.apply_restored_caret();
        if self.document_groups.secondary_tabs.is_empty() || self.document_groups.is_floating() {
            self.render_pane(ui, false);
            return;
        }

        let below = self.document_groups.placement == GroupPlacement::Below;
        let mut size = if below {
            if self.document_groups.split_height > 0.0 {
                self.document_groups.split_height
            } else {
                ui.window_size().1 * 0.32
            }
        } else if self.document_groups.split_width > 0.0 {
            self.document_groups.split_width
        } else {
            ui.available_width() * 0.45
        };
        let active = self.document_groups.secondary_active;
        let selection = self.session.media_revision;
        let preview = &self.document_groups.preview().editor;
        let preview_scroll = preview.scroll_fraction();
        let preview_version = preview.edit_version();
        let split = ui.resizable(&mut size).size_second().min(150).min_rest(180);
        let split = if below { split.vertical() } else { split };
        split.first(|ui| self.render_pane(ui, false)).second(|ui| {
            // A click or drop in the first pane can change ownership mid-frame.
            // Never run the same editor (or the same preview) a second time.
            if active == self.document_groups.secondary_active && self.document_groups.is_split() {
                self.render_pane(ui, true);
            } else {
                ui.request_repaint();
            }
        });
        if active == self.document_groups.secondary_active
            && selection == self.session.media_revision
            && self.document_groups.sync_scroll
            && self.in_text_view()
            && self.has_editor_text()
        {
            let parked = self.document_groups.preview_mut();
            if parked.state == PreviewState::Text && parked.active_tab == 0 {
                // A wheel or minimap gesture can originate on either side.
                let changed = if preview_version == parked.editor.edit_version()
                    && preview_scroll.is_some()
                    && preview_scroll != parked.editor.scroll_fraction()
                {
                    self.editor.follow_scroll(&parked.editor)
                } else {
                    parked.editor.follow_scroll(&self.editor)
                };
                if changed {
                    ui.request_repaint();
                }
            }
        }
        if below {
            self.document_groups.split_height = size;
        } else {
            self.document_groups.split_width = size;
        }
    }

    pub(crate) fn render_floating_group(&mut self, ui: &mut Ui<'_>) {
        if self.document_groups.is_floating() {
            self.render_pane(ui, true);
        }
    }

    fn render_pane(&mut self, ui: &mut Ui<'_>, secondary: bool) {
        ui.key(("document-group", secondary), |ui| {
            let (_, pane) = ui.column().fill().children_with_response(|ui| {
                if secondary == self.document_groups.secondary_active {
                    self.render_active_group(ui);
                } else {
                    self.render_parked_group(ui, secondary);
                }
            });
            self.handle_tab_drop(ui, secondary, &pane);
        });
    }

    pub(crate) fn select_group_document(&mut self, path: &str) {
        self.document_groups.restored_caret = None;
        self.editor.deactivate_view();
        // Use the same key as archive lookup: aliases must share a single draft.
        let normalized = normalize_archive_path(path);
        let path = normalized.as_str();
        let secondary = self.document_groups.contains(path);
        if self.session.selected_path.as_deref() == Some(path) {
            self.document_groups.secondary_active = secondary;
            if !self.editor.is_dirty()
                && !self.session.loading_string_table()
                && (self.document_groups.installed_view != Some(self.view_stamp())
                    || !self.selected_entry_unchanged(path))
            {
                self.refresh_selected_file();
            }
            return;
        }

        let switching_groups = secondary != self.document_groups.secondary_active;
        let cached = self.document_groups.views.remove(path);
        let previous = self.session.selected_path.clone();
        let parked = switching_groups.then(|| std::mem::take(&mut self.document_groups.parked));
        // The inactive pane may still show a different tab than the one clicked.
        // Keep that preview before replacing it with the previously active tab.
        let parked = parked.and_then(|snapshot| {
            if snapshot.path.as_deref() == Some(path) {
                Some(snapshot)
            } else {
                if let Some(old_path) = snapshot.path.clone()
                    && self.session.open_tabs.contains(&old_path)
                    && matches!(snapshot.state, PreviewState::Text | PreviewState::Hex)
                    && !self.document_groups.drafts.contains_key(&old_path)
                {
                    self.document_groups.views.insert(old_path, snapshot);
                }
                None
            }
        });
        if let Some(path) = previous {
            let snapshot = self.park_current_document(&path);
            if snapshot.editor.is_dirty() {
                self.document_groups.drafts.insert(path.clone(), snapshot);
                if switching_groups {
                    self.document_groups.parked.path = Some(path);
                }
            } else if switching_groups {
                self.document_groups.parked = snapshot;
            } else if matches!(snapshot.state, PreviewState::Text | PreviewState::Hex) {
                // Retain each open tab's view until it is closed.
                self.document_groups.views.insert(path, snapshot);
            }
        }
        self.document_groups.secondary_active = secondary;
        if let Some(draft) = self.document_groups.drafts.get(path)
            && let Some((mode, links)) = draft.format.script
        {
            self.session.decompile_mode = mode;
            self.session.auto_links = links;
        }
        let doc = self
            .session
            .select_file_preserving(path, |path| self.document_groups.has_draft(path));
        let mut candidate = cached.or(parked);
        // A cold large table is decoded asynchronously. Its placeholder cannot
        // validate the base yet; retain the view until the decode completes.
        if self.session.loading_string_table()
            && let Some(snapshot) = candidate.take()
        {
            self.document_groups.views.insert(path.to_owned(), snapshot);
        }
        let reusable_view = candidate
            .filter(|snapshot| self.view_matches_selected(snapshot, path))
            .map(|snapshot| (snapshot.editor, snapshot.active_tab));
        self.sync_editor_document_with_view(doc, reusable_view);
        if !self.editor.is_dirty() {
            self.sync_convenience_to_ui();
        }
    }

    fn view_matches_selected(&self, snapshot: &ParkedDocument, path: &str) -> bool {
        matches!(snapshot.state, PreviewState::Text | PreviewState::Hex)
            && snapshot.path.as_deref() == Some(path)
            && snapshot.base.matches(&self.session)
            && snapshot.format == self.current_document_format()
    }

    // Called only after the background decoder has installed the final bytes.
    pub(crate) fn take_decoded_view(&mut self) -> Option<(CodeEditor, usize)> {
        let path = self.session.selected_path.as_ref()?.clone();
        let snapshot = self.document_groups.views.remove(&path)?;
        self.view_matches_selected(&snapshot, &path)
            .then_some((snapshot.editor, snapshot.active_tab))
    }

    fn selected_entry_unchanged(&self, path: &str) -> bool {
        // Direct replacements need not advance history. Verify the bytes on
        // explicit re-selection, never while painting the tabs.
        let Some(source) = self.session.source_clone() else {
            return false;
        };
        let source = source.read().unwrap_or_else(|e| e.into_inner());
        let selected = self.session.selected_raw.as_slice();
        if source.entry_size(path) != Some(selected.len()) {
            return false;
        }
        // Equal sizes alone are not proof of unchanged content. Borrow mapped
        // entries and in-memory overrides rather than cloning them for comparison.
        match &*source {
            crate::core::archive::Source::Classic(pack) => {
                pack.file_data_by_path(path).as_deref() == Some(selected)
            }
            crate::core::archive::Source::Npk(pack) => pack.read_slice(path) == Some(selected),
            _ => source.read_file(path) == selected,
        }
    }

    fn park_current_document(&mut self, path: &str) -> ParkedDocument {
        let mut parked = ParkedDocument {
            path: Some(path.to_owned()),
            ..Default::default()
        };
        let dirty = self.editor.is_dirty();
        if !dirty && self.document_groups.installed_view != Some(self.view_stamp()) {
            // A service-side refresh has replaced the bytes, not the editor.
            // Re-read for preview instead of labelling old text with the new base.
            return parked;
        }
        parked.revision = self.session.history.revision();
        parked.format = self.current_document_format();
        parked.state = if dirty {
            PreviewState::Text
        } else if self.session.loading_string_table() {
            PreviewState::Deferred
        } else {
            PreviewState::for_bytes(
                self.session.selected_raw.len(),
                self.session.rendered.as_ref(),
            )
        };
        if parked.state != PreviewState::Deferred {
            parked.base = self.draft_base.take().unwrap_or_else(|| {
                DocumentBase::new(
                    std::mem::take(&mut self.session.selected_raw),
                    self.session.rendered.as_ref(),
                )
            });
            std::mem::swap(&mut parked.editor, &mut self.editor);
            parked.active_tab = self.active_tab;
        }
        parked
    }

    fn document_format(&self, script: bool) -> DocumentFormat {
        DocumentFormat {
            encoding: self.session.encoding_idx,
            script: script.then_some((self.session.decompile_mode, self.session.auto_links)),
        }
    }

    fn current_document_format(&self) -> DocumentFormat {
        self.document_format(
            matches!(self.session.rendered, Some(Rendered::Script { .. }))
                || self.session.source_is_nkpi
                    && matches!(self.session.rendered, Some(Rendered::Hex)),
        )
    }

    fn view_stamp(&self) -> (u64, u64, DocumentFormat) {
        (
            self.session.media_revision,
            self.session.history.revision(),
            self.current_document_format(),
        )
    }

    pub(crate) fn has_editor_text(&self) -> bool {
        !self.session.loading_string_table()
            && (self.editor.is_dirty()
                || matches!(
                    &self.session.rendered,
                    Some(Rendered::Text { text, .. } | Rendered::Script { text, .. })
                        if text.len() <= MAX_EDITOR_BYTES
                ))
    }

    pub(crate) fn restore_document_draft(&mut self) -> bool {
        self.document_groups.installed_view = Some(self.view_stamp());
        if self.session.loading_string_table() {
            return false;
        }
        let Some(path) = &self.session.selected_path else {
            return false;
        };
        if let Some(mut draft) = self.document_groups.drafts.remove(path) {
            draft.editor.set_read_only(
                !self.session.is_editable_file() || !draft.base.matches(&self.session),
            );
            self.editor = draft.editor;
            self.active_tab = draft.active_tab;
            self.draft_base = Some(draft.base);
            // A background string-table load may finish after the initial tab switch.
            self.sync_convenience_to_ui();
            self.dirty = true;
            return true;
        }
        false
    }

    pub(crate) fn prune_document_groups(&mut self) {
        let groups = &mut self.document_groups;
        groups
            .views
            .retain(|path, _| self.session.open_tabs.contains(path));
        groups
            .secondary_tabs
            .retain(|path| self.session.open_tabs.contains(path));
        if groups
            .parked
            .path
            .as_ref()
            .is_some_and(|path| !self.session.open_tabs.contains(path))
        {
            groups.parked = ParkedDocument::default();
        }
        if let Some(path) = &self.session.selected_path {
            let secondary = groups.contains(path);
            if secondary != groups.secondary_active {
                groups.secondary_active = secondary;
                groups.parked = ParkedDocument::default();
            }
        }
        if groups.secondary_tabs.is_empty() {
            groups.secondary_active = false;
            groups.sync_scroll = false;
            if groups.parked.path.is_some() {
                let parked = std::mem::take(&mut groups.parked);
                let parked_path = parked.path.clone();
                if let Some(path) = parked_path
                    && self.session.open_tabs.contains(&path)
                    && matches!(parked.state, PreviewState::Text | PreviewState::Hex)
                    && !groups.drafts.contains_key(&path)
                {
                    groups.views.insert(path, parked);
                }
            }
        }
    }

    fn render_group_tabs(
        &mut self,
        ui: &mut Ui<'_>,
        secondary: bool,
        compact: bool,
    ) -> Option<TabAction> {
        let group = &self.document_groups;
        let tabs: Vec<&str> = self
            .session
            .open_tabs
            .iter()
            .filter(|path| group.contains(path) == secondary)
            .map(String::as_str)
            .collect();
        let active = secondary == group.secondary_active;
        let selected = if active {
            &self.session.selected_path
        } else {
            &group.parked.path
        };
        let reveal = active && *selected != self.last_selected_tab;
        if active {
            self.last_selected_tab.clone_from(selected);
        }
        if tabs.is_empty() {
            ui.spacer();
            return None;
        }
        let theme = ui.theme();
        let max_tab_width = if compact {
            let reserved = if tabs.len() > 1 {
                theme.control_height_sm + 6.0
            } else {
                0.0
            };
            (ui.available_width() - reserved).clamp(0.0, 208.0)
        } else {
            208.0
        };
        // A clipped neighbour can expose just its close button. Below two readable
        // tab widths keep only the active tab, but retain the full list for switching.
        let active_only = compact && max_tab_width < 200.0 && selected.is_some();
        let mut action = None;
        ui.scroll()
            .flex_row()
            .w_fill()
            .min_w(0)
            .items_center()
            .gap(4)
            .scrollbar(Scrollbar::Scroll)
            .children(|ui| {
                for (index, &path) in tabs.iter().enumerate() {
                    let is_selected = selected.as_deref() == Some(path);
                    if active_only && !is_selected {
                        continue;
                    }
                    let name = path.rsplit('/').next().unwrap_or(path);
                    let dirty =
                        (active && is_selected && self.editor.is_dirty()) || group.has_draft(path);
                    let label = if dirty {
                        format!("● {name}")
                    } else {
                        name.to_owned()
                    };
                    let width = ui
                        .font_system()
                        .measure(Font::ui(theme.font_size), &label)
                        .ceil()
                        + 50.0;
                    let style = Style::row()
                        .w(width.max(80.0).min(max_tab_width))
                        .px(7)
                        .py(2)
                        .gap(4)
                        .items_center()
                        .rounded(theme.radius_sm)
                        .border(
                            1,
                            if is_selected {
                                theme.accent.alpha(if active { 0.55 } else { 0.3 })
                            } else {
                                theme.border
                            },
                        )
                        .bg(if is_selected {
                            theme.background
                        } else {
                            theme.surface
                        });
                    ui.key(path, |ui| {
                        let style = super::menu_target(ui, style, false);
                        let (close_clicked, tab) = ui
                            .container(style)
                            .hover(|s| {
                                if is_selected {
                                    s
                                } else {
                                    s.bg(theme.surface.mix(theme.accent, 0.10))
                                }
                            })
                            .children_with_response(|ui| {
                                ui.text(&label).w_fill().truncate().tooltip(format_args!(
                                    "{path}\n右键管理标签和文档组 · 拖到另一组或工作区右侧、底部"
                                ));
                                ui.button("关闭标签")
                                    .icon(IconName::Close)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("关闭标签 (Ctrl+W)")
                                    .clicked()
                            });
                        if !group.is_floating() {
                            ui.drag_source(&tab, || DraggedTab(path.to_owned()));
                        }
                        if is_selected && reveal {
                            ui.scroll_into_view(&tab);
                        }
                        if close_clicked || tab.middle_clicked() {
                            action = Some(TabAction::Close(vec![path.to_owned()]));
                        } else if tab.clicked() && (!active || !is_selected) {
                            action = Some(TabAction::Activate(path.to_owned()));
                        }
                        let menu = ui.context_menu(&tab).children(|ui| {
                            tab_menu(ui, &tabs, index, secondary, group.is_floating())
                        });
                        if let Some(Some(item)) = super::track_menu(ui, menu) {
                            action = Some(item);
                        }
                    });
                }
            });

        // The tab itself owns close/split/dock actions through its context menu.
        // A switcher is useful only when there is another document to switch to.
        if tabs.len() > 1 {
            let list = ui
                .button(format_args!("{}", tabs.len()))
                .icon(IconName::List)
                .ghost()
                .small()
                .aria_label("全部标签")
                .tooltip(format_args!(
                    "切换已打开的 {} 个标签 · 右键标签可管理文档组",
                    tabs.len()
                ));
            let list = if compact { list.icon_only() } else { list }.response();
            ui.dropdown_menu(&list).children(|ui| {
                for &path in &tabs {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    let item = ui.menu_item(name).description(path);
                    let item = if selected.as_deref() == Some(path) {
                        item.icon(IconName::Check)
                    } else {
                        item
                    };
                    if item.clicked() {
                        action = Some(TabAction::Activate(path.to_owned()));
                    }
                }
            });
        }
        action
    }

    fn apply_tab_action(&mut self, ui: &mut Ui<'_>, action: TabAction) {
        match action {
            TabAction::Activate(path) => self.activate_document_tab(&path),
            TabAction::Close(paths) => self.request_close_tabs(ui, paths),
            TabAction::CloseAll => self.request_close_tabs(ui, self.session.open_tabs.clone()),
            TabAction::Move(path, placement) => {
                let group = &mut self.document_groups;
                if !group.contains(&path) {
                    group.secondary_tabs.push(path.clone());
                }
                group.placement = placement;
                if placement != GroupPlacement::Floating {
                    group.docked_placement = placement;
                }
                if self.session.selected_path.as_ref() == Some(&path) {
                    group.secondary_active = true;
                } else {
                    self.activate_document_tab(&path);
                }
                if placement == GroupPlacement::Floating {
                    ui.open_window(
                        DocumentGroups::window(),
                        Options::new("文档组")
                            .size(900, 620)
                            .parent(Window::MAIN)
                            .keymap(crate::ui::keymap::default_keymap()),
                    );
                }
            }
            TabAction::Dock(path) => {
                if self.document_groups.is_floating() {
                    self.document_groups.dock();
                } else {
                    let groups = &mut self.document_groups;
                    groups.secondary_tabs.retain(|member| member != &path);
                    if self.session.selected_path.as_ref() == Some(&path) {
                        groups.secondary_active = false;
                    }
                    self.prune_document_groups();
                }
            }
        }
        ui.request_repaint();
    }

    fn render_active_group(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let mut mode_changed = false;
        let mut tab_action = None;

        ui.column().fill().p(8).gap(6).children(|ui| {
            // Shrink the view controls before moving the tabs onto their own line.
            let width = ui.available_width() / t.text_scale.max(1.0);
            let compact = width < 500.0;
            let split = width < 340.0;
            let toolbar = if split { ui.flow() } else { ui.row() };
            toolbar.w_fill().items_center().gap(6).children(|ui| {
                if ui
                    .button("后退")
                    .icon(IconName::ArrowLeft)
                    .icon_only()
                    .ghost()
                    .small()
                    .disabled(self.session.nav_back.is_empty())
                    .tooltip("后退 (Alt+Left)")
                    .clicked()
                {
                    self.nav_go_back();
                }
                if ui
                    .button("前进")
                    .icon(IconName::ArrowRight)
                    .icon_only()
                    .ghost()
                    .small()
                    .disabled(self.session.nav_fwd.is_empty())
                    .tooltip("前进 (Alt+Right)")
                    .clicked()
                {
                    self.nav_go_forward();
                }

                if split {
                    mode_changed = self.render_decode_switch(ui, compact);
                    self.render_workspace_view_switch(ui);
                    ui.line_break();
                }
                ui.key("open-document-tabs", |ui| {
                    ui.row()
                        .w_fill()
                        .min_w(0)
                        .gap(6)
                        .items_center()
                        .children(|ui| {
                            tab_action = self.render_group_tabs(
                                ui,
                                self.document_groups.secondary_active,
                                compact,
                            );
                        });
                });
                if !split {
                    mode_changed = self.render_decode_switch(ui, compact);
                    self.render_workspace_view_switch(ui);
                }
            });

            let Some(path) = self.session.selected_path.clone() else {
                self.media.tile_preview.clear(&self.session);
                self.editor.deactivate_view();
                empty_state(
                    ui,
                    None,
                    "未打开文件",
                    Some("从左侧选择文件，或按 Ctrl+B 切换目录树"),
                );
                return;
            };
            self.sync_lst_diagnostics_ui(ui);
            self.render_document_bar(ui, &path);
            if self.has_editor_text()
                && self.session.source_can_edit
                && (self.has_drafts()
                    || self.has_unsaved_archive_changes()
                    || self.saved_copy_path().is_some()
                    || self.jobs.is_saving())
            {
                let label = if self.jobs.is_saving() {
                    "正在写入 PVF".to_owned()
                } else {
                    self.save_label()
                };
                ui.key("document-save-status", |ui| {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.text(label)
                            .text_sm()
                            .muted()
                            .truncate()
                            .tooltip(self.save_hint());
                        if let Some(path) = self
                            .saved_copy_path()
                            .filter(|_| !self.has_unsaved_archive_changes() && !self.has_drafts())
                        {
                            let filename = path
                                .file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy();
                            ui.text(filename)
                                .text_sm()
                                .muted()
                                .truncate()
                                .tooltip(path.display());
                        }
                    })
                });
            }
            self.render_lst_issue_banner(ui, &path);

            let is_img = self.session.selected_img.is_some();
            let is_text_ani = self.session.selected_ani.is_some()
                && matches!(
                    self.session.rendered,
                    Some(Rendered::Script { .. } | Rendered::Text { .. })
                );
            let is_binary_ani = self.session.selected_ani.is_some() && !is_text_ani;

            // A stale draft remains readable even when the replacement is binary,
            // empty or too large. The mismatched base still prevents applying it.
            if self.active_tab == 0 && self.editor.is_dirty() && !self.session.is_editable_file() {
                self.render_code_editor_host(ui);
                return;
            }
            if self.active_tab != 0
                || is_img
                || is_binary_ani
                || self.session.selected_audio.is_some()
                || !self.has_editor_text()
            {
                self.media.tile_preview.clear(&self.session);
                self.editor.deactivate_view();
            }
            if is_text_ani {
                match self.active_tab {
                    0 => self.render_content_tab(ui),
                    1 => {
                        self.clear_media_hover();
                        self.render_ani_viewer_tab(ui);
                    }
                    _ => {
                        self.clear_media_hover();
                        self.render_hex_tab(ui);
                    }
                }
            } else {
                match self.active_tab {
                    0 if self.session.selected_audio.is_some() => {
                        self.clear_media_hover();
                        self.render_audio_viewer_tab(ui);
                    }
                    0 if is_img => {
                        self.clear_media_hover();
                        self.render_img_viewer_tab(ui);
                    }
                    0 if is_binary_ani => {
                        self.clear_media_hover();
                        self.render_ani_viewer_tab(ui);
                    }
                    0 => self.render_content_tab(ui),
                    _ => {
                        self.clear_media_hover();
                        self.render_hex_tab(ui);
                    }
                }
            }
        });

        if let Some(action) = tab_action {
            self.apply_tab_action(ui, action);
        }
        if mode_changed {
            self.refresh_selected_file();
        }
    }

    fn render_workspace_view_switch(&mut self, ui: &mut Ui<'_>) {
        ui.key("document-view-switch", |ui| {
            if self.session.selected_path.is_some() {
                let previous = self.active_tab;
                let is_img = self.session.selected_img.is_some();
                let is_text_ani = self.session.selected_ani.is_some()
                    && matches!(
                        self.session.rendered,
                        Some(Rendered::Script { .. } | Rendered::Text { .. })
                    );
                let is_binary_ani = self.session.selected_ani.is_some() && !is_text_ani;

                if is_text_ani {
                    if self.active_tab > 2 {
                        self.active_tab = 0;
                    }
                    ui.segmented(&mut self.active_tab).small().children(|g| {
                        g.item(0, "内容");
                        g.item(1, "动画");
                        g.item(2, "Hex");
                    });
                } else {
                    if self.active_tab > 1 {
                        self.active_tab = 0;
                    }
                    let first_label = if is_img {
                        "图像"
                    } else if self.session.selected_audio.is_some() {
                        "音频"
                    } else if is_binary_ani {
                        "动画"
                    } else {
                        "内容"
                    };
                    ui.segmented(&mut self.active_tab).small().children(|g| {
                        g.item(0, first_label);
                        g.item(1, "Hex");
                    });
                }
                if previous != self.active_tab {
                    self.editor.deactivate_view();
                }
            }
        });
    }

    fn render_content_tab(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        if self.session.loading_string_table() {
            let width = ui.available_width();
            self.editor.prime_view_width(width);
            empty_state(ui, None, "正在解码字符串表…", None);
            ui.request_repaint_after(std::time::Duration::from_millis(16));
            return;
        }
        match &self.session.rendered {
            Some(Rendered::Script { text, .. }) | Some(Rendered::Text { text, .. }) => {
                if text.len() > MAX_EDITOR_BYTES {
                    let msg = format!(
                        "文件体积 {:.2} MiB，超出内联编辑上限，请直接导出查看",
                        text.len() as f64 / 1_048_576.0
                    );
                    empty_state(ui, None, &msg, None);
                } else {
                    self.render_code_editor_host(ui);
                }
            }
            Some(Rendered::TooLarge(msg)) => empty_state(ui, None, msg, None),
            Some(Rendered::Hex) => {
                empty_state(ui, None, "二进制数据 — 请切换至 Hex 查看或导出", None);
            }
            Some(Rendered::Empty) | None => empty_state(ui, None, "空文件", None),
        }

        if !self.session.compile_errors.is_empty() {
            let err_box = Style::column()
                .w_fill()
                .h(112)
                .p(8)
                .gap(4)
                .rounded(t.radius)
                .border(1, t.danger)
                .bg(t.muted);
            ui.container(err_box).children(|ui| {
                ui.text(format_args!(
                    "语法错误（{} 处）",
                    self.session.compile_errors.len()
                ))
                .text_sm()
                .font_medium()
                .text_color(t.danger);
                ui.list(self.session.compile_errors.len())
                    .row_height(20)
                    .fill()
                    .show(|ui, i| {
                        let (line, input) = &self.session.compile_errors[i];
                        ui.text(format_args!("L{line}  未能识别：{input}"))
                            .text_sm()
                            .mono()
                            .text_color(t.danger);
                    });
            });
        }
    }

    fn render_code_editor_host(&mut self, ui: &mut Ui<'_>) {
        // A modal owns Escape even if the pointer stayed over a preview button.
        // Otherwise dismiss the preview before Escape clears a selection or search.
        if self.media.active_hover.is_some()
            && (Self::window_dialog_open(ui) || ui.take_key(cpui::Key::Escape))
        {
            self.clear_media_hover();
            self.editor.dismiss_hover(ui.input().pointer);
            ui.request_repaint();
        }
        let mut ed = std::mem::take(&mut self.editor);
        ed.record_kinds = crate::core::game_data::Reference::kinds_for_path(
            self.session.selected_path.as_deref().unwrap_or_default(),
        );
        let palette = self.current_editor_palette(&ui.theme());
        self.media
            .tile_preview
            .show(ui, &mut ed, &self.session, palette);
        // The document bar already shows encoding notes for editable files.
        let status_note = self
            .session
            .text_note
            .as_deref()
            .filter(|_| self.session.is_text_lossy);
        let inlay_max = self.session.annotations.right.inlay_max_chars;

        let resolve_path_fn = |raw: &str, registry_operand: bool| {
            self.session.resolve_editor_link(raw, registry_operand)
        };
        let tag_summary_fn = |sec: &Section, lines: &[String]| {
            self.session.resolve_section_summary(sec, lines, inlay_max)
        };
        let hover_fn = |target: &HoverTarget, doc_lines: &[String], doc_sections: &[Section]| {
            build_hover_card(&self.session, target, doc_sections, doc_lines)
        };
        let completions_fn = |prefix: &str, sections: &[Section]| {
            let norms: Vec<String> = sections.iter().map(|s| s.norm.clone()).collect();
            self.session.complete_tags(prefix, &norms)
        };

        let revision = ed.edit_version();
        let lst_report = self
            .session
            .selected_path
            .as_deref()
            .and_then(|path| self.lst_audit.current_report(path, revision));
        let ctx = EditorCtx {
            palette,
            hover: &hover_fn,
            tag_summary: &tag_summary_fn,
            completions: &completions_fn,
            resolve_path: &resolve_path_fn,
            lst_entries: lst_report.map(|report| (revision, report.entries.as_slice())),
            status_note,
        };
        let out = if let Some(report) = lst_report {
            let icons = &mut self.media.row_icons;
            let mut visible = Vec::new();
            let out = ed.show_with_line_hints(ui, &ctx, &mut |line| {
                let path = lst_item_path(report, line)?;
                let ArchiveLink::File(path) = resolve_path_fn(path, true)? else {
                    return None;
                };
                if let Some(row) = icons.get(&path) {
                    row.name.clone()
                } else {
                    icons.queue_tree_visible(&mut visible, &path);
                    None
                }
            });
            icons.collect_visible(visible);
            out
        } else {
            ed.show(ui, &ctx)
        };
        self.editor = ed;
        if out.changed || self.editor.completion.is_some() || ui.input().secondary {
            self.clear_media_hover();
        } else {
            self.media.editor_hover = out.media_hover;
        }
        if let Some(sound) = out.play_sound {
            if self.media.audio.volume() == 0 {
                ui.toast("试听已静音，点击底栏扬声器恢复");
            } else if let Some(source) = self.session.source_path() {
                self.media
                    .sound
                    .request(source, sound, self.session.media_revision);
                ui.request_repaint();
            } else {
                ui.toast("请先打开对应客户端的资源");
            }
        }

        if out.changed {
            self.track_editor_edits();
            self.sync_lst_diagnostics_ui(ui);
        }
        if let Some(link) = out.archive_link {
            match link {
                ArchiveLink::File(path) => self.navigate_to(&path, 0),
                ArchiveLink::Directory(dir) => self.locate_tree_directory(&dir),
                ArchiveLink::ImageDirectory(dir) => self.open_image_directory(ui, dir),
            }
            ui.request_repaint();
        } else if let Some(path) = self.game_data.reference_jump(
            ui,
            &self.session,
            out.open_reference,
            self.editor.edit_version(),
            !self.jobs.is_busy(),
        ) {
            self.navigate_to(&path, 0);
            ui.request_repaint();
        }
        if out.locate_file {
            self.locate_current_file();
            ui.request_repaint();
        }
        if let Some(norm) = out.edit_tag_bookmark {
            self.open_tag_bookmark_editor(ui, norm);
        }
        if let Some(msg) = out.copy_bookmark_toast {
            ui.toast(msg);
        }
    }

    fn render_hex_tab(&self, ui: &mut Ui<'_>) {
        render_hex_bytes(ui, &self.session.selected_raw);
    }
}

fn lst_item_path(report: &crate::core::script::lst::LstAuditReport, line: usize) -> Option<&str> {
    let first = report
        .entries
        .partition_point(|entry| entry.path_line < line);
    report.entries[first..]
        .iter()
        .take_while(|entry| entry.path_line == line)
        .find_map(|entry| {
            let (_, ext) = entry.raw_path.rsplit_once('.')?;
            (ext.eq_ignore_ascii_case("equ") || ext.eq_ignore_ascii_case("stk"))
                .then_some(entry.raw_path.as_str())
        })
}

fn tab_menu(
    ui: &mut Ui<'_>,
    tabs: &[&str],
    index: usize,
    secondary: bool,
    floating: bool,
) -> Option<TabAction> {
    let path = tabs[index];
    let close =
        |paths: &[&str]| TabAction::Close(paths.iter().map(|path| (*path).to_owned()).collect());
    if ui.menu_item("关闭此标签").clicked() {
        return Some(close(&tabs[index..index + 1]));
    }
    if ui
        .menu_item("关闭其他标签")
        .disabled(tabs.len() < 2)
        .clicked()
    {
        return Some(TabAction::Close(
            tabs.iter()
                .filter(|&&tab| tab != path)
                .map(|tab| (*tab).to_owned())
                .collect(),
        ));
    }
    if ui
        .menu_item("关闭右侧所有标签")
        .disabled(index + 1 == tabs.len())
        .clicked()
    {
        return Some(close(&tabs[index + 1..]));
    }
    if ui
        .menu_item("关闭左侧所有标签")
        .disabled(index == 0)
        .clicked()
    {
        return Some(close(&tabs[..index]));
    }
    ui.separator();
    if ui.menu_item("停靠").disabled(!secondary).clicked() {
        return Some(TabAction::Dock(path.to_owned()));
    }
    for (label, position) in [
        ("浮动", GroupPlacement::Floating),
        ("新建垂直文档组", GroupPlacement::Right),
        ("新建水平文档组", GroupPlacement::Below),
    ] {
        if ui
            .menu_item(label)
            .disabled(position == GroupPlacement::Floating && secondary && floating)
            .clicked()
        {
            return Some(TabAction::Move(path.to_owned(), position));
        }
    }
    ui.separator();
    if ui.menu_item("关闭所有标签").clicked() {
        return Some(TabAction::CloseAll);
    }
    None
}

fn render_hex_bytes(ui: &mut Ui<'_>, bytes: &[u8]) {
    let t = ui.theme();
    let row_count = hex_row_count(bytes.len());
    let panel = Style::column()
        .fill()
        .p(10)
        .gap(4)
        .rounded(t.radius)
        .border(1, t.border)
        .bg(t.background);
    ui.container(panel).children(|ui| {
        ui.text("OFFSET    00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F  |ASCII           |")
            .text_sm()
            .mono()
            .muted();
        ui.separator();
        ui.list(row_count).row_height(21).fill().show(|ui, i| {
            let line = hex_line(bytes, i, 0);
            ui.text(line).text_sm().mono();
        });
    });
}

fn hover_info_to_card(info: HoverInfo) -> HoverCard {
    let lines = info
        .lines
        .into_iter()
        .map(|(text, tone)| {
            let style = match tone {
                HoverTone::Normal => CardStyle::Normal,
                HoverTone::Muted => CardStyle::Muted,
                HoverTone::Accent => CardStyle::Accent,
                HoverTone::Warn => CardStyle::Warn,
            };
            (text, style)
        })
        .collect();
    HoverCard {
        title: info.title,
        lines,
        tag_norm: info.tag_norm,
        copy_text: info.copy_text,
        can_jump_pair: info.can_jump_pair,
        archive_link: info.archive_link,
    }
}

fn build_hover_card(
    session: &WorkspaceSession,
    target: &HoverTarget,
    doc_sections: &[Section],
    doc_lines: &[String],
) -> Option<HoverCard> {
    match target {
        HoverTarget::SoundRef { raw, .. } => Some(HoverCard {
            title: format!("声音 · {raw}"),
            lines: vec![
                (
                    "Ctrl+点击：原速播放一次 · 在底栏调节试听音量".into(),
                    CardStyle::Accent,
                ),
                (
                    "使用当前客户端 audio.xml / SoundPacks / Music；忽略循环与延迟".into(),
                    CardStyle::Muted,
                ),
            ],
            tag_norm: None,
            copy_text: Some(raw.clone()),
            can_jump_pair: false,
            archive_link: None,
        }),
        HoverTarget::Tag {
            raw,
            norm,
            line,
            range,
        } => {
            let mut card = hover_info_to_card(session.describe_tag_hover(
                raw,
                norm,
                *line,
                range,
                doc_sections,
                doc_lines,
            ));
            if crate::core::script::sound::sound_tag(norm) {
                card.lines.push((
                    "声音参数：Ctrl+点击声音字符串，原速播放一次".into(),
                    CardStyle::Accent,
                ));
            }
            Some(card)
        }
        HoverTarget::Link { id, name } => {
            let txt = session.resolve_string_link(*id, name)?;
            Some(HoverCard {
                title: format!("<{id}::{name}>"),
                lines: vec![(format!("→ {txt}"), CardStyle::Normal)],
                tag_norm: None,
                copy_text: Some(txt),
                can_jump_pair: false,
                archive_link: None,
            })
        }
        HoverTarget::Path { raw, lst_id, .. } => {
            let mut card = hover_info_to_card(session.describe_path_hover(raw, lst_id.is_some()));
            if let Some(id) = lst_id {
                card.title = format!("{id} · {}", card.title);
            }
            Some(card)
        }
        HoverTarget::MediaRef { .. } => None,
        HoverTarget::Diagnostic { msg } => {
            let is_lst_diag = msg.starts_with("不存在的注册")
                || msg.starts_with("重复注册")
                || msg.starts_with("重复编号");
            Some(HoverCard {
                title: if is_lst_diag {
                    "LST 注册检查".into()
                } else {
                    "语法诊断".into()
                },
                lines: vec![(msg.clone(), CardStyle::Warn)],
                tag_norm: None,
                copy_text: Some(msg.clone()),
                can_jump_pair: false,
                archive_link: None,
            })
        }
    }
}

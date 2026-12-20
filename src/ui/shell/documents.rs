// SPDX-License-Identifier: GPL-3.0-only
//! Document navigation, tab and draft lifetimes, and editor synchronization.

use std::time::Duration;

use cpui::Ui;

use super::{AradForgeApp, DocumentBase, TreeReveal};
use crate::core::archive::Rendered;
use crate::service::LoadedDocument;
use crate::ui::views::workspace::DocumentGroups;
use crate::ui::widgets::CodeEditor;

impl AradForgeApp {
    pub fn select_file(&mut self, path_lower: &str) {
        self.select_group_document(path_lower);
    }

    pub fn navigate_to(&mut self, path_lower: &str, line0: usize) {
        self.activate_document_tab(path_lower);
        self.goto_document_line(line0);
    }

    pub(crate) fn activate_document_tab(&mut self, path_lower: &str) {
        if let Some(path) = self.session.selected_path.clone()
            && path != path_lower
        {
            self.session
                .record_navigation(path, self.editor.caret().line);
        }
        self.select_file(path_lower);
    }

    fn goto_document_line(&mut self, line: usize) {
        if self.session.loading_string_table() {
            self.pending_document_line =
                self.session.selected_path.clone().map(|path| (path, line));
        } else {
            self.editor.goto_line(line);
        }
    }

    pub(crate) fn nav_go_back(&mut self) {
        self.follow_history(false);
    }

    pub(crate) fn nav_go_forward(&mut self) {
        self.follow_history(true);
    }

    fn follow_history(&mut self, forward: bool) {
        let (from, to) = if forward {
            (&mut self.session.nav_fwd, &mut self.session.nav_back)
        } else {
            (&mut self.session.nav_back, &mut self.session.nav_fwd)
        };
        let Some((target, line)) = from.pop() else {
            return;
        };
        if let Some(path) = self.session.selected_path.clone() {
            to.push((path, self.editor.caret().line));
        }
        self.select_file(&target);
        self.goto_document_line(line);
    }

    pub(crate) fn locate_current_file(&mut self) {
        let Some(path) = self.session.selected_path.clone() else {
            return;
        };
        self.session.reveal_tree_file(&path);
        self.located_tree_dir = None;
        self.show_tree_reveal();
    }

    pub(crate) fn locate_tree_directory(&mut self, dir: &str) {
        if self.session.reveal_tree_dir(dir).is_some() {
            self.located_tree_dir = Some(dir.to_owned());
            self.show_tree_reveal();
        }
    }

    fn show_tree_reveal(&mut self) {
        self.show_left = true;
        self.narrow_left = true;
        self.left_mode = 0;
        self.jobs.discard_search_result();
        self.session.search_result = None;
        self.tree_reveal = TreeReveal::Requested;
    }

    pub(crate) fn in_text_view(&self) -> bool {
        self.active_tab == 0
            && (!self.game_data.open || self.document_groups.floating_is_active())
            && matches!(
                self.session.rendered,
                Some(Rendered::Script { .. } | Rendered::Text { .. })
            )
    }

    pub(crate) fn has_unapplied_edits(&self) -> bool {
        self.editor.is_dirty() || self.document_groups.has_unapplied()
    }

    pub(crate) fn track_editor_edits(&mut self) {
        self.dirty = self.editor.is_dirty();
        if self.dirty {
            self.draft_base.get_or_insert_with(|| {
                DocumentBase::new(
                    self.session.selected_raw.clone(),
                    self.session.rendered.as_ref(),
                )
            });
        } else {
            self.draft_base = None;
        }
    }

    fn tab_draft_version(&self, path: &str) -> Option<u64> {
        if self.session.selected_path.as_deref() == Some(path) && self.editor.is_dirty() {
            Some(self.editor.edit_version())
        } else {
            self.document_groups.draft_version(path)
        }
    }

    pub(crate) fn request_close_tabs(&mut self, ui: &mut Ui<'_>, paths: Vec<String>) {
        if paths.iter().any(|p| self.tab_draft_version(p).is_some()) {
            // The other window can edit even a previously clean target.
            self.dialogs.window(ui.window()).closing_tabs = paths
                .into_iter()
                .map(|path| {
                    let version = self.tab_draft_version(&path);
                    (path, version)
                })
                .collect();
            ui.open_dialog("confirm-close-tabs");
        } else {
            self.close_tab_paths(&paths);
        }
    }

    pub(super) fn apply_text_drafts(&mut self, ui: &mut Ui<'_>, paths: &[String]) -> bool {
        let start = self.session.history.cursor;
        let original = self.session.selected_path.clone();
        self.game_data.close();
        let mut completed = true;
        for path in paths {
            if self.tab_draft_version(path).is_none() {
                continue;
            }
            self.select_file(path);
            self.active_tab = 0;
            if self.session.selected_path.as_ref() != Some(path)
                || self.session.loading_string_table()
            {
                ui.toast(format!("暂时无法加载 {path}，请稍后重试"));
                completed = false;
                break;
            }
            if !self.apply_script_draft(ui, false) {
                completed = false;
                break;
            }
        }
        if self.session.history.cursor > start + 1 {
            self.session
                .history
                .mark_actor_transaction(start, crate::service::history::HistoryActor::User);
        }
        if completed && let Some(path) = original {
            self.select_file(&path);
        }
        completed
    }

    pub(super) fn render_close_tabs_dialog(&mut self, ui: &mut Ui<'_>) {
        let pending = &mut self.dialogs.window(ui.window()).closing_tabs;
        if pending.is_empty() {
            return;
        }
        let (cancel, apply, discard) = ui
            .dialog("confirm-close-tabs")
            .title("关闭标签页前要保留修改吗？")
            .children(|ui| {
                ui.text("下次另存 PVF 时会一起保存。").w_fill();
                ui.flow().gap(8).w_fill().justify_end().children(|ui| {
                    let cancel = ui.button("取消").outline().clicked();
                    let discard = ui.button("放弃修改").danger().clicked();
                    let keep = ui.button("保留修改").primary().clicked();
                    (cancel, keep, discard)
                })
            })
            .unwrap_or_default();
        if apply || discard {
            let targets = std::mem::take(pending);
            ui.close_dialog("confirm-close-tabs");
            if targets
                .iter()
                .any(|(path, version)| self.tab_draft_version(path) != *version)
            {
                ui.toast("确认期间草稿已变化，已保留标签，请重新关闭");
                return;
            }
            let paths: Vec<_> = targets.into_iter().map(|(path, _)| path).collect();
            if !apply || self.apply_text_drafts(ui, &paths) {
                self.close_tab_paths(&paths);
            }
        } else if cancel || ui.dialog_dismissed("confirm-close-tabs") {
            pending.clear();
            ui.close_dialog("confirm-close-tabs");
        }
    }

    fn close_tab_paths(&mut self, paths: &[String]) {
        let closing = |path: &str| paths.iter().any(|target| target == path);
        if let Some(active) = self.session.selected_path.as_ref()
            && closing(active)
        {
            let position = self
                .session
                .open_tabs
                .iter()
                .position(|path| path == active)
                .unwrap_or(0);
            let secondary = self.document_groups.contains(active);
            let next = self
                .session
                .open_tabs
                .iter()
                .enumerate()
                .filter(|(_, path)| !closing(path))
                .min_by_key(|(index, path)| {
                    (
                        self.document_groups.contains(path) != secondary,
                        index.abs_diff(position),
                        *index < position,
                    )
                })
                .map(|(_, path)| path.clone());
            self.editor.mark_saved();
            self.draft_base = None;
            if let Some(path) = next {
                self.select_file(&path);
            }
        }
        for path in paths {
            self.document_groups.discard_draft(path);
        }
        let previous = self.session.selected_path.clone();
        let next_doc = self.session.remove_tabs(0, closing);
        if self.session.selected_path != previous {
            self.sync_editor_document(next_doc);
        }
        self.prune_document_groups();
    }

    pub(super) fn reset_editor_view(&mut self) {
        self.jobs.discard_search_result();
        self.document_groups = DocumentGroups::default();
        self.draft_base = None;
        // A background open can finish while a quick edit is on screen. Never
        // reinterpret an old tag, path or confirmation in the new archive.
        self.dialogs.pending_main_action = None;
        self.dialogs.editing_tree_note = None;
        self.dialogs.tree_op = None;
        self.dialogs.tree_clipboard = None;
        self.dialogs.lst_code_cache.clear();
        self.dialogs.batch = None;
        self.session.search_layers.clear();
        self.dialogs.editing_tree_note_text.clear();
        for dialogs in &mut self.dialogs.windows {
            dialogs.closing_tabs.clear();
            dialogs.editing_tag = None;
            dialogs.editing_tag_comment.clear();
            dialogs.lst_check = None;
        }
        self.lst_audit.clear();
        self.editor.find = Default::default();
        self.editor.set_text(String::new(), true);
        self.clear_media_hover();
        self.media.hover_cache = None;
        self.media.pinned = Default::default();
        self.media.viewer.invalidate_bitmap();
        self.last_loaded_path = None;
        self.pending_document_line = None;
        self.last_selected_tab = None;
        self.tree_reveal = TreeReveal::Idle;
        self.located_tree_dir = None;
        self.dirty = false;
    }

    pub(crate) fn refresh_selected_file(&mut self) {
        self.track_editor_edits();
        let doc = self.session.refresh_selected_file();
        self.sync_editor_document(doc);
    }

    pub(super) fn poll_string_table(&mut self, ui: &mut Ui<'_>) {
        if let Some(doc) = self.session.poll_string_tables()
            && !self.session.loading_string_table()
        {
            let view = self.take_decoded_view();
            self.sync_editor_document_with_view(Some(doc), view);
        }
        if self.session.loading_string_table() {
            ui.request_repaint_after(Duration::from_millis(16));
        }
    }

    pub(crate) fn sync_editor_document(&mut self, doc: Option<LoadedDocument>) {
        self.sync_editor_document_with_view(doc, None);
    }

    pub(crate) fn sync_editor_document_with_view(
        &mut self,
        doc: Option<LoadedDocument>,
        view: Option<(CodeEditor, usize)>,
    ) {
        let cur_path = self.session.selected_path.clone();
        if self.last_loaded_path != cur_path {
            self.located_tree_dir = None;
            self.tree_reveal = if cur_path.is_some() {
                TreeReveal::Requested
            } else {
                TreeReveal::Idle
            };
        }
        let same_file = self.last_loaded_path == cur_path && cur_path.is_some();
        if same_file {
            if self.session.loading_string_table() {
                return;
            }
            if self.editor.is_dirty() {
                self.editor.set_read_only(
                    !self.session.is_editable_file()
                        || self
                            .draft_base
                            .as_ref()
                            .is_some_and(|base| !base.matches(&self.session)),
                );
                return;
            }
        }
        self.draft_base = None;
        self.last_loaded_path.clone_from(&cur_path);
        self.clear_media_hover();
        // A new or reloaded document may resolve the same ANI reference differently.
        self.media.hover_cache = None;
        if !same_file {
            self.active_tab = 0;
            self.media.viewer.invalidate_bitmap();
        }
        self.dirty = false;
        if !self.restore_document_draft() {
            match (view, doc) {
                (Some((mut editor, active_tab)), Some(doc)) => {
                    editor.set_read_only(doc.read_only);
                    self.editor = editor;
                    self.active_tab = active_tab;
                }
                (None, Some(d)) => match (d.prepared, same_file) {
                    (Some(text), true) => {
                        self.editor.set_prepared_text_keep_view(text, d.read_only)
                    }
                    (Some(text), false) => self.editor.set_prepared_text(text, d.read_only),
                    (None, true) => self.editor.set_text_keep_view(d.text, d.read_only),
                    (None, false) => self.editor.set_text(d.text, d.read_only),
                },
                (_, None) => self.editor.set_text(String::new(), true),
            }
        }
        if let Some((path, _)) = &self.pending_document_line
            && cur_path.as_ref() != Some(path)
        {
            self.pending_document_line = None;
        }
        if !self.session.loading_string_table()
            && let Some((_, line)) = self.pending_document_line.take()
        {
            self.editor.goto_line(line);
        }
        self.lst_audit.clear();
        self.sync_lst_diagnostics();
    }
}

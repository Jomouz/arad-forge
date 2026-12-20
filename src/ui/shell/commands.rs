// SPDX-License-Identifier: GPL-3.0-only
//! Route window shortcuts and execute editor, history and dialog commands.

use std::time::Instant;

use cpui::{Ui, Window};

use super::{AradForgeApp, MainAction};
use crate::core::catalog::KNOWN_FILE_TYPE_EXTS;
use crate::core::catalog::dict::extract_path_ext;
use crate::service::diagnostics::{Field, count, millis};
use crate::service::{CheckOutcome, EditOutcome};
use crate::ui::keymap::{Command, KEYMAP_BINDINGS};
use crate::ui::views::workspace::DocumentGroups;

impl AradForgeApp {
    pub(super) fn handle_actions(&mut self, ui: &mut Ui<'_>) {
        if ui.window() == DocumentGroups::window() && !self.document_groups.is_floating() {
            // Docking can repaint the empty window before App::update runs.
            // Use the normal close path to release its picker and modal state.
            ui.request_close();
            return;
        }
        // A reply releases the slot, but commands sent while it was occupied
        // must not start another picker on the very same pass.
        let picking = self.dialogs.window(ui.window()).picker.is_some();
        self.handle_file_dialog_results(ui);
        // These commands own workspace-wide state and dialogs only declared
        // in the main window. Reuse its normal command dispatch and save guard.
        if ui.window() == Window::MAIN
            && let Some(action) = self.dialogs.pending_main_action.take()
        {
            // Unlike a key press, Ui::trigger bypasses CPUI's modal scope.
            // Reject rather than queue: a delayed save/open could target a new document.
            if picking || Self::window_dialog_open(ui) {
                ui.toast("请先完成主窗口的对话框，再重试");
                return;
            }
            match action {
                MainAction::Command(command) => ui.trigger(command),
                MainAction::Open(path) => {
                    self.start_open_background(ui, path);
                    return;
                }
            }
        }
        if picking {
            return;
        }
        if ui.window() != Window::MAIN
            && let Some(command) = [Command::QuickOpen, Command::Palette, Command::SaveCopy]
                .into_iter()
                .find(|&command| ui.action(command))
        {
            self.dialogs
                .pending_main_action
                .get_or_insert(MainAction::Command(command));
            ui.waker().wake();
            return;
        }
        if self.navigation_shortcuts(ui) {
            return;
        }
        if ui.action(Command::OpenArchive) {
            self.trigger_open_dialog(ui);
        }
        if ui.action(Command::ToggleTheme) {
            self.toggle_theme_polarity();
        }
        if ui.action(Command::ToggleLeftPane) {
            self.toggle_left(ui);
        }
        if ui.action(Command::ToggleRightPane) {
            self.toggle_right(ui);
        }
        if ui.action(Command::OpenAnnotations) {
            ui.open_dialog("annotations-studio");
        }
        if ui.action(Command::RenameSelected)
            && ui.window() == Window::MAIN
            && !self.game_data.open
            && !self.editor.has_focus()
            && !Self::window_dialog_open(ui)
            && self.session.source_can_edit_tree
            && let Some(path) = self.session.selected_path.clone()
        {
            self.open_rename_dialog(ui, false, path, None, false);
        }
        if self.document_groups.floating_is_active() == (ui.window() == DocumentGroups::window()) {
            self.handle_document_actions(ui);
        }
    }

    fn handle_document_actions(&mut self, ui: &mut Ui<'_>) {
        if self.game_data.open && !self.document_groups.floating_is_active() {
            self.editor.deactivate_view();
            return;
        }
        let text = self.in_text_view();
        if !text {
            self.editor.deactivate_view();
        }
        if text && self.session.is_editable_file() && ui.action(Command::ApplyEdit) {
            self.apply_script_edit(ui);
        }
        if ui.action(Command::CloseTab)
            && let Some(path) = self.session.selected_path.clone()
        {
            self.request_close_tabs(ui, vec![path]);
        }
        if text
            && self.editor.has_focus()
            && self.session.is_editable_file()
            && ui.action(Command::FormatDocument)
        {
            self.run_safe_format(ui);
        }
        if ui.action(Command::NavBack) || ui.back_pressed() {
            self.nav_go_back();
        }
        if ui.action(Command::NavForward) || ui.forward_pressed() {
            self.nav_go_forward();
        }

        if !text {
            return;
        }
        for &(_, cmd) in KEYMAP_BINDINGS {
            if let Some(ed_cmd) = cmd.to_editor_cmd()
                && (self.editor.has_focus()
                    || matches!(
                        cmd,
                        Command::Find
                            | Command::Replace
                            | Command::GotoLine
                            | Command::GotoSymbol
                            | Command::EditTagBookmark
                    ))
                && ui.action(cmd)
            {
                self.editor.push_cmd(ed_cmd);
            }
        }
    }

    pub(crate) fn apply_script_edit(&mut self, ui: &mut Ui<'_>) -> bool {
        self.apply_script_draft(ui, true)
    }

    pub(super) fn apply_script_draft(&mut self, ui: &mut Ui<'_>, report_success: bool) -> bool {
        if self.jobs.is_saving() {
            ui.toast("正在写入副本，请稍后再应用正文");
            return false;
        }
        if !self.editor.is_dirty() {
            return true;
        }
        if self
            .draft_base
            .as_ref()
            .is_some_and(|base| !base.matches(&self.session))
        {
            ui.toast("文件内容已变化，请复制需要的修改，再关闭并重新打开标签");
            return false;
        }
        if !self.session.is_editable_file() {
            ui.toast("当前条目无法应用草稿");
            return false;
        }
        let current_text = self.editor.text();
        let started = Instant::now();
        let outcome = self.session.apply_edit(&current_text);
        let (status, count_errors) = match &outcome {
            EditOutcome::NotEditable => ("not_editable", 0),
            EditOutcome::Applied { .. } => ("applied", 0),
            EditOutcome::CompileFailed { diagnostics, .. } => ("compile_failed", diagnostics.len()),
            EditOutcome::EncodeFailed { .. } => ("encode_failed", 0),
        };
        self.diagnostics.outcome(
            "editor.apply",
            status == "applied",
            [
                ("status", Field::Label(status)),
                ("diagnostics", count(count_errors)),
                ("elapsed_ms", millis(started.elapsed().as_millis())),
            ],
        );
        match outcome {
            EditOutcome::NotEditable => {
                ui.toast("当前条目无法应用草稿");
                false
            }
            EditOutcome::Applied { toast, reloaded } => {
                self.editor.set_diagnostics(Vec::new());
                self.editor.mark_saved();
                self.draft_base = None;
                self.sync_editor_document(reloaded);
                if report_success {
                    ui.toast(toast);
                }
                true
            }
            EditOutcome::CompileFailed { toast, diagnostics } => {
                self.editor.set_diagnostics(diagnostics);
                ui.toast(toast);
                false
            }
            EditOutcome::EncodeFailed { toast } => {
                ui.toast(toast);
                false
            }
        }
    }

    pub(crate) fn checkout_history_step(&mut self, ui: &mut Ui<'_>, target: usize) {
        if self.has_drafts() || self.jobs.is_saving() {
            ui.toast("请先应用或放弃草稿，并等另存完成后再回滚历史");
            return;
        }
        let result = self.session.checkout_history(target);
        self.diagnostics.outcome(
            "editor.history_checkout",
            result.is_ok(),
            [("step", count(target))],
        );
        match result {
            Ok((toast, doc)) => {
                let renames = std::mem::take(&mut self.session.last_checkout_renames);
                if !renames.is_empty() {
                    self.document_groups.rename_paths(&renames);
                    if let Some(last) = &self.last_loaded_path
                        && let Some((_, next)) = renames.iter().find(|(old, _)| old == last)
                    {
                        self.last_loaded_path = Some(next.clone());
                    }
                }
                self.editor.set_diagnostics(Vec::new());
                self.sync_editor_document(doc);
                self.prune_document_groups();
                self.tag_filter_cache = None;
                self.dialogs.lst_code_cache.clear();
                self.lst_audit.clear();
                self.sync_convenience_to_ui();
                ui.toast(toast);
            }
            Err(msg) => {
                ui.toast(msg);
            }
        }
    }

    pub(crate) fn jump_to_history_step(&mut self, step_index: usize) {
        if let Some(step) = self.session.history.steps.get(step_index).cloned() {
            self.active_tab = 0;
            self.navigate_to(&step.path, step.line0);
        }
    }

    pub(crate) fn run_safe_format(&mut self, ui: &mut Ui<'_>) {
        if !self.session.is_editable_file() {
            return;
        }
        let orig_lines = self.editor.lines().to_vec();
        let orig_states = self.editor.states().to_vec();
        let current_text = self.editor.text();
        let result = self
            .session
            .safe_format(&orig_lines, &orig_states, &current_text);
        self.diagnostics
            .outcome("editor.format", result.is_ok(), []);
        match result {
            Ok(formatted) => {
                let now_ms = ui.elapsed().as_millis() as u64;
                self.editor.replace_all_text(&formatted, now_ms);
                self.track_editor_edits();
                ui.toast("已格式化");
            }
            Err(msg) => {
                ui.toast(msg);
            }
        }
    }

    pub(crate) fn run_syntax_check(&mut self, ui: &mut Ui<'_>) {
        let text = self.editor.text();
        let result = self.session.syntax_check(&text);
        if let CheckOutcome::Failed { diagnostics, .. } = &result {
            self.diagnostics.outcome(
                "editor.syntax_check",
                false,
                [("diagnostics", count(diagnostics.len()))],
            );
        } else if matches!(result, CheckOutcome::Passed { .. }) {
            self.diagnostics.outcome("editor.syntax_check", true, []);
        }
        match result {
            CheckOutcome::Passed { toast } => {
                self.editor.set_diagnostics(Vec::new());
                match self.open_lst_check_results(ui) {
                    Some(true) => {
                        let count_issues = self
                            .dialogs
                            .window(ui.window())
                            .lst_check
                            .as_ref()
                            .map_or(0, |d| {
                                d.report.duplicate_paths.len()
                                    + d.report.missing_entries.len()
                                    + d.report.duplicate_ids.len()
                            });
                        self.diagnostics.outcome(
                            "editor.lst_check",
                            false,
                            [("issues", count(count_issues))],
                        );
                    }
                    Some(false) => {
                        self.diagnostics.outcome("editor.lst_check", true, []);
                        let total = self
                            .lst_audit
                            .report
                            .as_ref()
                            .map_or(0, |r| r.entries.len());
                        ui.toast(format!(
                            "{toast} · .lst 检查通过（共 {total} 条注册，无重复或缺失）"
                        ));
                    }
                    None => {
                        ui.toast(toast);
                    }
                }
            }
            CheckOutcome::Failed { toast, diagnostics } => {
                self.editor.set_diagnostics(diagnostics);
                ui.toast(toast);
            }
            CheckOutcome::ReadOnly { toast } => match self.open_lst_check_results(ui) {
                Some(true) => {}
                Some(false) => {
                    let total = self
                        .lst_audit
                        .report
                        .as_ref()
                        .map_or(0, |r| r.entries.len());
                    ui.toast(format!(
                        ".lst 检查通过（共 {total} 条注册，无重复或缺失，当前文件只读）"
                    ));
                }
                None => {
                    ui.toast(toast);
                }
            },
        }
    }

    pub fn open_annotations_studio(&mut self, ui: &mut Ui<'_>, tab: usize) {
        let studio = &mut self.dialogs.window(ui.window()).studio;
        studio.tab = tab.min(3);
        if studio.tab == 3 {
            studio.cache_usage = None;
        }
        ui.open_dialog("annotations-studio");
    }

    pub fn queue_open_annotations_studio(&mut self, tab: usize) {
        self.dialogs.pending_open_studio = Some(tab.min(3));
    }

    pub fn queue_open_ai_assist_dialog(&mut self) {
        self.ai.pending_open_dialog = true;
    }

    pub fn queue_open_about_dialog(&mut self) {
        self.dialogs.pending_open_about = true;
    }

    pub(crate) fn open_tag_bookmark_editor(&mut self, ui: &mut Ui<'_>, norm: String) {
        let cur_ext = self
            .session
            .selected_path
            .as_deref()
            .and_then(extract_path_ext);
        let vk = &self.session.tag_index.version_key;

        let dialogs = self.dialogs.window(ui.window());
        let existing_rule = self.session.tag_store.lookup_user_rule(vk, cur_ext, &norm);

        if let Some(rule) = existing_rule {
            dialogs.editing_tag_scope_idx = if rule.scope == "*" { 0 } else { 1 };
            dialogs.editing_tag_ext.clone_from(&rule.file_type);
            dialogs.editing_tag_comment.clone_from(&rule.comment);
        } else {
            dialogs.editing_tag_scope_idx = 0;
            dialogs.editing_tag_ext = cur_ext
                .filter(|ext| {
                    KNOWN_FILE_TYPE_EXTS
                        .iter()
                        .any(|(known, _)| known.eq_ignore_ascii_case(ext))
                })
                .map(str::to_owned);
            dialogs.editing_tag_comment = self.session.resolve_tag_comment_for_edit(&norm);
        }
        dialogs.editing_tag = Some(norm);
        ui.open_dialog("edit-tag");
    }

    pub(crate) fn open_tree_note_editor(
        &mut self,
        ui: &mut Ui<'_>,
        is_dir: bool,
        full_path: String,
    ) {
        let current = if is_dir {
            self.session
                .annotations
                .effective_dir_note_ref(&full_path)
                .map(str::to_owned)
                .unwrap_or_default()
        } else {
            self.session
                .annotations
                .file_notes
                .get(&full_path)
                .cloned()
                .unwrap_or_default()
        };
        self.dialogs.editing_tree_note = Some((is_dir, full_path));
        self.dialogs.editing_tree_note_text = current;
        ui.open_dialog("edit-tree-note");
    }
}

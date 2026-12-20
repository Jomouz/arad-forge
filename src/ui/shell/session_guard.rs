// SPDX-License-Identifier: GPL-3.0-only
//! One guard for replacing or leaving a workspace. Save points refer to archive
//! steps, not cursor positions: a new branch can have the very same length.

use std::{cell::Cell, collections::HashSet, path::PathBuf};

use cpui::{Ui, Window};

use super::{AradForgeApp, ArchiveDropApproval};
use crate::core::archive::{OutputVersion, Publish, check_output_source};
use crate::service::{EditHistory, StepMutation, encoding_choice_from_idx};

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Checkpoint {
    files: Vec<(usize, String)>,
    output: Option<PathBuf>,
}

fn file_steps(history: &EditHistory) -> impl DoubleEndedIterator<Item = (usize, &str)> {
    history.steps[..history.cursor].iter().filter_map(|s| {
        matches!(s.mutation(), StepMutation::FileBytes { .. }).then_some((s.id, s.path.as_str()))
    })
}

impl Checkpoint {
    fn capture(history: &EditHistory) -> Self {
        Self {
            files: file_steps(history)
                .map(|(id, path)| (id, path.to_owned()))
                .collect(),
            output: None,
        }
    }

    fn differs(&self, history: &EditHistory) -> bool {
        self.files.last().map(|f| f.0) != file_steps(history).next_back().map(|f| f.0)
    }

    fn changed_files(&self, history: &EditHistory) -> usize {
        let common = self
            .files
            .iter()
            .zip(file_steps(history))
            .take_while(|(a, b)| a.0 == b.0)
            .count();
        self.files[common..]
            .iter()
            .map(|(_, path)| path.as_str())
            .chain(file_steps(history).skip(common).map(|(_, path)| path))
            .collect::<HashSet<_>>()
            .len()
    }
}

#[derive(Hash)]
pub(crate) enum Transition {
    Open(PathBuf, usize),
    Close,
    Quit,
}

struct SaveRequest {
    approval: ArchiveDropApproval,
    after: Option<Transition>,
    overwrite: Option<(Window, PathBuf, OutputVersion)>,
}

#[derive(Default)]
pub(super) struct SessionGuard {
    pub(super) saved: Checkpoint,
    changed: Cell<Option<(u64, usize)>>,
    saving: Option<Checkpoint>,
    request: Option<SaveRequest>,
    prompt: Option<Transition>,
    pub(super) opening: Option<(ArchiveDropApproval, usize)>,
}

impl SessionGuard {
    pub(super) fn cancel_save_picker(&mut self) {
        if self.saving.is_none() {
            self.request = None;
        }
    }

    pub(super) fn release_window(&mut self, window: Window) {
        if self
            .request
            .as_ref()
            .and_then(|r| r.overwrite.as_ref())
            .is_some_and(|entry| entry.0 == window)
        {
            self.cancel_save_picker();
        }
    }
}

impl AradForgeApp {
    pub fn has_unsaved_archive_changes(&self) -> bool {
        self.guard.saved.differs(&self.session.history)
    }

    pub(crate) fn save_label(&self) -> String {
        let count = self.unsaved_files();
        match (self.has_drafts(), count) {
            (true, 0) => "草稿未应用".into(),
            (true, _) => format!("有草稿 · 待另存 {count}"),
            (false, 0) if self.saved_copy_path().is_some() => "已另存".into(),
            (false, 0) => "无待保存修改".into(),
            (false, _) => format!("待另存 {count} 文件"),
        }
    }

    pub(crate) fn save_hint(&self) -> String {
        let mut hint = "Ctrl+S 将正文应用到会话；Ctrl+Shift+S 另存 PVF 副本".to_owned();
        if let Some(path) = self.saved_copy_path() {
            hint.push_str(&format!("\n最近另存：{}", path.display()));
        }
        hint
    }

    pub fn saved_copy_path(&self) -> Option<&std::path::Path> {
        self.guard.saved.output.as_deref()
    }

    pub(crate) fn has_drafts(&self) -> bool {
        self.has_unapplied_edits() || self.game_data.has_drafts()
    }

    pub(super) fn unsaved_files(&self) -> usize {
        let history = &self.session.history;
        if let Some((revision, count)) = self.guard.changed.get()
            && revision == history.revision()
        {
            return count;
        }
        let count = self.guard.saved.changed_files(history);
        self.guard.changed.set(Some((history.revision(), count)));
        count
    }

    pub(crate) fn request_transition(&mut self, ui: &mut Ui<'_>, next: Transition) {
        if self.guard.request.is_some() || self.jobs.is_saving() || self.jobs.is_opening() {
            ui.toast("正在读取或另存封包，请稍后重试");
            return;
        }
        if self.recovery.has_pending_record() {
            ui.toast("请先处理当前封包的恢复记录");
            return;
        }
        if self.dialogs.dropped_archive.is_some() || self.guard.prompt.is_some() {
            return;
        }
        if self.has_drafts() || self.has_unsaved_archive_changes() {
            self.guard.prompt = Some(next);
            ui.open_dialog("confirm-close");
        } else {
            self.continue_transition(ui, next);
        }
    }

    pub(super) fn continue_transition(&mut self, ui: &mut Ui<'_>, next: Transition) {
        match next {
            Transition::Open(path, encoding) => {
                let waker = ui.waker();
                self.session.logs.push(format!("[打开] {}", path.display()));
                if self
                    .jobs
                    .spawn_open(path, encoding_choice_from_idx(encoding), move || {
                        waker.wake()
                    })
                {
                    self.guard.opening = Some((self.archive_drop_approval(), encoding));
                }
            }
            Transition::Close => self.discard_session(ui),
            Transition::Quit => {
                self.finish_recovery(ui);
                self.dialogs.force_close_window = true;
                self.remember_workspace();
                self.persist_prefs();
                self.persist_annotations();
                ui.close_window();
            }
        }
    }

    pub(super) fn approve_open(&mut self, ui: &mut Ui<'_>) -> bool {
        if let Some((approval, encoding)) = self.guard.opening.take() {
            if !self.archive_drop_still_approved(&approval) {
                ui.toast("打开封包时又有了改动，请重新确认");
                return false;
            }
            self.session.encoding_idx = encoding;
        } else if self.has_drafts() || self.has_unsaved_archive_changes() {
            ui.toast("打开封包时又有了改动，请重新确认");
            return false;
        }
        true
    }

    pub(crate) fn save_before(&mut self, ui: &mut Ui<'_>, after: Option<Transition>) {
        if self.recovery.has_pending_record() {
            ui.toast("请先处理当前封包的恢复记录");
            return;
        }
        if self.guard.request.is_some() || !self.allow_pvf_save(ui) || !self.show_save_picker(ui) {
            return;
        }
        self.guard.request = Some(SaveRequest {
            approval: self.archive_drop_approval(),
            after,
            overwrite: None,
        });
    }

    pub(crate) fn save_chosen(&mut self, ui: &mut Ui<'_>, output: Option<PathBuf>) {
        let Some(output) = output else {
            self.guard.cancel_save_picker();
            return;
        };
        if self.guard.request.is_none() {
            return;
        }
        if let Err(error) = check_output_source(self.session.source_path().as_deref(), &output) {
            self.guard.cancel_save_picker();
            ui.toast(error.message);
            return;
        }
        match OutputVersion::inspect(&output) {
            Ok(None) => self.start_save_copy(ui, output, Publish::New),
            Ok(Some(version)) => {
                if let Some(request) = &mut self.guard.request {
                    request.overwrite = Some((ui.window(), output, version));
                    ui.open_dialog("confirm-replace-pvf");
                }
            }
            Err(error) => {
                self.guard.cancel_save_picker();
                ui.toast(format!("无法检查另存目标：{error}"));
            }
        }
    }

    pub(super) fn render_replace_pvf(&mut self, ui: &mut Ui<'_>) {
        let Some((_, output, version)) = self
            .guard
            .request
            .as_ref()
            .and_then(|r| r.overwrite.as_ref())
            .filter(|entry| entry.0 == ui.window())
        else {
            return;
        };
        let confirmed = ui
            .alert_dialog("confirm-replace-pvf", "替换已有文件？")
            .description(format!(
                "{}\n旧文件会在同一目录留一份 .bak 备份。",
                output.display()
            ))
            .cancel("取消")
            .confirm("备份并替换")
            .confirmed();
        if confirmed {
            let output = output.clone();
            let version = *version;
            self.start_save_copy(ui, output, Publish::BackUp(version));
        } else if ui.dialog_dismissed("confirm-replace-pvf") {
            self.guard.cancel_save_picker();
        }
    }

    fn start_save_copy(&mut self, ui: &mut Ui<'_>, output: PathBuf, publish: Publish) {
        let Some(mut request) = self.guard.request.take() else {
            return;
        };
        if !self.archive_drop_still_approved(&request.approval) || !self.allow_pvf_save(ui) {
            ui.toast("刚才又有了改动，请重新另存");
            return;
        }
        if let Err(error) = self.session.history.ensure_complete_transactions() {
            ui.toast(error);
            return;
        }
        let start = self.session.history.cursor;
        if !self.apply_pending_for_save(ui) {
            if self.session.history.cursor > start {
                ui.toast("已应用的修改可以在「历史」里查看");
            }
            return;
        }
        let Some(src) = self.session.source_clone() else {
            return;
        };
        self.session
            .logs
            .push(format!("[保存] 写入 {}", output.display()));
        let waker = ui.waker();
        let deleted = {
            let guard = src.read().unwrap_or_else(|err| err.into_inner());
            self.session.deleted_paths(&guard)
        };
        if self
            .jobs
            .spawn_save_copy(src, output, publish, deleted, move || waker.wake())
        {
            request.approval = self.archive_drop_approval();
            request.overwrite = None;
            self.guard.request = Some(request);
            self.guard.saving = Some(Checkpoint::capture(&self.session.history));
        }
    }

    fn apply_pending_for_save(&mut self, ui: &mut Ui<'_>) -> bool {
        if self.game_data.has_drafts() && !self.apply_form_drafts_for_save(ui) {
            return false;
        }
        let mut paths: Vec<_> = self
            .document_groups
            .draft_paths()
            .map(str::to_owned)
            .collect();
        paths.sort_unstable();
        if self.editor.is_dirty()
            && let Some(path) = &self.session.selected_path
        {
            paths.insert(0, path.clone());
        }
        (paths.is_empty() || self.apply_text_drafts(ui, &paths)) && !self.has_drafts()
    }

    pub(super) fn save_finished(&mut self, ui: &mut Ui<'_>, output: Option<PathBuf>) {
        let request = self.guard.request.take();
        let point = self.guard.saving.take();
        let Some(output) = output else { return };
        // Only a save submitted by this workspace can establish a save point.
        let (Some(mut saved), Some(request)) = (point, request) else {
            return;
        };
        saved.output = Some(output);
        self.guard.saved = saved;
        self.guard.changed.set(None);
        self.recovery.invalidate_checkpoint();
        if let Some(next) = request.after {
            if self.archive_drop_still_approved(&request.approval)
                && !self.has_unsaved_archive_changes()
            {
                self.continue_transition(ui, next);
            } else {
                ui.toast("副本已保存，后来改动的内容还在当前封包里");
            }
        }
    }

    pub(super) fn show_quit_prompt(&mut self, ui: &mut Ui<'_>) {
        if self.jobs.is_saving() || self.guard.request.is_some() {
            ui.toast("正在另存封包，请完成或取消后再退出");
        } else {
            self.guard.prompt = Some(Transition::Quit);
            ui.open_dialog("confirm-close");
        }
    }

    pub(crate) fn guard_busy(&self) -> bool {
        self.guard.request.is_some() || self.jobs.is_saving()
    }

    pub(crate) fn render_close_confirm_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(next) = self.guard.prompt.take() else {
            return;
        };
        let approval = self.archive_drop_approval();
        let title = match &next {
            Transition::Open(_, encoding) if *encoding != self.session.encoding_idx => {
                "切换编码前要保存吗？"
            }
            Transition::Open(..) => "打开新封包前要保存吗？",
            Transition::Close => "关闭封包前要保存吗？",
            Transition::Quit => "退出前要保存修改吗？",
        };
        let cannot_save = !self.session.source_can_edit || self.jobs.is_opening();
        let (cancel, save, discard) = ui
            .dialog("confirm-close")
            .title(title)
            .children(|ui| {
                ui.key((&next, &approval), |ui| {
                    ui.column().w_fill().gap(12).children(|ui| {
                        if let Transition::Open(path, encoding) = &next
                            && *encoding == self.session.encoding_idx
                        {
                            let path = path.display().to_string();
                            ui.text(&path).w_fill().text_sm().selectable();
                        }
                        ui.flow().w_fill().justify_end().gap(8).children(|ui| {
                            let cancel = ui.button("取消").outline().clicked();
                            let discard = ui.button("不保存").danger().clicked();
                            let save = ui
                                .button("另存为…")
                                .primary()
                                .disabled(cannot_save)
                                .clicked();
                            (cancel, save, discard)
                        })
                    })
                })
            })
            .unwrap_or_default();
        if cancel || save || discard || ui.dialog_dismissed("confirm-close") {
            ui.close_dialog("confirm-close");
            if save {
                self.save_before(ui, Some(next));
            } else if discard {
                self.continue_transition(ui, next);
            }
        } else {
            self.guard.prompt = Some(next);
        }
    }
}

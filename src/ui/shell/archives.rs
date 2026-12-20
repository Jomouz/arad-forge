// SPDX-License-Identifier: GPL-3.0-only
//! Archive open, installation and close, including drop and save approvals.

use std::path::PathBuf;

use cpui::Ui;

use super::{AradForgeApp, ArchiveDropApproval, MainAction, PendingArchiveDrop, Transition};
use crate::core::archive::Source;
use crate::service::diagnostics::{Field, Level, count, millis};
use crate::service::{AppEvent, OpenedArchive};
use crate::ui::views::workspace::DocumentGroups;

impl AradForgeApp {
    pub fn queue_initial_open(&mut self, path: PathBuf) {
        self.path_input = path.display().to_string();
        self.pending_archive_open = Some(path);
    }

    /// Synchronously installs an already-opened `Source` (used by offscreen UI tests).
    pub fn load_source_sync(&mut self, src: Source) {
        self.session.load_source_sync(src);
        self.apply_post_open_defaults();
        self.memory_readout = None;
        self.reset_editor_view();
        self.restore_workspace();
    }

    pub(crate) fn start_open_background(&mut self, ui: &mut Ui<'_>, path: PathBuf) {
        if ui.window() == DocumentGroups::window() {
            // The workspace-wide save/discard prompt is hosted by the main
            // window. A modal opened on the floating window cannot be drawn there.
            self.dialogs.pending_main_action = Some(MainAction::Open(path));
            ui.waker().wake();
            return;
        }
        self.request_transition(ui, Transition::Open(path, self.session.encoding_idx));
    }

    pub(super) fn install_opened_archive(&mut self, ui: &mut Ui<'_>, opened: Box<OpenedArchive>) {
        self.finish_recovery(ui);
        self.install_recovered_archive(ui, opened);
        self.begin_recovery(ui);
    }

    pub(super) fn install_recovered_archive(
        &mut self,
        ui: &mut Ui<'_>,
        opened: Box<OpenedArchive>,
    ) {
        self.remember_workspace();
        let opened_path = opened.source.source_path().map(|p| p.display().to_string());
        if let Some(toast) = self
            .session
            .apply_event(AppEvent::ArchiveOpened(Ok(opened)))
        {
            ui.toast(toast);
        }
        self.apply_post_open_defaults();
        self.memory_readout = None;
        self.reset_editor_view();
        if let Some(p) = opened_path {
            self.path_input.clone_from(&p);
            self.prefs.record_recent(&p);
            self.save_prefs();
        }
        self.restore_workspace();
        let packs = self.session.media.packs();
        let profile = self.session.open_profile.expect("archive just installed");
        self.diagnostics.record(
            Level::Info,
            "workspace.ready",
            [
                ("handoff_ms", millis(profile.handoff.as_millis())),
                ("install_ms", millis(profile.install.as_millis())),
                ("mount_ms", millis(profile.mount.as_millis())),
                (
                    "job_to_ui_ms",
                    millis(profile.started.elapsed().as_millis()),
                ),
                ("image_packs_mounted", Field::Flag(packs.is_some())),
                ("npks", count(packs.map_or(0, |packs| packs.npk_count()))),
            ]
            .into_iter()
            .chain(profile.job_id.map(|id| ("job_id", Field::Count(id)))),
        );
    }

    fn apply_post_open_defaults(&mut self) {
        self.guard = Default::default();
        self.palette = Default::default();
        self.game_data = Default::default();
        self.tag_filter_cache = None;
        if self.session.source_kind_label == "NPK封包" {
            self.session.expand_tree_dir("sprite");
            self.right_tab = 3; // 信息
        } else {
            self.right_tab = self.session.annotations.right.default_right_tab.min(3);
        }
    }

    pub(crate) fn close_session(&mut self, ui: &mut Ui<'_>) {
        self.request_transition(ui, Transition::Close);
    }

    pub(super) fn discard_session(&mut self, ui: &mut Ui<'_>) {
        self.finish_recovery(ui);
        if self.session.is_open() {
            self.diagnostics.record(
                Level::Info,
                "archive.closed",
                [("unsaved_files", count(self.unsaved_files()))],
            );
        }
        self.remember_workspace();
        self.save_prefs();
        self.session.close();
        self.guard = Default::default();
        self.palette = Default::default();
        self.game_data = Default::default();
        self.tag_filter_cache = None;
        self.reset_editor_view();
        self.memory_readout = None;
        crate::core::archive::source::reclaim_allocator_memory_async();
    }

    pub(super) fn allow_pvf_save(&self, ui: &mut Ui<'_>) -> bool {
        if self.jobs.is_saving() {
            return false;
        }
        if self.jobs.is_opening() {
            ui.toast("正在打开封包，请等打开完成后再另存");
            return false;
        }
        self.session.source_can_edit
    }

    fn dirty_editor_versions(&self) -> impl Iterator<Item = u64> + '_ {
        self.document_groups
            .draft_versions()
            .chain(self.editor.is_dirty().then(|| self.editor.edit_version()))
    }

    pub(crate) fn archive_drop_approval(&self) -> ArchiveDropApproval {
        let mut draft_versions: Vec<_> = self.dirty_editor_versions().collect();
        draft_versions.sort_unstable();
        ArchiveDropApproval {
            history_revision: self.session.history.revision(),
            draft_versions,
            form_stamp: self.game_data.draft_stamp(),
            unsaved_archive: self.has_unsaved_archive_changes(),
        }
    }

    pub(crate) fn archive_drop_still_approved(&self, approval: &ArchiveDropApproval) -> bool {
        if approval.history_revision != self.session.history.revision()
            || approval.form_stamp != self.game_data.draft_stamp()
        {
            return false;
        }
        let mut count = 0;
        for version in self.dirty_editor_versions() {
            if approval.draft_versions.binary_search(&version).is_err() {
                return false;
            }
            count += 1;
        }
        count == approval.draft_versions.len()
    }

    pub(crate) fn start_confirmed_drop(&mut self, ui: &mut Ui<'_>, drop: PendingArchiveDrop) {
        debug_assert!(!self.jobs.is_opening() && !self.jobs.is_saving());
        debug_assert!(self.archive_drop_still_approved(&drop.approval));
        self.continue_transition(ui, Transition::Open(drop.path, self.session.encoding_idx));
    }
}

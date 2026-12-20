// SPDX-License-Identifier: GPL-3.0-only
//! Window-wide drag feedback and archive-open confirmation.

use cpui::{Align, IconName, MotionEffect, Place, Ui};

use crate::ui::shell::{AradForgeApp, PendingArchiveDrop, Transition};

const OPEN_DROPPED_ARCHIVE: &str = "open-dropped-archive";

impl AradForgeApp {
    pub(crate) fn handle_archive_drop(&mut self, ui: &mut Ui<'_>) {
        if self.has_pending_recovery() && !ui.dropped_files().is_empty() {
            ui.toast("请先处理当前封包的恢复记录");
            return;
        }
        match ui.dropped_files() {
            [] => {}
            [path]
                if path.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("pvf") || ext.eq_ignore_ascii_case("npk")
                }) =>
            {
                self.dialogs.dropped_archive = Some(PendingArchiveDrop {
                    window: ui.window(),
                    path: path.clone(),
                    approval: self.archive_drop_approval(),
                });
                ui.waker().wake();
            }
            [_] => {
                ui.toast("请拖入 PVF 或 NPK 封包");
            }
            _ => {
                ui.toast("每次可拖入一个 PVF 或 NPK 封包");
            }
        }
    }

    pub(crate) fn render_archive_drop_hint(ui: &mut Ui<'_>) {
        let confirming = ui.is_dialog_open(OPEN_DROPPED_ARCHIVE);
        let dropped = !ui.dropped_files().is_empty();
        let hovering = ui.files_hovering() && !confirming && !dropped;
        let reveal = |ui: &mut Ui<'_>| {
            ui.reveal("archive-drop-hint", hovering)
                .children(|ui, shown| {
                    let theme = ui.theme();
                    let width = (ui.window_size().0 - 32.0).clamp(0.0, 340.0);
                    ui.overlay(Place::Center)
                        .w(width)
                        .p(16)
                        .gap(8)
                        .items_center()
                        .bg(theme.surface)
                        .rounded(theme.radius_lg)
                        .border(1, theme.accent)
                        .opacity(shown)
                        .children(|ui| {
                            ui.icon(IconName::FileArchive)
                                .size(28)
                                .text_color(theme.accent);
                            ui.text("拖到这里打开封包")
                                .font_semibold()
                                .text_align(Align::Center);
                            ui.text("支持 PVF 和 NPK，松手后确认")
                                .text_sm()
                                .text_align(Align::Center)
                                .muted();
                        });
                });
        };
        if hovering || confirming || dropped {
            // Show immediately on entry and clear the hint before a drop dialog.
            ui.with_theme(
                ui.theme().with_motion_effect(MotionEffect::Popup, false),
                reveal,
            );
        } else {
            reveal(ui);
        }
    }

    pub(crate) fn render_dropped_archive_confirmation(&mut self, ui: &mut Ui<'_>) {
        let Some(mut drop) = self
            .dialogs
            .dropped_archive
            .take_if(|drop| drop.window == ui.window())
        else {
            if ui.is_dialog_open(OPEN_DROPPED_ARCHIVE) {
                ui.close_dialog(OPEN_DROPPED_ARCHIVE);
            }
            return;
        };
        if !self.archive_drop_still_approved(&drop.approval) {
            drop.approval = self.archive_drop_approval();
        }
        let path = &drop.path;
        if !ui.is_dialog_open(OPEN_DROPPED_ARCHIVE) {
            ui.open_dialog(OPEN_DROPPED_ARCHIVE);
        }
        let has_changes = drop.approval.has_changes();
        let busy_reason = if self.jobs.is_opening() {
            Some("正在打开封包…")
        } else if self.guard_busy() {
            Some("另存操作尚未完成。")
        } else {
            None
        };
        let theme = ui.theme();
        let title = if has_changes {
            "打开新封包前要保存吗？"
        } else {
            "打开封包？"
        };
        let (cancelled, confirmed, save) = ui
            .dialog(OPEN_DROPPED_ARCHIVE)
            .title(title)
            .children(|ui| {
                // Refresh the controls when the other window edits the workspace.
                // A click on the old prompt must not approve a new set of changes.
                ui.key((path, &drop.approval), |ui| {
                    ui.column().w_fill().gap(10).children(|ui| {
                        ui.column()
                            .w_fill()
                            .gap(6)
                            .p(12)
                            .bg(theme.background)
                            .border(1, theme.border)
                            .rounded(theme.radius_sm)
                            .children(|ui| {
                                ui.text(path.display())
                                    .w_fill()
                                    .text_sm()
                                    .mono()
                                    .selectable();
                                if ui
                                    .button("复制路径")
                                    .icon(IconName::Copy)
                                    .ghost()
                                    .small()
                                    .clicked()
                                {
                                    ui.copy_text(path.to_string_lossy());
                                    ui.toast("已复制路径");
                                }
                            });
                        if let Some(reason) = busy_reason {
                            ui.text(reason).text_sm().muted();
                        }
                        ui.flow().w_fill().gap(6).justify_end().children(|ui| {
                            let cancelled = ui.button("取消").small().outline().clicked();
                            let open = if has_changes {
                                ui.button("不保存").danger()
                            } else {
                                ui.button("打开").primary()
                            }
                            .small()
                            .disabled(busy_reason.is_some())
                            .clicked();
                            let save = has_changes
                                && ui
                                    .button("另存为…")
                                    .small()
                                    .primary()
                                    .disabled(
                                        busy_reason.is_some() || !self.session.source_can_edit,
                                    )
                                    .clicked();
                            (cancelled, open, save)
                        })
                    })
                })
            })
            .unwrap_or_default();
        if save {
            ui.close_dialog(OPEN_DROPPED_ARCHIVE);
            self.save_before(
                ui,
                Some(Transition::Open(drop.path, self.session.encoding_idx)),
            );
        } else if confirmed {
            ui.close_dialog(OPEN_DROPPED_ARCHIVE);
            self.start_confirmed_drop(ui, drop);
        } else if cancelled || ui.dialog_dismissed(OPEN_DROPPED_ARCHIVE) {
            ui.close_dialog(OPEN_DROPPED_ARCHIVE);
        } else {
            self.dialogs.dropped_archive = Some(drop);
        }
    }
}

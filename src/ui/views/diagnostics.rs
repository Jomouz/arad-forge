// SPDX-License-Identifier: GPL-3.0-only
//! User-facing diagnostics export, available with or without an open archive.

use cpui::{FileDialog, FileDialogOutcome, Ui};

use crate::service::diagnostics::Field;
use crate::ui::shell::AradForgeApp;

const EXPORT_DIALOG: &str = "export-diagnostics";

impl AradForgeApp {
    pub(crate) fn render_diagnostics_dialog(&mut self, ui: &mut Ui<'_>) {
        if std::mem::take(&mut self.dialogs.pending_open_diagnostics) {
            ui.open_dialog("diagnostics");
        }

        let exporting = self.jobs.is_exporting_diagnostics();
        let mut export = false;
        let mut close = false;
        ui.dialog("diagnostics").title("诊断日志").children(|ui| {
            ui.column().w_fill().gap(14).children(|ui| {
                ui.text("导出近期运行记录，便于反馈封包、编辑、预览和 MCP 问题。");
                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text("报告包含版本、操作结果和耗时。").muted();
                    ui.text("文件路径、脚本内容和 MCP 对话均不会写入报告。")
                        .muted();
                });
                if self.diagnostics.is_memory_only() {
                    ui.text("本地日志暂无法写入。导出会同时保留内存中的近期记录。")
                        .text_sm();
                }
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    close = ui.button("关闭").ghost().clicked();
                    export = ui
                        .button(if exporting {
                            "正在导出…"
                        } else {
                            "导出诊断日志…"
                        })
                        .disabled(exporting)
                        .primary()
                        .clicked();
                });
            });
        });
        if close {
            ui.close_dialog("diagnostics");
        }
        if export {
            self.dialogs.window(ui.window()).pick(
                ui,
                FileDialog::save_file()
                    .title("导出诊断日志")
                    .file_name("arad-forge-diagnostics.jsonl")
                    .filter("JSONL 日志", &["jsonl"]),
                super::dialogs::NativePicker::View(EXPORT_DIALOG),
            );
        }
        match self
            .dialogs
            .window(ui.window())
            .view_outcome(ui, EXPORT_DIALOG)
        {
            Some(FileDialogOutcome::Chosen([dest])) => {
                let dest = dest.clone();
                let waker = ui.waker();
                self.jobs
                    .spawn_diagnostics_export(dest, move || waker.wake());
            }
            Some(FileDialogOutcome::Unavailable) => {
                self.diagnostics.outcome(
                    "diagnostics.export_finished",
                    false,
                    [("stage", Field::Label("file_dialog"))],
                );
                ui.toast("无法打开保存对话框");
            }
            _ => {}
        }
    }
}

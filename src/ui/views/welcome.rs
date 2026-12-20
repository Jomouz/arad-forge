// SPDX-License-Identifier: GPL-3.0-only
//! Welcome screen shown when no archive is open, with quick file open and recent archives list.

use std::path::{Path, PathBuf};

use cpui::{IconName, Style, Ui};

use crate::ui::shell::AradForgeApp;
use crate::ui::widgets::icon_btn;

pub(crate) fn short_archive_label(path: &str) -> String {
    let p = Path::new(path);
    let file = p.file_name().and_then(|s| s.to_str()).unwrap_or(path);
    if let Some(parent) = p
        .parent()
        .and_then(|d| d.file_name())
        .and_then(|s| s.to_str())
    {
        format!("{parent} / {file}")
    } else {
        file.to_owned()
    }
}

impl AradForgeApp {
    pub(crate) fn render_welcome(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let opening = self.jobs.is_opening();
        let mut open_path: Option<PathBuf> = None;
        let mut remove_recent = None;

        let card_width = (ui.available_width() - 48.0).clamp(0.0, 576.0);
        let viewport_height = (ui.window_size().1 - 84.0).max(0.0);
        ui.scroll().fill().children(|ui| {
            ui.column()
                .w_fill()
                .min_h(viewport_height)
                .p(24)
                .justify_center()
                .items_center()
                .children(|ui| {
                    let card = Style::column()
                        .w(card_width)
                        .p(28)
                        .gap(20)
                        .rounded(t.radius_lg)
                        .border(1, t.border)
                        .bg(t.surface);
                    ui.container(card).children(|ui| {
                        ui.row()
                            .w_fill()
                            .justify_between()
                            .items_center()
                            .children(|ui| {
                                ui.row().items_center().gap(14).children(|ui| {
                                    ui.image(crate::ui::branding::app_artwork())
                                        .size(52, 52)
                                        .alt("AradForge");
                                    ui.column().gap(4).children(|ui| {
                                        ui.title("AradForge");
                                        ui.text("PVF / NPK 资源编辑器").muted();
                                    });
                                });
                                if ui
                                    .button("注释设置")
                                    .icon(IconName::Bookmark)
                                    .ghost()
                                    .small()
                                    .clicked()
                                {
                                    self.open_annotations_studio(ui, 0);
                                }
                            });

                        if opening {
                            ui.column().w_fill().gap(8).py(8).children(|ui| {
                                ui.text("正在打开封包…").muted();
                                ui.progress(None).w_fill();
                            });
                        } else {
                            ui.column().w_fill().gap(8).children(|ui| {
                                ui.row().w_fill().gap(10).items_center().children(|ui| {
                                    if ui
                                        .button("打开封包…")
                                        .icon(IconName::Folder)
                                        .primary()
                                        .clicked()
                                    {
                                        self.trigger_open_dialog(ui);
                                    }
                                    let submitted = ui
                                        .text_input(&mut self.path_input)
                                        .placeholder("粘贴文件路径，按 Enter 打开")
                                        .w_fill()
                                        .submitted();
                                    if submitted {
                                        let trimmed = self.path_input.trim().trim_matches('"');
                                        if !trimmed.is_empty() {
                                            open_path = Some(PathBuf::from(trimmed));
                                        }
                                    }
                                });
                                ui.text("也可将 PVF 或 NPK 拖入此窗口").text_sm().muted();
                            });
                        }

                        let recent = &self.prefs.recent_archives;
                        if !recent.is_empty() {
                            ui.separator();
                            ui.column().w_fill().gap(8).children(|ui| {
                                ui.text("最近打开").font_semibold();
                                for p in recent {
                                    let path = Path::new(p);
                                    let file =
                                        path.file_name().and_then(|s| s.to_str()).unwrap_or(p);
                                    let folder = path.parent().and_then(|dir| dir.file_name());
                                    let row_st = Style::row()
                                        .w_fill()
                                        .px(10)
                                        .py(7)
                                        .gap(10)
                                        .items_center()
                                        .justify_between()
                                        .rounded(t.radius_sm)
                                        .bg(t.background);
                                    ui.key(p, |ui| {
                                        ui.container(row_st).children(|ui| {
                                            let (_, resp) = ui
                                                .container(
                                                    Style::row()
                                                        .w_fill()
                                                        .min_w(0)
                                                        .gap(10)
                                                        .items_center(),
                                                )
                                                .children_with_response(|ui| {
                                                    ui.icon(IconName::FileArchive).size(16);
                                                    ui.column().w_fill().min_w(0).gap(2).children(
                                                        |ui| {
                                                            ui.text(file)
                                                                .w_fill()
                                                                .font_medium()
                                                                .truncate()
                                                                .tooltip(p);
                                                            if let Some(folder) = folder {
                                                                ui.text(folder.to_string_lossy())
                                                                    .w_fill()
                                                                    .text_sm()
                                                                    .muted()
                                                                    .truncate()
                                                                    .tooltip(p);
                                                            }
                                                        },
                                                    );
                                                });
                                            if resp.clicked() && !opening {
                                                open_path = Some(path.to_owned());
                                            }
                                            if icon_btn(ui, "移除记录", IconName::Close, "移除记录")
                                            {
                                                remove_recent = Some(p);
                                            }
                                        })
                                    });
                                }
                            });
                        }
                    });
                });
        });

        if let Some(rm) = remove_recent.cloned() {
            self.prefs.remove_recent(&rm);
            self.save_prefs();
        }
        if let Some(p) = open_path {
            self.start_open_background(ui, p);
        }
    }
}

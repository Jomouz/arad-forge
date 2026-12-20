// SPDX-License-Identifier: GPL-3.0-only
//! File location, section navigation and actions for the active document only.

use cpui::{IconName, Ui};

use crate::core::archive::{DecompileMode, Rendered};
use crate::ui::shell::AradForgeApp;
use crate::ui::views::path_label;
use crate::ui::widgets::EditorCmd;

impl AradForgeApp {
    pub(super) fn render_decode_switch(&mut self, ui: &mut Ui<'_>, compact: bool) -> bool {
        if self.editor.is_dirty()
            || self.active_tab != 0
            || !matches!(self.session.rendered, Some(Rendered::Script { .. }))
            || !(self.session.source_is_classic || self.session.source_is_nkpi)
        {
            return false;
        }
        let mut mode_changed = false;
        let current = self.session.decompile_mode;
        let options: &[(DecompileMode, &str)] = if self.session.source_is_nkpi {
            &[
                (DecompileMode::Structured, "结构化"),
                (DecompileMode::Compatible, "编辑脚本"),
                (DecompileMode::NkpiTokens, "编辑 Token"),
            ]
        } else {
            &[
                (DecompileMode::Structured, "结构化"),
                (DecompileMode::Compatible, "兼容"),
            ]
        };
        let label = options
            .iter()
            .find_map(|&(m, l)| (m == current).then_some(l))
            .unwrap_or("结构化");
        let trigger = ui
            .button(label)
            .ghost()
            .small()
            .aria_label("脚本解码选项")
            .tooltip(format_args!("脚本解码选项 · {label}"));
        let trigger = if compact {
            trigger.icon(IconName::Code).icon_only()
        } else {
            trigger.icon(IconName::ChevronDown)
        }
        .response();
        ui.dropdown_menu(&trigger).children(|ui| {
            ui.menu_label("脚本解码");
            for &(mode, label) in options {
                let item = ui.menu_item(label);
                let item = if current == mode {
                    item.icon(IconName::Check)
                        .description("当前解码模式")
                        .disabled(true)
                } else {
                    item
                };
                if item.clicked() {
                    self.session.decompile_mode = mode;
                    mode_changed = true;
                }
            }
            if self.session.source_is_classic || self.session.source_is_nkpi {
                ui.menu_separator();
                if ui
                    .menu_item("字符串链接")
                    .checked(self.session.auto_links)
                    .clicked()
                {
                    self.session.auto_links = !self.session.auto_links;
                    mode_changed = true;
                }
            }
        });
        mode_changed
    }

    pub(super) fn render_document_bar(&mut self, ui: &mut Ui<'_>, path: &str) {
        // A press can span a history jump, including a reload at the same path.
        ui.key(("document-bar", path, self.session.media_revision), |ui| {
            self.document_bar_contents(ui, path);
        });
    }

    fn document_bar_contents(&mut self, ui: &mut Ui<'_>, path: &str) {
        let theme = ui.theme();
        let width = ui.available_width();
        let scale = theme.text_scale.max(1.0);
        let compact = width < 500.0 * scale;
        let text = self.active_tab == 0 && self.has_editor_text();
        let wrap = width < 260.0 * scale || self.session.is_text_lossy;
        let bar = if wrap { ui.flow() } else { ui.row() };
        bar.w_fill()
            .items_center()
            .justify_between()
            .gap(6)
            .children(|ui| {
                ui.row()
                    .min_w(0)
                    .max_w(width)
                    .items_center()
                    .gap(6)
                    .children(|ui| {
                        let drag_hint = if cfg!(any(windows, target_os = "macos")) {
                            " · 拖出路径文本"
                        } else {
                            ""
                        };
                        let tip = format!(
                            "{path}\n单击在目录树中定位 · 右键复制路径或导入导出{drag_hint}"
                        );
                        let (_, response) = ui
                            .row()
                            .min_w(0)
                            .gap(0)
                            .items_center()
                            .hover(|s| s.bg(theme.muted).rounded(theme.radius_sm))
                            .children_with_response(|ui| path_label(ui, path, &tip, true));
                        // Internal paths are text, never files on the host filesystem.
                        #[cfg(any(windows, target_os = "macos"))]
                        ui.drag_out(&response, || cpui::DragOut::text(path));
                        if response.clicked() {
                            self.locate_current_file();
                            ui.request_repaint();
                        }
                        let visual_ok = self.session.source_kind_label != "NPK封包"
                            && self.game_data.supports_visual_path(path);
                        let mut open_in_visual = false;
                        ui.context_menu(&response).children(|ui| {
                            if visual_ok
                                && ui
                                    .menu_item("在可视化中打开")
                                    .icon(IconName::Table)
                                    .clicked()
                            {
                                open_in_visual = true;
                            }
                            if ui.menu_item("复制包内路径").icon(IconName::Copy).clicked() {
                                ui.copy_text(path);
                                ui.toast("已复制包内路径");
                            }
                            if let Some(hit) =
                                self.dialogs.lst_code_cache.lookup(&self.session, path)
                            {
                                if ui
                                    .menu_item(format!("复制 lst ID ({})", hit.code))
                                    .icon(IconName::Hash)
                                    .clicked()
                                {
                                    ui.copy_text(hit.code.to_string());
                                    ui.toast(format!(
                                        "已复制 lst ID：{}（{}）",
                                        hit.code, hit.lst_path
                                    ));
                                }
                                if !hit.extra_codes.is_empty() {
                                    let formatted = hit.formatted_codes();
                                    if ui
                                        .menu_item(format!("复制全部 lst ID ({formatted})"))
                                        .icon(IconName::Hash)
                                        .clicked()
                                    {
                                        ui.copy_text(&formatted);
                                        ui.toast(format!(
                                            "已复制全部 lst ID：{formatted}（{}）",
                                            hit.lst_path
                                        ));
                                    }
                                }
                            }
                            ui.menu_separator();
                            self.render_entry_transfer_items(ui);
                        });
                        if open_in_visual {
                            if self.has_unapplied_edits() {
                                ui.toast("请先应用或放弃当前脚本修改");
                            } else {
                                self.game_data.open_path_in_visual(path);
                            }
                        }
                        if path.ends_with(".map")
                            && let Some((_, name)) = self
                                .session
                                .selected_info
                                .iter()
                                .find(|(key, value)| key == "脚本名称" && value != "—")
                            && let Some(name) =
                                crate::core::archive::script_name::display_script_name(path, name)
                        {
                            ui.text(name).text_sm().muted().truncate().tooltip(name);
                        }
                        if self.session.is_text_lossy {
                            ui.text("只读 · 含非标准编码")
                                .text_sm()
                                .text_color(theme.warning);
                        } else if let Some(note) = &self.session.text_note {
                            ui.text(note).text_sm().muted().truncate().tooltip(note);
                        }
                    });

                let visual_ok = self.session.source_kind_label != "NPK封包"
                    && self.game_data.supports_visual_path(path);
                let actions = if wrap { ui.flow() } else { ui.row() };
                actions.max_w(width).items_center().gap(4).children(|ui| {
                    if visual_ok {
                        let btn = ui
                            .button("可视化编辑")
                            .icon(IconName::Table)
                            .ghost()
                            .small()
                            .tooltip("在可视化工作台中打开当前条目");
                        let clicked = if compact {
                            btn.icon_only().clicked()
                        } else {
                            btn.clicked()
                        };
                        if clicked {
                            if self.has_unapplied_edits() {
                                ui.toast("请先应用或放弃当前脚本修改");
                            } else {
                                self.game_data.open_path_in_visual(path);
                            }
                        }
                    }
                    if text {
                        let is_lst = crate::core::script::lst::is_lst_path(path);
                        if !self.editor.outline().is_empty() {
                            self.render_section_navigation(ui, compact);
                        }
                        if is_lst
                            && !compact
                            && let Some(report) = self.lst_audit.report_for(path)
                            && let Some(badge) = report.compact_badge()
                        {
                            let icon = if !report.missing_entries.is_empty()
                                || !report.duplicate_ids.is_empty()
                            {
                                IconName::Error
                            } else {
                                IconName::Warning
                            };
                            if ui
                                .button(badge)
                                .icon(icon)
                                .outline()
                                .small()
                                .tooltip("点击查看 .lst 重复注册与缺失项检查结果并选择处理方式")
                                .clicked()
                            {
                                self.open_lst_check_results(ui);
                            }
                        }
                        let out = self.editor.render_edit_actions(
                            ui,
                            compact,
                            width < 215.0 * scale,
                            is_lst,
                        );
                        if out.hover_changed {
                            let r = &mut self.session.annotations.right;
                            r.show_hover_cards = self.editor.show_hover_cards;
                            r.hover_requires_ctrl = self.editor.hover_requires_ctrl;
                            self.commit_convenience_change();
                        }
                        if out.inlay_toggled {
                            self.session.annotations.right.show_inlay_bookmarks =
                                self.editor.show_inlay_bookmarks;
                            self.commit_convenience_change();
                        }
                        if out.format_requested {
                            self.run_safe_format(ui);
                        }
                        if out.check_requested {
                            self.run_syntax_check(ui);
                        }
                    } else if ui
                        .button("导出")
                        .icon(IconName::Download)
                        .ghost()
                        .small()
                        .tooltip("导出当前文件到磁盘")
                        .clicked()
                    {
                        self.trigger_export_dialog(ui);
                    }
                    if text
                        && self.session.is_editable_file()
                        && self.editor.is_dirty()
                        && ui.key(("apply-draft", self.editor.edit_version()), |ui| {
                            ui.button("应用")
                                .icon(IconName::Check)
                                .primary()
                                .small()
                                .tooltip("应用修改并记录操作步骤 (Ctrl+S)")
                                .clicked()
                        })
                    {
                        self.apply_script_edit(ui);
                    }
                });
            });
    }

    fn render_section_navigation(&mut self, ui: &mut Ui<'_>, compact: bool) {
        let indices = self.editor.breadcrumb_indices();
        let sections = self.editor.outline();
        let mut jump = None;
        let hover = ui.theme().muted;
        if !compact && !indices.is_empty() {
            ui.row().max_w(160).gap(3).items_center().children(|ui| {
                for (depth, &idx) in indices.iter().enumerate() {
                    let section = &sections[idx];
                    if depth > 0 {
                        ui.text("›").muted();
                    }
                    let (_, button) = ui
                        .row()
                        .min_w(0)
                        .hover(|s| s.bg(hover))
                        .children_with_response(|ui| {
                            ui.text(format_args!("[{}]", section.name))
                                .text_sm()
                                .truncate()
                                .tooltip(format_args!(
                                    "跳到 [{}] · 第 {} 行",
                                    section.name,
                                    section.line + 1
                                ));
                        });
                    if button.clicked() {
                        jump = Some(section.line);
                    }
                }
            });
        }
        if let Some(line) = jump {
            self.editor.goto_line(line);
        }
        if ui
            .button("节跳转")
            .icon(IconName::ListTree)
            .icon_only()
            .ghost()
            .small()
            .tooltip("按标签名或中文书签跳转 (Ctrl+Shift+O)")
            .clicked()
        {
            self.editor.push_cmd(EditorCmd::GotoSymbol);
        }
    }
}

#[cfg(test)]
mod tests {
    use cpui::{Context, Offscreen};

    use super::AradForgeApp;
    use crate::core::archive::{Source, classic::ClassicPack, crypto::CLASSIC_XOR_KEY};
    use crate::core::text::TextEncoding;
    use crate::service::UserPrefs;

    #[test]
    fn path_press_does_not_follow_history_navigation() {
        let mut app = AradForgeApp::with_prefs(UserPrefs {
            show_left: false,
            show_right: false,
            ..Default::default()
        });
        app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[("notes/a.txt", b"a"), ("notes/b.txt", b"b")],
        )));
        app.select_file("notes/a.txt");
        app.navigate_to("notes/b.txt", 0);
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
        ctx.frame(&mut target, &mut app);
        let parent = ctx
            .accessibility()
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("notes/") || node.value() == Some("notes/"))
            .and_then(|(_, node)| node.bounds())
            .expect("shared parent in the document bar");
        ctx.input.pointer = Some((
            ((parent.x0 + parent.x1) / 2.0) as f32,
            ((parent.y0 + parent.y1) / 2.0) as f32,
        ));
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.back = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.session.selected_path.as_deref(), Some("notes/a.txt"));
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(!app.show_left, "release must not reveal a different file");

        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(app.show_left && app.session.expanded.contains("notes"));
    }
}

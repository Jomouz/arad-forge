// SPDX-License-Identifier: GPL-3.0-only
//! Right inspector pane: 4-tab layout (`大纲` / `历史` / `书签` / `信息`),
//! right-side convenience customization trigger, and compact pinned save footer.

use cpui::{IconName, Style, Ui};

use crate::ui::shell::AradForgeApp;
use crate::ui::widgets::code_editor::SectionAction;
use crate::ui::widgets::{card_style, empty_state, icon_btn, render_bookmark_card};

impl AradForgeApp {
    pub(crate) fn render_inspector_pane(&mut self, ui: &mut Ui<'_>) {
        let hist_count = self.session.history.cursor;
        let hist_label = if hist_count > 0 {
            format!("历史({hist_count})")
        } else {
            "历史".to_owned()
        };

        let mut jump_outline_line: Option<usize> = None;
        let mut section_action = None;
        let mut jump_step_idx: Option<usize> = None;
        let mut checkout_target: Option<usize> = None;
        let mut edit_tag_norm: Option<String> = None;
        let mut open_studio_tab: Option<usize> = None;
        let mut trigger_import = false;
        let mut trigger_export = false;

        let pane = ui.column().fill().bg_surface().p(10).gap(10);
        pane.children(|ui| {
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .gap(4)
                .children(|ui| {
                    ui.segmented(&mut self.right_tab).small().children(|g| {
                        g.item(0, "大纲");
                        g.item(1, hist_label.as_str());
                        g.item(2, "书签");
                        g.item(3, "信息");
                    });
                    if icon_btn(
                        ui,
                        "编辑器与大纲",
                        IconName::Gear,
                        "自定义编辑器与大纲（内联书签/大纲/小地图/悬停预览）",
                    ) {
                        open_studio_tab = Some(2);
                    }
                });

            match self.right_tab {
                0 => self.render_outline_tab(
                    ui,
                    &mut jump_outline_line,
                    &mut section_action,
                    &mut edit_tag_norm,
                    &mut open_studio_tab,
                ),
                1 => self.render_history_tab(ui, &mut jump_step_idx, &mut checkout_target),
                2 => self.render_bookmarks_tab(
                    ui,
                    &mut edit_tag_norm,
                    &mut open_studio_tab,
                    &mut trigger_import,
                    &mut trigger_export,
                ),
                _ => self.render_info_tab(ui),
            }

            if self.session.source_can_edit {
                ui.separator();

                ui.column().w_fill().gap(6).children(|ui| {
                    if let Some(pct) = self.jobs.save_progress_pct() {
                        ui.progress(f64::from(pct) / 100.0).w_fill();
                        ui.text(format_args!("正在写入 PVF… {pct}%"))
                            .text_sm()
                            .muted();
                    } else {
                        ui.row()
                            .w_fill()
                            .justify_between()
                            .items_center()
                            .children(|ui| {
                                ui.text(self.save_label())
                                    .text_sm()
                                    .truncate()
                                    .tooltip(self.save_hint());
                                if ui
                                    .button("保存 PVF")
                                    .icon(IconName::Save)
                                    .primary()
                                    .small()
                                    .tooltip("将当前会话修改另存为新 PVF 文件")
                                    .clicked()
                                {
                                    self.trigger_save_pvf_dialog(ui);
                                }
                            });
                    }
                });
            }
        });

        if let Some(line) = jump_outline_line {
            self.editor.goto_line(line);
        }
        if let Some((index, action)) = section_action {
            self.editor.run_section_action(ui, index, action);
        }
        if let Some(step_i) = jump_step_idx {
            self.jump_to_history_step(step_i);
        }
        if let Some(target) = checkout_target {
            self.checkout_history_step(ui, target);
        }
        if let Some(norm) = edit_tag_norm {
            self.open_tag_bookmark_editor(ui, norm);
        }
        if let Some(tab) = open_studio_tab {
            self.open_annotations_studio(ui, tab);
        }
        if trigger_import {
            self.trigger_import_annotations_json(ui, false);
        }
        if trigger_export {
            self.trigger_export_annotations_json(ui, false);
        }
    }

    fn render_outline_tab(
        &mut self,
        ui: &mut Ui<'_>,
        jump_outline_line: &mut Option<usize>,
        section_action: &mut Option<(usize, SectionAction)>,
        edit_tag_norm: &mut Option<String>,
        open_studio_tab: &mut Option<usize>,
    ) {
        let t = ui.theme();
        let palette = self.current_editor_palette(&t);
        self.media
            .map_tiles
            .show(ui, &mut self.editor, self.session.media.packs(), palette);
        let outline_sections = self.editor.outline();
        let active_outline_idx = self.editor.breadcrumb_indices().last().copied();
        let show_notes = self.session.annotations.right.show_outline_notes;
        let max_chars = self.session.annotations.right.outline_note_max_chars;

        if outline_sections.is_empty() {
            empty_state(ui, None, "当前文件无节大纲", None);
            return;
        }

        ui.row()
            .w_fill()
            .justify_between()
            .items_center()
            .children(|ui| {
                ui.text("节大纲").text_sm().font_medium().muted();
                ui.text(format_args!("{} 节", outline_sections.len()))
                    .text_sm()
                    .muted();
            });

        ui.list(outline_sections.len())
            .row_height(24)
            .fill()
            .show(|ui, i| {
                let sec = &outline_sections[i];
                let is_cur = active_outline_idx == Some(i);
                ui.key((self.editor.edit_version(), sec.line), |ui| {
                    let indent = (sec.depth as f32) * 12.0 + 4.0;
                    let row_st = Style::row()
                        .fill()
                        .pl(indent)
                        .pr(4)
                        .gap(6)
                        .items_center()
                        .rounded(4)
                        .overflow_hidden()
                        .bg(t.surface);
                    let note = if show_notes {
                        self.session
                            .resolve_section_summary(sec, self.editor.lines(), max_chars)
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    let row_st = super::menu_target(ui, row_st, is_cur);
                    let (_, resp) = ui
                        .container(row_st)
                        .hover(|s| {
                            if is_cur {
                                s
                            } else {
                                s.bg(t.surface.mix(t.accent, 0.10))
                            }
                        })
                        .children_with_response(|ui| {
                            ui.text(format_args!("[{}]", sec.name))
                                .text_sm()
                                .mono()
                                .truncate();
                            if !note.is_empty() {
                                ui.text(&note).text_sm().muted().truncate().w_fill();
                            }
                        });
                    if self.session.annotations.right.show_outline_tooltips && resp.hovered() {
                        ui.tooltip_with(&resp, format_args!("[{}]", sec.name))
                            .side(cpui::Side::Left)
                            .children(|ui| {
                                ui.text(format_args!("[{}]", sec.name)).mono();
                                if show_notes
                                    && let Some(full) = self.session.resolve_section_summary(
                                        sec,
                                        self.editor.lines(),
                                        usize::MAX,
                                    )
                                {
                                    ui.text(full);
                                }
                            });
                    }
                    let menu = ui.context_menu(&resp).children(|ui| {
                        if ui.menu_item("跳转到此节").clicked() {
                            *jump_outline_line = Some(sec.line);
                        }
                        if let Some(action) = self.editor.section_menu(ui, i) {
                            *section_action = Some((i, action));
                        }
                        if ui
                            .menu_item(format!("编辑 [{}] 书签…", sec.norm))
                            .icon(IconName::Edit)
                            .clicked()
                        {
                            *edit_tag_norm = Some(sec.norm.clone());
                        }
                        ui.menu_separator();
                        if ui
                            .menu_item("自定义编辑器与大纲…")
                            .icon(IconName::Gear)
                            .clicked()
                        {
                            *open_studio_tab = Some(2);
                        }
                    });
                    super::track_menu(ui, menu);
                    if resp.clicked() {
                        *jump_outline_line = Some(sec.line);
                    }
                });
            });
    }

    fn render_bookmarks_tab(
        &self,
        ui: &mut Ui<'_>,
        edit_tag_norm: &mut Option<String>,
        open_studio_tab: &mut Option<usize>,
        trigger_import: &mut bool,
        trigger_export: &mut bool,
    ) {
        let t = ui.theme();
        let prefer_native = self.session.annotations.right.prefer_native_comments;
        let custom_count = self.session.annotations.tag_bookmarks.len();
        // List rows account for one scaled line. Each bookmark has a second line.
        let card_height = 54.0 + t.font_size_sm * (1.0 - t.text_scale.recip()).max(0.0);

        ui.row()
            .w_fill()
            .justify_between()
            .items_center()
            .gap(4)
            .children(|ui| {
                if ui
                    .button("书签管理")
                    .icon(IconName::Bookmark)
                    .outline()
                    .small()
                    .tooltip("打开完整 PVF 书签编辑与左右便利性工作台")
                    .clicked()
                {
                    *open_studio_tab = Some(0);
                }
                ui.row().items_center().gap(2).children(|ui| {
                    if ui
                        .button("导入")
                        .icon(IconName::Upload)
                        .ghost()
                        .small()
                        .tooltip("从 JSON 合并导入书签与便利性配置")
                        .clicked()
                    {
                        *trigger_import = true;
                    }
                    if ui
                        .button("导出")
                        .icon(IconName::Download)
                        .ghost()
                        .small()
                        .tooltip("导出自定义书签与便利性配置为 JSON")
                        .clicked()
                    {
                        *trigger_export = true;
                    }
                });
            });

        if !self.session.selected_tags.is_empty() {
            let tags = &self.session.selected_tags;
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.text(format_args!("当前文件标签 ({})", tags.len()))
                        .text_sm()
                        .font_medium()
                        .muted();
                    ui.text(format_args!("自定义 {custom_count}"))
                        .text_sm()
                        .muted();
                });

            ui.list(tags.len())
                .row_height(card_height)
                .fill()
                .show(|ui, i| {
                    let r = &tags[i];
                    let comment = r
                        .primary_comment_with_pref(prefer_native)
                        .or_else(|| r.native_comments.first().map(|n| n.text.as_str()))
                        .unwrap_or("暂无注释 — 点击编辑添加");
                    let (badge_txt, is_custom) = match r.primary_source(prefer_native) {
                        "user" => ("自定义", true),
                        "korean_native" => ("韩文原注", false),
                        "native" => ("原生", false),
                        "library" => ("内置库", false),
                        "prase_info" => ("PraseInfo", false),
                        _ => ("未注释", false),
                    };
                    if render_bookmark_card(
                        ui,
                        &r.tag,
                        Some(badge_txt),
                        is_custom,
                        comment,
                        &format!("编辑 {} 书签", r.tag),
                        &t,
                    ) {
                        *edit_tag_norm = Some(r.norm.clone());
                    }
                });
        } else if !self.session.annotations.tag_bookmarks.is_empty() {
            let rules = &self.session.annotations.tag_bookmarks;
            ui.text(format_args!("已自定义书签 ({})", rules.len()))
                .text_sm()
                .font_medium()
                .muted();
            ui.list(rules.len())
                .row_height(card_height)
                .fill()
                .show(|ui, i| {
                    let rule = &rules[i];
                    let tag_disp = format!("[{}]", rule.tag);
                    if render_bookmark_card(
                        ui,
                        &tag_disp,
                        None,
                        false,
                        &rule.comment,
                        &format!("编辑 {tag_disp} 书签"),
                        &t,
                    ) {
                        *edit_tag_norm = Some(rule.tag.clone());
                    }
                });
        } else {
            empty_state(
                ui,
                Some(IconName::Bookmark),
                "打开脚本文件查看标签书签",
                Some("或点击上方「书签管理」编辑 / 导入 JSON"),
            );
        }
    }

    fn render_history_tab(
        &mut self,
        ui: &mut Ui<'_>,
        jump_step_idx: &mut Option<usize>,
        checkout_target: &mut Option<usize>,
    ) {
        let t = ui.theme();
        let hist = &self.session.history;
        let ai_steps = hist.active_ai_steps();
        let trailing_ai_target = hist.trailing_ai_rollback_target();

        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(4)
            .children(|ui| {
                ui.row().items_center().gap(4).children(|ui| {
                    if ui
                        .button("撤销")
                        .icon(IconName::Undo)
                        .outline()
                        .small()
                        .disabled(!hist.can_undo())
                        .tooltip("回退上一步修改")
                        .clicked()
                    {
                        *checkout_target = Some(hist.manual_undo_target());
                    }
                    if ui
                        .button("重做")
                        .icon(IconName::Redo)
                        .outline()
                        .small()
                        .disabled(!hist.can_redo())
                        .tooltip("恢复下一步修改")
                        .clicked()
                    {
                        *checkout_target = Some(hist.manual_redo_target());
                    }
                });
                ui.row().items_center().gap(4).children(|ui| {
                    if let Some(ai_target) = trailing_ai_target
                        && ui
                            .button("撤回 AI")
                            .icon(IconName::Sparkle)
                            .ghost()
                            .small()
                            .tooltip("一键撤回最近连续的 AI 修改步骤")
                            .clicked()
                    {
                        *checkout_target = Some(ai_target);
                    }
                    if hist.cursor > 0
                        && ui
                            .button("还原全部")
                            .icon(IconName::Rollback)
                            .ghost()
                            .small()
                            .tooltip("丢弃会话中全部修改并恢复初始状态")
                            .clicked()
                    {
                        *checkout_target = Some(0);
                    }
                });
            });

        if hist.is_empty() {
            empty_state(
                ui,
                Some(IconName::History),
                "暂无操作步骤",
                Some("修改内容并按 Ctrl+S 或通过 AI MCP 修改后自动记录"),
            );
            return;
        }

        let mut filter_idx = usize::from(self.ai.history_ai_only);
        let ai_tab_label = if ai_steps > 0 {
            format!("仅 AI({ai_steps})")
        } else {
            "仅 AI".to_owned()
        };
        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(6)
            .children(|ui| {
                ui.text(format_args!(
                    "第 {} / {} 步 · {} 文件",
                    hist.cursor,
                    hist.steps.len(),
                    hist.active_modified_files()
                ))
                .text_sm()
                .muted();
                ui.segmented(&mut filter_idx).small().children(|g| {
                    g.item(0, "全部");
                    g.item(1, ai_tab_label.as_str());
                });
            });
        self.ai.history_ai_only = filter_idx == 1;

        ui.scroll().w_fill().fill().gap(6).children(|ui| {
            let mut idx = hist.steps.len();
            while idx > 0 {
                idx -= 1;
                let step = &hist.steps[idx];
                if self.ai.history_ai_only && !step.actor.is_ai() {
                    continue;
                }
                // Collapse large multi-file transactions into a single batch summary card
                // so committing hundreds/thousands of files never stalls the History pane.
                if let Some(tx_id) = hist.step_transaction(idx) {
                    let mut group_start = idx;
                    while group_start > 0
                        && hist.step_transaction(group_start - 1) == Some(tx_id)
                        && (!self.ai.history_ai_only || hist.steps[group_start - 1].actor.is_ai())
                    {
                        group_start -= 1;
                    }
                    let count = idx - group_start + 1;
                    let mid_cursor = hist.cursor > group_start && hist.cursor <= idx;
                    if count >= 2 && !mid_cursor {
                        let first_no = group_start + 1;
                        let last_no = idx + 1;
                        let is_current = hist.cursor >= first_no && hist.cursor <= last_no;
                        let is_undone = first_no > hist.cursor;
                        let note_title = step.note.as_deref().unwrap_or("批量修改");
                        ui.container(card_style(&t, is_current)).children(|ui| {
                            ui.row()
                                .w_fill()
                                .items_center()
                                .justify_between()
                                .gap(6)
                                .children(|ui| {
                                    ui.row().items_center().gap(6).children(|ui| {
                                        ui.text(format_args!("#{first_no}~#{last_no}"))
                                            .text_sm()
                                            .mono()
                                            .font_semibold()
                                            .text_color(if is_undone {
                                                t.muted_foreground
                                            } else {
                                                t.accent
                                            });
                                        if step.actor.is_ai() {
                                            ui.badge("AI").primary();
                                        }
                                        ui.badge(format!("{count} 文件"));
                                    });
                                    if is_current {
                                        ui.badge("当前").primary();
                                    } else if is_undone {
                                        ui.badge("已回退");
                                    }
                                });
                            ui.text(note_title)
                                .text_sm()
                                .font_medium()
                                .w_fill()
                                .line_clamp(2)
                                .tooltip(note_title);
                            let example = &hist.steps[group_start];
                            ui.text(format_args!(
                                "示例：{} · {}",
                                example.file_name, example.summary
                            ))
                            .text_sm()
                            .mono()
                            .muted()
                            .truncate()
                            .tooltip(format_args!("{}\n{}", example.path, example.summary));
                            ui.row()
                                .w_fill()
                                .items_center()
                                .justify_between()
                                .gap(4)
                                .children(|ui| {
                                    ui.text(format_args!("{} · 整批事务", step.actor.label()))
                                        .text_sm()
                                        .muted();
                                    ui.row().items_center().gap(4).children(|ui| {
                                        if ui.button("查看首项").ghost().small().clicked() {
                                            *jump_step_idx = Some(group_start);
                                        }
                                        if is_current {
                                            if ui
                                                .button("整批撤销")
                                                .ghost()
                                                .small()
                                                .tooltip("回退到执行此批处理之前的状态")
                                                .clicked()
                                            {
                                                *checkout_target = Some(group_start);
                                            }
                                        } else if is_undone {
                                            if ui.button("恢复整批").outline().small().clicked()
                                            {
                                                *checkout_target = Some(last_no);
                                            }
                                        } else if ui.button("回退至此").ghost().small().clicked()
                                        {
                                            *checkout_target = Some(last_no);
                                        }
                                    });
                                });
                        });
                        idx = group_start;
                        continue;
                    }
                }
                let step_no = idx + 1;
                let is_current = step_no == hist.cursor;
                let is_undone = step_no > hist.cursor;

                ui.container(card_style(&t, is_current)).children(|ui| {
                    ui.row()
                        .w_fill()
                        .items_center()
                        .justify_between()
                        .gap(6)
                        .children(|ui| {
                            ui.row().items_center().gap(6).children(|ui| {
                                ui.text(format_args!("#{step_no}"))
                                    .text_sm()
                                    .mono()
                                    .font_semibold()
                                    .text_color(if is_undone {
                                        t.muted_foreground
                                    } else {
                                        t.accent
                                    });
                                if step.actor.is_ai() {
                                    ui.badge("AI").primary();
                                }
                                let name_txt = ui.text(&step.file_name).text_sm().mono();
                                let name_txt = if is_undone {
                                    name_txt.muted()
                                } else {
                                    name_txt.font_medium()
                                };
                                name_txt.truncate().tooltip(&step.path);
                            });
                            if is_current {
                                ui.badge("当前").primary();
                            } else if is_undone {
                                ui.badge("已回退");
                            }
                        });

                    let sum_txt = ui.text(&step.summary).text_sm().mono();
                    let sum_txt = if is_undone { sum_txt.muted() } else { sum_txt };
                    sum_txt.w_fill().line_clamp(2).tooltip(&step.summary);

                    if let Some(ref note) = step.note {
                        let prefix = if step.actor.is_ai() {
                            "AI 说明"
                        } else {
                            "说明"
                        };
                        ui.text(format_args!("{prefix}：{note}"))
                            .text_sm()
                            .muted()
                            .w_fill()
                            .line_clamp(2)
                            .tooltip(note);
                    }

                    ui.row()
                        .w_fill()
                        .items_center()
                        .justify_between()
                        .gap(4)
                        .children(|ui| {
                            ui.text(format_args!(
                                "{} · {} · L{}",
                                step.actor.label(),
                                step.kind.label(),
                                step.line0 + 1
                            ))
                            .text_sm()
                            .muted();
                            ui.row().items_center().gap(4).children(|ui| {
                                if ui
                                    .button("跳转")
                                    .ghost()
                                    .small()
                                    .tooltip(format!(
                                        "打开 {} 并跳至第 {} 行",
                                        step.path,
                                        step.line0 + 1
                                    ))
                                    .clicked()
                                {
                                    *jump_step_idx = Some(idx);
                                }
                                if is_current {
                                    if ui
                                        .button("撤销此步")
                                        .ghost()
                                        .small()
                                        .tooltip("回退到执行此步之前的状态")
                                        .clicked()
                                    {
                                        *checkout_target = Some(step_no - 1);
                                    }
                                } else if is_undone {
                                    if ui.button("恢复至此").outline().small().clicked() {
                                        *checkout_target = Some(step_no);
                                    }
                                } else if ui
                                    .button("回退至此")
                                    .ghost()
                                    .small()
                                    .tooltip("将之后的所有修改步骤回退到此步")
                                    .clicked()
                                {
                                    *checkout_target = Some(step_no);
                                }
                            });
                        });
                });
            }
        });
    }

    fn render_info_tab(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        ui.scroll().w_fill().fill().gap(10).children(|ui| {
            ui.text("文件信息").font_medium().text_sm().muted();
            ui.container(card_style(&t, false))
                .text_sm()
                .children(|ui| {
                    if self.session.selected_info.is_empty() {
                        ui.text("未选择文件").muted();
                    } else {
                        ui.description_list().children(|list| {
                            for (label, value) in &self.session.selected_info {
                                list.item(label).children(|ui| {
                                    ui.text(value).mono().selectable().w_fill();
                                });
                            }
                        });
                    }
                });

            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.text("封包信息").font_medium().text_sm().muted();
                    if ui
                        .button("校验")
                        .icon(IconName::ShieldCheck)
                        .ghost()
                        .small()
                        .disabled(self.jobs.is_verifying())
                        .clicked()
                    {
                        self.start_verify_background(ui);
                    }
                });
            let mut pick_packs = false;
            let packs_summary = self.session.media.packs_summary();
            let packs_tip = self
                .session
                .media
                .packs_root()
                .map(|p| p.display().to_string());
            ui.container(card_style(&t, false))
                .text_sm()
                .children(|ui| {
                    ui.description_list().children(|list| {
                        for (label, value) in &self.session.source_info_cache {
                            list.item(label).children(|ui| {
                                ui.text(value).mono().selectable().w_fill();
                            });
                        }
                        list.item("贴图库").children(|ui| {
                            ui.row().w_fill().items_center().gap(8).children(|ui| {
                                let label = packs_summary.as_deref().unwrap_or("未挂载");
                                ui.text(label)
                                    .mono()
                                    .truncate()
                                    .w_fill()
                                    .when_some(packs_tip.as_deref(), |text, tip| text.tooltip(tip));
                                pick_packs = ui.button("指定").ghost().small().clicked();
                            });
                        });
                    });
                });
            if pick_packs {
                self.trigger_pick_image_packs_dialog(ui);
            }

            if !self.session.logs.is_empty() {
                let mut clear_logs = false;
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .children(|ui| {
                        ui.text("事件记录").font_medium().text_sm().muted();
                        if ui.button("清空").ghost().small().clicked() {
                            clear_logs = true;
                        }
                    });
                ui.container(card_style(&t, false)).children(|ui| {
                    for line in self.session.logs.iter().rev().take(12) {
                        ui.text(line)
                            .text_sm()
                            .mono()
                            .muted()
                            .truncate()
                            .w_fill()
                            .tooltip(line);
                    }
                });
                if clear_logs {
                    self.session.logs.clear();
                }
            }
        });
    }
}

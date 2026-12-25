// SPDX-License-Identifier: GPL-3.0-only
//! Annotation & Convenience Studio (`ui.sheet`) for editing PVF tag bookmarks,
//! importing/exporting JSON, and customizing left & right convenience behaviors.

use cpui::{IconName, Style, Ui};

use crate::core::catalog::annotations::default_annotations_path;
use crate::core::catalog::{
    FileHover, FileNoteSource, SummaryLanguage, builtin_dir_note, clean_bookmark_summary,
    normalize_rel_path,
};
use crate::service::StudioBookmarkRow;
use crate::ui::shell::AradForgeApp;
use crate::ui::widgets::{bookmark_file_type_select, card_style, empty_state, icon_btn};

const SCOPE_OPTIONS: [(usize, &str); 2] = [(0, "全局 (*)"), (1, "仅当前封包")];
const RIGHT_TAB_OPTIONS: [(usize, &str); 4] = [(0, "大纲"), (1, "历史"), (2, "书签"), (3, "信息")];

impl AradForgeApp {
    /// Slide-over studio for editing PVF tag bookmarks, importing/exporting JSON,
    /// and customizing left & right convenience behaviors.
    pub(crate) fn render_annotations_studio(&mut self, ui: &mut Ui<'_>) {
        if !ui.is_dialog_open("annotations-studio") {
            return;
        }
        let mut trigger_import: Option<bool> = None;
        let mut trigger_export: Option<bool> = None;
        let mut trigger_pick_cache_dir = false;
        let mut conv_changed = false;
        let mut toast_msg: Option<String> = None;
        let mut reload_doc = false;

        let sheet_width = (660.0 * ui.theme().text_scale.max(1.0)).min(ui.window_size().0 - 16.0);
        ui.sheet("annotations-studio")
            .title("注释书签与工作台配置")
            .size(sheet_width.max(1.0))
            .children(|ui| {
                let active_tab = self.dialogs.window(ui.window()).studio.tab;
                ui.flow()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(12)
                    .children(|ui| {
                        let studio = &mut self.dialogs.window(ui.window()).studio;
                        ui.segmented(&mut studio.tab).small().children(|g| {
                            g.item(0, "PVF 书签");
                            g.item(1, "文件树与备注");
                            g.item(2, "编辑器与大纲");
                            g.item(3, "索引缓存");
                        });
                        if active_tab != 3 {
                            ui.row().items_center().gap(8).children(|ui| {
                                if ui
                                    .button("导入 JSON")
                                    .icon(IconName::Upload)
                                    .ghost()
                                    .small()
                                    .tooltip("从 JSON 文件导入书签与便利性配置")
                                    .clicked()
                                {
                                    trigger_import = Some(studio.import_replace);
                                }
                                if ui
                                    .button("导出 JSON")
                                    .icon(IconName::Download)
                                    .ghost()
                                    .small()
                                    .tooltip("导出自定义书签、目录/文件备注与便利性配置为 JSON")
                                    .clicked()
                                {
                                    trigger_export = Some(false);
                                }
                            });
                        }
                    });

                let subtitle = if self.dialogs.window(ui.window()).studio.tab == 3 {
                    "可视化工作台使用 LZ4 磁盘缓存加速二次打开；环境变量优先于此处设置。"
                } else {
                    "显示开关自动保存；修改书签或备注后，请点击保存。"
                };
                ui.text(subtitle).w_fill().text_sm().muted();
                ui.separator();

                match self.dialogs.window(ui.window()).studio.tab {
                    0 => self.render_studio_bookmarks_tab(
                        ui,
                        &mut trigger_export,
                        &mut toast_msg,
                        &mut reload_doc,
                    ),
                    1 => self.render_studio_left_tab(ui, &mut conv_changed, &mut toast_msg),
                    2 => self.render_studio_right_tab(
                        ui,
                        &mut conv_changed,
                        &mut trigger_import,
                        &mut trigger_export,
                        &mut toast_msg,
                    ),
                    _ => self.render_studio_cache_tab(
                        ui,
                        &mut trigger_pick_cache_dir,
                        &mut toast_msg,
                    ),
                }
            });

        if conv_changed {
            self.commit_convenience_change();
        }
        if reload_doc {
            self.refresh_selected_file();
        }
        if let Some(msg) = toast_msg {
            ui.toast(msg);
        }
        if trigger_pick_cache_dir {
            self.trigger_pick_index_cache_dialog(ui);
        }
        if let Some(replace) = trigger_import {
            self.trigger_import_annotations_json(ui, replace);
        }
        if let Some(full) = trigger_export {
            self.trigger_export_annotations_json(ui, full);
        }
    }

    fn render_studio_bookmarks_tab(
        &mut self,
        ui: &mut Ui<'_>,
        trigger_export: &mut Option<bool>,
        toast_msg: &mut Option<String>,
        reload_doc: &mut bool,
    ) {
        let t = ui.theme();
        let studio = &mut self.dialogs.window(ui.window()).studio;
        let vk = self.session.tag_index.version_key.clone();
        let mut do_save_rule = false;
        let mut do_clear_form = false;

        ui.container(card_style(&t, false)).children(|ui| {
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text_input(&mut studio.new_tag)
                    .placeholder("标签名（如 consume mp 或 [name]）…")
                    .w_fill();
                let scope = &mut studio.new_tag_scope;
                let original = if scope.is_empty() || scope == "*" {
                    0
                } else if scope == &vk {
                    1
                } else {
                    2
                };
                let all_scopes = [SCOPE_OPTIONS[0], SCOPE_OPTIONS[1], (2, "书签原封包")];
                let options = if original == 2 {
                    &all_scopes[..]
                } else {
                    &SCOPE_OPTIONS
                };
                let mut selected = original;
                ui.select(&mut selected, options)
                    .w(114.0 * t.text_scale.max(1.0))
                    .aria_label("作用范围");
                if selected != original {
                    *scope = if selected == 1 {
                        vk.clone()
                    } else {
                        "*".into()
                    };
                }
                bookmark_file_type_select(
                    ui,
                    &mut studio.new_tag_ext,
                    136.0 * t.text_scale.max(1.0),
                );
            });
            ui.text_input(&mut studio.new_tag_comment)
                .aria_label("书签注释内容")
                .placeholder("输入书签注释内容（支持多行）…")
                .multiline(3)
                .w_fill();
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .gap(6)
                .children(|ui| {
                    ui.row().items_center().gap(8).children(|ui| {
                        ui.checkbox(&mut studio.import_replace, "导入时覆盖同类别");
                        if ui
                            .button("导出完整库 JSON")
                            .icon(IconName::FileJson)
                            .ghost()
                            .small()
                            .tooltip("导出全部 5,600+ 内置书签 + 自定义修改为可编辑 JSON")
                            .clicked()
                        {
                            *trigger_export = Some(true);
                        }
                    });
                    ui.row().items_center().gap(6).children(|ui| {
                        if ui.button("清空").ghost().small().clicked() {
                            do_clear_form = true;
                        }
                        if ui
                            .button("保存书签")
                            .icon(IconName::Check)
                            .primary()
                            .small()
                            .disabled(
                                studio.new_tag.trim().is_empty()
                                    || studio.new_tag_comment.trim().is_empty(),
                            )
                            .clicked()
                        {
                            do_save_rule = true;
                        }
                    });
                });
        });

        if do_save_rule {
            let scope = &studio.new_tag_scope;
            let ext = studio.new_tag_ext.as_deref();
            let tag = studio.new_tag.clone();
            let cmt = studio.new_tag_comment.clone();
            match self.session.save_tag_bookmark_scoped(&tag, scope, ext, cmt) {
                Ok((msg, _)) => {
                    *toast_msg = Some(msg);
                    *reload_doc = true;
                }
                Err(err) => *toast_msg = Some(err),
            }
        }
        if do_clear_form {
            studio.new_tag.clear();
            studio.new_tag_comment.clear();
            studio.new_tag_scope.clear();
            studio.new_tag_ext = None;
        }

        let custom_label = format!("自定义 ({})", self.session.annotations.tag_bookmarks.len());
        let file_label = format!("当前文件 ({})", self.session.selected_tags.len());
        ui.row()
            .w_fill()
            .justify_between()
            .items_center()
            .gap(6)
            .children(|ui| {
                ui.segmented(&mut studio.tag_source).small().children(|g| {
                    g.item(0, custom_label.as_str());
                    g.item(1, file_label.as_str());
                    g.item(2, "内置库");
                });
                ui.text_input(&mut studio.tag_filter)
                    .aria_label("过滤书签")
                    .placeholder("过滤标签或注释…")
                    .w(220);
            });

        let items = self
            .session
            .query_studio_bookmarks(studio.tag_source, &studio.tag_filter);
        if items.is_empty() {
            let title = if studio.tag_source == 0 {
                "暂无自定义书签 — 可在上方直接添加，或点击「导入 JSON」"
            } else {
                "没有匹配的标签条目"
            };
            empty_state(ui, Some(IconName::Bookmark), title, None);
            return;
        }

        let mut pick_edit: Option<StudioBookmarkRow> = None;
        let mut pick_delete: Option<(String, String, Option<String>)> = None;

        ui.list(items.len()).row_height(58).fill().show(|ui, i| {
            let item = &items[i];
            let preview = clean_bookmark_summary(&item.comment, 52)
                .unwrap_or_else(|| "（暂无注释）".to_owned());
            let scope_badge = if item.scope == "*" {
                "全局"
            } else if item.scope == vk {
                "本版本"
            } else {
                "其他封包"
            };
            let ext_badge = item
                .ext
                .as_deref()
                .map(|e| format!(".{e}"))
                .unwrap_or_else(|| "通用".to_owned());

            ui.column().fill().pb(4).children(|ui| {
                let row_st = Style::column()
                    .fill()
                    .px(8)
                    .py(5)
                    .gap(2)
                    .rounded(t.radius_sm)
                    .border(
                        1,
                        if item.is_custom {
                            t.accent.alpha(0.35)
                        } else {
                            t.border
                        },
                    )
                    .bg(t.background);
                ui.container(row_st).children(|ui| {
                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                        ui.row()
                            .fill()
                            .items_center()
                            .gap(6)
                            .overflow_hidden()
                            .children(|ui| {
                                ui.text(format_args!("[{}]", item.tag))
                                    .text_sm()
                                    .mono()
                                    .font_semibold()
                                    .truncate()
                                    .tooltip(format_args!("[{}]", item.tag));
                                if item.is_custom {
                                    ui.badge(scope_badge).primary();
                                }
                                ui.badge(ext_badge.as_str());
                            });
                        ui.row().items_center().gap(2).children(|ui| {
                            if icon_btn(ui, "载入编辑", IconName::Edit, "载入上方编辑区修改")
                            {
                                pick_edit = Some(item.clone());
                            }
                            if item.is_custom
                                && studio.tag_source == 0
                                && icon_btn(
                                    ui,
                                    "删除自定义书签",
                                    IconName::Trash,
                                    "删除此自定义书签",
                                )
                            {
                                pick_delete =
                                    Some((item.tag.clone(), item.scope.clone(), item.ext.clone()));
                            }
                        });
                    });
                    ui.text(&preview)
                        .text_sm()
                        .muted()
                        .truncate()
                        .w_fill()
                        .tooltip(&item.comment);
                });
            });
        });

        if let Some(it) = pick_edit {
            studio.new_tag = it.tag;
            studio.new_tag_scope = it.scope;
            studio.new_tag_ext = it.ext;
            studio.new_tag_comment = it.comment;
        }
        if let Some((tag, scope, ext)) = pick_delete {
            match self
                .session
                .delete_tag_bookmark_scoped(&tag, &scope, ext.as_deref())
            {
                Ok((msg, _)) => {
                    *toast_msg = Some(msg);
                    *reload_doc = true;
                }
                Err(err) => *toast_msg = Some(err),
            }
        }
    }

    fn render_studio_left_tab(
        &mut self,
        ui: &mut Ui<'_>,
        conv_changed: &mut bool,
        toast_msg: &mut Option<String>,
    ) {
        let t = ui.theme();
        let studio = &mut self.dialogs.window(ui.window()).studio;
        let mut src_idx = self.session.annotations.left.file_note_source.index();
        let prev_src_idx = src_idx;
        let mut do_save_note = false;
        let mut reset_dir_defaults = false;
        let mut edit_entry: Option<(usize, String, String)> = None;
        let mut reset_single_dir: Option<String> = None;
        let mut delete_entry: Option<(usize, String)> = None;
        let mut unpin_entry: Option<String> = None;
        let mut clear_pins = false;

        ui.scroll().w_fill().fill().gap(12).children(|ui| {
            ui.text("左侧文件树显示选项").font_semibold().text_sm();
            ui.container(card_style(&t, false)).children(|ui| {
                let l = &mut self.session.annotations.left;
                ui.text("文件树与搜索结果悬浮卡").text_sm();
                *conv_changed |= ui.segmented(&mut l.file_hover).small().children(|g| {
                    for (mode, label) in FileHover::OPTIONS {
                        g.item(mode, label);
                    }
                });
                if l.file_hover != FileHover::Off {
                    ui.row().w_fill().gap(10).items_center().children(|ui| {
                        ui.text(format_args!("悬停延迟：{} 毫秒", l.file_hover_delay_ms))
                            .text_sm()
                            .muted()
                            .w(165);
                        let before = l.file_hover_delay_ms;
                        ui.slider(&mut l.file_hover_delay_ms, 100u32..=1500u32)
                            .w_fill();
                        *conv_changed |= before != l.file_hover_delay_ms;
                    });
                }
                ui.text("不影响行内名称、正文悬浮卡或大纲提示。")
                    .text_sm()
                    .muted();
                ui.separator();
                *conv_changed |= ui
                    .switch(&mut l.show_dir_counts, "显示目录文件数（如 skill (1,363)）")
                    .changed();
                *conv_changed |= ui
                    .switch(
                        &mut l.show_dir_notes,
                        "显示目录注释（自定义备注、基础分类或同名脚本的文件备注）",
                    )
                    .changed();
                *conv_changed |= ui
                    .switch(
                        &mut l.use_builtin_dir_notes,
                        "启用基础目录分类注释（38 项默认分类，支持逐项编辑或隐藏）",
                    )
                    .changed();
                *conv_changed |= ui
                    .switch(
                        &mut l.derive_dir_notes,
                        "用同名脚本的文件备注补全空白目录备注",
                    )
                    .changed();
                *conv_changed |= ui
                    .switch(
                        &mut l.fold_file_prefixes,
                        "空间不足时折叠重复文件名前缀（保留文件名 — 名称格式，悬停查看完整路径）",
                    )
                    .changed();
                *conv_changed |= ui
                    .switch(
                        &mut l.show_file_notes,
                        "显示文件备注（[name] 与自定义文件备注）",
                    )
                    .changed();
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.text("文件备注来源").text_sm();
                        ui.select(&mut src_idx, &FileNoteSource::SELECT_OPTIONS)
                            .w(220)
                            .aria_label("文件备注来源");
                    });
                *conv_changed |= ui
                    .switch(&mut l.show_pinned, "在文件树顶部显示「常用置顶」快捷区")
                    .changed();
            });

            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.text("目录与文件注释（在基础注释上编辑）")
                        .font_semibold()
                        .text_sm();
                    ui.row().items_center().gap(4).children(|ui| {
                        if ui
                            .button("恢复基础默认 (38)")
                            .outline()
                            .small()
                            .tooltip("恢复 38 项默认目录分类注释并清除目录覆盖项")
                            .clicked()
                        {
                            reset_dir_defaults = true;
                        }
                        let show = &mut self.session.annotations.left.show_dir_notes;
                        if ui
                            .button(if *show {
                                "隐藏目录备注"
                            } else {
                                "显示目录备注"
                            })
                            .ghost()
                            .small()
                            .tooltip("仅切换文件树中的显示，不删除备注")
                            .clicked()
                        {
                            *show = !*show;
                            *conv_changed = true;
                        }
                    });
                });

            let cur_sel_file = self.session.selected_path.clone();
            ui.container(card_style(&t, false)).children(|ui| {
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(6)
                    .children(|ui| {
                        ui.segmented(&mut studio.note_kind).small().children(|g| {
                            g.item(0, "目录备注");
                            g.item(1, "文件备注");
                        });
                        if let Some(ref sel) = cur_sel_file {
                            ui.row().items_center().gap(4).children(|ui| {
                                if ui.button("填入当前目录").ghost().small().clicked() {
                                    studio.note_kind = 0;
                                    studio.note_path = sel
                                        .rsplit_once('/')
                                        .map(|(d, _)| d.to_owned())
                                        .unwrap_or_default();
                                }
                                if ui.button("填入当前文件").ghost().small().clicked() {
                                    studio.note_kind = 1;
                                    studio.note_path = sel.clone();
                                }
                            });
                        }
                    });
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    ui.text_input(&mut studio.note_path)
                        .placeholder(if studio.note_kind == 0 {
                            "目录路径（如 skill 或 skill/atgunner）"
                        } else {
                            "文件路径（如 skill/gunner/g2.skl）"
                        })
                        .w_fill();
                    ui.text_input(&mut studio.note_text)
                        .placeholder("备注内容（任意语言）")
                        .w(180);
                    if ui
                        .button("保存")
                        .icon(IconName::Check)
                        .primary()
                        .small()
                        .disabled(studio.note_path.trim().is_empty())
                        .clicked()
                    {
                        do_save_note = true;
                    }
                });
            });

            let note_filter_l = studio.note_filter.trim().to_ascii_lowercase();
            let dir_items: Vec<(String, String, bool)> = self
                .session
                .annotations
                .effective_dir_notes()
                .into_iter()
                .filter(|(k, v, _)| {
                    note_filter_l.is_empty()
                        || k.contains(&note_filter_l)
                        || v.to_ascii_lowercase().contains(&note_filter_l)
                })
                .collect();
            let file_items: Vec<(String, String)> = self
                .session
                .annotations
                .file_notes
                .iter()
                .filter(|(k, v)| {
                    note_filter_l.is_empty()
                        || k.contains(&note_filter_l)
                        || v.to_ascii_lowercase().contains(&note_filter_l)
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();

            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .gap(8)
                .children(|ui| {
                    ui.text(format_args!(
                        "当前生效 {} 项（目录 {} · 文件 {}）",
                        dir_items.len() + file_items.len(),
                        dir_items.len(),
                        file_items.len()
                    ))
                    .text_sm()
                    .muted();
                    ui.text_input(&mut studio.note_filter)
                        .placeholder("过滤目录、文件或备注…")
                        .w(210);
                });

            if dir_items.is_empty() && file_items.is_empty() {
                ui.text("当前无匹配的目录或文件注释（也可在左侧文件树中右键任意条目直接编辑）")
                    .text_sm()
                    .muted();
            } else {
                ui.container(card_style(&t, false)).children(|ui| {
                    for (k, v, is_custom) in &dir_items {
                        let has_base = builtin_dir_note(k).is_some();
                        ui.row().w_fill().items_center().gap(6).children(|ui| {
                            ui.row()
                                .fill()
                                .items_center()
                                .gap(6)
                                .overflow_hidden()
                                .children(|ui| {
                                    ui.icon(IconName::Folder).size(13);
                                    ui.text(k).text_sm().mono().truncate().tooltip(k);
                                    if *is_custom {
                                        ui.badge("自定义").primary();
                                    } else {
                                        ui.badge("基础");
                                    }
                                    ui.text(format_args!("— {v}"))
                                        .text_sm()
                                        .muted()
                                        .truncate()
                                        .tooltip(v);
                                });
                            ui.row().items_center().gap(2).children(|ui| {
                                if icon_btn(
                                    ui,
                                    "编辑",
                                    IconName::Edit,
                                    "载入上方编辑区修改此目录注释",
                                ) {
                                    edit_entry = Some((0, k.clone(), v.clone()));
                                }
                                if *is_custom
                                    && has_base
                                    && icon_btn(
                                        ui,
                                        "恢复默认",
                                        IconName::Rollback,
                                        "恢复基础默认目录注释",
                                    )
                                {
                                    reset_single_dir = Some(k.clone());
                                }
                                let del_tip = if has_base {
                                    "隐藏此目录注释"
                                } else {
                                    "删除此目录备注"
                                };
                                if icon_btn(ui, "隐藏/删除", IconName::Trash, del_tip) {
                                    delete_entry = Some((0, k.clone()));
                                }
                            });
                        });
                    }
                    for (k, v) in &file_items {
                        ui.row().w_fill().items_center().gap(6).children(|ui| {
                            ui.row()
                                .fill()
                                .items_center()
                                .gap(6)
                                .overflow_hidden()
                                .children(|ui| {
                                    ui.icon(IconName::File).size(13);
                                    ui.text(k).text_sm().mono().truncate().tooltip(k);
                                    ui.badge("自定义").primary();
                                    ui.text(format_args!("— {v}"))
                                        .text_sm()
                                        .muted()
                                        .truncate()
                                        .tooltip(v);
                                });
                            ui.row().items_center().gap(2).children(|ui| {
                                if icon_btn(ui, "编辑", IconName::Edit, "编辑此文件备注") {
                                    edit_entry = Some((1, k.clone(), v.clone()));
                                }
                                if icon_btn(ui, "删除", IconName::Trash, "删除此文件备注")
                                {
                                    delete_entry = Some((1, k.clone()));
                                }
                            });
                        });
                    }
                });
            }

            let pins = &self.session.annotations.left.pinned_paths;
            ui.row()
                .w_fill()
                .justify_between()
                .items_center()
                .children(|ui| {
                    ui.text(format_args!("常用置顶 ({})", pins.len()))
                        .font_semibold()
                        .text_sm();
                    if !pins.is_empty() && ui.button("清空置顶").ghost().small().clicked() {
                        clear_pins = true;
                    }
                });
            if pins.is_empty() {
                ui.text("右键左侧目录或文件并选择「置顶到常用区」即可添加快捷入口")
                    .text_sm()
                    .muted();
            } else {
                ui.container(card_style(&t, false)).children(|ui| {
                    for p in pins {
                        ui.row()
                            .w_fill()
                            .justify_between()
                            .items_center()
                            .children(|ui| {
                                ui.text(p).text_sm().mono().truncate().tooltip(p);
                                if icon_btn(ui, "移除", IconName::Close, "取消此置顶项") {
                                    unpin_entry = Some(p.clone());
                                }
                            });
                    }
                });
            }
        });

        if src_idx != prev_src_idx {
            self.session.annotations.left.file_note_source = FileNoteSource::from_index(src_idx);
            *conv_changed = true;
        }
        if do_save_note {
            let p = normalize_rel_path(&studio.note_path);
            let txt = studio.note_text.clone();
            let res = if studio.note_kind == 0 {
                self.session.set_dir_note(&p, &txt)
            } else {
                self.session.set_file_note(&p, &txt)
            };
            match res {
                Ok(msg) | Err(msg) => *toast_msg = Some(msg),
            }
        }
        if reset_dir_defaults {
            match self.session.reset_all_dir_notes_to_default() {
                Ok(msg) | Err(msg) => *toast_msg = Some(msg),
            }
        }
        if let Some(dir) = reset_single_dir {
            match self.session.reset_dir_note_to_default(&dir) {
                Ok(msg) | Err(msg) => *toast_msg = Some(msg),
            }
        }
        if let Some((kind, k, v)) = edit_entry {
            studio.note_kind = kind;
            studio.note_path = k;
            studio.note_text = v;
        }
        if let Some((kind, k)) = delete_entry {
            let res = if kind == 0 {
                self.session.set_dir_note(&k, "")
            } else {
                self.session.set_file_note(&k, "")
            };
            match res {
                Ok(msg) | Err(msg) => *toast_msg = Some(msg),
            }
        }
        if let Some(p) = unpin_entry {
            match self.session.toggle_pin_path(&p) {
                Ok((_, msg)) | Err(msg) => *toast_msg = Some(msg),
            }
        }
        if clear_pins {
            self.session.annotations.left.pinned_paths.clear();
            *conv_changed = true;
            *toast_msg = Some("已清空常用置顶".into());
        }
    }

    fn render_studio_right_tab(
        &mut self,
        ui: &mut Ui<'_>,
        conv_changed: &mut bool,
        trigger_import: &mut Option<bool>,
        trigger_export: &mut Option<bool>,
        toast_msg: &mut Option<String>,
    ) {
        let t = ui.theme();
        let mut inlay_chars = self.session.annotations.right.inlay_max_chars as u32;
        let prev_inlay_chars = inlay_chars;
        let mut outline_chars = self.session.annotations.right.outline_note_max_chars as u32;
        let prev_outline_chars = outline_chars;
        let mut def_tab = self.session.annotations.right.default_right_tab.min(3);
        let prev_def_tab = def_tab;
        let mut do_reset = false;

        ui.scroll().w_fill().fill().gap(12).children(|ui| {
            ui.text("书签与大纲").font_semibold();
            let r = &mut self.session.annotations.right;
            ui.container(card_style(&t, false)).children(|ui| {
                *conv_changed |= ui
                    .switch(
                        &mut r.show_inlay_bookmarks,
                        "编辑器行尾内联书签（如 · 技能名称）",
                    )
                    .changed();
                ui.text("行尾与大纲注释语言").text_sm();
                *conv_changed |= ui.segmented(&mut r.summary_language).small().children(|g| {
                    for (language, label) in SummaryLanguage::OPTIONS {
                        g.item(language, label);
                    }
                });
                ui.text("双语优先级").text_sm();
                *conv_changed |= ui
                    .segmented(&mut r.bilingual_korean_first)
                    .small()
                    .children(|g| {
                        g.item(false, "中文优先");
                        g.item(true, "韩文优先");
                    });
                ui.text(match r.summary_language {
                    SummaryLanguage::Bilingual => {
                        "优先语言排在前面，空间不足时保留更多文字。缺一种时显示已有注释。"
                    }
                    SummaryLanguage::Auto => {
                        "自动按注释来源排序。选择「中韩双语」后，双语优先级生效。"
                    }
                    _ => "单语缺失时留空。选择「中韩双语」后，双语优先级生效。",
                })
                .text_sm()
                .muted();
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(10)
                    .children(|ui| {
                        ui.text(format_args!("行尾书签最大字数：{inlay_chars}"))
                            .text_sm()
                            .muted()
                            .w(165);
                        ui.slider(&mut inlay_chars, 12u32..=80u32).w_fill();
                    });

                ui.separator();
                *conv_changed |= ui
                    .switch(&mut r.show_outline_notes, "右侧大纲显示节书签摘要")
                    .changed();
                *conv_changed |= ui
                    .switch(
                        &mut r.show_outline_tooltips,
                        "悬停大纲行时显示完整节名和摘要",
                    )
                    .changed();
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(10)
                    .children(|ui| {
                        ui.text(format_args!("大纲摘要最大字数：{outline_chars}"))
                            .text_sm()
                            .muted()
                            .w(165);
                        ui.slider(&mut outline_chars, 10u32..=48u32).w_fill();
                    });

                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.text("默认右侧检查器页签").text_sm();
                        ui.select(&mut def_tab, &RIGHT_TAB_OPTIONS)
                            .w(150)
                            .aria_label("默认右侧页签");
                    });
            });
            ui.text("编辑器显示").font_semibold();
            ui.container(card_style(&t, false)).children(|ui| {
                *conv_changed |= ui
                    .switch(&mut r.show_minimap, "编辑器右侧代码小地图")
                    .changed();
                *conv_changed |= ui
                    .switch(&mut r.show_indent_guides, "编辑器缩进参考线")
                    .changed();
                *conv_changed |= ui
                    .switch(
                        &mut r.show_tab_markers,
                        "显示 Tab 箭头（行首与数组元素之间）",
                    )
                    .changed();
                *conv_changed |= ui
                    .switch(&mut r.word_wrap, "自动换行（按编辑区宽度显示）")
                    .changed();
                ui.text("Tab 箭头和自动换行只改变显示，适用于所有文件。")
                    .text_sm()
                    .muted();
            });
            ui.text("悬停预览与注释来源").font_semibold();
            ui.container(card_style(&t, false)).children(|ui| {
                *conv_changed |= ui
                    .switch(
                        &mut r.show_hover_cards,
                        "悬浮注释（标签 / 字符串链接 / 路径）",
                    )
                    .changed();
                if r.show_hover_cards {
                    *conv_changed |= ui
                        .switch(&mut r.hover_requires_ctrl, "仅按住 Ctrl 时显示悬浮注释")
                        .changed();
                }
                *conv_changed |= ui
                    .switch(
                        &mut r.show_media_hover,
                        "鼠标悬停 .img / .ani 路径显示贴图与动画预览",
                    )
                    .changed();
                *conv_changed |= ui
                    .switch(&mut r.prefer_native_comments, "优先使用封包原生注释")
                    .changed();
                ui.text("自定义书签始终优先。开启后，原生注释优先于内置中文库。")
                    .text_sm()
                    .muted();
            });

            ui.text("JSON 配置文件").font_semibold();
            ui.container(card_style(&t, false)).children(|ui| {
                if let Some(p) = default_annotations_path() {
                    let path = p.to_string_lossy();
                    if ui
                        .button("复制本地配置路径")
                        .icon(IconName::Copy)
                        .ghost()
                        .small()
                        .tooltip(path.as_ref())
                        .clicked()
                    {
                        ui.copy_text(path.as_ref());
                        *toast_msg = Some("已复制配置路径".into());
                    }
                }
                ui.flow().w_fill().gap(8).items_center().children(|ui| {
                    if ui
                        .button("合并导入 JSON…")
                        .icon(IconName::Upload)
                        .outline()
                        .small()
                        .clicked()
                    {
                        *trigger_import = Some(false);
                    }
                    if ui
                        .button("导出自定义 JSON…")
                        .icon(IconName::Download)
                        .outline()
                        .small()
                        .clicked()
                    {
                        *trigger_export = Some(false);
                    }
                    if ui
                        .button("导出完整书签库 JSON…")
                        .icon(IconName::FileJson)
                        .outline()
                        .small()
                        .clicked()
                    {
                        *trigger_export = Some(true);
                    }
                    ui.spacer();
                    if ui.button("恢复默认").ghost().small().clicked() {
                        do_reset = true;
                    }
                });
            });
        });

        if inlay_chars != prev_inlay_chars {
            self.session.annotations.right.inlay_max_chars = inlay_chars as usize;
            *conv_changed = true;
        }
        if outline_chars != prev_outline_chars {
            self.session.annotations.right.outline_note_max_chars = outline_chars as usize;
            *conv_changed = true;
        }
        if def_tab != prev_def_tab {
            self.session.annotations.right.default_right_tab = def_tab;
            self.right_tab = def_tab;
            *conv_changed = true;
        }
        if do_reset {
            match self.session.reset_convenience_defaults() {
                Ok(msg) | Err(msg) => *toast_msg = Some(msg),
            }
            self.sync_convenience_to_ui();
        }
    }

    fn render_studio_cache_tab(
        &mut self,
        ui: &mut Ui<'_>,
        trigger_pick_cache_dir: &mut bool,
        toast_msg: &mut Option<String>,
    ) {
        use crate::core::game_data::{
            CacheDirSource, IndexCacheConfig, clear_cache_dir, default_cache_directory,
            inspect_cache_usage, resolve_cache_status_for, validate_custom_cache_dir,
        };

        let t = ui.theme();
        let win = ui.window();
        {
            let studio = &mut self.dialogs.window(win).studio;
            if !studio.cache_dir_synced {
                studio
                    .cache_dir_input
                    .clone_from(&self.prefs.index_cache_dir);
                studio.cache_dir_synced = true;
            }
        }

        let cfg = IndexCacheConfig {
            enabled: self.prefs.index_cache_enabled,
            custom_dir: self.prefs.index_cache_dir.clone(),
        };
        let status = resolve_cache_status_for(&cfg);
        let env_disabled = matches!(status, CacheDirSource::EnvDisabled);
        let env_dir = match &status {
            CacheDirSource::EnvDir(p) => Some(p.clone()),
            _ => None,
        };
        // Even when caching is disabled, inspect the configured (or default) directory
        // so the user can still see and clear any leftover `*.idx` files.
        let inspect_dir = status
            .active_dir()
            .map(std::path::Path::to_path_buf)
            .or_else(|| {
                let raw = self.prefs.index_cache_dir.trim();
                if !raw.is_empty() {
                    let p = std::path::PathBuf::from(raw);
                    if p.is_absolute() {
                        return Some(p);
                    }
                }
                default_cache_directory()
            });

        let usage = inspect_dir.as_ref().map(|dir| {
            let studio = &mut self.dialogs.window(win).studio;
            if let Some((cached_dir, cached_usage)) = &studio.cache_usage
                && cached_dir == dir
            {
                *cached_usage
            } else {
                let measured = inspect_cache_usage(dir);
                studio.cache_usage = Some((dir.clone(), measured));
                measured
            }
        });

        let mut enabled = self.prefs.index_cache_enabled;
        let prev_enabled = enabled;
        let mut do_apply_dir = false;
        let mut do_reset_dir = false;
        let mut do_refresh_usage = false;
        let mut do_clear_cache = false;

        ui.scroll().w_fill().fill().gap(12).children(|ui| {
            ui.text("可视化索引磁盘缓存").font_semibold();
            ui.container(card_style(&t, false)).children(|ui| {
                ui.switch(&mut enabled, "启用磁盘缓存（加速二次打开可视化工作台）")
                    .disabled(env_disabled);
                let status_note = match &status {
                    CacheDirSource::EnvDisabled => {
                        "当前已被环境变量 ARAD_FORGE_PVF_CACHE_DISABLE 禁用，此处开关暂不生效。"
                    }
                    CacheDirSource::SettingDisabled => {
                        "磁盘缓存已关闭；每次打开可视化工作台都将重新解析封包索引。"
                    }
                    CacheDirSource::EnvDir(_) => {
                        "当前目录正由环境变量 ARAD_FORGE_PVF_CACHE_DIR 覆盖，自定义目录设置暂不生效。"
                    }
                    CacheDirSource::CustomDir(_)
                    | CacheDirSource::DefaultDir(_)
                    | CacheDirSource::Unavailable => {
                        "缓存采用 LZ4 压缩并固定 16 槽位循环复用，单个超大封包约占用 7–15 MiB。"
                    }
                };
                ui.text(status_note).w_fill().text_sm().muted();
            });

            ui.text("缓存目录").font_semibold();
            ui.container(card_style(&t, false)).children(|ui| {
                let dir_badge = match &status {
                    CacheDirSource::EnvDir(_) => "环境变量指定",
                    CacheDirSource::CustomDir(_) => "自定义目录",
                    CacheDirSource::DefaultDir(_) => "系统默认目录",
                    CacheDirSource::EnvDisabled | CacheDirSource::SettingDisabled => {
                        "已禁用（保留待清理目录）"
                    }
                    CacheDirSource::Unavailable => "不可用",
                };
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.text("当前生效目录").text_sm().font_semibold();
                        ui.badge(dir_badge);
                    });

                let display_path = inspect_dir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "未解析到可用缓存目录".into());
                let input_snapshot = self
                    .dialogs
                    .window(win)
                    .studio
                    .cache_dir_input
                    .trim()
                    .to_owned();
                if env_dir.is_some() || input_snapshot != display_path {
                    ui.text(&display_path)
                        .w_fill()
                        .text_sm()
                        .mono()
                        .muted()
                        .selectable();
                }

                let dir_locked = env_disabled || env_dir.is_some();
                let mut submitted = false;
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    let studio = &mut self.dialogs.window(win).studio;
                    let input = ui
                        .text_input(&mut studio.cache_dir_input)
                        .placeholder("留空则使用系统默认缓存目录")
                        .w_fill()
                        .disabled(dir_locked)
                        .aria_label("自定义索引缓存目录")
                        .response();
                    submitted = input.submitted();
                    if ui
                        .button("选择目录…")
                        .icon(IconName::Folder)
                        .outline()
                        .small()
                        .disabled(dir_locked)
                        .clicked()
                    {
                        *trigger_pick_cache_dir = true;
                    }
                });
                if submitted && !dir_locked {
                    do_apply_dir = true;
                }

                let input_trimmed = self
                    .dialogs
                    .window(win)
                    .studio
                    .cache_dir_input
                    .trim()
                    .to_owned();
                let dir_dirty = input_trimmed != self.prefs.index_cache_dir;
                let has_custom =
                    !self.prefs.index_cache_dir.is_empty() || !input_trimmed.is_empty();

                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    let apply_btn = ui
                        .button("应用目录")
                        .icon(IconName::Check)
                        .small()
                        .disabled(dir_locked || !dir_dirty);
                    let apply_clicked = if dir_dirty && !dir_locked {
                        apply_btn.primary().clicked()
                    } else {
                        apply_btn.outline().clicked()
                    };
                    if apply_clicked {
                        do_apply_dir = true;
                    }
                    if ui
                        .button("恢复默认目录")
                        .icon(IconName::RotateCcw)
                        .ghost()
                        .small()
                        .disabled(dir_locked || !has_custom)
                        .clicked()
                    {
                        do_reset_dir = true;
                    }
                    ui.spacer();
                    if ui
                        .button("复制路径")
                        .icon(IconName::Copy)
                        .ghost()
                        .small()
                        .disabled(inspect_dir.is_none())
                        .clicked()
                    {
                        ui.copy_text(&display_path);
                        *toast_msg = Some("已复制缓存目录路径".into());
                    }
                });
                ui.text("可将缓存移至其他磁盘分区以减少系统盘占用；目录不能位于当前封包所在目录内。")
                    .w_fill()
                    .text_sm()
                    .muted();
            });

            ui.text("磁盘占用与清理").font_semibold();
            ui.container(card_style(&t, false)).children(|ui| {
                let total_files = usage.map_or(0, |u| u.total_files());
                let summary = match usage {
                    Some(u) if u.total_files() > 0 && u.legacy_files > 0 => format!(
                        "当前目录已占用 {}（{} 个当前槽位 + {} 个旧版文件 {}）",
                        format_cache_bytes(u.total_bytes()),
                        u.current_files,
                        u.legacy_files,
                        format_cache_bytes(u.legacy_bytes),
                    ),
                    Some(u) if u.total_files() > 0 => format!(
                        "当前目录已占用 {}（{} 个索引槽位）",
                        format_cache_bytes(u.total_bytes()),
                        u.current_files,
                    ),
                    Some(_) => "当前目录暂无索引缓存文件。".to_owned(),
                    None => "未解析到可用缓存目录。".to_owned(),
                };
                ui.text(summary).w_fill().text_sm();

                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    if ui
                        .button("刷新统计")
                        .icon(IconName::RotateCcw)
                        .outline()
                        .small()
                        .disabled(inspect_dir.is_none())
                        .clicked()
                    {
                        do_refresh_usage = true;
                    }
                    ui.spacer();
                    if ui
                        .button("清空缓存文件")
                        .icon(IconName::Trash)
                        .danger()
                        .small()
                        .disabled(inspect_dir.is_none() || total_files == 0)
                        .clicked()
                    {
                        do_clear_cache = true;
                    }
                });
                ui.text("仅删除 AradForge 生成的 *.idx 索引缓存文件，不会删除目录中的其他文件。")
                    .w_fill()
                    .text_sm()
                    .muted();
            });
        });

        if enabled != prev_enabled {
            self.prefs.index_cache_enabled = enabled;
            self.sync_index_cache_config();
            *toast_msg = Some(
                if enabled {
                    "已启用索引磁盘缓存"
                } else {
                    "已禁用索引磁盘缓存"
                }
                .into(),
            );
        }

        if do_apply_dir {
            let raw = self.dialogs.window(win).studio.cache_dir_input.clone();
            let archive_path = self.session.source_path();
            let archive_parent = archive_path.as_deref().and_then(std::path::Path::parent);
            match validate_custom_cache_dir(&raw, archive_parent) {
                Ok(Some(path)) => {
                    let text = path.display().to_string();
                    self.prefs.index_cache_dir = text.clone();
                    let studio = &mut self.dialogs.window(win).studio;
                    studio.cache_dir_input = text;
                    studio.cache_usage = None;
                    self.sync_index_cache_config();
                    *toast_msg = Some("已应用自定义索引缓存目录".into());
                }
                Ok(None) => {
                    self.prefs.index_cache_dir.clear();
                    let studio = &mut self.dialogs.window(win).studio;
                    studio.cache_dir_input.clear();
                    studio.cache_usage = None;
                    self.sync_index_cache_config();
                    *toast_msg = Some("已恢复为系统默认缓存目录".into());
                }
                Err(err) => {
                    *toast_msg = Some(err);
                }
            }
        }

        if do_reset_dir {
            self.prefs.index_cache_dir.clear();
            let studio = &mut self.dialogs.window(win).studio;
            studio.cache_dir_input.clear();
            studio.cache_usage = None;
            self.sync_index_cache_config();
            *toast_msg = Some("已恢复为系统默认缓存目录".into());
        }

        if do_refresh_usage {
            self.dialogs.window(win).studio.cache_usage = None;
        }

        if do_clear_cache && let Some(dir) = inspect_dir {
            match clear_cache_dir(&dir) {
                Ok((removed, freed)) => {
                    self.dialogs.window(win).studio.cache_usage = None;
                    *toast_msg = Some(if removed > 0 {
                        format!(
                            "已清理 {removed} 个缓存文件，释放 {}",
                            format_cache_bytes(freed)
                        )
                    } else {
                        "当前目录没有可清理的缓存文件".into()
                    });
                }
                Err(err) => {
                    *toast_msg = Some(format!("清理缓存失败：{err}"));
                }
            }
        }
    }
}

fn format_cache_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Unified frameless CPUI custom title bar with integrated dropdown menus and
//! Windows 11 Snap Layouts window controls.

use std::path::PathBuf;

use cpui::{IconName, Shortcut, Style, Theme, Ui};

use crate::core::catalog::{FileHover, SummaryLanguage};
use crate::core::text::TextEncoding;
use crate::service::ENCODING_OPTIONS;
use crate::ui::keymap::Command;
use crate::ui::shell::AradForgeApp;
use crate::ui::theme::ThemeId;
use crate::ui::views::welcome::short_archive_label;
use crate::ui::widgets::{EditorCmd, icon_btn, menu_toggle, toggle_icon_btn};

fn title_menu<'a>(ui: &mut Ui<'a>, label: &str, items: impl FnOnce(&mut Ui<'a>)) {
    let trigger = ui.button(label).ghost().small().response();
    let theme = ui.theme();
    let menu_theme = Theme {
        row_height: theme.row_height.min(theme.control_height_sm + 2.0),
        ..theme
    };
    ui.with_theme(menu_theme, |ui| {
        ui.dropdown_menu(&trigger).children(items);
    });
}

impl AradForgeApp {
    /// Renders the custom frameless title bar (`drag_window` empty space drags window,
    /// double-clicks maximize/restore, right-clicks open the system window menu).
    pub(crate) fn render_title_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let (win_w, _) = ui.window_size();
        // Leave room for the path and a draggable region at larger system text sizes.
        let tight = win_w < 900.0 * t.text_scale;
        let left_visible = self.left_visible(ui);
        let right_visible = self.right_visible(ui);
        let focused = ui.window_focused();
        let maximized = ui.window_maximized();

        let mut open_recent_path: Option<PathBuf> = None;
        let mut clear_recent = false;
        let mut pick_theme: Option<ThemeId> = None;
        let mut undo_hist = false;
        let mut redo_hist = false;
        let mut reset_hist = false;
        let mut open_studio_tab: Option<usize> = None;
        let mut import_json_replace: Option<bool> = None;
        let mut export_json_full: Option<bool> = None;
        let mut conv_changed = false;
        let mut open_ai_dialog = false;
        let mut copy_ai_prompt = false;

        let title_height = (t.control_height_sm + 12.0).max(38.0);
        ui.row()
            .w_fill()
            .h(title_height)
            .bg_surface()
            .pl(8)
            .gap(if tight { 2 } else { 4 })
            .items_center()
            .drag_window()
            .children(|ui| {
                title_menu(ui, "文件", |ui| {
                    if ui
                        .menu_item("快速打开…")
                        .icon(IconName::Search)
                        .action(Command::QuickOpen)
                        .disabled(!self.session.is_open())
                        .clicked()
                    {
                        self.open_palette(ui, false);
                    }
                    if ui
                        .menu_item("打开封包…")
                        .icon(IconName::Folder)
                        .shortcut(Shortcut::command('o'))
                        .clicked()
                    {
                        self.trigger_open_dialog(ui);
                    }
                    if ui
                        .menu_item("对比封包与脚本…")
                        .icon(IconName::SplitView)
                        .disabled(
                            !self.session.is_open() || self.session.source_kind_label == "NPK封包",
                        )
                        .clicked()
                    {
                        self.open_compare(ui);
                    }
                    let recent = self.prefs.recent_archives.clone();
                    ui.submenu("最近打开")
                        .icon(IconName::History)
                        .disabled(recent.is_empty())
                        .children(|ui| {
                            for p in &recent {
                                let label = short_archive_label(p);
                                if ui
                                    .menu_item(&label)
                                    .icon(IconName::FileArchive)
                                    .description(p)
                                    .clicked()
                                {
                                    open_recent_path = Some(PathBuf::from(p));
                                }
                            }
                            ui.menu_separator();
                            if ui.menu_item("清空记录").icon(IconName::Trash).clicked() {
                                clear_recent = true;
                            }
                        });
                    ui.menu_separator();
                    if ui
                        .menu_item("另存为 PVF…")
                        .action(Command::SaveCopy)
                        .icon(IconName::Save)
                        .disabled(!self.session.source_can_edit || self.jobs.is_saving())
                        .clicked()
                    {
                        self.trigger_save_pvf_dialog(ui);
                    }
                    if ui
                        .menu_item("关闭封包")
                        .icon(IconName::Close)
                        .disabled(!self.session.is_open())
                        .clicked()
                    {
                        self.close_session(ui);
                    }
                    ui.menu_separator();
                    if self.session.selected_path.is_some() && !self.game_data.open {
                        self.render_entry_transfer_items(ui);
                        ui.menu_separator();
                    }
                    ui.submenu("注释与配置 JSON")
                        .icon(IconName::FileJson)
                        .children(|ui| {
                            if ui
                                .menu_item("合并导入 JSON…")
                                .icon(IconName::Upload)
                                .clicked()
                            {
                                import_json_replace = Some(false);
                            }
                            if ui
                                .menu_item("覆盖导入 JSON…")
                                .icon(IconName::Upload)
                                .clicked()
                            {
                                import_json_replace = Some(true);
                            }
                            ui.menu_separator();
                            if ui
                                .menu_item("导出自定义注释与配置 JSON…")
                                .icon(IconName::Download)
                                .clicked()
                            {
                                export_json_full = Some(false);
                            }
                            if ui
                                .menu_item("导出完整 PVF 书签库 JSON…")
                                .icon(IconName::FileJson)
                                .clicked()
                            {
                                export_json_full = Some(true);
                            }
                        });
                    ui.menu_separator();
                    if ui
                        .menu_item("退出 AradForge")
                        .icon(IconName::Close)
                        .clicked()
                    {
                        ui.request_close();
                    }
                });

                title_menu(ui, "编辑", |ui| {
                    let no_sel = !self.in_text_view() || self.document_groups.floating_is_active();
                    if ui
                        .menu_item("应用修改")
                        .icon(IconName::Check)
                        .action(Command::ApplyEdit)
                        .disabled(no_sel || !self.dirty || !self.session.is_editable_file())
                        .clicked()
                    {
                        self.apply_script_edit(ui);
                    }
                    if ui
                        .menu_item("查找")
                        .icon(IconName::Search)
                        .action(Command::Find)
                        .disabled(no_sel)
                        .clicked()
                    {
                        self.editor.push_cmd(EditorCmd::Find);
                    }
                    if ui
                        .menu_item("替换")
                        .icon(IconName::Replace)
                        .action(Command::Replace)
                        .disabled(no_sel)
                        .clicked()
                    {
                        self.editor.push_cmd(EditorCmd::Replace);
                    }
                    if ui
                        .menu_item("节跳转")
                        .icon(IconName::ListTree)
                        .action(Command::GotoSymbol)
                        .disabled(no_sel)
                        .clicked()
                    {
                        self.editor.push_cmd(EditorCmd::GotoSymbol);
                    }
                    if ui
                        .menu_item("格式化缩进")
                        .icon(IconName::Format)
                        .action(Command::FormatDocument)
                        .disabled(no_sel || !self.session.is_editable_file())
                        .clicked()
                    {
                        self.run_safe_format(ui);
                    }
                    ui.menu_separator();
                    if ui
                        .menu_item("撤销操作步骤")
                        .icon(IconName::Undo)
                        .disabled(!self.session.history.can_undo())
                        .clicked()
                    {
                        undo_hist = true;
                    }
                    if ui
                        .menu_item("重做操作步骤")
                        .icon(IconName::Redo)
                        .disabled(!self.session.history.can_redo())
                        .clicked()
                    {
                        redo_hist = true;
                    }
                    if ui
                        .menu_item("还原全部修改")
                        .icon(IconName::Rollback)
                        .danger()
                        .disabled(self.session.history.cursor == 0)
                        .clicked()
                    {
                        reset_hist = true;
                    }
                });

                title_menu(ui, "视图", |ui| {
                    if ui
                        .menu_item("命令面板…")
                        .icon(IconName::Search)
                        .action(Command::Palette)
                        .clicked()
                    {
                        self.open_palette(ui, true);
                    }
                    ui.submenu("布局预设")
                        .icon(IconName::SplitView)
                        .children(|ui| {
                            for (label, icon, l, r) in [
                                ("标准三栏", IconName::SplitView, true, true),
                                ("双栏编辑（隐藏右侧）", IconName::Sidebar, true, false),
                                ("专注模式（仅编辑区）", IconName::Locate, false, false),
                            ] {
                                if ui
                                    .menu_item(label)
                                    .icon(icon)
                                    .checked(self.show_left == l && self.show_right == r)
                                    .clicked()
                                {
                                    self.set_layout_preset(l, r);
                                }
                            }
                        });
                    ui.menu_separator();
                    if ui
                        .menu_item("左侧资源栏")
                        .icon(IconName::Sidebar)
                        .shortcut(Shortcut::command('b'))
                        .checked(left_visible)
                        .clicked()
                    {
                        self.toggle_left(ui);
                    }
                    if ui
                        .menu_item("右侧检查器")
                        .icon(IconName::PanelRight)
                        .checked(right_visible)
                        .clicked()
                    {
                        self.toggle_right(ui);
                    }
                    if menu_toggle(
                        ui,
                        "重新打开时恢复标签与分屏",
                        IconName::History,
                        &mut self.prefs.restore_tabs,
                    ) {
                        if !self.prefs.restore_tabs {
                            self.prefs.workspaces.clear();
                        }
                        self.persist_prefs();
                    }
                    ui.menu_separator();
                    ui.submenu("文件树与备注")
                        .icon(IconName::ListTree)
                        .children(|ui| {
                            let l = &mut self.session.annotations.left;
                            ui.submenu("文件悬浮卡")
                                .icon(IconName::MessageSquare)
                                .children(|ui| {
                                    for (mode, label) in FileHover::OPTIONS {
                                        if ui
                                            .menu_item(label)
                                            .checked(l.file_hover == mode)
                                            .clicked()
                                        {
                                            l.file_hover = mode;
                                            conv_changed = true;
                                        }
                                    }
                                });
                            conv_changed |= menu_toggle(
                                ui,
                                "显示目录文件数",
                                IconName::Hash,
                                &mut l.show_dir_counts,
                            );
                            conv_changed |= menu_toggle(
                                ui,
                                "显示目录注释（含同名脚本）",
                                IconName::MessageSquare,
                                &mut l.show_dir_notes,
                            );
                            conv_changed |= menu_toggle(
                                ui,
                                "启用基础目录分类注释 (38 项)",
                                IconName::ListTree,
                                &mut l.use_builtin_dir_notes,
                            );
                            conv_changed |= menu_toggle(
                                ui,
                                "自动折叠重复文件名前缀",
                                IconName::Indent,
                                &mut l.fold_file_prefixes,
                            );
                            conv_changed |= menu_toggle(
                                ui,
                                "显示文件名称注释",
                                IconName::FileText,
                                &mut l.show_file_notes,
                            );
                            conv_changed |= menu_toggle(
                                ui,
                                "显示常用置顶区",
                                IconName::Pin,
                                &mut l.show_pinned,
                            );
                            ui.menu_separator();
                            if ui
                                .menu_item("自定义文件树与备注…")
                                .icon(IconName::Edit)
                                .clicked()
                            {
                                open_studio_tab = Some(1);
                            }
                        });
                    ui.submenu("编辑器与大纲")
                        .icon(IconName::FileConfig)
                        .children(|ui| {
                            let r = &mut self.session.annotations.right;
                            conv_changed |= menu_toggle(
                                ui,
                                "行尾内联书签",
                                IconName::Bookmark,
                                &mut r.show_inlay_bookmarks,
                            );
                            ui.submenu("注释语言")
                                .icon(IconName::MessageSquare)
                                .children(|ui| {
                                    for (language, label) in SummaryLanguage::OPTIONS {
                                        // The two explicit bilingual actions below include the mode switch.
                                        if language == SummaryLanguage::Bilingual {
                                            continue;
                                        }
                                        if ui
                                            .menu_item(label)
                                            .checked(r.summary_language == language)
                                            .clicked()
                                        {
                                            r.summary_language = language;
                                            conv_changed = true;
                                        }
                                    }
                                    ui.menu_separator();
                                    for (korean_first, label) in
                                        [(false, "双语：中文优先"), (true, "双语：韩文优先")]
                                    {
                                        if ui
                                            .menu_item(label)
                                            .checked(
                                                r.summary_language == SummaryLanguage::Bilingual
                                                    && r.bilingual_korean_first == korean_first,
                                            )
                                            .clicked()
                                        {
                                            r.summary_language = SummaryLanguage::Bilingual;
                                            r.bilingual_korean_first = korean_first;
                                            conv_changed = true;
                                        }
                                    }
                                });
                            conv_changed |= menu_toggle(
                                ui,
                                "大纲显示书签摘要",
                                IconName::List,
                                &mut r.show_outline_notes,
                            );
                            conv_changed |=
                                menu_toggle(ui, "代码小地图", IconName::Map, &mut r.show_minimap);
                            conv_changed |= menu_toggle(
                                ui,
                                "缩进参考线",
                                IconName::Indent,
                                &mut r.show_indent_guides,
                            );
                            conv_changed |= menu_toggle(
                                ui,
                                "显示 Tab 箭头",
                                IconName::Indent,
                                &mut r.show_tab_markers,
                            );
                            conv_changed |=
                                menu_toggle(ui, "自动换行", IconName::Indent, &mut r.word_wrap);
                            conv_changed |= crate::ui::widgets::code_editor::hover_menu(
                                ui,
                                &mut r.show_hover_cards,
                                &mut r.hover_requires_ctrl,
                            );
                            conv_changed |= menu_toggle(
                                ui,
                                "悬停贴图 / 动画预览",
                                IconName::Image,
                                &mut r.show_media_hover,
                            );
                            ui.menu_separator();
                            if ui
                                .menu_item("自定义编辑器与大纲…")
                                .icon(IconName::Edit)
                                .clicked()
                            {
                                open_studio_tab = Some(2);
                            }
                        });
                    if ui
                        .menu_item("紧凑界面")
                        .icon(IconName::Shrink)
                        .checked(self.compact_ui)
                        .clicked()
                    {
                        self.set_compact_ui(!self.compact_ui);
                    }
                    ui.menu_separator();
                    ui.submenu("配色主题")
                        .icon(IconName::Palette)
                        .children(|ui| {
                            ui.menu_label("浅色主题");
                            for id in [
                                ThemeId::ZedOneLight,
                                ThemeId::VsCodeLight,
                                ThemeId::CatppuccinLatte,
                            ] {
                                if ui
                                    .menu_item(id.display_name())
                                    .icon(IconName::Sun)
                                    .checked(self.theme_id == id)
                                    .clicked()
                                {
                                    pick_theme = Some(id);
                                }
                            }
                            ui.menu_separator();
                            ui.menu_label("深色主题");
                            for id in [
                                ThemeId::ZedOneDark,
                                ThemeId::VsCodeDark,
                                ThemeId::CatppuccinMocha,
                            ] {
                                if ui
                                    .menu_item(id.display_name())
                                    .icon(IconName::Moon)
                                    .checked(self.theme_id == id)
                                    .clicked()
                                {
                                    pick_theme = Some(id);
                                }
                            }
                        });
                    ui.menu_separator();
                    if ui
                        .menu_item("重置视图布局")
                        .icon(IconName::RotateCcw)
                        .clicked()
                    {
                        self.reset_layout();
                    }
                });

                title_menu(ui, "工具", |ui| {
                    if ui
                        .menu_item("批处理工作台…")
                        .icon(IconName::Edit)
                        .disabled(!self.session.is_open() || !self.session.source_can_edit)
                        .clicked()
                    {
                        self.open_batch_workbench(ui);
                    }
                    if ui
                        .menu_item("PVF 书签管理…")
                        .icon(IconName::Bookmark)
                        .action(Command::OpenAnnotations)
                        .clicked()
                    {
                        open_studio_tab = Some(0);
                    }
                    if ui
                        .menu_item("显示偏好设置…")
                        .icon(IconName::Settings)
                        .clicked()
                    {
                        open_studio_tab = Some(2);
                    }
                    if ui
                        .menu_item("指定 ImagePacks2 目录…")
                        .icon(IconName::Folder)
                        .clicked()
                    {
                        self.trigger_pick_image_packs_dialog(ui);
                    }
                    if ui
                        .menu_item("索引缓存设置…")
                        .icon(IconName::Settings)
                        .clicked()
                    {
                        open_studio_tab = Some(3);
                    }
                    ui.menu_separator();
                    if ui
                        .menu_item("完整性校验")
                        .icon(IconName::ShieldCheck)
                        .disabled(!self.session.is_open() || self.jobs.is_verifying())
                        .clicked()
                    {
                        self.start_verify_background(ui);
                    }
                    ui.menu_separator();
                    if ui
                        .menu_item("AI 协助与内置 MCP…")
                        .icon(IconName::Sparkle)
                        .clicked()
                    {
                        open_ai_dialog = true;
                    }
                    if ui
                        .menu_item("一键复制 AI 协助提示词")
                        .icon(IconName::Copy)
                        .clicked()
                    {
                        copy_ai_prompt = true;
                    }
                    ui.menu_separator();
                    if ui.menu_item("诊断日志…").icon(IconName::Download).clicked() {
                        self.dialogs.pending_open_diagnostics = true;
                    }
                    if ui
                        .menu_item("关于 AradForge")
                        .icon(IconName::Info)
                        .clicked()
                    {
                        self.queue_open_about_dialog();
                    }
                });

                ui.container(Style::default().w(1).h(16).mx(4).bg(t.border))
                    .children(|_| {});

                if self.session.is_open() {
                    if self.session.source_kind_label != "NPK封包" {
                        let (label, icon) = if self.game_data.open {
                            ("返回脚本", IconName::Code)
                        } else {
                            ("可视化", IconName::Table)
                        };
                        if ui
                            .button(label)
                            .icon(icon)
                            .small()
                            .ghost()
                            .tooltip("切换编辑器与游戏数据可视化工作台")
                            .clicked()
                        {
                            if self.game_data.open {
                                self.game_data.close_and_trim(&self.session);
                                self.memory_readout = None;
                            } else {
                                self.game_data.open = true;
                            }
                        }
                    }
                    let left_icon = if self.left_visible(ui) {
                        IconName::Sidebar
                    } else {
                        IconName::SidebarCollapsed
                    };
                    if !self.game_data.open
                        && toggle_icon_btn(
                            ui,
                            "左侧栏",
                            left_icon,
                            self.left_visible(ui),
                            "切换左侧资源栏 (Ctrl+B)",
                        )
                    {
                        self.toggle_left(ui);
                    }

                    if let Some(path) = self.session.source_path() {
                        let path = std::path::absolute(&path).unwrap_or(path);
                        let full_path = path.display().to_string();
                        ui.row().min_w(0).items_center().gap(0).children(|ui| {
                            super::path_label(ui, &full_path, &full_path, focused);
                            let path_button = ui
                                .button("封包路径")
                                .icon(IconName::ChevronDown)
                                .icon_only()
                                .ghost()
                                .small()
                                .loading(self.jobs.is_opening())
                                .tooltip("查看或复制完整封包路径")
                                .response();
                            ui.popover(&path_button)
                                .w((win_w - 32.0).clamp(240.0, 580.0))
                                .children(|ui| {
                                    ui.text(&full_path).w_fill().text_sm().mono().selectable();
                                    if ui
                                        .button("复制完整路径")
                                        .icon(IconName::Copy)
                                        .small()
                                        .clicked()
                                    {
                                        ui.copy_text(&full_path);
                                        ui.close_popover();
                                    }
                                });
                        });
                    } else {
                        ui.text(self.session.archive_display_name())
                            .text_sm()
                            .font_semibold()
                            .truncate();
                    }

                    if !self.session.source_can_edit {
                        ui.badge("只读");
                    }
                } else {
                    let txt = ui.text("AradForge").font_semibold().text_sm();
                    if !focused {
                        txt.muted();
                    }
                }

                ui.row().w_fill().min_w(32).children(|_| {});

                let theme_icon = if self.theme_id.is_dark() {
                    IconName::Sun
                } else {
                    IconName::Moon
                };
                if icon_btn(
                    ui,
                    "切换明暗主题",
                    theme_icon,
                    "切换浅色 / 深色 (Ctrl+T) · 更多主题在「视图 → 配色主题」",
                ) {
                    self.toggle_theme_polarity();
                }

                if icon_btn(
                    ui,
                    "注释与便利性",
                    IconName::Bookmark,
                    "管理 PVF 书签、JSON 导入导出与左右便利性 (Ctrl+,)",
                ) {
                    open_studio_tab = Some(self.dialogs.window(ui.window()).studio.tab);
                }

                if self.session.is_open()
                    && !self.game_data.open
                    && toggle_icon_btn(
                        ui,
                        "右侧检查器",
                        IconName::PanelRight,
                        self.right_visible(ui),
                        "切换右侧检查器 (Ctrl+Alt+B)",
                    )
                {
                    self.toggle_right(ui);
                }

                ui.container(Style::default().w(1).h(16).mx(2).bg(t.border))
                    .children(|_| {});

                if ui
                    .button("最小化")
                    .icon(IconName::Minus)
                    .icon_only()
                    .ghost()
                    .small()
                    .w(34)
                    .tooltip("最小化")
                    .clicked()
                {
                    ui.minimize_window();
                }
                if ui
                    .button(if maximized { "还原" } else { "最大化" })
                    .icon(if maximized {
                        IconName::WindowRestore
                    } else {
                        IconName::WindowMaximize
                    })
                    .icon_only()
                    .ghost()
                    .small()
                    .w(34)
                    .maximize_button()
                    .tooltip(if maximized {
                        "向下还原"
                    } else {
                        "最大化（悬停支持贴靠布局）"
                    })
                    .clicked()
                {
                    ui.set_window_maximized(!maximized);
                }

                // Give the entire target button semantics within the draggable caption.
                let close_theme = Theme {
                    control_height_sm: title_height,
                    muted: t.danger,
                    foreground: if focused {
                        t.foreground
                    } else {
                        t.muted_foreground
                    },
                    ..t
                };
                ui.with_theme(close_theme, |ui| {
                    if ui
                        .button("关闭窗口")
                        .icon(IconName::Close)
                        .icon_only()
                        .ghost()
                        .small()
                        .w(46)
                        .tooltip("关闭窗口")
                        .clicked()
                    {
                        ui.request_close();
                    }
                });
            });

        if conv_changed {
            self.commit_convenience_change();
        }
        if open_ai_dialog {
            ui.open_dialog("ai-assist");
        }
        if copy_ai_prompt {
            self.copy_ai_prompt_now(ui);
        }
        if let Some(tab) = open_studio_tab {
            self.open_annotations_studio(ui, tab);
        }
        if let Some(replace) = import_json_replace {
            self.trigger_import_annotations_json(ui, replace);
        }
        if let Some(full) = export_json_full {
            self.trigger_export_annotations_json(ui, full);
        }
        if let Some(p) = open_recent_path {
            self.start_open_background(ui, p);
        }
        if clear_recent {
            self.prefs.recent_archives.clear();
            self.prefs.workspaces.clear();
            self.save_prefs();
        }
        if let Some(id) = pick_theme {
            self.set_theme(id);
        }
        if undo_hist && self.session.history.cursor > 0 {
            let target = self.session.history.manual_undo_target();
            self.checkout_history_step(ui, target);
        }
        if redo_hist && self.session.history.can_redo() {
            let target = self.session.history.manual_redo_target();
            self.checkout_history_step(ui, target);
        }
        if reset_hist {
            self.checkout_history_step(ui, 0);
        }
    }

    /// Shared by File and the active entry path menu, never a background tab.
    pub(super) fn render_entry_transfer_items(&mut self, ui: &mut Ui<'_>) {
        if ui
            .menu_item("导出当前文件…")
            .icon(IconName::Download)
            .clicked()
        {
            self.trigger_export_dialog(ui);
        }
        if self.session.source_can_edit
            && ui
                .menu_item("导入并覆盖当前文件…")
                .icon(IconName::Upload)
                .clicked()
        {
            self.trigger_import_raw_dialog(ui);
        }
    }

    /// Show and change the effective encoding in one place in the status bar.
    pub(super) fn render_encoding_menu(&mut self, ui: &mut Ui<'_>) {
        let label = &self.session.detected_encoding_label;
        let trigger = ui
            .button(if label.is_empty() { "编码" } else { label })
            .icon(IconName::ChevronDown)
            .small()
            .ghost()
            .disabled(self.jobs.is_opening() || self.jobs.is_saving())
            .tooltip("切换封包编码（自动模式会重新打开封包）")
            .response();
        let mut choice = self.session.encoding_idx;
        ui.dropdown_menu(&trigger).children(|ui| {
            ui.menu_label("封包编码");
            for (idx, name) in ENCODING_OPTIONS {
                let item = ui.menu_item(name);
                let item = if choice == idx {
                    item.icon(IconName::Check)
                } else {
                    item
                };
                if item.clicked() {
                    choice = idx;
                }
            }
        });
        if choice == self.session.encoding_idx {
            return;
        }
        if choice == 0 {
            if let Some(p) = self.session.source_path() {
                self.request_transition(ui, crate::ui::shell::Transition::Open(p, 0));
            }
        } else {
            if self.has_drafts()
                || self.session.history.active_modified_files() != 0
                || self.session.history.can_redo()
            {
                if let Some(path) = self.session.source_path() {
                    self.request_transition(ui, crate::ui::shell::Transition::Open(path, choice));
                } else {
                    ui.toast("请先应用或放弃修改，再切换封包编码");
                }
                return;
            }
            self.session.encoding_idx = choice;
            let new_enc = TextEncoding::from_index(choice - 1);
            let doc = self.session.set_fixed_encoding(new_enc);
            self.diagnostics.outcome(
                "editor.encoding",
                true,
                [(
                    "encoding",
                    crate::service::diagnostics::Field::Label(new_enc.short_name()),
                )],
            );
            self.game_data.invalidate_source();
            self.sync_editor_document(doc);
        }
    }
}

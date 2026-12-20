// SPDX-License-Identifier: GPL-3.0-only
//! Bottom-right IDE status bar (`AI 协助` + one-click prompt copy + AI rollback)
//! and the `AI 协助与内置 MCP 服务器` workbench dialog.

use std::sync::Arc;
use std::time::Duration;

use cpui::{IconName, Style, Ui};

use crate::core::text::format_count;
use crate::service::mcp::{
    PromptScenario, SKILL_RESOURCE_URI, build_ai_assist_prompt_with, build_claude_cli_add_cmd,
    build_mcp_http_config_json, build_mcp_stdio_config_json,
};
use crate::ui::shell::AradForgeApp;
use crate::ui::widgets::card_style;

const COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1500);

impl AradForgeApp {
    pub(crate) fn current_mcp_port(&self) -> Option<u16> {
        self.ai.bridge.as_ref().map(|b| b.port())
    }

    pub(crate) fn build_current_ai_prompt(&self) -> String {
        let cursor = self
            .session
            .selected_path
            .as_ref()
            .map(|_| self.editor.cursor_snapshot());
        build_ai_assist_prompt_with(
            &self.session,
            self.current_mcp_port(),
            self.ai.skill_path.as_deref(),
            self.ai.exe_path.as_deref(),
            cursor.as_ref(),
            PromptScenario::from_index(self.ai.prompt_scenario),
        )
    }

    pub(crate) fn copy_ai_prompt_now(&mut self, ui: &mut Ui<'_>) {
        let prompt = self.build_current_ai_prompt();
        self.copy_with_feedback(
            ui,
            "prompt",
            &prompt,
            "已复制 AI 协助提示词，可直接粘贴到 AI Agent 中使用",
        );
    }

    pub(crate) fn rollback_last_ai_batch_ui(&mut self, ui: &mut Ui<'_>) {
        if let Some(target) = self.session.history.trailing_ai_rollback_target() {
            self.checkout_history_step(ui, target);
        } else {
            ui.toast("当前最新步骤不是 AI 修改，无需批量撤回");
        }
    }

    fn open_history_panel(&mut self, ai_steps: usize) {
        self.show_right = true;
        self.narrow_right = true;
        self.right_tab = 1;
        self.ai.history_ai_only = ai_steps > 0;
    }

    fn show_copy_feedback(&self, ui: &mut Ui<'_>, key: &'static str) -> bool {
        let Some((kind, expiry)) = self.ai.copy_feedback else {
            return false;
        };
        let remaining = expiry.saturating_sub(ui.elapsed());
        if kind != key || remaining.is_zero() {
            return false;
        }
        ui.request_repaint_after(remaining);
        true
    }

    fn copy_with_feedback(
        &mut self,
        ui: &mut Ui<'_>,
        key: &'static str,
        text: &str,
        toast_msg: &str,
    ) {
        ui.copy_text(text);
        self.ai.copy_feedback = Some((key, ui.elapsed() + COPY_FEEDBACK_DURATION));
        ui.toast(toast_msg);
        ui.request_repaint();
    }

    fn refresh_memory_readout(&mut self, ui: &mut Ui<'_>) {
        const REFRESH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
        let elapsed = ui.elapsed();
        let due = match &self.memory_readout {
            Some(cached) => elapsed
                .checked_sub(cached.sampled_at)
                .is_none_or(|dt| dt >= REFRESH_INTERVAL),
            None => true,
        };
        if due {
            let mem = crate::core::memory::process_memory();
            let label = if mem.rss_bytes > 0 {
                format!("内存 {}", format_memory_compact(mem.rss_bytes))
            } else {
                String::new()
            };
            let tooltip = if mem.rss_bytes > 0 {
                format_memory_tooltip(mem)
            } else {
                String::new()
            };
            self.memory_readout = Some(crate::ui::shell::MemoryReadout {
                sampled_at: elapsed,
                rss_bytes: mem.rss_bytes,
                label,
                tooltip,
            });
        }
        if self.enable_live_services
            && let Some(cached) = &self.memory_readout
            && cached.rss_bytes > 0
        {
            let age = elapsed.saturating_sub(cached.sampled_at);
            let remaining = REFRESH_INTERVAL
                .saturating_sub(age)
                .max(std::time::Duration::from_millis(50));
            ui.request_repaint_after(remaining);
        }
    }

    /// Global 26px bottom IDE status bar anchored below Welcome and Workbench views,
    /// placing `复制 AI 提示词` & `AI 协助` in the bottom-right corner.
    pub(crate) fn render_status_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let ai_steps = self.session.history.active_ai_steps();
        let last_is_ai = self.session.history.last_active_is_ai();
        let live_port = self.current_mcp_port();
        let prompt_copied = self.show_copy_feedback(ui, "prompt");
        self.refresh_memory_readout(ui);

        let narrow = ui.window_size().0 < 1100.0 * t.text_scale;
        let mut do_copy_prompt = false;
        let mut do_open_ai_dialog = false;
        let mut do_rollback_ai = false;
        let mut do_open_history = false;

        ui.row()
            .w_fill()
            .h(t.control_height_sm + 6.0)
            .bg_surface()
            .px(10)
            .gap(8)
            .items_center()
            .justify_between()
            .children(|ui| {
                // Left: compact process memory usage, concise archive kind, and actions
                ui.row().min_w(0).items_center().gap(6).children(|ui| {
                    if let Some(mem) = self.memory_readout.as_ref().filter(|m| m.rss_bytes > 0) {
                        ui.text(&mem.label)
                            .text_sm()
                            .muted()
                            .mono()
                            .tooltip(&mem.tooltip);
                    }
                    if self.session.is_open() {
                        if !narrow && !self.session.source_kind_label.is_empty() {
                            ui.text(&self.session.source_kind_label)
                                .text_sm()
                                .muted()
                                .tooltip(&self.session.source_summary);
                        }
                        self.render_encoding_menu(ui);
                        if self.session.source_can_edit {
                            let label = self.jobs.save_progress_pct().map_or_else(
                                || self.save_label(),
                                |pct| format!("写入 {pct}%"),
                            );
                            if ui.button(label)
                                .icon(IconName::Save)
                                .small()
                                .ghost()
                                .disabled(self.guard_busy())
                                .tooltip(self.save_hint())
                                .clicked()
                            {
                                self.trigger_save_pvf_dialog(ui);
                            }
                        }
                        if self.session.history.cursor > 0 {
                            ui.text("·").text_sm().muted();
                            let steps = self.session.history.cursor;
                            let hist_txt = if narrow || ai_steps == 0 {
                                format!("历史 {steps} 步")
                            } else {
                                format!("历史 {steps} 步（AI {ai_steps} 步）")
                            };
                            if ui
                                .button(hist_txt)
                                .ghost()
                                .small()
                                .tooltip("打开右侧历史记录面板查看并回退步骤")
                                .clicked()
                            {
                                do_open_history = true;
                            }
                        }
                    }
                });

                // Bottom-right: AI rollback (when active), one-click copy prompt, and AI Assist dialog
                ui.row().items_center().gap(4).children(|ui| {
                    if self.session.is_open() {
                        ui.key("preview-controls", |ui| self.render_preview_controls(ui, narrow));
                    }
                    if last_is_ai
                        && ui
                            .button("撤回 AI")
                            .icon(IconName::Rollback)
                            .ghost()
                            .small()
                            .tooltip("一键撤回最近连续的 AI 修改步骤")
                            .clicked()
                    {
                        do_rollback_ai = true;
                    }

                    let (copy_icon, copy_label) = if prompt_copied {
                        (IconName::ClipboardCheck, "已复制提示词")
                    } else {
                        (IconName::Copy, "复制 AI 提示词")
                    };
                    if !narrow && ui
                        .button(copy_label)
                        .icon(copy_icon)
                        .ghost()
                        .small()
                        .tooltip("一键复制包含当前封包上下文、MCP 地址与 PVF Skill 约束的提示词")
                        .clicked()
                    {
                        do_copy_prompt = true;
                    }

                    let ai_label = match (live_port, ai_steps > 0) {
                        (None, _) if self.prefs.mcp_enabled && self.ai.mcp_start_failed => "AI · 启动失败".to_owned(),
                        (Some(_), _) if narrow => "AI 协助".to_owned(),
                        (Some(port), true) => format!("AI 协助 · :{port} ({ai_steps})"),
                        (Some(port), false) => format!("AI 协助 · :{port}"),
                        (None, true) => format!("AI 协助 ({ai_steps})"),
                        (None, false) if self.prefs.mcp_enabled => "AI 协助".to_owned(),
                        (None, false) => "AI 协助 (已停用)".to_owned(),
                    };
                    let ai_tip = if let Some(port) = live_port {
                        format!(
                            "内置 MCP 服务器运行中 (http://127.0.0.1:{port}/mcp)，点击打开 AI 协助工作台"
                        )
                    } else {
                        "打开 AI 协助与内置 MCP 服务器设置".to_owned()
                    };
                    let ai_btn = ui
                        .button(ai_label)
                        .icon(IconName::Sparkle)
                        .small()
                        .tooltip(ai_tip);
                    let clicked = if live_port.is_some() || ai_steps > 0 {
                        ai_btn.outline().clicked()
                    } else {
                        ai_btn.ghost().clicked()
                    };
                    if clicked {
                        do_open_ai_dialog = true;
                    }
                    if live_port.is_some() {
                        ui.container(Style::default().w(6).h(6).rounded(3).bg(t.success))
                            .children(|_| {});
                    }
                });
            });

        if do_rollback_ai {
            self.rollback_last_ai_batch_ui(ui);
        }
        if do_copy_prompt {
            self.copy_ai_prompt_now(ui);
        }
        if do_open_ai_dialog {
            ui.open_dialog("ai-assist");
        }
        if do_open_history {
            self.open_history_panel(ai_steps);
        }
    }

    /// Interactive modal workbench for built-in MCP server control, Skill export,
    /// one-click prompt & MCP client config copying, and AI edit history rollback.
    pub(crate) fn render_ai_assist_dialog(&mut self, ui: &mut Ui<'_>) {
        let mut mcp_enabled = self.prefs.mcp_enabled;
        let prev_enabled = mcp_enabled;
        let mut retry = false;
        let mut copy_action: Option<(&'static str, String, &'static str)> = None;
        let mut do_export_skill = false;
        let mut open_history = None;
        let mut do_rollback_ai = false;
        let mut do_close = false;

        ui.dialog("ai-assist")
            .title("AI 协助与内置 MCP 服务器")
            .children(|ui| {
                let t = ui.theme();
                let live_port = self.current_mcp_port();
                let display_port = live_port.unwrap_or(self.prefs.mcp_port.max(1024));
                let ai_steps = self.session.history.active_ai_steps();
                let last_is_ai = self.session.history.last_active_is_ai();
                let preview_height = (ui.window_size().1 - 510.0).clamp(84.0, 148.0);
                let prompt_copied = self.show_copy_feedback(ui, "prompt");
                let http_copied = self.show_copy_feedback(ui, "mcp-http");
                let stdio_copied = self.show_copy_feedback(ui, "mcp-stdio");
                let claude_copied = self.show_copy_feedback(ui, "mcp-claude");
                ui.column().w_fill().gap(10).children(|ui| {
                    // 1. Live MCP Server status & toggle
                    ui.container(card_style(&t, live_port.is_some())).children(|ui| {
                        ui.flow()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(8)
                            .children(|ui| {
                                ui.row().items_center().gap(8).children(|ui| {
                                    ui.icon(IconName::Server).size(16);
                                    if let Some(port) = live_port {
                                        ui.text(format_args!(
                                            "内置 MCP 运行中 · http://127.0.0.1:{port}/mcp"
                                        ))
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(t.accent);
                                    } else if mcp_enabled && self.ai.mcp_start_failed {
                                        ui.text(format!("内置 MCP 启动失败 · 端口 {display_port}"))
                                            .text_color(t.danger)
                                            .text_sm()
                                            .font_semibold();
                                        retry = ui.button("重试启动").small().outline().clicked();
                                    } else if mcp_enabled {
                                        ui.text(format_args!(
                                            "内置 MCP 启动中 · 端口 {display_port}（仅本地回环）"
                                        ))
                                        .text_sm()
                                        .font_medium();
                                    } else {
                                        ui.text("内置 MCP 服务已暂停").text_sm().muted();
                                    }
                                });
                                ui.checkbox(&mut mcp_enabled, "启用内置 MCP");
                            });
                        ui.text(
                            "AI 修改记录在会话历史中，可按批次撤回。",
                        )
                        .w_fill()
                        .text_sm()
                        .muted();
                    });

                    // 2. One-click copyable AI Assist Prompt
                    ui.column().w_fill().gap(6).children(|ui| {
                        let mut copy_prompt = false;
                        ui.flow()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(8)
                            .children(|ui| {
                                ui.row().items_center().gap(6).children(|ui| {
                                    ui.icon(IconName::Sparkle).size(15);
                                    ui.text("协作提示词").font_semibold();
                                });
                                copy_prompt = ui
                                    .button(if prompt_copied {
                                        "已复制到剪贴板"
                                    } else {
                                        "复制提示词"
                                    })
                                    .icon(if prompt_copied {
                                        IconName::ClipboardCheck
                                    } else {
                                        IconName::Copy
                                    })
                                    .primary()
                                    .small()
                                    .clicked();
                            });
                        ui.segmented(&mut self.ai.prompt_scenario)
                            .small()
                            .children(|g| {
                                for &(idx, label) in &PromptScenario::SELECT_OPTIONS {
                                    g.item(idx, label);
                                }
                            });
                        let prompt_preview = self.build_current_ai_prompt();
                        let preview_box = Style::column()
                            .w_fill()
                            .h(preview_height)
                            .p(8)
                            .rounded(t.radius_sm)
                            .border(1, t.border)
                            .bg(t.background);
                        ui.container(preview_box).children(|ui| {
                            ui.scroll().fill().children(|ui| {
                                ui.text(&prompt_preview).w_fill().text_sm().mono().selectable();
                            });
                        });
                        if copy_prompt {
                            copy_action = Some((
                                "prompt",
                                prompt_preview,
                                "已复制 AI 协助提示词，直接粘贴到 AI Agent 并补充需求即可",
                            ));
                        }
                    });

                    // 3. Skill constraints & MCP client configuration
                    ui.container(card_style(&t, false)).children(|ui| {
                        ui.column()
                            .w_fill()
                            .gap(6)
                            .children(|ui| {
                                ui.row().items_center().gap(6).children(|ui| {
                                    ui.icon(IconName::Bookmark).size(15);
                                    ui.text("接入配置").font_semibold();
                                });
                                ui.text(SKILL_RESOURCE_URI)
                                    .w_fill()
                                    .text_sm()
                                    .mono()
                                    .muted();
                            });

                        if let Some(ref sp) = self.ai.skill_path {
                            let path_str = sp.display().to_string();
                            ui.text(&path_str)
                                .w_fill()
                                .text_sm()
                                .mono()
                                .muted()
                                .truncate()
                                .tooltip(&path_str);
                        } else {
                            ui.text("内置 Skill 已通过 MCP 资源与提示词提供，也可导出为独立 SKILL.md 文件。")
                                .w_fill()
                                .text_sm()
                                .muted();
                        }

                        ui.flow().w_fill().gap(6).children(|ui| {
                            if ui
                                .button(if http_copied { "已复制 HTTP" } else { "复制 HTTP MCP 配置" })
                                .icon(if http_copied {
                                    IconName::ClipboardCheck
                                } else {
                                    IconName::Server
                                })
                                .outline()
                                .small()
                                .disabled(live_port.is_none())
                                .clicked()
                            {
                                copy_action = Some((
                                    "mcp-http",
                                    build_mcp_http_config_json(display_port),
                                    "已复制 Streamable HTTP MCP JSON 配置",
                                ));
                            }
                            if ui
                                .button(if stdio_copied { "已复制 Stdio" } else { "复制 Stdio MCP 配置" })
                                .icon(if stdio_copied {
                                    IconName::ClipboardCheck
                                } else {
                                    IconName::Terminal
                                })
                                .outline()
                                .small()
                                .clicked()
                            {
                                copy_action = Some((
                                    "mcp-stdio",
                                    build_mcp_stdio_config_json(self.ai.exe_path.as_deref()),
                                    "已复制 Stdio MCP JSON 配置",
                                ));
                            }
                            if ui
                                .button(if claude_copied { "已复制命令" } else { "Claude Code 命令" })
                                .icon(if claude_copied {
                                    IconName::ClipboardCheck
                                } else {
                                    IconName::Code
                                })
                                .outline()
                                .small()
                                .disabled(live_port.is_none())
                                .clicked()
                            {
                                copy_action = Some((
                                    "mcp-claude",
                                    build_claude_cli_add_cmd(display_port),
                                    "已复制 `claude mcp add` 注册命令",
                                ));
                            }
                            if ui
                                .button("导出 SKILL.md…")
                                .icon(IconName::Download)
                                .ghost()
                                .small()
                                .clicked()
                            {
                                do_export_skill = true;
                            }
                        });
                    });

                    // 4. AI Edit History & Rollback summary
                    ui.container(card_style(&t, false)).children(|ui| {
                        ui.column()
                            .w_fill()
                            .gap(6)
                            .children(|ui| {
                                ui.row().w_fill().items_center().gap(6).children(|ui| {
                                    ui.icon(IconName::History).size(15);
                                    ui.text(format_args!(
                                    "AI 修改 {ai_steps} 步 · 会话共 {} 步 · 书签 {} 条",
                                        self.session.history.cursor,
                                        format_count(self.session.tag_store.library_entry_count())
                                    ))
                                    .w_fill()
                                    .text_sm();
                                });
                                ui.flow().w_fill().items_center().gap(6).children(|ui| {
                                    if ui
                                        .button("查看历史")
                                        .icon(IconName::History)
                                        .ghost()
                                        .small()
                                        .disabled(!self.session.is_open())
                                        .clicked()
                                    {
                                        open_history = Some(ai_steps);
                                    }
                                    if ui
                                        .button("撤回 AI 批次")
                                        .icon(IconName::Rollback)
                                        .outline()
                                        .small()
                                        .disabled(!last_is_ai)
                                        .clicked()
                                    {
                                        do_rollback_ai = true;
                                    }
                                });
                            });

                        if !self.ai.recent_mcp_calls.is_empty() {
                            ui.scroll().w_fill().h(50).gap(2).children(|ui| {
                                for line in self.ai.recent_mcp_calls.iter().rev().take(4) {
                                    ui.text(line).text_sm().mono().muted().truncate();
                                }
                            });
                        }
                    });

                    ui.row().w_fill().justify_end().children(|ui| {
                        if ui.button("关闭").ghost().small().clicked() {
                            do_close = true;
                        }
                    });
                });
            });

        if retry || mcp_enabled != prev_enabled {
            self.prefs.mcp_enabled = mcp_enabled;
            self.save_prefs();
            self.ai.mcp_start_failed = false;
            let waker = ui.waker();
            self.sync_mcp_bridge_with_waker(Arc::new(move || waker.wake()));
            ui.toast(match self.current_mcp_port() {
                Some(p) => format!("已启动内置 MCP 服务（端口 {p}）"),
                None if self.ai.mcp_start_failed => "MCP 启动失败，详见日志".to_owned(),
                None if mcp_enabled => "正在启动内置 MCP 服务".to_owned(),
                None => "已停止内置 MCP 服务".to_owned(),
            });
        }
        if let Some((key, text, toast)) = copy_action {
            self.copy_with_feedback(ui, key, &text, toast);
        }
        if do_export_skill {
            self.trigger_export_skill_md_dialog(ui);
        }
        if do_rollback_ai {
            self.rollback_last_ai_batch_ui(ui);
        }
        if let Some(ai_steps) = open_history {
            self.open_history_panel(ai_steps);
            ui.close_dialog("ai-assist");
        }
        if do_close {
            ui.close_dialog("ai-assist");
        }
    }
}

fn format_memory_compact(bytes: usize) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b < MIB {
        "< 1 MiB".to_owned()
    } else if b >= GIB - 0.5 * MIB {
        format!("{:.2} GiB", b / GIB)
    } else {
        format!("{:.0} MiB", b / MIB)
    }
}

fn format_memory_detail(bytes: usize) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB - 0.05 * MIB {
        format!("{:.2} GiB", b / GIB)
    } else {
        format!("{:.1} MiB", b / MIB)
    }
}

fn format_memory_tooltip(mem: crate::core::memory::ProcessMemory) -> String {
    let mut parts = vec![format!(
        "当前常驻内存 (RSS): {}",
        format_memory_detail(mem.rss_bytes)
    )];
    if mem.peak_rss_bytes > 0 {
        parts.push(format!(
            "峰值: {}",
            format_memory_detail(mem.peak_rss_bytes)
        ));
    }
    if mem.commit_bytes > 0 {
        parts.push(format!(
            "已提交: {}",
            format_memory_detail(mem.commit_bytes)
        ));
    }
    parts.join(" · ")
}

#[cfg(test)]
mod status_tests {
    use crate::{core::memory::ProcessMemory, service::UserPrefs, ui::AradForgeApp};
    use cpui::{Context, Offscreen};

    use super::{format_memory_compact, format_memory_tooltip};

    #[test]
    fn memory_formatting_and_status_bar_omits_verbose_archive_summary() {
        assert_eq!(format_memory_compact(512 * 1024), "< 1 MiB");
        assert_eq!(format_memory_compact(256 * 1024 * 1024), "256 MiB");
        assert_eq!(
            format_memory_compact(1024 * 1024 * 1024 - 100_000),
            "1.00 GiB"
        );
        assert_eq!(format_memory_compact(1536 * 1024 * 1024), "1.50 GiB");
        let tip = format_memory_tooltip(ProcessMemory {
            rss_bytes: 512 * 1024 * 1024,
            peak_rss_bytes: 768 * 1024 * 1024,
            commit_bytes: 400 * 1024 * 1024,
        });
        assert!(
            tip.contains("512.0 MiB") && tip.contains("768.0 MiB") && tip.contains("400.0 MiB")
        );

        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.session.source_summary = "分段保护 PVF · 文件数 4495331 · 分组 63371 · 分段 57".into();
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(1280., 720., 1.0).unwrap();
        for _ in 0..2 {
            ctx.frame(&mut target, &mut app);
        }
        let tree = ctx.accessibility();
        let labels: Vec<_> = tree
            .nodes
            .iter()
            .filter_map(|(_, n)| n.label().or(n.value()))
            .collect();
        assert!(
            labels.iter().any(|l| l.starts_with("内存 ")),
            "expected memory usage label in status bar, got: {labels:?}"
        );
        assert!(
            !labels.iter().any(|l| l.contains("分组 63371")),
            "status bar should not show verbose archive summary"
        );
    }

    #[test]
    fn failed_bridge_never_presents_a_ready_endpoint_and_offers_retry() {
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.prefs.mcp_enabled = true;
        app.ai.mcp_start_failed = true;
        app.queue_open_ai_assist_dialog();
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(960., 620., 1.5).unwrap();
        for _ in 0..4 {
            ctx.frame(&mut target, &mut app);
        }
        let tree = ctx.accessibility();
        let labels: Vec<_> = tree
            .nodes
            .iter()
            .filter_map(|(_, n)| n.label().or(n.value()))
            .collect();
        assert!(labels.iter().any(|l| l.starts_with("内置 MCP 启动失败")));
        assert!(labels.contains(&"重试启动"));
        assert!(
            !labels
                .iter()
                .any(|l| l.contains("MCP 就绪") || l.contains("MCP 运行中"))
        );
        assert!(app.current_mcp_port().is_none());
    }
}

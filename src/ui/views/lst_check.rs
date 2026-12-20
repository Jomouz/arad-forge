// SPDX-License-Identifier: GPL-3.0-only
//! Live `.lst` registry highlighting cache and interactive check/remediation sheet (`ui.sheet`).

use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use cpui::{IconName, Style, Ui};

use crate::core::script::lst::{LstAuditReport, LstIssueSeverity, apply_lst_fixes, is_lst_path};
use crate::ui::shell::AradForgeApp;
use crate::ui::widgets::{DiagnosticSeverity, LineDiagnostic, card_style, empty_state};

pub(crate) const LST_CHECK_SHEET: &str = "lst-check";

#[derive(Clone, PartialEq, Eq)]
struct LstAuditKey {
    path: String,
    edit_version: u64,
    history_revision: u64,
    media_revision: u64,
    total_files: usize,
}

const LARGE_LST_DEBOUNCE_LINES: usize = 4_000;
const LARGE_LST_DEBOUNCE: Duration = Duration::from_millis(120);

#[derive(Default)]
pub(crate) struct LstAuditCache {
    key: Option<LstAuditKey>,
    pub(crate) report: Option<LstAuditReport>,
    pending_key: Option<LstAuditKey>,
    pending_deadline: Option<Instant>,
    pub(crate) dismissed_banner_path: Option<String>,
}

impl LstAuditCache {
    pub(crate) fn clear(&mut self) {
        self.key = None;
        self.report = None;
        self.pending_key = None;
        self.pending_deadline = None;
        self.dismissed_banner_path = None;
    }

    pub(crate) fn report_for(&self, path: &str) -> Option<&LstAuditReport> {
        self.report
            .as_ref()
            .filter(|_| self.key.as_ref().is_some_and(|k| k.path == path))
    }

    pub(crate) fn current_report(&self, path: &str, revision: u64) -> Option<&LstAuditReport> {
        self.report_for(path).filter(|_| {
            self.key
                .as_ref()
                .is_some_and(|key| key.edit_version == revision)
        })
    }
}

pub(crate) struct LstCheckDialog {
    pub(crate) path: String,
    pub(crate) edit_version: u64,
    pub(crate) read_only: bool,
    pub(crate) report: LstAuditReport,
    pub(crate) tab: usize,
    pub(crate) filter: String,
    pub(crate) remove_entries: BTreeSet<usize>,
    pub(crate) prefix_fixes: BTreeSet<usize>,
    pub(crate) item_names: HashMap<String, String>,
}

impl LstCheckDialog {
    fn new(
        path: String,
        edit_version: u64,
        read_only: bool,
        report: LstAuditReport,
        item_names: HashMap<String, String>,
    ) -> Self {
        let tab = if !report.duplicate_paths.is_empty() {
            0
        } else if !report.missing_entries.is_empty() {
            1
        } else {
            2
        };
        let mut remove_entries = BTreeSet::new();
        if !read_only {
            // Default recommendation for duplicate item registrations: keep the first ID
            // and pre-select extra duplicates so the user can review and confirm in one click.
            for group in &report.duplicate_paths {
                for &idx in group.entry_indices.iter().skip(1) {
                    remove_entries.insert(idx);
                }
            }
        }
        Self {
            path,
            edit_version,
            read_only,
            report,
            tab,
            filter: String::new(),
            remove_entries,
            prefix_fixes: BTreeSet::new(),
            item_names,
        }
    }

    fn total_selected(&self) -> usize {
        let fixes = self
            .prefix_fixes
            .iter()
            .filter(|idx| !self.remove_entries.contains(idx))
            .count();
        self.remove_entries.len() + fixes
    }

    fn active_fix_count(&self) -> usize {
        self.prefix_fixes
            .iter()
            .filter(|idx| !self.remove_entries.contains(idx))
            .count()
    }
}

enum GroupRow {
    Header(usize),
    Entry { group_idx: usize, entry_idx: usize },
}

fn to_editor_diagnostics(report: &LstAuditReport) -> Vec<LineDiagnostic> {
    report
        .line_issues()
        .into_iter()
        .map(|issue| LineDiagnostic {
            line: issue.line,
            severity: match issue.severity {
                LstIssueSeverity::Error => DiagnosticSeverity::Error,
                LstIssueSeverity::Warning => DiagnosticSeverity::Warning,
            },
            message: issue.message,
            highlight_row: true,
            inline_badge: (!issue.badge.is_empty()).then_some(issue.badge),
        })
        .collect()
}

impl AradForgeApp {
    /// Keeps live `.lst` diagnostics (missing targets and duplicate registrations) synchronized
    /// with the active editor buffer. Uses a versioned cache so unchanged frames cost O(1), and
    /// debounces rapid typing on very large `.lst` files (`>= 4,000` lines) by 120ms so keystrokes
    /// stay fluid.
    pub(crate) fn sync_lst_diagnostics(&mut self) {
        let _ = self.sync_lst_diagnostics_inner(false);
    }

    pub(crate) fn sync_lst_diagnostics_ui(&mut self, ui: &mut Ui<'_>) {
        if let Some(remaining) = self.sync_lst_diagnostics_inner(true) {
            ui.request_repaint_after(remaining);
        }
    }

    fn sync_lst_diagnostics_inner(&mut self, allow_debounce: bool) -> Option<Duration> {
        let Some(path) = self.session.selected_path.as_deref() else {
            self.lst_audit.clear();
            self.editor.set_lint_diagnostics(Vec::new());
            return None;
        };
        if !self.has_editor_text() || self.active_tab != 0 || !is_lst_path(path) {
            self.lst_audit.clear();
            self.editor.set_lint_diagnostics(Vec::new());
            return None;
        }
        let total_files = self.session.tree.as_ref().map_or(0, |t| t.total_files);
        let key = LstAuditKey {
            path: path.to_owned(),
            edit_version: self.editor.edit_version(),
            history_revision: self.session.history.revision(),
            media_revision: self.session.media_revision,
            total_files,
        };
        if self.lst_audit.key.as_ref() == Some(&key) {
            self.lst_audit.pending_key = None;
            self.lst_audit.pending_deadline = None;
            return None;
        }
        let is_same_file_typing = allow_debounce
            && self.editor.lines().len() >= LARGE_LST_DEBOUNCE_LINES
            && self.lst_audit.key.as_ref().is_some_and(|prev| {
                prev.path == key.path
                    && prev.history_revision == key.history_revision
                    && prev.media_revision == key.media_revision
                    && prev.total_files == key.total_files
                    && prev.edit_version != key.edit_version
            });
        if is_same_file_typing {
            let now = Instant::now();
            if self.lst_audit.pending_key.as_ref() != Some(&key) {
                self.lst_audit.pending_key = Some(key);
                self.lst_audit.pending_deadline = Some(now + LARGE_LST_DEBOUNCE);
                return Some(LARGE_LST_DEBOUNCE);
            }
            if let Some(deadline) = self.lst_audit.pending_deadline
                && now < deadline
            {
                return Some(deadline.saturating_duration_since(now));
            }
        }
        self.lst_audit.pending_key = None;
        self.lst_audit.pending_deadline = None;
        if self.lst_audit.dismissed_banner_path.as_deref() != Some(path) {
            self.lst_audit.dismissed_banner_path = None;
        }
        let report = self.session.audit_lst_lines(self.editor.lines());
        if let Some(ref rep) = report {
            self.editor.set_lint_diagnostics(to_editor_diagnostics(rep));
        } else {
            self.editor.set_lint_diagnostics(Vec::new());
        }
        self.lst_audit.key = Some(key);
        self.lst_audit.report = report;
        None
    }

    /// Renders a compact, non-blocking prompt bar above the `.lst` editor when duplicate
    /// registrations or missing targets are detected, asking the user whether to open the
    /// remediation dialog.
    pub(crate) fn render_lst_issue_banner(&mut self, ui: &mut Ui<'_>, path: &str) {
        if self.active_tab != 0 || !self.has_editor_text() || !is_lst_path(path) {
            return;
        }
        if self.lst_audit.dismissed_banner_path.as_deref() == Some(path) {
            return;
        }
        let Some(report) = self.lst_audit.report_for(path) else {
            return;
        };
        if !report.has_issues() {
            return;
        }
        let dup_paths = report.duplicate_paths.len();
        let missing = report.missing_entries.len();
        let dup_ids = report.duplicate_ids.len();
        let mut parts = Vec::new();
        if dup_paths > 0 {
            parts.push(format!("{dup_paths} 组重复注册"));
        }
        if missing > 0 {
            parts.push(format!("{missing} 条失效路径"));
        }
        if dup_ids > 0 {
            parts.push(format!("{dup_ids} 组重复 ID"));
        }
        let summary = format!("检测到 {}，是否弹窗处理？", parts.join(" · "));
        let t = ui.theme();
        let accent = if missing > 0 || dup_ids > 0 {
            t.danger
        } else {
            t.warning
        };
        let bar_style = Style::row()
            .w_fill()
            .px(10)
            .py(5)
            .gap(8)
            .items_center()
            .justify_between()
            .rounded(t.radius_sm)
            .border(1, accent.alpha(0.35))
            .bg(t.surface.mix(accent, 0.08));
        let mut open_sheet = false;
        let mut dismiss = false;
        ui.container(bar_style).children(|ui| {
            ui.row()
                .min_w(0)
                .w_fill()
                .items_center()
                .gap(6)
                .children(|ui| {
                    ui.icon(IconName::Warning).size(14).text_color(accent);
                    ui.text(&summary)
                        .text_sm()
                        .font_medium()
                        .truncate()
                        .w_fill();
                });
            ui.row().items_center().gap(6).children(|ui| {
                if ui.button("弹窗处理…").primary().small().clicked() {
                    open_sheet = true;
                }
                if ui.button("忽略").ghost().small().clicked() {
                    dismiss = true;
                }
            });
        });
        if open_sheet {
            let _ = self.open_lst_check_results(ui);
        } else if dismiss {
            self.lst_audit.dismissed_banner_path = Some(path.to_owned());
        }
    }

    /// Runs an immediate `.lst` audit on the active editor buffer and opens the results sheet
    /// when issues are found. Returns `Some(has_issues)` if the current file is a `.lst` file.
    pub(crate) fn open_lst_check_results(&mut self, ui: &mut Ui<'_>) -> Option<bool> {
        let path = self.session.selected_path.clone()?;
        if !is_lst_path(&path) {
            return None;
        }
        self.sync_lst_diagnostics();
        let report = self
            .lst_audit
            .report_for(&path)
            .cloned()
            .or_else(|| self.session.audit_lst_lines(self.editor.lines()))?;
        self.editor
            .set_lint_diagnostics(to_editor_diagnostics(&report));
        if !report.has_issues() {
            return Some(false);
        }
        let item_names = self.collect_lst_item_names(&report);
        let dialog = LstCheckDialog::new(
            path,
            self.editor.edit_version(),
            self.editor.is_read_only(),
            report,
            item_names,
        );
        self.dialogs.window(ui.window()).lst_check = Some(Box::new(dialog));
        ui.open_dialog(LST_CHECK_SHEET);
        Some(true)
    }

    fn collect_lst_item_names(&self, report: &LstAuditReport) -> HashMap<String, String> {
        let mut names = HashMap::new();
        let mut uncached = Vec::new();
        let mut consider = |expected_path: &str| {
            if names.contains_key(expected_path) {
                return;
            }
            if let Some(Some(name)) = self.session.file_name_cache.get(expected_path) {
                names.insert(expected_path.to_owned(), name.clone());
            } else if let Some(row) = self.media.row_icons.get(expected_path)
                && let Some(ref name) = row.name
            {
                names.insert(expected_path.to_owned(), name.clone());
            } else if uncached.len() < 64 && !uncached.iter().any(|p| p == expected_path) {
                uncached.push(expected_path.to_owned());
            }
        };
        for group in &report.duplicate_paths {
            if !group.missing_target {
                consider(&group.expected_path);
            }
        }
        for group in &report.duplicate_ids {
            for &idx in &group.entry_indices {
                consider(&report.entries[idx].expected_path);
            }
        }
        if !uncached.is_empty()
            && let Some(src_arc) = self.session.source_clone()
            && let Ok(guard) = src_arc.try_read()
        {
            for path in uncached {
                if let Some(name) = guard.script_name(&path) {
                    names.insert(path, name);
                }
            }
        }
        names
    }

    pub(crate) fn render_lst_check_sheet(&mut self, ui: &mut Ui<'_>) {
        if !ui.is_dialog_open(LST_CHECK_SHEET) {
            self.dialogs.window(ui.window()).lst_check = None;
            return;
        }
        let Some(mut state) = self.dialogs.window(ui.window()).lst_check.take() else {
            ui.close_dialog(LST_CHECK_SHEET);
            return;
        };

        let mut do_apply = false;
        let mut do_close = false;
        let mut jump_line: Option<usize> = None;

        let sheet_width = (680.0 * ui.theme().text_scale.max(1.0)).min(ui.window_size().0 - 16.0);
        ui.sheet(LST_CHECK_SHEET)
            .title("LST 注册检查结果")
            .size(sheet_width.max(1.0))
            .children(|ui| {
                let t = ui.theme();
                let read_only = state.read_only;
                let dup_groups = state.report.duplicate_paths.len();
                let dup_extra = state.report.extra_duplicate_path_count();
                let missing_cnt = state.report.missing_entries.len();
                let dup_id_cnt = state.report.duplicate_ids.len();

                ui.column().fill().gap(10).children(|ui| {
                    // Summary banner
                    ui.container(card_style(&t, false)).children(|ui| {
                        ui.flow()
                            .w_fill()
                            .justify_between()
                            .items_center()
                            .gap(8)
                            .children(|ui| {
                                ui.text(&state.path).mono().font_semibold().truncate();
                                ui.text(format_args!("共 {} 条注册", state.report.entries.len()))
                                    .text_sm()
                                    .muted();
                            });
                        ui.flow().w_fill().items_center().gap(12).children(|ui| {
                            let dup_txt = format!("重复注册物品 {dup_groups} 组（{dup_extra} 条冗余）");
                            if dup_groups > 0 {
                                ui.text(dup_txt)
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.warning);
                            } else {
                                ui.text(dup_txt).text_sm().muted();
                            }
                            let miss_txt = format!("不存在的物品 {missing_cnt} 条");
                            if missing_cnt > 0 {
                                ui.text(miss_txt)
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.danger);
                            } else {
                                ui.text(miss_txt).text_sm().muted();
                            }
                            if dup_id_cnt > 0 {
                                ui.text(format_args!("重复 ID {dup_id_cnt} 组"))
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.danger);
                            }
                        });
                        ui.text(if read_only {
                            "当前文件为只读，仅支持查看检查结果与定位跳转。"
                        } else {
                            "请勾选需要处理的条目并点击「应用处理」；也可点击「定位」跳转到对应行手动核对。处理后支持 Ctrl+Z 撤销。"
                        })
                        .w_fill()
                        .text_sm()
                        .muted();
                    });

                    // Category tabs + filter
                    let tab0 = format!("重复注册物品 ({dup_groups})");
                    let tab1 = format!("不存在的物品 ({missing_cnt})");
                    let tab2 = format!("重复 ID ({dup_id_cnt})");
                    if state.tab == 2 && dup_id_cnt == 0 {
                        state.tab = if dup_groups > 0 { 0 } else { 1 };
                    }
                    ui.flow()
                        .w_fill()
                        .justify_between()
                        .items_center()
                        .gap(8)
                        .children(|ui| {
                            ui.segmented(&mut state.tab).small().children(|g| {
                                g.item(0, tab0.as_str());
                                g.item(1, tab1.as_str());
                                if dup_id_cnt > 0 {
                                    g.item(2, tab2.as_str());
                                }
                            });
                            ui.text_input(&mut state.filter)
                                .placeholder("筛选路径、物品名或 ID…")
                                .aria_label("筛选检查结果")
                                .small()
                                .w(220);
                        });

                    let query = state.filter.trim().to_ascii_lowercase();
                    match state.tab {
                        0 => render_duplicate_paths_tab(ui, &mut state, &query, &mut jump_line),
                        1 => render_missing_entries_tab(ui, &mut state, &query, &mut jump_line),
                        _ => render_duplicate_ids_tab(ui, &mut state, &query, &mut jump_line),
                    }

                    ui.separator();

                    // Footer asking user whether to apply selected fixes
                    let remove_count = state.remove_entries.len();
                    let fix_count = state.active_fix_count();
                    let total_selected = state.total_selected();
                    let selection_summary = match (remove_count, fix_count) {
                        (0, 0) => "未勾选任何处理项".to_owned(),
                        (r, 0) => format!("已勾选：移除 {r} 条注册记录"),
                        (0, f) => format!("已勾选：修正 {f} 条多余目录前缀"),
                        (r, f) => format!("已勾选：移除 {r} 条记录，修正 {f} 条路径"),
                    };
                    ui.flow()
                        .w_fill()
                        .justify_between()
                        .items_center()
                        .gap(8)
                        .children(|ui| {
                            ui.text(selection_summary).text_sm().muted();
                            ui.row().items_center().gap(8).children(|ui| {
                                if ui.button("暂不处理").outline().clicked() {
                                    do_close = true;
                                }
                                let apply_label = if total_selected > 0 {
                                    format!("应用处理 ({total_selected})")
                                } else {
                                    "应用处理".to_owned()
                                };
                                if ui
                                    .button(apply_label)
                                    .icon(IconName::Check)
                                    .primary()
                                    .disabled(read_only || total_selected == 0)
                                    .clicked()
                                {
                                    do_apply = true;
                                }
                            });
                        });
                });
            });

        if let Some(line) = jump_line {
            ui.close_dialog(LST_CHECK_SHEET);
            if self.session.selected_path.as_deref() == Some(state.path.as_str()) {
                self.editor.goto_line(line);
                ui.request_repaint();
            }
            return;
        }

        if do_apply {
            ui.close_dialog(LST_CHECK_SHEET);
            if self.session.selected_path.as_deref() != Some(state.path.as_str())
                || self.editor.edit_version() != state.edit_version
            {
                ui.toast("文件内容已变化，请重新点击「检查」后再处理");
                return;
            }
            if self.editor.is_read_only() {
                ui.toast("当前文件为只读，无法应用处理");
                return;
            }
            let current_text = self.editor.text();
            let updated = apply_lst_fixes(
                &current_text,
                &state.report,
                &state.remove_entries,
                &state.prefix_fixes,
            );
            if updated == current_text {
                ui.toast("没有需要应用的文本改动");
                return;
            }
            let removed = state.remove_entries.len();
            let fixed = state.active_fix_count();
            let now_ms = ui.elapsed().as_millis() as u64;
            self.editor.replace_all_text(&updated, now_ms);
            self.track_editor_edits();
            self.sync_lst_diagnostics();
            let summary = match (removed, fixed) {
                (r, 0) => format!("已移除 {r} 条注册记录"),
                (0, f) => format!("已修正 {f} 条路径前缀"),
                (r, f) => format!("已移除 {r} 条记录并修正 {f} 条路径"),
            };
            ui.toast(format!("{summary}（可 Ctrl+Z 撤销，按 Ctrl+S 应用保存）"));
            ui.request_repaint();
            return;
        }

        if do_close || !ui.is_dialog_open(LST_CHECK_SHEET) {
            ui.close_dialog(LST_CHECK_SHEET);
            return;
        }

        self.dialogs.window(ui.window()).lst_check = Some(state);
    }
}

fn render_duplicate_paths_tab(
    ui: &mut Ui<'_>,
    state: &mut LstCheckDialog,
    query: &str,
    jump_line: &mut Option<usize>,
) {
    let t = ui.theme();
    let read_only = state.read_only;

    let matching_groups: Vec<usize> = state
        .report
        .duplicate_paths
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            if query.is_empty() {
                return true;
            }
            if g.expected_path.contains(query)
                || g.display_path.to_ascii_lowercase().contains(query)
                || state
                    .item_names
                    .get(&g.expected_path)
                    .is_some_and(|n| n.to_ascii_lowercase().contains(query))
            {
                return true;
            }
            g.entry_indices.iter().any(|&idx| {
                let e = &state.report.entries[idx];
                e.id.to_string().contains(query)
                    || e.comment
                        .as_deref()
                        .is_some_and(|c| c.to_ascii_lowercase().contains(query))
            })
        })
        .map(|(i, _)| i)
        .collect();

    if !read_only && !matching_groups.is_empty() {
        ui.flow().w_fill().items_center().gap(6).children(|ui| {
            if ui
                .button("保留首个，勾选其余重复项")
                .outline()
                .small()
                .clicked()
            {
                for &gi in &matching_groups {
                    let indices = &state.report.duplicate_paths[gi].entry_indices;
                    if let Some((&first, rest)) = indices.split_first() {
                        state.remove_entries.remove(&first);
                        for &idx in rest {
                            state.remove_entries.insert(idx);
                            state.prefix_fixes.remove(&idx);
                        }
                    }
                }
            }
            if ui
                .button("保留末个，勾选前面重复项")
                .outline()
                .small()
                .clicked()
            {
                for &gi in &matching_groups {
                    let indices = &state.report.duplicate_paths[gi].entry_indices;
                    if let Some((&last, rest)) = indices.split_last() {
                        state.remove_entries.remove(&last);
                        for &idx in rest {
                            state.remove_entries.insert(idx);
                            state.prefix_fixes.remove(&idx);
                        }
                    }
                }
            }
            if ui.button("清空本页勾选").ghost().small().clicked() {
                for &gi in &matching_groups {
                    for &idx in &state.report.duplicate_paths[gi].entry_indices {
                        state.remove_entries.remove(&idx);
                    }
                }
            }
        });
    }

    if matching_groups.is_empty() {
        let msg = if state.report.duplicate_paths.is_empty() {
            "未发现重复注册的物品"
        } else {
            "无匹配筛选条件的重复物品"
        };
        empty_state(ui, None, msg, None);
        return;
    }

    let mut rows = Vec::new();
    for gi in matching_groups {
        rows.push(GroupRow::Header(gi));
        for &entry_idx in &state.report.duplicate_paths[gi].entry_indices {
            rows.push(GroupRow::Entry {
                group_idx: gi,
                entry_idx,
            });
        }
    }

    let mut keep_only: Option<(usize, usize)> = None;
    ui.list(rows.len())
        .row_height(34)
        .fill()
        .show(|ui, i| match rows[i] {
            GroupRow::Header(gi) => {
                let group = &state.report.duplicate_paths[gi];
                let item_name = state.item_names.get(&group.expected_path);
                let header_style = Style::row()
                    .fill()
                    .px(8)
                    .gap(8)
                    .items_center()
                    .justify_between()
                    .rounded(t.radius_sm)
                    .bg(t.muted);
                ui.container(header_style).children(|ui| {
                    ui.row()
                        .min_w(0)
                        .w_fill()
                        .items_center()
                        .gap(6)
                        .children(|ui| {
                            ui.text(&group.display_path)
                                .text_sm()
                                .mono()
                                .font_semibold()
                                .truncate()
                                .tooltip(&group.expected_path);
                            if let Some(name) = item_name {
                                ui.text(format_args!("— {name}"))
                                    .text_sm()
                                    .muted()
                                    .truncate();
                            }
                        });
                    ui.row().items_center().gap(6).children(|ui| {
                        ui.text(format_args!("{} 条注册", group.entry_indices.len()))
                            .text_sm()
                            .font_medium()
                            .text_color(t.warning);
                        if group.missing_target {
                            ui.text("文件缺失")
                                .text_sm()
                                .font_medium()
                                .text_color(t.danger);
                        }
                    });
                });
            }
            GroupRow::Entry {
                group_idx,
                entry_idx,
            } => {
                let entry = &state.report.entries[entry_idx];
                let mut checked = state.remove_entries.contains(&entry_idx);
                let group_indices = &state.report.duplicate_paths[group_idx].entry_indices;
                let already_only_kept = !checked
                    && group_indices
                        .iter()
                        .all(|&idx| idx == entry_idx || state.remove_entries.contains(&idx));
                let row_style = Style::row()
                    .fill()
                    .px(12)
                    .gap(8)
                    .items_center()
                    .justify_between();
                ui.key(("dup-entry", entry_idx), |ui| {
                    ui.container(row_style).children(|ui| {
                        ui.row()
                            .min_w(0)
                            .w_fill()
                            .items_center()
                            .gap(8)
                            .children(|ui| {
                                if !read_only {
                                    ui.checkbox(&mut checked, "");
                                }
                                ui.text(entry.line_label()).text_sm().mono().muted().w(48);
                                ui.text(format_args!("ID {}", entry.id))
                                    .text_sm()
                                    .mono()
                                    .font_semibold();
                                if checked {
                                    ui.text("将移除")
                                        .text_sm()
                                        .font_medium()
                                        .text_color(t.danger);
                                } else {
                                    ui.text("保留").text_sm().text_color(t.success);
                                }
                                if let Some(ref cmt) = entry.comment {
                                    ui.text(cmt).text_sm().muted().truncate().w_fill();
                                } else if entry.raw_path
                                    != state.report.duplicate_paths[group_idx].display_path
                                {
                                    ui.text(&entry.raw_path)
                                        .text_sm()
                                        .mono()
                                        .muted()
                                        .truncate()
                                        .w_fill();
                                }
                            });
                        ui.row().items_center().gap(4).children(|ui| {
                            if !read_only
                                && !already_only_kept
                                && ui
                                    .button("仅保留此项")
                                    .ghost()
                                    .small()
                                    .tooltip("保留此 ID，勾选同组其余重复项移除")
                                    .clicked()
                            {
                                keep_only = Some((group_idx, entry_idx));
                            }
                            if ui
                                .button("定位")
                                .ghost()
                                .small()
                                .tooltip("跳转到编辑器中的对应行")
                                .clicked()
                            {
                                *jump_line = Some(entry.path_line);
                            }
                        });
                    });
                });
                if !read_only {
                    if checked {
                        state.remove_entries.insert(entry_idx);
                        state.prefix_fixes.remove(&entry_idx);
                    } else {
                        state.remove_entries.remove(&entry_idx);
                    }
                }
            }
        });

    if let Some((gi, keep_idx)) = keep_only {
        for &idx in &state.report.duplicate_paths[gi].entry_indices {
            if idx == keep_idx {
                state.remove_entries.remove(&idx);
            } else {
                state.remove_entries.insert(idx);
                state.prefix_fixes.remove(&idx);
            }
        }
    }
}

fn render_missing_entries_tab(
    ui: &mut Ui<'_>,
    state: &mut LstCheckDialog,
    query: &str,
    jump_line: &mut Option<usize>,
) {
    let t = ui.theme();
    let read_only = state.read_only;

    let matching: Vec<usize> = state
        .report
        .missing_entries
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            if query.is_empty() {
                return true;
            }
            let e = &state.report.entries[m.entry_index];
            m.expected_path.contains(query)
                || e.raw_path.to_ascii_lowercase().contains(query)
                || e.id.to_string().contains(query)
                || e.comment
                    .as_deref()
                    .is_some_and(|c| c.to_ascii_lowercase().contains(query))
        })
        .map(|(i, _)| i)
        .collect();

    let fixable_count = matching
        .iter()
        .filter(|&&mi| {
            state.report.missing_entries[mi]
                .duplicate_prefix_fix
                .is_some()
        })
        .count();

    if !read_only && !matching.is_empty() {
        ui.flow().w_fill().items_center().gap(6).children(|ui| {
            if ui.button("全选移除缺失项").outline().small().clicked() {
                for &mi in &matching {
                    let idx = state.report.missing_entries[mi].entry_index;
                    state.remove_entries.insert(idx);
                    state.prefix_fixes.remove(&idx);
                }
            }
            if fixable_count > 0
                && ui
                    .button(format!("一键修正多余前缀 ({fixable_count})"))
                    .outline()
                    .small()
                    .clicked()
            {
                for &mi in &matching {
                    let m = &state.report.missing_entries[mi];
                    if m.duplicate_prefix_fix.is_some() {
                        state.remove_entries.remove(&m.entry_index);
                        state.prefix_fixes.insert(m.entry_index);
                    }
                }
            }
            if ui.button("清空本页勾选").ghost().small().clicked() {
                for &mi in &matching {
                    let idx = state.report.missing_entries[mi].entry_index;
                    state.remove_entries.remove(&idx);
                    state.prefix_fixes.remove(&idx);
                }
            }
        });
    }

    if matching.is_empty() {
        let msg = if state.report.missing_entries.is_empty() {
            "所有注册物品在 PVF 中均存在"
        } else {
            "无匹配筛选条件的缺失物品"
        };
        empty_state(ui, None, msg, None);
        return;
    }

    ui.list(matching.len()).row_height(50).fill().show(|ui, i| {
        let m = &state.report.missing_entries[matching[i]];
        let entry_idx = m.entry_index;
        let entry = &state.report.entries[entry_idx];
        let mut remove_checked = state.remove_entries.contains(&entry_idx);
        let mut fix_checked = !remove_checked && state.prefix_fixes.contains(&entry_idx);
        let has_fix = m.duplicate_prefix_fix.is_some();

        let card = Style::column()
            .fill()
            .px(8)
            .py(4)
            .gap(2)
            .rounded(t.radius_sm)
            .border(
                1,
                if fix_checked {
                    t.accent.alpha(0.55)
                } else if remove_checked {
                    t.danger.alpha(0.55)
                } else {
                    t.border
                },
            )
            .bg(t.surface);
        ui.key(("missing-entry", entry_idx), |ui| {
            ui.container(card).children(|ui| {
                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .gap(6)
                    .children(|ui| {
                        ui.row()
                            .min_w(0)
                            .w_fill()
                            .items_center()
                            .gap(8)
                            .children(|ui| {
                                if !read_only {
                                    ui.checkbox(&mut remove_checked, "");
                                }
                                ui.text(entry.line_label()).text_sm().mono().muted().w(48);
                                ui.text(format_args!("ID {}", entry.id))
                                    .text_sm()
                                    .mono()
                                    .font_semibold();
                                ui.text(format_args!("`{}`", entry.raw_path))
                                    .text_sm()
                                    .mono()
                                    .truncate()
                                    .w_fill();
                            });
                        ui.row().items_center().gap(4).children(|ui| {
                            if remove_checked {
                                ui.text("将移除")
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.danger);
                            } else if fix_checked {
                                ui.text("将修正")
                                    .text_sm()
                                    .font_medium()
                                    .text_color(t.accent);
                            }
                            if !read_only && has_fix {
                                let btn = ui.button("修正前缀").small();
                                let btn = if fix_checked {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                };
                                if btn.clicked() {
                                    fix_checked = !fix_checked;
                                    if fix_checked {
                                        remove_checked = false;
                                    }
                                }
                            }
                            if ui
                                .button("定位")
                                .ghost()
                                .small()
                                .tooltip("跳转到编辑器中的对应行")
                                .clicked()
                            {
                                *jump_line = Some(entry.path_line);
                            }
                        });
                    });
                let detail = if let Some(ref fix) = m.duplicate_prefix_fix {
                    format!(
                        "目标 {} 不存在（多余目录前缀，建议改为 `{fix}`）",
                        m.expected_path
                    )
                } else if let Some(ref dir) = m.missing_dir {
                    format!(
                        "不存在的注册信息：PVF 中不存在目录 {dir} 及文件 {}",
                        m.expected_path
                    )
                } else {
                    format!("不存在的注册信息：PVF 中未找到文件 {}", m.expected_path)
                };
                let color = if m.duplicate_prefix_fix.is_some() {
                    t.warning
                } else {
                    t.danger
                };
                ui.text(detail)
                    .text_sm()
                    .text_color(color)
                    .truncate()
                    .w_fill();
            });
        });

        if !read_only {
            if remove_checked {
                state.remove_entries.insert(entry_idx);
                state.prefix_fixes.remove(&entry_idx);
            } else {
                state.remove_entries.remove(&entry_idx);
                if fix_checked {
                    state.prefix_fixes.insert(entry_idx);
                } else {
                    state.prefix_fixes.remove(&entry_idx);
                }
            }
        }
    });
}

fn render_duplicate_ids_tab(
    ui: &mut Ui<'_>,
    state: &mut LstCheckDialog,
    query: &str,
    jump_line: &mut Option<usize>,
) {
    let t = ui.theme();
    let read_only = state.read_only;

    let matching_groups: Vec<usize> = state
        .report
        .duplicate_ids
        .iter()
        .enumerate()
        .filter(|(_, g)| {
            if query.is_empty() {
                return true;
            }
            if g.id.to_string().contains(query) {
                return true;
            }
            g.entry_indices.iter().any(|&idx| {
                let e = &state.report.entries[idx];
                e.expected_path.contains(query)
                    || e.raw_path.to_ascii_lowercase().contains(query)
                    || state
                        .item_names
                        .get(&e.expected_path)
                        .is_some_and(|n| n.to_ascii_lowercase().contains(query))
                    || e.comment
                        .as_deref()
                        .is_some_and(|c| c.to_ascii_lowercase().contains(query))
            })
        })
        .map(|(i, _)| i)
        .collect();

    if !read_only && !matching_groups.is_empty() {
        ui.flow().w_fill().items_center().gap(6).children(|ui| {
            if ui.button("保留首个").outline().small().clicked() {
                for &gi in &matching_groups {
                    let indices = &state.report.duplicate_ids[gi].entry_indices;
                    if let Some((&first, rest)) = indices.split_first() {
                        state.remove_entries.remove(&first);
                        for &idx in rest {
                            state.remove_entries.insert(idx);
                            state.prefix_fixes.remove(&idx);
                        }
                    }
                }
            }
            if ui.button("保留末个").outline().small().clicked() {
                for &gi in &matching_groups {
                    let indices = &state.report.duplicate_ids[gi].entry_indices;
                    if let Some((&last, rest)) = indices.split_last() {
                        state.remove_entries.remove(&last);
                        for &idx in rest {
                            state.remove_entries.insert(idx);
                            state.prefix_fixes.remove(&idx);
                        }
                    }
                }
            }
            if ui.button("清空本页勾选").ghost().small().clicked() {
                for &gi in &matching_groups {
                    for &idx in &state.report.duplicate_ids[gi].entry_indices {
                        state.remove_entries.remove(&idx);
                    }
                }
            }
        });
    }

    if matching_groups.is_empty() {
        empty_state(ui, None, "未发现重复 ID", None);
        return;
    }

    let mut rows = Vec::new();
    for gi in matching_groups {
        rows.push(GroupRow::Header(gi));
        for &entry_idx in &state.report.duplicate_ids[gi].entry_indices {
            rows.push(GroupRow::Entry {
                group_idx: gi,
                entry_idx,
            });
        }
    }

    let mut keep_only: Option<(usize, usize)> = None;
    ui.list(rows.len())
        .row_height(34)
        .fill()
        .show(|ui, i| match rows[i] {
            GroupRow::Header(gi) => {
                let group = &state.report.duplicate_ids[gi];
                let header_style = Style::row()
                    .fill()
                    .px(8)
                    .gap(8)
                    .items_center()
                    .justify_between()
                    .rounded(t.radius_sm)
                    .bg(t.muted);
                ui.container(header_style).children(|ui| {
                    ui.text(format_args!("ID {}", group.id))
                        .text_sm()
                        .mono()
                        .font_semibold();
                    ui.text(format_args!("重复出现 {} 次", group.entry_indices.len()))
                        .text_sm()
                        .font_medium()
                        .text_color(t.danger);
                });
            }
            GroupRow::Entry {
                group_idx,
                entry_idx,
            } => {
                let entry = &state.report.entries[entry_idx];
                let mut checked = state.remove_entries.contains(&entry_idx);
                let group_indices = &state.report.duplicate_ids[group_idx].entry_indices;
                let already_only_kept = !checked
                    && group_indices
                        .iter()
                        .all(|&idx| idx == entry_idx || state.remove_entries.contains(&idx));
                let row_style = Style::row()
                    .fill()
                    .px(12)
                    .gap(8)
                    .items_center()
                    .justify_between();
                ui.key(("dup-id-entry", entry_idx), |ui| {
                    ui.container(row_style).children(|ui| {
                        ui.row()
                            .min_w(0)
                            .w_fill()
                            .items_center()
                            .gap(8)
                            .children(|ui| {
                                if !read_only {
                                    ui.checkbox(&mut checked, "");
                                }
                                ui.text(entry.line_label()).text_sm().mono().muted().w(48);
                                ui.text(format_args!("`{}`", entry.raw_path))
                                    .text_sm()
                                    .mono()
                                    .truncate();
                                if let Some(name) = state.item_names.get(&entry.expected_path) {
                                    ui.text(format_args!("— {name}"))
                                        .text_sm()
                                        .muted()
                                        .truncate()
                                        .w_fill();
                                } else if let Some(ref cmt) = entry.comment {
                                    ui.text(cmt).text_sm().muted().truncate().w_fill();
                                } else {
                                    ui.spacer();
                                }
                                if checked {
                                    ui.text("将移除")
                                        .text_sm()
                                        .font_medium()
                                        .text_color(t.danger);
                                } else {
                                    ui.text("保留").text_sm().text_color(t.success);
                                }
                            });
                        ui.row().items_center().gap(4).children(|ui| {
                            if !read_only
                                && !already_only_kept
                                && ui.button("仅保留此项").ghost().small().clicked()
                            {
                                keep_only = Some((group_idx, entry_idx));
                            }
                            if ui.button("定位").ghost().small().clicked() {
                                *jump_line = Some(entry.path_line);
                            }
                        });
                    });
                });
                if !read_only {
                    if checked {
                        state.remove_entries.insert(entry_idx);
                        state.prefix_fixes.remove(&entry_idx);
                    } else {
                        state.remove_entries.remove(&entry_idx);
                    }
                }
            }
        });

    if let Some((gi, keep_idx)) = keep_only {
        for &idx in &state.report.duplicate_ids[gi].entry_indices {
            if idx == keep_idx {
                state.remove_entries.remove(&idx);
            } else {
                state.remove_entries.insert(idx);
                state.prefix_fixes.remove(&idx);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use cpui::{Context, Offscreen, Theme};

    use super::LST_CHECK_SHEET;
    use crate::core::archive::{
        DecompileMode, Source,
        classic::{ClassicPack, compiler::compile, tables::StringTable},
        crypto::CLASSIC_XOR_KEY,
    };
    use crate::core::text::TextEncoding;
    use crate::service::UserPrefs;
    use crate::ui::shell::AradForgeApp;

    fn control_bounds(ctx: &Context, label: &str) -> Option<cpui::accesskit::Rect> {
        ctx.accessibility().nodes.iter().find_map(|(_, node)| {
            (node.label() == Some(label) || node.value() == Some(label))
                .then(|| node.bounds())
                .flatten()
        })
    }

    fn click_label(ctx: &mut Context, target: &mut Offscreen, app: &mut AradForgeApp, label: &str) {
        let bounds =
            control_bounds(ctx, label).unwrap_or_else(|| panic!("missing control: {label}"));
        ctx.input.pointer = Some((
            ((bounds.x0 + bounds.x1) * 0.5) as f32,
            ((bounds.y0 + bounds.y1) * 0.5) as f32,
        ));
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(target, app);
        ctx.input.pressed = false;
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(target, app);
        ctx.input.released = false;
        ctx.frame(target, app);
    }

    fn setup_app(files: &[(&str, &[u8])]) -> (AradForgeApp, Context, Offscreen) {
        let mut app = AradForgeApp::with_prefs(UserPrefs {
            show_left: false,
            show_right: false,
            ..Default::default()
        });
        app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
            b"lst-test".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            files,
        )));
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(1080.0, 680.0, 1.0).unwrap();
        ctx.frame(&mut target, &mut app);
        ctx.set_theme(Theme {
            motion: 0.0,
            ..app.current_cpui_theme()
        });
        (app, ctx, target)
    }

    #[test]
    fn plain_text_lst_highlights_issues_and_handles_duplicate_removal_with_undo() {
        let lst = "\
// 소모품 스크립트 리스트 파일 //
1\t`coin.stk`\t\t// 코인
11\t`cash/package_vacation.stk`\t//방학엔 파이터
12\t`cash/package_vacation.stk`
13\t`AAA/BBB.stk`
//12 // 무술선파이터
";
        let (mut app, mut ctx, mut target) = setup_app(&[
            ("stackable/coin.stk", b"[name]\n\t`Coin`\n"),
            (
                "stackable/cash/package_vacation.stk",
                b"[name]\n\t`Vacation Package`\n",
            ),
            ("stackable/stackable.lst", lst.as_bytes()),
        ]);

        app.select_file("stackable/stackable.lst");
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        let report = app
            .lst_audit
            .report_for("stackable/stackable.lst")
            .expect("live .lst audit cached");
        assert_eq!(report.duplicate_paths.len(), 1);
        assert_eq!(report.missing_entries.len(), 1);
        assert!(control_bounds(&ctx, "重复 1 · 缺失 1").is_some());

        // Trigger self-check via the "检查" button -> opens interactive results sheet.
        click_label(&mut ctx, &mut target, &mut app, "检查");
        assert!(
            app.dialogs.window(cpui::Window::MAIN).lst_check.is_some(),
            "lst-check dialog state should be open"
        );
        assert!(control_bounds(&ctx, "重复注册物品 (1)").is_some());
        assert!(control_bounds(&ctx, "不存在的物品 (1)").is_some());
        assert!(control_bounds(&ctx, "应用处理 (1)").is_some());

        // Confirm default duplicate removal (removes ID 12, keeps ID 11 and ID 13).
        click_label(&mut ctx, &mut target, &mut app, "应用处理 (1)");
        assert!(app.dialogs.window(cpui::Window::MAIN).lst_check.is_none());
        let after = app.editor.text();
        assert!(!after.contains("12\t`cash/package_vacation.stk`"));
        assert!(after.contains("11\t`cash/package_vacation.stk`\t//방학엔 파이터"));
        assert!(after.contains("13\t`AAA/BBB.stk`"));
        assert!(after.contains("//12 // 무술선파이터"));
        assert!(app.editor.is_dirty());

        let updated_report = app
            .lst_audit
            .report_for("stackable/stackable.lst")
            .expect("live audit updated immediately");
        assert!(updated_report.duplicate_paths.is_empty());
        assert_eq!(updated_report.missing_entries.len(), 1);
        assert!(control_bounds(&ctx, "缺失 1").is_some());

        // Undo reverts the duplicate removal completely.
        assert!(app.editor.undo());
        assert_eq!(app.editor.text(), lst);
        assert!(!app.editor.is_dirty());
    }

    #[test]
    fn binary_structured_lst_removes_both_lines_and_recompiles_cleanly() {
        let mut st = StringTable::new(TextEncoding::UTF8);
        let compiled_lst = compile(
            &mut st,
            "#PVF_File\n11\t`cash/package_vacation.stk`\n12\t`cash/package_vacation.stk`\n13\t`AAA/BBB.stk`\n",
        )
        .unwrap();
        let st_bytes = st.create_string_table();

        let (mut app, mut ctx, mut target) = setup_app(&[
            ("stringtable.bin", &st_bytes),
            ("stackable/cash/package_vacation.stk", b"[name]\n\t`Pack`\n"),
            ("stackable/stackable.lst", &compiled_lst),
        ]);
        app.session.decompile_mode = DecompileMode::Structured;
        app.select_file("stackable/stackable.lst");
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        assert!(
            app.editor
                .text()
                .contains("\n12\n`cash/package_vacation.stk`")
        );
        click_label(&mut ctx, &mut target, &mut app, "检查");
        click_label(&mut ctx, &mut target, &mut app, "应用处理 (1)");

        let edited = app.editor.text();
        assert!(!edited.contains("\n12\n"));
        assert!(edited.contains("\n11\n`cash/package_vacation.stk`"));
        assert!(edited.contains("\n13\n`AAA/BBB.stk`"));

        // Recompiling back to Classic binary must succeed without orphan tokens.
        click_label(&mut ctx, &mut target, &mut app, "应用");
        assert!(app.session.compile_errors.is_empty());
        assert!(!app.editor.is_dirty());
        assert_eq!(app.session.history.cursor, 1);
    }

    #[test]
    fn missing_tab_fixes_duplicated_directory_prefix_and_clean_lst_skips_sheet() {
        let (mut app, mut ctx, mut target) = setup_app(&[
            ("stackable/coin.stk", b"[name]\n\t`Coin`\n"),
            (
                "stackable/stackable.lst",
                b"1\t`stackable/coin.stk`\t// dup prefix\n",
            ),
        ]);
        app.select_file("stackable/stackable.lst");
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        click_label(&mut ctx, &mut target, &mut app, "检查");
        assert!(app.dialogs.window(cpui::Window::MAIN).lst_check.is_some());
        click_label(&mut ctx, &mut target, &mut app, "一键修正多余前缀 (1)");
        click_label(&mut ctx, &mut target, &mut app, "应用处理 (1)");

        assert_eq!(app.editor.text(), "1\t`coin.stk`\t// dup prefix\n");
        let clean = app
            .lst_audit
            .report_for("stackable/stackable.lst")
            .expect("audit present");
        assert!(!clean.has_issues());

        // Clicking "检查" on a clean .lst should not open the sheet.
        click_label(&mut ctx, &mut target, &mut app, "检查");
        assert!(app.dialogs.window(cpui::Window::MAIN).lst_check.is_none());
        let _ = LST_CHECK_SHEET;
    }

    #[test]
    fn lst_issue_prompt_banner_opens_sheet_and_can_be_dismissed() {
        let (mut app, mut ctx, mut target) = setup_app(&[
            ("stackable/a.stk", b"[name]\n\t`A`\n"),
            (
                "stackable/stackable.lst",
                b"1\t`a.stk`\n2\t`a.stk`\n3\t`missing.stk`\n",
            ),
        ]);
        app.select_file("stackable/stackable.lst");
        ctx.frame(&mut target, &mut app);
        ctx.frame(&mut target, &mut app);

        assert!(control_bounds(&ctx, "弹窗处理…").is_some());
        click_label(&mut ctx, &mut target, &mut app, "弹窗处理…");
        assert!(app.dialogs.window(cpui::Window::MAIN).lst_check.is_some());

        // Closing and dismissing hides the banner for this file.
        app.dialogs.window(cpui::Window::MAIN).lst_check = None;
        ctx.frame(&mut target, &mut app);
        click_label(&mut ctx, &mut target, &mut app, "忽略");
        assert_eq!(
            app.lst_audit.dismissed_banner_path.as_deref(),
            Some("stackable/stackable.lst")
        );
        assert!(control_bounds(&ctx, "弹窗处理…").is_none());
    }
}

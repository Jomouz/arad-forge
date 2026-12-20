// SPDX-License-Identifier: GPL-3.0-only
//! Read-only comparison sheet. The baseline is always on the minus side.

mod archive;
pub(crate) mod lines;
#[cfg(test)]
mod tests;
mod worker;

use crate::{
    core::archive::{Source, crypto::normalize_archive_path},
    service::WorkspaceSession,
    ui::{shell::AradForgeApp, widgets::CodeEditor},
};
use archive::{Kind, Report};
use cpui::{FileDialog, FileDialogOutcome, Style, Ui};
use lines::Diff;
use std::{
    path::PathBuf,
    sync::{Arc, RwLock, Weak, atomic::Ordering},
    time::{Duration, Instant},
};
use worker::{Format, Output, Reference, Request, Worker};

const SHEET: &str = "pvf-compare";
const PICKER: &str = "pvf-compare-reference";

#[derive(Default)]
pub(crate) struct CompareState {
    worker: Option<Worker>,
    owner: Weak<RwLock<Source>>,
    revision: u64,
    format: Option<Format>,
    document: Option<Document>,
    picking: bool,
    single: bool,
    entry: String,
    baseline: String,
    report: Option<Report>,
    filter: Filter,
    selected: Option<String>,
    diff: Option<Diff>,
    hunk: usize,
    jump: bool,
    message: String,
}

struct Document {
    path: String,
    selection: u64,
    version: u64,
    draft: bool,
}

impl Document {
    fn capture(session: &WorkspaceSession, editor: &CodeEditor) -> Option<Self> {
        Some(Self {
            path: session.selected_path.clone()?,
            selection: session.media_revision,
            version: editor.edit_version(),
            draft: editor.is_dirty(),
        })
    }

    fn matches(&self, session: &WorkspaceSession, editor: &CodeEditor) -> bool {
        // Reloading can retain the editor; marking it saved switches the input
        // from draft to applied bytes without changing the edit version.
        session.selected_path.as_ref() == Some(&self.path)
            && self.selection == session.media_revision
            && self.version == editor.edit_version()
            && self.draft == editor.is_dirty()
    }
}

fn bounded_draft(editor: &CodeEditor) -> Option<String> {
    let rows = editor.lines();
    // Bound the copy before joining, then charge the actual mixed line endings.
    if rows.len() > lines::MAX_LINES + 1
        || rows.iter().map(String::len).sum::<usize>() > lines::MAX_TEXT
    {
        return None;
    }
    let text = editor.text();
    (text.len() <= lines::MAX_TEXT).then_some(text)
}

#[derive(Default)]
struct Filter {
    input: String,
    query: String,
    kind: usize,
    checked: usize,
    hits: Vec<usize>,
    reset_scroll: bool,
}

impl Filter {
    fn update(&mut self, report: &Report, kind: usize) {
        let query = normalize_archive_path(self.input.trim());
        if query != self.query || kind != self.kind {
            self.kind = kind;
            self.query = query;
            self.checked = 0;
            self.hits.clear();
            self.reset_scroll = true;
        }
        // Incremental filtering also bounds work on a frame with a very broad
        // query. No walking the directory again and no per-row string cloning.
        let start = Instant::now();
        while self.checked < report.len() {
            let i = self.checked;
            let (path, change) = report.row(i);
            if (kind == 0 || kind == change as usize + 1) && path.contains(&self.query) {
                self.hits.push(i);
            }
            self.checked += 1;
            if self.checked.is_multiple_of(128) && start.elapsed() >= Duration::from_millis(1) {
                break;
            }
        }
    }
}

impl AradForgeApp {
    pub(crate) fn open_compare(&mut self, ui: &mut Ui<'_>) {
        let Some(source) = self.session.source.as_ref() else {
            ui.toast("请先打开 PVF 封包");
            return;
        };
        if source
            .try_read()
            .is_ok_and(|s| matches!(*s, Source::Npk(_)))
        {
            ui.toast("差异对比仅支持 PVF 封包");
            return;
        }
        self.compare.clear();
        self.compare.owner = Arc::downgrade(source);
        self.compare.single = false;
        self.compare.entry.clear();
        ui.open_dialog(SHEET);
    }

    pub(crate) fn render_compare(&mut self, ui: &mut Ui<'_>) {
        let state = &mut self.compare;
        if !ui.is_dialog_open(SHEET) {
            if state.format.is_some() {
                state.close();
            }
            return;
        }
        if !self
            .session
            .source
            .as_ref()
            .is_some_and(|src| std::ptr::eq(Arc::as_ptr(src), state.owner.as_ptr()))
        {
            state.close();
            ui.close_dialog(SHEET);
            return;
        }
        state.render(
            ui,
            &self.session,
            &self.editor,
            self.document_groups.has_unapplied(),
            self.dialogs.window(ui.window()),
        );
        if !ui.is_dialog_open(SHEET) {
            state.close();
        }
    }
}

impl CompareState {
    fn clear(&mut self) {
        if let Some(worker) = &mut self.worker {
            worker.cancel(true);
        }
        self.report = None;
        self.diff = None;
        self.selected = None;
        self.picking = false;
        self.document = None;
        self.baseline.clear();
        self.message.clear();
        self.filter = Filter::default();
    }
    fn close(&mut self) {
        self.clear();
        self.owner = Weak::new();
        self.format = None;
    }
    fn start(&mut self, request: Request) {
        self.diff = None;
        self.message.clear();
        self.jump = true;
        self.hunk = 0;
        if self.worker.is_none() {
            match Worker::new() {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    self.message = error;
                    return;
                }
            }
        }
        if let (Some(source), Some(format), Some(worker)) =
            (self.owner.upgrade(), self.format, &mut self.worker)
        {
            worker.start(source, format, request);
        }
    }
    fn compare_file(
        &mut self,
        session: &WorkspaceSession,
        editor: &CodeEditor,
        reference: Reference,
    ) {
        let Some(document) = Document::capture(session, editor) else {
            return;
        };
        self.clear();
        let draft = if document.draft {
            let Some(text) = bounded_draft(editor) else {
                self.message = "当前草稿过长，未生成行差异".into();
                return;
            };
            Some(text)
        } else {
            None
        };
        self.baseline = match &reference {
            Reference::Original => "磁盘原稿".into(),
            Reference::External(file) => file.display().to_string(),
            Reference::Entry(other) => other.clone(),
        };
        let path = document.path.clone();
        self.selected = Some(path.clone());
        self.document = Some(document);
        self.start(Request::File {
            path,
            reference,
            draft,
        });
    }
    fn scan(&mut self, file: Option<PathBuf>) {
        self.clear();
        self.baseline = file
            .as_ref()
            .map_or_else(|| "磁盘原稿".into(), |p| p.display().to_string());
        self.start(Request::Scan(file));
    }
    fn pick(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        editor: &CodeEditor,
        dialogs: &mut crate::ui::shell::WindowDialogs,
    ) {
        let dialog = if self.single {
            FileDialog::open_file().title("选择基准文本或导出的脚本")
        } else {
            FileDialog::open_file()
                .title("选择基准封包")
                .filter("PVF 封包", &["pvf"])
                .filter("所有文件", &["*"])
        };
        if dialogs.pick(ui, dialog, super::dialogs::NativePicker::View(PICKER)) {
            self.picking = true;
            if self.single {
                self.document = Document::capture(session, editor);
            }
        }
    }

    fn render(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        editor: &CodeEditor,
        other_drafts: bool,
        dialogs: &mut crate::ui::shell::WindowDialogs,
    ) {
        let format = Format {
            encoding: session.encoding_choice(),
            mode: session.decompile_mode,
            links: session.auto_links,
        };
        let revision = session.history.revision();
        if self
            .format
            .is_some_and(|f| f != format || self.revision != revision)
            || self
                .document
                .as_ref()
                .is_some_and(|doc| !doc.matches(session, editor))
        {
            self.clear();
            self.message = "会话或显示方式已变化，请重新对比".into();
        }
        self.format = Some(format);
        self.revision = revision;
        if self.picking
            && let Some(outcome) = dialogs.view_outcome(ui, PICKER)
        {
            self.picking = false;
            match outcome {
                FileDialogOutcome::Chosen([path]) if self.single => {
                    self.compare_file(session, editor, Reference::External(path.clone()))
                }
                FileDialogOutcome::Chosen([path]) => self.scan(Some(path.clone())),
                FileDialogOutcome::Unavailable => {
                    ui.toast("无法打开文件选择器");
                }
                _ => {}
            }
        }
        if let Some(reply) = self.worker.as_mut().and_then(Worker::poll) {
            match reply {
                Ok(Output::List(report)) => {
                    self.report = Some(report);
                    self.filter.reset_scroll = true;
                }
                Ok(Output::Lines(diff)) => self.diff = Some(diff),
                Err(error) => self.message = error,
            }
        }
        if let (Some(report), Some(source)) = (&self.report, &session.source)
            && report.table_finalized(source)
        {
            self.clear();
            self.message = "字符串表已在保存时更新，请重新对比".into();
        }
        let width = (ui.window_size().0 - 12.).clamp(1., 1240. * ui.theme().text_scale.max(1.));
        ui.sheet(SHEET)
            .title("PVF 差异对比")
            .size(width)
            .children(|ui| {
                let t = ui.theme();
                let active = session.selected_path.as_deref();
                let mut single = self.single;
                ui.flow().w_fill().gap(8).items_center().children(|ui| {
                    ui.segmented(&mut single).small().children(|g| {
                        g.item(false, "封包对比");
                        g.item(true, "当前文件");
                    });
                    if single != self.single {
                        self.clear();
                        self.single = single;
                    }
                    let disabled = self.single && active.is_none();
                    if ui
                        .button(if self.single {
                            "选择文本…"
                        } else {
                            "选择基准包…"
                        })
                        .small()
                        .primary()
                        .disabled(disabled)
                        .clicked()
                    {
                        self.pick(ui, session, editor, dialogs);
                    }
                    if ui
                        .button("对比磁盘原稿")
                        .small()
                        .disabled(disabled)
                        .clicked()
                    {
                        if self.single {
                            self.compare_file(session, editor, Reference::Original);
                        } else {
                            self.scan(None);
                        }
                    }
                    if self.worker.as_ref().and_then(Worker::progress).is_some()
                        && ui.button("取消对比").small().clicked()
                    {
                        self.worker.as_mut().unwrap().cancel(self.report.is_none());
                        self.message = "已取消对比".into();
                    }
                    if ui.button("关闭").small().ghost().clicked() {
                        ui.close_dialog(SHEET);
                    }
                });
                if self.single {
                    if active.is_none() {
                        ui.text("请先在编辑器中打开要对比的脚本或文本。").muted();
                        return;
                    }
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        let submit = ui
                            .text_input(&mut self.entry)
                            .w_fill()
                            .placeholder("或输入当前包内另一条路径")
                            .aria_label("基准文件路径")
                            .submitted();
                        let other = self.entry.trim();
                        if (ui
                            .button("对比包内文件")
                            .small()
                            .disabled(other.is_empty())
                            .clicked()
                            || submit)
                            && !other.is_empty()
                        {
                            self.compare_file(
                                session,
                                editor,
                                Reference::Entry(normalize_archive_path(other)),
                            );
                        }
                    });
                }
                let target = if self.single {
                    active.unwrap_or_default()
                } else {
                    "当前会话（按条目字节）"
                };
                let suffix = if self.single && editor.is_dirty() {
                    " · 含当前草稿"
                } else if !self.single && (editor.is_dirty() || other_drafts) {
                    " · 不含未应用草稿"
                } else {
                    ""
                };
                let base = if self.baseline.is_empty() {
                    "基准"
                } else {
                    &self.baseline
                };
                let title = format!("− {base}  →  + {target}{suffix}");
                ui.text(&title)
                    .w_fill()
                    .text_sm()
                    .truncate()
                    .tooltip(&title);
                if let Some(p) = self.worker.as_ref().and_then(Worker::progress) {
                    let total = p.total.load(Ordering::Relaxed);
                    let status = if total > 0 {
                        format!("正在核对条目  {} / {total}", p.done.load(Ordering::Relaxed))
                    } else if self.selected.is_some() {
                        "正在读取并对比文件…".into()
                    } else {
                        "正在打开基准包…".into()
                    };
                    ui.text(status).text_sm().muted();
                }
                if !self.message.is_empty() {
                    ui.text(&self.message)
                        .text_color(t.warning)
                        .text_sm()
                        .w_fill()
                        .truncate()
                        .tooltip(&self.message);
                }
                if let Some(report) = &self.report {
                    if report.len() == 0 && report.omitted == 0 {
                        ui.text("没有条目差异").muted();
                        return;
                    }
                    let mut kind = self.filter.kind;
                    ui.flow().w_fill().gap(6).items_center().children(|ui| {
                        ui.segmented(&mut kind).small().children(|g| {
                            g.item(0, format!("全部 {}", report.len()));
                            for k in Kind::ALL {
                                let n = report.counts[k as usize];
                                if k != Kind::Unverified || n > 0 {
                                    g.item(k as usize + 1, format!("{} {n}", k.label()));
                                }
                            }
                        });
                        ui.text_input(&mut self.filter.input)
                            .w(210)
                            .placeholder("筛选路径或扩展名")
                            .aria_label("筛选差异路径");
                    });
                    if report.omitted > 0 {
                        ui.text(format!(
                            "已达路径或列表上限，另有 {} 条未列出",
                            report.omitted
                        ))
                        .text_sm()
                        .text_color(t.warning);
                    }
                    if report.counts[Kind::Unverified as usize] > 0 {
                        ui.text(
                            "未核验：同大小条目或 NKPI 分组超过 16 MiB、读取不完整，或字符串表待保存时生成。",
                        )
                        .text_sm()
                        .text_color(t.warning);
                    }
                    self.filter.update(report, kind);
                    if self.filter.checked < report.len() {
                        ui.request_repaint();
                    }
                    let mut pick = None;
                    ui.grid_cols(2)
                        .col_weights(&[1.0, 2.0])
                        .row_weights(&[1.0])
                        .fill()
                        .gap(10)
                        .children(|ui| {
                            ui.column().fill().min_h(0).gap(6).children(|ui| {
                                pick = entries(ui, report, &mut self.filter, self.selected.as_deref());
                            });
                            ui.column().fill().min_h(0).gap(6).children(|ui| {
                                if let Some(path) = &self.selected {
                                    ui.text(path).w_fill().truncate().tooltip(path);
                                } else {
                                    ui.text("选择条目查看逐行差异").muted();
                                }
                                if let Some(diff) = &self.diff {
                                    show_diff(ui, diff, &mut self.hunk, &mut self.jump);
                                }
                            });
                        });
                    if let Some(path) = pick {
                        self.selected = Some(path.clone());
                        self.start(Request::Preview(path));
                    }
                } else if let Some(diff) = &self.diff {
                    show_diff(ui, diff, &mut self.hunk, &mut self.jump);
                } else if self.message.is_empty() && self.baseline.is_empty() {
                    ui.text(if self.single {
                        "选择外部文本、包内文件或磁盘原稿，与当前文件逐行对比。"
                    } else {
                        "选择另一份 PVF，或用磁盘原稿检查已应用的更改。对比不会写入封包。"
                    })
                    .muted();
                }
            });
        if self.worker.as_ref().and_then(Worker::progress).is_some() {
            ui.request_repaint_after(Duration::from_millis(35));
        }
    }
}

fn entries(
    ui: &mut Ui<'_>,
    report: &Report,
    filter: &mut Filter,
    selected: Option<&str>,
) -> Option<String> {
    let t = ui.theme();
    let mut pick = None;
    let status = if filter.checked < report.len() {
        "筛选中"
    } else if filter.hits.is_empty() {
        "没有匹配的条目"
    } else {
        "匹配"
    };
    ui.text(format!(
        "{status}  {} / {}",
        filter.hits.len(),
        report.len()
    ))
    .muted()
    .text_sm();
    let list = ui
        .list(filter.hits.len())
        .row_height(t.row_height.max(26.))
        .fill()
        .bordered()
        .show(|ui, i| {
            let (path, kind) = report.row(filter.hits[i]);
            let color = match kind {
                Kind::Added => t.success,
                Kind::Deleted => t.danger,
                Kind::Changed => t.accent,
                Kind::Unverified => t.warning,
            };
            let bg = if selected == Some(path) {
                t.surface.mix(t.accent, 0.18)
            } else {
                t.surface
            };
            let (_, resp) = ui.key(path, |ui| {
                ui.container(
                    Style::row()
                        .fill()
                        .px(6)
                        .gap(6)
                        .items_center()
                        .bg(bg)
                        .overflow_hidden(),
                )
                .children_with_response(|ui| {
                    ui.text(kind.label()).text_color(color).text_sm();
                    ui.text(path).text_sm().truncate().tooltip(path);
                })
            });
            if resp.clicked() {
                pick = Some(path.to_owned());
            }
        });
    if std::mem::take(&mut filter.reset_scroll) {
        ui.set_top_row(&list, 0, 0.);
    }
    pick
}

pub(crate) fn show_diff(ui: &mut Ui<'_>, diff: &Diff, hunk: &mut usize, jump: &mut bool) {
    let t = ui.theme();
    if diff.missing_old {
        ui.text("基准中不存在此文件").text_sm().muted();
    }
    if diff.missing_new {
        ui.text("当前会话中不存在此文件").text_sm().muted();
    }
    if diff.hunks.is_empty() {
        ui.text("解码后无行差异（忽略换行风格）").muted();
        return;
    }
    if diff.coarse {
        ui.text("改动过多，中间区域按整段替换显示")
            .text_sm()
            .text_color(t.warning);
    }
    ui.flow().w_fill().gap(8).items_center().children(|ui| {
        ui.text(format!("−{}", diff.removed)).text_color(t.danger);
        ui.text(format!("+{}", diff.added)).text_color(t.success);
        ui.text(format!("差异段 {} / {}", *hunk + 1, diff.hunks.len()))
            .muted()
            .text_sm();
        if ui.button("上一处").small().disabled(*hunk == 0).clicked() {
            *hunk -= 1;
            *jump = true;
        }
        if ui
            .button("下一处")
            .small()
            .disabled(*hunk + 1 == diff.hunks.len())
            .clicked()
        {
            *hunk += 1;
            *jump = true;
        }
    });
    let list = ui
        .list(diff.lines.len())
        .row_height(t.row_height.max(24.))
        .fill()
        .bordered()
        .show(|ui, i| {
            let line = &diff.lines[i];
            let (sign, color, bg) = match (line.old, line.new) {
                (None, _) => ("+", t.success, t.surface.mix(t.success, 0.11)),
                (_, None) => ("−", t.danger, t.surface.mix(t.danger, 0.11)),
                _ => (" ", t.muted_foreground, t.surface),
            };
            let number = |n: Option<usize>| n.map_or_else(String::new, |n| n.to_string());
            let text = line.text.strip_suffix('\n').unwrap_or(&line.text);
            ui.container(
                Style::row()
                    .fill()
                    .items_center()
                    .px(5)
                    .gap(5)
                    .bg(bg)
                    .overflow_hidden(),
            )
            .children(|ui| {
                ui.text(format!(
                    "{:>5} {:>5} {sign}",
                    number(line.old),
                    number(line.new)
                ))
                .text_color(color)
                .text_sm()
                .mono();
                ui.text(text).mono().text_sm().truncate().tooltip(text);
                if !line.text.ends_with('\n') {
                    ui.text("无换行").text_sm().muted();
                }
            });
        });
    if std::mem::take(jump) {
        ui.set_top_row(&list, diff.hunks[*hunk].saturating_sub(3), 0.);
        ui.request_repaint();
    }
}

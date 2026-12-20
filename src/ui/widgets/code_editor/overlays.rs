// SPDX-License-Identifier: GPL-3.0-only
//! Find/Replace bar, Go-to-line bar, and `Ctrl+Shift+O` section/symbol fuzzy picker for `CodeEditor`.

use cpui::{IconName, Key, Style, Ui};

use crate::core::script::buffer::{Pos, Selection};
use crate::core::text::search::replacement_for_match;
use crate::core::text::truncate_chars;

use super::types::EditorCtx;
use super::{CodeEditor, SelectionOrigin};

const MAX_SYMBOL_RESULTS: usize = 100;

impl CodeEditor {
    pub(super) fn render_find_bar(&mut self, ui: &mut Ui<'_>, now_ms: u64) -> bool {
        let t = ui.theme();
        let bar_style = Style::column()
            .w_fill()
            .p(8)
            .gap(8)
            .rounded(t.radius)
            .border(1, t.border)
            .bg(t.surface);
        let mut close = ui.key_pressed(Key::Escape) && ui.take_key(Key::Escape);
        let opts = self.find.opts;
        let row_style = Style::row().w_fill().items_center().gap(8).flex_wrap();
        ui.container(bar_style).children(|ui| {
            if let Some(section) = &self.find.section {
                ui.text(format!(
                    "词条范围 · [{}]  L{}",
                    section.name,
                    section.tag_line + 1
                ))
                .text_sm()
                .truncate()
                .tooltip(&section.name);
            }
            let available = ui.available_width();
            let scale = t.text_scale.max(1.0);
            let stacked = available < 420.0 * scale;
            let input_width = if stacked {
                available
            } else {
                (available - 270.0 * scale).min(260.0 * scale)
            };
            ui.container(row_style).children(|ui| {
                let query = ui
                    .text_input(&mut self.find.query)
                    .placeholder(if stacked {
                        "查找…"
                    } else {
                        "查找… (Enter 下一个)"
                    })
                    .aria_label("查找文本")
                    .small()
                    .w(if stacked {
                        (input_width - t.control_height_sm - 8.0).max(0.0)
                    } else {
                        input_width
                    })
                    .response();
                if query.focused() || self.find.focus_query {
                    self.pending.clear();
                }
                if std::mem::take(&mut self.find.focus_query) {
                    ui.focus(&query);
                }

                let options = [
                    ("Aa", "区分大小写", &mut self.find.opts.case_sensitive),
                    ("W", "全字匹配", &mut self.find.opts.whole_word),
                    (".*", "正则表达式", &mut self.find.opts.regex),
                ];
                if stacked {
                    let trigger = ui
                        .button("查找选项")
                        .icon(IconName::More)
                        .icon_only()
                        .small()
                        .tooltip("查找选项（大小写、全字匹配和正则表达式）");
                    let trigger = if opts.case_sensitive || opts.whole_word || opts.regex {
                        trigger.outline()
                    } else {
                        trigger.ghost()
                    }
                    .response();
                    ui.dropdown_menu(&trigger).children(|ui| {
                        for (_, label, enabled) in options {
                            if ui.menu_item(label).checked(*enabled).clicked() {
                                *enabled = !*enabled;
                            }
                        }
                    });
                    ui.line_break();
                } else {
                    ui.row().gap(4).items_center().children(|ui| {
                        for (label, tooltip, enabled) in options {
                            let button = ui.button(label).small().tooltip(tooltip);
                            let button = if *enabled {
                                button.primary()
                            } else {
                                button.outline()
                            };
                            if button.clicked() {
                                *enabled = !*enabled;
                            }
                        }
                    });
                }

                self.refresh_find_matches();
                if std::mem::take(&mut self.find.select_first)
                    || query.changed()
                    || self.find.opts != opts
                {
                    self.clear_find_selection();
                    self.select_find_match(0);
                }
                if query.submitted() || ui.key_pressed_on(&query, Key::F3) {
                    self.jump_find_match(!ui.input().shift);
                }

                let count_label = if self.find.matches.is_empty() {
                    "0/0".to_owned()
                } else {
                    let more = if self.find.truncated { "+" } else { "" };
                    format!(
                        "{}/{}{more}",
                        self.find.current + 1,
                        self.find.matches.len()
                    )
                };
                ui.row().gap(2).items_center().children(|ui| {
                    ui.text(count_label).text_sm().mono().muted();
                    if ui
                        .button("↑")
                        .icon(IconName::ArrowUp)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("上一个 (Shift+F3)")
                        .clicked()
                    {
                        self.jump_find_match(false);
                        ui.request_repaint();
                    }
                    if ui
                        .button("↓")
                        .icon(IconName::ArrowDown)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("下一个 (F3)")
                        .clicked()
                    {
                        self.jump_find_match(true);
                        ui.request_repaint();
                    }
                    close |= ui
                        .button("×")
                        .icon(IconName::Close)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("关闭查找 (Esc)")
                        .clicked();
                });
            });

            if let Some(ref err) = self.find.error {
                ui.text(err).text_sm().text_color(t.danger);
            }

            if self.find.replace_mode && !self.read_only {
                ui.container(row_style).children(|ui| {
                    let replacement = ui
                        .text_input(&mut self.find.replacement)
                        .placeholder("替换为…")
                        .aria_label("替换文本")
                        .small()
                        .w(input_width)
                        .response();
                    if replacement.focused() {
                        self.pending.clear();
                    }
                    if ui.key_pressed_on(&replacement, Key::F3) {
                        self.jump_find_match(!ui.input().shift);
                        ui.request_repaint();
                    }
                    if stacked {
                        ui.line_break();
                    }
                    ui.row().gap(6).items_center().children(|ui| {
                        if ui
                            .button("替换")
                            .outline()
                            .small()
                            .disabled(self.find.error.is_some())
                            .clicked()
                        {
                            if let Err(error) = self.replace_current_match(now_ms) {
                                ui.toast(error);
                            }
                            ui.request_repaint();
                        }
                        let label = if self.find.section.is_some() {
                            "替换此段全部"
                        } else {
                            "全部替换"
                        };
                        if ui
                            .button(label)
                            .ghost()
                            .small()
                            .disabled(self.find.error.is_some())
                            .clicked()
                        {
                            match self.replace_all_matches(now_ms) {
                                Ok(n) => {
                                    ui.toast(format!("已替换 {n} 处"));
                                    self.refresh_find_matches();
                                    ui.request_repaint();
                                }
                                Err(e) => {
                                    ui.toast(e);
                                }
                            }
                        }
                    });
                });
            }
        });
        if close {
            self.close_find();
            ui.request_repaint();
        }
        close
    }

    pub(super) fn render_goto_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let st = Style::row()
            .w_fill()
            .p(6)
            .gap(6)
            .items_center()
            .rounded(t.radius)
            .border(1, t.border)
            .bg(t.surface);
        ui.container(st).children(|ui| {
            ui.text("跳转到行").text_sm();
            let mut inp = ui
                .text_input(&mut self.goto_text)
                .placeholder("行号…")
                .small()
                .w(120);
            if self.goto_focus {
                inp = inp.autofocus();
                self.goto_focus = false;
            }
            let inp = inp.response();
            if inp.focused() {
                self.pending.clear();
            }
            if (inp.submitted() || ui.button("跳转").primary().small().clicked())
                && let Ok(line1) = self.goto_text.trim().parse::<usize>()
                && line1 >= 1
            {
                self.goto_line(line1 - 1);
                self.goto_open = false;
            }
            if ui.button("取消").ghost().small().clicked() || ui.key_pressed(Key::Escape) {
                self.goto_open = false;
            }
        });
    }

    /// Search parsed occurrences by tag or bookmark, and show their current values.
    pub(super) fn render_symbol_picker(&mut self, ui: &mut Ui<'_>, ctx: &EditorCtx<'_>) -> bool {
        const VISIBLE_ROWS: usize = 4;

        let t = ui.theme();
        let st = Style::column()
            .w_fill()
            .p(6)
            .gap(4)
            .rounded(t.radius)
            .border(1, t.accent.alpha(0.6))
            .bg(t.surface);
        let mut jump_to = None;

        ui.container(st).children(|ui| {
            let mut keyboard_scroll = false;
            ui.row().w_fill().items_center().gap(6).children(|ui| {
                let input = ui
                    .text_input(&mut self.symbols.query)
                    .placeholder("按标签或书签定位…")
                    .aria_label("搜索词条")
                    .small()
                    .w_fill()
                    .response();
                if input.focused() || self.symbols.focus {
                    self.pending.clear();
                }
                if std::mem::take(&mut self.symbols.focus) {
                    ui.focus(&input);
                }
                let refresh = input.changed() || self.symbols.version != Some(self.version);
                if refresh {
                    self.refresh_symbol_rows(ctx);
                    self.symbols.selected = 0;
                    keyboard_scroll = true;
                }
                let count = self.symbols.rows.len();
                if count > 0 {
                    let down = ui.key_pressed_on(&input, Key::Down) && ui.take_key(Key::Down);
                    let up = ui.key_pressed_on(&input, Key::Up) && ui.take_key(Key::Up);
                    if down || up {
                        let offset = if down { 1 } else { count - 1 };
                        self.symbols.selected = (self.symbols.selected + offset) % count;
                        keyboard_scroll = true;
                    }
                    if input.submitted() {
                        jump_to = Some(self.symbols.rows[self.symbols.selected].index);
                    }
                }
                let more = if count == MAX_SYMBOL_RESULTS { "+" } else { "" };
                ui.text(format!("{count}{more} 节")).text_sm().muted();
                if ui.button("×").ghost().small().clicked()
                    || (ui.key_pressed(Key::Escape) && ui.take_key(Key::Escape))
                {
                    self.symbols.open = false;
                    self.focus_canvas = true;
                    ui.request_repaint();
                }
            });

            let count = self.symbols.rows.len();
            if count == 0 {
                ui.text("未找到词条").text_sm().muted();
                return;
            }

            let row_height = 39.0 * t.text_scale.max(1.0);
            let shown = count.min(VISIBLE_ROWS);
            let list_box = Style::column().w_fill().h(shown as f32 * row_height);
            ui.container(list_box).children(|ui| {
                let list = ui.list(count).row_height(row_height).fill().show(|ui, i| {
                    let row = &self.symbols.rows[i];
                    let section = &self.structure.sections[row.index];
                    let label = format!("[{}]", section.name);
                    let bg = if i == self.symbols.selected {
                        t.background.mix(t.accent, 0.22)
                    } else {
                        t.surface
                    };
                    let row_st = Style::column()
                        .fill()
                        .px(6)
                        .justify_center()
                        .rounded(3)
                        .overflow_hidden()
                        .bg(bg);
                    let (_, response) = ui.container(row_st).children_with_response(|ui| {
                        ui.row().w_fill().gap(6).children(|ui| {
                            ui.text(&label).text_sm().mono().truncate().w_fill();
                            ui.text(format!("L{}", section.line + 1))
                                .text_sm()
                                .mono()
                                .muted();
                        });
                        ui.text(&row.context).text_sm().muted().truncate().w_fill();
                    });
                    ui.tooltip(
                        &response,
                        if row.note.is_empty() {
                            format!("{label}  L{}\n{}", section.line + 1, row.context)
                        } else {
                            format!(
                                "{label}  L{}\n{}\n{}",
                                section.line + 1,
                                row.context,
                                row.note
                            )
                        },
                    );
                    if response.clicked() {
                        jump_to = Some(row.index);
                    }
                });
                if keyboard_scroll {
                    let (top, _) = ui.top_row(&list);
                    let selected = self.symbols.selected;
                    if selected < top {
                        ui.set_top_row(&list, selected, 0.);
                    } else if selected >= top + shown {
                        ui.set_top_row(&list, selected + 1 - shown, 0.);
                    }
                }
            });
        });

        if let Some(index) = jump_to {
            let section = &self.structure.sections[index];
            let at = Pos::new(section.line, section.col.start);
            self.select_range(at, at);
            self.symbols.open = false;
            ui.request_repaint();
            return true;
        }
        false
    }

    fn refresh_symbol_rows(&mut self, ctx: &EditorCtx<'_>) {
        use super::types::{SymbolEntry, SymbolRow};

        let sections = &self.structure.sections;
        if self.symbols.version != Some(self.version) {
            let mut parents: Vec<usize> = Vec::new();
            self.symbols.entries = sections
                .iter()
                .enumerate()
                .map(|(index, section)| {
                    while parents
                        .last()
                        .is_some_and(|&parent| sections[parent].end_line < section.line)
                    {
                        parents.pop();
                    }
                    let parent = parents.last().copied();
                    if section.close.is_some() {
                        parents.push(index);
                    }
                    SymbolEntry { parent, note: None }
                })
                .collect();
            self.symbols.version = Some(self.version);
        }

        let raw_query = self.symbols.query.trim();
        let query = crate::core::catalog::normalize_tag(raw_query);
        let bookmark_query = raw_query.trim_matches(['[', ']']).trim().to_lowercase();
        let mut ranked = [Vec::new(), Vec::new(), Vec::new()];
        for (index, section) in sections.iter().enumerate() {
            let rank = if section.norm == query {
                0
            } else if section.norm.starts_with(&query) {
                1
            } else if section.norm.contains(&query) {
                2
            } else {
                continue;
            };
            if ranked[rank].len() < MAX_SYMBOL_RESULTS {
                ranked[rank].push(index);
            }
            if ranked[0].len() == MAX_SYMBOL_RESULTS
                || (query.is_empty() && ranked[1].len() == MAX_SYMBOL_RESULTS)
            {
                break;
            }
        }

        let mut indices: Vec<_> = ranked
            .into_iter()
            .flatten()
            .take(MAX_SYMBOL_RESULTS)
            .collect();
        if indices.len() < MAX_SYMBOL_RESULTS && !bookmark_query.is_empty() {
            for (index, section) in sections.iter().enumerate() {
                if section.norm.contains(&query) {
                    continue;
                }
                let note = self.symbols.entries[index].note.get_or_insert_with(|| {
                    (ctx.tag_summary)(section, self.buf.lines()).unwrap_or_default()
                });
                if note.contains(&bookmark_query)
                    || (note.chars().any(char::is_uppercase)
                        && note.to_lowercase().contains(&bookmark_query))
                {
                    indices.push(index);
                    if indices.len() == MAX_SYMBOL_RESULTS {
                        break;
                    }
                }
            }
        }

        let mut rows = Vec::with_capacity(indices.len());
        for index in indices {
            let entry = &mut self.symbols.entries[index];
            let parent = entry.parent.map(|parent| sections[parent].name.as_str());
            let note = entry
                .note
                .get_or_insert_with(|| {
                    (ctx.tag_summary)(&sections[index], self.buf.lines()).unwrap_or_default()
                })
                .clone();
            let value = truncate_chars(self.section_value_preview(index).unwrap_or("无值"), 72);
            let context = match parent {
                Some(parent) => format!("[{}] · {value}", truncate_chars(parent, 20)),
                None if !note.is_empty() => format!("{value} · {note}"),
                None => value,
            };
            rows.push(SymbolRow {
                index,
                context,
                note,
            });
        }
        self.symbols.rows = rows;
    }

    pub(super) fn jump_find_match(&mut self, forward: bool) {
        if self.find.query.is_empty() {
            return;
        }
        self.find.open = true;
        self.refresh_find_matches();
        let n = self.find.matches.len();
        if n == 0 {
            return;
        }
        let origin = if !forward && self.selection_origin == SelectionOrigin::Find {
            self.sel.anchor
        } else {
            self.sel.caret
        };
        let next = self
            .find
            .matches
            .partition_point(|(line, range)| Pos::new(*line, range.start) < origin);
        let index = if forward {
            next % n
        } else {
            (next + n - 1) % n
        };
        self.select_find_match(index);
    }

    pub(super) fn close_find(&mut self) {
        self.clear_find_selection();
        self.find.open = false;
        self.find.focus_query = false;
        self.find.select_first = false;
        self.find.matches.clear();
        self.find.current = 0;
        self.find.error = None;
        self.find.truncated = false;
        self.find.last_key = None;
        if self.find.section.take().is_some() {
            self.find.query.clear();
        }
    }

    fn clear_find_selection(&mut self) {
        if self.selection_origin == SelectionOrigin::Find {
            self.set_selection(Selection::collapsed(self.sel.caret));
            self.selection_origin = SelectionOrigin::ClearedFind;
        }
    }

    fn select_find_match(&mut self, index: usize) {
        if let Some((line, range)) = self.find.matches.get(index).cloned() {
            self.find.current = index;
            self.select_range(Pos::new(line, range.start), Pos::new(line, range.end));
            self.selection_origin = SelectionOrigin::Find;
        }
    }

    fn replace_current_match(&mut self, now_ms: u64) -> Result<(), String> {
        let bounds = self.find_section_bounds()?;
        self.refresh_find_matches();
        let Some((line, range)) = self.find.matches.get(self.find.current).cloned() else {
            return Ok(());
        };
        let (from, text) = self.find_line(line, bounds);
        let Some(repl) = replacement_for_match(
            text,
            range.start - from..range.end - from,
            &self.find.query,
            &self.find.replacement,
            self.find.opts,
        )?
        else {
            return Ok(());
        };
        let changed = self.apply_find_edit(
            Pos::new(line, range.start),
            Pos::new(line, range.end),
            &repl,
            now_ms,
        )?;
        if !changed {
            self.select_find_match((self.find.current + 1) % self.find.matches.len());
            return Ok(());
        }
        self.refresh_find_matches();
        self.select_find_match(self.find.current);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::ui::theme::ThemeId;

    #[test]
    fn symbol_picker_resolves_bookmarks_once_per_occurrence() {
        let calls = Cell::new(0);
        let ctx = EditorCtx {
            palette: ThemeId::ZedOneLight.editor_palette(&cpui::Theme::light()),
            hover: &|_, _, _| None,
            tag_summary: &|section, _| {
                calls.set(calls.get() + 1);
                (section.line == 9_998).then(|| "唯一的特效".to_owned())
            },
            completions: &|_, _| Vec::new(),
            resolve_path: &|_, _| None,
            lst_entries: None,
            status_note: None,
        };
        let mut editor = CodeEditor::new();
        editor.set_text("[effect]\n1\n".repeat(5_000), false);
        editor.refresh_symbol_rows(&ctx);
        assert_eq!(calls.get(), MAX_SYMBOL_RESULTS);

        editor.symbols.query = "effect".to_owned();
        editor.refresh_symbol_rows(&ctx);
        assert_eq!(calls.get(), MAX_SYMBOL_RESULTS);

        editor.symbols.query = "特效".to_owned();
        editor.refresh_symbol_rows(&ctx);
        assert_eq!(editor.symbols.rows[0].index, 4_999);
        editor.symbols.query = "唯一".to_owned();
        editor.refresh_symbol_rows(&ctx);
        assert_eq!(editor.symbols.rows[0].index, 4_999);
        assert_eq!(calls.get(), 5_000);
    }
}

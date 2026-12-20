// SPDX-License-Identifier: GPL-3.0-only
//! Actions on the parsed occurrence of a tag in the active text buffer.

use cpui::Ui;

use crate::core::script::{
    buffer::Pos,
    structure::Section,
    syntax::{TokenKind, visit_line},
};

use super::{CodeEditor, types::SectionFind};

#[derive(Clone, Copy)]
pub(crate) enum SectionAction {
    SelectValues,
    SelectSection,
    CopySection,
    ReplaceInSection,
}

impl CodeEditor {
    fn section_body_last(section: &Section) -> usize {
        section
            .close
            .as_ref()
            .map_or(section.end_line, |(line, _)| line - 1)
    }

    pub(super) fn section_body(&self, section: &Section) -> (Pos, Pos) {
        let last = Self::section_body_last(section);
        (
            Pos::new(section.line, section.col.end),
            Pos::new(last, self.buf.line(last).len()),
        )
    }

    fn section_direct_value_last(&self, index: usize) -> usize {
        let last = Self::section_body_last(&self.structure.sections[index]);
        self.structure
            .sections
            .get(index + 1)
            .map_or(last, |next| last.min(next.line - 1))
    }

    fn section_row_suffix(&self, section: &Section, row: usize) -> &str {
        let line = self.buf.line(row);
        if row == section.line {
            &line[section.col.end..]
        } else {
            line
        }
    }

    fn section_content(&self, index: usize, values_only: bool) -> Option<(Pos, Pos)> {
        let section = &self.structure.sections[index];
        let last = if values_only {
            self.section_direct_value_last(index)
        } else {
            Self::section_body_last(section)
        };
        let span_on = |row| {
            let text = self.section_row_suffix(section, row);
            let from = self.buf.line(row).len() - text.len();
            let quoted = row != section.line && self.states[row];
            let mut end = text.len();
            if values_only && text.contains("//") {
                let _ = visit_line(text, quoted, |token| {
                    if token.kind == TokenKind::Comment {
                        end = token.range.start;
                    }
                    Ok::<_, std::convert::Infallible>(())
                });
            }
            let text = &text[..end];
            let left = if quoted {
                0
            } else {
                text.len() - text.trim_start().len()
            };
            let right = text.trim_end().len();
            (left < right).then_some((Pos::new(row, from + left), Pos::new(row, from + right)))
        };
        let (start, _) = (section.line..=last).find_map(span_on)?;
        let (_, end) = (start.line..=last).rev().find_map(span_on)?;
        Some((start, end))
    }

    pub(super) fn section_value_preview(&self, index: usize) -> Option<&str> {
        let section = &self.structure.sections[index];
        (section.line..=self.section_direct_value_last(index)).find_map(|row| {
            let value = self.section_row_suffix(section, row).trim();
            (!value.is_empty() && !value.starts_with("//")).then_some(value)
        })
    }

    /// The outline is line-based. Avoid treating an inline tag or unmatched closer as a value.
    pub(super) fn section_has_clear_boundaries(&self, section: &Section) -> bool {
        let orphans = &self.structure.orphans;
        let next = orphans.partition_point(|(line, _, _)| *line < section.line);
        if orphans
            .get(next)
            .is_some_and(|(line, _, _)| *line <= section.end_line)
        {
            return false;
        }
        for row in section.line..=section.end_line {
            let text = self.buf.line(row);
            if !text.contains('[') && row != section.end_line {
                continue;
            }
            let leading = text.len() - text.trim_start().len();
            let checked = visit_line(text, self.states[row], |token| {
                if matches!(token.kind, TokenKind::Tag | TokenKind::CloseTag)
                    && (self.states[row] || token.range.start != leading)
                {
                    return Err(());
                }
                Ok(())
            });
            if checked.is_err() || (row == section.end_line && checked == Ok(true)) {
                return false;
            }
        }
        true
    }

    pub(crate) fn section_menu(&self, ui: &mut Ui<'_>, index: usize) -> Option<SectionAction> {
        let section = self.structure.sections.get(index)?;
        let has_values = self.section_value_preview(index).is_some();
        let can_replace = !self.read_only
            && (has_values
                || (section.line..=Self::section_body_last(section))
                    .any(|row| !self.section_row_suffix(section, row).trim().is_empty()));
        let mut action = None;
        for (label, candidate, enabled) in [
            ("选择词条值", SectionAction::SelectValues, has_values),
            ("选择整段词条", SectionAction::SelectSection, true),
            ("复制整段词条", SectionAction::CopySection, true),
            (
                "在此词条内替换…",
                SectionAction::ReplaceInSection,
                can_replace,
            ),
        ] {
            if ui.menu_item(label).disabled(!enabled).clicked() {
                action = Some(candidate);
            }
        }
        action
    }

    pub(crate) fn run_section_action(
        &mut self,
        ui: &mut Ui<'_>,
        index: usize,
        action: SectionAction,
    ) {
        let Some(section) = self.structure.sections.get(index) else {
            return;
        };
        if !self.section_has_clear_boundaries(section) {
            ui.toast("词条边界不明确，请检查同行标签、未配对的结束标签或未闭合的字符串");
            return;
        }
        let start = Pos::new(section.line, 0);
        let (_, body_end) = self.section_body(section);
        let end = section
            .close
            .as_ref()
            .map_or(body_end, |(line, col)| Pos::new(*line, col.end));
        match action {
            SectionAction::SelectValues => {
                if let Some((start, end)) = self.section_content(index, true) {
                    self.select_section_range(start, end);
                }
            }
            SectionAction::SelectSection => self.select_section_range(start, end),
            SectionAction::CopySection => {
                ui.copy_text(self.buf.slice_exact(start, end));
                ui.toast("已复制整段词条");
            }
            SectionAction::ReplaceInSection => {
                if let Some((start, end)) = self
                    .section_content(index, false)
                    .filter(|_| !self.read_only)
                {
                    let name = section.name.clone();
                    let tag_line = section.line;
                    let close_line = section.close.as_ref().map(|(line, _)| *line);
                    self.goto_line(tag_line);
                    self.find.section = Some(SectionFind {
                        name,
                        tag_line,
                        start,
                        end,
                        version: self.version,
                        close_line,
                    });
                    self.find.open = true;
                    self.find.replace_mode = true;
                    self.find.focus_query = true;
                    self.find.select_first = true;
                    self.find.last_key = None;
                    self.goto_open = false;
                    self.symbols.open = false;
                }
            }
        }
        ui.request_repaint();
    }

    fn select_section_range(&mut self, start: Pos, end: Pos) {
        // Reveal the header and keep the caret at the start of a potentially long selection.
        self.select_range(end, start);
        self.focus_canvas = true;
    }
}

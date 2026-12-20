// SPDX-License-Identifier: GPL-3.0-only
//! Soft wrapping maps display rows to unchanged UTF-8 buffer positions.

use cpui::Ui;

use crate::core::script::buffer::Pos;

use super::{CodeEditor, EditorMetrics, PointerSelection, TAB_STOPS, measure_char};

#[derive(Clone, Copy, Debug)]
pub(super) struct VisualRow {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub x_start: f32,
    pub x_end: f32,
}

enum ColumnHit {
    Caret,
    Character,
}

/// Prefer whitespace boundaries (including array separators), but split long
/// unbroken text at UTF-8 character boundaries. Tab stops remain logical-line based.
fn wrap_line(
    line: usize,
    text: &str,
    width: f32,
    tab_px: f32,
    mut measure: impl FnMut(char) -> f32,
    points: &mut Vec<(usize, f32, bool)>,
    rows: &mut Vec<VisualRow>,
) {
    if !text.as_bytes().contains(&b'\t')
        && text.is_ascii()
        && text.len() as f32 * measure(' ') <= width
    {
        rows.push(VisualRow {
            line,
            start: 0,
            end: text.len(),
            x_start: 0.0,
            x_end: text.len() as f32 * measure(' '),
        });
        return;
    }
    points.clear();
    points.push((0, 0.0, false));
    let mut x = 0.0;
    for (col, ch) in text.char_indices() {
        x = if ch == '\t' {
            ((x / tab_px).floor() + 1.0) * tab_px
        } else {
            x + measure(ch)
        };
        if width.is_finite() {
            points.push((col + ch.len_utf8(), x, ch.is_whitespace()));
        }
    }
    if x <= width {
        rows.push(VisualRow {
            line,
            start: 0,
            end: text.len(),
            x_start: 0.0,
            x_end: x,
        });
        return;
    }
    let mut start = 0;
    while start + 1 < points.len() {
        let mut end = start;
        let mut boundary = start;
        let mut has_text = false;
        while end + 1 < points.len() && points[end + 1].1 - points[start].1 <= width {
            end += 1;
            if points[end].2 && has_text {
                boundary = end;
            }
            has_text |= !points[end].2;
        }
        if end + 1 < points.len() && boundary > start {
            end = boundary;
        }
        end = end.max(start + 1);
        rows.push(VisualRow {
            line,
            start: points[start].0,
            end: points[end].0,
            x_start: points[start].1,
            x_end: points[end].1,
        });
        start = end;
    }
}

impl CodeEditor {
    pub(super) fn prepare_visual_rows(&mut self, ui: &Ui<'_>, m: EditorMetrics, view_w: f32) {
        let context = (ui.font_system().revision(), ui.scale_factor().to_bits());
        if self.width_context != Some(context) {
            self.width_context = Some(context);
            self.width_cache.clear();
            self.layout_key = None;
        }
        let width = if self.word_wrap {
            (view_w - m.gutter_w - 16.0).max(m.cell * 4.0)
        } else {
            f32::INFINITY
        };
        let key = (
            self.version,
            width.to_bits(),
            m.cell.to_bits(),
            self.font_size.to_bits(),
            self.word_wrap,
        );
        if self.layout_key == Some(key) {
            return;
        }
        if matches!(self.pointer_selection, Some(PointerSelection::Block(_))) {
            self.pointer_selection = None;
        }
        // Preserve the logical location at the top on resize, zoom or setting changes.
        let top = self
            .visual_rows
            .get((self.scroll_y / m.line_h) as usize)
            .map(|r| Pos::new(r.line, r.start));
        self.visual_rows.clear();
        self.visual_rows.reserve(self.visible.len());
        let mut points = Vec::new();
        let mut bmp_widths = None;
        for &line in &self.visible {
            wrap_line(
                line,
                self.buf.line(line),
                width,
                m.cell * TAB_STOPS as f32,
                |ch| {
                    if ch.is_ascii() {
                        return m.cell;
                    }
                    if (ch as u32) < 0x10000 {
                        let widths = bmp_widths.get_or_insert_with(|| vec![0.0; 0x10000]);
                        let width = &mut widths[ch as usize];
                        if *width == 0.0 {
                            *width = measure_char(&mut self.width_cache, ui, m, ch);
                        }
                        *width
                    } else {
                        measure_char(&mut self.width_cache, ui, m, ch)
                    }
                },
                &mut points,
                &mut self.visual_rows,
            );
        }
        if !self.word_wrap {
            self.content_width = self
                .visual_rows
                .iter()
                .map(|row| row.x_end)
                .fold(0.0, f32::max);
        }
        self.layout_key = Some(key);
        self.desired_x = None;
        if self.word_wrap {
            self.scroll_x = 0.0;
        }
        if let Some(pos) = top
            && let Some(row) = self.visual_row_index(pos)
        {
            self.scroll_y = row as f32 * m.line_h;
        }
    }

    pub(super) fn visual_row_index(&self, pos: Pos) -> Option<usize> {
        let index = self
            .visual_rows
            .partition_point(|r| (r.line, r.start) <= (pos.line, pos.col))
            .checked_sub(1)?;
        (self.visual_rows[index].line == pos.line).then_some(index)
    }

    pub(super) fn pos_at_visual_row(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        index: usize,
        x: f32,
    ) -> Pos {
        let row = self.visual_rows[index.min(self.visual_rows.len() - 1)];
        let mut col = self.col_in_visual_row(ui, m, row, x);
        // A continuation owns its first boundary. Keep clicks / vertical movement
        // in the requested display row when pointing past a non-final row's end.
        if col == row.end && row.end < self.buf.line(row.line).len() {
            col = self
                .buf
                .prev_pos(Pos::new(row.line, col))
                .col
                .max(row.start);
        }
        Pos::new(row.line, col)
    }

    pub(super) fn col_in_visual_row(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        row: VisualRow,
        x: f32,
    ) -> usize {
        self.column_at(ui, m, row, x, ColumnHit::Caret)
    }

    /// A pointer owns the character under it, not the nearest insertion boundary.
    /// In particular, neither half of an adjacent space/tab belongs to a token.
    pub(super) fn character_in_row(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        row: VisualRow,
        x: f32,
    ) -> Option<usize> {
        if !(0.0..row.x_end - row.x_start).contains(&x) {
            return None;
        }
        let col = self.column_at(ui, m, row, x, ColumnHit::Character);
        (col < row.end).then_some(col)
    }

    fn column_at(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        row: VisualRow,
        x: f32,
        hit: ColumnHit,
    ) -> usize {
        let text = &self.buf.line(row.line)[row.start..row.end];
        let target = row.x_start + x.max(0.0);
        let tab_px = m.cell * TAB_STOPS as f32;
        let mut at = row.x_start;
        for (offset, ch) in text.char_indices() {
            let next = if ch == '\t' {
                ((at / tab_px).floor() + 1.0) * tab_px
            } else {
                at + measure_char(&mut self.width_cache, ui, m, ch)
            };
            let boundary = match hit {
                ColumnHit::Caret => (at + next) * 0.5,
                ColumnHit::Character => next,
            };
            if target < boundary {
                return row.start + offset;
            }
            at = next;
        }
        row.end
    }

    pub(super) fn row_span(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        row: VisualRow,
        start: usize,
        end: usize,
    ) -> Option<(f32, f32)> {
        let start = start.max(row.start);
        let end = end.min(row.end);
        (start < end).then(|| {
            // Continue from the left edge, keeping tab stops in logical coordinates.
            let left = self.x_at_visual_col(ui, m, row, start);
            let tail = VisualRow {
                start,
                x_start: left,
                ..row
            };
            let right = self.x_at_visual_col(ui, m, tail, end);
            (left - row.x_start, right - row.x_start)
        })
    }

    /// Returns the x position in logical-line coordinates, using the wrapped row's tab offset.
    pub(super) fn x_at_visual_col(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        row: VisualRow,
        col: usize,
    ) -> f32 {
        debug_assert!((row.start..=row.end).contains(&col));
        if col == row.end {
            return row.x_end;
        }
        let tab_px = m.cell * TAB_STOPS as f32;
        self.buf.line(row.line)[row.start..col]
            .chars()
            .fold(row.x_start, |x, ch| {
                if ch == '\t' {
                    ((x / tab_px).floor() + 1.0) * tab_px
                } else {
                    x + measure_char(&mut self.width_cache, ui, m, ch)
                }
            })
    }

    /// Map fractional display rows to logical lines for the document minimap.
    pub(super) fn minimap_line_at(&self, display_row: f32) -> f32 {
        let index = (display_row as usize).min(self.visual_rows.len().saturating_sub(1));
        let Some(row) = self.visual_rows.get(index) else {
            return 0.0;
        };
        let first = self.visual_rows.partition_point(|r| r.line < row.line);
        let end = self.visual_rows.partition_point(|r| r.line <= row.line);
        row.line as f32 + ((display_row - first as f32) / (end - first) as f32).clamp(0.0, 1.0)
    }

    pub(super) fn display_row_at_minimap(&self, line: f32) -> f32 {
        let first = self.visual_rows.partition_point(|r| r.line < line as usize);
        let end = self
            .visual_rows
            .partition_point(|r| r.line <= line as usize);
        first as f32 + line.fract() * (end - first) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_preserves_tabs_utf8_and_original_lines() {
        for text in [
            "",
            "\t",
            "\t1106\t1107\t1112\t1113",
            "中文字符串没有空格也应该换行",
            "long_unbroken_identifier",
            "\t\t\t\t",
            " a  b\t c ",
        ] {
            let mut points = Vec::new();
            let mut rows = Vec::new();
            wrap_line(
                7,
                text,
                8.0,
                4.0,
                |ch| if ch.is_ascii() { 1.0 } else { 2.0 },
                &mut points,
                &mut rows,
            );
            assert_eq!(
                rows.iter()
                    .map(|r| &text[r.start..r.end])
                    .collect::<String>(),
                text
            );
            for row in &rows {
                assert_eq!(row.line, 7);
                assert!(row.x_end - row.x_start <= 8.0);
                assert!(text.is_char_boundary(row.start) && text.is_char_boundary(row.end));
            }
            rows.clear();
            wrap_line(7, text, f32::INFINITY, 4.0, |_| 1.0, &mut points, &mut rows);
            assert_eq!(rows.len(), 1);
        }
    }
}

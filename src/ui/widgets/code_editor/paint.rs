// SPDX-License-Identifier: GPL-3.0-only
//! Canvas rendering for `CodeEditor`: syntax highlighting, inline ghost bookmark hints,
//! gutter + fold chevrons, interactive hover bookmark card, completion popup, and minimap.

use std::collections::HashMap;
use std::ops::Range;

use cpui::{Color, Font, IconName, Key, Rect, Response, Sizing, Style, Ui};

use crate::core::script::dungeon::Kind as GridKind;
use crate::core::script::paths::ArchiveLink;
use crate::core::script::syntax::{TokenKind, tokenize_line};
use crate::ui::theme::EditorPalette;
use crate::ui::widgets::dungeon_map;

use super::layout::VisualRow;
use super::types::{CardStyle, DiagnosticSeverity, EditorCtx, HoverTarget};
use super::{CodeEditor, EditorMetrics, LineDiagEntry, MINIMAP_WIDTH, SelectionOrigin, TAB_STOPS};

pub(super) enum CanvasMode<'a> {
    Preview,
    Editor(&'a mut dyn FnMut(usize) -> Option<String>),
}

/// Action hit-rect recorded on the currently painted hover card so clicks can trigger actions.
#[derive(Clone, Debug)]
pub(super) struct HoverCardHitbox {
    pub card_rect: Rect,
    labels: [&'static str; 3],
    pub edit_rect: Option<(Rect, String)>,
    pub copy_rect: Option<(Rect, String)>,
    pub jump_rect: Option<Rect>,
    pub archive_link: Option<ArchiveLink>,
}

struct RowDiag {
    end_x: f32,
    severity: DiagnosticSeverity,
    highlight_row: bool,
    badge: Option<(f32, f32, String)>,
}

struct RowDraw {
    buf_line: usize,
    continuation: bool,
    y: f32,
    tokens: Vec<(f32, std::ops::Range<usize>, Color)>,
    sel_rect: Option<(f32, f32)>,
    block_rects: Vec<(f32, f32)>,
    find_rects: Vec<(f32, f32, bool)>,
    occ_rects: Vec<(f32, f32)>,
    pair_rects: Vec<(f32, f32)>,
    hover_span: Option<(f32, f32)>,
    indent_guides: Vec<f32>,
    tab_markers: Vec<(f32, f32)>,
    diag: Option<RowDiag>,
    fold_chip: Option<(Rect, String)>,
    inlay_hint: Option<(f32, String)>,
    fold_state: Option<bool>,
}

// Keep long paths from pushing every other hint out of the viewport.
fn inlay_column(starts: impl Iterator<Item = f32>, width: f32) -> f32 {
    starts.filter(|&x| x <= width * 0.68).fold(0.0, f32::max)
}

struct PreparedHover {
    map_height: f32,
    title: String,
    lines: Vec<(String, CardStyle)>,
    anchor: (f32, f32),
    tag_norm: Option<String>,
    copy_text: Option<String>,
    can_jump_pair: bool,
    archive_link: Option<ArchiveLink>,
    path_card: bool,
}

impl CodeEditor {
    /// Text-relative geometry shared by painting, inlay positioning and input.
    pub(super) fn fold_chip(
        &self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        row: VisualRow,
    ) -> Option<(Rect, String)> {
        if row.end != self.buf.line(row.line).len() || !self.folded.contains(&row.line) {
            return None;
        }
        let count = self.fold_map.get(&row.line)?.saturating_sub(row.line);
        let label = format!("⋯ {count} 行");
        let width = ui.font_system().measure(Font::ui(11.0), &label) + 10.0;
        Some((
            Rect::new(row.x_end - row.x_start + 8.0, 2.0, width, m.line_h - 4.0),
            label,
        ))
    }

    fn highlight_caret_word(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        first: usize,
        view_w: f32,
        rows: &mut [RowDraw],
    ) {
        let pos = self.sel.caret;
        if self
            .caret_word
            .as_ref()
            .is_none_or(|(version, caret, _)| (*version, *caret) != (self.version, pos))
        {
            self.caret_word = Some((self.version, pos, self.buf.word_range_at(pos)));
        }
        let (_, _, range) = self.caret_word.as_ref().unwrap();
        let word = &self.buf.line(pos.line)[range.clone()];
        if word.chars().nth(1).is_none() {
            return;
        }
        // A long identifier may span hundreds of rows. Match it once per visible
        // logical line, keeping the same match until its final continuation.
        let mut offset = first;
        for group in rows.chunk_by_mut(|a, b| a.buf_line == b.buf_line) {
            let visual = &self.visual_rows[offset..offset + group.len()];
            offset += group.len();
            let text = self.buf.line(group[0].buf_line);
            let window = visual[0].start..visual.last().unwrap().end;
            let mut matches = word_matches(text, word, window).peekable();
            for (draw, &row) in group.iter_mut().zip(visual) {
                let mut advance = row_cursor(text, row, m.cell * TAB_STOPS as f32, |ch| {
                    super::measure_char(&mut self.width_cache, ui, m, ch)
                });
                while let Some(range) = matches.peek().filter(|r| r.start < row.end) {
                    let x0 = advance(range.start.max(row.start));
                    if !self.word_wrap && x0 > self.scroll_x + view_w {
                        break;
                    }
                    let x1 = advance(range.end.min(row.end));
                    if x1 > self.scroll_x {
                        draw.occ_rects.push((x0, x1));
                    }
                    if range.end > row.end {
                        break;
                    }
                    matches.next();
                }
            }
        }
    }

    pub(super) fn render_editor_canvas(
        &mut self,
        ui: &mut Ui<'_>,
        ctx: &EditorCtx<'_>,
        m: EditorMetrics,
        now_ms: u64,
        diag_map: &HashMap<usize, LineDiagEntry>,
        mut mode: CanvasMode<'_>,
    ) -> Response {
        let preview = matches!(mode, CanvasMode::Preview);
        let view_w = self.last_rect.w.max(80.0);
        let view_h = self.last_rect.h.max(m.line_h);

        // The input bars precede canvas commands; a line move/delete may have
        // invalidated UTF-8 match offsets. Passive panes have no find bar at all.
        if self.find.open
            && self
                .find
                .last_key
                .as_ref()
                .is_none_or(|key| key.0 != self.version)
        {
            self.refresh_find_matches();
        }
        self.prepare_visual_rows(ui, m, view_w);

        if self.reveal_caret {
            self.reveal_caret_in_view(ui, m, view_w, view_h);
            self.reveal_caret = false;
        }

        self.max_scroll_y =
            ((self.visual_rows.len() as f32) * m.line_h - view_h + 3.0 * m.line_h).max(0.0);
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y);
        let max_sx = if self.word_wrap {
            0.0
        } else {
            (self.content_width - (view_w - m.gutter_w - 16.0)).max(0.0)
        };
        self.scroll_x = self.scroll_x.clamp(0.0, max_sx);

        let first_vis = (self.scroll_y / m.line_h).floor().max(0.0) as usize;
        let vis_rows = ((view_h / m.line_h).ceil() as usize) + 2;
        let end_vis = (first_vis + vis_rows).min(self.visual_rows.len());

        let block_drag = self.block_drag();
        let sel_empty = !self.has_selection() && block_drag.is_none();
        let matched_pair = self
            .structure
            .matching(self.sel.caret.line, self.sel.caret.col);

        let hovered_tag_loc = self.active_hover_target(now_ms).and_then(|(t, _)| match t {
            HoverTarget::Tag { line, range, .. }
            | HoverTarget::Path { line, range, .. }
            | HoverTarget::MediaRef { line, range, .. }
            | HoverTarget::SoundRef { line, range, .. } => Some((*line, range.clone())),
            _ => None,
        });

        let pal = ctx.palette;
        let (sel_a, sel_b) = self.sel.range();
        let tab_px = m.cell * (TAB_STOPS as f32);
        let mut rows_draw = Vec::with_capacity(end_vis.saturating_sub(first_vis));

        let mut in_indent = false;
        for vis_i in first_vis..end_vis {
            let row = self.visual_rows[vis_i];
            let buf_line = row.line;
            let y = (vis_i as f32) * m.line_h - self.scroll_y;
            let toks = self.line_tokens(buf_line);
            let text = self.buf.line(buf_line);
            let line_len = text.len();
            // Only visit tokens intersecting this visual row. Carry x forward rather
            // than measuring the same logical-line prefix again for each token.
            let start_idx = toks.partition_point(|tok| tok.range.end <= row.start);
            let mut token_draws = Vec::new();
            let mut tab_markers = Vec::new();
            let hover_span = {
                // Mark the two hover boundaries on the existing forward pass. Quoted
                // paths can start inside a token, and a continuation can start inside a path.
                let hover = hovered_tag_loc.as_ref().and_then(|(line, range)| {
                    let start = range.start.max(row.start);
                    let end = range.end.min(row.end);
                    (*line == buf_line && start < end).then_some((start, end))
                });
                let mut cursor = row_cursor(text, row, tab_px, |ch| {
                    super::measure_char(&mut self.width_cache, ui, m, ch)
                });
                let (mut hover_left, mut hover_right) = (None, None);
                let mut advance = |col| {
                    if let Some((start, end)) = hover {
                        if hover_left.is_none() && start <= col {
                            hover_left = Some(cursor(start));
                        }
                        if hover_right.is_none() && end <= col {
                            hover_right = Some(cursor(end));
                        }
                    }
                    cursor(col)
                };
                let mut tx = 0.0;
                let right = self.scroll_x + view_w;
                'tokens: for tok in &toks[start_idx..] {
                    if tok.range.start >= row.end || tx > right {
                        break;
                    }
                    let mut start = tok.range.start.max(row.start);
                    let end = tok.range.end.min(row.end);
                    let color = pal.token(tok.kind);
                    // CPUI draws shaped runs. Keep complete runs at the viewport edges,
                    // splitting only at tabs (which follow the editor's tab stops).
                    for part in text[start..end].split('\t') {
                        if tx > right {
                            break 'tokens;
                        }
                        let left = tx;
                        let next = start + part.len();
                        tx = advance(next);
                        if !part.is_empty() && tx >= self.scroll_x - m.cell {
                            token_draws.push((left, start..next, color));
                        }
                        if next < end {
                            let next_x = advance(next + 1);
                            if self.show_tab_markers && next_x >= self.scroll_x {
                                tab_markers.push((tx, next_x));
                            }
                            tx = next_x;
                        }
                        start = next + 1;
                    }
                }
                // If we stopped at the viewport edge, the remaining part is clipped.
                hover_left.map(|left| (left, hover_right.unwrap_or(tx)))
            };

            let block_rects = if !self.block_selection.is_empty() {
                let index = self.block_selection.partition_point(|(line, range)| {
                    *line < buf_line || (*line == buf_line && range.end <= row.start)
                });
                let mut rects = Vec::new();
                for i in index..self.block_selection.len() {
                    let (line, range) = &self.block_selection[i];
                    if *line != buf_line || range.start >= row.end {
                        break;
                    }
                    let (start, end) = (range.start, range.end);
                    rects.extend(self.row_span(ui, m, row, start, end));
                }
                rects
            } else {
                Vec::new()
            };
            let sel_rect =
                if let Some(drag) = block_drag.filter(|drag| drag.rows().contains(&vis_i)) {
                    let (left, right) = drag.edges();
                    let start = self.col_in_visual_row(ui, m, row, left);
                    let end = self.col_in_visual_row(ui, m, row, right);
                    self.row_span(ui, m, row, start, end)
                } else if !self.sel.is_empty() && buf_line >= sel_a.line && buf_line <= sel_b.line {
                    let c0 = if buf_line == sel_a.line { sel_a.col } else { 0 };
                    let c1 = if buf_line == sel_b.line {
                        sel_b.col
                    } else {
                        line_len
                    };
                    let span = self.row_span(ui, m, row, c0, c1);
                    if buf_line < sel_b.line && row.end == line_len {
                        let (x0, x1) =
                            span.unwrap_or((row.x_end - row.x_start, row.x_end - row.x_start));
                        Some((x0, x1 + m.cell))
                    } else {
                        span
                    }
                } else {
                    None
                };

            let mut find_rects = Vec::new();
            let indices = self.find.matches_in_row(row.line, row.start, row.end);
            if !indices.is_empty() {
                let mut advance_to = row_cursor(self.buf.line(buf_line), row, tab_px, |ch| {
                    super::measure_char(&mut self.width_cache, ui, m, ch)
                });
                let right = self.scroll_x + (view_w - m.gutter_w - 6.0).max(0.0);
                for i in indices {
                    let range = &self.find.matches[i].1;
                    let x0 = advance_to(range.start.max(row.start));
                    if x0 >= right {
                        break;
                    }
                    let x1 = advance_to(range.end.min(row.end));
                    if x1 > self.scroll_x {
                        find_rects.push((x0, x1, i == self.find.current));
                    }
                }
            }

            let mut pair_rects = Vec::new();
            if let Some(((l1, ref r1), (l2, ref r2))) = matched_pair {
                if l1 == buf_line
                    && let Some((x0, x1)) = self.row_span(ui, m, row, r1.start, r1.end)
                {
                    pair_rects.push((x0, x1));
                }
                if l2 == buf_line
                    && let Some((x0, x1)) = self.row_span(ui, m, row, r2.start, r2.end)
                {
                    pair_rects.push((x0, x1));
                }
            }

            let mut indent_guides = Vec::new();
            if self.show_indent_guides {
                // Only the first visible continuation might need to inspect a hidden prefix.
                let text = self.buf.line(buf_line);
                if row.start == 0 || vis_i == first_vis {
                    in_indent = text[..row.start].bytes().all(is_indent);
                }
                if in_indent {
                    let end = text[row.start..row.end]
                        .bytes()
                        .position(|b| !is_indent(b))
                        .map_or(row.end, |offset| row.start + offset);
                    in_indent = end == row.end;
                    if end > row.start {
                        let limit = self
                            .x_at_visual_col(ui, m, row, end)
                            .min(row.x_start + self.scroll_x + view_w);
                        let first =
                            ((row.x_start + self.scroll_x) / tab_px).ceil().max(1.0) as usize;
                        let last = ((limit + 0.5).min(row.x_end) / tab_px).floor() as usize;
                        indent_guides
                            .extend((first..=last).map(|i| i as f32 * tab_px - row.x_start));
                    }
                }
            }

            let end_x = row.x_end - row.x_start;
            let fold_state = (row.start == 0 && self.fold_map.contains_key(&buf_line))
                .then_some(self.folded.contains(&buf_line));
            let fold_chip = self.fold_chip(ui, m, row);
            let diag = diag_map.get(&buf_line).map(|entry| {
                let badge = (row.end == line_len)
                    .then_some(entry.inline_badge.as_deref())
                    .flatten()
                    .map(|text| {
                        let text_w = ui.font_system().measure(Font::ui(11.0), text);
                        // Left padding (6) + 11px vector icon + gap (4) + text + right padding (6).
                        let width = text_w + 27.0;
                        let base_x = fold_chip
                            .as_ref()
                            .map_or(end_x + 12.0, |(chip, _)| chip.right() + 8.0);
                        (base_x, width, text.to_owned())
                    });
                RowDiag {
                    end_x: end_x.max(m.cell * 4.0),
                    severity: entry.severity,
                    highlight_row: entry.highlight_row,
                    badge,
                }
            });

            // Inline ghost-text bookmark hint on tag lines (unless line already ends with `//` comment).
            let inlay_hint = if self.show_inlay_bookmarks
                && row.end == line_len
                && !toks.iter().any(|tk| tk.kind == TokenKind::Comment)
                && let Some(summary) = self
                    .structure
                    .section_at(buf_line)
                    .and_then(|sec| (ctx.tag_summary)(sec, self.buf.lines()))
                    .or_else(|| match &mut mode {
                        CanvasMode::Editor(hint) => hint(buf_line),
                        CanvasMode::Preview => None,
                    }) {
                let base_x = fold_chip
                    .as_ref()
                    .map_or(end_x + 14.0, |(chip, _)| chip.right() + 6.0);
                Some((base_x, format!("· {summary}")))
            } else {
                None
            };

            rows_draw.push(RowDraw {
                buf_line,
                continuation: row.start > 0,
                y,
                tokens: token_draws,
                sel_rect,
                block_rects,
                find_rects,
                occ_rects: Vec::new(),
                pair_rects,
                hover_span,
                indent_guides,
                tab_markers,
                diag,
                fold_chip,
                inlay_hint,
                fold_state,
            });
        }

        if sel_empty && self.selection_origin != SelectionOrigin::ClearedFind {
            self.highlight_caret_word(ui, m, first_vis, view_w, &mut rows_draw);
        }
        let caret_row = self.visual_row_index(self.sel.caret);
        let caret_vis_y = caret_row.map(|vi| (vi as f32) * m.line_h - self.scroll_y);
        let caret_x = caret_row.map_or(0.0, |i| {
            let row = self.visual_rows[i];
            self.x_at_visual_col(ui, m, row, self.sel.caret.col) - row.x_start
        });
        let caret_blink_on = (now_ms / 530).is_multiple_of(2);

        // Prepare hover card (if active) and compute its interactive hitboxes.
        // `HoverTarget::MediaRef` is rendered via a native CPUI floating image overlay instead.
        let active_hover = self.active_hover_target(now_ms);
        let hover_resolved = active_hover
            .filter(|(target, _)| !matches!(target, HoverTarget::MediaRef { .. }))
            .and_then(|(target, anchor)| {
                (ctx.hover)(target, self.buf.lines(), &self.structure.sections)
                    .map(|card| (card, anchor, matches!(target, HoverTarget::Path { .. })))
            });
        let layout = active_hover.and_then(|(target, _)| {
            let HoverTarget::Tag { norm, line, .. } = target else {
                return None;
            };
            if norm != "greed" {
                return None;
            }
            self.dungeon_layouts()
                .iter()
                .find(|l| l.greed_line == *line)
        });
        let grid = layout.and_then(|l| l.grid.as_ref().ok());
        let card_w = (view_w - 16.0).clamp(80.0, 430.0);
        let mut hover_draw = hover_resolved.map(|(mut card, anchor, path_card)| {
            let ui_font = Font::ui(13.0);
            let footer_h = if card.tag_norm.is_some()
                || card.copy_text.is_some()
                || card.can_jump_pair
                || card.archive_link.is_some()
            {
                28.0
            } else {
                0.0
            };
            let card_space =
                (anchor.1 - 10.0).max(self.last_rect.h - anchor.1 - 2.0 * m.line_h - 10.0);
            let body = card_space - 40.0 - footer_h;
            let map_height = grid.map_or(0.0, |grid| {
                let h = dungeon_map::height(grid, card_w - 22.0, (body - 28.0).min(144.0));
                if h < 24.0 {
                    return 0.0;
                }
                if grid.kind == GridKind::Dungeon {
                    card.title
                        .push_str(&format!("  {} × {}", grid.width, grid.height));
                    if card_w >= 300.0 {
                        card.title.push_str("   S 起点 · B 领主（候选）");
                    }
                } else if grid.kind == GridKind::Entrances && card_w >= 245. {
                    card.title.push_str("   房间形状 / 可用入口");
                }
                h + 6.0
            });
            if let Some(Err(error)) = layout.map(|l| &l.grid) {
                card.lines.insert(0, (error.clone(), CardStyle::Warn));
            }
            let max_lines = ((body - map_height) / 18.0).clamp(1.0, 14.0) as usize;
            let mut wrapped = Vec::new();
            for (line_txt, style) in &card.lines {
                let remaining = max_lines - wrapped.len();
                let lines = wrap_text_px(line_txt, card_w - 22.0, remaining, |s| {
                    ui.font_system().measure(ui_font, s)
                });
                wrapped.extend(lines.into_iter().map(|line| (line, *style)));
                if wrapped.len() >= max_lines {
                    break;
                }
            }
            PreparedHover {
                map_height,
                title: card.title,
                lines: wrapped,
                anchor,
                tag_norm: card.tag_norm,
                copy_text: card.copy_text,
                can_jump_pair: card.can_jump_pair,
                archive_link: card.archive_link,
                path_card,
            }
        });

        // Precompute hover card geometry & action hitboxes using known `view_w` / `view_h`
        let computed_hitbox = hover_draw
            .as_mut()
            .map(|hd| compute_hover_hitbox(ui, hd, m, card_w, view_w, self.last_rect.h));

        let completion_draw = &self.completion;
        let mut completion_rect = None;
        let sx = self.scroll_x;
        let caret_line = self.sel.caret.line;
        let text_x0 = m.gutter_w + 6.0;
        let font = m.font;
        let line_h = m.line_h;
        let gutter_w = m.gutter_w;
        let hint_column = inlay_column(
            rows_draw
                .iter()
                .filter_map(|r| r.inlay_hint.as_ref().map(|h| h.0)),
            view_w - text_x0,
        );

        let mut scroll_x = sx;
        let editor_box = Style::column().fill().overflow_hidden();
        let mut canvas_resp = None;
        ui.container(editor_box).children(|ui| {
            let canvas = ui.canvas(Sizing::FILL, Sizing::FILL);
            let canvas = if preview {
                canvas
            } else {
                canvas
                    .aria_role(cpui::accesskit::Role::TextInput)
                    .track_pointer()
                    .ime()
                    .keys(&[
                        Key::Tab,
                        Key::Escape,
                        Key::PageUp,
                        Key::PageDown,
                        Key::F3,
                        Key::F12,
                    ])
            };
            let resp = canvas
                .aria_label(if preview {
                    "文档组预览"
                } else {
                    "文件编辑器"
                })
                .paint(|p| {
                    let (w, h) = p.size();
                    let (bg, gutter_bg, accent, warn, danger, fg, muted, border, surface) = (
                        pal.bg,
                        pal.gutter_bg,
                        pal.accent,
                        pal.warn,
                        pal.danger,
                        pal.fg,
                        pal.muted,
                        pal.border,
                        pal.surface,
                    );
                    let focused = p.response().focused();

                    // 1. Background
                    p.rect(Rect::new(0.0, 0.0, w, h), bg);

                    // 2..10. Visible rows
                    let text_y_off = 3.0f32;
                    for r in &rows_draw {
                        if r.y + line_h < 0.0 || r.y > h {
                            continue;
                        }
                        if sel_empty && r.buf_line == caret_line {
                            p.rect(
                                Rect::new(gutter_w, r.y, (w - gutter_w).max(0.0), line_h),
                                pal.active_line,
                            );
                        }
                        if let Some(ref diag) = r.diag
                            && diag.highlight_row
                        {
                            let base = match diag.severity {
                                DiagnosticSeverity::Error => danger,
                                DiagnosticSeverity::Warning => warn,
                            };
                            let tint = match diag.severity {
                                DiagnosticSeverity::Error => base.alpha(0.14),
                                DiagnosticSeverity::Warning => base.alpha(0.12),
                            };
                            p.rect(
                                Rect::new(gutter_w, r.y, (w - gutter_w).max(0.0), line_h),
                                tint,
                            );
                            p.rect(
                                Rect::new(gutter_w + 1.0, r.y, 3.0, line_h),
                                base.alpha(0.85),
                            );
                        }
                        for &(x0, x1) in r.sel_rect.iter().chain(&r.block_rects) {
                            let rx = text_x0 + x0 - sx;
                            p.rect(
                                Rect::new(rx, r.y, (x1 - x0).max(2.0), line_h),
                                pal.selection,
                            );
                        }
                        for &(x0, x1, is_cur) in &r.find_rects {
                            let rx = text_x0 + x0 - sx;
                            let col = if is_cur {
                                warn.alpha(0.60)
                            } else {
                                warn.alpha(0.30)
                            };
                            p.rounded(
                                Rect::new(rx, r.y + 1.0, (x1 - x0).max(2.0), line_h - 2.0),
                                2.0,
                                col,
                            );
                        }
                        for &(x0, x1) in &r.occ_rects {
                            let rx = text_x0 + x0 - sx;
                            p.rounded(
                                Rect::new(rx, r.y + 1.0, (x1 - x0).max(2.0), line_h - 2.0),
                                2.0,
                                fg.alpha(0.10),
                            );
                        }
                        for &(x0, x1) in &r.pair_rects {
                            let rx = text_x0 + x0 - sx;
                            p.rounded(
                                Rect::new(rx, r.y + 1.0, (x1 - x0).max(2.0), line_h - 2.0),
                                3.0,
                                accent.alpha(0.35),
                            );
                        }
                        if let Some((x0, x1)) = r.hover_span {
                            let rx = text_x0 + x0 - sx;
                            let rw = (x1 - x0).max(2.0);
                            p.rounded(
                                Rect::new(rx, r.y + 1.0, rw, line_h - 2.0),
                                3.0,
                                accent.alpha(0.16),
                            );
                            p.line(
                                (rx, r.y + line_h - 2.0),
                                (rx + rw, r.y + line_h - 2.0),
                                1.5,
                                accent.alpha(0.85),
                            );
                        }
                        for &gx in &r.indent_guides {
                            let lx = text_x0 + gx - sx;
                            if lx >= gutter_w {
                                p.line((lx, r.y), (lx, r.y + line_h), 1.0, border.alpha(0.5));
                            }
                        }
                        for (tx, slice, color) in &r.tokens {
                            let px = text_x0 + *tx - sx;
                            if px > w {
                                continue;
                            }
                            p.text(
                                font,
                                (px, r.y + text_y_off),
                                &self.buf.line(r.buf_line)[slice.clone()],
                                *color,
                            );
                        }
                        for &(x0, x1) in &r.tab_markers {
                            let pad = (m.cell * 0.3).min((x1 - x0) * 0.15);
                            let left = text_x0 + x0 - sx + pad;
                            let right = text_x0 + x1 - sx - pad;
                            if right < gutter_w || left > w {
                                continue;
                            }
                            let y = r.y + line_h * 0.5;
                            let head = (m.cell * 0.35).min((right - left) * 0.4);
                            let color = muted.alpha(0.7);
                            p.line((left, y), (right, y), 1.0, color);
                            p.line((right - head, y - head), (right, y), 1.0, color);
                            p.line((right - head, y + head), (right, y), 1.0, color);
                        }
                        if let Some(ref diag) = r.diag {
                            let col = match diag.severity {
                                DiagnosticSeverity::Error => danger,
                                DiagnosticSeverity::Warning => warn,
                            };
                            let uy = r.y + line_h - 2.0;
                            p.line(
                                (text_x0 - sx, uy),
                                (text_x0 + diag.end_x - sx, uy),
                                1.5,
                                col,
                            );
                        }
                        if let Some((chip, label)) = &r.fold_chip {
                            let x = text_x0 + chip.x - sx;
                            p.rounded(
                                Rect::new(x, r.y + chip.y, chip.w, chip.h),
                                4.0,
                                accent.alpha(0.22),
                            );
                            p.text(Font::ui(11.0), (x + 5.0, r.y + 3.0), label, accent);
                        }
                        let mut inlay_end_px: Option<f32> = None;
                        if let Some((hx, ref hint_txt)) = r.inlay_hint {
                            let px = text_x0 + hx.max(hint_column) - sx;
                            if px < w - 12.0 {
                                p.text(font, (px, r.y + text_y_off), hint_txt, pal.inlay_fg);
                                inlay_end_px = Some(px + p.measure(font, hint_txt));
                            }
                        }
                        if let Some(ref diag) = r.diag
                            && let Some((base_x, pill_w, ref label)) = diag.badge
                        {
                            let (col, icon) = match diag.severity {
                                DiagnosticSeverity::Error => (danger, IconName::Error),
                                DiagnosticSeverity::Warning => (warn, IconName::Warning),
                            };
                            let px = inlay_end_px.map_or(text_x0 + base_x - sx, |end| end + 10.0);
                            if px < w - 12.0 {
                                let pill_y = r.y + 2.0;
                                let pill_h = (line_h - 4.0).max(14.0);
                                let icon_size = 11.0;
                                p.rounded(
                                    Rect::new(px - 0.5, pill_y - 0.5, pill_w + 1.0, pill_h + 1.0),
                                    4.0,
                                    col.alpha(0.36),
                                );
                                p.rounded(
                                    Rect::new(px, pill_y, pill_w, pill_h),
                                    3.5,
                                    col.alpha(0.16),
                                );
                                p.icon(
                                    icon,
                                    Rect::new(
                                        px + 6.0,
                                        pill_y + (pill_h - icon_size) * 0.5,
                                        icon_size,
                                        icon_size,
                                    ),
                                    col,
                                );
                                p.text(
                                    Font::ui(11.0),
                                    (px + 6.0 + icon_size + 4.0, r.y + 3.0),
                                    label,
                                    col,
                                );
                            }
                        }
                    }

                    // 11. Gutter
                    p.rect(Rect::new(0.0, 0.0, gutter_w, h), gutter_bg);
                    p.line((gutter_w, 0.0), (gutter_w, h), 1.0, border);
                    for r in &rows_draw {
                        if r.y + line_h < 0.0 || r.y > h {
                            continue;
                        }
                        if let Some(ref diag) = r.diag {
                            let col = match diag.severity {
                                DiagnosticSeverity::Error => danger,
                                DiagnosticSeverity::Warning => warn,
                            };
                            p.circle((6.0, r.y + line_h * 0.5), 3.0, 6.0, col);
                        }
                        let num_str = if r.continuation {
                            "↪".to_owned()
                        } else {
                            (r.buf_line + 1).to_string()
                        };
                        let num_w = p.measure(font, &num_str);
                        let num_x = gutter_w - 18.0 - num_w;
                        let num_col = if r.buf_line == caret_line {
                            fg
                        } else if let Some(ref diag) = r.diag
                            && diag.highlight_row
                        {
                            match diag.severity {
                                DiagnosticSeverity::Error => danger,
                                DiagnosticSeverity::Warning => warn,
                            }
                        } else {
                            muted
                        };
                        p.text(font, (num_x, r.y + text_y_off), &num_str, num_col);

                        if let Some(collapsed) = r.fold_state {
                            let icon = if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            };
                            let ix = gutter_w - 14.0;
                            let iy = r.y + (line_h - 11.0) * 0.5;
                            p.icon(icon, Rect::new(ix, iy, 11.0, 11.0), muted);
                        }
                    }

                    // 12 & 13. Caret + IME preedit
                    if focused
                        && let Some(cy) = caret_vis_y
                        && cy + line_h >= 0.0
                        && cy <= h
                    {
                        let cx = text_x0 + caret_x - sx;
                        if cx >= gutter_w {
                            if caret_blink_on {
                                p.rect(Rect::new(cx, cy + 2.0, 2.0, line_h - 4.0), accent);
                            }
                            if let Some(ime) = p.ime() {
                                let pre = ime.preedit();
                                if !pre.is_empty() {
                                    let pw = p.measure(font, pre);
                                    p.rect(Rect::new(cx, cy, pw, line_h), surface);
                                    p.text(font, (cx, cy + text_y_off), pre, fg);
                                    p.line(
                                        (cx, cy + line_h - 2.0),
                                        (cx + pw, cy + line_h - 2.0),
                                        1.5,
                                        accent,
                                    );
                                }
                            }
                            p.ime_caret(Rect::new(cx, cy, 2.0, line_h));
                        }
                    }

                    // 14a. Interactive Hover Bookmark Card
                    if let (Some(hd), Some(hb)) = (&hover_draw, &computed_hitbox) {
                        let cr = hb.card_rect;
                        let ui_font = Font::ui(13.0);
                        let title_font = Font::mono(13.0).bold();
                        let btn_font = Font::ui(11.5);
                        let row_h = 18.0f32;

                        // Shadow + border + surface
                        p.rounded(
                            Rect::new(cr.x + 2.0, cr.y + 3.0, cr.w, cr.h),
                            7.0,
                            pal.card_shadow,
                        );
                        p.rounded(
                            Rect::new(cr.x - 1.0, cr.y - 1.0, cr.w + 2.0, cr.h + 2.0),
                            7.0,
                            border,
                        );
                        p.rounded(cr, 6.0, surface);
                        // Accent left strip for bookmark polish
                        p.rounded(Rect::new(cr.x, cr.y, 3.0, cr.h), 2.0, accent);

                        p.text(title_font, (cr.x + 11.0, cr.y + 7.0), &hd.title, accent);
                        p.line(
                            (cr.x + 10.0, cr.y + 27.0),
                            (cr.x + cr.w - 10.0, cr.y + 27.0),
                            1.0,
                            border,
                        );

                        for (li, (txt, st)) in hd.lines.iter().enumerate() {
                            let col = match st {
                                CardStyle::Normal => fg,
                                CardStyle::Muted => muted,
                                CardStyle::Accent => accent,
                                CardStyle::Warn => warn,
                            };
                            p.text(
                                ui_font,
                                (cr.x + 11.0, cr.y + 32.0 + (li as f32) * row_h),
                                txt,
                                col,
                            );
                        }

                        if hd.map_height > 0.0
                            && let Some(grid) = grid
                        {
                            let rect = Rect::new(
                                cr.x + 11.0,
                                cr.y + 36.0 + hd.lines.len() as f32 * row_h,
                                cr.w - 22.0,
                                hd.map_height - 6.0,
                            );
                            dungeon_map::paint(p, grid, rect, pal, false, None);
                        }

                        // Action pills in card footer
                        if let Some((er, _)) = &hb.edit_rect {
                            p.rounded(*er, 4.0, pal.pill_primary_bg);
                            p.text(btn_font, (er.x + 7.0, er.y + 3.0), hb.labels[0], accent);
                        }
                        if let Some((cpr, _)) = &hb.copy_rect {
                            p.rounded(*cpr, 4.0, pal.pill_secondary_bg);
                            p.text(btn_font, (cpr.x + 7.0, cpr.y + 3.0), hb.labels[1], fg);
                        }
                        if let Some(jr) = hb.jump_rect {
                            p.rounded(jr, 4.0, pal.pill_secondary_bg);
                            p.text(btn_font, (jr.x + 7.0, jr.y + 3.0), hb.labels[2], fg);
                        }
                    }

                    // 14b. Completion popup
                    if let Some(comp) = completion_draw
                        && !comp.items.is_empty()
                    {
                        let show_n = comp.items.len().min(8);
                        let item_h = super::COMPLETION_ROW_H;
                        let pop_w = 380.0f32.min((w - gutter_w - 16.0).max(180.0));
                        let pop_h = (show_n as f32) * item_h + 8.0;
                        let base_y = caret_vis_y.unwrap_or(24.0);
                        let px = (text_x0 + caret_x - sx)
                            .clamp(gutter_w + 4.0, (w - pop_w - 8.0).max(gutter_w + 4.0));
                        let mut py = base_y + line_h + 2.0;
                        if py + pop_h > h - 4.0 {
                            py = (base_y - pop_h - 2.0).max(4.0);
                        }
                        p.rounded(
                            Rect::new(px - 1.0, py - 1.0, pop_w + 2.0, pop_h + 2.0),
                            6.0,
                            border,
                        );
                        let popup = Rect::new(px, py, pop_w, pop_h);
                        completion_rect = Some(popup);
                        p.rounded(popup, 5.0, surface);
                        for slot in 0..show_n {
                            let idx = comp.scroll + slot;
                            if idx >= comp.items.len() {
                                break;
                            }
                            let iy = py + 4.0 + (slot as f32) * item_h;
                            if idx == comp.selected {
                                p.rounded(
                                    Rect::new(px + 3.0, iy, pop_w - 6.0, item_h),
                                    4.0,
                                    accent.alpha(0.25),
                                );
                            }
                            let (ref tag, ref note) = comp.items[idx];
                            let tag_disp = format!("[{tag}]");
                            p.text(font, (px + 8.0, iy + 3.0), &tag_disp, accent);
                            let tw = p.measure(font, &tag_disp);
                            if !note.is_empty() && tw + 20.0 < pop_w {
                                p.text(Font::ui(12.0), (px + 14.0 + tw, iy + 4.0), note, muted);
                            }
                        }
                    }
                });
            canvas_resp = Some(resp);
            if max_sx > 0.0 {
                ui.slider(&mut scroll_x, 0.0f32..=max_sx)
                    .w_fill()
                    .aria_label("编辑器水平滚动")
                    .tooltip("拖动以横向查看长行，也可使用 Shift+滚轮");
            }
        });

        self.scroll_x = scroll_x;
        self.hover_hitbox = computed_hitbox;
        self.completion_rect = completion_rect;
        canvas_resp.expect("editor canvas built")
    }

    pub(super) fn render_minimap(
        &mut self,
        ui: &mut Ui<'_>,
        pal: EditorPalette,
        line_h: f32,
        all_diags: &[(usize, DiagnosticSeverity)],
    ) {
        let total = self.buf.line_count().max(1);
        let step = (total / 400).max(1);
        if self.minimap_cache.0 != self.version || self.minimap_cache.1 != step {
            let summaries: Vec<(usize, usize, TokenKind)> = (0..total)
                .step_by(step)
                .map(|i| {
                    let s = self.buf.line(i);
                    let indent = s
                        .bytes()
                        .take_while(|&b| b == b'\t' || b == b' ')
                        .count()
                        .min(16);
                    let len = s.trim().chars().take(70).count();
                    let in_str = self.states.get(i).copied().unwrap_or(false);
                    let (toks, _) = tokenize_line(s, in_str);
                    let kind = toks
                        .iter()
                        .find(|t| t.kind != TokenKind::Text)
                        .map(|t| t.kind)
                        .unwrap_or(TokenKind::Text);
                    (indent, len, kind)
                })
                .collect();
            self.minimap_cache = (self.version, step, summaries);
        }
        let cached_rows = &self.minimap_cache.2;

        let vis_top = self.minimap_line_at((self.scroll_y / line_h).max(0.0));
        let vis_bottom = self.minimap_line_at((self.scroll_y + self.last_rect.h) / line_h);
        let vis_span = (vis_bottom - vis_top).max(0.1);
        let vis_total = total as f32;
        let find_matches = &self.find.matches;

        let resp = ui.canvas(MINIMAP_WIDTH, Sizing::FILL).paint(|p| {
            let (w, h) = p.size();
            p.rect(Rect::new(0.0, 0.0, w, h), pal.minimap_bg);
            p.line((0.0, 0.0), (0.0, h), 1.0, pal.border);

            let ppl = (h / (total as f32)).min(3.0);
            for (k, &(indent, len, kind)) in cached_rows.iter().enumerate() {
                if len == 0 {
                    continue;
                }
                let line_i = k * step;
                let y = (line_i as f32) * ppl;
                if y > h {
                    break;
                }
                let x = 4.0 + (indent as f32) * 1.5;
                let bw = ((len as f32) * 1.0).min((w - x - 4.0).max(2.0));
                p.rect(
                    Rect::new(x, y, bw, ppl.max(1.2)),
                    pal.token(kind).alpha(0.65),
                );
            }

            let mut remaining = find_matches.as_slice();
            while let Some((line, _)) = remaining.first() {
                let y = (*line as f32) * ppl;
                if y > h {
                    break;
                }
                p.rect(Rect::new(w - 6.0, y, 5.0, 2.0), pal.warn);
                // Skip hits already covered by this marker, including hits on the same line.
                let rest = &remaining[1..];
                remaining =
                    &rest[rest.partition_point(|(line, _)| (*line as f32) * ppl < y + 2.0)..];
            }
            let mut diag_slice = all_diags;
            while let Some(&(dl, sev)) = diag_slice.first() {
                let y = (dl as f32) * ppl;
                if y > h {
                    break;
                }
                // If multiple diagnostics fall into the same 2.5px band, prefer Error color.
                let next_idx =
                    diag_slice[1..].partition_point(|&(line, _)| (line as f32) * ppl < y + 2.5) + 1;
                let has_error = sev == DiagnosticSeverity::Error
                    || diag_slice[..next_idx]
                        .iter()
                        .any(|&(_, s)| s == DiagnosticSeverity::Error);
                let col = if has_error { pal.danger } else { pal.warn };
                p.rect(Rect::new(w - 6.0, y, 5.0, 2.5), col);
                diag_slice = &diag_slice[next_idx..];
            }

            let frac_top = (vis_top / vis_total).clamp(0.0, 1.0);
            let frac_h = (vis_span / vis_total).clamp(0.03, 1.0);
            let map_h = ((total as f32) * ppl).min(h);
            let vy = frac_top * map_h;
            let vh = (frac_h * map_h).max(16.0);
            p.rect(Rect::new(1.0, vy, w - 1.0, vh), pal.minimap_viewport);
        });

        let inp = ui.input();
        if resp.pressed() {
            self.minimap_drag = true;
        }
        if inp.released {
            self.minimap_drag = false;
        }
        if self.minimap_drag
            && inp.down
            && let Some((_, py)) = inp.pointer
        {
            let r = resp.rect();
            if r.h > 1.0 {
                let map_h = (total as f32 * 3.0).min(r.h);
                let frac = ((py - r.y) / map_h).clamp(0.0, 1.0);
                let target_vis = self.display_row_at_minimap(frac * total as f32);
                self.scroll_y = (target_vis * line_h - self.last_rect.h * 0.5).max(0.0);
                ui.request_repaint();
            }
        }
    }
}

fn compute_hover_hitbox(
    ui: &Ui<'_>,
    hd: &mut PreparedHover,
    m: EditorMetrics,
    card_w: f32,
    view_w: f32,
    view_h: f32,
) -> HoverCardHitbox {
    let row_h = 18.0f32;
    let has_jump = hd.can_jump_pair || hd.archive_link.is_some();
    let has_footer = hd.tag_norm.is_some() || hd.copy_text.is_some() || has_jump;
    let footer_h = if has_footer { 28.0 } else { 0.0 };
    let card_h = 30.0 + (hd.lines.len() as f32) * row_h + 10.0 + footer_h + hd.map_height;

    let mut cx = hd.anchor.0.clamp(
        m.gutter_w + 4.0,
        (view_w - card_w - 8.0).max(m.gutter_w + 4.0),
    );
    // Never cover the following value if there is space on either side.
    // At the top of the file reserve one full visual row on the way down.
    let above = hd.anchor.1 - card_h - 4.0;
    let below = hd.anchor.1 + 2.0 * m.line_h + 4.0;
    let cy = if above >= 6.0 {
        above
    } else {
        below
            .min(view_h - 6.0 - card_h)
            .max(hd.anchor.1 + m.line_h + 2.0)
    };
    if cx + card_w > view_w - 4.0 {
        cx = (view_w - card_w - 4.0).max(4.0);
    }

    let btn_font = Font::ui(11.5);
    let actions = [hd.tag_norm.is_some(), hd.copy_text.is_some(), has_jump];
    let widths = |labels: [&str; 3]| {
        std::array::from_fn::<_, 3, _>(|i| {
            if actions[i] {
                ui.font_system().measure(btn_font, labels[i]) + 14.0
            } else {
                0.0
            }
        })
    };
    let copy_label = if hd.path_card {
        "复制路径"
    } else {
        "复制注释"
    };
    let (jump_label, short_jump) = match hd.archive_link {
        Some(ArchiveLink::File(_)) => ("打开文件", "打开"),
        Some(ArchiveLink::Directory(_)) => ("定位目录", "定位"),
        Some(ArchiveLink::ImageDirectory(_)) => ("查看 NPK", "NPK"),
        None => ("F12 配对", "配对"),
    };
    let mut labels = ["编辑书签", copy_label, jump_label];
    let mut sizes = widths(labels);
    let gaps = actions.iter().filter(|&&a| a).count().saturating_sub(1) as f32 * 6.0;
    if sizes.iter().sum::<f32>() + gaps > card_w - 22.0 {
        labels = ["编辑", "复制", short_jump];
        sizes = widths(labels);
    }
    let mut bx = cx + 11.0;
    let button = |width: f32| {
        let rect = Rect::new(bx, cy + card_h - 27.0, width, 21.0);
        if width == 0.0 || rect.right() > cx + card_w - 11.0 || rect.bottom() > view_h {
            return None;
        }
        bx = rect.right() + 6.0;
        Some(rect)
    };
    let [edit, copy, jump_rect] = sizes.map(button);
    let edit_rect = edit.zip(hd.tag_norm.take());
    let copy_rect = copy.zip(hd.copy_text.take());
    let archive_link = jump_rect.and_then(|_| hd.archive_link.take());

    HoverCardHitbox {
        card_rect: Rect::new(cx, cy, card_w, card_h),
        labels,
        edit_rect,
        copy_rect,
        jump_rect,
        archive_link,
    }
}

fn is_indent(b: u8) -> bool {
    matches!(b, b' ' | b'\t')
}

fn word_matches<'a>(
    text: &'a str,
    word: &'a str,
    window: Range<usize>,
) -> impl Iterator<Item = Range<usize>> + 'a {
    let is_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let margin = word.len() - 1;
    let from = text.floor_char_boundary(window.start.saturating_sub(margin));
    let to = text.ceil_char_boundary(window.end.saturating_add(margin).min(text.len()));
    text[from..to]
        .match_indices(word)
        .filter_map(move |(offset, _)| {
            let start = from + offset;
            let end = start + word.len();
            (start < window.end
                && end > window.start
                && !text[..start].chars().next_back().is_some_and(is_word)
                && !text[end..].chars().next().is_some_and(is_word))
            .then_some(start..end)
        })
}

/// Measure sorted highlight boundaries in one pass, preserving logical tab stops.
fn row_cursor(
    text: &str,
    row: VisualRow,
    tab_px: f32,
    mut measure: impl FnMut(char) -> f32,
) -> impl FnMut(usize) -> f32 {
    let mut at = row.start;
    let mut x = row.x_start;
    move |col| {
        for ch in text[at..col].chars() {
            x = if ch == '\t' {
                ((x / tab_px).floor() + 1.0) * tab_px
            } else {
                x + measure(ch)
            };
        }
        at = col;
        x - row.x_start
    }
}

fn wrap_text_px(
    text: &str,
    max_px: f32,
    limit: usize,
    mut measure: impl FnMut(&str) -> f32,
) -> Vec<String> {
    let mut out = Vec::new();
    // Preview only the visible lines, not the whole (possibly very long) comment.
    for raw_line in text.lines() {
        if raw_line.is_empty() {
            continue;
        }
        let mut cur = String::new();
        for ch in raw_line.chars() {
            cur.push(ch);
            if cur.len() > ch.len_utf8() && measure(&cur) > max_px {
                cur.pop();
                out.push(std::mem::take(&mut cur));
                if out.len() == limit {
                    return out;
                }
                cur.push(ch);
            }
        }
        if !cur.is_empty() {
            out.push(cur);
            if out.len() == limit {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::ThemeId;
    use cpui::{App, Context, Offscreen};

    #[test]
    fn inlays_align_without_following_overlong_paths() {
        let starts = [90.0_f32, 240.0, 530.0];
        let aligned = |width| {
            let column = inlay_column(starts.into_iter(), width);
            starts.map(|x| x.max(column))
        };
        assert_eq!(aligned(900.0), [530.0; 3]);
        assert_eq!(aligned(500.0), [240.0, 240.0, 530.0]);
        assert_eq!(aligned(100.0), starts);
    }

    struct CanvasHarness {
        editor: CodeEditor,
        theme: ThemeId,
        spans: Vec<Rect>,
    }

    impl App for CanvasHarness {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            let font = Font::mono(self.editor.font_size);
            let fm = ui.font_system().metrics(font);
            let m = EditorMetrics {
                font,
                cell: fm.cell.max(6.5),
                line_h: (fm.ascent + fm.descent + 6.0).round().max(16.0),
                gutter_w: 60.0,
            };
            self.editor
                .prepare_visual_rows(ui, m, self.editor.last_rect.w);
            self.spans.clear();
            for (line, text) in self.editor.lines().to_vec().iter().enumerate() {
                for (col, _) in text.match_indices('\t') {
                    let x0 = self.editor.x_of(ui, m, line, col);
                    let x1 = self.editor.x_of(ui, m, line, col + 1);
                    let index = self
                        .editor
                        .visual_row_index(crate::core::script::buffer::Pos::new(line, col))
                        .unwrap();
                    let row = self.editor.visual_rows[index];
                    assert_eq!(
                        self.editor.col_in_visual_row(ui, m, row, x0 - row.x_start),
                        col
                    );
                    assert_eq!(
                        self.editor.col_in_visual_row(ui, m, row, x1 - row.x_start),
                        col + 1
                    );
                    self.spans.push(Rect::new(
                        m.gutter_w + 6.0 + x0 - self.editor.scroll_x,
                        line as f32 * m.line_h,
                        x1 - x0,
                        m.line_h,
                    ));
                }
            }
            let ctx = EditorCtx {
                palette: self.theme.editor_palette(&ui.theme()),
                hover: &|target, _, _| match target {
                    HoverTarget::Tag { norm, raw, .. } => Some(super::super::HoverCard {
                        title: raw.clone(),
                        lines: vec![("说明".into(), CardStyle::Normal)],
                        tag_norm: Some(norm.clone()),
                        copy_text: Some("说明".into()),
                        can_jump_pair: true,
                        archive_link: None,
                    }),
                    _ => None,
                },
                tag_summary: &|_, _| None,
                completions: &|_, _| Vec::new(),
                resolve_path: &|_, _| None,
                lst_entries: None,
                status_note: None,
            };
            let diagnostics = self.editor.diagnostic_index.clone();
            let resp = self.editor.render_editor_canvas(
                ui,
                &ctx,
                m,
                0,
                &diagnostics.by_line,
                CanvasMode::Editor(&mut |_| None),
            );
            self.editor.last_rect = resp.rect();
        }
    }

    #[test]
    fn hover_highlight_does_not_remeasure_the_long_prefix_on_repaint() {
        use super::super::{CHAR_MEASURES, MediaHoverFrames};
        let theme = ThemeId::ALL[0];
        let mut app = CanvasHarness {
            editor: CodeEditor::new(),
            theme,
            spans: Vec::new(),
        };
        let prefix = "x".repeat(8192);
        let reference = "`动作.ani`";
        app.editor
            .set_text(format!("{prefix}{reference} tail"), false);
        app.editor.word_wrap = false;
        app.editor.scroll_x = f32::MAX;
        let mut ctx = Context::new(theme.cpui_theme(false));
        let mut target = Offscreen::new(560.0, 230.0, 1.25).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let mut measure = |app: &mut CanvasHarness| {
            CHAR_MEASURES.set(0);
            ctx.frame(&mut target, app);
            CHAR_MEASURES.get()
        };
        let baseline = measure(&mut app);
        assert!(baseline >= prefix.len());
        app.editor.force_hover_for_preview(
            HoverTarget::MediaRef {
                raw: "动作.ani".into(),
                frames: MediaHoverFrames::Adjacent(None),
                line: 0,
                range: prefix.len()..prefix.len() + reference.len(),
            },
            (320.0, 0.0),
        );
        assert_eq!(measure(&mut app), baseline);
    }

    #[test]
    fn wrapped_media_highlights_stay_between_the_surrounding_tabs() {
        let theme = ThemeId::ALL[0];
        let mut app = CanvasHarness {
            editor: CodeEditor::new(),
            theme,
            spans: Vec::new(),
        };
        let raw = "动画/very_long_animation_name_for_multiple_rows.ani";
        let text = format!("前缀\t'{raw}'\tend");
        let range = text.find('\'').unwrap()..text.rfind('\'').unwrap() + 1;
        app.editor.set_text(text, false);
        app.editor.word_wrap = true;
        let mut ctx = Context::new(theme.cpui_theme(false));
        let mut target = Offscreen::new(222.0, 280.0, 1.0).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let before = target.snapshot().pixels.clone();
        app.editor.force_hover_for_preview(
            HoverTarget::MediaRef {
                raw: raw.into(),
                frames: super::super::MediaHoverFrames::Adjacent(None),
                line: 0,
                range: range.clone(),
            },
            (76.0, 0.0),
        );
        ctx.frame(&mut target, &mut app);
        let snap = target.snapshot();
        let rows = &app.editor.visual_rows;
        let mut hit = vec![false; rows.len()];
        let origin = 66.0; // harness gutter + canvas padding
        let left = app.spans[0].right();
        let right = app.spans[1].x;
        for (i, (&a, &b)) in before.iter().zip(&snap.pixels).enumerate() {
            if a == b {
                continue;
            }
            let y = (i / snap.width as usize) as f32;
            let index = (y / app.spans[0].h) as usize;
            let row = rows[index];
            let x = (i % snap.width as usize) as f32 + row.x_start;
            assert!(
                x >= left.max(origin + row.x_start) - 1.0
                    && x <= right.min(origin + row.x_end) + 1.0,
                "highlight outside quoted path: {x} on {row:?}"
            );
            hit[index] = true;
        }
        assert!(hit.iter().filter(|&&v| v).count() > 1);
        for (row, painted) in rows.iter().zip(hit) {
            assert_eq!(painted, row.start < range.end && row.end > range.start);
        }
    }

    #[test]
    fn compact_hover_actions_fit_inside_the_painted_card() {
        let theme = ThemeId::ALL[0];
        let mut app = CanvasHarness {
            editor: CodeEditor::new(),
            theme,
            spans: Vec::new(),
        };
        app.editor.set_text("[tag]".into(), false);
        app.editor.force_hover_for_preview(
            HoverTarget::Tag {
                raw: "[tag]".into(),
                norm: "tag".into(),
                line: 0,
                range: 0..5,
            },
            (78.0, 0.0),
        );
        let mut ctx = Context::new(theme.cpui_theme(false));
        let mut target = Offscreen::new(180.0, 220.0, 1.0).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let hb = app.editor.hover_hitbox.as_ref().unwrap();
        let card = hb.card_rect;
        for action in [
            hb.edit_rect.as_ref().unwrap().0,
            hb.copy_rect.as_ref().unwrap().0,
            hb.jump_rect.unwrap(),
        ] {
            assert!(
                action.x >= card.x && action.right() <= card.right(),
                "{action:?} outside {card:?}"
            );
            assert!(action.y >= card.y && action.bottom() <= card.bottom());
        }
    }

    #[test]
    fn card_wrapping_stops_measuring_at_the_visible_line_limit() {
        let mut calls = 0;
        let text = format!("开头\r\n\n{}", "中文".repeat(4096));
        let wrapped = wrap_text_px(&text, 3.0, 3, |s| {
            calls += 1;
            s.chars().count() as f32
        });
        assert_eq!(wrapped, ["开头", "中文中", "文中文"]);
        assert!(calls < 10, "measured hidden text {calls} times");
    }

    #[test]
    fn visible_word_matches_include_wrap_edges_but_not_substrings() {
        let text = "中文 中文_中文 中文";
        for (start, _) in text.char_indices() {
            let end = start + text[start..].chars().next().unwrap().len_utf8();
            let actual: Vec<_> = word_matches(text, "中文", start..end).collect();
            let expected: Vec<_> = [0..6, text.len() - 6..text.len()]
                .into_iter()
                .filter(|r| r.end > start && r.start < end)
                .collect();
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn diagnostics_keep_first_message_and_invalidate_on_document_changes() {
        let mut editor = CodeEditor::new();
        editor.set_text("a\nb".into(), false);
        editor.set_diagnostics(vec![
            (1, "first".into()),
            (0, "other".into()),
            (1, "second".into()),
        ]);
        let previous = editor.diagnostic_index.clone();
        assert_eq!(
            previous.lines,
            [
                (0, DiagnosticSeverity::Error),
                (1, DiagnosticSeverity::Error),
                (1, DiagnosticSeverity::Error),
            ]
        );
        assert_eq!(previous.by_line[&1].message, "first");
        editor.set_text("new".into(), false);
        assert!(editor.diagnostic_index.by_line.is_empty());
        assert_eq!(previous.lines.len(), 3);
    }

    #[test]
    fn lint_diagnostics_highlight_row_and_paint_inline_badge() {
        use super::super::LineDiagnostic;

        let theme = ThemeId::ZedOneDark;
        let mut app = CanvasHarness {
            editor: CodeEditor::new(),
            theme,
            spans: Vec::new(),
        };
        app.editor
            .set_text("1\t`coin.stk`\n13\t`AAA/BBB.stk`\n".into(), false);
        let mut ctx = Context::new(theme.cpui_theme(false));
        let mut target = Offscreen::new(640.0, 220.0, 1.0).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let baseline = target.snapshot().pixels.clone();

        app.editor.set_lint_diagnostics(vec![LineDiagnostic {
            line: 1,
            severity: DiagnosticSeverity::Error,
            message: "不存在的注册信息：PVF 中未找到 stackable/aaa/bbb.stk".into(),
            highlight_row: true,
            inline_badge: Some("不存在的注册物品".into()),
        }]);
        ctx.frame(&mut target, &mut app);
        let snap = target.snapshot();
        assert_ne!(baseline, snap.pixels);

        // Clearing lint diagnostics restores the exact original pixels.
        app.editor.set_lint_diagnostics(Vec::new());
        ctx.frame(&mut target, &mut app);
        assert_eq!(baseline, target.snapshot().pixels);
    }

    #[test]
    fn closing_find_suppresses_caret_word_highlights_until_editor_selection() {
        let theme = ThemeId::ALL[0];
        let mut app = CanvasHarness {
            editor: CodeEditor::new(),
            theme,
            spans: Vec::new(),
        };
        app.editor.set_text("marker\nmarker".into(), false);
        app.editor.highlight_query("marker");
        app.editor.jump_find_match(true);
        assert_eq!(
            app.editor.cursor_snapshot().selected_text.as_deref(),
            Some("marker")
        );

        let mut ctx = Context::new(theme.cpui_theme(false));
        let mut target = Offscreen::new(600.0, 280.0, 1.0).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }

        let caret = app.editor.caret();
        app.editor.close_find();
        ctx.frame(&mut target, &mut app);
        let closed = target.snapshot().pixels.clone();
        assert_eq!(app.editor.caret(), caret);
        assert!(app.editor.sel.is_empty());
        assert!(app.editor.find.matches.is_empty());

        ctx.frame(&mut target, &mut app);
        assert_eq!(closed, target.snapshot().pixels);
        app.editor.select_range(caret, caret);
        ctx.frame(&mut target, &mut app);
        assert_ne!(closed, target.snapshot().pixels);
    }

    #[test]
    fn tab_markers_paint_only_real_tabs_without_changing_text_or_hit_testing() {
        let text = "\t1\t22\t\t3\n \t`名字\t剑\t한글\tかな`\n// 注释\t123\n\t\n    4  5";
        for theme in ThemeId::ALL {
            for (font_size, scale, scroll_x) in [
                (10.0, 1.0, 0.0),
                (13.0, 1.0, 0.0),
                (14.0, 1.25, 0.0),
                (22.0, 1.5, 13.0),
                (15.0, 1.75, 0.0),
            ] {
                let mut app = CanvasHarness {
                    editor: CodeEditor::new(),
                    theme,
                    spans: Vec::new(),
                };
                app.editor.set_text(text.into(), false);
                app.editor.word_wrap = false;
                app.editor.font_size = font_size;
                app.editor.scroll_x = scroll_x;
                app.editor.show_tab_markers = false;
                let mut ctx = Context::new(theme.cpui_theme(false));
                let mut target = Offscreen::new(800.0, 300.0, scale).expect("offscreen");
                for _ in 0..3 {
                    ctx.frame(&mut target, &mut app);
                }
                let before = target.snapshot().pixels.clone();
                app.editor.show_tab_markers = true;
                ctx.frame(&mut target, &mut app);
                let snap = target.snapshot();
                if font_size == 13.0
                    && let Some(dir) = std::env::var_os("ARAD_TAB_MARKER_SNAPSHOTS")
                {
                    let rgba: Vec<u8> = snap
                        .pixels
                        .iter()
                        .flat_map(|px| [(px >> 16) as u8, (px >> 8) as u8, *px as u8, 255])
                        .collect();
                    let png = crate::core::media::encode_rgba_png(snap.width, snap.height, &rgba)
                        .expect("encode preview");
                    let dir = std::path::PathBuf::from(dir);
                    std::fs::create_dir_all(&dir).expect("preview directory");
                    std::fs::write(dir.join(format!("{}.png", theme.id_str())), png)
                        .expect("write preview");
                }
                let mut hits = vec![0; app.spans.len()];
                for (index, (&off, &on)) in before.iter().zip(&snap.pixels).enumerate() {
                    if off == on {
                        continue;
                    }
                    let x = (index % snap.width as usize) as f32 / scale;
                    let y = (index / snap.width as usize) as f32 / scale;
                    let span = app
                        .spans
                        .iter()
                        .position(|r| {
                            x >= r.x - 1.0 && x <= r.right() + 1.0 && y >= r.y && y < r.bottom()
                        })
                        .expect("toggle must only alter pixels inside actual tabs");
                    hits[span] += 1;
                }
                assert!(
                    hits.iter().all(|&count| count > 0),
                    "missing arrows: {hits:?}"
                );
                app.editor.show_tab_markers = false;
                ctx.frame(&mut target, &mut app);
                assert_eq!(before, target.snapshot().pixels);
                assert_eq!(app.editor.text(), text);
                assert!(!app.editor.is_dirty());
            }
        }
    }
}

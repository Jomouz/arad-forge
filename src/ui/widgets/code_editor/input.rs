// SPDX-License-Identifier: GPL-3.0-only
//! Keyboard, IME, mouse, sticky hover bookmark card, and completion input handling for `CodeEditor`.

use std::collections::HashMap;
use std::ops::Range;
use std::time::Duration;

use cpui::{CursorIcon, Key, Rect, Response, Ui};

use crate::core::catalog::normalize_tag;
use crate::core::game_data::Reference;
use crate::core::script::buffer::{EditKind, Pos, Selection};
use crate::core::script::lst::LstEntry;
use crate::core::script::paths::{
    ArchiveLink, extract_adjacent_frame_index, is_media_ref_path, looks_like_path,
    preceding_img_on_line_or_prev, quoted_media_at_col,
};
use crate::core::script::structure::Section;
use crate::core::script::syntax::{Token, TokenKind, parse_string_link};
use crate::core::script::ui_controls::{ImageRef, image_refs};

use super::layout::VisualRow;
use super::types::{CompletionState, EditorCtx, EditorOutput, HoverTarget, MediaHoverFrames};
use super::{BlockDrag, CodeEditor, EditorMetrics, LineDiagEntry, PointerSelection};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PopupAction {
    Edit,
    Copy,
    Jump,
    Complete(usize),
}

pub(super) enum ReferenceAction {
    Play(String),
    Record(Reference),
    Follow(ArchiveLink),
}

pub(super) struct InputFrame<'a> {
    pub m: EditorMetrics,
    pub now_ms: u64,
    pub previous_card: Option<Rect>,
    pub diag_map: &'a HashMap<usize, LineDiagEntry>,
}

impl CodeEditor {
    pub(super) fn handle_canvas_input(
        &mut self,
        ui: &mut Ui<'_>,
        resp: &Response,
        ctx: &EditorCtx<'_>,
        frame: &InputFrame<'_>,
        output: &mut EditorOutput,
    ) {
        let m = frame.m;
        let now_ms = frame.now_ms;
        let rect = resp.rect();
        let shift = ui.input().shift;
        let ctrl = ui.input().command;
        self.hover_ctrl_down = ctrl;
        let scroll_y_delta = ui.input().scroll;
        let scroll_x_delta = ui.input().scroll_x;
        let pointer = ui.input().pointer;
        let scrolling = scroll_y_delta != 0.0 || scroll_x_delta != 0.0;
        let cancelled = scrolling || ui.input().cancel || ui.input().secondary;
        // A new press also belongs to the last displayed view, not a replacement row.
        let moved = self.canvas_moved();
        let press_started =
            !cancelled && !moved && ui.input().pressed && (resp.pressed() || resp.clicked());
        let block_modifier = ctrl && shift;
        let mut interacted = false;

        // Scroll synchronization, caret reveal and layout changes need not send a wheel event.
        if self.hover_view_changed() {
            // The canvas origin is only known after painting the card.
            if self.hover_hitbox.is_some() {
                ui.request_repaint();
            }
            self.dismiss_hover(pointer.filter(|_| ui.input().down || ui.input().released));
            self.popup_press = None;
        }
        if cancelled
            || ui.input().pressed
            || (!ui.input().down && !resp.clicked())
            || !ui.input().keys.is_empty()
        {
            self.popup_press = None;
            self.hover.reference_press = None;
        }
        if self.active_hover_target(now_ms).is_some()
            && (ui.key_pressed_on(resp, Key::Escape)
                || (resp.hovered() && ui.key_pressed(Key::Escape)))
        {
            self.dismiss_hover(pointer);
            ui.request_repaint();
            return;
        }

        // 1. IME / typed / pasted text (with auto-closing `[` and `` ` ``)
        if let Some(ime) = ui.ime_on(resp) {
            let txt = ime.text().to_owned();
            let pasted = ime.pasted();
            if !txt.is_empty() && !self.read_only {
                self.finish_block_drag(ui, m);
                self.insert_typed_smart(&txt, pasted, now_ms);
                interacted = true;
                if txt == "[" || self.completion.is_some() {
                    self.trigger_completion(ctx);
                }
            }
        }

        // 2. Keyboard shortcuts when focused
        if resp.focused() {
            if !ui.input().keys.is_empty() {
                self.finish_block_drag(ui, m);
                self.pointer_selection = None;
            }
            if self.completion.is_some() {
                if ui.key_pressed_on(resp, Key::Down) {
                    if let Some(ref mut c) = self.completion
                        && !c.items.is_empty()
                    {
                        c.selected = (c.selected + 1) % c.items.len();
                        if c.selected >= c.scroll + 8 {
                            c.scroll = c.selected - 7;
                        } else if c.selected < c.scroll {
                            c.scroll = c.selected;
                        }
                    }
                    ui.request_repaint();
                    return;
                }
                if ui.key_pressed_on(resp, Key::Up) {
                    if let Some(ref mut c) = self.completion
                        && !c.items.is_empty()
                    {
                        c.selected = (c.selected + c.items.len() - 1) % c.items.len();
                        if c.selected < c.scroll {
                            c.scroll = c.selected;
                        } else if c.selected >= c.scroll + 8 {
                            c.scroll = c.selected - 7;
                        }
                    }
                    ui.request_repaint();
                    return;
                }
                if ui.key_pressed_on(resp, Key::Enter) || ui.key_pressed_on(resp, Key::Tab) {
                    self.accept_completion(now_ms);
                    ui.request_repaint();
                    return;
                }
                if ui.key_pressed_on(resp, Key::Escape) {
                    self.completion = None;
                    ui.request_repaint();
                    return;
                }
                // Do not keep a replacement range after moving or undoing past it.
                if ui
                    .input()
                    .keys
                    .iter()
                    .any(|key| !matches!(key, Key::Backspace | Key::Copy))
                {
                    self.completion = None;
                    ui.request_repaint();
                }
            }

            if ui.key_pressed_on(resp, Key::Left) {
                let next = if !shift && !self.sel.is_empty() {
                    self.sel.range().0
                } else {
                    self.buf.prev_pos(self.sel.caret)
                };
                self.move_caret(next, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Right) {
                let next = if !shift && !self.sel.is_empty() {
                    self.sel.range().1
                } else {
                    self.buf.next_pos(self.sel.caret)
                };
                self.move_caret(next, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::WordLeft) {
                let prev = self.buf.prev_pos(self.sel.caret);
                let wr = self.buf.word_range_at(prev);
                let target = if wr.start < self.sel.caret.col && prev.line == self.sel.caret.line {
                    Pos::new(prev.line, wr.start)
                } else {
                    prev
                };
                self.move_caret(target, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::WordRight) {
                let cur = self.sel.caret;
                let wr = self.buf.word_range_at(cur);
                let target = if wr.end > cur.col {
                    Pos::new(cur.line, wr.end)
                } else {
                    self.buf.next_pos(cur)
                };
                self.move_caret(target, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Up) {
                self.move_vertical(ui, m, -1, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Down) {
                self.move_vertical(ui, m, 1, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::PageUp) {
                let rows = ((rect.h / m.line_h).floor() as isize).max(1);
                self.move_vertical(ui, m, -rows, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::PageDown) {
                let rows = ((rect.h / m.line_h).floor() as isize).max(1);
                self.move_vertical(ui, m, rows, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Home) {
                let target = if ctrl {
                    Pos::new(0, 0)
                } else {
                    let ws = self.buf.leading_ws(self.sel.caret.line).len();
                    let col = if self.sel.caret.col == ws { 0 } else { ws };
                    Pos::new(self.sel.caret.line, col)
                };
                self.move_caret(target, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::End) {
                let target = if ctrl {
                    let last = self.buf.line_count().saturating_sub(1);
                    Pos::new(last, self.buf.line(last).len())
                } else {
                    Pos::new(
                        self.sel.caret.line,
                        self.buf.line(self.sel.caret.line).len(),
                    )
                };
                self.move_caret(target, shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::SelectAll) {
                let last = self.buf.line_count().saturating_sub(1);
                self.set_selection(Selection::new(
                    Pos::new(0, 0),
                    Pos::new(last, self.buf.line(last).len()),
                ));
                interacted = true;
            }
            let copy = ui.key_pressed_on(resp, Key::Copy);
            let cut = ui.key_pressed_on(resp, Key::Cut) && !self.read_only;
            if copy || cut {
                let text = self.selected_text().unwrap_or_else(|| {
                    let line = self.sel.caret.line;
                    format!(
                        "{}{}",
                        self.buf.line(line),
                        self.buf.line_ending_after(line)
                    )
                });
                ui.copy_text(text);
            }
            if cut {
                if !self.replace_block("", now_ms) {
                    if self.sel.is_empty() {
                        self.delete_line(now_ms);
                    } else {
                        let (a, b) = self.sel.range();
                        self.apply_edit(a, b, "", EditKind::Other, now_ms);
                    }
                }
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Backspace) && !self.read_only {
                self.backspace_smart(now_ms);
                if self.completion.is_some() {
                    self.trigger_completion(ctx);
                }
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Delete) && !self.read_only {
                if !self.replace_block("", now_ms) {
                    let (a, b) = if self.sel.is_empty() {
                        (self.sel.caret, self.buf.next_pos(self.sel.caret))
                    } else {
                        self.sel.range()
                    };
                    self.apply_edit(a, b, "", EditKind::Delete, now_ms);
                }
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Enter) && !self.read_only {
                let line = self.sel.caret.line;
                let ws = self.buf.leading_ws(line).to_owned();
                let extra = self
                    .structure
                    .section_at(line)
                    .is_some_and(|s| s.close.is_some());
                let mut ins = String::from(self.buf.line_ending_after(line));
                ins.push_str(&ws);
                if extra {
                    ins.push('\t');
                }
                if !self.replace_block_active_row(&ins, now_ms) {
                    let (a, b) = self.sel.range();
                    self.apply_edit(a, b, &ins, EditKind::Other, now_ms);
                }
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Tab) && !self.read_only {
                self.indent_lines(shift, now_ms);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Undo) && self.undo() {
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Redo) && self.redo() {
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::Escape) {
                self.completion = None;
                if self.find.open {
                    self.close_find();
                } else {
                    self.set_selection(Selection::collapsed(self.sel.caret));
                }
                self.goto_open = false;
                self.symbols.open = false;
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::F3) {
                self.jump_find_match(!shift);
                interacted = true;
            }
            if ui.key_pressed_on(resp, Key::F12) {
                self.trigger_f12_jump(ctx, output);
                interacted = true;
            }
        }

        // Keys and IME can change the buffer or folds before a mouse event in the same frame.
        self.prepare_visual_rows(ui, m, rect.w.max(80.0));

        // 3. Mouse wheel & pointer interactions
        if let Some((px, py)) = pointer.filter(|&(px, py)| {
            (resp.hovered() || resp.pressed() || resp.clicked())
                && px >= rect.x
                && px <= rect.x + rect.w
                && py >= rect.y
                && py <= rect.y + rect.h
        }) {
            let lx = px - rect.x;
            let ly = py - rect.y;

            let over_completion = !interacted
                && self.completion.is_some()
                && self.completion_rect.is_some_and(|r| r.contains(lx, ly));
            if scrolling && !over_completion {
                self.completion = None;
            }
            let dismiss_hover = interacted
                || cancelled
                || block_modifier
                || self.completion.is_some()
                || self.pointer_selection.is_some();
            if dismiss_hover {
                interacted |= self.hover.dismiss(pointer);
            }
            let card = self.stable_hover_card(frame);
            let over_hover_card = !dismiss_hover && card.is_some_and(|r| r.contains(lx, ly));

            if over_completion || over_hover_card {
                self.hover.enter_card(now_ms);
                if scroll_y_delta != 0.0
                    && let Some(comp) = &mut self.completion
                {
                    let max_scroll = comp.items.len().saturating_sub(8);
                    comp.scroll = comp
                        .scroll
                        .saturating_add_signed(scroll_y_delta.signum() as isize)
                        .min(max_scroll);
                    comp.selected = comp.selected.clamp(comp.scroll, comp.scroll + 7);
                    self.popup_press = None;
                    ui.request_repaint();
                    return;
                }
                let action = self.popup_action(lx, ly);
                ui.set_cursor(if action.is_some() {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Default
                });
                if press_started {
                    self.popup_press = action;
                } else if self.popup_press != action {
                    // A drag off a button/row cancels it, even if the pointer returns.
                    self.popup_press = None;
                }
                if resp.clicked()
                    && !ui.input().down
                    && let Some(pressed) = self.popup_press.take()
                {
                    self.activate_popup(ui, pressed, now_ms, output);
                    self.dismiss_hover(pointer);
                    ui.request_repaint();
                }
                return;
            }

            if press_started && frame.previous_card.is_some_and(|r| r.contains(lx, ly)) {
                // Neither activate a replacement card nor click through the old one.
                self.dismiss_hover(pointer);
                ui.request_repaint();
                return;
            }

            let can_hover = !dismiss_hover
                && !press_started
                && !ui.input().down
                && !ui.input().released
                && self.hover.can_start(px, py);
            let clickable = if can_hover && (self.show_hover_cards || self.show_media_hover || ctrl)
            {
                self.update_pointer_hover(ui, frame, (lx, ly), card, ctx)
            } else {
                if can_hover {
                    interacted |= self.hover.dismiss(None);
                }
                false
            };
            if lx > m.gutter_w {
                ui.set_cursor(if ctrl && clickable {
                    CursorIcon::Pointer
                } else {
                    CursorIcon::Text
                });
            }

            if scrolling {
                let before = (self.scroll_x, self.scroll_y);
                self.scroll_wheel(ui);
                if before != (self.scroll_x, self.scroll_y) {
                    // Content moved under a stationary pointer. Start a fresh dwell
                    // on the next idle frame, never during the wheel gesture.
                    self.dismiss_hover(None);
                }
                interacted = true;
            }

            if press_started {
                self.dismiss_hover(pointer);
                self.completion = None;
                self.pointer_selection = None;
                let vis_idx = self.pointer_row(m, ly);
                let row = self.visual_rows[vis_idx];
                let buf_line = row.line;
                let y = ly + self.scroll_y - vis_idx as f32 * m.line_h;
                let on_row = y < m.line_h;

                if lx < m.gutter_w {
                    if on_row
                        && row.start == 0
                        && lx >= m.gutter_w - 16.0
                        && self.fold_map.contains_key(&buf_line)
                    {
                        self.toggle_fold_at_line(buf_line);
                    } else {
                        self.select_pointer_lines(buf_line, buf_line);
                        self.pointer_selection = Some(PointerSelection::Lines { anchor: buf_line });
                    }
                    interacted = true;
                } else {
                    let text_x = self.pointer_text_x(m, lx);
                    if !block_modifier
                        && self
                            .fold_chip(ui, m, row)
                            .is_some_and(|(chip, _)| chip.contains(text_x, y))
                    {
                        self.toggle_fold_at_line(buf_line);
                        interacted = true;
                    } else {
                        if block_modifier {
                            let pos =
                                Pos::new(buf_line, self.col_in_visual_row(ui, m, row, text_x));
                            self.set_selection(Selection::collapsed(pos));
                            let point = (vis_idx, text_x);
                            self.pointer_selection = Some(PointerSelection::Block(BlockDrag {
                                anchor: point,
                                end: point,
                            }));
                        } else if ctrl
                            && on_row
                            && let Some((tok, col)) = self.pointer_token(ui, m, row, lx)
                            && let Some((action, range)) =
                                self.reference_action(ctx, buf_line, col, &tok)
                            && let Some((left, right)) =
                                self.row_span(ui, m, row, range.start, range.end)
                        {
                            // Keep the visible operand, not just its possibly repeated value.
                            let x = m.gutter_w + 6.0 + left - self.scroll_x;
                            let bounds = Rect::new(x, ly - y, right - left, m.line_h);
                            self.remember_hover_view();
                            self.hover.reference_press = Some((bounds, action));
                        } else {
                            let pos = self.pos_at_visual_row(ui, m, vis_idx, text_x);
                            self.move_caret(pos, shift);
                            self.pointer_selection = Some(PointerSelection::Text {
                                start: (px, py),
                                moved: false,
                            });
                        }
                        if self.pointer_selection.is_some() {
                            self.reveal_caret = false;
                        }
                        interacted = true;
                    }
                }
            }
            if let Some((bounds, action)) = self.hover.reference_press.take()
                && ctrl
                && lx > m.gutter_w
                && bounds.contains(lx, ly)
            {
                if ui.input().down {
                    self.hover.reference_press = Some((bounds, action));
                } else if resp.clicked() {
                    match action {
                        ReferenceAction::Play(raw) => output.play_sound = Some(raw),
                        ReferenceAction::Record(link) => output.open_reference = Some(link),
                        ReferenceAction::Follow(link) => output.archive_link = Some(link),
                    }
                }
            }
        } else {
            interacted |= self.hover.dismiss(None);
        }

        self.popup_press = None;
        interacted |= self.update_pointer_selection(ui, resp, m);

        if interacted {
            self.hover_forced = None;
            ui.request_repaint();
        }
    }

    fn reference_action(
        &self,
        ctx: &EditorCtx<'_>,
        line: usize,
        col: usize,
        tok: &Token,
    ) -> Option<(ReferenceAction, Range<usize>)> {
        if let Some((entry, range)) = lst_operand(ctx.current_lst_entries(self.version), line, col)
        {
            return (ctx.resolve_path)(&entry.raw_path, true)
                .map(|link| (ReferenceAction::Follow(link), range.clone()));
        }
        let action = match tok.kind {
            TokenKind::Number => self
                .record_at(line, tok.range.start)
                .map(ReferenceAction::Record),
            TokenKind::Str => {
                if let Some(sound) = self
                    .sound_refs
                    .iter()
                    .find(|s| s.line == line && s.range == tok.range)
                {
                    Some(ReferenceAction::Play(sound.raw.clone()))
                } else {
                    let raw = self.buf.line(line)[tok.range.clone()]
                        .trim_matches('`')
                        .trim();
                    (ctx.resolve_path)(raw, false).map(ReferenceAction::Follow)
                }
            }
            _ => None,
        }?;
        Some((action, tok.range.clone()))
    }

    fn popup_action(&self, x: f32, y: f32) -> Option<PopupAction> {
        if let (Some(comp), Some(rect)) = (&self.completion, self.completion_rect) {
            let dy = y - rect.y - 4.0;
            if !(0.0..rect.h - 8.0).contains(&dy) {
                return None;
            }
            let index = comp.scroll + (dy / super::COMPLETION_ROW_H) as usize;
            return (index < comp.items.len()).then_some(PopupAction::Complete(index));
        }
        let hb = self.hover_hitbox.as_ref()?;
        if hb.edit_rect.as_ref().is_some_and(|(r, _)| r.contains(x, y)) {
            Some(PopupAction::Edit)
        } else if hb.copy_rect.as_ref().is_some_and(|(r, _)| r.contains(x, y)) {
            Some(PopupAction::Copy)
        } else if hb.jump_rect.is_some_and(|r| r.contains(x, y)) {
            Some(PopupAction::Jump)
        } else {
            None
        }
    }

    fn activate_popup(
        &mut self,
        ui: &mut Ui<'_>,
        action: PopupAction,
        now_ms: u64,
        output: &mut EditorOutput,
    ) {
        match action {
            PopupAction::Complete(index) => {
                if let Some(c) = &mut self.completion {
                    c.selected = index;
                    self.accept_completion(now_ms);
                }
            }
            PopupAction::Edit => {
                output.edit_tag_bookmark = self
                    .hover_hitbox
                    .as_mut()
                    .and_then(|hb| hb.edit_rect.take())
                    .map(|(_, norm)| norm);
            }
            PopupAction::Copy => {
                if let Some((_, txt)) = self
                    .hover_hitbox
                    .as_mut()
                    .and_then(|hb| hb.copy_rect.take())
                {
                    ui.copy_text(txt);
                    output.copy_bookmark_toast = Some("已复制到剪贴板".into());
                }
            }
            PopupAction::Jump => {
                if let Some(target) = self
                    .hover_hitbox
                    .as_mut()
                    .and_then(|hb| hb.archive_link.take())
                {
                    output.archive_link = Some(target);
                    return;
                }
                if let Some((HoverTarget::Tag { line, range, .. }, _)) =
                    self.active_hover_target(now_ms)
                    && let Some(((l1, r1), (l2, r2))) = self.structure.matching(*line, range.start)
                {
                    let (line, range) = if *line == l1 { (l2, r2) } else { (l1, r1) };
                    self.select_range(Pos::new(line, range.start), Pos::new(line, range.end));
                }
            }
        }
    }

    fn update_pointer_selection(
        &mut self,
        ui: &mut Ui<'_>,
        resp: &Response,
        m: EditorMetrics,
    ) -> bool {
        let Some(selection) = self.pointer_selection else {
            return false;
        };
        let input = ui.input();
        let done = input.released || !input.down || input.cancel;
        if done {
            self.pointer_selection = None;
        }
        let Some((px, py)) = input.pointer.filter(|_| !input.cancel) else {
            if done
                && !input.cancel
                && let PointerSelection::Block(drag) = selection
            {
                self.store_block_selection(ui, m, drag);
            }
            return done;
        };
        let rect = resp.rect();
        let lx = px - rect.x;
        let ly = py - rect.y;
        let mut scrolled = false;
        if !done {
            scrolled = self.scroll_for_pointer(m, rect, lx, ly, selection);
            if scrolled {
                ui.request_repaint_after(Duration::from_millis(16));
            }
        }
        let row_index = self.pointer_row(m, ly.clamp(0.0, rect.h));
        let row = self.visual_rows[row_index];
        let x = self.pointer_text_x(m, lx.clamp(0.0, rect.w));
        match selection {
            PointerSelection::Text { start, moved } => {
                let caret = Pos::new(row.line, self.col_in_visual_row(ui, m, row, x));
                let moved = moved || (px - start.0).abs() > 2.0 || (py - start.1).abs() > 2.0;
                if !done {
                    self.pointer_selection = Some(PointerSelection::Text { start, moved });
                }
                if moved {
                    let next = Selection::new(self.sel.anchor, caret);
                    if self.sel != next {
                        self.set_selection(next);
                        return true;
                    }
                } else if done && !ui.input().shift {
                    match resp.clicks() {
                        2 => {
                            let word = self.buf.word_range_at(caret);
                            self.set_selection(Selection::new(
                                Pos::new(caret.line, word.start),
                                Pos::new(caret.line, word.end),
                            ));
                            return true;
                        }
                        3.. => {
                            self.select_pointer_lines(caret.line, caret.line);
                            return true;
                        }
                        _ => {}
                    }
                }
            }
            PointerSelection::Lines { anchor } => {
                let previous = self.sel;
                self.select_pointer_lines(anchor, row.line);
                return scrolled || self.sel != previous;
            }
            PointerSelection::Block(mut drag) => {
                let changed = drag.end != (row_index, x);
                if changed {
                    drag.end = (row_index, x);
                    let caret = Pos::new(row.line, self.col_in_visual_row(ui, m, row, x));
                    self.set_selection(Selection::collapsed(caret));
                }
                if done {
                    self.store_block_selection(ui, m, drag);
                } else {
                    self.pointer_selection = Some(PointerSelection::Block(drag));
                }
                return changed || done || scrolled;
            }
        }
        scrolled
    }

    fn finish_block_drag(&mut self, ui: &Ui<'_>, m: EditorMetrics) {
        if let Some(PointerSelection::Block(drag)) = self.pointer_selection {
            self.pointer_selection = None;
            self.store_block_selection(ui, m, drag);
        }
    }

    fn store_block_selection(&mut self, ui: &Ui<'_>, m: EditorMetrics, drag: BlockDrag) {
        let (left, right) = drag.edges();
        if left == right {
            return;
        }
        let rows = drag.rows();
        self.block_active_row = drag.end.0 - rows.start;
        self.selection_char_count = None;
        self.block_selection.reserve(rows.len());
        let mut any_selected = false;
        for index in rows {
            let row = self.visual_rows[index];
            let start = self.col_in_visual_row(ui, m, row, left);
            let end = self.col_in_visual_row(ui, m, row, right);
            any_selected |= start < end;
            self.block_selection.push((row.line, start..end));
        }
        if !any_selected {
            self.block_selection.clear();
        }
    }

    fn pointer_row(&self, m: EditorMetrics, y: f32) -> usize {
        (((y + self.scroll_y) / m.line_h) as usize).min(self.visual_rows.len() - 1)
    }

    fn pointer_text_x(&self, m: EditorMetrics, x: f32) -> f32 {
        (x - m.gutter_w - 6.0 + self.scroll_x).max(0.0)
    }

    fn select_pointer_lines(&mut self, anchor: usize, line: usize) {
        let (a, b) = if line < anchor {
            (
                Pos::new(anchor, self.buf.line(anchor).len()),
                Pos::new(line, 0),
            )
        } else {
            (
                Pos::new(anchor, 0),
                Pos::new(line, self.buf.line(line).len()),
            )
        };
        self.set_selection(Selection::new(a, b));
    }

    fn scroll_for_pointer(
        &mut self,
        m: EditorMetrics,
        rect: Rect,
        x: f32,
        y: f32,
        selection: PointerSelection,
    ) -> bool {
        let before = (self.scroll_x, self.scroll_y);
        let max_y = (self.visual_rows.len() as f32 * m.line_h - rect.h + 3.0 * m.line_h).max(0.0);
        if y < 0.0 || y >= rect.h {
            let step = if y < 0.0 { -m.line_h } else { m.line_h };
            self.scroll_y = (self.scroll_y + step).clamp(0.0, max_y);
        }
        if !self.word_wrap && !matches!(selection, PointerSelection::Lines { .. }) {
            let max_x = (self.content_width - (rect.w - m.gutter_w - 16.0)).max(0.0);
            if x < m.gutter_w || x >= rect.w {
                let step = if x < m.gutter_w { -m.cell } else { m.cell };
                self.scroll_x = (self.scroll_x + step).clamp(0.0, max_x);
            }
        }
        before != (self.scroll_x, self.scroll_y)
    }

    fn move_caret(&mut self, target: Pos, extend: bool) {
        let pos = self.buf.clamp(target);
        let anchor = if extend { self.sel.anchor } else { pos };
        self.set_selection(Selection::new(anchor, pos));
        self.desired_x = None;
        self.reveal_caret = true;
    }

    fn move_vertical(&mut self, ui: &Ui<'_>, m: EditorMetrics, delta: isize, extend: bool) {
        self.prepare_visual_rows(ui, m, self.last_rect.w);
        let cur_vis = self.visual_row_index(self.sel.caret).unwrap_or(0);
        let dx = self.desired_x.unwrap_or_else(|| {
            self.x_of(ui, m, self.sel.caret.line, self.sel.caret.col)
                - self.visual_rows[cur_vis].x_start
        });
        let next_vis = (cur_vis as isize + delta)
            .clamp(0, self.visual_rows.len().saturating_sub(1) as isize)
            as usize;
        let pos = self.pos_at_visual_row(ui, m, next_vis, dx);
        let anchor = if extend { self.sel.anchor } else { pos };
        self.set_selection(Selection::new(anchor, pos));
        self.desired_x = Some(dx);
        self.reveal_caret = true;
    }

    fn pointer_token(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        row: VisualRow,
        lx: f32,
    ) -> Option<(Token, usize)> {
        let x = lx - (m.gutter_w + 6.0) + self.scroll_x;
        let col = self.character_in_row(ui, m, row, x)?;
        let tokens = self.line_tokens(row.line);
        let index = tokens.partition_point(|tok| tok.range.end <= col);
        let tok = tokens.get(index).filter(|tok| tok.range.contains(&col))?;
        Some((tok.clone(), col))
    }

    /// Only actual text cells are interactive. Inlays are not part of the buffer;
    /// using a clamped caret position here would extend targets into empty space.
    pub(super) fn detect_hover_target(
        &mut self,
        ui: &Ui<'_>,
        m: EditorMetrics,
        lx: f32,
        ly: f32,
        diag_map: &HashMap<usize, LineDiagEntry>,
        ctx: &EditorCtx<'_>,
    ) -> Option<(HoverTarget, (f32, f32))> {
        #[cfg(test)]
        {
            self.hover.probes += 1;
        }
        let vis_idx = ((ly + self.scroll_y) / m.line_h).floor().max(0.0) as usize;
        let row = *self.visual_rows.get(vis_idx)?;
        let buf_line = row.line;
        let row_y = (vis_idx as f32) * m.line_h - self.scroll_y;

        let row_offset = ly - row_y;
        let text_x = lx - (m.gutter_w + 6.0) + self.scroll_x;
        let over_dot = lx < 12.0 && (row_offset - m.line_h * 0.5).abs() <= 6.0;
        let row_text_w = (row.x_end - row.x_start).max(m.cell * 4.0);
        let over_underline =
            lx > m.gutter_w && row_offset >= m.line_h - 4.0 && (0.0..row_text_w).contains(&text_x);
        if let Some(diag) = diag_map.get(&buf_line) {
            let over_badge = lx > m.gutter_w
                && diag.inline_badge.is_some()
                && row.end == self.buf.line(buf_line).len()
                && text_x >= row.x_end - row.x_start + 8.0;
            if over_dot || over_underline || over_badge {
                let anchor_x = if over_badge {
                    (lx - 12.0).max(m.gutter_w + 8.0)
                } else {
                    m.gutter_w + 8.0
                };
                return Some((
                    HoverTarget::Diagnostic {
                        msg: diag.message.clone(),
                    },
                    (anchor_x, row_y),
                ));
            }
        }
        if lx <= m.gutter_w {
            return None;
        }
        let (tok, col) = self.pointer_token(ui, m, row, lx)?;
        if let Some((entry, range)) =
            lst_operand(ctx.current_lst_entries(self.version), buf_line, col)
            && (tok.kind != TokenKind::Str || !is_media_ref_path(&entry.raw_path))
        {
            let x = m.gutter_w + 6.0 + self.x_at_visual_col(ui, m, row, range.start.max(row.start))
                - row.x_start
                - self.scroll_x;
            return Some((
                HoverTarget::Path {
                    raw: entry.raw_path.clone(),
                    line: buf_line,
                    range: range.clone(),
                    lst_id: Some(entry.id),
                },
                (x, row_y),
            ));
        }
        let tok_x =
            m.gutter_w + 6.0 + self.x_at_visual_col(ui, m, row, tok.range.start.max(row.start))
                - row.x_start
                - self.scroll_x;
        let line_str = self.buf.line(buf_line);
        let slice = &line_str[tok.range.clone()];
        match tok.kind {
            TokenKind::Tag | TokenKind::CloseTag => {
                let norm = normalize_tag(slice);
                if !norm.is_empty() {
                    return Some((
                        HoverTarget::Tag {
                            raw: slice.to_owned(),
                            norm,
                            line: buf_line,
                            range: tok.range,
                        },
                        (tok_x, row_y),
                    ));
                }
            }
            TokenKind::Link => {
                if let Some((id, name)) = parse_string_link(slice) {
                    return Some((
                        HoverTarget::Link {
                            id,
                            name: name.to_owned(),
                        },
                        (tok_x, row_y),
                    ));
                }
            }
            TokenKind::Str => {
                let inner = slice.trim_matches('`').trim();
                if self
                    .sound_refs
                    .iter()
                    .any(|s| s.line == buf_line && s.range == tok.range)
                {
                    return Some((
                        HoverTarget::SoundRef {
                            raw: inner.into(),
                            line: buf_line,
                            range: tok.range,
                        },
                        (tok_x, row_y),
                    ));
                }
                if is_media_ref_path(inner) {
                    let raw = inner.to_owned();
                    let frames = self.media_path_frames(&raw, buf_line, tok.range.end);
                    return Some((
                        HoverTarget::MediaRef {
                            raw,
                            frames,
                            line: buf_line,
                            range: tok.range,
                        },
                        (lx, row_y),
                    ));
                }
                if looks_like_path(inner)
                    || (!inner.is_empty()
                        && !inner.contains(char::is_whitespace)
                        && (ctx.resolve_path)(inner, false).is_some())
                {
                    return Some((
                        HoverTarget::Path {
                            raw: inner.to_owned(),
                            line: buf_line,
                            range: tok.range,
                            lst_id: None,
                        },
                        (tok_x, row_y),
                    ));
                }
            }
            TokenKind::Number => {
                if let Some((raw, frames, range)) = self.media_number_frames(buf_line, tok.range) {
                    return Some((
                        HoverTarget::MediaRef {
                            raw,
                            frames,
                            line: buf_line,
                            range,
                        },
                        (lx, row_y),
                    ));
                }
            }
            TokenKind::Text => {
                // Also catch single/double-quoted `.img`/`.ani` paths in plain-text scripts.
                if let Some((quoted_path, q_range)) = quoted_media_at_col(line_str, col) {
                    let frames = self.media_path_frames(&quoted_path, buf_line, q_range.end);
                    return Some((
                        HoverTarget::MediaRef {
                            raw: quoted_path,
                            frames,
                            line: buf_line,
                            range: q_range,
                        },
                        (lx, row_y),
                    ));
                }
            }
            _ => {}
        }
        None
    }

    fn ui_control_section(&self, line: usize) -> Option<&Section> {
        let sections = &self.structure.sections;
        let end = sections.partition_point(|section| section.line < line);
        let mut candidates = sections[..end].iter().rev();
        let section = candidates.next()?;
        if section.norm == "ui controls" && line <= section.end_line {
            return Some(section);
        }
        // A plain-text control may use an unquoted type tag inside the enclosing section.
        if section.depth == 0 {
            return None;
        }
        candidates.find(|section| section.norm == "ui controls" && line <= section.end_line)
    }

    fn ui_control_images(&mut self, line: usize) -> Option<&[ImageRef]> {
        let section = self.ui_control_section(line)?;
        let first = section.line + 1;
        if self
            .ui_control_images
            .as_ref()
            .is_none_or(|(cached, _)| *cached != first)
        {
            let end = section
                .close
                .as_ref()
                .map_or(section.end_line + 1, |(line, _)| *line);
            let images = image_refs(&self.buf.lines()[first..end], first).unwrap_or_default();
            self.ui_control_images = Some((first, images));
        }
        self.ui_control_images
            .as_ref()
            .map(|(_, images)| images.as_slice())
    }

    fn media_path_frames(&mut self, path: &str, line: usize, path_end: usize) -> MediaHoverFrames {
        if !path
            .get(path.len().saturating_sub(4)..)
            .is_some_and(|ext| ext.eq_ignore_ascii_case(".img"))
        {
            return MediaHoverFrames::Adjacent(None);
        }
        if let Some(images) = self.ui_control_images(line) {
            let frames = images
                .iter()
                .find(|image| image.operand.line == line && image.operand.range.end == path_end)
                .map_or_else(Vec::new, |image| {
                    image.frames.iter().map(|(index, _)| *index).collect()
                });
            return MediaHoverFrames::UiControl(frames);
        }
        MediaHoverFrames::Adjacent(extract_adjacent_frame_index(
            self.buf.lines(),
            line,
            path_end,
        ))
    }

    fn record_at(&self, line: usize, col: usize) -> Option<Reference> {
        if self.record_kinds.is_empty() {
            return None;
        }
        Reference::at(self.buf.lines(), &self.structure.sections, line, col)
            .filter(|r| self.record_kinds.contains(&r.kind))
    }

    fn media_number_frames(
        &mut self,
        line: usize,
        number_range: Range<usize>,
    ) -> Option<(String, MediaHoverFrames, Range<usize>)> {
        let index = self
            .buf
            .line(line)
            .get(number_range.clone())?
            .parse::<usize>()
            .ok()?;
        let col = number_range.start;
        if let Some(images) = self.ui_control_images(line) {
            let matches = |operand: &crate::core::script::ui_controls::Operand| {
                operand.line == line && operand.range == number_range
            };
            if let [image] = images
                && matches(&image.count_operand)
            {
                let frames = image.frames.iter().map(|(index, _)| *index).collect();
                return Some((
                    image.path.clone(),
                    MediaHoverFrames::UiControl(frames),
                    number_range,
                ));
            }
            let (image, frame) = images.iter().find_map(|image| {
                image
                    .frames
                    .iter()
                    .find(|(_, operand)| matches(operand))
                    .map(|(index, _)| (image, *index))
            })?;
            return Some((
                image.path.clone(),
                MediaHoverFrames::UiControl(vec![frame]),
                number_range,
            ));
        }
        if let Some(link) = self.record_at(line, col) {
            return Some((
                link.id.to_string(),
                MediaHoverFrames::Records(link.into()),
                number_range,
            ));
        }
        let (path, _) = preceding_img_on_line_or_prev(self.buf.lines(), line, col)?;
        Some((path, MediaHoverFrames::Adjacent(Some(index)), number_range))
    }

    fn path_at_pos(&mut self, pos: Pos, ctx: &EditorCtx<'_>) -> Option<ArchiveLink> {
        let toks = self.line_tokens(pos.line);
        let line_str = self.buf.line(pos.line);
        for tok in super::tokens_at(&toks, pos.col) {
            if tok.kind == TokenKind::Str {
                let raw = line_str[tok.range.clone()].trim_matches('`').trim();
                if let Some(resolved) = (ctx.resolve_path)(raw, false) {
                    return Some(resolved);
                }
            }
        }
        None
    }

    fn trigger_f12_jump(&mut self, ctx: &EditorCtx<'_>, output: &mut EditorOutput) {
        let pos = self.sel.caret;
        let entries = ctx.current_lst_entries(self.version);
        let registration = lst_operand(entries, pos.line, pos.col).or_else(|| {
            lst_operand(entries, pos.line, pos.col.checked_sub(1)?)
                .filter(|(_, range)| range.end == pos.col)
        });
        if let Some((entry, _)) = registration {
            output.archive_link = (ctx.resolve_path)(&entry.raw_path, true);
            return;
        }
        let tokens = self.line_tokens(pos.line);
        if let Some(link) = super::tokens_at(&tokens, pos.col)
            .filter(|t| t.kind == TokenKind::Number)
            .find_map(|t| self.record_at(pos.line, t.range.start))
        {
            output.open_reference = Some(link);
            return;
        }
        if let Some(link) = self.path_at_pos(self.sel.caret, ctx) {
            output.archive_link = Some(link);
            return;
        }
        if let Some(((l1, r1), (l2, r2))) = self
            .structure
            .matching(self.sel.caret.line, self.sel.caret.col)
        {
            if self.sel.caret.line == l1 {
                self.select_range(Pos::new(l2, r2.start), Pos::new(l2, r2.end));
            } else {
                self.select_range(Pos::new(l1, r1.start), Pos::new(l1, r1.end));
            }
        }
    }

    pub(super) fn trigger_completion(&mut self, ctx: &EditorCtx<'_>) {
        if self.read_only {
            return;
        }
        let line = self.sel.caret.line;
        let col = self.sel.caret.col;
        let s = self.buf.line(line);
        let before = &s[..col.min(s.len())];
        let Some(open_pos) = before.rfind('[') else {
            self.completion = None;
            return;
        };
        if before[open_pos + 1..].contains(']') {
            self.completion = None;
            return;
        }
        let prefix = &before[open_pos + 1..];
        let items = (ctx.completions)(prefix, &self.structure.sections);
        if items.is_empty() {
            self.completion = None;
        } else {
            self.completion = Some(CompletionState {
                line,
                start_col: open_pos + 1,
                items,
                selected: 0,
                scroll: 0,
            });
        }
    }

    fn accept_completion(&mut self, now_ms: u64) {
        let Some(comp) = self.completion.take() else {
            return;
        };
        let Some((tag, _)) = comp.items.get(comp.selected) else {
            return;
        };
        if self.sel.caret.line != comp.line
            || self.sel.caret.col < comp.start_col
            || !self.sel.is_empty()
        {
            return;
        }
        let line_str = self.buf.line(comp.line);
        let cur_col = self.sel.caret.col;
        if !line_str
            .get(..comp.start_col)
            .is_some_and(|prefix| prefix.ends_with('['))
        {
            return;
        }
        let has_close = line_str[cur_col..].starts_with(']');
        let replacement = if has_close {
            tag.clone()
        } else {
            format!("{tag}]")
        };
        self.apply_edit(
            Pos::new(comp.line, comp.start_col),
            Pos::new(comp.line, cur_col),
            &replacement,
            EditKind::Other,
            now_ms,
        );
    }
}

fn lst_operand(
    entries: &[LstEntry],
    line: usize,
    col: usize,
) -> Option<(&LstEntry, &Range<usize>)> {
    let first = entries.partition_point(|entry| entry.end_line() < line);
    entries[first..]
        .iter()
        .take_while(|entry| entry.start_line() <= line)
        .find_map(|entry| {
            [
                (entry.id_line, &entry.id_range),
                (entry.path_line, &entry.path_token_range),
            ]
            .into_iter()
            .find(|(operand_line, range)| *operand_line == line && range.contains(&col))
            .map(|(_, range)| (entry, range))
        })
}

#[cfg(test)]
mod tests {
    use cpui::{App, Context, Key, Offscreen, Ui};

    use super::{ArchiveLink, CodeEditor, HoverTarget, LstEntry, MediaHoverFrames};
    use crate::core::script::buffer::{Pos, Selection};
    use crate::ui::ThemeId;
    use crate::ui::widgets::{EditorCtx, HoverCard};

    #[derive(Default)]
    struct ScrollHarness {
        editor: CodeEditor,
        paths: Vec<String>,
        lst_entries: Vec<LstEntry>,
        edits: Vec<String>,
        sounds: Vec<String>,
        sheet_open: bool,
        metrics: Option<super::EditorMetrics>,
    }

    impl App for ScrollHarness {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            let font = cpui::Font::mono(self.editor.font_size);
            let fm = ui.font_system().metrics(font);
            self.metrics = Some(super::EditorMetrics {
                font,
                cell: fm.cell.max(6.5),
                line_h: (fm.ascent + fm.descent + 6.0).round().max(16.0),
                gutter_w: 3.0 * fm.cell.max(6.5) + 30.0,
            });
            if self.sheet_open {
                ui.open_dialog("scroll-test");
            } else {
                ui.close_dialog("scroll-test");
            }
            let ctx = EditorCtx {
                palette: ThemeId::ZedOneLight.editor_palette(&ui.theme()),
                hover: &|target, _, _| match target {
                    HoverTarget::Tag { norm, raw, .. } => Some(HoverCard {
                        title: raw.clone(),
                        lines: Vec::new(),
                        tag_norm: Some(norm.clone()),
                        copy_text: Some(raw.clone()),
                        can_jump_pair: false,
                        archive_link: None,
                    }),
                    HoverTarget::Path { raw, .. } => Some(HoverCard {
                        title: raw.clone(),
                        lines: Vec::new(),
                        tag_norm: None,
                        copy_text: Some(raw.clone()),
                        can_jump_pair: false,
                        archive_link: raw
                            .ends_with(".act")
                            .then(|| ArchiveLink::File(raw.clone())),
                    }),
                    _ => None,
                },
                tag_summary: &|_, _| None,
                completions: &|_, _| Vec::new(),
                resolve_path: &|s, _| s.ends_with(".act").then(|| ArchiveLink::File(s.to_owned())),
                lst_entries: Some((self.editor.version, &self.lst_entries)),
                status_note: None,
            };
            let out = self.editor.show(ui, &ctx);
            self.sounds.extend(out.play_sound);
            if let Some(ArchiveLink::File(path)) = out.archive_link {
                self.paths.push(path);
            }
            self.edits.extend(out.edit_tag_bookmark);
            ui.sheet("scroll-test").size(660).children(|ui| {
                ui.scroll().fill().children(|ui| {
                    for i in 0..100 {
                        ui.text(format!("Setting {i}"));
                    }
                });
            });
        }
    }

    fn canvas(text: &str) -> (ScrollHarness, Context, Offscreen) {
        let mut app = ScrollHarness::default();
        app.editor.set_text(text.into(), false);
        app.editor.show_minimap = false;
        let mut ctx = Context::new(ThemeId::ZedOneLight.cpui_theme(false));
        let mut target = Offscreen::new(800.0, 400.0, 1.0).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        (app, ctx, target)
    }

    #[test]
    fn font_size_input_steps_and_clamps_without_editing_the_document() {
        let (mut app, mut ctx, mut target) = canvas("original text");
        ctx.set_text_scale(cpui::TextScale::Fixed(1.5));
        ctx.frame(&mut target, &mut app);
        let bounds = ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.role() == cpui::accesskit::Role::SpinButton
                    && node.label() == Some("编辑器字号（px）"))
                .then(|| node.bounds())
                .flatten()
            })
            .expect("visible font size input");
        ctx.input.pointer = Some((
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        ));
        ctx.input.down = true;
        ctx.input.pressed = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);

        ctx.input.keys.push(Key::Up);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.font_size, 15.0);

        ctx.input.keys.push(Key::SelectAll);
        ctx.frame(&mut target, &mut app);
        ctx.input.text = "9999".into();
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.font_size, 22.0);
        assert_eq!(app.editor.text(), "original text");
        assert!(!app.editor.is_dirty());

        let editor = app.editor.last_rect;
        ctx.input.pointer = Some((editor.x + editor.w / 2.0, editor.y + editor.h / 2.0));
        ctx.input.down = true;
        ctx.input.pressed = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.text = "x".into();
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.font_size, 22.0);
        assert!(app.editor.is_dirty());
    }

    #[test]
    fn pointer_uses_character_intervals_not_caret_boundaries() {
        let (mut app, mut ctx, mut target) = canvas("[a][b]\t`a.img` 2\nplain\n'abc.ani' tail");
        app.editor.set_diagnostics(vec![(1, "check".into())]);
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let x0 = m.gutter_w + 6.0;
        let mut hover = |x: f32, y: f32| {
            ctx.input.pointer = Some((r.x + x, r.y + y));
            ctx.frame(&mut target, &mut app);
            app.editor
                .active_hover_target(u64::MAX)
                .map(|(t, _)| t.clone())
        };
        let mid = m.line_h * 0.5;
        for (col, norm) in [(2.9, "a"), (3.1, "b"), (5.95, "b")] {
            assert!(
                matches!(hover(x0 + col*m.cell, mid), Some(HoverTarget::Tag { norm: n, .. }) if n == norm)
            );
        }
        for col in [6.1, 7.9, 15.1, 15.9, 17.1] {
            assert_eq!(hover(x0 + col * m.cell, mid), None, "column {col}");
        }
        for col in [8.1, 14.9, 16.1] {
            assert!(matches!(
                hover(x0 + col * m.cell, mid),
                Some(HoverTarget::MediaRef { .. })
            ));
        }
        assert_eq!(hover(m.gutter_w - 8.0, 3.0 * mid), None);
        assert_eq!(hover(x0 + m.cell, 3.0 * mid), None);
        for (x, y) in [(6.0, 3.0 * mid), (x0 + m.cell, 2.0 * m.line_h - 2.0)] {
            assert!(matches!(hover(x, y), Some(HoverTarget::Diagnostic { .. })));
        }
        assert!(matches!(
            hover(x0 + 8.9 * m.cell, 5.0 * mid),
            Some(HoverTarget::MediaRef { .. })
        ));
        assert_eq!(hover(x0 + 9.1 * m.cell, 5.0 * mid), None);
    }

    #[test]
    fn stationary_hover_invalidates_replaced_diagnostics_without_retaining_the_index() {
        let (mut app, mut ctx, mut target) = canvas("text");
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        ctx.input.pointer = Some((r.x + 6.0, r.y + m.line_h * 0.5));
        for message in [Some("first"), Some("changed"), None, Some("new")] {
            let old = std::sync::Arc::downgrade(&app.editor.diagnostic_index);
            let diags = message.into_iter().map(|s| (0, s.to_owned())).collect();
            app.editor.set_diagnostics(diags);
            assert!(old.upgrade().is_none(), "hover retained the old index");
            assert!(app.editor.active_hover_target(u64::MAX).is_none());
            ctx.frame(&mut target, &mut app);
            ctx.frame(&mut target, &mut app);
            let current = app.editor.active_hover_target(u64::MAX).map(|(t, _)| {
                let HoverTarget::Diagnostic { msg } = t else {
                    panic!("unexpected {t:?}")
                };
                msg.as_str()
            });
            assert_eq!(current, message);
            assert_eq!(app.editor.hover.probes, 1);
        }
    }

    #[test]
    fn stationary_long_row_reuses_hits_and_misses_but_not_after_scroll() {
        let (mut app, mut ctx, mut target) = canvas(&format!(
            "{}[one]     [two]{}",
            "x ".repeat(4096),
            " ".repeat(160)
        ));
        app.editor.word_wrap = false;
        ctx.frame(&mut target, &mut app);
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let x = r.x + m.gutter_w + 6.0;
        for (offset, col, expected) in [
            (8192, 2, Some("one")),
            (8192, 7, None),
            (8197, 7, Some("two")),
        ] {
            app.editor.scroll_x = offset as f32 * m.cell;
            ctx.input.pointer = Some((x + col as f32 * m.cell, r.y + m.line_h * 0.5));
            ctx.frame(&mut target, &mut app);
            let probes = app.editor.hover.probes;
            for _ in 0..3 {
                ctx.frame(&mut target, &mut app);
            }
            assert_eq!(
                app.editor.hover.probes, probes,
                "stationary at {offset}+{col}"
            );
            let hit = app.editor.active_hover_target(u64::MAX).map(|(t, _)| {
                let HoverTarget::Tag { norm, .. } = t else {
                    panic!("unexpected {t:?}")
                };
                norm.as_str()
            });
            assert_eq!(hit, expected);
        }
    }

    #[test]
    fn stationary_pointer_after_wheel_starts_a_new_dwell() {
        let (mut app, mut ctx, mut target) =
            canvas(&format!("[one]\n[two]\n{}", "text\n".repeat(40)));
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let start = std::time::Instant::now();
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 0.5));
        for (ms, scroll, expected) in [
            (0, 0.0, None),
            (350, 0.0, Some("one")),
            (360, m.line_h, None),
            (380, 0.0, None),
            (740, 0.0, Some("two")),
        ] {
            ctx.input.time = Some(start + std::time::Duration::from_millis(ms));
            ctx.input.scroll = scroll;
            ctx.frame(&mut target, &mut app);
            if scroll == 0.0 {
                let tag = app
                    .editor
                    .hover_hitbox
                    .as_ref()
                    .and_then(|hb| hb.edit_rect.as_ref())
                    .map(|(_, name)| name.as_str());
                assert_eq!(tag, expected, "at {ms} ms");
            }
        }
    }

    #[test]
    fn stationary_pointer_does_not_enter_a_card_when_the_canvas_moves() {
        let (mut app, mut ctx, mut target) = canvas("[one]\ntext\ntext\ntext\ntext\ntext");
        app.editor.find.open = true;
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let start = std::time::Instant::now();
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 0.5));
        for ms in [0, 350] {
            ctx.input.time = Some(start + std::time::Duration::from_millis(ms));
            ctx.frame(&mut target, &mut app);
        }
        assert!(app.editor.hover_hitbox.is_some());
        app.editor.close_find();
        for ms in [370, 390, 410, 800] {
            ctx.input.time = Some(start + std::time::Duration::from_millis(ms));
            ctx.frame(&mut target, &mut app);
        }
        assert!(app.editor.last_rect.y < r.y);
        assert!(
            app.editor.hover_hitbox.is_none(),
            "the pointer is now over plain text"
        );
    }

    #[test]
    fn increased_wrap_width_cannot_activate_a_newly_exposed_reference() {
        let (mut app, mut ctx, mut target) = canvas(&format!("{}\n`b.act`", "x".repeat(120)));
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 1.5));
        ctx.input.command = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.visual_rows[1].line, 0);
        app.editor.word_wrap = false;
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.visual_rows[1].line, 1);
        assert!(
            app.paths.is_empty(),
            "opened the unseen path {:?}",
            app.paths
        );
    }

    #[test]
    fn first_click_after_wheel_or_document_switch_is_not_lost() {
        let (mut app, mut ctx, mut target) = canvas(&"`a.act`\n`b.act`\n".repeat(30));
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 0.5));
        ctx.input.command = true;
        ctx.input.scroll = m.line_h;
        ctx.frame(&mut target, &mut app);
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.paths, ["b.act"]);
        ctx.frame(&mut target, &mut app);
        app.editor.set_text("`new.act`".into(), false);
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.paths, ["b.act", "new.act"]);
    }

    #[test]
    fn ctrl_release_after_rewrap_does_not_open_the_displaced_operand() {
        let (mut app, mut ctx, mut target) = canvas(&format!("{}\n`a.act`", "x".repeat(70)));
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        assert_eq!(app.editor.visual_rows[1].line, 1);
        ctx.input.command = true;
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 1.5));
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        assert!(app.editor.hover.reference_press.is_some());
        let mut narrow = Offscreen::new(400.0, 400.0, 1.0).unwrap();
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut narrow, &mut app);
        assert_eq!(app.editor.visual_rows[1].line, 0);
        assert!(app.paths.is_empty(), "opened {:?} on plain text", app.paths);
    }

    #[test]
    fn folding_cannot_click_through_the_previous_card() {
        let (mut app, mut ctx, mut target) =
            canvas(&format!("[one]\nbody\n[/one]\n{}", "`a.act`\n".repeat(12)));
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let start = std::time::Instant::now();
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 0.5));
        for ms in [0, 350] {
            ctx.input.time = Some(start + std::time::Duration::from_millis(ms));
            ctx.frame(&mut target, &mut app);
        }
        let edit = app
            .editor
            .hover_hitbox
            .as_ref()
            .unwrap()
            .edit_rect
            .as_ref()
            .unwrap()
            .0;
        ctx.input.pointer = Some((r.x + edit.x + 5.0, r.y + edit.y + 5.0));
        ctx.frame(&mut target, &mut app);
        app.editor.push_cmd(crate::ui::widgets::EditorCmd::FoldAll);
        ctx.input.command = true;
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(app.editor.folded.contains(&0));
        assert!(
            app.paths.is_empty(),
            "activated the covered path {:?}",
            app.paths
        );
        assert!(app.edits.is_empty());
        assert_eq!(app.editor.caret(), Pos::default());
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.paths,
            ["a.act"],
            "the guard must expire after one frame"
        );
    }

    #[test]
    fn ctrl_press_on_a_synced_scroll_frame_does_not_open_the_replacement() {
        for enabled in [true, false] {
            let (mut app, mut ctx, mut target) = canvas(&"`a.act`\n`b.act`\n".repeat(30));
            let m = app.metrics.unwrap();
            let r = app.editor.last_rect;
            ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 0.5));
            app.editor.show_hover_cards = enabled;
            app.editor.show_media_hover = enabled;
            ctx.frame(&mut target, &mut app);
            app.editor.scroll_y += m.line_h;
            ctx.input.command = true;
            ctx.input.pressed = true;
            ctx.input.released = true;
            ctx.frame(&mut target, &mut app);
            assert!(
                app.paths.is_empty(),
                "opened the unseen path {:?}",
                app.paths
            );
            ctx.input.pressed = true;
            ctx.input.released = true;
            ctx.frame(&mut target, &mut app);
            assert_eq!(app.paths, ["b.act"]);
        }
    }

    #[test]
    fn ctrl_press_cannot_open_an_operand_exposed_by_folding() {
        let (mut app, mut ctx, mut target) = canvas("[one]\n`a.act`\n[/one]\n`b.act`");
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 1.5));
        ctx.input.command = true;
        ctx.frame(&mut target, &mut app);
        app.editor.push_cmd(crate::ui::widgets::EditorCmd::FoldAll);
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.visual_rows[1].line, 3);
        assert!(
            app.paths.is_empty(),
            "opened the unseen path {:?}",
            app.paths
        );
    }

    #[test]
    fn stationary_switches_clear_disabled_candidates_and_keep_ctrl_click() {
        let (mut app, mut ctx, mut target) = canvas("[one]\n`a.ani`\n`a.act`");
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        for row in [0, 1] {
            ctx.input.pointer =
                Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * (row as f32 + 0.5)));
            for enable in [true, false, true, false] {
                app.editor.show_hover_cards = row == 0 && enable;
                app.editor.show_media_hover = row == 1 && enable;
                ctx.frame(&mut target, &mut app);
                assert_eq!(app.editor.active_hover_target(u64::MAX).is_some(), enable);
            }
        }
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 2.5));
        ctx.input.command = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.paths, ["a.act"]);
    }

    #[test]
    fn ctrl_click_ignores_whitespace_and_rows_beyond_document() {
        let (mut app, mut ctx, mut target) =
            canvas("[popup wav]\n`YES` `NO`\n[name]\n`a.act``b.act` ");
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        ctx.input.command = true;
        for (line, col) in [(1, 5.8), (1, 4.9), (3, 7.1), (3, 14.1), (6, 3.0)] {
            ctx.input.pointer = Some((
                r.x + m.gutter_w + 6.0 + col * m.cell,
                r.y + (line as f32 + 0.5) * m.line_h,
            ));
            ctx.input.pressed = true;
            ctx.input.released = true;
            ctx.frame(&mut target, &mut app);
        }
        assert_eq!(app.sounds, ["YES"]);
        assert_eq!(app.paths, ["b.act"]);
    }

    #[test]
    fn ctrl_action_needs_release_on_the_same_operand_without_scrolling() {
        let (mut app, mut ctx, mut target) = canvas(&"`a.act` `a.act`\n".repeat(40));
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let at = |col: f32| Some((r.x + m.gutter_w + 6.0 + col * m.cell, r.y + m.line_h * 0.5));
        ctx.input.command = true;
        ctx.input.pointer = at(2.0);
        ctx.input.scroll = m.line_h;
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(app.paths.is_empty(), "no click on the newly scrolled row");
        for (col, scroll) in [(9.0, 0.0), (2.0, m.line_h), (3.0, 0.0)] {
            ctx.input.pointer = at(2.0);
            ctx.input.pressed = true;
            ctx.input.down = true;
            ctx.frame(&mut target, &mut app);
            assert!(app.paths.is_empty(), "press is not a click");
            ctx.input.pointer = at(col);
            ctx.input.scroll = scroll;
            ctx.input.down = false;
            ctx.input.released = true;
            ctx.frame(&mut target, &mut app);
        }
        assert_eq!(app.paths, ["a.act"]);
    }

    #[test]
    fn ctrl_click_uses_the_exact_lst_operand_in_plain_text_rows() {
        let text = "42 first.act 43 'second.act' // third.act";
        let (mut app, mut ctx, mut target) = canvas(text);
        app.lst_entries =
            crate::core::script::lst::audit_lst_text("action/test.lst", text, |_| true, |_| false)
                .entries;
        assert_eq!(app.lst_entries.len(), 2);
        let r = app.editor.last_rect;
        let m = app.metrics.unwrap();
        ctx.input.command = true;
        for col in [0.5, 18.5, 34.5] {
            ctx.input.pointer = Some((r.x + m.gutter_w + 6.0 + col * m.cell, r.y + m.line_h * 0.5));
            ctx.input.pressed = true;
            ctx.input.down = true;
            ctx.frame(&mut target, &mut app);
            ctx.input.released = true;
            ctx.input.down = false;
            ctx.frame(&mut target, &mut app);
        }
        assert_eq!(app.paths, ["first.act", "second.act"]);
    }

    #[test]
    fn fold_chip_does_not_extend_over_blank_space_or_last_row() {
        let (mut app, mut ctx, mut target) = canvas("[open]\nvalue\n[/open]");
        app.editor.toggle_fold_at_line(0);
        ctx.frame(&mut target, &mut app);
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let x = r.x + m.gutter_w + 6.0 + 6.0 * m.cell + 14.0;
        for (px, row, folded) in [(x + 320.0, 0.5, true), (x, 2.5, true), (x, 0.5, false)] {
            ctx.input.pointer = Some((px, r.y + row * m.line_h));
            ctx.input.pressed = true;
            ctx.input.released = true;
            ctx.frame(&mut target, &mut app);
            assert_eq!(app.editor.folded.contains(&0), folded);
        }
    }

    #[test]
    fn card_gap_allows_transit_but_button_needs_matching_release() {
        let (mut app, mut ctx, mut target) = canvas("[motion]\n`a.ani`");
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let x = r.x + m.gutter_w + 6.0 + 3.0 * m.cell;
        let now = std::time::Instant::now();
        let mut tick = |ms, ctx: &mut Context, app: &mut ScrollHarness| {
            ctx.input.time = Some(now + std::time::Duration::from_millis(ms));
            ctx.frame(&mut target, app);
        };
        ctx.input.pointer = Some((x, r.y + m.line_h * 0.5));
        tick(0, &mut ctx, &mut app);
        tick(350, &mut ctx, &mut app);
        let card = app.editor.hover_hitbox.as_ref().unwrap();
        let edit = card.edit_rect.as_ref().unwrap().0;
        let copy = card.copy_rect.as_ref().unwrap().0;
        ctx.input.pointer = Some((x, r.y + m.line_h * 1.5));
        tick(370, &mut ctx, &mut app);
        let button = |rect: cpui::Rect| Some((r.x + rect.x + 5.0, r.y + rect.y + 5.0));
        ctx.input.pointer = button(edit);
        tick(400, &mut ctx, &mut app);
        ctx.input.pressed = true;
        ctx.input.down = true;
        tick(600, &mut ctx, &mut app);
        ctx.input.pointer = button(copy);
        ctx.input.down = false;
        ctx.input.released = true;
        tick(630, &mut ctx, &mut app);
        assert!(app.edits.is_empty());
        ctx.input.pointer = button(edit);
        ctx.input.pressed = true;
        ctx.input.down = true;
        tick(640, &mut ctx, &mut app);
        ctx.input.pointer = button(copy);
        tick(650, &mut ctx, &mut app);
        ctx.input.pointer = button(edit);
        ctx.input.down = false;
        ctx.input.released = true;
        tick(660, &mut ctx, &mut app);
        assert!(
            app.edits.is_empty(),
            "dragging back must not re-arm a press"
        );
        ctx.input.pointer = button(edit);
        ctx.input.pressed = true;
        ctx.input.released = true;
        tick(700, &mut ctx, &mut app);
        assert_eq!(app.edits, ["motion"]);
        assert_eq!(app.editor.caret(), Pos::default());
    }

    #[test]
    fn equal_card_bounds_do_not_transfer_button_ownership() {
        // Both cards clamp against the right edge. The frame after switching
        // candidates is also the first paint of the second card.
        let (mut app, mut ctx, mut target) = canvas(&format!("{}[one][two]", " ".repeat(46)));
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let now = std::time::Instant::now();
        for (ms, col) in [(0, 48.0), (350, 48.0), (370, 53.0)] {
            ctx.input.pointer = Some((r.x + m.gutter_w + 6.0 + col * m.cell, r.y + m.line_h * 0.5));
            ctx.input.time = Some(now + std::time::Duration::from_millis(ms));
            ctx.frame(&mut target, &mut app);
        }
        let card = app.editor.hover_hitbox.as_ref().unwrap();
        let (edit, name) = card.edit_rect.as_ref().unwrap();
        assert_eq!(name, "one");
        ctx.input.pointer = Some((r.x + edit.x + 5.0, r.y + edit.y + 5.0));
        ctx.input.pressed = true;
        ctx.input.released = true;
        ctx.input.time = Some(now + std::time::Duration::from_millis(720));
        ctx.frame(&mut target, &mut app);
        assert!(
            app.edits.is_empty(),
            "clicked an unseen card: {:?}",
            app.edits
        );
        assert_eq!(app.editor.caret(), Pos::default(), "click through the card");
    }

    #[test]
    fn card_press_cannot_survive_a_synced_scroll() {
        let (mut app, mut ctx, mut target) = canvas(&"[motion]\n".repeat(40));
        let m = app.metrics.unwrap();
        let r = app.editor.last_rect;
        let now = std::time::Instant::now();
        ctx.input.pointer = Some((r.x + m.gutter_w + 20.0, r.y + m.line_h * 0.5));
        for ms in [0, 350] {
            ctx.input.time = Some(now + std::time::Duration::from_millis(ms));
            ctx.frame(&mut target, &mut app);
        }
        let card = app.editor.hover_hitbox.as_ref().unwrap();
        let edit = card.edit_rect.as_ref().unwrap().0;
        ctx.input.pointer = Some((r.x + edit.x + 5.0, r.y + edit.y + 5.0));
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        app.editor.scroll_y += m.line_h;
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(app.edits.is_empty());
        assert!(app.editor.active_hover_target(u64::MAX).is_none());
    }

    #[test]
    fn completion_click_accepts_only_the_clicked_row_without_moving_the_caret_behind_it() {
        let (mut app, mut ctx, mut target) = canvas(&format!("[]\n{}", "text\n".repeat(40)));
        let caret = Pos::new(0, 1);
        app.editor.select_range(caret, caret);
        app.editor.force_completion_for_preview(
            (0..10)
                .map(|n| (format!("item{n}"), String::new()))
                .collect(),
        );
        ctx.frame(&mut target, &mut app);
        let r = app.editor.last_rect;
        let popup = app.editor.completion_rect.unwrap();
        ctx.input.pointer = Some((r.x + popup.x + 25.0, r.y + popup.y + 36.0));
        ctx.input.scroll = 40.0;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.scroll_y, 0.0);
        assert_eq!(app.editor.completion.as_ref().unwrap().scroll, 1);
        ctx.input.down = true;
        ctx.input.pressed = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.scroll_x = 40.0;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(app.editor.completion.is_some(), "scroll cancels the press");
        assert_eq!(app.editor.buf.line(0), "[]");
        ctx.input.down = true;
        ctx.input.pressed = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.caret(), caret);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(app.editor.completion.is_none());
        assert_eq!(app.editor.buf.line(0), "[item2]");
        assert_eq!(app.editor.buf.line(1), "text");
    }

    #[test]
    fn ui_control_img_hover_parses_the_count_and_exact_indices() {
        let mut editor = CodeEditor::new();
        editor.set_text(
            concat!(
                "[ui controls]\n\t`[image]`\n\t`191`\t190\t114\t1\n",
                "\t`Interface2/Profile/profile.img`\t1\t1\n[/ui controls]\n",
                "[ui controls]\n\t`Interface2/Profile/profile.img`\t1\t28\n[/ui controls]\n",
                "[UI Controls]\n\t`Interface/WindowCommon.img`\t11\t268\t299\t213\n",
                "\t214\t215\t216\t217\t218\t219\t220\t221 // remaining images\n[/UI Controls]\n",
                "[ui controls]\n\t`Interface/WindowCommon.img`\t2\t4\n[/ui controls]\n",
                "[icon]\n\t`Item/example.img`\t9\n",
            )
            .into(),
            false,
        );
        let mut frames_at_path = |line: usize| {
            let text = editor.buf.line(line).to_owned();
            let end = text.rfind('`').unwrap();
            editor.media_path_frames(&text[2..end], line, end + 1)
        };
        let expected = vec![268, 299, 213, 214, 215, 216, 217, 218, 219, 220, 221];
        assert_eq!(frames_at_path(3), MediaHoverFrames::UiControl(vec![1]));
        assert_eq!(frames_at_path(6), MediaHoverFrames::UiControl(vec![28]));
        assert_eq!(
            frames_at_path(9),
            MediaHoverFrames::UiControl(expected.clone())
        );
        assert_eq!(frames_at_path(13), MediaHoverFrames::UiControl(vec![]));
        assert_eq!(frames_at_path(16), MediaHoverFrames::Adjacent(Some(9)));

        for (line, word, frames) in [
            (6, "28", vec![28]),
            (9, "11", expected),
            (10, "221", vec![221]),
        ] {
            let col = editor.buf.line(line).find(word).unwrap();
            assert_eq!(
                editor
                    .media_number_frames(line, col..col + word.len())
                    .map(|(_, frames, _)| frames),
                Some(MediaHoverFrames::UiControl(frames))
            );
        }

        let col = editor.buf.line(10).find("221").unwrap();
        editor.apply_edit(
            crate::core::script::buffer::Pos::new(10, col),
            crate::core::script::buffer::Pos::new(10, col + 3),
            "222",
            crate::core::script::buffer::EditKind::Other,
            0,
        );
        assert_eq!(
            editor
                .media_number_frames(10, col..col + 3)
                .map(|(_, frames, _)| frames),
            Some(MediaHoverFrames::UiControl(vec![222]))
        );
    }

    #[test]
    fn sound_ctrl_click_exact_operand_and_normal_click() {
        let mut app = ScrollHarness::default();
        app.editor
            .set_text("[popup wav]\n`HELLO` `BYE`\n[name] `NO`".into(), false);
        app.editor.show_minimap = false;
        let mut ctx = Context::new(ThemeId::ZedOneLight.cpui_theme(false));
        let mut target = Offscreen::new(800.0, 400.0, 1.0).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let m = app.metrics.unwrap();
        let rect = app.editor.last_rect;
        let point = (
            rect.x + m.gutter_w + 6.0 + 10.0 * m.cell,
            rect.y + 1.5 * m.line_h,
        );
        for ctrl in [false, true] {
            ctx.input.pointer = Some(point);
            ctx.input.command = ctrl;
            ctx.frame(&mut target, &mut app);
            ctx.input.pressed = true;
            ctx.input.down = true;
            ctx.frame(&mut target, &mut app);
            assert!(app.sounds.is_empty(), "press must not start playback");
            ctx.input.down = false;
            ctx.input.released = true;
            ctx.input.pressed = false;
            ctx.frame(&mut target, &mut app);
            ctx.input.released = false;
            if !ctrl {
                assert!(app.sounds.is_empty());
            }
        }
        assert_eq!(app.sounds, ["BYE"]);
        assert_eq!(app.editor.text(), "[popup wav]\n`HELLO` `BYE`\n[name] `NO`");
        app.editor.set_text("[sound]\n`UPDATED`".into(), false);
        assert_eq!(app.editor.sound_refs[0].raw, "UPDATED");
        app.editor.set_text("[name]\n`UPDATED`".into(), false);
        assert!(app.editor.sound_refs.is_empty());
    }

    #[test]
    fn mouse_drag_keeps_its_anchor_and_block_edit_preserves_unselected_bytes() {
        let source = "abcde\r\na中文z\nabcde";
        let mut app = ScrollHarness::default();
        app.editor.set_text(source.into(), false);
        app.editor.show_minimap = false;
        let mut ctx = Context::new(ThemeId::ZedOneLight.cpui_theme(false));
        let mut target = Offscreen::new(240.0, 400.0, 1.0).unwrap();
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let m = app.metrics.unwrap();
        let rect = app.editor.last_rect;
        let point = |line: usize, cells: f32| {
            (
                rect.x + m.gutter_w + 6.0 + cells * m.cell,
                rect.y + (line as f32 + 0.5) * m.line_h,
            )
        };
        let drag =
            |ctx: &mut Context, target: &mut Offscreen, app: &mut ScrollHarness, block: bool| {
                ctx.input.command = block;
                ctx.input.shift = block;
                ctx.input.pointer = Some(point(0, 1.0));
                ctx.frame(target, app);
                ctx.input.pressed = true;
                ctx.input.down = true;
                ctx.frame(target, app);
                ctx.input.pointer = Some(point(1, 3.0));
                ctx.frame(target, app);
                if block {
                    assert!(app.editor.block_drag().is_some());
                    assert!(
                        app.editor.block_selection.is_empty(),
                        "drag preview is lazy"
                    );
                }
                ctx.input.pointer = Some(point(2, 3.0));
                ctx.input.down = false;
                ctx.input.released = true;
                ctx.frame(target, app);
            };

        drag(&mut ctx, &mut target, &mut app, false);
        assert_eq!(
            app.editor.sel,
            Selection::new(Pos::new(0, 1), Pos::new(2, 3))
        );
        assert_eq!(
            app.editor.selected_text().as_deref(),
            Some("bcde\r\na中文z\nabc")
        );
        assert_eq!(
            app.editor.cursor_snapshot().selected_text.as_deref(),
            Some("bcde\na中文z\nabc")
        );
        drag(&mut ctx, &mut target, &mut app, true);
        assert_eq!(app.editor.block_selection.len(), 3);
        ctx.frame(&mut target, &mut app);
        let tree = ctx.accessibility();
        let selection_status = tree
            .nodes
            .iter()
            .find_map(|(_, node)| {
                node.label()
                    .or_else(|| node.value())
                    .is_some_and(|label| label.starts_with("列选 3 行"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("column selection status");
        let zoom_out = tree
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some("A-"))
                    .then(|| node.bounds())
                    .flatten()
            })
            .expect("font size control");
        assert!(selection_status.x1 < zoom_out.x0);
        assert!(selection_status.y1 <= 400.0);
        let selected = app.editor.selected_text().unwrap();
        assert!(selected.starts_with("bc\n中"));
        assert!(selected.ends_with("\nbc"));
        ctx.input.command = false;
        ctx.input.shift = false;
        ctx.input.push_key(Key::Copy);
        assert_eq!(ctx.frame(&mut target, &mut app).clipboard, Some(selected));
        ctx.input.push_key(Key::Delete);
        ctx.frame(&mut target, &mut app);
        let replaced = app.editor.text();
        assert!(replaced.starts_with("ade\r\na"));
        assert!(replaced.ends_with("z\nade"));
        assert!(app.editor.undo());
        assert_eq!(app.editor.text(), source);

        drag(&mut ctx, &mut target, &mut app, true);
        app.editor.insert_typed_smart("1\r\n2\n3", true, 2);
        assert_eq!(app.editor.text(), "a1de\r\na2文z\na3de");
        assert!(app.editor.undo());

        drag(&mut ctx, &mut target, &mut app, true);
        app.editor.insert_typed_smart("1\n2", true, 3);
        assert_eq!(app.editor.text(), "abcde\r\na中文z\na1\n2de");
        assert!(app.editor.undo());
        assert_eq!(app.editor.text(), source);
    }

    #[test]
    fn word_wrap_click_navigation_edit_resize_fold_and_horizontal_scroll() {
        let source = format!(
            "[sell item]\n\t{}\n[/sell item]\n[message]\n\t`{}`\n",
            (1106..1170)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("\t"),
            "你想空手回去？作为一位优秀的冒险家，看看我的物品吧。".repeat(5)
        );
        let mut app = ScrollHarness::default();
        app.editor.set_text(source.clone(), false);
        app.editor.show_minimap = false;
        let mut ctx = Context::new(ThemeId::ZedOneLight.cpui_theme(false));
        let mut target = Offscreen::new(800.0, 700.0, 1.0).expect("offscreen");
        for _ in 0..4 {
            ctx.frame(&mut target, &mut app);
        }
        let initial_rows = app.editor.visual_rows.len();
        assert!(initial_rows > app.editor.lines().len());
        assert!(
            !ctx.accessibility()
                .nodes
                .iter()
                .any(|(_, n)| n.label() == Some("编辑器水平滚动"))
        );
        let index = app
            .editor
            .visual_rows
            .iter()
            .position(|r| r.line == 1 && r.start > 0)
            .unwrap();
        let row = app.editor.visual_rows[index];
        let m = app.metrics.unwrap();
        let line_h = m.line_h;
        let gutter = m.gutter_w;
        let rect = app.editor.last_rect;
        ctx.input.pointer = Some((
            rect.x + gutter + 6.0,
            rect.y + index as f32 * line_h + line_h * 0.5,
        ));
        ctx.frame(&mut target, &mut app);
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.editor.caret(),
            crate::core::script::buffer::Pos::new(1, row.start)
        );
        ctx.input.keys.push(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            app.editor.visual_row_index(app.editor.caret()),
            Some(index + 1)
        );
        ctx.input.shift = true;
        ctx.input.keys.push(Key::Up);
        ctx.frame(&mut target, &mut app);
        ctx.input.shift = false;
        assert!(!app.editor.sel.is_empty());
        let (a, b) = app.editor.sel.range();
        assert_eq!(
            app.editor.buf.slice(a, b),
            app.editor.buf.line(1)[a.col..b.col]
        );
        app.editor.select_range(a, a);
        ctx.input.text = "9".into();
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.buf.line(1).as_bytes()[a.col], b'9');
        assert_eq!(app.editor.lines().len(), source.lines().count() + 1);
        ctx.input.keys.push(Key::Undo);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.editor.text(), source);
        app.editor.word_wrap = false;
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        assert_eq!(app.editor.visual_rows.len(), app.editor.lines().len());
        let bounds = ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, n)| {
                (n.label() == Some("编辑器水平滚动"))
                    .then(|| n.bounds())
                    .flatten()
            })
            .expect("horizontal scrollbar");
        ctx.input.pointer = Some((
            (bounds.x0 + (bounds.x1 - bounds.x0) * 0.8) as f32,
            ((bounds.y0 + bounds.y1) * 0.5) as f32,
        ));
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert!(
            app.editor.scroll_x > 0.0,
            "scrollbar must move the viewport"
        );
        app.editor.word_wrap = true;
        let mut narrow = Offscreen::new(580.0, 700.0, 1.0).expect("narrow");
        for _ in 0..4 {
            ctx.frame(&mut narrow, &mut app);
        }
        assert_eq!(app.editor.scroll_x, 0.0);
        assert!(app.editor.visual_rows.len() > initial_rows);
        app.editor.toggle_fold_at_line(0);
        ctx.frame(&mut narrow, &mut app);
        assert!(!app.editor.visual_rows.iter().any(|r| r.line == 1));
        app.editor.unfold_all();
        ctx.frame(&mut narrow, &mut app);
        for (i, _) in app.editor.visual_rows.iter().enumerate() {
            let mapped = app
                .editor
                .display_row_at_minimap(app.editor.minimap_line_at(i as f32 + 0.5));
            assert!((mapped - i as f32 - 0.5).abs() < 0.01);
        }
        assert_eq!(app.editor.text(), source);
        if let Some(path) = std::env::var_os("ARAD_WRAP_SNAPSHOT") {
            app.editor.goto_line(0);
            for _ in 0..3 {
                ctx.frame(&mut target, &mut app);
            }
            let snap = target.snapshot();
            let rgba: Vec<u8> = snap
                .pixels
                .iter()
                .flat_map(|px| [(px >> 16) as u8, (px >> 8) as u8, *px as u8, 255])
                .collect();
            std::fs::write(
                path,
                crate::core::media::encode_rgba_png(snap.width, snap.height, &rgba).unwrap(),
            )
            .unwrap();
        }
    }

    #[test]
    fn wheel_over_sheet_keeps_background_editor_stationary() {
        let mut app = ScrollHarness::default();
        app.editor
            .set_text((0..400).map(|i| format!("line {i}\n")).collect(), false);
        app.editor.show_minimap = false;
        let mut theme = ThemeId::ZedOneLight.cpui_theme(false);
        theme.motion = 0.0;
        let mut ctx = Context::new(theme);
        let mut target = Offscreen::new(1200.0, 800.0, 1.0).expect("offscreen");
        ctx.input.pointer = Some((900.0, 350.0));
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        ctx.input.scroll = 120.0;
        ctx.frame(&mut target, &mut app);
        assert!(app.editor.scroll_y > 0.0, "uncovered editor must scroll");

        app.sheet_open = true;
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let before = (app.editor.scroll_x, app.editor.scroll_y);
        ctx.input.scroll = 120.0;
        ctx.input.scroll_x = 80.0;
        ctx.frame(&mut target, &mut app);
        assert_eq!(
            (app.editor.scroll_x, app.editor.scroll_y),
            before,
            "scrolling the sheet must leave the background editor stationary"
        );
    }

    #[test]
    fn path_hover_card_open_button_opens_resolved_target() {
        let mut app = ScrollHarness::default();
        app.editor
            .set_text("[action list]\n\t`action/sample.act`\t29\n".into(), false);
        app.editor.show_minimap = false;
        let mut theme = ThemeId::ZedOneLight.cpui_theme(false);
        theme.motion = 0.0;
        let mut ctx = Context::new(theme);
        let mut target = Offscreen::new(900.0, 420.0, 1.0).expect("offscreen");
        ctx.frame(&mut target, &mut app);

        let rect = app.editor.last_rect;
        let line_h = (app.editor.font_size * 1.55).round();
        let line_y = rect.y + line_h * 1.5;
        let token_x = rect.x + 110.0;
        ctx.input.pointer = Some((token_x, line_y));
        ctx.frame(&mut target, &mut app);
        // Advance past hover dwell so the path hover card paints with its jump pill.
        std::thread::sleep(std::time::Duration::from_millis(320));
        ctx.frame(&mut target, &mut app);
        let jump_rect = app
            .editor
            .hover_hitbox
            .as_ref()
            .and_then(|hb| hb.jump_rect)
            .expect("resolved path hover card must expose an open button");
        let click = (
            rect.x + jump_rect.x + jump_rect.w * 0.5,
            rect.y + jump_rect.y + jump_rect.h * 0.5,
        );
        ctx.input.pointer = Some(click);
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.pressed = false;
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.paths, vec!["action/sample.act".to_owned()]);
    }
}

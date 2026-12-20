// SPDX-License-Identifier: GPL-3.0-only
//! Pure editing commands, undo/redo, folding, and find-match refresh for `CodeEditor`.

use std::collections::BTreeSet;

use crate::core::script::buffer::{Edit, EditKind, Pos, Selection, TextBuffer};
use crate::core::script::edit_ops::{
    BufferOp, SmartInsertAction, delete_lines_op, duplicate_lines_op, indent_lines_op,
    move_lines_op, smart_backspace_op, smart_insert_action, toggle_comment_op,
};
use crate::core::script::structure::analyze;
use crate::core::script::syntax::line_string_states;
use crate::core::text::search::{
    FindMatches, find_matches, find_matches_in, replace_all, replace_all_in,
};

use super::{CodeEditor, SelectionOrigin};

impl CodeEditor {
    pub(super) fn recompute_derived(&mut self) {
        self.states = line_string_states(self.buf.lines());
        self.sound_refs = crate::core::script::sound::sound_references(self.buf.lines());
        self.structure = analyze(self.buf.lines(), &self.states);
        self.rebuild_folds();
    }

    pub(super) fn rebuild_folds(&mut self) {
        self.index_diagnostics();
        self.dungeon_layouts.take();
        self.ui_control_images = None;
        self.fold_map.clear();
        for (start, end) in self.structure.fold_ranges() {
            self.fold_map.insert(start, end);
        }
        self.folded.retain(|k| self.fold_map.contains_key(k));
        self.rebuild_visible();
    }

    pub(super) fn rebuild_visible(&mut self) {
        self.hover.dismiss(None);
        self.hover_hitbox = None;
        self.layout_key = None;
        self.pointer_selection = None;
        if !self.block_selection.is_empty() {
            self.set_selection(self.sel);
        }
        let n = self.buf.line_count();
        self.visible.clear();
        if self.folded.is_empty() {
            self.visible.extend(0..n);
            return;
        }
        self.visible.reserve(n);
        let mut i = 0usize;
        while i < n {
            self.visible.push(i);
            if self.folded.contains(&i)
                && let Some(&end) = self.fold_map.get(&i)
            {
                i = end + 1;
            } else {
                i += 1;
            }
        }
        if self.visible.is_empty() {
            self.visible.push(0);
        }
    }

    pub(super) fn unfold_containing(&mut self, line: usize) {
        let to_remove: Vec<usize> = self
            .folded
            .iter()
            .copied()
            .filter(|&start| {
                self.fold_map
                    .get(&start)
                    .is_some_and(|&end| line > start && line <= end)
            })
            .collect();
        if !to_remove.is_empty() {
            for s in to_remove {
                self.folded.remove(&s);
            }
            self.rebuild_visible();
        }
    }

    pub fn toggle_fold_at_line(&mut self, line: usize) {
        if !self.fold_map.contains_key(&line) {
            return;
        }
        if !self.folded.remove(&line) {
            self.folded.insert(line);
            if let Some(&end) = self.fold_map.get(&line)
                && self.sel.caret.line > line
                && self.sel.caret.line <= end
            {
                self.set_selection(Selection::collapsed(Pos::new(
                    line,
                    self.buf.line(line).len(),
                )));
            }
        }
        self.rebuild_visible();
    }

    pub fn fold_all(&mut self) {
        self.folded = self.fold_map.keys().copied().collect();
        self.rebuild_visible();
        if !self.visible.contains(&self.sel.caret.line) {
            self.set_selection(Selection::collapsed(Pos::new(0, 0)));
        }
    }

    pub fn unfold_all(&mut self) {
        self.folded.clear();
        self.rebuild_visible();
    }

    pub(super) fn apply_edit(&mut self, a: Pos, b: Pos, text: &str, kind: EditKind, at_ms: u64) {
        if self.read_only {
            return;
        }
        let before = self.sel;
        let a = self.buf.clamp(a);
        let b = self.buf.clamp(b);
        let (start, end) = if a <= b { (a, b) } else { (b, a) };

        let old_lines = self.buf.line_count() as isize;
        let removed = self.buf.delete(start, end);
        let new_end = self.buf.insert(start, text);
        let new_lines = self.buf.line_count() as isize;
        let delta = new_lines - old_lines;

        let after = Selection::collapsed(new_end);
        self.set_selection(after);
        self.undo.push(Edit {
            start,
            removed,
            inserted: text.to_owned(),
            before,
            after,
            kind,
            at_ms,
        });
        self.advance_revision();
        self.token_cache.clear();

        if delta != 0 {
            let shifted: BTreeSet<usize> = self
                .folded
                .iter()
                .filter_map(|&l| {
                    if l <= start.line {
                        Some(l)
                    } else {
                        let nl = l as isize + delta;
                        (nl >= 0).then_some(nl as usize)
                    }
                })
                .collect();
            self.folded = shifted;
        }
        self.recompute_derived();
        self.desired_x = None;
        self.reveal_caret = true;
    }

    fn apply_buffer_op(&mut self, op: BufferOp, at_ms: u64) {
        self.apply_edit(op.start, op.end, &op.text, op.kind, at_ms);
        if let Some(sel) = op.post_sel {
            self.set_selection(sel);
        }
    }

    pub(super) fn replace_block(&mut self, text: &str, at_ms: u64) -> bool {
        let (Some((first, first_range)), Some((last, last_range))) =
            (self.block_selection.first(), self.block_selection.last())
        else {
            return false;
        };
        if self.read_only {
            return true;
        }
        let paste_lines = text
            .contains(['\r', '\n'])
            .then(|| TextBuffer::from_text(text));
        if paste_lines
            .as_ref()
            .is_some_and(|lines| lines.line_count() != self.block_selection.len())
        {
            return self.replace_block_active_row(text, at_ms);
        }
        let start = Pos::new(*first, first_range.start);
        let end = Pos::new(*last, last_range.end);
        let mut replacement = String::new();
        let mut changed = false;
        let mut from = start;
        for (index, (line, range)) in self.block_selection.iter().enumerate() {
            let to = Pos::new(*line, range.start);
            replacement.extend(self.buf.slice_parts(from, to, None));
            let insert = paste_lines.as_ref().map_or(text, |lines| lines.line(index));
            changed |= self.buf.line(*line)[range.clone()] != *insert;
            replacement.push_str(insert);
            from = Pos::new(*line, range.end);
        }
        if changed {
            self.apply_edit(start, end, &replacement, EditKind::Other, at_ms);
        } else {
            self.set_selection(Selection::collapsed(self.sel.caret));
        }
        true
    }

    pub(super) fn replace_block_active_row(&mut self, text: &str, at_ms: u64) -> bool {
        let Some((line, range)) = self.block_selection.get(self.block_active_row) else {
            return false;
        };
        self.apply_edit(
            Pos::new(*line, range.start),
            Pos::new(*line, range.end),
            text,
            EditKind::Other,
            at_ms,
        );
        true
    }

    pub(super) fn refresh_find_matches(&mut self) {
        if !self
            .find
            .last_key
            .as_ref()
            .is_some_and(|(version, query, opts)| {
                *version == self.version && *query == self.find.query && *opts == self.find.opts
            })
        {
            self.find.last_key = Some((self.version, self.find.query.clone(), self.find.opts));
            match self.collect_find_matches() {
                Ok(matches) => {
                    self.find.error = None;
                    self.find.matches = matches.ranges;
                    self.find.truncated = matches.truncated;
                }
                Err(error) => {
                    self.find.error = Some(error);
                    self.find.matches.clear();
                    self.find.truncated = false;
                }
            }
        }
        let origin = if self.selection_origin == SelectionOrigin::Find {
            self.sel.anchor
        } else {
            self.sel.caret
        };
        let current = self
            .find
            .matches
            .partition_point(|(line, range)| Pos::new(*line, range.end) <= origin);
        self.find.current = if current == self.find.matches.len() {
            0
        } else {
            current
        };
    }

    fn collect_find_matches(&self) -> Result<FindMatches, String> {
        let Some((start, end)) = self.find_section_bounds()? else {
            return find_matches(self.buf.lines(), &self.find.query, self.find.opts);
        };
        let lines = (start.line..=end.line).map(|line| self.find_line(line, Some((start, end))).1);
        let mut matches = find_matches_in(lines, &self.find.query, self.find.opts)?;
        for (line, range) in &mut matches.ranges {
            if *line == 0 {
                range.start += start.col;
                range.end += start.col;
            }
            *line += start.line;
        }
        Ok(matches)
    }

    pub(super) fn find_line(&self, row: usize, scope: Option<(Pos, Pos)>) -> (usize, &str) {
        let text = self.buf.line(row);
        let Some((start, end)) = scope else {
            return (0, text);
        };
        let from = if row == start.line { start.col } else { 0 };
        let to = if row == end.line { end.col } else { text.len() };
        (from, &text[from..to])
    }

    pub(super) fn find_section_bounds(&self) -> Result<Option<(Pos, Pos)>, String> {
        self.find
            .section
            .as_ref()
            .map(|section| {
                if section.version != self.version {
                    return Err("正文已变更，请重新选择要替换的词条".to_owned());
                }
                Ok((section.start, section.end))
            })
            .transpose()
    }

    pub(super) fn apply_find_edit(
        &mut self,
        start: Pos,
        end: Pos,
        replacement: &str,
        at_ms: u64,
    ) -> Result<bool, String> {
        if self.read_only {
            return Ok(false);
        }
        if self
            .find_section_bounds()?
            .is_some_and(|(first, last)| start < first || end > last)
        {
            return Err("替换位置已超出词条范围".to_owned());
        }
        if self
            .buf
            .slice_parts(start, end, None)
            .try_fold(replacement, |rest, part| rest.strip_prefix(part))
            == Some("")
        {
            return Ok(false);
        }
        self.apply_edit(start, end, replacement, EditKind::Other, at_ms);
        if let Some(scope) = &self.find.section {
            let new_end = self.sel.caret;
            let scope_end = if scope.end.line == end.line {
                Pos::new(new_end.line, new_end.col + scope.end.col - end.col)
            } else {
                Pos::new(new_end.line + scope.end.line - end.line, scope.end.col)
            };
            let close_line = scope.close_line.map(|line| new_end.line + line - end.line);
            let current = self
                .structure
                .sections
                .binary_search_by_key(&scope.tag_line, |section| section.line)
                .ok()
                .map(|index| &self.structure.sections[index]);
            if current.is_some_and(|section| {
                let (first, last) = self.section_body(section);
                section.name == scope.name
                    && section.close.as_ref().map(|(line, _)| *line) == close_line
                    && first <= scope.start
                    && scope_end <= last
                    && self.section_has_clear_boundaries(section)
            }) {
                let scope = self.find.section.as_mut().unwrap();
                scope.end = scope_end;
                scope.close_line = close_line;
                scope.version = self.version;
            }
        }
        Ok(true)
    }

    pub fn replace_all_text(&mut self, new_text: &str, at_ms: u64) {
        if self.read_only {
            return;
        }
        let last_line = self.buf.line_count().saturating_sub(1);
        let end = Pos::new(last_line, self.buf.line(last_line).len());
        self.apply_edit(Pos::default(), end, new_text, EditKind::Other, at_ms);
        self.reveal_caret = true;
    }

    pub fn toggle_comment(&mut self, at_ms: u64) {
        if !self.read_only {
            let op = toggle_comment_op(&self.buf, self.sel);
            self.apply_buffer_op(op, at_ms);
        }
    }

    pub fn duplicate_line(&mut self, at_ms: u64) {
        if !self.read_only {
            let op = duplicate_lines_op(&self.buf, self.sel);
            self.apply_buffer_op(op, at_ms);
        }
    }

    pub fn delete_line(&mut self, at_ms: u64) {
        if !self.read_only {
            let op = delete_lines_op(&self.buf, self.sel);
            self.apply_buffer_op(op, at_ms);
        }
    }

    pub fn move_lines(&mut self, up: bool, at_ms: u64) {
        if !self.read_only
            && let Some(op) = move_lines_op(&self.buf, self.sel, up)
        {
            self.apply_buffer_op(op, at_ms);
        }
    }

    pub fn indent_lines(&mut self, outdent: bool, at_ms: u64) {
        if !self.read_only {
            let op = indent_lines_op(&self.buf, self.sel, outdent);
            self.apply_buffer_op(op, at_ms);
        }
    }

    /// Inserts typed text with IDE auto-closing pair ergonomics for `[` and `` ` ``.
    pub fn insert_typed_smart(&mut self, text: &str, pasted: bool, at_ms: u64) {
        if self.read_only || text.is_empty() || self.replace_block(text, at_ms) {
            return;
        }
        match smart_insert_action(&self.buf, &self.states, self.sel, text, pasted) {
            SmartInsertAction::MoveCaret(pos) => {
                self.set_selection(Selection::collapsed(pos));
                self.reveal_caret = true;
            }
            SmartInsertAction::Edit(op) => self.apply_buffer_op(op, at_ms),
        }
    }

    /// Backspace with empty pair deletion (`[]` or `` `` `` -> deleted together).
    pub fn backspace_smart(&mut self, at_ms: u64) {
        if !self.read_only && !self.replace_block("", at_ms) {
            let op = smart_backspace_op(&self.buf, self.sel);
            self.apply_buffer_op(op, at_ms);
        }
    }

    pub fn replace_all_matches(&mut self, at_ms: u64) -> Result<usize, String> {
        if self.read_only {
            return Ok(0);
        }
        if self.find.query.is_empty() {
            return Ok(0);
        }
        if let Some((start, end)) = self.find_section_bounds()? {
            let body =
                (start.line..end.line + 1).map(|line| self.find_line(line, Some((start, end))).1);
            let (lines, count) = replace_all_in(
                body,
                &self.find.query,
                &self.find.replacement,
                self.find.opts,
            )?;
            if count == 0 {
                return Ok(0);
            }
            let mut replacement = String::new();
            for (offset, line) in lines.into_iter().enumerate() {
                if offset > 0 {
                    replacement.push_str(self.buf.line_ending_after(start.line + offset - 1));
                }
                replacement.push_str(&line);
            }
            let changed = self.apply_find_edit(start, end, &replacement, at_ms)?;
            return Ok(if changed { count } else { 0 });
        }
        let (new_lines, count) = replace_all(
            self.buf.lines(),
            &self.find.query,
            &self.find.replacement,
            self.find.opts,
        )?;
        if count > 0 {
            let joined = self.buf.join_lines(&new_lines);
            let last = self.buf.line_count() - 1;
            let end = Pos::new(last, self.buf.line(last).len());
            let changed = self.apply_find_edit(Pos::default(), end, &joined, at_ms)?;
            return Ok(if changed { count } else { 0 });
        }
        Ok(0)
    }

    pub fn undo(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        if let Some(sel) = self.undo.undo(&mut self.buf) {
            self.set_selection(sel);
            self.advance_revision();
            self.token_cache.clear();
            self.recompute_derived();
            self.reveal_caret = true;
            return true;
        }
        false
    }

    pub fn redo(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        if let Some(sel) = self.undo.redo(&mut self.buf) {
            self.set_selection(sel);
            self.advance_revision();
            self.token_cache.clear();
            self.recompute_derived();
            self.reveal_caret = true;
            return true;
        }
        false
    }

    pub fn adjust_font_size(&mut self, delta: f32) {
        let next = (self.font_size + delta).clamp(
            f32::from(super::MIN_FONT_SIZE),
            f32::from(super::MAX_FONT_SIZE),
        );
        if (next - self.font_size).abs() > 0.1 {
            self.font_size = next;
            self.width_cache.clear();
            self.reveal_caret = true;
        }
    }

    pub fn reset_font_size(&mut self) {
        if (self.font_size - super::DEFAULT_FONT_SIZE).abs() > 0.1 {
            self.font_size = super::DEFAULT_FONT_SIZE;
            self.width_cache.clear();
            self.reveal_caret = true;
        }
    }
}

#[cfg(test)]
mod save_point_tests {
    use super::*;

    fn type_at_caret(ed: &mut CodeEditor, text: &str, time: u64) {
        let caret = ed.caret();
        ed.apply_edit(caret, caret, text, EditKind::Typing, time);
    }

    #[test]
    fn merged_typing_and_deletes_stop_at_the_saved_state() {
        let mut ed = CodeEditor::new();
        ed.set_text(String::new(), false);
        type_at_caret(&mut ed, "a", 1);
        type_at_caret(&mut ed, "字", 2);
        ed.mark_saved();
        let saved_revision = ed.edit_version();
        type_at_caret(&mut ed, "b", 3);
        type_at_caret(&mut ed, "c", 4);
        assert!(ed.is_dirty());
        assert!(ed.undo());
        assert_eq!(ed.text(), "a字");
        assert!(!ed.is_dirty());
        assert_ne!(saved_revision, ed.edit_version());
        assert!(ed.undo());
        assert_eq!(ed.text(), "");
        assert!(ed.is_dirty());
        assert!(ed.redo());
        assert!(!ed.is_dirty());
        assert!(ed.redo());
        assert!(ed.is_dirty());
        ed.apply_edit(Pos::new(0, 5), Pos::new(0, 6), "", EditKind::Delete, 5);
        ed.mark_saved();
        ed.apply_edit(Pos::new(0, 4), Pos::new(0, 5), "", EditKind::Delete, 6);
        assert!(ed.undo());
        assert_eq!(ed.text(), "a字b");
        assert!(!ed.is_dirty());
    }

    #[test]
    fn identical_reload_keeps_undo_but_a_changed_line_ending_drops_it() {
        let mut ed = CodeEditor::new();
        ed.set_text("abc\r\ndef".into(), false);
        type_at_caret(&mut ed, "x", 1);
        ed.mark_saved();
        ed.set_text_keep_view("xabc\r\ndef".into(), false);
        assert!(ed.undo());
        assert!(ed.is_dirty());
        assert!(ed.redo());
        assert!(!ed.is_dirty());
        ed.set_text_keep_view("xabc\ndef".into(), false);
        assert!(!ed.undo());
        assert!(!ed.is_dirty());
    }

    #[test]
    fn branching_does_not_reuse_a_discarded_saved_position() {
        let mut ed = CodeEditor::new();
        ed.set_text("start".into(), false);
        ed.replace_all_text("saved", 1);
        ed.mark_saved();
        assert!(ed.undo());
        ed.replace_all_text("start", 2);
        assert!(ed.redo(), "a no-op must not discard the redo branch");
        assert!(!ed.is_dirty());
        assert!(ed.undo());
        ed.replace_all_text("other", 3);
        assert!(!ed.redo());
        assert!(ed.is_dirty());
        assert!(ed.undo());
        assert!(ed.is_dirty());
        ed.mark_saved();
        type_at_caret(&mut ed, "x", 4);
        assert!(ed.undo());
        assert!(!ed.is_dirty());
    }
}

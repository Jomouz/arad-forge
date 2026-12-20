// SPDX-License-Identifier: GPL-3.0-only
//! Line-oriented UTF-8 text buffer with char-boundary-safe `Pos` and `Selection`.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Hash)]
pub struct Pos {
    pub line: usize,
    /// Byte offset inside `line`, always sitting on a UTF-8 char boundary.
    pub col: usize,
}

impl Pos {
    pub const fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Selection {
    pub anchor: Pos,
    pub caret: Pos,
}

impl Selection {
    pub const fn collapsed(pos: Pos) -> Self {
        Self {
            anchor: pos,
            caret: pos,
        }
    }

    pub const fn new(anchor: Pos, caret: Pos) -> Self {
        Self { anchor, caret }
    }

    pub fn range(&self) -> (Pos, Pos) {
        if self.anchor <= self.caret {
            (self.anchor, self.caret)
        } else {
            (self.caret, self.anchor)
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.caret
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextBuffer {
    lines: Vec<String>,
    line_endings: Vec<&'static str>,
    pub eol: &'static str,
}

impl Default for TextBuffer {
    fn default() -> Self {
        Self {
            lines: vec![String::new()],
            line_endings: Vec::new(),
            eol: "\n",
        }
    }
}

impl TextBuffer {
    pub fn from_text(text: &str) -> Self {
        let mut lines = Vec::new();
        let mut line_endings = Vec::new();
        let bytes = text.as_bytes();
        let mut start = 0usize;
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\r' {
                lines.push(text[start..i].to_owned());
                i += 1;
                if i < bytes.len() && bytes[i] == b'\n' {
                    i += 1;
                    line_endings.push("\r\n");
                } else {
                    line_endings.push("\r");
                }
                start = i;
            } else if bytes[i] == b'\n' {
                lines.push(text[start..i].to_owned());
                line_endings.push("\n");
                i += 1;
                start = i;
            } else {
                i += 1;
            }
        }
        lines.push(text[start..].to_owned());
        let eol = line_endings.first().copied().unwrap_or("\n");
        Self {
            lines,
            line_endings,
            eol,
        }
    }

    pub fn to_text(&self) -> String {
        self.join_lines(&self.lines)
    }

    pub(crate) fn join_lines(&self, lines: &[String]) -> String {
        debug_assert_eq!(lines.len(), self.lines.len());
        let total_len: usize = lines.iter().map(String::len).sum::<usize>()
            + self
                .line_endings
                .iter()
                .map(|ending| ending.len())
                .sum::<usize>();
        let mut out = String::with_capacity(total_len);
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                out.push_str(self.line_endings[i - 1]);
            }
            out.push_str(line);
        }
        out
    }

    pub fn line(&self, i: usize) -> &str {
        self.lines.get(i).map(String::as_str).unwrap_or("")
    }

    pub(crate) fn line_ending_after(&self, line: usize) -> &'static str {
        self.line_endings.get(line).copied().unwrap_or(self.eol)
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn clamp(&self, pos: Pos) -> Pos {
        let line = pos.line.min(self.lines.len().saturating_sub(1));
        let s = &self.lines[line];
        let mut col = pos.col.min(s.len());
        while col > 0 && !s.is_char_boundary(col) {
            col -= 1;
        }
        Pos { line, col }
    }

    /// Inserts text with its original line endings and returns the end position.
    pub fn insert(&mut self, pos: Pos, text: &str) -> Pos {
        let pos = self.clamp(pos);
        if text.is_empty() {
            return pos;
        }
        if !text.contains(['\r', '\n']) {
            self.lines[pos.line].insert_str(pos.col, text);
            return Pos::new(pos.line, pos.col + text.len());
        }

        let tail = self.lines[pos.line].split_off(pos.col);
        let Self {
            lines,
            line_endings,
            ..
        } = Self::from_text(text);
        let mut new_lines = lines.into_iter();
        self.lines[pos.line].push_str(&new_lines.next().unwrap_or_default());
        let mut new_lines: Vec<_> = new_lines.collect();
        let last_col = new_lines.last().map(String::len).unwrap_or(0);
        if let Some(last) = new_lines.last_mut() {
            last.push_str(&tail);
        }
        let inserted_count = new_lines.len();
        self.lines.splice(pos.line + 1..pos.line + 1, new_lines);
        self.line_endings.splice(pos.line..pos.line, line_endings);
        Pos::new(pos.line + inserted_count, last_col)
    }

    /// Deletes the range `[a, b)` and returns the exact removed text for undo.
    pub fn delete(&mut self, a: Pos, b: Pos) -> String {
        let a = self.clamp(a);
        let b = self.clamp(b);
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        if start == end {
            return String::new();
        }
        if start.line == end.line {
            return self.lines[start.line].drain(start.col..end.col).collect();
        }
        let removed = self.slice_exact(start, end);

        let tail = self.lines[end.line][end.col..].to_owned();
        self.lines[start.line].truncate(start.col);
        self.lines[start.line].push_str(&tail);
        self.lines.drain((start.line + 1)..=end.line);
        self.line_endings.drain(start.line..end.line);
        removed
    }

    /// Returns the text in `[a, b)` joined by `\n`.
    pub fn slice(&self, a: Pos, b: Pos) -> String {
        self.slice_parts(a, b, Some("\n")).collect()
    }

    pub(crate) fn slice_exact(&self, a: Pos, b: Pos) -> String {
        self.slice_parts(a, b, None).collect()
    }

    pub(crate) fn slice_parts(
        &self,
        a: Pos,
        b: Pos,
        normalized: Option<&'static str>,
    ) -> impl Iterator<Item = &str> {
        let a = self.clamp(a);
        let b = self.clamp(b);
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        (start.line..=end.line).flat_map(move |line| {
            let text = &self.lines[line];
            let from = if line == start.line { start.col } else { 0 };
            let to = if line == end.line {
                end.col
            } else {
                text.len()
            };
            let ending = if line < end.line {
                normalized.unwrap_or(self.line_endings[line])
            } else {
                ""
            };
            [&text[from..to], ending]
        })
    }

    pub fn prev_pos(&self, pos: Pos) -> Pos {
        let pos = self.clamp(pos);
        if pos.col > 0 {
            let s = &self.lines[pos.line];
            let prev = s[..pos.col]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            Pos::new(pos.line, prev)
        } else if pos.line > 0 {
            let prev_line = pos.line - 1;
            Pos::new(prev_line, self.lines[prev_line].len())
        } else {
            pos
        }
    }

    pub fn next_pos(&self, pos: Pos) -> Pos {
        let pos = self.clamp(pos);
        let s = &self.lines[pos.line];
        if pos.col < s.len() {
            let ch_len = s[pos.col..].chars().next().map(char::len_utf8).unwrap_or(0);
            Pos::new(pos.line, pos.col + ch_len)
        } else if pos.line + 1 < self.lines.len() {
            Pos::new(pos.line + 1, 0)
        } else {
            pos
        }
    }

    pub fn word_range_at(&self, pos: Pos) -> Range<usize> {
        let pos = self.clamp(pos);
        let s = &self.lines[pos.line];
        if s.is_empty() {
            return 0..0;
        }
        let is_word = |c: char| c.is_alphanumeric() || c == '_';

        // Determine pivot byte inside a word if possible.
        let pivot = if pos.col < s.len() && s[pos.col..].chars().next().is_some_and(is_word) {
            pos.col
        } else if pos.col > 0 {
            let prev = s[..pos.col]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            if s[prev..].chars().next().is_some_and(is_word) {
                prev
            } else {
                return pos.col..pos.col;
            }
        } else {
            return pos.col..pos.col;
        };

        let mut start = pivot;
        for (i, ch) in s[..pivot].char_indices().rev() {
            if is_word(ch) {
                start = i;
            } else {
                break;
            }
        }
        let mut end = pivot;
        for (rel, ch) in s[pivot..].char_indices() {
            if is_word(ch) {
                end = pivot + rel + ch.len_utf8();
            } else {
                break;
            }
        }
        start..end
    }

    pub fn leading_ws(&self, line: usize) -> &str {
        let s = self.line(line);
        let end = s
            .char_indices()
            .find(|&(_, c)| c != ' ' && c != '\t')
            .map(|(i, _)| i)
            .unwrap_or(s.len());
        &s[..end]
    }
}

// ---------------------------------------------------------------------------
// Grouped undo/redo stack
// ---------------------------------------------------------------------------

const MAX_UNDO_ENTRIES: usize = 1000;
const MERGE_WINDOW_MS: u64 = 800;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditKind {
    Typing,
    Delete,
    Other,
}

#[derive(Clone, Debug)]
pub struct Edit {
    pub start: Pos,
    pub removed: String,
    pub inserted: String,
    pub before: Selection,
    pub after: Selection,
    pub kind: EditKind,
    pub at_ms: u64,
}

#[derive(Clone, Debug)]
pub struct UndoStack {
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    // A boundary in the current history, not an edit counter. None means the
    // saved state was discarded by branching or by the history size limit.
    saved: Option<usize>,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            saved: Some(0),
        }
    }
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.mark_saved();
    }

    pub fn mark_saved(&mut self) {
        self.saved = Some(self.undo.len());
    }

    #[cfg(feature = "gui")]
    pub(crate) fn mark_recovered_draft(&mut self) {
        self.saved = None;
    }

    pub fn is_dirty(&self) -> bool {
        self.saved != Some(self.undo.len())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn push(&mut self, edit: Edit) {
        if edit.removed == edit.inserted {
            return;
        }
        let can_merge = self.redo.is_empty() && self.is_dirty();
        if self.saved.is_some_and(|saved| saved > self.undo.len()) {
            self.saved = None;
        }
        self.redo.clear();

        if can_merge
            && let Some(prev) = self.undo.last_mut()
            && prev.kind == edit.kind
            && matches!(edit.kind, EditKind::Typing | EditKind::Delete)
            && edit.at_ms.saturating_sub(prev.at_ms) < MERGE_WINDOW_MS
            && !prev.inserted.contains(['\r', '\n'])
            && !prev.removed.contains(['\r', '\n'])
            && !edit.inserted.contains(['\r', '\n'])
            && !edit.removed.contains(['\r', '\n'])
        {
            match edit.kind {
                EditKind::Typing => {
                    let prev_end = Pos::new(prev.start.line, prev.start.col + prev.inserted.len());
                    if edit.removed.is_empty() && edit.start == prev_end {
                        prev.inserted.push_str(&edit.inserted);
                        prev.after = edit.after;
                        prev.at_ms = edit.at_ms;
                        return;
                    }
                }
                EditKind::Delete => {
                    if prev.inserted.is_empty() && edit.inserted.is_empty() {
                        let edit_end =
                            Pos::new(edit.start.line, edit.start.col + edit.removed.len());
                        if edit_end == prev.start {
                            let mut combined = edit.removed;
                            combined.push_str(&prev.removed);
                            prev.removed = combined;
                            prev.start = edit.start;
                            prev.after = edit.after;
                            prev.at_ms = edit.at_ms;
                            return;
                        }
                        if edit.start == prev.start {
                            prev.removed.push_str(&edit.removed);
                            prev.after = edit.after;
                            prev.at_ms = edit.at_ms;
                            return;
                        }
                    }
                }
                EditKind::Other => {}
            }
        }

        self.undo.push(edit);
        if self.undo.len() > MAX_UNDO_ENTRIES {
            let excess = self.undo.len() - MAX_UNDO_ENTRIES;
            self.undo.drain(0..excess);
            self.saved = self.saved.and_then(|saved| saved.checked_sub(excess));
        }
    }

    pub fn undo(&mut self, buf: &mut TextBuffer) -> Option<Selection> {
        let edit = self.undo.pop()?;
        let inserted_end = advance_pos(edit.start, &edit.inserted);
        buf.delete(edit.start, inserted_end);
        buf.insert(edit.start, &edit.removed);
        let sel = edit.before;
        self.redo.push(edit);
        Some(sel)
    }

    pub fn redo(&mut self, buf: &mut TextBuffer) -> Option<Selection> {
        let edit = self.redo.pop()?;
        let removed_end = advance_pos(edit.start, &edit.removed);
        buf.delete(edit.start, removed_end);
        buf.insert(edit.start, &edit.inserted);
        let sel = edit.after;
        self.undo.push(edit);
        Some(sel)
    }
}

fn advance_pos(start: Pos, text: &str) -> Pos {
    if text.is_empty() {
        return start;
    }
    if !text.contains(['\r', '\n']) {
        return Pos::new(start.line, start.col + text.len());
    }
    let buffer = TextBuffer::from_text(text);
    Pos::new(
        start.line + buffer.line_count() - 1,
        buffer.lines.last().unwrap().len(),
    )
}

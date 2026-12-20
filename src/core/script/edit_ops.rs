// SPDX-License-Identifier: GPL-3.0-only
//! Headless line-editing and smart-pair operations over `TextBuffer`.

use super::buffer::{EditKind, Pos, Selection, TextBuffer};

/// Description of a single buffer edit to apply (and optional post-edit caret override).
#[derive(Clone, Debug)]
pub struct BufferOp {
    pub start: Pos,
    pub end: Pos,
    pub text: String,
    pub kind: EditKind,
    pub post_sel: Option<Selection>,
}

/// Computes the inclusive `(start_line, end_line)` covered by `sel`.
pub fn selected_line_range(sel: Selection) -> (usize, usize) {
    let (s, e) = sel.range();
    let end_line = if e.col == 0 && e.line > s.line {
        e.line - 1
    } else {
        e.line
    };
    (s.line, end_line)
}

pub fn toggle_comment_op(buf: &TextBuffer, sel: Selection) -> BufferOp {
    let (start_line, end_line) = selected_line_range(sel);
    let all_commented = (start_line..=end_line).all(|l| {
        let t = buf.line(l).trim_start();
        t.is_empty() || t.starts_with("//")
    });
    let mut new_block = String::new();
    for l in start_line..=end_line {
        if l > start_line {
            new_block.push_str(buf.line_ending_after(l - 1));
        }
        let line = buf.line(l);
        if all_commented {
            if let Some(ws_end) = line.find("//") {
                let prefix = &line[..ws_end];
                let rest = &line[ws_end + 2..];
                let rest = rest.strip_prefix(' ').unwrap_or(rest);
                new_block.push_str(prefix);
                new_block.push_str(rest);
            } else {
                new_block.push_str(line);
            }
        } else {
            let ws = buf.leading_ws(l);
            new_block.push_str(ws);
            new_block.push_str("// ");
            new_block.push_str(&line[ws.len()..]);
        }
    }
    BufferOp {
        start: Pos::new(start_line, 0),
        end: Pos::new(end_line, buf.line(end_line).len()),
        text: new_block,
        kind: EditKind::Other,
        post_sel: None,
    }
}

pub fn duplicate_lines_op(buf: &TextBuffer, sel: Selection) -> BufferOp {
    let (start_line, end_line) = selected_line_range(sel);
    let mut block = String::from(buf.line_ending_after(end_line));
    for l in start_line..=end_line {
        if l > start_line {
            block.push_str(buf.line_ending_after(l - 1));
        }
        block.push_str(buf.line(l));
    }
    let insert_at = Pos::new(end_line, buf.line(end_line).len());
    BufferOp {
        start: insert_at,
        end: insert_at,
        text: block,
        kind: EditKind::Other,
        post_sel: None,
    }
}

pub fn delete_lines_op(buf: &TextBuffer, sel: Selection) -> BufferOp {
    let (start_line, end_line) = selected_line_range(sel);
    let (start, end) = if end_line + 1 < buf.line_count() {
        (Pos::new(start_line, 0), Pos::new(end_line + 1, 0))
    } else if start_line > 0 {
        let prev = start_line - 1;
        (
            Pos::new(prev, buf.line(prev).len()),
            Pos::new(end_line, buf.line(end_line).len()),
        )
    } else {
        (Pos::new(0, 0), Pos::new(0, buf.line(0).len()))
    };
    BufferOp {
        start,
        end,
        text: String::new(),
        kind: EditKind::Other,
        post_sel: None,
    }
}

pub fn move_lines_op(buf: &TextBuffer, sel: Selection, up: bool) -> Option<BufferOp> {
    let (s, _) = sel.range();
    let (start_line, end_line) = selected_line_range(sel);
    if up {
        if start_line == 0 {
            return None;
        }
        let swap_line = start_line - 1;
        let mut block = String::new();
        for l in start_line..=end_line {
            block.push_str(buf.line(l));
            block.push_str(buf.line_ending_after(l - 1));
        }
        block.push_str(buf.line(swap_line));
        Some(BufferOp {
            start: Pos::new(swap_line, 0),
            end: Pos::new(end_line, buf.line(end_line).len()),
            text: block,
            kind: EditKind::Other,
            post_sel: Some(Selection::collapsed(Pos::new(s.line - 1, s.col))),
        })
    } else {
        if end_line + 1 >= buf.line_count() {
            return None;
        }
        let swap_line = end_line + 1;
        let mut block = String::from(buf.line(swap_line));
        for l in start_line..=end_line {
            block.push_str(buf.line_ending_after(l));
            block.push_str(buf.line(l));
        }
        Some(BufferOp {
            start: Pos::new(start_line, 0),
            end: Pos::new(swap_line, buf.line(swap_line).len()),
            text: block,
            kind: EditKind::Other,
            post_sel: Some(Selection::collapsed(Pos::new(s.line + 1, s.col))),
        })
    }
}

pub fn indent_lines_op(buf: &TextBuffer, sel: Selection, outdent: bool) -> BufferOp {
    let (s, e) = sel.range();
    if !outdent && s.line == e.line && sel.is_empty() {
        return BufferOp {
            start: s,
            end: e,
            text: "\t".into(),
            kind: EditKind::Typing,
            post_sel: None,
        };
    }
    let (start_line, end_line) = selected_line_range(sel);
    let mut block = String::new();
    for l in start_line..=end_line {
        if l > start_line {
            block.push_str(buf.line_ending_after(l - 1));
        }
        let line = buf.line(l);
        if outdent {
            if let Some(rest) = line.strip_prefix('\t') {
                block.push_str(rest);
            } else {
                let spaces = line.bytes().take(4).take_while(|&b| b == b' ').count();
                block.push_str(&line[spaces..]);
            }
        } else {
            block.push('\t');
            block.push_str(line);
        }
    }
    BufferOp {
        start: Pos::new(start_line, 0),
        end: Pos::new(end_line, buf.line(end_line).len()),
        text: block,
        kind: EditKind::Other,
        post_sel: None,
    }
}

/// Outcome of smart typed insertion (either skipping over a closing bracket or applying a `BufferOp`).
pub enum SmartInsertAction {
    MoveCaret(Pos),
    Edit(BufferOp),
}

pub fn smart_insert_action(
    buf: &TextBuffer,
    states: &[bool],
    sel: Selection,
    text: &str,
    pasted: bool,
) -> SmartInsertAction {
    if !pasted && sel.is_empty() {
        let line_str = buf.line(sel.caret.line);
        let col = sel.caret.col.min(line_str.len());
        let next_ch = line_str[col..].chars().next();

        if (text == "]" && next_ch == Some(']')) || (text == "`" && next_ch == Some('`')) {
            return SmartInsertAction::MoveCaret(Pos::new(sel.caret.line, col + 1));
        }
        if text == "[" && !next_ch.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            return SmartInsertAction::Edit(BufferOp {
                start: sel.caret,
                end: sel.caret,
                text: "[]".into(),
                kind: EditKind::Typing,
                post_sel: Some(Selection::collapsed(Pos::new(sel.caret.line, col + 1))),
            });
        }
        if text == "`" {
            let in_str = states.get(sel.caret.line).copied().unwrap_or(false);
            let ticks_before = line_str[..col].bytes().filter(|&b| b == b'`').count();
            let currently_open = in_str ^ (ticks_before % 2 == 1);
            if !currently_open && !next_ch.is_some_and(|c| c.is_alphanumeric()) {
                return SmartInsertAction::Edit(BufferOp {
                    start: sel.caret,
                    end: sel.caret,
                    text: "``".into(),
                    kind: EditKind::Typing,
                    post_sel: Some(Selection::collapsed(Pos::new(sel.caret.line, col + 1))),
                });
            }
        }
    }
    let (a, b) = sel.range();
    SmartInsertAction::Edit(BufferOp {
        start: a,
        end: b,
        text: text.to_owned(),
        kind: if pasted {
            EditKind::Other
        } else {
            EditKind::Typing
        },
        post_sel: None,
    })
}

pub fn smart_backspace_op(buf: &TextBuffer, sel: Selection) -> BufferOp {
    if !sel.is_empty() {
        let (a, b) = sel.range();
        return BufferOp {
            start: a,
            end: b,
            text: String::new(),
            kind: EditKind::Delete,
            post_sel: None,
        };
    }
    let pos = sel.caret;
    let line_str = buf.line(pos.line);
    if pos.col > 0 && pos.col < line_str.len() {
        let prev = line_str[..pos.col].chars().next_back();
        let next = line_str[pos.col..].chars().next();
        if matches!(
            (prev, next),
            (Some('['), Some(']')) | (Some('`'), Some('`'))
        ) {
            return BufferOp {
                start: Pos::new(pos.line, pos.col - 1),
                end: Pos::new(pos.line, pos.col + 1),
                text: String::new(),
                kind: EditKind::Delete,
                post_sel: None,
            };
        }
    }
    BufferOp {
        start: buf.prev_pos(pos),
        end: pos,
        text: String::new(),
        kind: EditKind::Delete,
        post_sel: None,
    }
}

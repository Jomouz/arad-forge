// SPDX-License-Identifier: GPL-3.0-only
//! Section hierarchy, open/close pairing, fold ranges, breadcrumbs, and orphan detection.

use std::ops::Range;

use crate::core::catalog::normalize_tag;
use crate::core::script::syntax::{TokenKind, line_string_states, tokenize_line};

/// `(line_index, byte_range_in_line)` locating a tag token.
pub type TagSpan = (usize, Range<usize>);

#[derive(Clone, Debug)]
pub struct Section {
    /// Raw tag name inside brackets (without `[` and `]`).
    pub name: String,
    /// Normalized tag key (`tags::normalize_tag`).
    pub norm: String,
    pub line: usize,
    pub col: Range<usize>,
    pub end_line: usize,
    pub close: Option<(usize, Range<usize>)>,
    pub depth: usize,
}

#[derive(Clone, Debug, Default)]
pub struct DocStructure {
    pub sections: Vec<Section>,
    pub orphans: Vec<(usize, Range<usize>, String)>,
}

#[derive(Clone, Debug)]
enum EventKind {
    Open(usize),  // index into sections
    Close(usize), // index into sections of matched opener
}

#[derive(Clone, Debug)]
struct Event {
    line: usize,
    kind: EventKind,
    depth: usize,
}

/// Analyzes the section structure of `lines` given `states` (`line_string_states`).
pub fn analyze(lines: &[impl AsRef<str>], states: &[bool]) -> DocStructure {
    let mut sections: Vec<Section> = Vec::new();
    let mut orphans: Vec<(usize, Range<usize>, String)> = Vec::new();

    // Pass 1: collect first non-whitespace Tag/CloseTag token on each line not starting in string.
    let mut raw_events: Vec<(usize, Range<usize>, bool /*is_close*/, String, String)> = Vec::new();
    for (line_idx, line) in lines.iter().enumerate() {
        let line = line.as_ref();
        if states.get(line_idx).copied().unwrap_or(false) || !line.contains('[') {
            continue;
        }
        let (toks, _) = tokenize_line(line, false);
        let first = toks
            .into_iter()
            .find(|t| !(t.kind == TokenKind::Text && line[t.range.clone()].trim().is_empty()));
        let Some(tok) = first else {
            continue;
        };
        match tok.kind {
            TokenKind::Tag => {
                let raw = &line[tok.range.start + 1..tok.range.end - 1];
                let norm = normalize_tag(raw);
                if !norm.is_empty() {
                    raw_events.push((line_idx, tok.range, false, raw.to_owned(), norm));
                }
            }
            TokenKind::CloseTag => {
                let raw = &line[tok.range.start + 2..tok.range.end - 1];
                let norm = normalize_tag(raw);
                if !norm.is_empty() {
                    raw_events.push((line_idx, tok.range, true, raw.to_owned(), norm));
                }
            }
            _ => {}
        }
    }

    // Pass 2: pair open/close tags with a stack.
    let mut stack: Vec<usize> = Vec::new();
    let mut matched_events: Vec<Event> = Vec::new();

    for (line_idx, range, is_close, name, norm) in raw_events {
        if !is_close {
            let sec_idx = sections.len();
            sections.push(Section {
                name,
                norm,
                line: line_idx,
                col: range,
                end_line: line_idx,
                close: None,
                depth: 0,
            });
            stack.push(sec_idx);
            matched_events.push(Event {
                line: line_idx,
                kind: EventKind::Open(sec_idx),
                depth: 0,
            });
        } else if let Some(pos) = stack.iter().rposition(|&idx| sections[idx].norm == norm) {
            let opener_idx = stack[pos];
            sections[opener_idx].close = Some((line_idx, range));
            stack.truncate(pos);
            matched_events.push(Event {
                line: line_idx,
                kind: EventKind::Close(opener_idx),
                depth: 0,
            });
        } else {
            orphans.push((line_idx, range, format!("[/{name}]")));
        }
    }

    // Pass 3: compute depth = number of explicitly closed sections strictly enclosing the event.
    let mut open_closed_depth = 0usize;
    for ev in &mut matched_events {
        match ev.kind {
            EventKind::Open(idx) => {
                ev.depth = open_closed_depth;
                sections[idx].depth = open_closed_depth;
                if sections[idx].close.is_some() {
                    open_closed_depth += 1;
                }
            }
            EventKind::Close(idx) => {
                open_closed_depth = open_closed_depth.saturating_sub(1);
                ev.depth = sections[idx].depth;
            }
        }
    }

    // Pass 4: compute `end_line` for closed and leaf sections.
    let last_line = lines.len().saturating_sub(1);
    for (ev_i, ev) in matched_events.iter().enumerate() {
        let EventKind::Open(idx) = ev.kind else {
            continue;
        };
        if let Some((close_line, _)) = sections[idx].close {
            sections[idx].end_line = close_line;
        } else {
            let my_depth = sections[idx].depth;
            let mut end = last_line;
            for next in &matched_events[ev_i + 1..] {
                if next.depth <= my_depth {
                    end = next.line.saturating_sub(1);
                    break;
                }
            }
            while end > sections[idx].line && lines[end].as_ref().trim().is_empty() {
                end -= 1;
            }
            sections[idx].end_line = end.max(sections[idx].line);
        }
    }

    DocStructure { sections, orphans }
}

impl DocStructure {
    /// Returns `(start_line, end_line)` for every section spanning more than one line.
    pub fn fold_ranges(&self) -> Vec<(usize, usize)> {
        self.sections
            .iter()
            .filter(|s| s.end_line > s.line)
            .map(|s| (s.line, s.end_line))
            .collect()
    }

    /// Returns indices of sections containing `line`, outermost first.
    pub fn breadcrumb(&self, line: usize) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .sections
            .iter()
            .enumerate()
            .filter(|(_, s)| s.line <= line && line <= s.end_line)
            .map(|(i, _)| i)
            .collect();
        out.sort_by_key(|&i| (self.sections[i].depth, self.sections[i].line));
        out
    }

    /// Returns the paired `(open, close)` locations if `(line, col)` is on a paired open or close tag.
    pub fn matching(&self, line: usize, col: usize) -> Option<(TagSpan, TagSpan)> {
        for s in &self.sections {
            let Some((cl, ref cr)) = s.close else {
                continue;
            };
            if s.line == line && col >= s.col.start && col <= s.col.end {
                return Some(((s.line, s.col.clone()), (cl, cr.clone())));
            }
            if cl == line && col >= cr.start && col <= cr.end {
                return Some(((s.line, s.col.clone()), (cl, cr.clone())));
            }
        }
        None
    }

    pub fn section_at(&self, line: usize) -> Option<&Section> {
        self.sections.iter().find(|s| s.line == line)
    }
}

// ---------------------------------------------------------------------------
// Safe tab-based PVF script formatter
// ---------------------------------------------------------------------------

/// Re-indents `lines` with tabs according to `analyze`.
/// Only leading whitespace changes; lines starting inside a multi-line string are untouched.
pub fn format_document(lines: &[String], states: &[bool]) -> Vec<String> {
    let st = analyze(lines, states);

    let mut close_depths = vec![None; lines.len()];
    let mut open_depths = vec![None; lines.len()];
    for s in &st.sections {
        open_depths[s.line] = Some(s.depth);
        if let Some((cl, _)) = s.close {
            close_depths[cl] = Some(s.depth);
        }
    }

    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        if states.get(i).copied().unwrap_or(false) {
            out.push(line.clone());
            continue;
        }
        let trimmed = line.trim_start_matches([' ', '\t']);
        if trimmed.is_empty() {
            out.push(String::new());
            continue;
        }
        let indent = if let Some(d) = open_depths[i] {
            d
        } else if let Some(d) = close_depths[i] {
            d
        } else {
            let bc = st.breadcrumb(i);
            if let Some(&inner_idx) = bc.last() {
                st.sections[inner_idx].depth + 1
            } else {
                0
            }
        };
        let mut formatted = String::with_capacity(indent + trimmed.len());
        for _ in 0..indent {
            formatted.push('\t');
        }
        formatted.push_str(trimmed);
        out.push(formatted);
    }
    out
}

/// Checks whether two documents have identical non-whitespace token streams (string contents verbatim).
pub fn tokens_equal_ignoring_ws(a: &[String], b: &[String]) -> bool {
    collect_sig_tokens(a) == collect_sig_tokens(b)
}

fn collect_sig_tokens(lines: &[String]) -> Vec<(TokenKind, String)> {
    let states = line_string_states(lines);
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let in_str = states[i];
        let (toks, _) = tokenize_line(line, in_str);
        for t in toks {
            let slice = &line[t.range];
            if t.kind == TokenKind::Text {
                for word in slice.split_whitespace() {
                    out.push((TokenKind::Text, word.to_owned()));
                }
            } else {
                out.push((t.kind, slice.to_owned()));
            }
        }
    }
    out
}

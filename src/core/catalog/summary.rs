// SPDX-License-Identifier: GPL-3.0-only
//! Conservative value indexing for bookmark tables. Never infer an enum from a trailing number.

use std::collections::BTreeMap;

use super::tags::{clean_bookmark_summary, normalize_tag};
use crate::core::script::structure::Section;
use crate::core::script::syntax::{TokenKind, tokenize_line};

/// Reindexes explicit symbolic enum rows; conflicting/compound explanations stay unresolved.
pub fn enum_bookmark_index(comment: &str) -> BTreeMap<String, Option<String>> {
    let mut values: BTreeMap<String, Option<String>> = BTreeMap::new();
    for line in comment.split(['\r', '\n']) {
        let Some((key, label)) = enum_row(line) else {
            continue;
        };
        if label.contains(['[', ']', '`']) {
            continue;
        }
        let key = normalize_tag(key);
        let label = label.trim().to_owned();
        values
            .entry(key)
            .and_modify(|old| {
                if old.as_ref() != Some(&label) {
                    *old = None;
                }
            })
            .or_insert(Some(label));
    }
    values
}

pub(super) fn enum_row(line: &str) -> Option<(&str, &str)> {
    let line = line.trim().trim_start_matches('/').trim();
    let quoted = line.starts_with('`');
    let line = line.strip_prefix('`').unwrap_or(line);
    let tail = line.strip_prefix('[')?;
    let end = tail.find(']')?;
    let key = &tail[..end];
    if key.is_empty() || key.starts_with('/') {
        return None;
    }
    let rest = tail[end + 1..].trim();
    let rest = if quoted {
        rest.strip_prefix('`')?.trim()
    } else {
        rest
    };
    let label = if let Some(rest) = rest.strip_prefix('=') {
        rest.trim()
    } else if quoted {
        rest
    } else {
        return None;
    };
    if label.is_empty() {
        return None;
    }
    Some((key, label))
}

/// Read the first complete backtick value of this occurrence only, including multiline fields.
/// Stop at another tag or malformed token; numbers after the value are not enum identifiers.
pub fn section_symbol_value<'a>(section: &Section, lines: &'a [String]) -> Option<&'a str> {
    for row in section.line..=section.end_line.min(lines.len().saturating_sub(1)) {
        let line = lines.get(row)?;
        let text = if row == section.line {
            line.get(section.col.end..)?
        } else {
            line
        };
        let (tokens, _) = tokenize_line(text, false);
        for token in tokens {
            let value = &text[token.range];
            match token.kind {
                TokenKind::Text if value.trim().is_empty() => continue,
                TokenKind::Comment => break,
                TokenKind::Str => return value.strip_prefix('`')?.strip_suffix('`'),
                _ => return None,
            }
        }
    }
    None
}

pub fn value_bookmark_summary(comment: &str, value: &str, max_chars: usize) -> Option<String> {
    // Bare numbers, paths and free text must not accidentally match a symbolic table.
    let value = value.trim().strip_prefix('[')?.strip_suffix(']')?;
    let index = enum_bookmark_index(comment);
    let label = index.get(&normalize_tag(value))?.as_deref()?;
    clean_bookmark_summary(label, max_chars)
}

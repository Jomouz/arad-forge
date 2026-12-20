// SPDX-License-Identifier: GPL-3.0-only
//! PVF script syntax tokenizer with multi-line backtick string tracking.

use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Text,
    Tag,
    CloseTag,
    Str,
    Link,
    Number,
    Comment,
    Header,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub range: Range<usize>,
    pub kind: TokenKind,
}

/// Do not treat fragments of decimals, exponents or expressions as PVF operands.
pub(crate) fn whole_number(text: &str, span: &Range<usize>) -> bool {
    let before = text[..span.start].chars().next_back();
    let after = &text[span.end..];
    before.is_none_or(|ch| ch.is_whitespace() || matches!(ch, ']' | '`' | '>' | '\u{feff}'))
        && (after.starts_with("//")
            || after
                .chars()
                .next()
                .is_none_or(|ch| ch.is_whitespace() || matches!(ch, '[' | '`' | '<')))
}

pub(crate) fn parse_string_link(raw: &str) -> Option<(i32, &str)> {
    let (id, key) = raw.strip_prefix('<')?.strip_suffix('>')?.split_once("::")?;
    let key = key.split_once('`').map_or(key, |(key, _)| key);
    Some((id.trim().parse().ok()?, key.trim()))
}

/// Tokenizes a single line of PVF script, returning `(tokens, ends_in_string)`.
pub fn tokenize_line(line: &str, starts_in_string: bool) -> (Vec<Token>, bool) {
    let mut tokens = Vec::new();
    let Ok(quoted) = visit_line(line, starts_in_string, |token| {
        push_merged(&mut tokens, token.range, token.kind);
        Ok::<_, std::convert::Infallible>(())
    });
    (tokens, quoted)
}

/// Stream tokens without allocating a vector proportional to the line length.
/// Adjacent plain text fragments are coalesced only by `tokenize_line`.
pub(crate) fn visit_line<E>(
    line: &str,
    starts_in_string: bool,
    visit: impl FnMut(Token) -> Result<(), E>,
) -> Result<bool, E> {
    visit_line_impl(line, starts_in_string, false, visit)
}

/// Plain-text LST registries also quote individual operands with single or double quotes.
pub(crate) fn visit_lst_line<E>(
    line: &str,
    starts_in_string: bool,
    visit: impl FnMut(Token) -> Result<(), E>,
) -> Result<bool, E> {
    visit_line_impl(line, starts_in_string, true, visit)
}

fn visit_line_impl<E>(
    line: &str,
    starts_in_string: bool,
    lst_quotes: bool,
    mut visit: impl FnMut(Token) -> Result<(), E>,
) -> Result<bool, E> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut in_str = starts_in_string;

    let mut seen_non_ws = false;
    // A failed delimiter scan covers all subsequent opening characters up to
    // that boundary. Avoid rescanning the same unterminated suffix per byte.
    let mut skip_tag_until = 0;
    let mut skip_link_until = 0;
    let mut last_separator = None;
    let mut preview_end = None;

    while i < len {
        if in_str {
            let start = i;
            if let Some(rel) = bytes[i..].iter().position(|&b| b == b'`') {
                let end = i + rel + 1;
                visit(Token {
                    range: start..end,
                    kind: TokenKind::Str,
                })?;
                i = end;
                in_str = false;
                seen_non_ws = true;
            } else {
                visit(Token {
                    range: start..len,
                    kind: TokenKind::Str,
                })?;
                return Ok(true);
            }
            continue;
        }

        let b = bytes[i];
        if b == b' ' || b == b'\t' {
            let start = i;
            while i < len && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            visit(Token {
                range: start..i,
                kind: TokenKind::Text,
            })?;
            continue;
        }

        // 1. Line comment `//`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            visit(Token {
                range: i..len,
                kind: TokenKind::Comment,
            })?;
            return Ok(false);
        }

        if lst_quotes
            && matches!(b, b'\'' | b'"')
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && let Some(close) = bytes[i + 1..].iter().position(|&quote| quote == b)
        {
            let end = i + close + 2;
            visit(Token {
                range: i..end,
                kind: TokenKind::Str,
            })?;
            i = end;
            seen_non_ws = true;
            continue;
        }

        // 2. Backtick string start
        if b == b'`' {
            let start = i;
            i += 1;
            seen_non_ws = true;
            if let Some(rel) = bytes[i..].iter().position(|&c| c == b'`') {
                let end = i + rel + 1;
                visit(Token {
                    range: start..end,
                    kind: TokenKind::Str,
                })?;
                i = end;
            } else {
                visit(Token {
                    range: start..len,
                    kind: TokenKind::Str,
                })?;
                return Ok(true);
            }
            continue;
        }

        // 3. `#PVF_File` header as first non-whitespace word
        if !seen_non_ws && line[i..].starts_with("#PVF_File") {
            let end = i + "#PVF_File".len();
            let boundary = end == len || bytes[end].is_ascii_whitespace();
            if boundary {
                visit(Token {
                    range: i..end,
                    kind: TokenKind::Header,
                })?;
                i = end;
                seen_non_ws = true;
                continue;
            }
        }

        seen_non_ws = true;

        // 4. `[tag]` or `[/tag]` (same line, no backtick inside)
        if b == b'[' && i >= skip_tag_until {
            skip_tag_until = line[i + 1..].find([']', '`']).map_or(len, |at| i + 1 + at);
        }
        if b == b'[' && bytes.get(skip_tag_until) == Some(&b']') {
            let end = skip_tag_until + 1;
            let kind = if i + 1 < end - 1 && bytes[i + 1] == b'/' {
                TokenKind::CloseTag
            } else {
                TokenKind::Tag
            };
            visit(Token {
                range: i..end,
                kind,
            })?;
            i = end;
            continue;
        }

        // 5. String link `<id::name>` with an optional backtick-delimited preview.
        if b == b'<' && i >= skip_link_until {
            skip_link_until = line[i + 1..].find(['>', '`']).map_or(len, |at| i + 1 + at);
            last_separator = line[i + 1..skip_link_until]
                .rfind("::")
                .map(|at| i + 1 + at);
            preview_end = None;
        }
        if b == b'<' && skip_link_until < len && last_separator.is_some_and(|at| i < at) {
            let boundary = skip_link_until;
            let end = if bytes[boundary] == b'>' {
                Some(boundary + 1)
            } else {
                // A preview link requires a numeric table ID before the first
                // separator. Never rescan nested '<' prefixes as candidate IDs.
                let head = &line[i + 1..boundary];
                let valid_id = head.find(['<', ':']).is_some_and(|n| {
                    head[n..].starts_with("::") && head[..n].trim().parse::<i32>().is_ok()
                });
                if valid_id {
                    *preview_end.get_or_insert_with(|| {
                        line[boundary + 1..]
                            .find("`>")
                            .map(|close| boundary + 1 + close + 2)
                    })
                } else {
                    None
                }
            };
            if let Some(end) = end {
                visit(Token {
                    range: i..end,
                    kind: TokenKind::Link,
                })?;
                i = end;
                continue;
            }
        }

        // 6. Number `[+-]?\d+(\.\d+)?` not adjacent to alphanumeric or `_`.
        // Legacy text scripts commonly spell positive stat bonuses as +120.
        let prev_is_ident = i > 0 && {
            let prev_ch = line[..i].chars().next_back().unwrap_or(' ');
            prev_ch.is_alphanumeric() || prev_ch == '_'
        };
        let sign = matches!(b, b'+' | b'-');
        if !prev_is_ident
            && (b.is_ascii_digit() || (sign && i + 1 < len && bytes[i + 1].is_ascii_digit()))
        {
            let start = i;
            if sign {
                i += 1;
            }
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < len && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                i += 1;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let next_is_ident = i < len && {
                let next_ch = line[i..].chars().next().unwrap_or(' ');
                next_ch.is_alphanumeric() || next_ch == '_'
            };
            if !next_is_ident {
                visit(Token {
                    range: start..i,
                    kind: TokenKind::Number,
                })?;
                continue;
            }
            // Fall through as Text
            visit(Token {
                range: start..i,
                kind: TokenKind::Text,
            })?;
            continue;
        }

        // 7. Anything else -> Text (advance one UTF-8 char)
        let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        visit(Token {
            range: i..i + ch_len,
            kind: TokenKind::Text,
        })?;
        i += ch_len;
    }

    Ok(in_str)
}

fn push_merged(tokens: &mut Vec<Token>, range: Range<usize>, kind: TokenKind) {
    if kind == TokenKind::Text
        && let Some(last) = tokens.last_mut()
        && last.kind == TokenKind::Text
        && last.range.end == range.start
    {
        last.range.end = range.end;
        return;
    }
    tokens.push(Token { range, kind });
}

/// Computes `starts_in_string` for every line in `lines`.
pub fn line_string_states(lines: &[impl AsRef<str>]) -> Vec<bool> {
    let mut states = Vec::with_capacity(lines.len());
    let mut in_str = false;
    for line in lines {
        let line = line.as_ref();
        states.push(in_str);
        if line.as_bytes().contains(&b'`') {
            in_str = tokenize_line(line, in_str).1;
        }
    }
    states
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_long_prefixes_do_not_hide_later_tags_and_links() {
        let line = format!(
            "{}{} `text` [ok] <1::key`preview`> <2::plain>",
            "[".repeat(100_000),
            "<".repeat(100_000)
        );
        let (tokens, quoted) = tokenize_line(&line, false);
        assert!(!quoted);
        let hits: Vec<_> = tokens
            .into_iter()
            .filter(|t| matches!(t.kind, TokenKind::Tag | TokenKind::Link))
            .map(|t| &line[t.range])
            .collect();
        assert_eq!(hits, ["[ok]", "<1::key`preview`>", "<2::plain>"]);
    }
}

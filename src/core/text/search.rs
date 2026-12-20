// SPDX-License-Identifier: GPL-3.0-only
//! Pattern matching and in-document find/replace:
//! - Zero-dependency VB `Like` wildcard matcher (`*`, `?`, `#`)
//! - Shared Simplified/Traditional keyword matcher for archive search
//! - Lightweight `regex-lite` find & replace with Unicode whole-word boundaries and `$1` captures

use std::ops::Range;

use regex_lite::{Regex, RegexBuilder};

use crate::core::text::encoding::{to_simplified, to_taiwan_variants, to_traditional};

const MAX_MATCHES: usize = 50_000;

/// VB `LikeOperator.LikeString` equivalent:
/// `*` = 0+ chars, `?` = single char, `#` = single ASCII digit `[0-9]`, case-sensitive.
pub fn like(source: &str, pattern: &str) -> bool {
    if !pattern.contains(['*', '?', '#']) {
        return source == pattern;
    }
    let s: Vec<char> = source.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let (mut si, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_si = 0usize;

    while si < s.len() {
        if pi < p.len() {
            match p[pi] {
                '*' => {
                    star_pi = Some(pi);
                    star_si = si;
                    pi += 1;
                    continue;
                }
                '?' => {
                    si += 1;
                    pi += 1;
                    continue;
                }
                '#' if s[si].is_ascii_digit() => {
                    si += 1;
                    pi += 1;
                    continue;
                }
                ch if ch != '#' && ch == s[si] => {
                    si += 1;
                    pi += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some(sp) = star_pi {
            star_si += 1;
            si = star_si;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Precomputed keyword matcher supporting exact/prefix/substring/wildcard +
/// bidirectional Simplified / Traditional / Taiwan-variant Chinese matching.
pub struct KeywordMatcher {
    kw: String,
    kw_lower: String,
    alts: Vec<(String, String)>,
    start_match: bool,
    use_like: bool,
}

impl KeywordMatcher {
    pub fn new(keyword: &str, start_match: bool, use_like: bool) -> Self {
        let kw_lower = keyword.to_lowercase();
        let mut alts: Vec<(String, String)> = Vec::new();
        if !keyword.is_ascii() {
            let mut push_alt = |cand: String| {
                if cand.is_empty() || cand == keyword {
                    return;
                }
                let lower = cand.to_lowercase();
                if lower != kw_lower && !alts.iter().any(|(_, l)| l == &lower) {
                    alts.push((cand, lower));
                }
            };
            let trad = to_traditional(keyword);
            let tw_trad = to_taiwan_variants(&trad);
            push_alt(trad);
            push_alt(tw_trad);
            push_alt(to_taiwan_variants(keyword));
            push_alt(to_simplified(keyword));
        }
        Self {
            kw: keyword.to_owned(),
            kw_lower,
            alts,
            start_match,
            use_like,
        }
    }

    pub fn matches(&self, candidate: &str) -> bool {
        if self.use_like {
            return like(candidate, &self.kw)
                || self.alts.iter().any(|(raw, _)| like(candidate, raw));
        }
        let low = candidate.to_lowercase();
        if self.start_match {
            low.starts_with(&self.kw_lower) || self.alts.iter().any(|(_, l)| low.starts_with(l))
        } else {
            low.contains(&self.kw_lower) || self.alts.iter().any(|(_, l)| low.contains(l))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

fn build_regex(query: &str, opts: SearchOptions) -> Result<Regex, String> {
    let pattern = if opts.regex {
        query.to_owned()
    } else {
        regex_lite::escape(query)
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!opts.case_sensitive)
        .build()
        .map_err(|e| format!("正则表达式无效: {e}"))
}

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[inline]
fn is_word_boundary(line: &str, start: usize, end: usize) -> bool {
    line[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !is_word_char(c))
        && line[end..].chars().next().is_none_or(|c| !is_word_char(c))
}

/// Finds all matches per line, capped at 50,000 matches.
pub fn find_all(
    lines: &[String],
    query: &str,
    opts: SearchOptions,
) -> Result<Vec<(usize, Range<usize>)>, String> {
    Ok(find_matches(lines, query, opts)?.ranges)
}

#[derive(Default)]
pub struct FindMatches {
    pub ranges: Vec<(usize, Range<usize>)>,
    pub truncated: bool,
}

/// Finds the first 50,000 matches and reports whether more matches are available.
pub fn find_matches(
    lines: &[String],
    query: &str,
    opts: SearchOptions,
) -> Result<FindMatches, String> {
    find_matches_in(lines.iter().map(String::as_str), query, opts)
}

pub(crate) fn find_matches_in<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    query: &str,
    opts: SearchOptions,
) -> Result<FindMatches, String> {
    if query.is_empty() {
        return Ok(FindMatches::default());
    }
    let re = build_regex(query, opts)?;
    let mut out = Vec::new();
    for (line_idx, line) in lines.into_iter().enumerate() {
        for m in re.find_iter(line) {
            if m.start() == m.end()
                || (opts.whole_word && !is_word_boundary(line, m.start(), m.end()))
            {
                continue;
            }
            if out.len() == MAX_MATCHES {
                return Ok(FindMatches {
                    ranges: out,
                    truncated: true,
                });
            }
            out.push((line_idx, m.range()));
        }
    }
    Ok(FindMatches {
        ranges: out,
        truncated: false,
    })
}

#[cfg(feature = "gui")]
pub(crate) fn replacement_for_match(
    line: &str,
    range: Range<usize>,
    query: &str,
    repl: &str,
    opts: SearchOptions,
) -> Result<Option<String>, String> {
    if !opts.regex {
        return Ok(Some(repl.to_owned()));
    }
    let re = build_regex(query, opts)?;
    let Some(caps) = re.captures_at(line, range.start) else {
        return Ok(None);
    };
    if !caps.get(0).is_some_and(|m| m.range() == range) {
        return Ok(None);
    }
    let mut text = String::new();
    caps.expand(repl, &mut text);
    Ok(Some(text))
}

/// Replaces all occurrences across `lines` and counts matches whose text changed.
pub fn replace_all(
    lines: &[String],
    query: &str,
    repl: &str,
    opts: SearchOptions,
) -> Result<(Vec<String>, usize), String> {
    replace_all_in(lines.iter().map(String::as_str), query, repl, opts)
}

pub(crate) fn replace_all_in<'a>(
    lines: impl ExactSizeIterator<Item = &'a str>,
    query: &str,
    repl: &str,
    opts: SearchOptions,
) -> Result<(Vec<String>, usize), String> {
    if query.is_empty() {
        return Ok((lines.map(str::to_owned).collect(), 0));
    }
    let re = build_regex(query, opts)?;
    let mut out = Vec::with_capacity(lines.len());
    let mut count = 0usize;

    for line in lines {
        let mut dst = String::new();
        let mut last = 0usize;
        let mut line_hits = 0usize;

        if opts.regex {
            for caps in re.captures_iter(line) {
                let Some(m) = caps.get(0) else { continue };
                if m.start() == m.end()
                    || (opts.whole_word && !is_word_boundary(line, m.start(), m.end()))
                {
                    continue;
                }
                dst.push_str(&line[last..m.start()]);
                let start = dst.len();
                caps.expand(repl, &mut dst);
                last = m.end();
                line_hits += usize::from(line[m.range()] != dst[start..]);
            }
        } else {
            for m in re.find_iter(line) {
                if m.start() == m.end()
                    || (opts.whole_word && !is_word_boundary(line, m.start(), m.end()))
                    || m.as_str() == repl
                {
                    continue;
                }
                dst.push_str(&line[last..m.start()]);
                dst.push_str(repl);
                last = m.end();
                line_hits += 1;
            }
        }

        if line_hits == 0 {
            out.push(line.to_owned());
        } else {
            dst.push_str(&line[last..]);
            count += line_hits;
            out.push(dst);
        }
    }
    Ok((out, count))
}

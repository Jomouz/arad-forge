// SPDX-License-Identifier: GPL-3.0-only
//! Cross-format archive search DTOs, Classic PVF parallel search,
//! and shared NKPI / Protected solid-group parallel search runner.

use crate::core::catalog::dict::is_plain_script_ext;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rayon::prelude::*;

use crate::core::archive::classic::pack::ClassicPack;
use crate::core::archive::compact_paths::CompactPathIndex;
use crate::core::archive::crypto::read_i32_le;
use crate::core::archive::nkpi::decompiler::{
    SyncLinkResolver, combine_i64, match_nkpi_script_tokens_with_links,
};
use crate::core::archive::render::{is_compiled_ani_candidate, is_text_like_ext};
use crate::core::catalog::dict::is_named_script_ext;
use crate::core::catalog::is_classic_script_magic;
use crate::core::media::ani::{binary_ani_matches_number, decode_binary_ani};
use crate::core::script::syntax::{
    TokenKind, parse_string_link, tokenize_line, visit_line, whole_number,
};
use crate::core::text::mixed::{GBK_MARKER_STR, TextCodec, decode_text_fast};
use crate::core::text::search::KeywordMatcher;

#[cfg(test)]
pub(crate) mod timing;

pub(super) const DEFAULT_BUDGET: Duration = Duration::from_secs(60);
use crate::core::catalog::dict::MAX_PLAIN_TEXT_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKind {
    String,
    Number,
    Name,
    Path,
    Script,
}

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub path: String,
    pub name: Option<String>,
    pub size: usize,
}

#[derive(Clone, Debug)]
pub struct SearchOutcome {
    pub hits: Vec<SearchHit>,
    pub truncated: bool,
    pub timed_out: bool,
    pub elapsed_ms: u128,
    pub matched_strings: usize,
    pub message: String,
}

impl SearchOutcome {
    pub(super) fn cancelled(started: Instant) -> Self {
        Self {
            hits: Vec::new(),
            truncated: false,
            timed_out: false,
            elapsed_ms: started.elapsed().as_millis(),
            matched_strings: 0,
            message: String::new(),
        }
    }
}

/// One active builder. Never hold the state mutex during I/O. Cancellation is
/// per request, so a waiter must be able to leave an unrelated build running.
#[derive(Debug, Default)]
pub(super) struct BuildGate {
    busy: Mutex<bool>,
    ready: Condvar,
}

pub(super) struct BuildPermit<'a>(&'a BuildGate);

impl BuildGate {
    pub(super) fn enter(&self, cancel: SearchCancel<'_>) -> Result<BuildPermit<'_>, ()> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        while *busy {
            cancel.check()?;
            busy = if cancel.0.is_some() {
                self.ready
                    .wait_timeout(busy, Duration::from_millis(4))
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            } else {
                self.ready.wait(busy).unwrap_or_else(|e| e.into_inner())
            };
        }
        *busy = true;
        drop(busy);
        // If cancellation raced the wakeup, pass the permit to another waiter.
        let permit = BuildPermit(self);
        cancel.check()?;
        Ok(permit)
    }
}

impl Drop for BuildPermit<'_> {
    fn drop(&mut self) {
        *self.0.busy.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.0.ready.notify_one();
    }
}

/// Share only successful builds. A cancelled builder releases the lock for the next
/// caller, and hot reads never lock. Do not re-enter the same cache from `build`.
#[derive(Debug)]
pub(super) struct RetryCache<T> {
    value: OnceLock<T>,
    builder: BuildGate,
}

impl<T> RetryCache<T> {
    pub(super) fn new() -> Self {
        Self {
            value: OnceLock::new(),
            builder: BuildGate::default(),
        }
    }

    pub(super) fn get(&self) -> Option<&T> {
        self.value.get()
    }

    pub(super) fn take(&mut self) -> Option<T> {
        self.value.take()
    }

    pub(super) fn get_or_try_init(
        &self,
        cancel: SearchCancel<'_>,
        build: impl FnOnce() -> Result<T, ()>,
    ) -> Result<&T, ()> {
        if let Some(value) = self.get() {
            return Ok(value);
        }
        let _guard = self.builder.enter(cancel)?;
        if let Some(value) = self.get() {
            return Ok(value);
        }
        let value = build()?;
        cancel.check()?;
        Ok(self.value.get_or_init(|| value))
    }
}

/// Cancelled lazy initializers must not publish a partial cache.
#[derive(Clone, Copy, Default)]
pub(crate) struct SearchCancel<'a>(pub Option<&'a AtomicBool>);

impl SearchCancel<'_> {
    #[inline]
    pub fn is_cancelled(self) -> bool {
        self.0.is_some_and(|c| c.load(Ordering::Relaxed))
    }

    pub fn check(self) -> Result<(), ()> {
        if self.is_cancelled() { Err(()) } else { Ok(()) }
    }
}

type PathFilter<'a> = &'a (dyn Fn(&str) -> bool + Sync);
type NameFilter<'a> = &'a (dyn Fn(&str, Option<&str>) -> bool + Sync);

#[derive(Clone, Copy, Default)]
pub(crate) struct SearchScope<'a> {
    pub unpaged: bool,
    /// Explorer “名称” includes the leaf, unlike the script-name API.
    pub include_filename: bool,
    pub started: Option<Instant>,
    pub classic_rows: Option<&'a [usize]>,
    pub offset: usize,
    pub path_prefix: Option<&'a str>,
    pub path_filter: Option<PathFilter<'a>>,
    pub name_filter: Option<NameFilter<'a>>,
    pub cancel: Option<&'a AtomicBool>,
}

impl SearchScope<'_> {
    pub(super) fn matches_name(
        &self,
        matcher: &KeywordMatcher,
        path: &str,
        name: Option<&str>,
    ) -> bool {
        name.is_some_and(|name| matcher.matches(name))
            || self.include_filename
                && matcher.matches(path.rsplit(['/', '\\']).next().unwrap_or(path))
    }

    #[inline]
    pub fn is_cancelled(&self) -> bool {
        SearchCancel(self.cancel).is_cancelled()
    }

    pub fn needs_solid_names(&self) -> bool {
        self.unpaged && self.name_filter.is_some()
    }

    pub fn accepts_path(&self, path: &str) -> bool {
        self.path_prefix
            .is_none_or(|prefix| path.starts_with(prefix))
            && self.path_filter.is_none_or(|filter| filter(path))
    }

    /// Uses directory buckets when a literal prefix is available. Otherwise retain row order.
    pub(super) fn visit_solid_candidates(
        &self,
        index: &CompactPathIndex,
        mut visit: impl FnMut(usize),
    ) {
        let dedup = self.unpaged && index.has_duplicates();
        let mut accept = |row, path: &str| {
            if self.accepts_path(path) && (!dedup || index.find_row(path) == Some(row)) {
                visit(row);
            }
        };
        if let Some(prefix) = self.path_prefix.filter(|prefix| !prefix.is_empty()) {
            index.visit_rows_under(prefix, |row, path| {
                if self.is_cancelled() {
                    return false;
                }
                accept(row, path);
                true
            });
        } else if self.path_filter.is_some() || dedup {
            let mut path = String::with_capacity(128);
            for row in (0..index.row_count()).take_while(|_| !self.is_cancelled()) {
                index.write_path(row, &mut path);
                accept(row, &path);
            }
        } else {
            (0..index.row_count())
                .take_while(|_| !self.is_cancelled())
                .for_each(visit);
        }
    }

    pub(super) fn search_solid_paths(
        &self,
        index: &CompactPathIndex,
        matcher: &KeywordMatcher,
        size: impl Fn(usize) -> usize + Sync,
    ) -> Vec<SearchHit> {
        let dedup = self.unpaged && index.has_duplicates();
        let hit = |row, path: &str| {
            (matcher.matches(path)
                && self.accepts_path(path)
                && (!dedup || index.find_row(path) == Some(row)))
            .then(|| SearchHit {
                path: path.to_owned(),
                name: None,
                size: size(row),
            })
        };
        if let Some(prefix) = self.path_prefix.filter(|prefix| !prefix.is_empty()) {
            let mut hits = Vec::new();
            index.visit_rows_under(prefix, |row, path| {
                if self.is_cancelled() {
                    return false;
                }
                hits.extend(hit(row, path));
                true
            });
            return hits;
        }
        // Keep cancellation local to each chunk. Yield matches directly to
        // Rayon's collector, without an intermediate Vec or a shared stop flag.
        const CHUNK_SIZE: usize = 16_384;
        let rows = index.row_count();
        (0..rows.div_ceil(CHUNK_SIZE))
            .into_par_iter()
            .flat_map_iter(|chunk| {
                let start = chunk * CHUNK_SIZE;
                let mut path = String::with_capacity(128);
                (start..start.saturating_add(CHUNK_SIZE).min(rows))
                    .take_while(|_| !self.is_cancelled())
                    .filter_map(move |row| {
                        index.write_path(row, &mut path);
                        hit(row, &path)
                    })
            })
            .collect()
    }

    pub fn page(
        &self,
        hits: impl Iterator<Item = SearchHit>,
        limit: usize,
        timed_out: bool,
        started: Instant,
        matched_strings: usize,
    ) -> SearchOutcome {
        if self.is_cancelled() {
            return SearchOutcome::cancelled(started);
        }
        let limit = if self.unpaged { usize::MAX - 1 } else { limit };
        let mut hits: Vec<_> = if let Some(filter) = self.name_filter {
            hits.take_while(|_| !self.is_cancelled())
                .filter(|hit| filter(&hit.path, hit.name.as_deref()))
                .skip(self.offset)
                .take(limit + 1)
                .collect()
        } else {
            hits.skip(self.offset).take(limit + 1).collect()
        };
        if self.is_cancelled() {
            return SearchOutcome::cancelled(started);
        }
        let truncated = timed_out || hits.len() > limit;
        hits.truncate(limit);
        SearchOutcome {
            hits,
            truncated,
            timed_out,
            elapsed_ms: started.elapsed().as_millis(),
            matched_strings,
            message: String::new(),
        }
    }
}

pub(crate) fn search_limit(max: usize) -> usize {
    if max == 0 { 200 } else { max.min(2000) }
}

#[cfg(feature = "gui")]
pub(crate) fn bytes_match_tag_id(data: &[u8], wanted: &HashSet<i32>) -> bool {
    bytes_match_string(data, wanted, None, true)
}

fn bytes_match_string(
    data: &[u8],
    wanted: &HashSet<i32>,
    wanted_links: Option<&HashSet<(i32, i32)>>,
    tag_only: bool,
) -> bool {
    if data.len() < 7 || !is_classic_script_magic(data) {
        return false;
    }
    let len = data.len();
    let mut i = 2usize;
    let mut prev_was_9 = false;
    let mut prev_strlist: i32 = 0;
    while i < len {
        if data[i] == 11 && i + 5 < len && data[i + 1] == 7 {
            let val = read_i32_le(data, i + 2);
            if !tag_only && wanted.contains(&val) {
                return true;
            }
            prev_was_9 = false;
            i += 6;
            continue;
        }
        if i + 4 >= len {
            break;
        }
        let ty = data[i];
        let val = read_i32_le(data, i + 1);
        if (ty == 5 || !tag_only && matches!(ty, 6..=8 | 10)) && wanted.contains(&val) {
            return true;
        }
        if !tag_only
            && ty == 10
            && prev_was_9
            && wanted_links.is_some_and(|links| links.contains(&(prev_strlist, val)))
        {
            return true;
        }
        if ty == 9 {
            prev_was_9 = true;
            prev_strlist = val;
        } else {
            prev_was_9 = false;
        }
        i += 5;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NumVal {
    Int(i64),
    Float(f64),
}

impl NumVal {
    fn as_f64(self) -> f64 {
        match self {
            Self::Int(n) => n as f64,
            Self::Float(f) => f,
        }
    }

    fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if !s.contains(['.', 'e', 'E'])
            && let Ok(n) = s.parse::<i64>()
        {
            return Some(Self::Int(n));
        }
        let f = s.parse::<f64>().ok()?;
        f.is_finite().then_some(Self::Float(f))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum NumCmp {
    Eq(NumVal),
    Ne(NumVal),
    Gt(NumVal),
    Ge(NumVal),
    Lt(NumVal),
    Le(NumVal),
    Range(NumVal, NumVal),
}

pub(crate) fn float_eps(a: f64, b: f64) -> f64 {
    (a.abs().max(b.abs()) * 1e-6).max(1e-9)
}

impl NumCmp {
    fn is_negated(self) -> bool {
        matches!(self, Self::Ne(_))
    }

    fn matches(self, value: NumVal) -> bool {
        match (self, value) {
            (Self::Eq(NumVal::Int(t)), NumVal::Int(v)) => v == t,
            (Self::Ne(NumVal::Int(t)), NumVal::Int(v)) => v != t,
            (Self::Gt(NumVal::Int(t)), NumVal::Int(v)) => v > t,
            (Self::Ge(NumVal::Int(t)), NumVal::Int(v)) => v >= t,
            (Self::Lt(NumVal::Int(t)), NumVal::Int(v)) => v < t,
            (Self::Le(NumVal::Int(t)), NumVal::Int(v)) => v <= t,
            (Self::Range(NumVal::Int(lo), NumVal::Int(hi)), NumVal::Int(v)) => v >= lo && v <= hi,
            (cmp, val) => {
                let value = val.as_f64();
                match cmp {
                    Self::Eq(t) => {
                        let target = t.as_f64();
                        (value - target).abs() <= float_eps(value, target)
                    }
                    Self::Ne(t) => {
                        let target = t.as_f64();
                        (value - target).abs() > float_eps(value, target)
                    }
                    Self::Gt(t) => {
                        let target = t.as_f64();
                        value > target + float_eps(value, target)
                    }
                    Self::Ge(t) => {
                        let target = t.as_f64();
                        value >= target - float_eps(value, target)
                    }
                    Self::Lt(t) => {
                        let target = t.as_f64();
                        value < target - float_eps(value, target)
                    }
                    Self::Le(t) => {
                        let target = t.as_f64();
                        value <= target + float_eps(value, target)
                    }
                    Self::Range(lo, hi) => {
                        let (lo, hi) = (lo.as_f64(), hi.as_f64());
                        value >= lo - float_eps(value, lo) && value <= hi + float_eps(value, hi)
                    }
                }
            }
        }
    }
}

pub(crate) enum ValuePredicate {
    Number(NumCmp),
    Text {
        raw: String,
        negate: bool,
        contains: bool,
        matcher: KeywordMatcher,
    },
}

impl ValuePredicate {
    fn parse(op: &str, rhs: &str) -> Option<Self> {
        let rhs = rhs.trim();
        if rhs.is_empty() {
            return None;
        }
        if (op.is_empty() || op == "=" || op == "==")
            && let Some((lo, hi)) = parse_num_range(rhs)
        {
            return Some(Self::Number(NumCmp::Range(lo, hi)));
        }
        if op != "~"
            && !op.is_empty()
            && !rhs.starts_with('`')
            && !rhs.starts_with('[')
            && let Some(num) = NumVal::parse(rhs)
        {
            let cmp = match op {
                "=" | "==" => NumCmp::Eq(num),
                "!=" => NumCmp::Ne(num),
                ">" => NumCmp::Gt(num),
                ">=" => NumCmp::Ge(num),
                "<" => NumCmp::Lt(num),
                "<=" => NumCmp::Le(num),
                _ => return None,
            };
            return Some(Self::Number(cmp));
        }
        if !matches!(op, "=" | "==" | "!=" | "~") {
            return None;
        }
        let unquoted = rhs
            .strip_prefix('`')
            .and_then(|s| s.strip_suffix('`'))
            .unwrap_or(rhs);
        if unquoted.is_empty() {
            return None;
        }
        let contains = op == "~";
        let negate = op == "!=";
        Some(Self::Text {
            raw: unquoted.to_owned(),
            negate,
            contains,
            matcher: KeywordMatcher::new(unquoted, false, false),
        })
    }

    fn matches_number(&self, value: NumVal) -> Option<bool> {
        match self {
            Self::Number(cmp) => Some(cmp.matches(value)),
            Self::Text { .. } => None,
        }
    }

    fn matches_text(&self, candidate: &str) -> Option<bool> {
        let Self::Text {
            raw,
            contains,
            matcher,
            ..
        } = self
        else {
            return None;
        };
        let clean = candidate.strip_prefix(GBK_MARKER_STR).unwrap_or(candidate);
        let hit = if *contains {
            matcher.matches(clean)
        } else {
            clean.eq_ignore_ascii_case(raw)
                || (matcher.matches(clean) && clean.chars().count() == raw.chars().count())
        };
        Some(hit)
    }

    fn is_negated(&self) -> bool {
        match self {
            Self::Number(cmp) => cmp.is_negated(),
            Self::Text { negate, .. } => *negate,
        }
    }
}

fn parse_num_range(s: &str) -> Option<(NumVal, NumVal)> {
    let (a, b) = s.split_once("..=").or_else(|| s.split_once(".."))?;
    let lo = NumVal::parse(a)?;
    let hi = NumVal::parse(b)?;
    (lo.as_f64() <= hi.as_f64()).then_some((lo, hi))
}

#[derive(Default)]
struct SectionEval {
    active: bool,
    saw_typed: bool,
    hit_positive: bool,
    hit_forbidden: bool,
}

impl SectionEval {
    fn reset(&mut self, active: bool) {
        *self = Self {
            active,
            ..Default::default()
        };
    }

    fn feed_int(&mut self, value: i64, pred: &ValuePredicate) {
        self.feed_number(NumVal::Int(value), pred);
    }

    fn feed_float(&mut self, value: f64, pred: &ValuePredicate) {
        self.feed_number(NumVal::Float(value), pred);
    }

    fn feed_number(&mut self, value: NumVal, pred: &ValuePredicate) {
        if !self.active {
            return;
        }
        if let Some(ok) = pred.matches_number(value) {
            self.saw_typed = true;
            if pred.is_negated() {
                if !ok {
                    self.hit_forbidden = true;
                }
            } else if ok {
                self.hit_positive = true;
            }
        }
    }

    fn feed_text(&mut self, text: &str, pred: &ValuePredicate) {
        if !self.active {
            return;
        }
        if let Some(hit) = pred.matches_text(text) {
            self.saw_typed = true;
            if pred.is_negated() {
                if hit {
                    self.hit_forbidden = true;
                }
            } else if hit {
                self.hit_positive = true;
            }
        }
    }

    fn finish(&self, pred: &ValuePredicate) -> bool {
        if !self.active {
            return false;
        }
        if pred.is_negated() {
            self.saw_typed && !self.hit_forbidden
        } else {
            self.hit_positive
        }
    }
}

pub(crate) enum ScriptQuery<'a> {
    HasTag(&'a str),
    MissingTag(&'a str),
    TagValue {
        tag: &'a str,
        predicate: ValuePredicate,
    },
    Text,
}

impl<'a> ScriptQuery<'a> {
    pub(crate) fn parse(keyword: &'a str) -> Self {
        let trimmed = keyword.trim();
        if trimmed.contains(['\n', '\r']) {
            return Self::Text;
        }
        if let Some(rest) = trimmed.strip_prefix('!') {
            let tag = rest.trim();
            if tag_query(tag) && !tag.starts_with("[/") {
                return Self::MissingTag(tag);
            }
        }
        if tag_query(trimmed) && !trimmed.starts_with("[/") {
            return Self::HasTag(trimmed);
        }
        let Some(after_open) = trimmed.strip_prefix('[') else {
            return Self::Text;
        };
        let Some(close_rel) = after_open.find(']') else {
            return Self::Text;
        };
        let tag = &trimmed[..close_rel + 2];
        if !tag_query(tag) || tag.starts_with("[/") {
            return Self::Text;
        }
        let rest = trimmed[close_rel + 2..].trim_start();
        if rest.is_empty() {
            return Self::HasTag(tag);
        }
        let (op, rhs) = if let Some(r) = rest.strip_prefix("==") {
            ("==", r)
        } else if let Some(r) = rest.strip_prefix("!=") {
            ("!=", r)
        } else if let Some(r) = rest.strip_prefix(">=") {
            (">=", r)
        } else if let Some(r) = rest.strip_prefix("<=") {
            ("<=", r)
        } else if let Some(r) = rest.strip_prefix('=') {
            ("=", r)
        } else if let Some(r) = rest.strip_prefix('>') {
            (">", r)
        } else if let Some(r) = rest.strip_prefix('<') {
            ("<", r)
        } else if let Some(r) = rest.strip_prefix('~') {
            ("~", r)
        } else if rest.contains("..") {
            ("", rest)
        } else {
            return Self::Text;
        };
        match ValuePredicate::parse(op, rhs) {
            Some(predicate) => Self::TagValue { tag, predicate },
            None => Self::Text,
        }
    }

    pub(crate) fn tag(&self) -> Option<&'a str> {
        match self {
            Self::HasTag(t) | Self::MissingTag(t) | Self::TagValue { tag: t, .. } => Some(t),
            Self::Text => None,
        }
    }

    pub(crate) fn is_missing(&self) -> bool {
        matches!(self, Self::MissingTag(_))
    }
}

pub(crate) fn tag_query(keyword: &str) -> bool {
    keyword
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .is_some_and(|s| !s.trim().is_empty() && !s.contains(['[', ']', '\n', '\r']))
}

#[cfg(feature = "gui")]
pub(crate) fn extract_query_tag(keyword: &str) -> Option<(&str, bool)> {
    match ScriptQuery::parse(keyword) {
        ScriptQuery::HasTag(t) | ScriptQuery::TagValue { tag: t, .. } => Some((t, false)),
        ScriptQuery::MissingTag(t) => Some((t, true)),
        ScriptQuery::Text => None,
    }
}

pub(super) fn script_matches_with_links(
    text: &str,
    keyword: &str,
    matcher: &KeywordMatcher,
    resolve: Option<&(impl Fn(i32, &str) -> Option<String> + ?Sized)>,
) -> bool {
    match ScriptQuery::parse(keyword) {
        ScriptQuery::Text => matcher.matches(text),
        ScriptQuery::HasTag(tag) => script_contains(text, |line, t| {
            matches!(t.kind, TokenKind::Tag | TokenKind::CloseTag)
                && line[t.range].eq_ignore_ascii_case(tag)
        }),
        ScriptQuery::MissingTag(tag) => !script_contains(text, |line, t| {
            matches!(t.kind, TokenKind::Tag | TokenKind::CloseTag)
                && line[t.range].eq_ignore_ascii_case(tag)
        }),
        ScriptQuery::TagValue { tag, predicate } => {
            plain_script_matches_tag_value(text, tag, &predicate, resolve)
        }
    }
}

fn plain_script_matches_tag_value(
    text: &str,
    tag: &str,
    pred: &ValuePredicate,
    resolve: Option<&(impl Fn(i32, &str) -> Option<String> + ?Sized)>,
) -> bool {
    let mut eval = SectionEval::default();
    let mut quoted = false;
    let mut str_buf = String::new();
    let mut matched = false;
    for raw_line in text.trim_start_matches('\u{feff}').split(['\r', '\n']) {
        let mut in_quote = quoted;
        let res = visit_line(raw_line, quoted, |t| {
            let slice = &raw_line[t.range.clone()];
            if matches!(t.kind, TokenKind::Tag | TokenKind::CloseTag) {
                if eval.finish(pred) {
                    return Err(());
                }
                eval.reset(t.kind == TokenKind::Tag && slice.eq_ignore_ascii_case(tag));
                return Ok(());
            }
            if !eval.active {
                if t.kind == TokenKind::Str {
                    let starts_here = !in_quote && slice.starts_with('`');
                    let ends_here = if starts_here {
                        slice.len() >= 2 && slice.ends_with('`')
                    } else {
                        slice.ends_with('`')
                    };
                    if starts_here && !ends_here {
                        in_quote = true;
                    } else if !starts_here && ends_here {
                        in_quote = false;
                    }
                }
                return Ok(());
            }
            match t.kind {
                TokenKind::Number if whole_number(raw_line, &t.range) => {
                    if let Some(n) = NumVal::parse(slice) {
                        eval.feed_number(n, pred);
                    }
                }
                TokenKind::Str => {
                    let starts_here = !in_quote && slice.starts_with('`');
                    let ends_here = if starts_here {
                        slice.len() >= 2 && slice.ends_with('`')
                    } else {
                        slice.ends_with('`')
                    };
                    if starts_here && ends_here {
                        eval.feed_text(&slice[1..slice.len() - 1], pred);
                    } else if starts_here {
                        in_quote = true;
                        str_buf.clear();
                        str_buf.push_str(&slice[1..]);
                    } else if ends_here {
                        in_quote = false;
                        str_buf.push('\n');
                        str_buf.push_str(&slice[..slice.len() - 1]);
                        eval.feed_text(&str_buf, pred);
                        str_buf.clear();
                    } else {
                        str_buf.push('\n');
                        str_buf.push_str(slice);
                    }
                }
                TokenKind::Link => {
                    if let Some((id, key)) = parse_string_link(slice) {
                        if let Some(preview) = slice
                            .split_once('`')
                            .and_then(|(_, rest)| rest.strip_suffix("`>"))
                            .filter(|p| !p.is_empty())
                        {
                            eval.feed_text(preview, pred);
                        } else if let Some(text) = resolve.and_then(|f| f(id, key)) {
                            eval.feed_text(&text, pred);
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        });
        match res {
            Ok(next_quoted) => quoted = next_quoted,
            Err(()) => {
                matched = true;
                break;
            }
        }
    }
    matched || eval.finish(pred)
}

fn bytes_match_tag_value(
    data: &[u8],
    wanted: &HashSet<i32>,
    pred: &ValuePredicate,
    pack: &ClassicPack,
) -> bool {
    if data.len() < 7 || !is_classic_script_magic(data) {
        return false;
    }
    let len = data.len();
    let mut i = 2usize;
    let mut eval = SectionEval::default();
    let mut prev_was_9 = false;
    let mut prev_strlist: i32 = 0;
    while i < len {
        if data[i] == 11 && i + 5 < len && data[i + 1] == 7 {
            if eval.active {
                let val = read_i32_le(data, i + 2);
                if let Some(s) = pack.strtable.get_str(val) {
                    eval.feed_text(s, pred);
                }
            }
            prev_was_9 = false;
            i += 6;
            continue;
        }
        if i + 4 >= len {
            break;
        }
        let ty = data[i];
        let val = read_i32_le(data, i + 1);
        match ty {
            5 => {
                if eval.finish(pred) {
                    return true;
                }
                eval.reset(wanted.contains(&val));
            }
            2 | 3 if eval.active => eval.feed_int(i64::from(val), pred),
            4 if eval.active => {
                let f = f32::from_bits(val as u32);
                if f.is_finite() {
                    eval.feed_float(f64::from(f), pred);
                }
            }
            6..=8 if eval.active => {
                if let Some(s) = pack.strtable.get_str(val) {
                    eval.feed_text(s, pred);
                }
            }
            10 if eval.active && prev_was_9 => {
                if let Some(key) = pack.strtable.get_str(val) {
                    if let Some(resolved) = pack.strview.lookup_str_opt(prev_strlist, key) {
                        eval.feed_text(&resolved, pred);
                    }
                    let raw_link = format!("<{prev_strlist}::{key}>");
                    eval.feed_text(&raw_link, pred);
                }
            }
            _ => {}
        }
        if ty == 9 {
            prev_was_9 = true;
            prev_strlist = val;
        } else {
            prev_was_9 = false;
        }
        i += 5;
    }
    eval.finish(pred)
}

pub(crate) fn nkpi_tokens_match_tag_value<F: Fn(i32) -> String>(
    data: &[u8],
    wanted: &HashSet<i32>,
    pred: &ValuePredicate,
    resolve: &F,
    resolve_link: Option<SyncLinkResolver<'_>>,
) -> bool {
    if !super::nkpi::decompiler::is_nkpi_script(data) {
        return false;
    }
    let start = if data[0] == 0xB0 && data[1] == 0xD0 {
        2
    } else {
        0
    };
    let mut i = start;
    let mut eval = SectionEval::default();
    while i + 4 < data.len() {
        let t = data[i];
        let v = i32::from_le_bytes(data[i + 1..i + 5].try_into().unwrap());
        match t {
            3 | 4 => {
                if eval.finish(pred) {
                    return true;
                }
                eval.reset(wanted.contains(&v));
            }
            0 | 1 if eval.active => eval.feed_int(i64::from(v), pred),
            2 if eval.active => {
                let f = f32::from_bits(v as u32);
                if f.is_finite() {
                    eval.feed_float(f64::from(f), pred);
                }
            }
            5..=7 if eval.active => {
                let s = resolve(v);
                eval.feed_text(&s, pred);
            }
            8 if eval.active => {
                let raw = resolve(v);
                if let Some(rl) = resolve_link
                    && let Some((id, key)) = parse_string_link(&raw)
                    && let Some(resolved) = rl(id, key)
                {
                    let normalized = resolved.replace("\\n", "\n");
                    eval.feed_text(&normalized, pred);
                }
                eval.feed_text(&raw, pred);
            }
            9 if i + 9 < data.len() && data[i + 5] == 9 => {
                if eval.active {
                    let lo = i32::from_le_bytes(data[i + 6..i + 10].try_into().unwrap());
                    eval.feed_int(combine_i64(v, lo), pred);
                }
                i += 10;
                continue;
            }
            10 if eval.active => {
                let s = format!("{{{}}}", resolve(v));
                eval.feed_text(&s, pred);
            }
            _ => {}
        }
        i += 5;
    }
    eval.finish(pred)
}

fn script_contains(
    text: &str,
    matches: impl Fn(&str, crate::core::script::syntax::Token) -> bool,
) -> bool {
    let mut quoted = false;
    for line in text.split(['\r', '\n']) {
        match visit_line(line, quoted, |token| {
            if matches(line, token) {
                Err(())
            } else {
                Ok(())
            }
        }) {
            Ok(next) => quoted = next,
            Err(()) => return true,
        }
    }
    false
}

fn bytes_match_number(data: &[u8], num: i32) -> bool {
    if data.len() < 7 || !is_classic_script_magic(data) {
        return false;
    }
    let len = data.len();
    let mut i = 2usize;
    while i < len {
        if data[i] == 11 && i + 5 < len && data[i + 1] == 7 {
            i += 6;
            continue;
        }
        if i + 4 >= len {
            break;
        }
        let ty = data[i];
        if matches!(ty, 2 | 3) && read_i32_le(data, i + 1) == num {
            return true;
        }
        i += 5;
    }
    false
}

#[inline]
fn is_plain_searchable_path(key: &str) -> bool {
    (is_plain_script_ext(key) || is_text_like_ext(key))
        && !key.ends_with(".str")
        && !key.ends_with(".lst")
}

/// Searches rendered text and its string links with one pass through the script tokens.
pub(super) fn plain_text_matches_keyword(
    text: &str,
    matcher: &KeywordMatcher,
    match_lines: bool,
    resolve: Option<impl Fn(i32, &str) -> Option<String>>,
) -> bool {
    if !match_lines && matcher.matches(text) {
        return true;
    }
    let resolve = resolve.filter(|_| text.contains("::"));
    if !match_lines && resolve.is_none() {
        return false;
    }
    let mut in_string = false;
    for raw_line in text.trim_start_matches('\u{feff}').split(['\r', '\n']) {
        if !match_lines && !in_string && !raw_line.contains(['<', '`']) {
            continue;
        }
        let (tokens, continued) = tokenize_line(raw_line, in_string);
        in_string = continued;
        if match_lines {
            let comment_start = tokens
                .last()
                .filter(|token| token.kind == TokenKind::Comment)
                .map_or(raw_line.len(), |token| token.range.start);
            let line = raw_line[..comment_start].trim();
            if !line.is_empty() {
                if matcher.matches(line) {
                    return true;
                }
                let mut quoted = line.split('"').skip(1);
                while let (Some(value), Some(_)) = (quoted.next(), quoted.next()) {
                    if matcher.matches(value) {
                        return true;
                    }
                }
            }
        }
        for token in tokens {
            let raw = &raw_line[token.range];
            let matched = match token.kind {
                TokenKind::Str if match_lines => {
                    let value = raw.trim_matches('`');
                    matcher.matches(value.strip_prefix(GBK_MARKER_STR).unwrap_or(value))
                }
                TokenKind::Link => resolve.as_ref().is_some_and(|resolve| {
                    parse_string_link(raw)
                        .and_then(|(id, key)| resolve(id, key))
                        .is_some_and(|value| matcher.matches(&value))
                }),
                _ => false,
            };
            if matched {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn plain_bytes_match_string(
    pack: &ClassicPack,
    key: &str,
    data: &[u8],
    matched_keys: &HashSet<String>,
    matcher: &KeywordMatcher,
    start_match: bool,
    use_like: bool,
    codec: TextCodec,
) -> bool {
    let decoded = if is_compiled_ani_candidate(key, data) {
        let Some(text) = decode_binary_ani(data) else {
            return false;
        };
        text
    } else {
        decode_text_fast(key, data, codec)
    };
    let resolve = |id, key: &str| {
        if !matched_keys.contains(key) {
            return None;
        }
        pack.strview.lookup_str_opt(id, key)
    };
    plain_text_matches_keyword(
        &decoded,
        matcher,
        start_match || use_like,
        (!matched_keys.is_empty()).then_some(resolve),
    )
}

/// Reject nonmatches before decoding. In scripts only the tokenizer can
/// distinguish an operand from a tag, a link or a multiline backtick string.
pub(super) fn plain_bytes_match_number(
    path: &str,
    data: &[u8],
    num: i32,
    codec: TextCodec,
) -> bool {
    let script = is_plain_script_ext(path);
    // UTF-16 digits are not contiguous bytes. Skip the fast rejection for BOM files.
    let utf16 = matches!(data, [0xff, 0xfe, ..] | [0xfe, 0xff, ..]);
    if !utf16 {
        let candidate = integer_candidate(data, num, script);
        if !candidate || !script {
            return candidate;
        }
    }
    let text = decode_text_fast(path, data, codec);
    if !script {
        return integer_candidate(text.as_bytes(), num, false);
    }
    script_contains(&text, |line, t| {
        t.kind == TokenKind::Number
            && whole_number(line, &t.range)
            && line[t.range].parse::<i32>() == Ok(num)
    })
}

fn integer_candidate(data: &[u8], num: i32, script: bool) -> bool {
    let is_num_boundary_bad = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.';
    let len = data.len();
    let mut i = 0usize;
    while i < len {
        let b = data[i];
        // A quoted `//` does not start a comment in a script.
        if !script && b == b'/' && i + 1 < len && data[i + 1] == b'/' {
            i += 2;
            while i < len && !matches!(data[i], b'\r' | b'\n') {
                i += 1;
            }
            continue;
        }
        let sign = matches!(b, b'+' | b'-');
        if b.is_ascii_digit() || (sign && i + 1 < len && data[i + 1].is_ascii_digit()) {
            let start = i;
            if sign {
                i += 1;
            }
            while i < len && data[i].is_ascii_digit() {
                i += 1;
            }
            let end = i;
            let prev_bad = start > 0 && is_num_boundary_bad(data[start - 1]);
            let next_bad = end < len && is_num_boundary_bad(data[end]);
            let is_str_link_id = start > 0
                && data[start - 1] == b'<'
                && end + 1 < len
                && data[end] == b':'
                && data[end + 1] == b':';
            if !prev_bad
                && !next_bad
                && !is_str_link_id
                && let Ok(s) = std::str::from_utf8(&data[start..end])
                && s.parse::<i32>() == Ok(num)
            {
                return true;
            }
            continue;
        }
        i += 1;
    }
    false
}

pub(super) fn finalize_hits(
    mut hits: Vec<SearchHit>,
    limit: usize,
    timed_out: bool,
    started: Instant,
    matched_strings: usize,
    scope: SearchScope<'_>,
) -> SearchOutcome {
    // Large path queries can own hundreds of thousands of individually allocated
    // strings. Keep stable order for duplicate paths; never change the comparator
    // mid-sort if a cancellation arrives.
    const PARALLEL_HITS: usize = 32 * 1024;
    if !scope.is_cancelled() {
        #[cfg(test)]
        timing::mark("sort");
        if hits.len() >= PARALLEL_HITS {
            hits.par_sort_by(|a, b| a.path.cmp(&b.path));
        } else {
            hits.sort_by(|a, b| a.path.cmp(&b.path));
        }
    }
    if scope.is_cancelled() && hits.len() >= PARALLEL_HITS {
        #[cfg(test)]
        timing::mark("parallel_drop");
        hits.into_par_iter().for_each(drop);
        return SearchOutcome::cancelled(started);
    }
    #[cfg(test)]
    timing::mark("page_drop");
    scope.page(hits.into_iter(), limit, timed_out, started, matched_strings)
}

pub fn search_classic(
    pack: &ClassicPack,
    kind: SearchKind,
    keyword: &str,
    start_match: bool,
    use_like: bool,
    max: usize,
) -> SearchOutcome {
    search_classic_scoped(
        pack,
        kind,
        keyword,
        start_match,
        use_like,
        max,
        SearchScope::default(),
    )
}

pub(crate) fn search_classic_scoped(
    pack: &ClassicPack,
    kind: SearchKind,
    keyword: &str,
    start_match: bool,
    use_like: bool,
    max: usize,
    scope: SearchScope<'_>,
) -> SearchOutcome {
    let t0 = scope.started.unwrap_or_else(Instant::now);
    let limit = search_limit(max);
    let timed_out = AtomicBool::new(false);

    let rows = || {
        let indices = scope.classic_rows;
        (0..indices.map_or(pack.files.len(), <[usize]>::len))
            .into_par_iter()
            .map(move |i| indices.map_or(i, |rows| rows[i]))
    };
    match kind {
        SearchKind::String | SearchKind::Script => {
            let script = kind == SearchKind::Script;
            let script_query = if script {
                ScriptQuery::parse(keyword)
            } else {
                ScriptQuery::Text
            };
            let mut wanted = HashSet::new();
            let mut wanted_links: HashSet<(i32, i32)> = HashSet::new();
            let (plain_key_matches, matched_keys) = if let Some(tag) = script_query.tag() {
                wanted.extend(
                    pack.strtable
                        .iter_strings()
                        .enumerate()
                        .filter_map(|(i, s)| s.eq_ignore_ascii_case(tag).then_some(i as i32)),
                );
                Default::default()
            } else if script {
                Default::default()
            } else {
                pack.strtable
                    .find(&mut wanted, keyword, start_match, use_like);
                pack.strview.search_in_files(
                    &mut wanted_links,
                    &pack.strtable,
                    keyword,
                    start_match,
                    use_like,
                );
                pack.strview
                    .matching_str_keys(keyword, start_match, use_like)
            };
            let matched_strings = wanted
                .len()
                .saturating_add(wanted_links.len())
                .max(plain_key_matches);
            let matcher = KeywordMatcher::new(keyword, start_match, use_like);
            let codec = pack.text_codec();
            let resolve_link = |id, key: &str| pack.strview.lookup_str_opt(id, key);

            let hits: Vec<SearchHit> = rows()
                .map_init(Vec::<u8>::new, |scratch, idx| {
                    if timed_out.load(Ordering::Relaxed) || scope.is_cancelled() {
                        return None;
                    }
                    if t0.elapsed() > DEFAULT_BUDGET {
                        timed_out.store(true, Ordering::Relaxed);
                        return None;
                    }
                    let f = &pack.files[idx];
                    let key = f.lookup_key();
                    if !scope.accepts_path(&key) {
                        return None;
                    }
                    let is_bin = pack.is_file_script(idx);
                    if is_bin {
                        if wanted.is_empty()
                            && wanted_links.is_empty()
                            && (!script
                                || (script_query.tag().is_some() && !script_query.is_missing()))
                        {
                            return None;
                        }
                        return pack.with_file_data(idx, scratch, |data| {
                            let matched = match &script_query {
                                ScriptQuery::HasTag(_) => {
                                    bytes_match_string(data, &wanted, None, true)
                                }
                                ScriptQuery::MissingTag(_) => {
                                    wanted.is_empty()
                                        || !bytes_match_string(data, &wanted, None, true)
                                }
                                ScriptQuery::TagValue { predicate, .. } => {
                                    bytes_match_tag_value(data, &wanted, predicate, pack)
                                }
                                ScriptQuery::Text if script => {
                                    let (text, _) = super::classic::parser::decompile_structured(
                                        &key,
                                        &pack.strtable,
                                        &pack.strview,
                                        data,
                                        data.len(),
                                        true,
                                    );
                                    matcher.matches(&text)
                                }
                                ScriptQuery::Text => bytes_match_string(
                                    data,
                                    &wanted,
                                    (!wanted_links.is_empty()).then_some(&wanted_links),
                                    false,
                                ),
                            };
                            if matched {
                                Some(SearchHit {
                                    path: key.into_owned(),
                                    name: pack.get_name_from_bytes(data),
                                    size: f.data_len,
                                })
                            } else {
                                None
                            }
                        });
                    }
                    if f.data_len == 0 || f.data_len > MAX_PLAIN_TEXT_BYTES {
                        return None;
                    }
                    let searchable = if script {
                        is_plain_script_ext(&key)
                            || (script_query.tag().is_none() && key.ends_with(".nut"))
                    } else {
                        is_plain_searchable_path(&key)
                    };
                    if !searchable {
                        return None;
                    }
                    pack.with_file_data(idx, scratch, |data| {
                        let matched = if script && !is_compiled_ani_candidate(&key, data) {
                            script_matches_with_links(
                                &decode_text_fast(&key, data, codec),
                                keyword,
                                &matcher,
                                Some(&resolve_link),
                            )
                        } else if script {
                            decode_binary_ani(data).is_some_and(|text| {
                                script_matches_with_links(
                                    &text,
                                    keyword,
                                    &matcher,
                                    Some(&resolve_link),
                                )
                            })
                        } else {
                            plain_bytes_match_string(
                                pack,
                                &key,
                                data,
                                &matched_keys,
                                &matcher,
                                start_match,
                                use_like,
                                codec,
                            )
                        };
                        if matched {
                            Some(SearchHit {
                                name: pack.get_name_from_script(&key, data),
                                path: key.into_owned(),
                                size: f.data_len,
                            })
                        } else {
                            None
                        }
                    })
                })
                .flatten()
                .collect();

            finalize_hits(
                hits,
                limit,
                timed_out.load(Ordering::Relaxed),
                t0,
                matched_strings,
                scope,
            )
        }
        SearchKind::Number => {
            let Ok(num) = keyword.trim().parse::<i32>() else {
                return SearchOutcome {
                    hits: Vec::new(),
                    truncated: false,
                    timed_out: false,
                    elapsed_ms: t0.elapsed().as_millis(),
                    matched_strings: 0,
                    message: "数值搜索需要整数关键字".into(),
                };
            };
            let hits: Vec<SearchHit> = rows()
                .map_init(Vec::<u8>::new, |scratch, idx| {
                    if timed_out.load(Ordering::Relaxed) || scope.is_cancelled() {
                        return None;
                    }
                    if t0.elapsed() > DEFAULT_BUDGET {
                        timed_out.store(true, Ordering::Relaxed);
                        return None;
                    }
                    let f = &pack.files[idx];
                    let key = f.lookup_key();
                    if !scope.accepts_path(&key) {
                        return None;
                    }
                    let is_bin = pack.is_file_script(idx);
                    if is_bin {
                        return pack.with_file_data(idx, scratch, |data| {
                            if bytes_match_number(data, num) {
                                Some(SearchHit {
                                    path: key.into_owned(),
                                    name: pack.get_name_from_bytes(data),
                                    size: f.data_len,
                                })
                            } else {
                                None
                            }
                        });
                    }
                    if f.data_len == 0 || f.data_len > MAX_PLAIN_TEXT_BYTES {
                        return None;
                    }
                    if !(is_plain_script_ext(&key) || is_text_like_ext(&key))
                        || key.ends_with(".str")
                    {
                        return None;
                    }
                    pack.with_file_data(idx, scratch, |data| {
                        let matched = if is_compiled_ani_candidate(&key, data) {
                            binary_ani_matches_number(data, num)
                        } else {
                            plain_bytes_match_number(&key, data, num, pack.text_codec())
                        };
                        if matched {
                            Some(SearchHit {
                                name: pack.get_name_from_script(&key, data),
                                path: key.into_owned(),
                                size: f.data_len,
                            })
                        } else {
                            None
                        }
                    })
                })
                .flatten()
                .collect();
            finalize_hits(hits, limit, timed_out.load(Ordering::Relaxed), t0, 0, scope)
        }
        SearchKind::Name => {
            let matcher = KeywordMatcher::new(keyword, start_match, use_like);
            let hits: Vec<SearchHit> = rows()
                .map_init(Vec::<u8>::new, |scratch, idx| {
                    if timed_out.load(Ordering::Relaxed) || scope.is_cancelled() {
                        return None;
                    }
                    if t0.elapsed() > DEFAULT_BUDGET {
                        timed_out.store(true, Ordering::Relaxed);
                        return None;
                    }
                    let f = &pack.files[idx];
                    let key = f.lookup_key();
                    if !scope.accepts_path(&key) {
                        return None;
                    }
                    let name = if pack.is_file_script(idx)
                        || (f.data_len > 0
                            && f.data_len <= MAX_PLAIN_TEXT_BYTES
                            && is_named_script_ext(&key))
                    {
                        pack.with_file_data(idx, scratch, |data| {
                            pack.get_name_from_script(&key, data)
                        })
                    } else {
                        None
                    };
                    scope
                        .matches_name(&matcher, &key, name.as_deref())
                        .then(|| SearchHit {
                            path: key.into_owned(),
                            name,
                            size: f.data_len,
                        })
                })
                .flatten()
                .collect();
            finalize_hits(hits, limit, timed_out.load(Ordering::Relaxed), t0, 0, scope)
        }
        SearchKind::Path => {
            let path_matcher = KeywordMatcher::new(keyword, start_match, use_like);
            let mut matches: Vec<_> = rows()
                .take_any_while(|_| !scope.is_cancelled())
                .filter_map(|idx| {
                    let key = pack.files[idx].lookup_key();
                    (path_matcher.matches(&key) && scope.accepts_path(&key))
                        .then(|| (key.into_owned(), idx))
                })
                .collect();
            if scope.unpaged {
                let hits = matches
                    .into_par_iter()
                    .take_any_while(|_| !scope.is_cancelled())
                    .map_init(Vec::new, |scratch, (path, idx)| {
                        let size = pack.files[idx].data_len;
                        let name = if size != 0
                            && (is_named_script_ext(&path) || pack.is_file_script(idx))
                        {
                            pack.with_file_data(idx, scratch, |data| {
                                pack.get_name_from_script(&path, data)
                            })
                        } else {
                            None
                        };
                        SearchHit { path, name, size }
                    })
                    .collect();
                return finalize_hits(hits, limit, false, t0, 0, scope);
            }
            matches.sort_by(|a, b| a.0.cmp(&b.0));
            let hits = matches
                .into_iter()
                .take_while(|_| !scope.is_cancelled())
                .map(|(path, idx)| SearchHit {
                    path,
                    name: pack.get_name_by_idx(idx),
                    size: pack.files[idx].data_len,
                });
            scope.page(hits, limit, false, t0, 0)
        }
    }
}

/// Entry descriptor passed to the shared NKPI / Protected solid-group search engine.
pub(crate) struct SolidEntryRef<'a> {
    pub offset: usize,
    pub size: usize,
    pub edited: Option<&'a [u8]>,
    pub data_type: Option<i32>,
}

/// Shared parallel search across NKPI and Segmented-Protected solid groups.
#[allow(clippy::too_many_arguments)]
pub(crate) fn search_nkpi_groups<'a, B, R>(
    query: &super::source::SearchRequest,
    search_paths: impl Fn(&KeywordMatcher, &SearchScope<'_>) -> Vec<SearchHit>,
    scan_string_pool: impl FnOnce(&KeywordMatcher) -> HashSet<i32>,
    groups: &[(usize, Vec<usize>)],
    entry_at: impl Fn(usize, &mut String) -> SolidEntryRef<'a> + Sync,
    read_group_body: B,
    resolve_string: R,
    resolve_link: Option<SyncLinkResolver<'_>>,
    entry_name: impl Fn(&str, &[u8], Option<i32>) -> Option<String> + Sync,
    scope: SearchScope<'_>,
) -> SearchOutcome
where
    B: Fn(usize) -> Option<Vec<u8>> + Sync,
    R: Fn(i32) -> String + Sync,
{
    // The caller owns the candidate vectors and releases them after this
    // function returns, including the early cancellation and path branches.
    #[cfg(test)]
    let _return = timing::MarkOnReturn("candidate_drop");
    let kind = query.kind;
    let keyword = &query.keyword;
    let max = query.max;
    let t0 = scope.started.unwrap_or_else(Instant::now);
    let limit = search_limit(max);
    if scope.is_cancelled() {
        return scope.page(std::iter::empty(), limit, false, t0, 0);
    }
    let path_matcher = (kind == SearchKind::Path)
        .then(|| KeywordMatcher::new(keyword, query.start_match, query.use_like));
    if let Some(pm) = &path_matcher
        && !scope.needs_solid_names()
    {
        #[cfg(test)]
        timing::mark("path_scan_collect");
        let hits = search_paths(pm, &scope);
        return finalize_hits(hits, limit, false, t0, 0, scope);
    }

    let mut wanted: Option<HashSet<i32>> = None;
    let mut matched_strings = 0usize;
    let mut number_wanted: Option<i64> = None;
    let script_query = if kind == SearchKind::Script {
        ScriptQuery::parse(keyword)
    } else {
        ScriptQuery::Text
    };
    let matcher = KeywordMatcher::new(keyword, query.start_match, query.use_like);

    if kind == SearchKind::String {
        let set = scan_string_pool(&matcher);
        matched_strings = set.len();
        wanted = Some(set);
    } else if let Some(tag) = script_query.tag() {
        let tag_matcher = KeywordMatcher::new(tag, false, false);
        let mut set = scan_string_pool(&tag_matcher);
        set.retain(|&id| resolve_string(id).eq_ignore_ascii_case(tag));
        matched_strings = set.len();
        if matched_strings == 0 && !script_query.is_missing() {
            return finalize_hits(Vec::new(), limit, false, t0, 0, scope);
        }
        wanted = Some(set);
    } else if kind == SearchKind::Number {
        match keyword.trim().parse::<i64>() {
            Ok(n) => number_wanted = Some(n),
            Err(_) => {
                return SearchOutcome {
                    hits: Vec::new(),
                    truncated: false,
                    timed_out: false,
                    elapsed_ms: t0.elapsed().as_millis(),
                    matched_strings: 0,
                    message: "数值搜索需要整数关键字".into(),
                };
            }
        }
    }

    let incomplete = AtomicBool::new(false);
    let timed_out = AtomicBool::new(false);
    #[cfg(test)]
    timing::mark("group_scan_collect");
    let hits: Vec<SearchHit> = groups
        .par_iter()
        .flat_map_iter(|(group_idx, rows)| {
            if timed_out.load(Ordering::Relaxed) || scope.is_cancelled() {
                return Vec::new();
            }
            if t0.elapsed() > DEFAULT_BUDGET {
                timed_out.store(true, Ordering::Relaxed);
                return Vec::new();
            }
            // Avoid allocating a path and descriptor per candidate before the first cancellation check.
            let mut path = String::with_capacity(128);
            // Resolve exclusions from the current group, not by re-opening each
            // individual hit through the random access cache. Path-only hits on
            // unnamed files and edited entries need no group inflation at all.
            let body = std::cell::OnceCell::new();
            let mut local = Vec::new();
            for (index, &row) in rows.iter().enumerate() {
                if scope.is_cancelled() || timed_out.load(Ordering::Relaxed) {
                    break;
                }
                // A single large solid group can outlive the whole search budget.
                if index.is_multiple_of(256) && t0.elapsed() > DEFAULT_BUDGET {
                    timed_out.store(true, Ordering::Relaxed);
                    break;
                }
                let item = entry_at(row, &mut path);
                if path_matcher.as_ref().is_some_and(|pm| !pm.matches(&path))
                    || !scope.accepts_path(&path)
                {
                    continue;
                }
                if !matches!(kind, SearchKind::Path | SearchKind::Name) {
                    if matches!(item.data_type, Some(2 | 4)) {
                        continue;
                    }
                    if kind == SearchKind::String
                        && matched_strings == 0
                        && (item.data_type != Some(3)
                            || path.ends_with(".str")
                            || path.ends_with(".lst"))
                    {
                        continue;
                    }
                }
                let need_name = (kind == SearchKind::Name
                    || scope.needs_solid_names() && is_named_script_ext(&path))
                    && item.size != 0
                    && super::script_name::solid_has_title(&path, item.data_type)
                    && (item.data_type != Some(3) || item.size <= MAX_PLAIN_TEXT_BYTES);
                let data = if matches!(kind, SearchKind::Path | SearchKind::Name) && !need_name {
                    &[][..]
                } else if let Some(bytes) = item.edited {
                    bytes
                } else {
                    let bytes = body
                        .get_or_init(|| read_group_body(*group_idx))
                        .as_ref()
                        .and_then(|bytes| {
                            bytes.get(item.offset..item.offset.checked_add(item.size)?)
                        });
                    let Some(bytes) = bytes else {
                        incomplete.store(true, Ordering::Relaxed);
                        continue;
                    };
                    bytes
                };
                if scope.is_cancelled() {
                    break;
                }
                let name = if matches!(kind, SearchKind::Path | SearchKind::Name) {
                    // Even filename hits need the title for exclusions. Only the
                    // explorer opts into leaf matching; the API searches titles.
                    let name = need_name
                        .then(|| entry_name(&path, data, item.data_type))
                        .flatten();
                    if kind == SearchKind::Name
                        && !scope.matches_name(&matcher, &path, name.as_deref())
                    {
                        continue;
                    }
                    name
                } else {
                    if data.is_empty() {
                        continue;
                    }
                    let matched = if item.data_type == Some(3) {
                        if kind == SearchKind::Script
                            && (script_query.tag().is_none() || !path.ends_with(".nut"))
                        {
                            let (decoded, _) = encoding_rs::UTF_16LE.decode_with_bom_removal(data);
                            let clean = decoded.trim_end_matches('\0');
                            script_matches_with_links(clean, keyword, &matcher, resolve_link)
                                .then_some(None)
                        } else if kind == SearchKind::String
                            && !path.ends_with(".str")
                            && !path.ends_with(".lst")
                        {
                            let (decoded, _) = encoding_rs::UTF_16LE.decode_with_bom_removal(data);
                            let clean = decoded.trim_end_matches('\0');
                            matcher.matches(clean).then_some(None)
                        } else {
                            None
                        }
                    } else if kind == SearchKind::Script {
                        match &script_query {
                            ScriptQuery::Text => {
                                if !super::nkpi::decompiler::is_nkpi_script(data) {
                                    continue;
                                }
                                let link_dyn =
                                    resolve_link.map(|f| f as &dyn Fn(i32, &str) -> Option<String>);
                                super::nkpi::decompiler::decompile_with_links(
                                    data,
                                    &resolve_string,
                                    link_dyn,
                                    false,
                                )
                                .filter(|text| matcher.matches(text))
                                .map(|_| None)
                            }
                            ScriptQuery::HasTag(_) => match_nkpi_script_tokens_with_links(
                                data,
                                kind,
                                wanted.as_ref(),
                                None,
                                &matcher,
                                &resolve_string,
                                resolve_link,
                            ),
                            ScriptQuery::MissingTag(_) => {
                                if !super::nkpi::decompiler::is_nkpi_script(data) {
                                    continue;
                                }
                                let found = wanted.as_ref().is_some_and(|w| {
                                    !w.is_empty()
                                        && match_nkpi_script_tokens_with_links(
                                            data,
                                            kind,
                                            Some(w),
                                            None,
                                            &matcher,
                                            &resolve_string,
                                            resolve_link,
                                        )
                                        .is_some()
                                });
                                (!found).then_some(None)
                            }
                            ScriptQuery::TagValue { predicate, .. } => wanted
                                .as_ref()
                                .is_some_and(|w| {
                                    nkpi_tokens_match_tag_value(
                                        data,
                                        w,
                                        predicate,
                                        &resolve_string,
                                        resolve_link,
                                    )
                                })
                                .then_some(None),
                        }
                    } else {
                        match_nkpi_script_tokens_with_links(
                            data,
                            kind,
                            wanted.as_ref(),
                            number_wanted,
                            &matcher,
                            &resolve_string,
                            resolve_link,
                        )
                    };
                    let Some(name) = matched else { continue };
                    name.or_else(|| {
                        need_name
                            .then(|| entry_name(&path, data, item.data_type))
                            .flatten()
                    })
                };
                local.push(SearchHit {
                    path: path.clone(),
                    name,
                    size: item.size,
                });
            }
            local
        })
        .collect();

    let mut out = finalize_hits(
        hits,
        limit,
        timed_out.load(Ordering::Relaxed),
        t0,
        matched_strings,
        scope,
    );
    if scope.is_cancelled() {
        return SearchOutcome::cancelled(t0);
    }
    if incomplete.load(Ordering::Relaxed) {
        out.truncated = true;
        out.message = "部分压缩组或条目无法读取，搜索结果不完整".into();
        if scope.unpaged {
            // Earlier layers may match entries that fail a later predicate.
            out.hits.clear();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_cache_publishes_once_after_cancellation_and_can_be_cleared() {
        use std::sync::{Barrier, atomic::AtomicUsize};
        let mut cache = RetryCache::new();
        assert_eq!(
            cache.get_or_try_init(Default::default(), || Err(())),
            Err(())
        );
        assert!(cache.get().is_none());
        let cancelled = AtomicBool::new(false);
        assert_eq!(
            cache.get_or_try_init(SearchCancel(Some(&cancelled)), || {
                cancelled.store(true, Ordering::Relaxed);
                Ok(10)
            }),
            Err(())
        );
        assert!(cache.get().is_none());
        let calls = AtomicUsize::new(0);
        let start = Barrier::new(8);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    let value = cache.get_or_try_init(Default::default(), || {
                        Ok(calls.fetch_add(1, Ordering::Relaxed))
                    });
                    assert_eq!(value, Ok(&0));
                });
            }
        });
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(cache.take(), Some(0));
        assert_eq!(
            cache.get_or_try_init(Default::default(), || Ok(42)),
            Ok(&42)
        );
    }

    #[test]
    fn integer_search_does_not_interpret_float_bits_as_values() {
        let bits = 1.0_f32.to_bits() as i32;
        let mut data = vec![0xb0, 0xd0, 4];
        data.extend(bits.to_le_bytes());
        assert!(!bytes_match_number(&data, bits));
        data[2] = 2;
        assert!(bytes_match_number(&data, bits));
        let matcher = KeywordMatcher::new("", false, false);
        let nkpi = |data: &[u8]| {
            match_nkpi_script_tokens_with_links(
                data,
                SearchKind::Number,
                None,
                Some(i64::from(bits)),
                &matcher,
                &|_| String::new(),
                None,
            )
            .is_some()
        };
        assert!(!nkpi(&data));
        data[2] = 1;
        assert!(nkpi(&data));
    }

    #[test]
    fn utf16_script_number_search_uses_complete_signed_operands() {
        use crate::core::text::TextEncoding;
        let codec = TextCodec {
            base: TextEncoding::UTF8,
            comment: TextEncoding::UTF8,
        };
        let bytes: Vec<_> = "\u{feff}[bonus] +120\r[name] `1200` // 12"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let matches = |n| plain_bytes_match_number("a.equ", &bytes, n, codec);
        assert!(matches(120));
        assert!(!matches(12) && !matches(1200));
    }

    #[test]
    fn large_search_pages_keep_duplicate_order_and_cancel_cleanly() {
        let hits = || {
            (0..40_000)
                .map(|size| SearchHit {
                    path: if size % 2 == 0 { "b" } else { "a" }.into(),
                    name: None,
                    size,
                })
                .collect()
        };
        let scope = SearchScope {
            offset: 19_998,
            ..Default::default()
        };
        let page = finalize_hits(hits(), 4, false, Instant::now(), 0, scope);
        assert!(page.truncated);
        assert_eq!(
            page.hits.iter().map(|h| h.size).collect::<Vec<_>>(),
            [39_997, 39_999, 0, 2]
        );
        let flag = AtomicBool::new(true);
        let cancelled = finalize_hits(
            hits(),
            4,
            false,
            Instant::now(),
            0,
            SearchScope {
                cancel: Some(&flag),
                ..scope
            },
        );
        assert!(cancelled.hits.is_empty() && !cancelled.truncated);
    }

    #[test]
    fn cancellation_during_streaming_page_discards_earlier_matches() {
        let flag = AtomicBool::new(false);
        let scope = SearchScope {
            cancel: Some(&flag),
            ..Default::default()
        };
        let hits = ["a", "b"].into_iter().map(|path| {
            if path == "b" {
                flag.store(true, Ordering::Relaxed);
            }
            SearchHit {
                path: path.into(),
                name: None,
                size: 0,
            }
        });
        let result = scope.page(hits, 10, false, Instant::now(), 2);
        assert!(result.hits.is_empty());
        assert_eq!(result.matched_strings, 0);
    }

    #[test]
    fn cancellation_during_final_filter_discards_all_hits() {
        let flag = AtomicBool::new(false);
        let hits = ["a", "b"].map(|path| SearchHit {
            path: path.into(),
            name: None,
            size: 0,
        });
        let scope = SearchScope {
            cancel: Some(&flag),
            name_filter: Some(&|path, _| {
                assert_eq!(path, "a");
                flag.store(true, Ordering::Relaxed);
                true
            }),
            ..Default::default()
        };
        assert!(
            finalize_hits(hits.into(), 10, false, Instant::now(), 0, scope)
                .hits
                .is_empty()
        );
    }

    #[test]
    fn solid_explorer_names_keep_titles_and_skip_unnamed_payloads() {
        let req = super::super::source::SearchRequest {
            kind: SearchKind::Name,
            keyword: "Blade".into(),
            start_match: false,
            use_like: false,
            max: 1,
        };
        let out = search_nkpi_groups(
            &req,
            |_, _| unreachable!(),
            |_| unreachable!(),
            &[(0, vec![0, 1, 2]), (1, vec![3, 4, 5])],
            |row, path| {
                let (name, data_type) = [
                    ("a/blade.skl", None),
                    ("a/other.skl", Some(1)),
                    ("a/utf16.mob", Some(3)),
                    ("a/blade.bin", Some(2)),
                    ("blade/other.bin", Some(4)),
                    ("blade/other.str", Some(3)),
                ][row];
                path.clear();
                path.push_str(name);
                SolidEntryRef {
                    offset: 0,
                    size: 1,
                    edited: None,
                    data_type,
                }
            },
            |g| {
                assert_eq!(g, 0);
                Some(vec![0])
            },
            |_| unreachable!(),
            None,
            |path, _, _| {
                Some(
                    if path == "a/blade.skl" {
                        "剑"
                    } else {
                        "Blade"
                    }
                    .into(),
                )
            },
            SearchScope {
                unpaged: true,
                include_filename: true,
                ..Default::default()
            },
        );
        assert!(!out.truncated);
        assert_eq!(out.hits.len(), 4);
        assert_eq!(out.hits[3].path, "a/utf16.mob");
        assert_eq!(out.hits[0].name, None);
        assert_eq!(out.hits[1].name.as_deref(), Some("剑"));
        assert_eq!(out.hits[2].name.as_deref(), Some("Blade"));
    }

    #[test]
    fn solid_exclusions_read_each_required_group_once_and_fail_closed() {
        use std::sync::atomic::AtomicUsize;
        let req = super::super::source::SearchRequest {
            kind: SearchKind::Path,
            keyword: String::new(),
            start_match: false,
            use_like: false,
            max: 1,
        };
        let original = [3, 1, 0, 0, 0, 5, 2, 0, 0, 0];
        let edited = [3, 1, 0, 0, 0, 5, 3, 0, 0, 0];
        for (broken, cancel_read) in [(false, false), (true, false), (false, true)] {
            let flag = AtomicBool::new(false);
            let reads = AtomicUsize::new(0);
            let out = search_nkpi_groups(
                &req,
                |_, _| unreachable!(),
                |_| unreachable!(),
                &[(0, vec![0, 1]), (1, vec![2]), (2, vec![3, 4])],
                |row, path| {
                    path.clear();
                    path.push_str(["a.equ", "b.equ", "ignore.equ", "c.equ", "d.bin"][row]);
                    SolidEntryRef {
                        offset: 0,
                        size: 10,
                        edited: (row == 3).then_some(edited.as_slice()),
                        data_type: None,
                    }
                },
                |g| {
                    assert_eq!(g, 0);
                    reads.fetch_add(1, Ordering::Relaxed);
                    flag.store(cancel_read, Ordering::Relaxed);
                    (!broken && !cancel_read).then(|| original.to_vec())
                },
                |i| {
                    match i {
                        1 => "[name]",
                        2 => "old",
                        _ => "new",
                    }
                    .into()
                },
                None,
                |_, data, _| Some(if data == original { "old" } else { "new" }.into()),
                SearchScope {
                    unpaged: true,
                    cancel: Some(&flag),
                    path_filter: Some(&|p| p != "ignore.equ"),
                    name_filter: Some(&|_, name| name != Some("old")),
                    ..Default::default()
                },
            );
            assert_eq!(reads.load(Ordering::Relaxed), 1);
            assert_eq!(out.truncated, broken);
            if cancel_read {
                assert!(out.message.is_empty() && out.hits.is_empty());
            } else if broken {
                assert!(!out.message.is_empty() && out.hits.is_empty());
            } else {
                assert_eq!(out.hits.len(), 2);
                assert_eq!(out.hits[0].name.as_deref(), Some("new"));
                assert_eq!(out.hits[1].path, "d.bin");
            }
        }
    }

    #[test]
    fn solid_tag_matches_whole_sections_not_literals_or_substrings() {
        let data = [[3, 1, 0, 0, 0], [4, 2, 0, 0, 0], [5, 1, 0, 0, 0]];
        let req = super::super::source::SearchRequest {
            kind: SearchKind::Script,
            keyword: "[HP MAX]".into(),
            start_match: false,
            use_like: false,
            max: 20,
        };
        let out = search_nkpi_groups(
            &req,
            |_, _| Vec::new(),
            |_| HashSet::from([1, 2]),
            &[(0, vec![0, 1, 2])],
            |row, path| {
                path.clear();
                path.push_str(["a.equ", "b.equ", "c.equ"][row]);
                SolidEntryRef {
                    offset: 5 * row,
                    size: 5,
                    edited: None,
                    data_type: None,
                }
            },
            |_| Some(data.as_flattened().to_vec()),
            |id| {
                if id == 1 {
                    "[hp max]".into()
                } else {
                    "[HP MAX][other]".into()
                }
            },
            None,
            |_, _, _| None,
            SearchScope::default(),
        );
        assert_eq!(out.hits.len(), 1);
        assert_eq!(out.hits[0].path, "a.equ");
    }

    #[test]
    fn plain_text_like_search_matches_backtick_literals_in_multiline_script() {
        let text = "#PVF_File\n[name]\n\t`name_100`\n[cool time]\n\t1000\n";
        let matcher = KeywordMatcher::new("name_10*", false, true);
        let no_links = None::<fn(i32, &str) -> Option<String>>;
        assert!(plain_text_matches_keyword(text, &matcher, true, no_links));

        let non_matching = KeywordMatcher::new("name_20*", false, true);
        assert!(!plain_text_matches_keyword(
            text,
            &non_matching,
            true,
            no_links
        ));
    }

    #[test]
    fn exact_integer_tag_value_queries_do_not_use_float_epsilon() {
        let eq = ValuePredicate::parse("=", "100000000").unwrap();
        assert_eq!(eq.matches_number(NumVal::Int(100_000_000)), Some(true));
        assert_eq!(eq.matches_number(NumVal::Int(100_000_050)), Some(false));
        assert_eq!(eq.matches_number(NumVal::Int(99_999_999)), Some(false));

        let gt = ValuePredicate::parse(">", "10000000").unwrap();
        assert_eq!(gt.matches_number(NumVal::Int(10_000_001)), Some(true));
        assert_eq!(gt.matches_number(NumVal::Int(10_000_000)), Some(false));
    }
}

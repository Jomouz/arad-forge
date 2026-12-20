// SPDX-License-Identifier: GPL-3.0-only
//! Structured tag-level batch rewriting for NKPI `#NKPI_Tokens` streams.
//! References existing string pool IDs when present and emits quoted literals
//! for new strings so the compiler interns them into the wide string pool.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::core::archive::nkpi::archive::NkpiArchive;
use crate::core::archive::protected::ProtectedArchive;

pub(crate) trait NkpiPoolSource: Sync {
    fn resolve_string(&self, id: i32) -> String;
    fn lookup_existing_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Option<i32>>;
    fn lookup_all_matching_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Vec<i32>>;
}

impl NkpiPoolSource for NkpiArchive {
    fn resolve_string(&self, id: i32) -> String {
        NkpiArchive::resolve_string(self, id)
    }

    fn lookup_existing_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Option<i32>> {
        NkpiArchive::lookup_existing_string_ids(self, queries)
    }

    fn lookup_all_matching_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Vec<i32>> {
        NkpiArchive::lookup_all_matching_string_ids(self, queries)
    }
}

impl NkpiPoolSource for ProtectedArchive {
    fn resolve_string(&self, id: i32) -> String {
        ProtectedArchive::resolve_string(self, id)
    }

    fn lookup_existing_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Option<i32>> {
        ProtectedArchive::lookup_existing_string_ids(self, queries)
    }

    fn lookup_all_matching_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Vec<i32>> {
        ProtectedArchive::lookup_all_matching_string_ids(self, queries)
    }
}

use super::rule::{
    AddPolicy, AddRule, CompiledCondition, CompiledRule, DeleteRule, InsertPos, MathOp, MathRule,
    RoundingMode, SetMode, SetRule,
};

#[derive(Default)]
pub(crate) struct NkpiStringCache {
    exact: HashMap<(String, bool), Option<i32>>,
    all_tag_ids: HashMap<String, HashSet<i32>>,
    resolved: HashMap<i32, String>,
}

/// Cached reverse lookup of strings needed by a batch pipeline against an NKPI or Protected archive.
pub(crate) struct NkpiLookup<'a> {
    archive: &'a dyn NkpiPoolSource,
    shared: Option<&'a NkpiStringCache>,
    local: NkpiStringCache,
}

impl<'a> NkpiLookup<'a> {
    pub(crate) fn prewarm(archive: &dyn NkpiPoolSource, rules: &[CompiledRule]) -> NkpiStringCache {
        let mut needed: Vec<(String, bool)> = Vec::new();
        let mut add_need = |s: &str, ignore_case: bool| {
            let key = (s.to_owned(), ignore_case);
            if !needed.contains(&key) {
                needed.push(key);
            }
        };
        let mut tag_names: Vec<String> = Vec::new();
        let mut add_tag = |s: &str| {
            let lower = s.to_ascii_lowercase();
            if !tag_names.contains(&lower) {
                tag_names.push(lower);
            }
        };
        for rule in rules {
            match rule {
                CompiledRule::Set(r) => {
                    add_tag(&r.tag);
                    add_tag(&r.close);
                    collect_body_strings(&r.value, &mut add_need);
                }
                CompiledRule::Math(r) => {
                    add_tag(&r.tag);
                    add_tag(&r.close);
                }
                CompiledRule::Add(r) => {
                    add_tag(&r.tag);
                    add_tag(&r.close);
                    if let Some((atag, aclose)) = &r.anchor {
                        add_tag(atag);
                        add_tag(aclose);
                    }
                    add_need(&r.tag, true);
                    if r.paired_close {
                        add_need(&r.close, true);
                    }
                    collect_body_strings(&r.value, &mut add_need);
                }
                CompiledRule::Delete(r) => {
                    for (t, c) in &r.tags {
                        add_tag(t);
                        add_tag(c);
                    }
                }
                _ => {}
            }
        }
        let query_refs: Vec<(&str, bool)> =
            needed.iter().map(|(s, ic)| (s.as_str(), *ic)).collect();
        let ids = archive.lookup_existing_string_ids(&query_refs);
        let exact = needed.into_iter().zip(ids).collect();

        let tag_queries: Vec<(&str, bool)> = tag_names.iter().map(|s| (s.as_str(), true)).collect();
        let tag_matches = archive.lookup_all_matching_string_ids(&tag_queries);
        let all_tag_ids = tag_names
            .into_iter()
            .zip(tag_matches.into_iter().map(|v| v.into_iter().collect()))
            .collect();

        NkpiStringCache {
            exact,
            all_tag_ids,
            resolved: HashMap::new(),
        }
    }

    pub(crate) fn new_shared(archive: &'a dyn NkpiPoolSource, shared: &'a NkpiStringCache) -> Self {
        Self {
            archive,
            shared: Some(shared),
            local: NkpiStringCache::default(),
        }
    }

    fn resolve(&mut self, id: i32) -> &str {
        if let Some(s) = self.shared.and_then(|c| c.resolved.get(&id)) {
            return s.as_str();
        }
        self.local
            .resolved
            .entry(id)
            .or_insert_with(|| self.archive.resolve_string(id))
            .as_str()
    }

    fn ensure_tag_id_set(&mut self, tag: &str) -> String {
        let lower = tag.to_ascii_lowercase();
        if self
            .shared
            .is_some_and(|c| c.all_tag_ids.contains_key(&lower))
            || self.local.all_tag_ids.contains_key(&lower)
        {
            return lower;
        }
        let ids: HashSet<i32> = self
            .archive
            .lookup_all_matching_string_ids(&[(lower.as_str(), true)])
            .into_iter()
            .next()
            .unwrap_or_default()
            .into_iter()
            .collect();
        self.local.all_tag_ids.insert(lower.clone(), ids);
        lower
    }

    fn cached_tag_id_set(&self, lower: &str) -> &HashSet<i32> {
        self.shared
            .and_then(|c| c.all_tag_ids.get(lower))
            .or_else(|| self.local.all_tag_ids.get(lower))
            .expect("ensure_tag_id_set called first")
    }

    fn find_id(&mut self, text: &str, ignore_case: bool) -> Option<i32> {
        let key = (text.to_owned(), ignore_case);
        if let Some(&cached) = self.shared.and_then(|c| c.exact.get(&key)) {
            return cached;
        }
        if let Some(&cached) = self.local.exact.get(&key) {
            return cached;
        }
        let id = self
            .archive
            .lookup_existing_string_ids(&[(text, ignore_case)])[0];
        self.local.exact.insert(key, id);
        id
    }
}

fn collect_body_strings(body: &str, push: &mut impl FnMut(&str, bool)) {
    for tok in split_body_tokens(body) {
        if let Some(inner) = tok.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
            push(inner, false);
        } else if tok.starts_with('[') && tok.ends_with(']') {
            push(tok, true);
        }
    }
}

fn split_body_tokens(body: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        if bytes[i] == b'`' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'`' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push(&body[start..i]);
        } else if bytes[i] == b'[' {
            while i < bytes.len() && bytes[i] != b']' {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            out.push(&body[start..i]);
        } else if bytes[i] == b'{' {
            let mut in_tick = false;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'`' {
                    in_tick = !in_tick;
                } else if bytes[i] == b'}' && !in_tick {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(&body[start..i]);
        } else {
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push(&body[start..i]);
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NkpiTok {
    Id(u8, i32),
    Lit(u8, String),
}

impl NkpiTok {
    fn op(&self) -> u8 {
        match *self {
            Self::Id(op, _) | Self::Lit(op, _) => op,
        }
    }
}

type NkpiTokenStream<'a> = (&'a str, Vec<NkpiTok>);

fn strip_token_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_quotes = false;
    while i < bytes.len() {
        if in_quotes {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_quotes = false;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' {
            in_quotes = true;
            i += 1;
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn unescape_double_quoted(raw: &str) -> Result<String, String> {
    let inner = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| format!("未闭合的双引号字符串：{raw}"))?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(esc) = chars.next() else {
            return Err(format!("字符串末尾存在未完成转义：{raw}"));
        };
        match esc {
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            '\'' => out.push('\''),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            '0' => return Err("NKPI 字符串字面量不支持空字符".into()),
            'u' => {
                if chars.next() != Some('{') {
                    return Err(format!("无效的 Unicode 转义：{raw}"));
                }
                let mut hex = String::new();
                for ch in chars.by_ref() {
                    if ch == '}' {
                        break;
                    }
                    hex.push(ch);
                }
                let code = u32::from_str_radix(&hex, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| format!("无效的 Unicode 转义：{raw}"))?;
                if code == '\0' {
                    return Err("NKPI 字符串字面量不支持空字符".into());
                }
                out.push(code);
            }
            other => {
                out.push('\\');
                out.push(other);
            }
        }
    }
    Ok(out)
}

fn parse_nkpi_token_text(text: &str) -> Result<NkpiTokenStream<'_>, String> {
    let mut lines = text.lines();
    let header = match lines.next().map(str::trim) {
        Some("#NKPI_Tokens none") => "none",
        Some("#NKPI_Tokens B0D0") => "B0D0",
        _ => return Err("缺少 #NKPI_Tokens 文件头".into()),
    };
    let mut tokens = Vec::new();
    for line in lines {
        let code = strip_token_comment(line).trim();
        if code.is_empty() {
            continue;
        }
        let Some((op_str, rest)) = code.split_once(|c: char| c.is_whitespace()) else {
            return Err(format!("无效的 NKPI 令牌行：{line}"));
        };
        let Ok(op) = op_str.parse::<u8>() else {
            return Err(format!("无效的 NKPI 令牌行：{line}"));
        };
        let rest = rest.trim();
        if rest.is_empty() {
            return Err(format!("无效的 NKPI 令牌值：{line}"));
        }
        if op == 9
            && let Some(i64_str) = rest.strip_prefix("i64=")
        {
            let v64 = i64_str
                .trim()
                .parse::<i64>()
                .map_err(|_| format!("无效的 64 位整数：{line}"))?;
            tokens.push(NkpiTok::Id(9, (v64 >> 32) as i32));
            tokens.push(NkpiTok::Id(9, v64 as i32));
            continue;
        }
        if matches!(op, 3..=8 | 10) && rest.starts_with('"') {
            let s = unescape_double_quoted(rest)?;
            tokens.push(NkpiTok::Lit(op, s));
            continue;
        }
        if rest.contains(char::is_whitespace) {
            return Err(format!("NKPI 令牌行含多余字段：{line}"));
        }
        let Ok(val) = rest.parse::<i32>() else {
            return Err(format!("无效的 NKPI 令牌值：{line}"));
        };
        tokens.push(NkpiTok::Id(op, val));
    }
    Ok((header, tokens))
}

fn format_nkpi_token_text(
    header: &str,
    tokens: &[NkpiTok],
    archive: &dyn NkpiPoolSource,
) -> String {
    let mut output = format!("#NKPI_Tokens {header}\n");
    let mut strings = HashMap::new();
    let mut i = 0usize;
    while i < tokens.len() {
        match &tokens[i] {
            NkpiTok::Lit(op, text) => {
                let _ = writeln!(output, "{op}\t{text:?}");
                i += 1;
            }
            NkpiTok::Id(op, value) => {
                let (op, value) = (*op, *value);
                let _ = write!(output, "{op}\t{value}");
                match op {
                    2 => {
                        let _ = write!(output, "\t// {}", f32::from_bits(value as u32));
                    }
                    3..=8 | 10 => {
                        let preview = strings.entry(value).or_insert_with(|| {
                            crate::core::text::truncate_chars(&archive.resolve_string(value), 80)
                        });
                        let _ = write!(output, "\t// {preview:?}");
                    }
                    9 if i + 1 < tokens.len()
                        && let NkpiTok::Id(9, lo) = tokens[i + 1] =>
                    {
                        let v64 = crate::core::archive::nkpi::decompiler::combine_i64(value, lo);
                        let _ = write!(output, "\t// i64={v64}");
                        output.push('\n');
                        let _ = writeln!(output, "9\t{lo}");
                        i += 2;
                        continue;
                    }
                    _ => {}
                }
                output.push('\n');
                i += 1;
            }
        }
    }
    output
}

fn is_tag_op(op: u8) -> bool {
    op == 3 || op == 4
}

fn intern_or_literal(
    op: u8,
    text: &str,
    ignore_case: bool,
    lookup: &mut NkpiLookup<'_>,
) -> Result<NkpiTok, String> {
    if let Some(id) = lookup.find_id(text, ignore_case) {
        return Ok(NkpiTok::Id(op, id));
    }
    if text.contains('\0') {
        return Err("NKPI 字符串不能包含空字符".into());
    }
    Ok(NkpiTok::Lit(op, text.to_owned()))
}

fn parse_nkpi_value_tokens(
    tok: &str,
    preferred_int_op: u8,
    preferred_str_op: u8,
    lookup: &mut NkpiLookup<'_>,
) -> Result<Vec<NkpiTok>, String> {
    if let Some(inner) = tok.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
        let op = if matches!(preferred_str_op, 5..=8) {
            preferred_str_op
        } else {
            6
        };
        return Ok(vec![intern_or_literal(op, inner, false, lookup)?]);
    }
    if let Some(inner) = tok.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        return Ok(vec![intern_or_literal(10, inner, false, lookup)?]);
    }
    if tok.starts_with('[') && tok.ends_with(']') {
        return Ok(vec![intern_or_literal(3, tok, true, lookup)?]);
    }
    if tok.contains(['.', 'e', 'E']) {
        let f = tok
            .parse::<f32>()
            .map_err(|_| format!("无效浮点数：{tok}"))?;
        if !f.is_finite() {
            return Err(format!("浮点数溢出：{tok}"));
        }
        return Ok(vec![NkpiTok::Id(2, f.to_bits() as i32)]);
    }
    if preferred_int_op == 9 {
        if let Ok(v64) = tok.parse::<i64>() {
            return Ok(vec![
                NkpiTok::Id(9, (v64 >> 32) as i32),
                NkpiTok::Id(9, v64 as i32),
            ]);
        }
    } else if let Ok(iv) = tok.parse::<i32>() {
        let op = if matches!(preferred_int_op, 0 | 1) {
            preferred_int_op
        } else {
            0
        };
        return Ok(vec![NkpiTok::Id(op, iv)]);
    } else if let Ok(v64) = tok.parse::<i64>() {
        return Ok(vec![
            NkpiTok::Id(9, (v64 >> 32) as i32),
            NkpiTok::Id(9, v64 as i32),
        ]);
    }
    Err(format!("NKPI 令牌不支持该操作数：{tok}"))
}

fn parse_nkpi_body_tokens(
    body: &str,
    preferred_int_op: u8,
    preferred_str_op: u8,
    lookup: &mut NkpiLookup<'_>,
) -> Result<Vec<NkpiTok>, String> {
    let mut out = Vec::new();
    for tok in split_body_tokens(body) {
        out.extend(parse_nkpi_value_tokens(
            tok,
            preferred_int_op,
            preferred_str_op,
            lookup,
        )?);
    }
    Ok(out)
}

fn logical_operand_ranges(slice: &[NkpiTok], base: usize) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::with_capacity(slice.len());
    let mut i = 0usize;
    while i < slice.len() {
        if matches!(slice[i], NkpiTok::Id(9, _))
            && i + 1 < slice.len()
            && matches!(slice[i + 1], NkpiTok::Id(9, _))
        {
            out.push((base + i)..(base + i + 2));
            i += 2;
        } else {
            out.push((base + i)..(base + i + 1));
            i += 1;
        }
    }
    out
}

struct NkpiSection {
    open_idx: usize,
    close_idx: Option<usize>,
    /// Indices of operands inside this section (`open_idx + 1 .. end`).
    operand_end: usize,
    has_child_tags: bool,
}

fn find_nkpi_sections(
    tokens: &[NkpiTok],
    tag: &str,
    close: &str,
    lookup: &mut NkpiLookup<'_>,
) -> (Vec<NkpiSection>, bool) {
    let tag_key = lookup.ensure_tag_id_set(tag);
    let close_key = lookup.ensure_tag_id_set(close);
    let tag_ids = lookup.cached_tag_id_set(&tag_key);
    let close_ids = lookup.cached_tag_id_set(&close_key);
    let is_tag = |tok: &NkpiTok| match tok {
        NkpiTok::Id(op, val) => is_tag_op(*op) && tag_ids.contains(val),
        NkpiTok::Lit(op, s) => is_tag_op(*op) && s.eq_ignore_ascii_case(tag),
    };
    let is_close = |tok: &NkpiTok| match tok {
        NkpiTok::Id(op, val) => is_tag_op(*op) && close_ids.contains(val),
        NkpiTok::Lit(op, s) => is_tag_op(*op) && s.eq_ignore_ascii_case(close),
    };
    let mut out = Vec::new();
    let mut orphan = false;
    let mut i = 0;
    while i < tokens.len() {
        if is_tag_op(tokens[i].op()) {
            if is_close(&tokens[i]) {
                orphan = true;
                i += 1;
                continue;
            }
            if is_tag(&tokens[i]) {
                let mut depth = 1usize;
                let mut close_idx = None;
                let mut has_child_tags = false;
                for (j, ctok) in tokens.iter().enumerate().skip(i + 1) {
                    if !is_tag_op(ctok.op()) {
                        continue;
                    }
                    if is_tag(ctok) {
                        depth += 1;
                    } else if is_close(ctok) {
                        depth -= 1;
                        if depth == 0 {
                            close_idx = Some(j);
                            break;
                        }
                    } else {
                        has_child_tags = true;
                    }
                }
                if let Some(c_idx) = close_idx {
                    out.push(NkpiSection {
                        open_idx: i,
                        close_idx: Some(c_idx),
                        operand_end: c_idx,
                        has_child_tags,
                    });
                    i = c_idx + 1;
                    continue;
                }
                let mut end = i + 1;
                while end < tokens.len() && !is_tag_op(tokens[end].op()) {
                    end += 1;
                }
                out.push(NkpiSection {
                    open_idx: i,
                    close_idx: None,
                    operand_end: end,
                    has_child_tags: false,
                });
                i = end;
                continue;
            }
        }
        i += 1;
    }
    (out, orphan)
}

fn operand_matches_condition(
    operand: &[NkpiTok],
    cond: &CompiledCondition,
    lookup: &mut NkpiLookup<'_>,
) -> bool {
    if cond.is_any() {
        return true;
    }
    if operand.len() == 2
        && let (NkpiTok::Id(9, hi), NkpiTok::Id(9, lo)) = (&operand[0], &operand[1])
    {
        let v64 = crate::core::archive::nkpi::decompiler::combine_i64(*hi, *lo);
        return cond.matches_number(v64 as f64);
    }
    let Some(tok) = operand.first() else {
        return false;
    };
    match tok {
        NkpiTok::Id(0 | 1, val) => cond.matches_number(f64::from(*val)),
        NkpiTok::Id(2, val) => {
            let f = f32::from_bits(*val as u32);
            f.is_finite() && cond.matches_number(f64::from(f))
        }
        NkpiTok::Id(5..=8, val) => cond.matches_plain_text(lookup.resolve(*val)),
        NkpiTok::Id(10, val) => {
            let expr = format!("{{{}}}", lookup.resolve(*val));
            cond.matches_plain_text(&expr)
        }
        NkpiTok::Lit(5..=8, s) => cond.matches_plain_text(s),
        NkpiTok::Lit(10, s) => {
            let expr = format!("{{{s}}}");
            cond.matches_plain_text(&expr)
        }
        _ => false,
    }
}

fn section_matches_condition(
    slice: &[NkpiTok],
    cond: &CompiledCondition,
    lookup: &mut NkpiLookup<'_>,
) -> bool {
    if cond.is_any() {
        return true;
    }
    let wants_num = matches!(
        cond,
        CompiledCondition::NumEq(_)
            | CompiledCondition::NumNe(_)
            | CompiledCondition::NumGt(_)
            | CompiledCondition::NumGe(_)
            | CompiledCondition::NumLt(_)
            | CompiledCondition::NumLe(_)
            | CompiledCondition::NumRange(_, _)
    );
    let mut saw_typed = false;
    let mut hit_positive = false;
    let mut hit_forbidden = false;
    for range in logical_operand_ranges(slice, 0) {
        let operand = &slice[range];
        let op = operand[0].op();
        let typed = if wants_num {
            matches!(op, 0..=2) || (op == 9 && operand.len() == 2)
        } else {
            matches!(op, 5..=8 | 10)
        };
        if !typed {
            continue;
        }
        saw_typed = true;
        if operand_matches_condition(operand, cond, lookup) {
            hit_positive = true;
        } else if cond.is_negated() {
            hit_forbidden = true;
        }
    }
    if cond.is_negated() {
        saw_typed && !hit_forbidden
    } else {
        hit_positive
    }
}

pub(crate) fn apply_nkpi_rule(
    rule: &CompiledRule,
    text: &str,
    lookup: &mut NkpiLookup<'_>,
) -> Result<Option<String>, String> {
    if let CompiledRule::Replace(_) = rule {
        return rule.apply(text);
    }
    if let CompiledRule::AddRaw(_) = rule {
        return Err(
            "NKPI 二进制脚本不支持追加原始脚本文本片段，请使用结构化添加词条或查找替换".into(),
        );
    }
    if let CompiledRule::Quest(_) = rule {
        return Err("任务批处理规则应通过任务结构化通道执行".into());
    }
    let (header, mut tokens) = parse_nkpi_token_text(text)?;
    let changed = match rule {
        CompiledRule::Set(r) => apply_nkpi_set(r, &mut tokens, lookup)?,
        CompiledRule::Math(r) => apply_nkpi_math(r, &mut tokens, lookup)?,
        CompiledRule::Add(r) => apply_nkpi_add(r, &mut tokens, lookup)?,
        CompiledRule::Delete(r) => apply_nkpi_delete(r, &mut tokens, lookup)?,
        CompiledRule::Replace(_) | CompiledRule::AddRaw(_) | CompiledRule::Quest(_) => {
            return Err("不支持的 NKPI 批处理规则类型".into());
        }
    };
    if !changed {
        return Ok(None);
    }
    Ok(Some(format_nkpi_token_text(
        header,
        &tokens,
        lookup.archive,
    )))
}

fn apply_nkpi_set(
    rule: &SetRule,
    tokens: &mut Vec<NkpiTok>,
    lookup: &mut NkpiLookup<'_>,
) -> Result<bool, String> {
    let (sections, orphan) = find_nkpi_sections(tokens, &rule.tag, &rule.close, lookup);
    if orphan {
        return Err(format!("存在未配对的闭合标签 {}", rule.close));
    }
    if sections.is_empty() {
        return Ok(false);
    }
    let mut changed = false;
    // Apply back-to-front so splice lengths never invalidate earlier indices.
    for sec in sections.into_iter().rev() {
        if sec.close_idx.is_some() && !rule.allow_paired {
            return Err("成对区段请使用“整段替换”或勾选允许成对区段".into());
        }
        let logical =
            logical_operand_ranges(&tokens[sec.open_idx + 1..sec.operand_end], sec.open_idx + 1);
        match rule.mode {
            SetMode::Single => {
                if sec.has_child_tags {
                    return Err("成对区段含子词条，请改用整段替换".into());
                }
                if logical.is_empty() {
                    return Err(format!("{} 缺少操作数", rule.tag));
                }
                if logical.len() > 1 {
                    return Err(format!(
                        "{} 不是单值词条（含 {} 个值），请改用“第 N 个值”或“整段替换”",
                        rule.tag,
                        logical.len()
                    ));
                }
                let range = logical[0].clone();
                if !operand_matches_condition(&tokens[range.clone()], &rule.condition, lookup) {
                    continue;
                }
                let old_op = tokens[range.start].op();
                let next = parse_nkpi_value_tokens(&rule.value, old_op, old_op, lookup)?;
                if tokens[range.clone()] != next[..] {
                    tokens.splice(range, next);
                    changed = true;
                }
            }
            SetMode::Operand => {
                if sec.has_child_tags {
                    return Err("成对区段含子词条，请改用整段替换".into());
                }
                let offset = rule.target_index.saturating_sub(1);
                let Some(range) = logical.get(offset).cloned() else {
                    continue;
                };
                if !operand_matches_condition(&tokens[range.clone()], &rule.condition, lookup) {
                    continue;
                }
                let old_op = tokens[range.start].op();
                let next = parse_nkpi_value_tokens(&rule.value, old_op, old_op, lookup)?;
                if tokens[range.clone()] != next[..] {
                    tokens.splice(range, next);
                    changed = true;
                }
            }
            SetMode::SectionBody => {
                if !section_matches_condition(
                    &tokens[sec.open_idx + 1..sec.operand_end],
                    &rule.condition,
                    lookup,
                ) {
                    continue;
                }
                let existing = &tokens[sec.open_idx + 1..sec.operand_end];
                let pref_int = existing
                    .iter()
                    .find_map(|tok| matches!(tok.op(), 0 | 1 | 9).then_some(tok.op()))
                    .unwrap_or(0);
                let pref_str = existing
                    .iter()
                    .find_map(|tok| matches!(tok.op(), 5..=8).then_some(tok.op()))
                    .unwrap_or(6);
                let body = parse_nkpi_body_tokens(&rule.value, pref_int, pref_str, lookup)?;
                if *existing != body[..] {
                    tokens.splice(sec.open_idx + 1..sec.operand_end, body);
                    changed = true;
                }
            }
        }
    }
    Ok(changed)
}

fn apply_nkpi_math(
    rule: &MathRule,
    tokens: &mut [NkpiTok],
    lookup: &mut NkpiLookup<'_>,
) -> Result<bool, String> {
    let (sections, orphan) = find_nkpi_sections(tokens, &rule.tag, &rule.close, lookup);
    if orphan {
        return Err(format!("存在未配对的闭合标签 {}", rule.close));
    }
    let mut changed = false;
    for sec in sections {
        if sec.close_idx.is_some() && !rule.allow_paired && sec.has_child_tags {
            return Err("成对区段含子词条，跳过数值运算".into());
        }
        let mut ordinal = 0usize;
        let mut idx = sec.open_idx + 1;
        while idx < sec.operand_end {
            if idx + 1 < sec.operand_end
                && let (NkpiTok::Id(9, hi), NkpiTok::Id(9, lo)) = (&tokens[idx], &tokens[idx + 1])
            {
                let old_i64 = crate::core::archive::nkpi::decompiler::combine_i64(*hi, *lo);
                ordinal += 1;
                if (rule.target_index == 0 || ordinal == rule.target_index)
                    && rule.condition.matches_number(old_i64 as f64)
                {
                    let new_i64 = if matches!(rule.op, MathOp::Add | MathOp::Sub)
                        && rule.operand.is_finite()
                        && rule.operand.fract() == 0.0
                        && rule.operand >= i64::MIN as f64
                        && rule.operand <= i64::MAX as f64
                        && rule.min_clamp.is_none()
                        && rule.max_clamp.is_none()
                    {
                        let delta = rule.operand as i64;
                        let v = match rule.op {
                            MathOp::Add => old_i64.checked_add(delta),
                            MathOp::Sub => old_i64.checked_sub(delta),
                            _ => unreachable!(),
                        };
                        v.ok_or_else(|| "64 位整数运算结果溢出".to_owned())?
                    } else {
                        let old_val = old_i64 as f64;
                        let mut result = match rule.op {
                            MathOp::Add => old_val + rule.operand,
                            MathOp::Sub => old_val - rule.operand,
                            MathOp::Mul => old_val * rule.operand,
                            MathOp::Div => old_val / rule.operand,
                            MathOp::Clamp => old_val,
                        };
                        if !result.is_finite() {
                            return Err("数值运算结果溢出".into());
                        }
                        result = match rule.rounding {
                            RoundingMode::Round => result.round(),
                            RoundingMode::Floor => result.floor(),
                            RoundingMode::Ceil => result.ceil(),
                        };
                        if let Some(lo_c) = rule.min_clamp {
                            result = result.max(lo_c);
                        }
                        if let Some(hi_c) = rule.max_clamp {
                            result = result.min(hi_c);
                        }
                        let r = result.round();
                        if !r.is_finite() || r < i64::MIN as f64 || r >= 9_223_372_036_854_775_808.0
                        {
                            return Err("整数运算结果超出 64 位整数范围".into());
                        }
                        r as i64
                    };
                    if new_i64 != old_i64 {
                        tokens[idx] = NkpiTok::Id(9, (new_i64 >> 32) as i32);
                        tokens[idx + 1] = NkpiTok::Id(9, new_i64 as i32);
                        changed = true;
                    }
                }
                idx += 2;
                continue;
            }
            let NkpiTok::Id(op, val) = tokens[idx] else {
                idx += 1;
                continue;
            };
            let is_float = match op {
                0 | 1 => false,
                2 => true,
                _ => {
                    idx += 1;
                    continue;
                }
            };
            ordinal += 1;
            if rule.target_index > 0 && ordinal != rule.target_index {
                idx += 1;
                continue;
            }
            let old_val = if is_float {
                let f = f32::from_bits(val as u32);
                if !f.is_finite() {
                    return Err("浮点数非有限值".into());
                }
                f64::from(f)
            } else {
                f64::from(val)
            };
            if !rule.condition.matches_number(old_val) {
                idx += 1;
                continue;
            }
            let mut result = match rule.op {
                MathOp::Add => old_val + rule.operand,
                MathOp::Sub => old_val - rule.operand,
                MathOp::Mul => old_val * rule.operand,
                MathOp::Div => old_val / rule.operand,
                MathOp::Clamp => old_val,
            };
            if !result.is_finite() {
                return Err("数值运算结果溢出".into());
            }
            if !is_float {
                result = match rule.rounding {
                    RoundingMode::Round => result.round(),
                    RoundingMode::Floor => result.floor(),
                    RoundingMode::Ceil => result.ceil(),
                };
            }
            if let Some(lo) = rule.min_clamp {
                result = result.max(lo);
            }
            if let Some(hi) = rule.max_clamp {
                result = result.min(hi);
            }
            let new_val = if is_float {
                let f = result as f32;
                if !f.is_finite() {
                    return Err("浮点运算结果溢出".into());
                }
                f.to_bits() as i32
            } else {
                let r = result.round();
                if r < f64::from(i32::MIN) || r > f64::from(i32::MAX) {
                    return Err("整数运算结果超出 32 位整数范围".into());
                }
                r as i32
            };
            if new_val != val {
                tokens[idx] = NkpiTok::Id(op, new_val);
                changed = true;
            }
            idx += 1;
        }
    }
    Ok(changed)
}

fn apply_nkpi_add(
    rule: &AddRule,
    tokens: &mut Vec<NkpiTok>,
    lookup: &mut NkpiLookup<'_>,
) -> Result<bool, String> {
    let (sections, orphan) = find_nkpi_sections(tokens, &rule.tag, &rule.close, lookup);
    if orphan {
        return Err(format!("存在未配对的闭合标签 {}", rule.close));
    }
    if !sections.is_empty() {
        match rule.policy {
            AddPolicy::SkipExisting => return Ok(false),
            AddPolicy::ReplaceExisting => {
                let set = SetRule {
                    tag: rule.tag.clone(),
                    close: rule.close.clone(),
                    mode: SetMode::SectionBody,
                    target_index: 0,
                    value: rule.value.clone(),
                    condition: CompiledCondition::Any,
                    allow_paired: true,
                };
                return apply_nkpi_set(&set, tokens, lookup);
            }
            AddPolicy::AlwaysAppend => {}
        }
    }
    let tag_tok = intern_or_literal(3, &rule.tag, true, lookup)?;
    let close_tok = if rule.paired_close {
        Some(intern_or_literal(3, &rule.close, true, lookup)?)
    } else {
        None
    };
    let mut new_tokens = Vec::new();
    new_tokens.push(tag_tok);
    if !rule.value.is_empty() {
        new_tokens.extend(parse_nkpi_body_tokens(&rule.value, 0, 6, lookup)?);
    }
    if let Some(ctok) = close_tok {
        new_tokens.push(ctok);
    }
    let insert_idx = match rule.insert_pos {
        InsertPos::EndOfFile => tokens.len(),
        InsertPos::AfterTag | InsertPos::BeforeTag => {
            if let Some((atag, aclose)) = &rule.anchor {
                let (anchors, _) = find_nkpi_sections(tokens, atag, aclose, lookup);
                if let Some(first) = anchors.first() {
                    if rule.insert_pos == InsertPos::BeforeTag {
                        first.open_idx
                    } else {
                        first.close_idx.map_or(first.operand_end, |c| c + 1)
                    }
                } else if rule.fallback_eof {
                    tokens.len()
                } else {
                    return Ok(false);
                }
            } else {
                tokens.len()
            }
        }
    };
    tokens.splice(insert_idx..insert_idx, new_tokens);
    Ok(true)
}

fn apply_nkpi_delete(
    rule: &DeleteRule,
    tokens: &mut Vec<NkpiTok>,
    lookup: &mut NkpiLookup<'_>,
) -> Result<bool, String> {
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (tag, close) in &rule.tags {
        let (sections, orphan) = find_nkpi_sections(tokens, tag, close, lookup);
        if orphan {
            return Err(format!("存在未配对的闭合标签 {close}"));
        }
        for sec in sections {
            if sec.close_idx.is_some() && !rule.allow_paired {
                return Err("成对区段请勾选“包含成对区段”或使用查找替换".into());
            }
            if !section_matches_condition(
                &tokens[sec.open_idx + 1..sec.operand_end],
                &rule.condition,
                lookup,
            ) {
                continue;
            }
            let end = sec.close_idx.map_or(sec.operand_end, |c| c + 1);
            ranges.push((sec.open_idx, end));
        }
    }
    if ranges.is_empty() {
        return Ok(false);
    }
    // Merge overlapping / nested deletion ranges.
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut()
            && s <= last.1
        {
            last.1 = last.1.max(e);
        } else {
            merged.push((s, e));
        }
    }
    for (s, e) in merged.into_iter().rev() {
        tokens.drain(s..e);
    }
    Ok(true)
}

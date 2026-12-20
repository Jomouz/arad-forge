// SPDX-License-Identifier: GPL-3.0-only
//! Classic PVF compatible decompiler and compiler (`ScriptFileCompiler.cs` exact port).

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;
use std::ops::Range;

use crate::core::archive::classic::stringview::StringView;
use crate::core::archive::classic::tables::StringTable;
use crate::core::archive::crypto::read_i32_le;
use crate::core::text::greed;

// Internal to edit matching. A grid and ordinary text can share a string ID.
const GREED_TOKEN: u8 = 0x87;
const TOKEN_WIDTH: usize = 5;
pub(crate) const UNRECOGNIZED_TOKEN: &str = "无法识别的 token: ";

/// Formats `f32` matching C# `DataHelper.FormatFloat`: appends `.0` if there is no `.` in output.
pub fn format_float(f: f32) -> String {
    if !f.is_finite() {
        return format!("{{4={}}}", f.to_bits() as i32);
    }
    let s = format!("{f}");
    if !s.contains('.') {
        format!("{s}.0")
    } else {
        s
    }
}

/// Compatible token-by-token decompiler (`ScriptFileCompiler.Decompile`).
/// Outputs `\n` line endings (converted to CRLF on `.txt` export).
pub fn decompile_compat(
    strtable: &StringTable,
    strview: &StringView,
    bytes: &[u8],
    len: usize,
    auto_convert_links: bool,
) -> String {
    let mut main = String::from("#PVF_File\n");
    let effective_len = len.min(bytes.len());
    if effective_len >= 2 {
        let mut index = 2usize;
        let mut next_is_grid = false;
        while index < effective_len {
            let is_grid = std::mem::take(&mut next_is_grid);
            if bytes[index] == 11 && index + 5 < effective_len && bytes[index + 1] == 7 {
                let data = read_i32_le(bytes, index + 2);
                let _ = writeln!(main, "{{11=`{}`}}", strtable.get(data));
                index += 6;
                continue;
            }
            if effective_len - index < TOKEN_WIDTH {
                break;
            }
            let ty = bytes[index];
            let data = read_i32_le(bytes, index + 1);
            match ty {
                5 => {
                    let section = strtable.get(data);
                    next_is_grid = greed::is_tag(&section);
                    let _ = writeln!(main, "\n{section}");
                }
                10 => {
                    let strlistnum = if index >= 4 {
                        read_i32_le(bytes, index - 4)
                    } else {
                        0
                    };
                    let strname = strtable.get(data);
                    let resolved = strview.get_str_text(strlistnum, &strname);
                    if auto_convert_links {
                        let _ = writeln!(main, "`{}`", resolved.replace("\\n", "\n"));
                    } else {
                        let _ = writeln!(main, "<{strlistnum}::{strname}`{resolved}`>");
                    }
                }
                7 => {
                    let text = if is_grid {
                        strtable.get_greed(data)
                    } else {
                        Cow::Owned(strtable.get(data))
                    };
                    let _ = writeln!(main, "`{text}`");
                }
                6 | 8 => {
                    let _ = writeln!(main, "{{{ty}=`{}`}}", strtable.get(data));
                }
                3 => {
                    let _ = write!(main, "{{{ty}={data}}}\t");
                }
                4 => {
                    let f = f32::from_bits(data as u32);
                    let _ = write!(main, "{}\t", format_float(f));
                }
                2 => {
                    let _ = write!(main, "{data}\t");
                }
                _ => {}
            }
            index += TOKEN_WIDTH;
        }
        append_script_tail(&mut main, &bytes[index..effective_len]);
    }
    main.push('\n');
    main
}

pub(super) fn append_script_tail(text: &mut String, tail: &[u8]) {
    if tail.is_empty() {
        return;
    }
    // The logical file size can include trailing bytes after the last complete token.
    text.push_str("\n{tail=");
    for byte in tail {
        let _ = write!(text, "{byte:02X}");
    }
    text.push_str("}\n");
}

/// Strips inline preview text from `<digits::name`preview`>` -> `<digits::name``>` without regex.
fn strip_string_link_previews(script_text: &str) -> Cow<'_, str> {
    if !script_text.contains("`>") {
        return Cow::Borrowed(script_text);
    }
    let bytes = script_text.as_bytes();
    let mut out = String::with_capacity(script_text.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let mut d = i + 1;
            if bytes.get(d) == Some(&b'-') {
                d += 1;
            }
            let digits = d;
            while d < bytes.len() && bytes[d].is_ascii_digit() {
                d += 1;
            }
            if d > digits && d + 2 <= bytes.len() && &bytes[d..d + 2] == b"::" {
                let name_start = d + 2;
                let mut tick1 = name_start;
                while tick1 < bytes.len()
                    && bytes[tick1] != b'`'
                    && bytes[tick1] != b'\n'
                    && bytes[tick1] != b'\r'
                {
                    tick1 += 1;
                }
                if tick1 > name_start && tick1 < bytes.len() && bytes[tick1] == b'`' {
                    let mut tick2 = tick1 + 1;
                    while tick2 + 1 < bytes.len() && bytes[tick2] != b'\n' && bytes[tick2] != b'\r'
                    {
                        if bytes[tick2] == b'`' && bytes[tick2 + 1] == b'>' {
                            break;
                        }
                        tick2 += 1;
                    }
                    if tick2 > tick1 + 1
                        && tick2 + 1 < bytes.len()
                        && bytes[tick2] == b'`'
                        && bytes[tick2 + 1] == b'>'
                    {
                        out.push_str(&script_text[last..=tick1]);
                        out.push_str("`>");
                        i = tick2 + 2;
                        last = i;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    if last == 0 {
        return Cow::Borrowed(script_text);
    }
    out.push_str(&script_text[last..]);
    Cow::Owned(out)
}

/// Compiles `#PVF_File` script text into classic `0xB0 0xD0` binary token stream.
/// Returns `Err(Vec<(line_1based, unrecognized_token)>)` if any token fails to compile.
pub fn compile(
    strtable: &mut StringTable,
    script_text: &str,
) -> Result<Vec<u8>, Vec<(usize, String)>> {
    compile_with_tail(strtable, script_text, None)
}

/// Applies an edit whose preview expands string links into literals.
pub(crate) fn compile_converted_edit(
    strtable: &mut StringTable,
    original: &[u8],
    script_text: &str,
) -> Result<Vec<u8>, Vec<(usize, String)>> {
    let end = scan_tokens(original, false, |_| {}).ok_or_else(unsupported_stream)?;
    compile_with_tail(strtable, script_text, Some(&original[end..]))
}

fn compile_with_tail(
    strtable: &mut StringTable,
    script_text: &str,
    expected_tail: Option<&[u8]>,
) -> Result<Vec<u8>, Vec<(usize, String)>> {
    let checkpoint = strtable.checkpoint();
    let result = compile_inner(strtable, script_text, None).and_then(|script| {
        if expected_tail.is_some_and(|expected| expected != script.tail()) {
            return Err(tail_edit());
        }
        Ok(script.bytes)
    });
    if result.is_err() {
        strtable.rollback(checkpoint);
    }
    result
}

fn token_ranges(bytes: &[u8], allow_grid_marker: bool) -> Option<Vec<Range<usize>>> {
    let mut ranges = Vec::new();
    scan_tokens(bytes, allow_grid_marker, |range| ranges.push(range))?;
    Some(ranges)
}

fn scan_tokens(
    bytes: &[u8],
    allow_grid_marker: bool,
    mut visit: impl FnMut(Range<usize>),
) -> Option<usize> {
    if !bytes.starts_with(&[0xb0, 0xd0]) {
        return None;
    }
    let mut cursor = 2;
    while bytes.len() - cursor >= TOKEN_WIDTH {
        let width = match bytes[cursor] {
            2..=10 => TOKEN_WIDTH,
            GREED_TOKEN if allow_grid_marker => TOKEN_WIDTH,
            11 if bytes.get(cursor + 1) == Some(&7) => 6,
            _ => return None,
        };
        let end = cursor + width;
        bytes.get(cursor..end)?;
        visit(cursor..end);
        cursor = end;
    }
    Some(cursor)
}

fn end_of_tokens(ranges: &[Range<usize>]) -> usize {
    ranges.last().map_or(2, |range| range.end)
}

fn greed_literals<'a>(
    bytes: &'a [u8],
    ranges: &'a [Range<usize>],
    table: &'a StringTable,
) -> impl Iterator<Item = i32> + Clone + 'a {
    let mut next_is_grid = false;
    ranges.iter().filter_map(move |range| {
        let token = &bytes[range.clone()];
        let is_grid = std::mem::take(&mut next_is_grid);
        match token[0] {
            5 => {
                next_is_grid = table
                    .get_str(read_i32_le(token, 1))
                    .is_some_and(greed::is_tag)
            }
            7 if is_grid => return Some(read_i32_le(token, 1)),
            _ => {}
        }
        None
    })
}

struct GreedEdit {
    by_display: HashMap<String, u32>,
    by_id: HashMap<i32, u32>,
    mixed: bool,
}

impl GreedEdit {
    fn from_original(bytes: &[u8], ranges: &[Range<usize>], table: &StringTable) -> Option<Self> {
        let ids = greed_literals(bytes, ranges, table);
        if !ids.clone().any(|id| table.uses_greed_symbols(id)) {
            return None;
        }
        let mut edit = Self {
            by_display: HashMap::new(),
            by_id: HashMap::new(),
            mixed: false,
        };
        for id in ids {
            if edit.by_id.contains_key(&id) {
                continue;
            }
            edit.mixed |= !table.uses_greed_symbols(id);
            let canonical = edit
                .by_display
                .entry(table.get_greed(id).into_owned())
                .or_insert(id as u32);
            edit.by_id.insert(id, *canonical);
        }
        Some(edit)
    }

    fn intern(&self, table: &mut StringTable, value: &str) -> Result<u32, String> {
        if let Some(&id) = self.by_display.get(value) {
            return Ok(id);
        }
        if self.mixed {
            return Err(greed::MIXED_GRIDS.into());
        }
        table.intern_greed(value)
    }
}

fn unsupported_edit() -> Vec<(usize, String)> {
    vec![(
        1,
        "当前预览不能完整还原原脚本，请关闭字符串链接展开或切换到兼容视图".into(),
    )]
}

fn unsupported_stream() -> Vec<(usize, String)> {
    vec![(
        1,
        "原脚本含无效的头部或无法识别的 token，无法安全回编".into(),
    )]
}

fn tail_edit() -> Vec<(usize, String)> {
    vec![(1, "脚本末尾的 {tail=…} 必须保留原有字节".into())]
}

struct Baseline {
    bytes: Vec<u8>,
    ranges: Vec<Range<usize>>,
}

fn preserve_mixed_grids(
    baseline: &mut Baseline,
    original: &[u8],
    stored_ranges: &[Range<usize>],
    updated: &mut [u8],
    ranges: &[Range<usize>],
) -> Result<(), Vec<(usize, String)>> {
    let changed = || vec![(1, greed::MIXED_GRIDS.into())];
    let mut original_tokens = baseline.ranges.iter().zip(stored_ranges);
    for range in ranges {
        if updated[range.start] != GREED_TOKEN {
            continue;
        }
        let (base, stored) = original_tokens
            .find(|(base, _)| baseline.bytes[base.start] == GREED_TOKEN)
            .ok_or_else(changed)?;
        if updated[range.clone()] != baseline.bytes[base.clone()] {
            return Err(changed());
        }
        // After checking the displayed values in order, distinguish identical
        // grids by their stored IDs before matching edits to surrounding tokens.
        let id = &original[stored.start + 1..stored.end];
        baseline.bytes[base.start + 1..base.end].copy_from_slice(id);
        updated[range.start + 1..range.end].copy_from_slice(id);
    }
    if original_tokens.any(|(base, _)| baseline.bytes[base.start] == GREED_TOKEN) {
        return Err(changed());
    }
    Ok(())
}

fn checked_baseline(
    table: &mut StringTable,
    original: &[u8],
    stored_ranges: &[Range<usize>],
    shown: &str,
    grids: Option<&GreedEdit>,
) -> Result<Baseline, Vec<(usize, String)>> {
    table.without_changes(|table| {
        let original_string_count = table.len();
        let compiled = compile_inner(table, shown, grids)?;
        if compiled.tail() != &original[end_of_tokens(stored_ranges)..] {
            return Err(tail_edit());
        }
        let base_ranges =
            token_ranges(compiled.tokens(), grids.is_some()).ok_or_else(unsupported_edit)?;
        if table.len() != original_string_count || stored_ranges.len() != base_ranges.len() {
            return Err(unsupported_edit());
        }
        let mut next_is_grid = false;
        for (base, stored) in base_ranges.iter().zip(stored_ranges) {
            let base = &compiled.bytes[base.clone()];
            let stored = &original[stored.clone()];
            let is_grid = std::mem::take(&mut next_is_grid);
            if stored[0] == 5 && grids.is_some() {
                next_is_grid = table
                    .get_str(read_i32_le(stored, 1))
                    .is_some_and(greed::is_tag);
            }
            if let Some(grids) = grids
                && is_grid
                && stored[0] == 7
            {
                let id = read_i32_le(stored, 1);
                if base[0] != GREED_TOKEN
                    || table.get_str(id).is_none()
                    || grids.by_id.get(&id) != Some(&(read_i32_le(base, 1) as u32))
                {
                    return Err(unsupported_edit());
                }
                continue;
            }
            if base == stored {
                continue;
            }
            let string_id = |token: &[u8]| read_i32_le(token, if token[0] == 11 { 2 } else { 1 });
            if base[0] != stored[0]
                || !matches!(base[0], 5..=8 | 10 | 11)
                || table.get_str(string_id(stored)).is_none()
                || table.get_str(string_id(base)) != table.get_str(string_id(stored))
            {
                return Err(unsupported_edit());
            }
        }
        Ok(Baseline {
            bytes: compiled.bytes,
            ranges: base_ranges,
        })
    })
}

/// Checks that the compatible preview represents every token with its original
/// string ID and grid alphabet available for matching.
pub fn verify_compat_roundtrip(
    table: &mut StringTable,
    original: &[u8],
    preview: &str,
) -> Result<(), Vec<(usize, String)>> {
    let ranges = token_ranges(original, false).ok_or_else(unsupported_stream)?;
    let grids = GreedEdit::from_original(original, &ranges, table);
    checked_baseline(table, original, &ranges, preview, grids.as_ref()).map(|_| ())
}

/// Compiles an edit only when its original text can represent the entire stored stream.
/// Reuses original string IDs when multiple IDs display the same string.
pub(crate) fn compile_edit(
    strtable: &mut StringTable,
    original: &[u8],
    shown: &str,
    edited: &str,
) -> Result<Vec<u8>, Vec<(usize, String)>> {
    if shown == edited {
        return Ok(original.to_vec());
    }
    let ambiguous = || {
        vec![(
            1,
            "编辑跨越了多个显示相同的字符串索引，无法安全匹配原 token".into(),
        )]
    };
    let stored_ranges = token_ranges(original, false).ok_or_else(unsupported_stream)?;
    let original_tail = &original[end_of_tokens(&stored_ranges)..];
    let grids = GreedEdit::from_original(original, &stored_ranges, strtable);
    let mut baseline = checked_baseline(strtable, original, &stored_ranges, shown, grids.as_ref())?;
    let checkpoint = strtable.checkpoint();
    let result = (|| {
        let compiled = compile_inner(strtable, edited, grids.as_ref())?;
        if compiled.tail() != original_tail {
            return Err(tail_edit());
        }
        let ranges =
            token_ranges(compiled.tokens(), grids.is_some()).ok_or_else(unsupported_edit)?;
        let mut updated = compiled.bytes;
        if grids.as_ref().is_some_and(|edit| edit.mixed) {
            preserve_mixed_grids(
                &mut baseline,
                original,
                &stored_ranges,
                &mut updated,
                &ranges,
            )?;
        }
        let pairs: Vec<_> = baseline
            .ranges
            .iter()
            .zip(&stored_ranges)
            .map(|(base, stored)| (&baseline.bytes[base.clone()], &original[stored.clone()]))
            .collect();
        let prefix = ranges
            .iter()
            .zip(&pairs)
            .take_while(|(range, (base, _))| &updated[(*range).clone()] == *base)
            .count();
        let matching_suffix = ranges
            .iter()
            .rev()
            .zip(pairs.iter().rev())
            .take_while(|(range, (base, _))| &updated[(*range).clone()] == *base)
            .count();
        // If both ends claim the same token after an insertion/deletion, choosing a
        // side can change which of two visually identical string IDs survives.
        if ranges.len() != pairs.len() {
            let shared = ranges.len().min(pairs.len());
            let overlap = (shared - matching_suffix)..prefix;
            for index in overlap {
                let suffix_index = index + pairs.len().saturating_sub(ranges.len());
                if ranges.len() < pairs.len() {
                    if pairs[index].1 != pairs[suffix_index].1 {
                        return Err(ambiguous());
                    }
                } else {
                    let (base, stored) = pairs[index];
                    if base != stored && (base[0] != GREED_TOKEN || base[1..] != stored[1..]) {
                        return Err(ambiguous());
                    }
                }
            }
        }
        let suffix = matching_suffix.min(ranges.len().min(pairs.len()) - prefix);
        let (head, rest) = ranges.split_at(prefix);
        let (middle, tail) = rest.split_at(rest.len() - suffix);
        let mut restore = |range: &Range<usize>, base: &[u8], stored: &[u8]| {
            if &updated[range.clone()] == base {
                updated[range.clone()].copy_from_slice(stored);
            }
        };
        for (range, &(base, stored)) in head.iter().zip(&pairs) {
            restore(range, base, stored);
        }
        for (range, &(base, stored)) in tail.iter().rev().zip(pairs.iter().rev()) {
            restore(range, base, stored);
        }
        let original_middle = &pairs[prefix..pairs.len() - suffix];
        let mut by_token = HashMap::new();
        for &(base, stored) in original_middle {
            by_token
                .entry(base)
                .and_modify(|previous| {
                    if *previous != Some(stored) {
                        *previous = None;
                    }
                })
                .or_insert(Some(stored));
        }
        for (index, range) in middle.iter().enumerate() {
            let token = &updated[range.clone()];
            let same_position = original_middle
                .get(index)
                .filter(|(base, _)| original_middle.len() == middle.len() && *base == token);
            if let Some(&(_, stored)) = same_position {
                updated[range.clone()].copy_from_slice(stored);
            } else if let Some(stored) = by_token.get(token) {
                updated[range.clone()].copy_from_slice(stored.ok_or_else(ambiguous)?);
            }
        }
        if grids.is_some() {
            for range in ranges {
                if updated[range.start] == GREED_TOKEN {
                    updated[range.start] = 7;
                }
            }
        }
        Ok(updated)
    })();
    if result.is_err() {
        strtable.rollback(checkpoint);
    }
    result
}

struct CompiledScript {
    bytes: Vec<u8>,
    tail_start: usize,
}

impl CompiledScript {
    fn tokens(&self) -> &[u8] {
        &self.bytes[..self.tail_start]
    }

    fn tail(&self) -> &[u8] {
        &self.bytes[self.tail_start..]
    }
}

fn compile_inner(
    strtable: &mut StringTable,
    script_text: &str,
    grids: Option<&GreedEdit>,
) -> Result<CompiledScript, Vec<(usize, String)>> {
    let cleaned = strip_string_link_previews(script_text);
    let mut out = Vec::with_capacity(script_text.len());
    out.extend_from_slice(&[0xB0, 0xD0]);
    let mut errors = Vec::new();
    let mut literal = String::new();
    let mut literal_start = 0;
    let mut next_grid = None;
    let mut tail_start = None;

    for (index, (line, ending)) in script_lines(&cleaned).enumerate() {
        let line_no = index + 1;
        if tail_start.is_some() {
            if !line.trim().is_empty() {
                errors.push((line_no, "{tail=…} 必须是脚本最后一行".into()));
            }
            continue;
        }
        if literal.is_empty()
            && let Some(hex) = line.strip_prefix("{tail=")
        {
            let tail = hex.strip_suffix('}').and_then(parse_tail);
            if let Some(bytes) = tail {
                tail_start = Some(out.len());
                out.extend(bytes);
            } else {
                errors.push((line_no, "{tail=…} 需要 1 至 4 字节的十六进制数据".into()));
            }
            continue;
        }
        if literal.is_empty()
            && (line.eq_ignore_ascii_case("#PVF_File")
                || line.eq_ignore_ascii_case("#PVF_File_Add"))
        {
            continue;
        }

        for (field_index, item) in line.split('\t').enumerate() {
            let token = if literal.is_empty() {
                if item.trim().is_empty() {
                    continue;
                }
                if starts_multiline_literal(item) {
                    literal_start = line_no;
                    literal.push_str(item);
                    continue;
                }
                item
            } else {
                if field_index > 0 {
                    literal.push('\t');
                }
                literal.push_str(item);
                if !item.contains('`') {
                    continue;
                }
                &literal
            };

            let offset = out.len();
            if let Err(message) = compile_item(strtable, token, &mut out, next_grid.take()) {
                errors.push((
                    if literal.is_empty() {
                        line_no
                    } else {
                        literal_start
                    },
                    message,
                ));
            } else if out[offset] == 5
                && grids.is_some()
                && strtable
                    .get_str(read_i32_le(&out, offset + 1))
                    .is_some_and(greed::is_tag)
            {
                next_grid = grids;
            }
            literal.clear();
        }

        if !literal.is_empty() {
            literal.push_str(ending);
        }
    }
    if !literal.is_empty() {
        errors.push((literal_start, "字符串缺少闭合反引号".into()));
    }
    if errors.is_empty() {
        Ok(CompiledScript {
            tail_start: tail_start.unwrap_or(out.len()),
            bytes: out,
        })
    } else {
        Err(errors)
    }
}

fn parse_tail(hex: &str) -> Option<Vec<u8>> {
    if hex.is_empty() || hex.len() >= 2 * TOKEN_WIDTH || !hex.len().is_multiple_of(2) {
        return None;
    }
    hex.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[hi, lo]| {
            let hi = (hi as char).to_digit(16)?;
            let lo = (lo as char).to_digit(16)?;
            Some((hi * 16 + lo) as u8)
        })
        .collect()
}

fn script_lines(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut parts = text.split_inclusive(['\r', '\n']).peekable();
    std::iter::from_fn(move || {
        let part = parts.next()?;
        if let Some(line) = part.strip_suffix('\r') {
            let ending = if parts.next_if_eq(&"\n").is_some() {
                "\r\n"
            } else {
                "\r"
            };
            Some((line, ending))
        } else if let Some(line) = part.strip_suffix('\n') {
            Some((line, "\n"))
        } else {
            Some((part, ""))
        }
    })
}

fn starts_multiline_literal(field: &str) -> bool {
    let value = if let Some(explicit) = field.strip_prefix('{') {
        explicit.split_once('=').map_or(field, |(_, value)| value)
    } else {
        field
    };
    value
        .strip_prefix('`')
        .is_some_and(|rest| !rest.contains('`'))
}

fn quoted(value: &str) -> Option<&str> {
    value
        .strip_prefix('`')
        .and_then(|v| v.strip_suffix('`'))
        .filter(|v| !v.contains('`'))
}

fn compile_item(
    strtable: &mut StringTable,
    item: &str,
    out: &mut Vec<u8>,
    grid: Option<&GreedEdit>,
) -> Result<(), String> {
    let invalid = || format!("{UNRECOGNIZED_TOKEN}{item}");
    let intern_literal = |table: &mut StringTable, value: &str| match grid {
        Some(edit) => edit.intern(table, value),
        None => table.intern(value),
    };
    let (ty, data) = if item.starts_with('[') && item.ends_with(']') {
        (5, strtable.intern(item)?)
    } else if let Some(inner) = quoted(item) {
        (7, intern_literal(strtable, inner)?)
    } else if let Some(link) = item
        .strip_prefix('<')
        .and_then(|item| item.strip_suffix("``>"))
    {
        let (table, key) = link.split_once("::").ok_or_else(invalid)?;
        let table = table.parse::<i32>().map_err(|_| invalid())?;
        if key.is_empty() || key.contains('`') {
            return Err(invalid());
        }
        let id = strtable.intern(key)?;
        out.push(9);
        out.extend_from_slice(&table.to_le_bytes());
        (10, id)
    } else if let Some(explicit) = item
        .strip_prefix('{')
        .and_then(|item| item.strip_suffix('}'))
    {
        let (ty, value) = explicit.split_once('=').ok_or_else(invalid)?;
        let ty = ty.parse::<u8>().map_err(|_| invalid())?;
        let data = match ty {
            2..=4 => {
                let value = quoted(value).unwrap_or(value);
                value.parse::<i32>().map_err(|_| invalid())? as u32
            }
            7 => intern_literal(strtable, quoted(value).ok_or_else(invalid)?)?,
            5 | 6 | 8 | 11 => strtable.intern(quoted(value).ok_or_else(invalid)?)?,
            _ => return Err(invalid()),
        };
        (ty, data)
    } else if let Ok(value) = item.trim().parse::<i32>() {
        (2, value as u32)
    } else if item.contains(['.', 'e', 'E']) {
        let value = item.trim().parse::<f32>().map_err(|_| invalid())?;
        if !value.is_finite() {
            return Err(invalid());
        }
        (4, value.to_bits())
    } else {
        return Err(invalid());
    };
    out.push(if ty == 7 && grid.is_some() {
        GREED_TOKEN
    } else {
        ty
    });
    if ty == 11 {
        out.push(7);
    }
    out.extend_from_slice(&data.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::TextEncoding;

    #[test]
    fn compatible_edit_preserves_short_script_tails() {
        let mut table = StringTable::new(TextEncoding::UTF8);
        let strview = StringView::new();
        for tail in [&[0x5b, 0x76][..], &[7, 1, 2, 3]] {
            let mut original = vec![0xb0, 0xd0, 2, 4, 0, 0, 0];
            original.extend_from_slice(tail);
            let preview = decompile_compat(&table, &strview, &original, original.len(), false);
            verify_compat_roundtrip(&mut table, &original, &preview).unwrap();
            assert_eq!(compile(&mut table, &preview).unwrap(), original);

            let edited = preview.replacen("4\t", "5\t", 1);
            let updated = compile_edit(&mut table, &original, &preview, &edited).unwrap();
            let mut expected = original.clone();
            expected[3] = 5;
            assert_eq!(updated, expected);

            let removed_tail = preview.split("{tail=").next().unwrap();
            assert!(compile_edit(&mut table, &original, &preview, removed_tail).is_err());
            assert!(compile(&mut table, &format!("{preview}6\n")).is_err());
        }
        assert!(compile(&mut table, "{tail=0011223344}").is_err());
        assert!(compile(&mut table, "{tail=7G}").is_err());
        let unknown = [0xb0, 0xd0, 0x31, 1, 2, 3, 4];
        let preview = decompile_compat(&table, &strview, &unknown, unknown.len(), false);
        assert!(verify_compat_roundtrip(&mut table, &unknown, &preview).is_err());
    }

    #[test]
    fn edit_preserves_duplicate_ids_and_rejects_indistinguishable_deletion() {
        let mut table = StringTable::new(TextEncoding::UTF8);
        table.add("same");
        table.add("same");
        let original = [0xb0, 0xd0, 7, 0, 0, 0, 0, 7, 1, 0, 0, 0, 2, 4, 0, 0, 0];
        let shown = "`same`\n`same`\n4";
        let updated = compile_edit(&mut table, &original, shown, "`same`\n`same`\n5").unwrap();
        assert_eq!(&updated[..13], &original[..13]);
        assert_eq!(updated[13], 5);
        assert!(compile_edit(&mut table, &original, shown, "`same`\n4").is_err());
        assert!(compile_edit(&mut table, &original, shown, "`same`\n`same`\n`same`\n4").is_err());
        assert_eq!(table.len(), 2);

        let missing = [0xb0, 0xd0, 7, 2, 0, 0, 0];
        assert!(verify_compat_roundtrip(&mut table, &missing, "\x60missing\x60").is_err());
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn inserting_a_grid_keeps_shifted_ids_and_the_legacy_alphabet() {
        let mut table = StringTable::new(TextEncoding::KR);
        let section = table.add("[greed]") as u32;
        let first = table.intern_greed("AA").unwrap();
        let last = table.intern_greed("BB").unwrap();
        let mut original = vec![0xb0, 0xd0];
        for (ty, id) in [(5, section), (7, first), (5, section), (7, last)] {
            original.push(ty);
            original.extend(id.to_le_bytes());
        }
        let shown = "[greed]\n{7=\x60AA\x60}\n[greed]\n\x60BB\x60";
        let edited = "[greed]\n\x60CC\x60\n[greed]\n{7=\x60AA\x60}\n[greed]\n\x60BB\x60";
        let updated = compile_edit(&mut table, &original, shown, edited).unwrap();
        assert_eq!(&updated[12..], &original[2..]);
        let new_id = read_i32_le(&updated, 8);
        assert_eq!(table.get_greed(new_id), "CC");
        assert!(table.uses_greed_symbols(new_id));

        let duplicate = "[greed]\n\x60AA\x60\n[greed]\n\x60AA\x60\n[greed]\n\x60BB\x60";
        let repeated = compile_edit(&mut table, &original, shown, duplicate).unwrap();
        assert_eq!(&repeated[2..12], &original[2..12]);
        assert_eq!(&repeated[12..], &original[2..]);

        let snapshot = table.create_string_table();
        let invalid = edited.replace("BB", "BD");
        assert!(compile_edit(&mut table, &original, shown, &invalid).is_err());
        assert_eq!(table.create_string_table(), snapshot);
    }

    #[test]
    fn mixed_grids_keep_distinct_ids_when_other_tokens_change() {
        let mut table = StringTable::new(TextEncoding::KR);
        let section = table.add("[greed]") as u32;
        let legacy = table.intern_greed("AA").unwrap();
        let ascii = table.add("AA") as u32;
        let mut original = vec![0xb0, 0xd0];
        for (ty, id) in [(5, section), (7, legacy), (5, section), (7, ascii)] {
            original.push(ty);
            original.extend(id.to_le_bytes());
        }
        let shown = "[greed]\n\x60AA\x60\n[greed]\n\x60AA\x60";
        let edited = format!("1\n{shown}\n2");
        let updated = compile_edit(&mut table, &original, shown, &edited).unwrap();
        assert_eq!(&updated[7..27], &original[2..]);
    }

    #[test]
    fn explicit_string_tokens_accept_tabs_and_multiple_lines() {
        let mut table = StringTable::new(TextEncoding::UTF8);
        let text = "#PVF_File\r{6=`first\tsecond\r\nthird\rfourth`}\t{11=`with\ta tab`}\r2";
        let bytes = compile(&mut table, text).unwrap();
        assert_eq!(table.get_str(0), Some("first\tsecond\r\nthird\rfourth"));
        assert_eq!(table.get_str(1), Some("with\ta tab"));
        assert_eq!(
            bytes,
            [0xb0, 0xd0, 6, 0, 0, 0, 0, 11, 7, 1, 0, 0, 0, 2, 2, 0, 0, 0]
        );
    }
}

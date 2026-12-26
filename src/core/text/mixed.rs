// SPDX-License-Identifier: GPL-3.0-only
//! Segment-level lossless mixed-encoding text codec for Classic PVF and Legacy plain-text files.
//!
//! Handles archives where base text and `//` comments use different CJK codepages
//! (e.g. JPS2 Shift-JIS + CP949 comments, S2 GBK + CP949 comments, US60 CP949 + `@GBK936@` GBK),
//! and preserves undecodable bytes via PUA escape placeholders (`U+F700..=U+F7FF`).

use std::borrow::Cow;
use std::cell::OnceCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::OnceLock;

use rayon::prelude::*;

use crate::core::text::detect::{
    is_common_hangul, is_kr_symbol_pair, score_decoded_slice, score_slice_for_encoding,
    starts_dbcs_pair,
};
use crate::core::text::encoding::TextEncoding;

use super::str_profile::{
    StrFileProfile, decode_exact_gbk, detect_str_file_profile, has_question_run,
};

pub const GBK_MARKER: &[u8] = b"@GBK936@";
pub const GBK_MARKER_STR: &str = "@GBK936@";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextCodec {
    pub base: TextEncoding,
    pub comment: TextEncoding,
}

#[derive(Clone, Debug)]
pub struct DecodedText {
    pub text: String,
    /// Distinct non-ASCII encodings used, in first-use order.
    pub encodings_used: Vec<TextEncoding>,
    /// Number of bytes preserved via `U+F700..=U+F7FF` escape placeholders.
    pub escaped_bytes: usize,
    /// True iff `encode_text_file(path, &text, codec, bytes) == Ok(bytes)`.
    pub roundtrip_ok: bool,
    /// Some identical displayed text has distinct original byte representations.
    pub has_ambiguous_bytes: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SegKind {
    Code,
    Literal,
    Comment,
    GbkTail,
}

type OriginalSegments<'a> = HashMap<SegKind, HashMap<String, Option<&'a [u8]>>>;

fn non_ascii_span(text: &str) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let first = bytes.iter().position(|byte| !byte.is_ascii())?;
    let last = bytes.iter().rposition(|byte| !byte.is_ascii()).unwrap();
    Some(first..last + 1)
}

enum PathHint<'a> {
    Script {
        encoding: Option<TextEncoding>,
        korean_comments: Option<Box<KoreanComments<'a>>>,
    },
    StringTable(StrFileProfile),
}

impl PathHint<'_> {
    fn encoding(&self) -> Option<TextEncoding> {
        match self {
            Self::Script { encoding, .. } => *encoding,
            Self::StringTable(profile) => Some(profile.encoding),
        }
    }

    fn prefers_gbk_comment(&self, comment: &str) -> bool {
        matches!(self, Self::StringTable(profile) if profile.localized_gbk)
            && is_placeholder_comment(comment)
    }
}

fn is_placeholder_comment(comment: &str) -> bool {
    has_question_run(comment.as_bytes())
        && !comment
            .chars()
            .any(|ch| !ch.is_ascii() && ch.is_alphanumeric())
}

fn unmixed_text<'a>(path: &str, bytes: &'a [u8]) -> Option<Cow<'a, str>> {
    if bytes.is_ascii() {
        return Some(Cow::Borrowed(std::str::from_utf8(bytes).expect("ASCII")));
    }
    if let Some((text, _, _)) = bom_utf16(bytes) {
        return Some(text);
    }
    whole_file_utf8(path, bytes).map(Cow::Borrowed)
}

/// Fast mixed-encoding decode for batch tag/comment harvesting (skips roundtrip check & metadata).
pub fn decode_text_fast(path_lower: &str, bytes: &[u8], codec: TextCodec) -> String {
    if let Some(text) = unmixed_text(path_lower, bytes) {
        return text.into_owned();
    }
    let grids = super::greed::normalize_plain(path_lower, bytes);
    let bytes = grids.as_ref().map_or(bytes, |grids| &grids.bytes);
    decode_mixed_text(
        bytes,
        &effective_path_hint(path_lower, bytes, codec.base),
        codec,
    )
}

/// Parse complete lines on the decoding workers, with one whole-file encoding
/// decision. Only opt into nested Rayon work outside lazy initialization locks.
pub(crate) fn map_str_chunks<T: Send>(
    path: &str,
    bytes: &[u8],
    codec: TextCodec,
    parse: impl Fn(&str, bool) -> T + Sync,
) -> Option<Vec<T>> {
    if !use_str_chunks(path, bytes) {
        return None;
    }
    let text = unmixed_text(path, bytes);
    let hint = text
        .is_none()
        .then(|| effective_path_hint(path, bytes, codec.base));
    let source = text.as_ref().map_or(bytes, |text| text.as_bytes());
    Some(
        str_chunks(source)
            .into_par_iter()
            .enumerate()
            .map(|(i, chunk)| match &hint {
                Some(hint) => parse(&decode_mixed_text(chunk, hint, codec), i == 0),
                None => parse(
                    std::str::from_utf8(chunk).expect("complete UTF-8 lines"),
                    i == 0,
                ),
            })
            .collect(),
    )
}

/// Decodes complete lines within a prefix using the same file context as the editor.
pub(crate) fn decode_text_prefix<'a>(
    path: &str,
    bytes: &'a [u8],
    codec: TextCodec,
    limit: usize,
) -> Cow<'a, str> {
    fn complete_lines(bytes: &[u8], limit: usize) -> &[u8] {
        if bytes.len() <= limit {
            return bytes;
        }
        let end = bytes[..limit]
            .iter()
            .rposition(|&b| matches!(b, b'\r' | b'\n'))
            .map_or(0, |pos| pos + 1);
        &bytes[..end]
    }

    if let Some(encoding) = utf16_bom_encoding(bytes) {
        let body = &bytes[2..];
        if bytes.len() <= limit {
            return encoding.decode_without_bom_handling(body).0;
        }
        let (lf, cr) = if encoding == encoding_rs::UTF_16BE {
            (u16::to_be_bytes(10), u16::to_be_bytes(13))
        } else {
            (u16::to_le_bytes(10), u16::to_le_bytes(13))
        };
        let end = body[..limit.saturating_sub(2)]
            .as_chunks::<2>()
            .0
            .iter()
            .rposition(|&unit| unit == lf || unit == cr)
            .map_or(0, |pos| (pos + 1) * 2);
        return encoding.decode_without_bom_handling(&body[..end]).0;
    }
    let prefix = complete_lines(bytes, limit);
    if prefix.is_ascii() || whole_file_utf8(path, bytes).is_some() {
        return Cow::Borrowed(std::str::from_utf8(prefix).unwrap());
    }
    // Legacy grid conversion is length preserving. Keep an editor-consistent
    // view of complete lines even if a grid literal spans the prefix boundary.
    let grids = super::greed::normalize_plain(path, bytes);
    let bytes = grids.as_ref().map_or(bytes, |grids| &grids.bytes);
    Cow::Owned(decode_mixed_text(
        &bytes[..prefix.len()],
        &effective_path_hint(path, bytes, codec.base),
        codec,
    ))
}

fn decode_mixed_text(bytes: &[u8], hint: &PathHint<'_>, codec: TextCodec) -> String {
    decode_mixed_chunk(bytes, hint, codec).0
}

/// Only a plain ASCII key is neutral to both the lexer and encoding scores.
/// Controls affect plausibility; delimiters can put the value in a different segment.
fn plain_str_value(line: &[u8]) -> Option<(&str, &[u8])> {
    let gt = line.iter().position(|&b| b == b'>')?;
    let key = &line[..gt];
    if !super::str_profile::is_str_key_bytes(key)
        || !key
            .iter()
            .all(|&b| b.is_ascii_graphic() && !matches!(b, b'`' | b'/' | b'@'))
    {
        return None;
    }
    let (prefix, value) = line.split_at(gt + 1);
    Some((std::str::from_utf8(prefix).ok()?, value))
}

fn decode_mixed_chunk(
    bytes: &[u8],
    hint: &PathHint<'_>,
    codec: TextCodec,
) -> (String, Vec<TextEncoding>, usize) {
    let mut out = String::with_capacity(bytes.len());
    let mut used = Vec::new();
    let mut escaped = 0;
    // Repeated values often have distinct keys. Keep only offsets into our own
    // output, never decoded copies or references across files/encoding profiles.
    let mut values: HashMap<&[u8], (Range<usize>, usize)> = HashMap::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let (line, eol, next_pos) = split_next_line_bytes(bytes, pos);
        pos = next_pos;
        if matches!(hint, PathHint::StringTable(_))
            && !line.is_ascii()
            && let Some((prefix, value)) = plain_str_value(line)
        {
            out.push_str(prefix);
            // Serial callers can supply an entire file rather than a 64 KiB chunk.
            if values.len() == 1024 {
                values.clear();
            }
            match values.entry(value) {
                Entry::Occupied(entry) => {
                    // All encodings on this line were recorded at its first use.
                    let (range, count) = entry.get();
                    out.extend_from_within(range.clone());
                    escaped += count;
                }
                Entry::Vacant(entry) => {
                    let start = out.len();
                    let before = escaped;
                    out.push_str(&decode_line_bytes(
                        value,
                        hint,
                        codec,
                        &mut used,
                        &mut escaped,
                    ));
                    entry.insert((start..out.len(), escaped - before));
                }
            }
        } else {
            out.push_str(&decode_line_bytes(
                line,
                hint,
                codec,
                &mut used,
                &mut escaped,
            ));
        }
        for &b in eol {
            out.push(b as char);
        }
    }
    (out, used, escaped)
}

fn use_str_chunks(path: &str, bytes: &[u8]) -> bool {
    path.ends_with(".str") && bytes.len() >= 256 * 1024
}

fn str_chunks(mut bytes: &[u8]) -> Vec<&[u8]> {
    const CHUNK_BYTES: usize = 64 * 1024;
    let mut chunks = Vec::with_capacity(bytes.len().div_ceil(CHUNK_BYTES));
    while bytes.len() > CHUNK_BYTES {
        let Some(offset) = bytes[CHUNK_BYTES..]
            .iter()
            .position(|&byte| matches!(byte, b'\r' | b'\n'))
        else {
            break;
        };
        let end = CHUNK_BYTES + offset + 1;
        let end = end + usize::from(bytes[end - 1] == b'\r' && bytes.get(end) == Some(&b'\n'));
        let (chunk, remaining) = bytes.split_at(end);
        chunks.push(chunk);
        bytes = remaining;
    }
    if !bytes.is_empty() {
        chunks.push(bytes);
    }
    chunks
}

fn decode_large_str(
    bytes: &[u8],
    hint: &PathHint<'_>,
    codec: TextCodec,
    active: impl Fn() -> bool + Sync,
) -> Option<DecodedText> {
    let chunks = str_chunks(bytes);
    let decoded: Vec<_> = chunks
        .par_iter()
        .map(|chunk| active().then(|| decode_mixed_chunk(chunk, hint, codec)))
        .collect::<Option<Vec<_>>>()?;
    let mut seen = HashMap::new();
    let mut ambiguous = false;
    let mut used = Vec::new();
    let mut escaped = 0;
    let mut text = String::with_capacity(decoded.iter().map(|part| part.0.len()).sum());
    for (raw, (part, encodings, count)) in chunks.iter().zip(&decoded) {
        active().then_some(())?;
        if !ambiguous {
            // Decoding preserves CR/LF byte for byte. Borrow each line from the
            // chunk instead of allocating a second copy for the ambiguity check.
            let mut pos = 0;
            ambiguous = text_lines(part).any(|(line, eol)| {
                let (bytes, ending, next) = split_next_line_bytes(raw, pos);
                debug_assert_eq!(ending, eol);
                pos = next;
                match seen.entry(line) {
                    Entry::Vacant(entry) => {
                        entry.insert(bytes);
                        false
                    }
                    Entry::Occupied(entry) => *entry.get() != bytes,
                }
            });
            debug_assert!(ambiguous || pos == raw.len());
        }
        for &encoding in encodings {
            record_encoding(&mut used, encoding);
        }
        escaped += count;
        text.push_str(part);
    }
    Some(DecodedText {
        text,
        encodings_used: used,
        escaped_bytes: escaped,
        roundtrip_ok: true,
        has_ambiguous_bytes: ambiguous || escaped > 0 && contains_raw_pua_utf8(bytes),
    })
}

/// Decodes a plain-text file segment-by-segment with automatic per-segment CJK encoding selection
/// and byte-exact round-trip tracking (single pass).
pub fn decode_text_file(path_lower: &str, bytes: &[u8], codec: TextCodec) -> DecodedText {
    decode_text_file_while(path_lower, bytes, codec, || true).expect("unconditional decode")
}

/// A superseded preview must not publish partial text or ambiguity metadata.
pub(crate) fn decode_text_file_while(
    path_lower: &str,
    bytes: &[u8],
    codec: TextCodec,
    active: impl Fn() -> bool + Sync,
) -> Option<DecodedText> {
    active().then_some(())?;
    // ASCII cannot contain mixed-encoding aliases. Avoid hashing every line
    // and holding a large temporary map for ordinary lookup tables.
    if bytes.is_ascii() {
        return Some(DecodedText {
            text: std::str::from_utf8(bytes).expect("ASCII").to_owned(),
            encodings_used: Vec::new(),
            escaped_bytes: 0,
            roundtrip_ok: true,
            has_ambiguous_bytes: false,
        });
    }
    if let Some((text, _, invalid)) = bom_utf16(bytes) {
        return Some(DecodedText {
            text: text.into_owned(),
            encodings_used: vec![TextEncoding::Unicode],
            escaped_bytes: 0,
            roundtrip_ok: !invalid,
            has_ambiguous_bytes: false,
        });
    }
    if let Some(text) = whole_file_utf8(path_lower, bytes) {
        return Some(DecodedText {
            text: text.to_owned(),
            encodings_used: vec![TextEncoding::UTF8],
            escaped_bytes: 0,
            roundtrip_ok: true,
            has_ambiguous_bytes: false,
        });
    }

    if let Some(grids) = super::greed::normalize_plain(path_lower, bytes) {
        let hint = &effective_path_hint(path_lower, &grids.bytes, codec.base);
        return Some(decode_mixed_serial(&grids.bytes, hint, codec));
    }
    let hint = &effective_path_hint(path_lower, bytes, codec.base);
    if use_str_chunks(path_lower, bytes) {
        return decode_large_str(bytes, hint, codec, active);
    }
    Some(decode_mixed_serial(bytes, hint, codec))
}

fn decode_mixed_serial(bytes: &[u8], hint: &PathHint<'_>, codec: TextCodec) -> DecodedText {
    let mut out = String::with_capacity(bytes.len());
    let mut encodings_used: Vec<TextEncoding> = Vec::new();
    let mut escaped_bytes = 0usize;
    let mut seen_lines = HashMap::new();
    let mut has_ambiguous_bytes = false;

    let mut pos = 0usize;
    while pos < bytes.len() {
        let (line, eol, next_pos) = split_next_line_bytes(bytes, pos);
        pos = next_pos;

        let line_text =
            decode_line_bytes(line, hint, codec, &mut encodings_used, &mut escaped_bytes);
        out.push_str(&line_text);
        if !has_ambiguous_bytes {
            match seen_lines.entry(line_text) {
                Entry::Vacant(entry) => {
                    entry.insert(line);
                }
                Entry::Occupied(entry) if *entry.get() != line => has_ambiguous_bytes = true,
                _ => {}
            }
        }
        for &b in eol {
            out.push(b as char);
        }
    }

    DecodedText {
        text: out,
        encodings_used,
        escaped_bytes,
        roundtrip_ok: true,
        has_ambiguous_bytes: has_ambiguous_bytes
            || escaped_bytes > 0 && contains_raw_pua_utf8(bytes),
    }
}
/// Encodes edited `text` back to bytes using a line-level original-bytes cache for untouched lines
/// and segment-level CJK encoding for edited/new lines.
pub fn encode_text_file(
    path_lower: &str,
    text: &str,
    codec: TextCodec,
    original: &[u8],
) -> Result<Vec<u8>, String> {
    if let Some((_, big_endian, invalid)) = bom_utf16(original) {
        if invalid {
            return Err("原文包含无效的 UTF-16 字节".into());
        }
        let mut out = original[..2].to_vec();
        for unit in text.encode_utf16() {
            out.extend_from_slice(&if big_endian {
                unit.to_be_bytes()
            } else {
                unit.to_le_bytes()
            });
        }
        return Ok(out);
    }
    if whole_file_utf8(path_lower, original).is_some()
        || codec.base == TextEncoding::UTF8 && original.is_ascii()
    {
        let bytes = text.as_bytes();
        if original.starts_with(&[0xef, 0xbb, 0xbf]) && !bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
            return Err("编辑移除了原文件的 UTF-8 BOM".into());
        }
        if whole_file_utf8(path_lower, bytes).is_none() && !bytes.is_ascii() {
            return Err("编辑后的 UTF-8 与文件内的编码标记冲突".into());
        }
        return Ok(bytes.to_vec());
    }

    if original.is_ascii() && text.is_ascii() {
        return Ok(text.as_bytes().to_vec());
    }

    if let Some(grids) = super::greed::normalize_plain(path_lower, original) {
        let mut bytes = encode_mixed_text(path_lower, text, codec, &grids.bytes)?;
        grids.restore(&mut bytes)?;
        return Ok(bytes);
    }
    encode_mixed_text(path_lower, text, codec, original)
}

fn encode_mixed_text(
    path_lower: &str,
    text: &str,
    codec: TextCodec,
    original: &[u8],
) -> Result<Vec<u8>, String> {
    let hint = &effective_path_hint(path_lower, original, codec.base);
    let mut originals = Vec::new();
    let mut original_lines = HashMap::new();
    let segment_cache = OnceCell::new();
    let mut used = Vec::new();
    let mut escaped = 0;
    let mut start = 0;
    while start < original.len() {
        let (raw, eol, end) = split_next_line_bytes(original, start);
        start = end;
        let decoded = decode_line_bytes(raw, hint, codec, &mut used, &mut escaped);
        originals.push(OriginalLine {
            text: decoded,
            raw,
            eol,
        });
    }
    let edited = text_lines(text).collect::<Vec<_>>();
    if originals.len() == edited.len()
        && originals
            .iter()
            .zip(&edited)
            .all(|(old, &(text, eol))| old.text == text && old.eol == eol)
    {
        return Ok(original.to_vec());
    }
    for line in &originals {
        cache_bytes(&mut original_lines, line.text.as_ref(), line.raw);
    }
    // Index other segments only if a changed line needs to recover bytes from elsewhere.
    let original_segments = || {
        segment_cache.get_or_init(|| {
            let mut cache = OriginalSegments::new();
            for line in &originals {
                if !line.raw.is_ascii() {
                    for segment in original_line_segments(line.raw, hint, codec) {
                        if let Some((text, raw)) = segment.non_ascii_bytes() {
                            cache_bytes(
                                cache.entry(segment.kind).or_default(),
                                text.to_owned(),
                                raw,
                            );
                        }
                    }
                }
            }
            cache
        })
    };

    let aligned = align_lines(&originals, &edited);
    let mut out = Vec::with_capacity(text.len());
    for (index, (&(line, eol), old)) in edited.iter().zip(&aligned).enumerate() {
        let old = old.map(|index| &originals[index]);
        let exact = old.filter(|old| old.text == line).map(|old| old.raw);
        match (exact, original_lines.get(line).copied()) {
            (Some(raw), _) | (None, Some(Some(raw))) => out.extend_from_slice(raw),
            (None, Some(None)) => {
                return Err(format!(
                    "第 {} 行与多处原文显示相同，但原始字节不同。请保留周围行，或逐行应用修改",
                    index + 1
                ));
            }
            (None, None) if line.is_ascii() => out.extend_from_slice(line.as_bytes()),
            (None, None) => {
                let local = old
                    .filter(|old| !old.raw.is_ascii())
                    .map_or_else(Vec::new, |old| original_line_segments(old.raw, hint, codec));
                encode_line_str(
                    line,
                    index + 1,
                    hint,
                    codec,
                    &local,
                    &original_segments,
                    &mut out,
                )?;
            }
        }
        out.extend_from_slice(eol);
    }

    // A change can alter the detected file profile. Check the bytes the editor will reopen.
    if let Some(line) = first_readback_mismatch(path_lower, &out, codec, text) {
        return Err(format!(
            "第 {line} 行保存后无法按原格式回读，请检查该行的字符和编码标记"
        ));
    }
    Ok(out)
}

fn first_readback_mismatch(
    path: &str,
    bytes: &[u8],
    codec: TextCodec,
    text: &str,
) -> Option<usize> {
    // Match preview decoding precedence, including a BOM introduced by the edit.
    let decoded = bom_utf16(bytes)
        .map(|(decoded, _, _)| decoded)
        .or_else(|| whole_file_utf8(path, bytes).map(Cow::Borrowed));
    if let Some(decoded) = decoded {
        return (decoded != text).then(|| {
            1 + text_lines(&decoded)
                .zip(text_lines(text))
                .take_while(|(actual, expected)| actual == expected)
                .count()
        });
    }

    let hint = &effective_path_hint(path, bytes, codec.base);
    let (mut used, mut escaped) = (Vec::new(), 0);
    let mut remaining = bytes;
    let mut line_no = 1;
    for (line, eol) in text_lines(text) {
        if remaining.is_empty() {
            return Some(line_no);
        }
        let (raw, raw_eol, end) = split_next_line_bytes(remaining, 0);
        if raw_eol != eol || decode_line_bytes(raw, hint, codec, &mut used, &mut escaped) != line {
            return Some(line_no);
        }
        remaining = &remaining[end..];
        line_no += 1;
    }
    (!remaining.is_empty()).then_some(line_no)
}

struct OriginalLine<'a> {
    text: Cow<'a, str>,
    raw: &'a [u8],
    eol: &'a [u8],
}

type LineKey<'a> = (&'a str, &'a [u8]);

fn text_lines(text: &str) -> impl Iterator<Item = LineKey<'_>> {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start == text.len() {
            return None;
        }
        let (line, eol, end) = split_next_line_bytes(text.as_bytes(), start);
        let value = (&text[start..start + line.len()], eol);
        start = end;
        Some(value)
    })
}

fn cache_bytes<'a, K: Eq + std::hash::Hash>(
    cache: &mut HashMap<K, Option<&'a [u8]>>,
    key: K,
    raw: &'a [u8],
) {
    match cache.entry(key) {
        Entry::Vacant(entry) => {
            entry.insert(Some(raw));
        }
        Entry::Occupied(mut entry) if *entry.get() != Some(raw) => {
            entry.insert(None);
        }
        _ => {}
    }
}

fn align_lines(original: &[OriginalLine<'_>], edited: &[LineKey<'_>]) -> Vec<Option<usize>> {
    let old_keys = original
        .iter()
        .map(|line| (line.text.as_ref(), line.eol))
        .collect::<Vec<_>>();
    let original_occurrences = unique_line_positions(&old_keys);
    let edited_occurrences = unique_line_positions(edited);

    // Use unique lines that keep their order as stable boundaries. Crossed matches are
    // handled inside a region so moving a line cannot shift all following origins.
    let pairs = edited
        .iter()
        .enumerate()
        .filter_map(|(new, key)| {
            let old = (*original_occurrences.get(key)?)?;
            (edited_occurrences[key] == Some(new)).then_some((old, new))
        })
        .collect::<Vec<_>>();
    let mut suffix_min = original.len();
    let mut has_no_later_crossing = vec![false; pairs.len()];
    for (index, &(old, _)) in pairs.iter().enumerate().rev() {
        has_no_later_crossing[index] = old < suffix_min;
        suffix_min = suffix_min.min(old);
    }
    let mut result = vec![None; edited.len()];
    let (mut old_start, mut new_start) = (0, 0);
    let mut max_old = None;
    for ((old, new), no_later_crossing) in pairs.into_iter().zip(has_no_later_crossing) {
        if no_later_crossing && max_old.is_none_or(|max| max < old) {
            align_region(
                &old_keys[old_start..old],
                &edited[new_start..new],
                old_start,
                &mut result[new_start..new],
            );
            result[new] = Some(old);
            old_start = old + 1;
            new_start = new + 1;
        }
        max_old = Some(max_old.map_or(old, |max: usize| max.max(old)));
    }
    align_region(
        &old_keys[old_start..],
        &edited[new_start..],
        old_start,
        &mut result[new_start..],
    );
    result
}

fn unique_line_positions<'a>(lines: &[LineKey<'a>]) -> HashMap<LineKey<'a>, Option<usize>> {
    let mut positions = HashMap::new();
    for (index, &key) in lines.iter().enumerate() {
        positions
            .entry(key)
            .and_modify(|previous| *previous = None)
            .or_insert(Some(index));
    }
    positions
}

fn line_occurrences<'a>(lines: &[LineKey<'a>]) -> HashMap<LineKey<'a>, Vec<usize>> {
    let mut occurrences = HashMap::<_, Vec<_>>::new();
    for (index, &key) in lines.iter().enumerate() {
        occurrences.entry(key).or_default().push(index);
    }
    occurrences
}

fn align_region(
    old: &[LineKey<'_>],
    new: &[LineKey<'_>],
    offset: usize,
    result: &mut [Option<usize>],
) {
    if old.is_empty() || new.is_empty() {
        return;
    }
    let old_occurrences = line_occurrences(old);
    let new_occurrences = line_occurrences(new);
    let mut used = vec![false; old.len()];
    for (key, edited) in new_occurrences {
        if let Some(original) = old_occurrences.get(&key)
            && original.len() == edited.len()
        {
            for (&from, to) in original.iter().zip(edited) {
                result[to] = Some(offset + from);
                used[from] = true;
            }
        }
    }
    if old.len() == new.len() {
        for (index, (result, used)) in result.iter_mut().zip(used).enumerate() {
            if result.is_none() && !used {
                *result = Some(offset + index);
            }
        }
    }
}
fn utf16_bom_encoding(bytes: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    match bytes.get(..2)? {
        [0xff, 0xfe] => Some(encoding_rs::UTF_16LE),
        [0xfe, 0xff] => Some(encoding_rs::UTF_16BE),
        _ => None,
    }
}

fn bom_utf16(bytes: &[u8]) -> Option<(Cow<'_, str>, bool, bool)> {
    let encoding = utf16_bom_encoding(bytes)?;
    let (text, invalid) = encoding.decode_without_bom_handling(&bytes[2..]);
    Some((text, encoding == encoding_rs::UTF_16BE, invalid))
}

pub(crate) fn whole_file_utf8<'a>(path: &str, bytes: &'a [u8]) -> Option<&'a str> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text.is_ascii() {
        return None;
    }
    // An explicitly marked STR value can be valid in both GBK and UTF-8.
    if path.ends_with(".str")
        && text.contains(GBK_MARKER_STR)
        && text.split(['\r', '\n']).any(|line| {
            if line.trim_start().starts_with("//") {
                return false;
            }
            let value = line
                .split_once('>')
                .filter(|(key, _)| super::str_profile::is_str_key_bytes(key.as_bytes()))
                .map_or(line, |(_, value)| value);
            value
                .strip_prefix(GBK_MARKER_STR)
                .is_some_and(|tail| !tail.is_ascii() && decode_exact_gbk(tail.as_bytes()).is_some())
        })
    {
        return None;
    }
    Some(text)
}

/// Checks if `bytes` contains raw UTF-8 encodings of `U+F700..=U+F7FF` (`EF 9C..=9F 80..=BF`).
fn contains_raw_pua_utf8(bytes: &[u8]) -> bool {
    bytes
        .windows(3)
        .any(|w| w[0] == 0xEF && (0x9C..=0x9F).contains(&w[1]) && (0x80..=0xBF).contains(&w[2]))
}

// Bound the extra work on prefix reads and ignore partial lines, quoted // and marked GBK.
fn script_comments(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut start = 0;
    std::iter::from_fn(move || {
        while start < bytes.len() {
            let (line, _, next) = split_next_line_bytes(bytes, start);
            start = next;
            if line.is_ascii() || !line.contains(&b'/') {
                continue;
            }
            if let Some((SegKind::Comment, range)) = tokenize_line_ranges(line, true).pop() {
                let comment = line[range].trim_ascii();
                if !comment.is_ascii() && !comment.starts_with(GBK_MARKER) {
                    return Some(comment);
                }
            }
        }
        None
    })
}

fn strong_korean_comment(raw: &[u8]) -> bool {
    let kr = TextEncoding::KR;
    let Some(text) = kr
        .rs_encoding()
        .decode_without_bom_handling_and_without_replacement(raw)
    else {
        return false;
    };
    if !plausible(kr, raw, &text)
        || text
            .chars()
            .filter(|&c| is_common_hangul(c))
            .take(3)
            .count()
            < 3
    {
        return false;
    }
    let score = score_decoded_slice(raw, kr, &text).0;
    [TextEncoding::CN, TextEncoding::JP, TextEncoding::TW]
        .into_iter()
        .all(|enc| score > score_slice_for_encoding(raw, enc).0 + 6.0)
        && kr.rs_encoding().encode(&text).0.as_ref() == raw
}

// Rare short labels need a longer attested comment. Index complete prefixes
// only on the first ambiguous label, not once per line. Borrow the bytes and
// keep the index local to this file, including when decoding an edited line.
const MAX_LABEL_BYTES: usize = 128;

struct KoreanComments<'a> {
    sample: &'a [u8],
    prefixes: OnceLock<HashSet<&'a [u8]>>,
}

impl KoreanComments<'_> {
    fn has_longer_note(&self, label: &[u8]) -> bool {
        self.prefixes
            .get_or_init(|| {
                let mut labels = HashSet::new();
                for note in script_comments(self.sample) {
                    if !note.iter().any(u8::is_ascii_alphabetic) || !strong_korean_comment(note) {
                        continue;
                    }
                    for (i, byte) in note.iter().take(MAX_LABEL_BYTES + 1).enumerate() {
                        if byte.is_ascii_whitespace() && i > 0 && !note[i - 1].is_ascii_whitespace()
                        {
                            labels.insert(&note[..i]);
                        }
                    }
                }
                labels
            })
            .contains(label)
    }
}

fn korean_comment_sample(bytes: &[u8]) -> Option<Box<KoreanComments<'_>>> {
    const LIMIT: usize = 64 * 1024;
    let sample = if bytes.len() > LIMIT {
        &bytes[..memchr::memrchr2(b'\r', b'\n', &bytes[..LIMIT])?]
    } else {
        bytes
    };
    memchr::memmem::find(sample, b"//")?;
    let mut distinct = Vec::new();
    let mut total = 0;
    for raw in script_comments(sample).take(64) {
        // A UTF-8 note cannot receive the legacy tie-breaker below. It should
        // neither establish nor dilute the evidence for ambiguous DBCS notes.
        if std::str::from_utf8(raw).is_ok() {
            continue;
        }
        total += 1;
        if strong_korean_comment(raw) && !distinct.contains(&raw) {
            distinct.push(raw);
        }
    }
    (distinct.len() >= 2 && distinct.len() * 3 >= total).then(|| {
        Box::new(KoreanComments {
            sample,
            prefixes: OnceLock::new(),
        })
    })
}

// Short KS X 1001 words overlap ordinary GBK. Only break near ties in a
// Korean comment context. Rare words need the same label in a longer note.
fn comment_bonus(
    notes: &KoreanComments<'_>,
    raw: &[u8],
    text: &str,
    leading_cn: Option<&str>,
) -> f64 {
    if raw.len() > MAX_LABEL_BYTES
        || std::str::from_utf8(raw).is_ok()
        || raw.trim_ascii_start().starts_with(GBK_MARKER)
    {
        return 0.0;
    }
    let mut count = 0;
    let mut common = 0;
    for c in text.chars().filter(|c| !c.is_ascii()) {
        if !('가'..='힣').contains(&c) {
            return 0.0;
        }
        count += 1;
        common += usize::from(is_common_hangul(c));
    }
    if !(2..=4).contains(&count) || !plausible(TextEncoding::KR, raw, text) {
        return 0.0;
    }
    // These short localized field labels also decode to common individual
    // Hangul syllables. File-level evidence alone must not flip a valid label.
    let label = raw.trim_ascii();
    const FIELD_LABELS: &[&str] = &[
        "技能", "全部", "价格", "攻击", "防御", "力量", "属性", "重量", "等级", "数量", "名称",
        "类型", "装备", "职业", "速度", "时间", "状态", "生命", "魔法", "物理", "说明", "效果",
        "伤害", "武器", "任务", "道具", "角色", "怪物",
    ];
    if leading_cn.is_some_and(|cn| FIELD_LABELS.contains(&cn.trim_matches(|c: char| c.is_ascii())))
    {
        return 0.0;
    }
    if common * 4 >= count * 3 {
        return 3.0;
    }
    if label.iter().any(u8::is_ascii_alphabetic) && notes.has_longer_note(label) {
        return 12.0;
    }
    0.0
}

fn effective_path_hint<'a>(
    path_lower: &str,
    bytes: &'a [u8],
    fallback: TextEncoding,
) -> PathHint<'a> {
    if path_lower.ends_with(".str") {
        return PathHint::StringTable(detect_str_file_profile(path_lower, bytes, fallback));
    }
    let encoding = path_encoding_hint(path_lower);
    let korean_comments = match encoding.unwrap_or(fallback) {
        TextEncoding::CN | TextEncoding::JP => korean_comment_sample(bytes),
        _ => None,
    };
    PathHint::Script {
        encoding,
        korean_comments,
    }
}

fn path_encoding_hint(path_lower: &str) -> Option<TextEncoding> {
    if path_lower.contains(".kor.") || path_lower.ends_with(".kor") {
        Some(TextEncoding::KR)
    } else if path_lower.contains(".jpn.")
        || path_lower.contains(".jap.")
        || path_lower.ends_with(".jpn")
        || path_lower.ends_with(".jap")
    {
        Some(TextEncoding::JP)
    } else if path_lower.contains(".chn.")
        || path_lower.contains(".chi.")
        || path_lower.ends_with(".chn")
        || path_lower.ends_with(".chi")
    {
        Some(TextEncoding::CN)
    } else if path_lower.contains(".twn.") || path_lower.ends_with(".twn") {
        Some(TextEncoding::TW)
    } else {
        None
    }
}

fn candidate_order(
    kind: SegKind,
    hint: Option<TextEncoding>,
    codec: TextCodec,
) -> [TextEncoding; 4] {
    let mut order = [
        TextEncoding::KR,
        TextEncoding::JP,
        TextEncoding::CN,
        TextEncoding::TW,
    ];
    let preferred = match kind {
        SegKind::Code | SegKind::Literal => [hint, Some(codec.base), Some(codec.comment)],
        SegKind::Comment => [Some(codec.comment), hint, Some(codec.base)],
        SegKind::GbkTail => [Some(TextEncoding::CN), Some(codec.base), None],
    };
    for preferred in preferred.into_iter().rev().flatten() {
        if let Some(index) = order.iter().position(|&enc| enc == preferred) {
            order[..=index].rotate_right(1);
        }
    }
    order
}

fn split_next_line_bytes(bytes: &[u8], start: usize) -> (&[u8], &[u8], usize) {
    let mut pos = start;
    while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
        pos += 1;
    }
    let line = &bytes[start..pos];
    let eol_start = pos;
    if pos < bytes.len() {
        if bytes[pos] == b'\r' {
            pos += 1;
            if pos < bytes.len() && bytes[pos] == b'\n' {
                pos += 1;
            }
        } else if bytes[pos] == b'\n' {
            pos += 1;
        }
    }
    (line, &bytes[eol_start..pos], pos)
}

fn tokenize_line_ranges(bytes: &[u8], skip_dbcs_trail: bool) -> Vec<(SegKind, Range<usize>)> {
    fn push_literal(
        segs: &mut Vec<(SegKind, Range<usize>)>,
        bytes: &[u8],
        mut range: Range<usize>,
    ) {
        let kind = if bytes[range.clone()].starts_with(GBK_MARKER) {
            let marker_end = range.start + GBK_MARKER.len();
            segs.push((SegKind::Code, range.start..marker_end));
            range.start = marker_end;
            SegKind::GbkTail
        } else {
            SegKind::Literal
        };
        if !range.is_empty() {
            segs.push((kind, range));
        }
    }

    let mut segs: Vec<(SegKind, Range<usize>)> = Vec::new();
    let mut i = 0usize;
    let mut seg_start = 0usize;
    let mut in_literal = false;

    while i < bytes.len() {
        let b = bytes[i];
        if skip_dbcs_trail && starts_dbcs_pair(&bytes[i..]) {
            i += 2;
            continue;
        }

        if in_literal {
            if b == b'`' {
                push_literal(&mut segs, bytes, seg_start..i);
                segs.push((SegKind::Code, i..i + 1));
                i += 1;
                seg_start = i;
                in_literal = false;
            } else {
                i += 1;
            }
            continue;
        }

        if b == b'`' {
            segs.push((SegKind::Code, seg_start..i + 1));
            i += 1;
            seg_start = i;
            in_literal = true;
            continue;
        }

        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            segs.push((SegKind::Code, seg_start..i + 2));
            i += 2;
            if i < bytes.len() {
                segs.push((SegKind::Comment, i..bytes.len()));
            }
            return segs;
        }

        if b == b'@' && bytes[i..].starts_with(GBK_MARKER) {
            let marker_end = i + GBK_MARKER.len();
            segs.push((SegKind::Code, seg_start..marker_end));
            if marker_end < bytes.len() {
                segs.push((SegKind::GbkTail, marker_end..bytes.len()));
            }
            return segs;
        }

        i += 1;
    }

    if seg_start < bytes.len() {
        if in_literal {
            push_literal(&mut segs, bytes, seg_start..bytes.len());
        } else {
            segs.push((SegKind::Code, seg_start..bytes.len()));
        }
    }
    segs
}

fn decode_line_bytes<'a>(
    line: &'a [u8],
    hint: &PathHint<'_>,
    codec: TextCodec,
    encodings_used: &mut Vec<TextEncoding>,
    escaped_bytes: &mut usize,
) -> Cow<'a, str> {
    if line.is_ascii() {
        return Cow::Borrowed(std::str::from_utf8(line).unwrap());
    }

    if !line.iter().any(|&b| matches!(b, b'`' | b'/' | b'@')) {
        return decode_segment(
            SegKind::Code,
            line,
            hint,
            codec,
            encodings_used,
            escaped_bytes,
        );
    }

    let mut out = String::with_capacity(line.len());
    for (kind, range) in tokenize_line_ranges(line, true) {
        let seg = &line[range];
        out.push_str(&decode_segment(
            kind,
            seg,
            hint,
            codec,
            encodings_used,
            escaped_bytes,
        ));
    }
    Cow::Owned(out)
}

fn decode_segment<'a>(
    kind: SegKind,
    seg: &'a [u8],
    hint: &PathHint<'_>,
    codec: TextCodec,
    encodings_used: &mut Vec<TextEncoding>,
    escaped_bytes: &mut usize,
) -> Cow<'a, str> {
    if seg.is_ascii() {
        return Cow::Borrowed(std::str::from_utf8(seg).unwrap());
    }

    let gbk = match (kind, hint) {
        (SegKind::GbkTail, _) => decode_exact_gbk(seg),
        (SegKind::Code | SegKind::Literal, PathHint::StringTable(profile)) => {
            profile.decode_preferred_value(seg)
        }
        (SegKind::Comment, PathHint::StringTable(profile))
            if profile.localized_gbk && has_question_run(seg) =>
        {
            decode_exact_gbk(seg).filter(|text| is_placeholder_comment(text))
        }
        _ => None,
    };
    if let Some(text) = gbk {
        record_encoding(encodings_used, TextEncoding::CN);
        return text;
    }

    let order = candidate_order(kind, hint.encoding(), codec);
    let mut best: Option<(TextEncoding, Cow<'_, str>, f64)> = None;

    for (rank, &enc) in order.iter().enumerate() {
        let rs_enc = enc.rs_encoding();
        let Some(cow) = rs_enc.decode_without_bom_handling_and_without_replacement(seg) else {
            continue;
        };
        let (raw_score, _, _) = score_decoded_slice(seg, enc, &cow);
        let bias = match (rank, kind, hint) {
            (0, SegKind::Code | SegKind::Literal, PathHint::StringTable(profile)) => profile.bias,
            (0, _, _) => 2.2,
            (1, _, _) => 0.6,
            _ => 0.0,
        };
        let bias = bias
            + match (enc, kind, hint) {
                (
                    TextEncoding::KR,
                    SegKind::Comment,
                    PathHint::Script {
                        korean_comments: Some(sample),
                        ..
                    },
                ) => {
                    let leading_cn = match &best {
                        Some((TextEncoding::CN, cn, _)) => Some(cn.as_ref()),
                        _ => None,
                    };
                    comment_bonus(sample, seg, &cow, leading_cn)
                }
                _ => 0.0,
            };
        // Skip plausibility and reverse conversion if even the maximum bonus
        // cannot beat an already byte-verified candidate. Ties keep the first.
        const PLAUSIBLE_BONUS: f64 = 1.5;
        if best
            .as_ref()
            .is_some_and(|(_, _, s)| raw_score + bias + PLAUSIBLE_BONUS <= *s)
        {
            continue;
        }
        let plausible_bonus = if plausible(enc, seg, &cow) {
            PLAUSIBLE_BONUS
        } else {
            -4.0
        };
        let total_score = raw_score + bias + plausible_bonus;
        if best.as_ref().is_none_or(|(_, _, s)| total_score > *s) {
            let (reenc, _, enc_err) = rs_enc.encode(&cow);
            if !enc_err && reenc.as_ref() == seg {
                best = Some((enc, cow, total_score));
            }
        }
    }

    if let Ok(utf8_str) = std::str::from_utf8(seg) {
        let (u_score, u_err, u_units) = score_slice_for_encoding(seg, TextEncoding::UTF8);
        if u_err == 0
            && u_units > 0
            && u_score > 0.0
            && best.as_ref().is_none_or(|(_, _, s)| u_score > *s + 1.0)
        {
            best = Some((TextEncoding::UTF8, Cow::Borrowed(utf8_str), u_score));
        }
    }

    if let Some((enc, decoded, _)) = best {
        record_encoding(encodings_used, enc);
        decoded
    } else {
        let primary = escape_encoding(seg, &order);
        record_encoding(encodings_used, primary);
        let (decoded, esc) = escape_decode_segment(seg, primary);
        *escaped_bytes += esc;
        Cow::Owned(decoded)
    }
}

fn record_encoding(used: &mut Vec<TextEncoding>, enc: TextEncoding) {
    if !used.contains(&enc) {
        used.push(enc);
    }
}

fn escape_encoding(seg: &[u8], order: &[TextEncoding]) -> TextEncoding {
    let primary = order[0];
    let baseline = score_slice_for_encoding(seg, primary).0;
    let mut best = (primary, baseline);
    for &enc in order.iter().skip(1) {
        let (score, _, units) = score_slice_for_encoding(seg, enc);
        // Keep the contextual encoding if the surviving bytes provide little evidence.
        // A long kana or Hangul run can still identify the encoding around a damaged byte.
        if units >= 5 && score >= 16.0 && score > baseline + 8.0 && score > best.1 {
            best = (enc, score);
        }
    }
    best.0
}

fn plausible(enc: TextEncoding, raw: &[u8], decoded: &str) -> bool {
    for ch in decoded.chars() {
        if ch == '\u{FFFD}'
            || ('\u{E000}'..='\u{F8FF}').contains(&ch)
            || (ch.is_control() && ch != '\t')
        {
            return false;
        }
    }

    match enc {
        TextEncoding::KR => {
            let mut i = 0usize;
            while i < raw.len() {
                let lead = raw[i];
                if lead < 0x80 {
                    i += 1;
                    continue;
                }
                if i + 1 >= raw.len() {
                    return false;
                }
                let trail = raw[i + 1];
                let hangul_ok = (0xB0..=0xC8).contains(&lead) && (0xA1..=0xFE).contains(&trail);
                let symbol_ok = is_kr_symbol_pair(lead, trail);
                if !hangul_ok && !symbol_ok {
                    return false;
                }
                i += 2;
            }
            true
        }
        TextEncoding::JP => !decoded
            .chars()
            .any(|ch| ('\u{FF61}'..='\u{FF9F}').contains(&ch)),
        _ => true,
    }
}

fn escape_decode_segment(seg: &[u8], enc: TextEncoding) -> (String, usize) {
    let rs_enc = enc.rs_encoding();
    let mut out = String::with_capacity(seg.len());
    let mut escaped = 0usize;
    let mut i = 0usize;

    while i < seg.len() {
        let b = seg[i];
        if b < 0x80 {
            out.push(b as char);
            i += 1;
            continue;
        }

        let mut matched = false;
        for wlen in [2usize, 4, 1] {
            if i + wlen > seg.len() {
                continue;
            }
            let win = &seg[i..i + wlen];
            if let Some(cow) = rs_enc.decode_without_bom_handling_and_without_replacement(win)
                && cow.chars().count() == 1
            {
                let (reenc, _, enc_err) = rs_enc.encode(&cow);
                if !enc_err && reenc.as_ref() == win {
                    out.push_str(&cow);
                    i += wlen;
                    matched = true;
                    break;
                }
            }
        }

        if !matched {
            out.push(char::from_u32(0xF700 + u32::from(b)).unwrap());
            escaped += 1;
            i += 1;
        }
    }

    (out, escaped)
}

struct OriginalSegment<'a> {
    kind: SegKind,
    raw: &'a [u8],
    text: Cow<'a, str>,
    encoding: Option<TextEncoding>,
    escaped: usize,
}

impl<'a> OriginalSegment<'a> {
    fn non_ascii_bytes(&self) -> Option<(&str, &'a [u8])> {
        let span = non_ascii_span(&self.text)?;
        let raw = self
            .raw
            .strip_prefix(&self.text.as_bytes()[..span.start])?
            .strip_suffix(&self.text.as_bytes()[span.end..])?;
        Some((&self.text[span], raw))
    }
}

fn original_line_segments<'a>(
    raw: &'a [u8],
    hint: &PathHint<'_>,
    codec: TextCodec,
) -> Vec<OriginalSegment<'a>> {
    let mut used = Vec::new();
    tokenize_line_ranges(raw, true)
        .into_iter()
        .map(|(kind, range)| {
            let raw = &raw[range];
            used.clear();
            let mut escaped = 0;
            let text = decode_segment(kind, raw, hint, codec, &mut used, &mut escaped);
            OriginalSegment {
                kind,
                raw,
                text,
                encoding: used.first().copied(),
                escaped,
            }
        })
        .collect()
}

fn encode_line_str<'a>(
    line: &str,
    line_no: usize,
    hint: &PathHint<'_>,
    codec: TextCodec,
    local: &[OriginalSegment<'_>],
    original_segments: &impl Fn() -> &'a OriginalSegments<'a>,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let ranges = tokenize_line_ranges(line.as_bytes(), false);
    let same_structure = ranges.len() == local.len()
        && ranges
            .iter()
            .zip(local)
            .all(|((kind, _), old)| *kind == old.kind);
    for (index, (kind, range)) in ranges.into_iter().enumerate() {
        let seg = &line[range];
        let Some(span) = non_ascii_span(seg) else {
            out.extend_from_slice(seg.as_bytes());
            continue;
        };
        let key = &seg[span.clone()];
        let original = if same_structure {
            Some(&local[index])
        } else {
            let mut candidates = local.iter().filter(|old| old.kind == kind);
            candidates.next().filter(|_| candidates.next().is_none())
        };
        let previous = original.and_then(OriginalSegment::non_ascii_bytes);
        let reused = previous
            .filter(|&(text, _)| text == key)
            .map(|(_, raw)| raw);
        if let Some(raw) = reused {
            out.extend_from_slice(&seg.as_bytes()[..span.start]);
            out.extend_from_slice(raw);
            out.extend_from_slice(&seg.as_bytes()[span.end..]);
            continue;
        }

        if let Some(old) = original.filter(|old| old.encoding.is_some()) {
            let encoding = old.encoding.unwrap();
            let keep_escapes = old.escaped != 0 && seg.chars().any(is_byte_placeholder);
            // Verify the inverse on the original segment before interpreting any PUA as
            // raw bytes. A real PUA character can have the same display as an escaped byte.
            if keep_escapes
                && (encode_segment_with(&old.text, encoding, true).as_deref() != Some(old.raw)
                    || !retains_original_placeholders(&old.text, seg))
            {
                return Err(format!(
                    "第 {line_no} 行的原始字节占位符发生冲突，请保留该段占位符或替换整段"
                ));
            }
            let encoded = encode_segment_with(seg, encoding, keep_escapes).filter(|encoded| {
                (kind != SegKind::GbkTail
                    || keep_escapes
                    || decode_exact_gbk(encoded).as_deref() == Some(seg))
                    && segment_matches(kind, seg, encoded, hint, codec)
            });
            let encoded = encoded.ok_or_else(|| {
                format!(
                    "第 {line_no} 行的修改无法按原段编码 {} 无损保存",
                    encoding.short_name()
                )
            })?;
            out.extend_from_slice(&encoded);
            continue;
        }

        if let Some(by_text) = original_segments().get(&kind)
            && let Some(raw) = by_text.get(key)
        {
            let raw = raw.ok_or_else(|| {
                format!("第 {line_no} 行的文字存在多个原始编码，请保留原文位置后再编辑")
            })?;
            let start = out.len();
            out.extend_from_slice(&seg.as_bytes()[..span.start]);
            out.extend_from_slice(raw);
            out.extend_from_slice(&seg.as_bytes()[span.end..]);
            if segment_matches(kind, seg, &out[start..], hint, codec) {
                continue;
            }
            out.truncate(start);
        }
        encode_new_segment(kind, seg, line_no, hint, codec, out)?;
    }
    Ok(())
}

fn is_byte_placeholder(ch: char) -> bool {
    ('\u{F700}'..='\u{F7FF}').contains(&ch)
}

fn retains_original_placeholders(original: &str, edited: &str) -> bool {
    let mut available = original.chars().filter(|&ch| is_byte_placeholder(ch));
    edited
        .chars()
        .filter(|&ch| is_byte_placeholder(ch))
        .all(|ch| available.any(|old| old == ch))
}
fn encode_segment_with(seg: &str, encoding: TextEncoding, escape: bool) -> Option<Vec<u8>> {
    let page = encoding.rs_encoding();
    let strict = |text: &str| {
        let (encoded, _, invalid) = page.encode(text);
        (!invalid
            && page
                .decode_without_bom_handling_and_without_replacement(&encoded)
                .as_deref()
                == Some(text))
        .then_some(encoded.into_owned())
    };
    if !escape {
        return strict(seg);
    }

    let mut bytes = Vec::with_capacity(seg.len());
    let mut start = 0;
    for (index, ch) in seg
        .char_indices()
        .filter(|&(_, ch)| is_byte_placeholder(ch))
    {
        bytes.extend(strict(&seg[start..index])?);
        bytes.push((ch as u32 - 0xF700) as u8);
        start = index + ch.len_utf8();
    }
    bytes.extend(strict(&seg[start..])?);
    Some(bytes)
}

fn segment_matches(
    kind: SegKind,
    text: &str,
    bytes: &[u8],
    hint: &PathHint<'_>,
    codec: TextCodec,
) -> bool {
    decode_segment(kind, bytes, hint, codec, &mut Vec::new(), &mut 0) == text
}

fn encode_new_segment(
    kind: SegKind,
    seg: &str,
    line_no: usize,
    hint: &PathHint<'_>,
    codec: TextCodec,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    if kind == SegKind::GbkTail {
        let (encoded, _, invalid) = TextEncoding::CN.rs_encoding().encode(seg);
        if invalid || decode_exact_gbk(&encoded).as_deref() != Some(seg) {
            return Err(format!("第 {line_no} 行含有无法用 GBK 无损表示的标记文本"));
        }
        out.extend_from_slice(&encoded);
        return Ok(());
    }

    let preferred = if kind == SegKind::Comment && hint.prefers_gbk_comment(seg) {
        Some(TextEncoding::CN)
    } else if seg
        .chars()
        .any(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c) || ('\u{3131}'..='\u{318E}').contains(&c))
    {
        Some(TextEncoding::KR)
    } else if seg.chars().any(|c| ('\u{3040}'..='\u{30FF}').contains(&c)) {
        Some(TextEncoding::JP)
    } else {
        None
    };
    let mut order = candidate_order(kind, hint.encoding(), codec);
    if let Some(index) = order.iter().position(|&enc| Some(enc) == preferred) {
        order[..=index].rotate_right(1);
    }
    for encoding in order {
        if let Some(encoded) = encode_segment_with(seg, encoding, false)
            && segment_matches(kind, seg, &encoded, hint, codec)
        {
            out.extend_from_slice(&encoded);
            return Ok(());
        }
    }

    Err(format!(
        "第 {line_no} 行含有无法按当前文件的混合编码无损保存的字符"
    ))
}

#[cfg(test)]
mod prefix_tests {
    use super::*;

    #[test]
    fn korean_notes_disambiguate_short_labels_but_not_literals_or_marked_text() {
        let codec = TextCodec {
            base: TextEncoding::CN,
            comment: TextEncoding::CN,
        };
        let path = "sample.act";
        let mut raw = b"`\xb9\xab\xb0\xd4` // \xb9\xab\xb0\xd4\r\n".to_vec();
        let first = raw.len();
        assert_eq!(decode_text_fast(path, &raw, codec), "`公霸` // 公霸\r\n");
        let notes = "// 사용 가능 캐릭터 목록의 시작\n// 마법 공격력 증가 수치\n// animation 옵션 (방향 고정)\n";
        raw.extend_from_slice(&encoding_rs::EUC_KR.encode(notes).0);
        raw.extend_from_slice(b"// animation \xbf\xc9\xbc\xc7\n// \xc8\xad\xbc\xd3\xbc\xba\n@GBK936@\xb9\xab\xb0\xd4\n");
        raw.extend_from_slice(&encoding_rs::GBK.encode("// 中文说明：攻击力\n").0);
        let expected = format!(
            "`公霸` // 무게\r\n{notes}// animation 옵션\n// 화속성\n@GBK936@公霸\n// 中文说明：攻击力\n"
        );
        let decoded = decode_text_file(path, &raw, codec);
        assert_eq!(decoded.text, expected);
        assert_eq!(decode_text_fast(path, &raw, codec), expected);
        assert_eq!(
            decode_text_prefix(path, &raw, codec, first),
            "`公霸` // 무게\r\n"
        );
        assert_eq!(encode_text_file(path, &expected, codec, &raw).unwrap(), raw);
        let edit = expected.replace("animation", "motion");
        let written = encode_text_file(path, &edit, codec, &raw).unwrap();
        assert_eq!(decode_text_fast(path, &written, codec), edit);
        while let Some(i) = memchr::memmem::find(&raw, b"animation") {
            raw.splice(i..i + 9, b"motion".iter().copied());
        }
        assert_eq!(written, raw);
    }

    #[test]
    fn korean_context_does_not_override_localized_gbk_labels() {
        let codec = TextCodec {
            base: TextEncoding::CN,
            comment: TextEncoding::CN,
        };
        let labels = "// 技能\n// 全部\n// 价格\n";
        let notes = "// 사용 가능 캐릭터 목록의 시작\n// 마법 공격력 증가 수치\n// 무게\n";
        let mut raw = encoding_rs::GBK.encode(labels).0.into_owned();
        let end = raw.len();
        raw.extend_from_slice(&encoding_rs::EUC_KR.encode(notes).0);
        let expected = format!("{labels}{notes}");
        let path = "mixed.equ";
        assert_eq!(decode_text_prefix(path, &raw, codec, end), labels);
        assert_eq!(decode_text_fast(path, &raw, codec), expected);
        assert_eq!(decode_text_file(path, &raw, codec).text, expected);
        assert_eq!(encode_text_file(path, &expected, codec, &raw).unwrap(), raw);
    }

    #[test]
    fn repeated_literals_cannot_hide_a_later_attested_comment_prefix() {
        let codec = TextCodec {
            base: TextEncoding::CN,
            comment: TextEncoding::CN,
        };
        let repeated = "`animation 옵션`\n".repeat(40);
        let notes =
            "// animation 옵션\n// 사용 가능 캐릭터 목록의 시작\n// animation 옵션 (방향 고정)\n";
        let raw = encoding_rs::EUC_KR
            .encode(&format!("{repeated}{notes}"))
            .0
            .into_owned();
        assert!(decode_text_fast("mixed.act", &raw, codec).ends_with(notes));
    }

    #[test]
    fn quoted_slashes_and_duplicate_comments_are_not_independent_evidence() {
        let notes = "`// 사용 가능 캐릭터 목록의 시작`\n// 마법 공격력 증가 수치\n// 마법 공격력 증가 수치\n// 무게\n";
        let raw = encoding_rs::EUC_KR.encode(notes).0;
        assert!(korean_comment_sample(&raw).is_none());
        let jp = TextCodec {
            base: TextEncoding::JP,
            comment: TextEncoding::KR,
        };
        let mut bytes = encoding_rs::SHIFT_JIS
            .encode("// 中択一\n`攻撃力`\n")
            .0
            .into_owned();
        bytes.extend_from_slice(
            &encoding_rs::EUC_KR
                .encode("// 사용 가능 캐릭터 목록의 시작\n// 마법 공격력 증가 수치\n// 삶의 무게\n")
                .0,
        );
        let decoded = decode_text_fast("test.qst", &bytes, jp);
        assert!(decoded.starts_with("// 中択一\n`攻撃力`\n"), "{decoded}");
        assert!(decoded.ends_with("// 삶의 무게\n"));
        assert_eq!(
            encode_text_file("test.qst", &decoded, jp, &bytes).unwrap(),
            bytes
        );
    }

    #[test]
    fn one_strong_note_and_utf8_do_not_establish_a_legacy_language() {
        let mut raw = encoding_rs::SHIFT_JIS
            .encode("// 消費アイテムの数\n")
            .0
            .into_owned();
        raw.extend_from_slice(
            &encoding_rs::EUC_KR
                .encode("// 삶의 무게\n// 장착 가능한 무기 종류\n")
                .0,
        );
        raw.extend_from_slice("// キャラクターの名前\n".as_bytes());
        assert!(korean_comment_sample(&raw).is_none());
    }

    // Expected text and the source code page of each fragment are independent
    // labels. A byte round trip alone would also pass for reversible mojibake.
    #[test]
    fn labelled_multilingual_scripts_agree_across_readers_and_edits() {
        use TextEncoding::{CN, JP, KR, UTF8};
        let check = |path: &str, base, comment, fragments: &[(TextEncoding, &str)]| {
            let codec = TextCodec { base, comment };
            let mut raw = Vec::new();
            let mut expected = String::new();
            let mut lines = Vec::new();
            for &(encoding, text) in fragments {
                let (bytes, _, errors) = encoding.rs_encoding().encode(text);
                assert!(!errors, "{encoding:?}: {text}");
                raw.extend_from_slice(&bytes);
                expected.push_str(text);
                if text.ends_with('\n') {
                    lines.push((raw.len(), expected.len()));
                }
            }
            let decoded = decode_text_file(path, &raw, codec);
            assert_eq!(decoded.text, expected, "editor: {path}");
            assert_eq!(
                decode_text_fast(path, &raw, codec),
                expected,
                "search: {path}"
            );
            for (end, text_end) in lines {
                assert_eq!(
                    decode_text_prefix(path, &raw, codec, end),
                    &expected[..text_end],
                    "prefix: {path} at {end}"
                );
            }
            assert_eq!(encode_text_file(path, &expected, codec, &raw).unwrap(), raw);
            // Change just the first numeric operand on a line with legacy text.
            let edit = expected.replacen("[level] 1", "[level] 2", 1);
            let written = encode_text_file(path, &edit, codec, &raw).unwrap();
            assert!(raw.starts_with(b"[level] 1"));
            raw[8] = b'2';
            assert_eq!(written, raw, "unchanged bytes: {path}");
            assert_eq!(decode_text_fast(path, &written, codec), edit);
        };
        check(
            "labels.equ",
            CN,
            CN,
            &[
                (CN, "[level] 1 `攻击力` // 技能\r\n"),
                (CN, "[cost] // 价格\r\n"),
                (KR, "[weight] // 무게\r\n"),
                (KR, "// 사용 가능 캐릭터 목록의 시작\r\n"),
                (KR, "// 마법 공격력 증가 수치\r\n"),
                (KR, "// 화속성\r\n"),
                (UTF8, "// 技能等级上限\r\n"),
            ],
        );
        check(
            "notes.qst",
            JP,
            KR,
            &[
                (JP, "[level] 1 `攻撃力` "),
                (KR, "// 삶의 무게\n"),
                (JP, "[name] `スキルの説明`\n"),
                (JP, "// 消費アイテムの数\n"),
                (CN, "@GBK936@物理攻击力\n"),
                (UTF8, "// キャラクターの名前\n"),
                (KR, "// 마법 공격력 증가 수치\n"),
                (KR, "// 장착 가능한 무기 종류"),
            ],
        );
        check(
            "dialog.act",
            CN,
            KR,
            &[
                (CN, "[level] 1 `物品名称` "),
                (KR, "// 장비를 사용할 수 있는 레벨\n"),
                (CN, "`https://example.invalid/物品` "),
                (KR, "// animation 옵션\n"),
                (KR, "// animation 옵션 (방향 고정)\n"),
                (UTF8, "// 使用前请确认数量\n"),
                (CN, "@GBK936@技能说明\n"),
            ],
        );
        check(
            "skills.skl",
            KR,
            KR,
            &[
                (KR, "[level] 1 `마법 공격력` // 최대 레벨\n"),
                (UTF8, "[name] `氷の魔法`\n"),
                (CN, "@GBK936@冰属性攻击\n"),
                (KR, "// 스킬을 시전하는 시간\n"),
                (UTF8, "// 魔法攻击力增加\n"),
            ],
        );
    }

    #[test]
    fn grid_prefix_uses_the_same_alphabet_as_the_editor() {
        let codec = TextCodec {
            base: TextEncoding::JP,
            comment: TextEncoding::KR,
        };
        let raw = b"[greed]\n`\xa6\xab\n\xa6\xda`\n";
        for path in ["test.dgn", "test.map"] {
            assert_eq!(decode_text_prefix(path, raw, codec, 12), "[greed]\n`AA\n");
            assert_eq!(
                decode_text_prefix(path, raw, codec, raw.len()),
                decode_text_file(path, raw, codec).text
            );
        }
    }

    #[test]
    fn ascii_tables_preserve_line_endings_and_no_encoding_hint() {
        let codec = TextCodec {
            base: TextEncoding::KR,
            comment: TextEncoding::JP,
        };
        let bytes = b"key>value\r\n// note\nkey>value\rnext>???\n".repeat(12_000);
        let path = "item/item.kor.str";
        let decoded = decode_text_file(path, &bytes, codec);
        assert_eq!(decoded.text.as_bytes(), bytes);
        assert_eq!(
            decoded.text,
            map_str_chunks(path, &bytes, codec, |part, _| part.to_owned())
                .unwrap()
                .concat()
        );
        assert!(decoded.encodings_used.is_empty() && decoded.roundtrip_ok);
        assert!(!decoded.has_ambiguous_bytes && decoded.escaped_bytes == 0);
        assert!(decode_text_file_while(path, &bytes, codec, || false).is_none());
    }

    #[test]
    fn preferred_decode_must_roundtrip_before_it_can_prune_other_candidates() {
        // GBK decodes A2 E3 as the euro sign, but encodes it as 80. Its higher
        // score must not hide the reversible Big5 interpretation.
        let codec = TextCodec {
            base: TextEncoding::TW,
            comment: TextEncoding::KR,
        };
        let raw = b"key>\xa2\xe3";
        let path = "a.chn.str";
        let decoded = decode_text_file(path, raw, codec);
        assert_eq!(decoded.encodings_used, [TextEncoding::TW]);
        assert_eq!(decoded.text, "key>Ｕ");
        assert_eq!(decode_text_fast(path, raw, codec), decoded.text);
    }

    #[test]
    fn repeated_values_match_full_lines_including_escapes_and_editor_bytes() {
        let codec = TextCodec {
            base: TextEncoding::JP,
            comment: TextEncoding::KR,
        };
        let path = "a.jpn.str";
        let mut bytes = Vec::new();
        for value in [
            TextEncoding::JP.encode("日本語の剣"),
            TextEncoding::CN.encode("@GBK936@漏"),
            TextEncoding::KR.encode("`한글 장비` // 설명"),
            "中文内容".as_bytes().to_vec(),
            b"damaged \xff".to_vec(),
        ] {
            for prefix in ["a>", "b>", "c//>", "d`>", "@GBK936@>", "\x01>", "한글>"] {
                bytes.extend_from_slice(prefix.as_bytes());
                bytes.extend_from_slice(&value);
                bytes.extend_from_slice(b"\r\n");
            }
        }
        let hint = &effective_path_hint(path, &bytes, codec.base);
        let reference = decode_mixed_serial(&bytes, hint, codec);
        let (text, encodings, escaped) = decode_mixed_chunk(&bytes, hint, codec);
        assert_eq!(text, reference.text);
        assert_eq!(encodings, reference.encodings_used);
        assert!(escaped > 0);
        assert_eq!(escaped, reference.escaped_bytes);
        let edited = text.replacen("a>", "z>", 1);
        let mut expected = bytes.clone();
        expected[0] = b'z';
        assert_eq!(
            encode_text_file(path, &edited, codec, &bytes).unwrap(),
            expected
        );
    }

    #[test]
    fn large_mixed_string_table_matches_serial_decoding_and_original_bytes() {
        let codec = TextCodec {
            base: TextEncoding::JP,
            comment: TextEncoding::KR,
        };
        let path = "equipment/equipment.jpn.str";
        let mut block = b"// comment\r\n".to_vec();
        for (index, (text, encoding, eol)) in [
            ("日本語の剣", TextEncoding::JP, "\r"),
            ("한글 장비", TextEncoding::KR, "\r\n"),
            ("中文装备", TextEncoding::CN, "\n"),
            ("日本語", TextEncoding::UTF8, "\n"),
        ]
        .into_iter()
        .enumerate()
        {
            block.extend_from_slice(format!("name_{index}>").as_bytes());
            block.extend_from_slice(&encoding.encode(text));
            block.extend_from_slice(eol.as_bytes());
        }
        block.extend_from_slice(b"unknown>\xff\x80\r\n");
        let mut bytes = block.repeat(4000);
        bytes.extend_from_slice(b"last>\xff");
        assert!(str_chunks(&bytes).len() > 1);

        let hint = &effective_path_hint(path, &bytes, codec.base);
        let serial = decode_mixed_serial(&bytes, hint, codec);
        assert_eq!(
            map_str_chunks(path, &bytes, codec, |part, _| part.to_owned())
                .unwrap()
                .concat(),
            serial.text
        );
        let parallel = decode_text_file(path, &bytes, codec);
        assert_eq!(parallel.text, serial.text);
        assert_eq!(parallel.encodings_used, serial.encodings_used);
        assert_eq!(parallel.escaped_bytes, serial.escaped_bytes);
        assert_eq!(parallel.has_ambiguous_bytes, serial.has_ambiguous_bytes);
        assert!(parallel.roundtrip_ok);
        assert!(
            encode_text_file(path, &parallel.text, codec, &bytes)
                .is_ok_and(|encoded| encoded == bytes)
        );
    }

    #[test]
    fn superseded_string_table_stops_instead_of_returning_a_partial_document() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let codec = TextCodec {
            base: TextEncoding::KR,
            comment: TextEncoding::KR,
        };
        let bytes = TextEncoding::KR.encode("key>문자열\r\n").repeat(30_000);
        let chunks = str_chunks(&bytes).len();
        assert!(chunks > 2);
        for stop in [1, 2, chunks + 2] {
            let calls = AtomicUsize::new(0);
            assert!(
                decode_text_file_while("a.kor.str", &bytes, codec, || calls
                    .fetch_add(1, Ordering::Relaxed)
                    < stop)
                .is_none()
            );
        }
    }

    #[test]
    fn parallel_string_table_detects_equal_lines_encoded_differently_across_chunks() {
        let path = "equipment/equipment.kor.str";
        let codec = TextCodec {
            base: TextEncoding::KR,
            comment: TextEncoding::KR,
        };
        let line = "공격력 증가 스킬 아이템 장비 설명";
        let mut bytes = TextEncoding::KR.encode(line);
        bytes.extend_from_slice(b"\r\n\r");
        bytes.extend_from_slice(&b"entry>value\r\n".repeat(24000));
        bytes.extend_from_slice(line.as_bytes());
        assert!(str_chunks(&bytes).len() > 2);
        let serial = decode_mixed_serial(
            &bytes,
            &effective_path_hint(path, &bytes, codec.base),
            codec,
        );
        let parallel = decode_text_file(path, &bytes, codec);
        assert!(serial.has_ambiguous_bytes);
        assert!(parallel.has_ambiguous_bytes);
        assert_eq!(parallel.text, serial.text);
        assert_eq!(parallel.encodings_used, serial.encodings_used);
        assert_eq!(
            encode_text_file(path, &parallel.text, codec, &bytes).unwrap(),
            bytes
        );
    }

    #[test]
    fn utf16_prefix_stops_at_complete_lines_in_the_raw_byte_budget() {
        let codec = TextCodec {
            base: TextEncoding::KR,
            comment: TextEncoding::KR,
        };
        for (bom, encode) in [
            ([0xff, 0xfe], u16::to_le_bytes as fn(u16) -> [u8; 2]),
            ([0xfe, 0xff], u16::to_be_bytes as fn(u16) -> [u8; 2]),
        ] {
            let bytes: Vec<_> = bom
                .into_iter()
                .chain("武\rA😀\nnext line".encode_utf16().flat_map(encode))
                .collect();
            assert_eq!(decode_text_prefix("test.stk", &bytes, codec, 1), "");
            assert_eq!(decode_text_prefix("test.stk", &bytes, codec, 11), "武\r");
            assert_eq!(
                decode_text_prefix("test.stk", &bytes, codec, 14),
                "武\rA😀\n"
            );
        }
    }
}

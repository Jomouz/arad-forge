// SPDX-License-Identifier: GPL-3.0-only
//! Per-archive tag indexing and parallel native comment harvesting across Classic,
//! NKPI, JP2006, and Protected archives.

use crate::core::catalog::dict::is_plain_script_ext;

use std::collections::{HashMap, HashSet};

use rayon::prelude::*;

use super::dict::{MAX_PLAIN_TEXT_BYTES, extract_path_ext, is_classic_script_magic};
use super::tags::{NativeComment, normalize_tag};
use crate::core::archive::Source;
use crate::core::archive::nkpi::decompiler::is_nkpi_script;
use crate::core::script::syntax::{TokenKind, visit_line};
use crate::core::text::TextEncoding;
use crate::core::text::mixed::decode_text_fast;

/// Per-archive tag index: version key, all tags present in this archive, and native comments
/// harvested from plain-text scripts (scoped both by file extension and archive-wide).
#[derive(Clone, Debug, Default)]
pub struct ArchiveTagIndex {
    pub version_key: String,
    pub present_tags: Vec<String>,
    /// Archive-wide top native comments per normalized tag (used in global Tag Dictionary).
    pub native_comments: HashMap<String, Vec<NativeComment>>,
    /// Per-extension scoped native comments: `(ext_lower, norm_tag) -> top comments`.
    pub native_comments_by_ext: HashMap<(String, String), Vec<NativeComment>>,
}

impl ArchiveTagIndex {
    /// Returns native comments scoped to `path_lower`'s file extension when known,
    /// preventing e.g. `.qst` / `.shp` comments from polluting `.skl` tags like `[type]`.
    pub fn native_comments_for(&self, path_lower: Option<&str>, norm: &str) -> Vec<NativeComment> {
        if let Some(p) = path_lower
            && let Some(ext) = extract_path_ext(p)
        {
            return self
                .native_comments_by_ext
                .get(&(ext.to_owned(), norm.to_owned()))
                .cloned()
                .unwrap_or_default();
        }
        self.native_comments.get(norm).cloned().unwrap_or_default()
    }

    pub fn build(source: &Source) -> Self {
        let version_key = source.version_key();
        match source {
            Source::Classic(pack) => {
                let mut strtable_tags: HashSet<String> = HashSet::new();
                if !pack.strtable.is_empty() {
                    for s in pack.strtable.iter_strings() {
                        if let Some(norm) = extract_bracket_tag(s) {
                            strtable_tags.insert(norm);
                        }
                    }
                }

                // Scan non-binary script files in parallel (O(1) magic pre-filter avoids decrypting
                // compiled `0xB0 0xD0` entries) so hybrid/plain-text PVFs harvest Korean comments.
                let indices: Vec<usize> = pack
                    .files
                    .iter()
                    .enumerate()
                    .filter_map(|(i, f)| {
                        if f.data_len == 0
                            || f.data_len > MAX_PLAIN_TEXT_BYTES
                            || pack.is_file_script(i)
                        {
                            return None;
                        }
                        if is_plain_script_ext(&f.name) && pack.has_plain_text_prefix(i) {
                            Some(i)
                        } else {
                            None
                        }
                    })
                    .collect();

                if indices.is_empty() {
                    let mut present_tags: Vec<String> = strtable_tags.into_iter().collect();
                    present_tags.sort_unstable();
                    return Self {
                        version_key,
                        present_tags,
                        native_comments: HashMap::new(),
                        native_comments_by_ext: HashMap::new(),
                    };
                }

                let codec = source.text_codec();
                let (mut tag_set, comment_counts) = indices
                    .par_iter()
                    .map_init(Vec::new, |scratch, &idx| {
                        let f = &pack.files[idx];
                        let lower = f.name.to_ascii_lowercase();
                        pack.with_file_data(idx, scratch, |raw| {
                            let text = decode_text_fast(&lower, raw, codec);
                            let ext = extract_path_ext(&lower).unwrap_or("other");
                            harvest_text_tags_and_comments(
                                &text,
                                ext,
                                codec.base == TextEncoding::JP || codec.comment == TextEncoding::JP,
                            )
                        })
                    })
                    .reduce(|| (HashSet::new(), HashMap::new()), merge_harvest_maps);

                tag_set.extend(strtable_tags);
                finalize_harvest(version_key, tag_set, comment_counts)
            }
            Source::Legacy(arc) => {
                let codec = source.text_codec();
                let (tag_set, comment_counts) = arc
                    .entries
                    .par_iter()
                    .filter(|e| {
                        e.data_len > 0
                            && e.data_len <= MAX_PLAIN_TEXT_BYTES
                            && is_plain_script_ext(&e.path_lower)
                    })
                    .filter_map(|e| {
                        let raw = arc.read_data(e);
                        if is_classic_script_magic(&raw) {
                            return None;
                        }
                        let text = decode_text_fast(&e.path_lower, &raw, codec);
                        let ext = extract_path_ext(&e.path_lower).unwrap_or("other");
                        Some(harvest_text_tags_and_comments(
                            &text,
                            ext,
                            codec.base == TextEncoding::JP || codec.comment == TextEncoding::JP,
                        ))
                    })
                    .reduce(|| (HashSet::new(), HashMap::new()), merge_harvest_maps);
                finalize_harvest(version_key, tag_set, comment_counts)
            }
            Source::Nkpi(arc) => {
                let mut set: HashSet<String> = HashSet::new();
                collect_nkpi_pool_a_tags(arc.pool_a(), arc.ansi_encoding, &mut set);
                collect_nkpi_pool_w_tags(arc.pool_w(), &mut set);
                let mut present_tags: Vec<String> = set.into_iter().collect();
                present_tags.sort_unstable();
                Self {
                    version_key,
                    present_tags,
                    native_comments: HashMap::new(),
                    native_comments_by_ext: HashMap::new(),
                }
            }
            Source::Protected(arc) => {
                let mut set: HashSet<String> = HashSet::new();
                collect_nkpi_pool_a_tags(arc.pool_a(), arc.ansi_encoding, &mut set);
                collect_nkpi_pool_w_tags(arc.pool_w(), &mut set);
                let mut present_tags: Vec<String> = set.into_iter().collect();
                present_tags.sort_unstable();
                Self {
                    version_key,
                    present_tags,
                    native_comments: HashMap::new(),
                    native_comments_by_ext: HashMap::new(),
                }
            }
            Source::Npk(_) => Self {
                version_key,
                present_tags: Vec::new(),
                native_comments: HashMap::new(),
                native_comments_by_ext: HashMap::new(),
            },
        }
    }
}

/// Extracts ordered, deduplicated `[tag]` names from a Classic `B0 D0` script byte slice.
pub fn extract_tags_from_classic_script(
    data: &[u8],
    resolve_str: impl Fn(i32) -> Option<String>,
) -> Vec<String> {
    if !is_classic_script_magic(data) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 2usize;
    while i < data.len() {
        let op = data[i];
        if op == 0x0B && i + 6 <= data.len() && data[i + 1] == 7 {
            i += 6;
            continue;
        }
        if i + 5 > data.len() {
            break;
        }
        if op == 5 {
            let val = i32::from_le_bytes(data[i + 1..i + 5].try_into().unwrap());
            if let Some(s) = resolve_str(val)
                && !s.trim_start().starts_with("[/")
            {
                let norm = normalize_tag(&s);
                if !norm.is_empty() && seen.insert(norm) {
                    out.push(s);
                }
            }
        }
        i += 5;
    }
    out
}

/// Extracts ordered, deduplicated `[tag]` names from an NKPI/Protected 5-byte token stream.
pub fn extract_tags_from_nkpi_script(
    data: &[u8],
    resolve_str: impl Fn(i32) -> String,
) -> Vec<String> {
    if !is_nkpi_script(data) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut off = if data.starts_with(&[0xB0, 0xD0]) {
        2
    } else {
        0
    };
    while off + 5 <= data.len() {
        let ty = data[off];
        if ty == 3 || ty == 4 {
            let val = i32::from_le_bytes(data[off + 1..off + 5].try_into().unwrap());
            let s = resolve_str(val);
            if !s.trim_start().starts_with("[/") {
                let norm = normalize_tag(&s);
                if !norm.is_empty() && seen.insert(norm) {
                    out.push(s);
                }
            }
        }
        off += 5;
    }
    out
}

/// Extracts ordered, deduplicated `[tag]` names from a plain-text script.
pub fn extract_tags_from_plain_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(raw_tag) = leading_bracket_tag(trimmed) {
            let norm = normalize_tag(raw_tag);
            if !norm.is_empty() && seen.insert(norm) {
                out.push(raw_tag.to_owned());
            }
        }
    }
    out
}

fn leading_bracket_tag(trimmed_line: &str) -> Option<&str> {
    if !trimmed_line.starts_with('[') {
        return None;
    }
    let close = trimmed_line.find(']')?;
    if !(2..=64).contains(&close) {
        return None;
    }
    let inner = &trimmed_line[1..close];
    if inner.starts_with('/') || inner.contains('\t') || inner.contains('=') || inner.contains('[')
    {
        return None;
    }
    Some(&trimmed_line[..=close])
}

fn extract_bracket_tag(s: &str) -> Option<String> {
    let t = s.trim();
    if t.len() < 3 || t.len() > 66 || !t.starts_with('[') || !t.ends_with(']') {
        return None;
    }
    let inner = &t[1..t.len() - 1];
    if inner.starts_with('/') || inner.contains('[') || inner.contains(']') || inner.contains('\n')
    {
        return None;
    }
    let norm = normalize_tag(t);
    if norm.is_empty() { None } else { Some(norm) }
}

fn collect_nkpi_pool_a_tags(
    pool: &[u8],
    ansi_encoding: crate::core::text::TextEncoding,
    set: &mut HashSet<String>,
) {
    let mut i = 0usize;
    while i < pool.len() {
        let start = i;
        i = memchr::memchr(0, &pool[start..]).map_or(pool.len(), |rel| start + rel);
        let slice = &pool[start..i];
        if slice.len() >= 3
            && slice.len() <= 66
            && slice[0] == b'['
            && slice[slice.len() - 1] == b']'
            && slice[1] != b'/'
        {
            let decoded: std::borrow::Cow<'_, str> = if slice.is_ascii() {
                std::borrow::Cow::Borrowed(std::str::from_utf8(slice).unwrap())
            } else {
                std::borrow::Cow::Owned(ansi_encoding.decode(slice))
            };
            if let Some(norm) = extract_bracket_tag(&decoded) {
                set.insert(norm);
            }
        }
        i += 1;
    }
}

fn collect_nkpi_pool_w_tags(
    pool: &crate::core::archive::nkpi::wide_pool::WideStringPool,
    set: &mut HashSet<String>,
) {
    use crate::core::archive::nkpi::wide_pool::WideEntry;
    pool.for_each_entry(true, |_id, entry| {
        match entry {
            WideEntry::Ascii(bytes) => {
                if (3..=66).contains(&bytes.len())
                    && bytes[0] == b'['
                    && bytes[1] != b'/'
                    && *bytes.last().unwrap() == b']'
                {
                    // SAFETY: `WideEntry::Ascii` is ASCII.
                    let s = unsafe { std::str::from_utf8_unchecked(bytes) };
                    if let Some(norm) = extract_bracket_tag(s) {
                        set.insert(norm);
                    }
                }
            }
            WideEntry::Wide(units) => {
                if (3..=66).contains(&units.len())
                    && units[0] == [b'[', 0]
                    && units[1] != [b'/', 0]
                    && *units.last().unwrap() == [b']', 0]
                {
                    let s = encoding_rs::UTF_16LE
                        .decode_without_bom_handling(units.as_flattened())
                        .0;
                    if let Some(norm) = extract_bracket_tag(&s) {
                        set.insert(norm);
                    }
                }
            }
        }
        true
    });
}

#[derive(Default, Clone, Copy)]
struct CommentCount {
    total: usize,
    with_japanese_context: usize,
}

impl CommentCount {
    fn merge(&mut self, other: Self) {
        self.total += other.total;
        self.with_japanese_context += other.with_japanese_context;
    }
}

type CommentCounts = HashMap<String, CommentCount>;
type HarvestMap = HashMap<(String, String), CommentCounts>;

// Keep harvesting line-local: an unmatched backtick in a legacy example must
// not hide unrelated tags below it. Ignore // inside a quoted operand.
fn native_inline_comment(rest: &str) -> Option<&str> {
    let (before, note) = rest.split_once("//")?;
    if !before.contains('`') {
        return Some(note);
    }
    let mut comment = None;
    let Ok(open) = visit_line(rest, false, |token| {
        if token.kind == TokenKind::Comment {
            comment = Some(&rest[token.range.start + 2..]);
        }
        Ok::<_, std::convert::Infallible>(())
    });
    // Some legacy templates omit a closing backtick before a tab-aligned
    // annotation. Don't apply this recovery to URLs or balanced literals.
    comment.or_else(|| (open && before.ends_with('\t') && !note.contains('`')).then_some(note))
}

fn harvest_text_tags_and_comments(
    text: &str,
    ext: &str,
    japanese_codec: bool,
) -> (HashSet<String>, HarvestMap) {
    let mut tags: HashSet<String> = HashSet::new();
    let mut comments: HarvestMap = HashMap::new();
    let mut prev_comment: Option<&str> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            prev_comment = None;
            continue;
        }
        if let Some(cmt) = trimmed
            .strip_prefix("//")
            .or_else(|| strip_hash_comment(trimmed))
        {
            let cmt = cmt.trim();
            if is_useful_native_comment(cmt) {
                prev_comment = Some(cmt);
            } else {
                prev_comment = None;
            }
            continue;
        }
        if let Some(raw_tag) = leading_bracket_tag(trimmed) {
            let norm = normalize_tag(raw_tag);
            if !norm.is_empty() {
                tags.insert(norm.clone());
                // 1) Inline comment on the same line: `[tag] ... // comment`
                if let Some(inline) = native_inline_comment(&trimmed[raw_tag.len()..]) {
                    let inline = inline.trim();
                    if is_useful_native_comment(inline) {
                        comments
                            .entry((ext.to_owned(), norm.clone()))
                            .or_default()
                            .entry(inline.to_owned())
                            .or_default()
                            .total += 1;
                    }
                }
                // 2) Preceding comment-only line: `// comment`
                if let Some(prev) = prev_comment {
                    comments
                        .entry((ext.to_owned(), norm))
                        .or_default()
                        .entry(prev.to_owned())
                        .or_default()
                        .total += 1;
                }
            }
        }
        prev_comment = None;
    }

    // Use only nearby native comments as evidence, not script literals, the
    // archive locale alone, or half-width kana from a misdecoded byte stream.
    if japanese_codec {
        let mut kana = 0;
        let mut hangul = false;
        for ch in comments
            .values()
            .flat_map(|map| map.keys())
            .flat_map(|s| s.chars())
        {
            kana += usize::from(matches!(ch, 'ぁ'..='ゖ' | 'ァ'..='ヺ'));
            hangul |= cjk_script(ch) == Some(Script::Hangul);
        }
        if kana >= 2 && !hangul {
            for count in comments.values_mut().flat_map(|map| map.values_mut()) {
                count.with_japanese_context = count.total;
            }
        }
    }
    (tags, comments)
}

fn merge_harvest_maps(
    mut a: (HashSet<String>, HarvestMap),
    b: (HashSet<String>, HarvestMap),
) -> (HashSet<String>, HarvestMap) {
    a.0.extend(b.0);
    for (key, map) in b.1 {
        let entry = a.1.entry(key).or_default();
        for (text, cnt) in map {
            entry.entry(text).or_default().merge(cnt);
        }
    }
    a
}

fn finalize_harvest(
    version_key: String,
    tag_set: HashSet<String>,
    comment_counts: HarvestMap,
) -> ArchiveTagIndex {
    let mut present_tags: Vec<String> = tag_set.into_iter().collect();
    present_tags.sort_unstable();

    let mut global_counts: HashMap<String, CommentCounts> = HashMap::new();
    let mut native_comments_by_ext: HashMap<(String, String), Vec<NativeComment>> =
        HashMap::with_capacity(comment_counts.len());

    for ((ext, tag), map) in comment_counts {
        let g = global_counts.entry(tag.clone()).or_default();
        for (text, cnt) in &map {
            g.entry(text.clone()).or_default().merge(*cnt);
        }
        let items = top_native_comments(map);
        if !items.is_empty() {
            native_comments_by_ext.insert((ext, tag), items);
        }
    }

    let mut native_comments: HashMap<String, Vec<NativeComment>> =
        HashMap::with_capacity(global_counts.len());
    for (tag, map) in global_counts {
        let items = top_native_comments(map);
        if !items.is_empty() {
            native_comments.insert(tag, items);
        }
    }

    ArchiveTagIndex {
        version_key,
        present_tags,
        native_comments,
        native_comments_by_ext,
    }
}

fn top_native_comments(map: CommentCounts) -> Vec<NativeComment> {
    let mut items: Vec<NativeComment> = map
        .into_iter()
        .map(|(text, count)| NativeComment {
            lang: match classify_comment_lang(&text) {
                "中" if count.with_japanese_context == count.total
                    && TextEncoding::JP.can_encode(&text) =>
                {
                    "日"
                }
                lang => lang,
            },
            text,
            count: count.total,
        })
        .collect();
    // Prioritize original Korean Neople developer comments (`"韩"`), then frequency.
    items.sort_by(|a, b| {
        (b.lang == "韩")
            .cmp(&(a.lang == "韩"))
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| a.text.cmp(&b.text))
    });
    items.truncate(3);
    items
}

fn strip_hash_comment(trimmed: &str) -> Option<&str> {
    let rest = trimmed.strip_prefix('#')?;
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("#pvf_file") {
        return None;
    }
    Some(rest)
}

fn is_useful_native_comment(s: &str) -> bool {
    if s.is_empty() || s.chars().count() > 80 || s.contains('\u{FFFD}') {
        return false;
    }
    s.chars().any(|ch| cjk_script(ch).is_some())
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Script {
    // Shared ideographs alone are ambiguous. Keep the existing Chinese fallback;
    // kana and then Hangul are stronger evidence in mixed comments.
    Han,
    Kana,
    Hangul,
}

fn cjk_script(ch: char) -> Option<Script> {
    match ch {
        '가'..='힣' | 'ㄱ'..='ㆎ' | '\u{1100}'..='\u{11ff}' => Some(Script::Hangul),
        // Exclude shared punctuation (・) and standalone length/voicing marks.
        'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ｦ'..='ｯ' | 'ｱ'..='ﾝ' => Some(Script::Kana),
        '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' => Some(Script::Han),
        _ => None,
    }
}

/// Returns `true` when `s` appears to be a non-Chinese foreign script name or comment:
/// contains Korean Hangul or Japanese Kana (even when mixed with Hanja/Kanji),
/// or contains ASCII letters with no CJK ideographs (excluding internal `.str` placeholder keys).
pub fn is_foreign_script_name(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.starts_with("未找到字符串") {
        return false;
    }
    let mut has_cjk = false;
    let mut has_ascii_alpha = false;
    for ch in trimmed.chars() {
        match cjk_script(ch) {
            Some(Script::Hangul | Script::Kana) => return true,
            Some(Script::Han) => has_cjk = true,
            None => has_ascii_alpha |= ch.is_ascii_alphabetic(),
        }
    }
    if has_cjk || !has_ascii_alpha {
        return false;
    }
    // Exclude raw `<id::key>` links and internal snake_case `.str` identifier placeholders
    // such as `name_100300003` or `3choroset_name_amulet`.
    if trimmed.starts_with('<') && trimmed.ends_with('>') && trimmed.contains("::") {
        return false;
    }
    if !trimmed.contains(' ')
        && trimmed.contains('_')
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        return false;
    }
    true
}

pub(crate) fn classify_comment_lang(s: &str) -> &'static str {
    match s.chars().filter_map(cjk_script).max() {
        Some(Script::Hangul) => "韩",
        Some(Script::Kana) => "日",
        Some(Script::Han) => "中",
        None => "原",
    }
}

#[test]
fn comment_language_uses_letters_not_shared_punctuation() {
    for (text, expected) in [
        ("攻击・防御", "中"),
        ("装備の効果", "日"),
        ("ｽｷﾙ効果", "日"),
        ("・ー", "原"),
        ("HP +10", "原"),
        ("한", "韩"),
        ("攻击力 / 공격력", "韩"),
        ("攻撃力", "中"),
        ("技能等级", "中"),
    ] {
        assert_eq!(classify_comment_lang(text), expected, "{text}");
        assert_eq!(is_useful_native_comment(text), expected != "原", "{text}");
    }
    assert!(!is_foreign_script_name("攻击・防御"));
    assert!(is_foreign_script_name("ｽｷﾙ効果"));
}

#[test]
fn legacy_unclosed_operand_keeps_tab_aligned_notes_only() {
    assert_eq!(
        native_inline_comment(" `file.ani\t\t// 설명"),
        Some(" 설명")
    );
    assert_eq!(native_inline_comment(" `a\t\t// 説明`"), None);
    assert_eq!(native_inline_comment(" `https://かな"), None);
    assert_eq!(
        native_inline_comment(" `https://かな` // 说明"),
        Some(" 说明")
    );
}

#[test]
fn han_comments_need_consistent_japanese_context() {
    let harvest = |text: &str, jp| harvest_text_tags_and_comments(text, "equ", jp);
    let lang = |(_, counts)| {
        finalize_harvest(String::new(), HashSet::new(), counts).native_comments["power"][0].lang
    };
    let text = "[power] // 攻撃力\n[cost] // スキルの消費";
    assert_eq!(lang(harvest(text, true)), "日");
    assert_eq!(lang(harvest(text, false)), "中");
    for ambiguous in [
        "[power] // 攻撃力",
        "[power] `かな` // 攻撃力",
        "[power] `// かな` // 攻撃力",
        "[power] // 攻撃力\n[cost] `// かな`",
        "[text] `unfinished\n[power] // 攻撃力",
        "[power] // 攻撃力\n[cost] // ｽｷﾙ",
        "[power] // 攻撃力\n[cost] // スキル\n[test] // 공격력",
        "[power] // 攻击力\n[cost] // スキル",
    ] {
        assert_eq!(lang(harvest(ambiguous, true)), "中", "{ambiguous}");
    }
    assert_eq!(
        lang(merge_harvest_maps(
            harvest(text, true),
            harvest("[power] // 攻撃力", true)
        )),
        "中"
    );
}

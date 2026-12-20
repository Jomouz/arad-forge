// SPDX-License-Identifier: GPL-3.0-only
//! Classic PVF binary index tables:
//! - `StringTable` (`stringtable.bin` loader, per-entry CJK smart decoder, reverse map, serializer)
//! - `ListFileTable` (`<dir>/<dir>.lst` binary ID lookup map)

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rayon::prelude::*;

use crate::core::archive::classic::pack::{ClassicPack, PvfFile};
use crate::core::archive::crypto::{normalize_archive_path, read_i32_le};
use crate::core::text::detect::decode_smart_slice;
use crate::core::text::encoding::TextEncoding;
use crate::core::text::greed;
use crate::core::text::search::KeywordMatcher;

#[derive(Clone, Debug, Default)]
pub struct StringTable {
    // Copy-on-write identity distinguishes even same-length replacements. A
    // checkpoint shares this token, never the potentially huge index or payload.
    version: Arc<()>,
    encoding: TextEncoding,
    auto_mixed: bool,
    items: Vec<StringItem>,
    index_by_content: HashMap<Arc<str>, usize>,
    prefix_padding: Vec<u8>,
    trailer: Vec<u8>,
    pub name_label: Option<i32>,
    pub updated: bool,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct StringItem {
    raw: Box<[u8]>,
    content: Arc<str>,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct TableCheckpoint {
    #[cfg_attr(feature = "gui", serde(skip))]
    version: Arc<()>,
    len: usize,
    updated: bool,
    name_label: Option<i32>,
}

impl TableCheckpoint {
    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.version, &other.version)
            && self.len == other.len
            && self.updated == other.updated
            && self.name_label == other.name_label
    }
}

/// The compiler only appends. Keep exact bytes (including legacy symbol
/// encodings), not decoded text that might re-encode differently on redo.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct StringDelta {
    before: TableCheckpoint,
    after: TableCheckpoint,
    added: Vec<StringItem>,
}

impl StringDelta {
    #[cfg(feature = "gui")]
    pub(crate) fn bind_recovered_version(&mut self, table: &StringTable) -> Result<(), String> {
        if self.before.len.checked_add(self.added.len()) != Some(self.after.len)
            || self.before.len < table.len()
        {
            return Err("恢复记录中的字符串表长度不一致".into());
        }
        self.before.version = table.version.clone();
        self.after.version = table.version.clone();
        Ok(())
    }

    /// A script stores IDs, not the new strings. Include the starting ID and
    /// entry boundaries so equal concatenated payloads cannot alias by layout.
    pub(crate) fn crc32(&self) -> u32 {
        let mut hash = crc32fast::Hasher::new();
        hash.update(&(self.before.len as u64).to_le_bytes());
        for item in &self.added {
            hash.update(&(item.raw.len() as u64).to_le_bytes());
            hash.update(&item.raw);
        }
        hash.finalize()
    }
}

impl StringTable {
    pub fn new(encoding: TextEncoding) -> Self {
        Self {
            version: Arc::default(),
            encoding,
            auto_mixed: false,
            items: Vec::new(),
            index_by_content: HashMap::new(),
            prefix_padding: Vec::new(),
            trailer: Vec::new(),
            name_label: None,
            updated: false,
        }
    }

    /// Loads `stringtable.bin`. When `auto_mixed` is `true`, each non-ASCII entry is decoded
    /// in parallel using per-entry CJK detection while preserving original raw bytes.
    pub fn load(
        &mut self,
        bytes: &[u8],
        encoding: TextEncoding,
        auto_mixed: bool,
    ) -> Result<(), String> {
        if bytes.len() < 4 {
            return Err("stringtable.bin 长度不足 4 字节".into());
        }
        let count = read_i32_le(bytes, 0);
        if count < 0 {
            return Err(format!("stringtable.bin 计数异常: {count}"));
        }
        let count = count as usize;
        let index_end = 4 + (count + 1) * 4;
        if bytes.len() < index_end {
            return Err("stringtable.bin 偏移表越界".into());
        }
        let payload_start = read_i32_le(bytes, 4) as usize;
        let payload_end = read_i32_le(bytes, index_end - 4) as usize;
        if payload_start < index_end - 4
            || payload_end < payload_start
            || payload_end > bytes.len() - 4
        {
            return Err("stringtable.bin 字符串数据范围异常".into());
        }

        // Validate all offsets before decoding or changing the live table.
        for i in 0..count {
            let off1 = read_i32_le(bytes, i * 4 + 4);
            let off2 = read_i32_le(bytes, i * 4 + 8);
            if off1 < 0 || off2 < off1 {
                return Err(format!("stringtable.bin 第 {i} 项偏移异常: {off1}..{off2}"));
            }
            let end = (off2 as usize).saturating_add(4);
            if end > bytes.len() {
                let start = (off1 as usize).saturating_add(4);
                return Err(format!("stringtable.bin 第 {i} 项数据越界: {start}..{end}"));
            }
        }

        // Use the existing offset table rather than allocating a pair of
        // machine-sized offsets per item just for the parallel map.
        let decode_span = |i: usize| {
            let start = read_i32_le(bytes, i * 4 + 4) as usize + 4;
            let end = read_i32_le(bytes, i * 4 + 8) as usize + 4;
            let slice = &bytes[start..end];
            StringItem {
                raw: slice.into(),
                content: decode_smart_slice(slice, encoding, auto_mixed).into(),
            }
        };
        let items: Vec<StringItem> = if count >= 2_048 {
            (0..count).into_par_iter().map(decode_span).collect()
        } else {
            (0..count).map(decode_span).collect()
        };

        self.version = Arc::default();
        self.encoding = encoding;
        self.auto_mixed = auto_mixed;
        self.prefix_padding = bytes[index_end..4 + payload_start].to_vec();
        self.trailer = bytes[4 + payload_end..].to_vec();
        self.index_by_content.clear();
        self.index_by_content.reserve(count);
        for (i, item) in items.iter().enumerate() {
            self.index_by_content
                .entry(item.content.clone())
                .or_insert(i);
        }
        self.items = items;
        self.updated = false;
        self.name_label = self.get_index("[name]").map(|idx| idx as i32);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter_strings(&self) -> impl Iterator<Item = &str> {
        self.items.iter().map(|it| it.content.as_ref())
    }

    pub fn get(&self, index: i32) -> String {
        if index < 0 || (index as usize) >= self.items.len() {
            return format!("字符串索引错误::{index}");
        }
        self.items[index as usize].content.to_string()
    }

    pub fn get_str(&self, index: i32) -> Option<&str> {
        if index < 0 {
            return None;
        }
        self.items.get(index as usize).map(|it| it.content.as_ref())
    }

    pub(super) fn uses_greed_symbols(&self, index: i32) -> bool {
        self.items
            .get(index as usize)
            .is_some_and(|item| greed::is_symbols(&item.raw))
    }

    pub(super) fn get_greed(&self, index: i32) -> Cow<'_, str> {
        match self.items.get(index as usize) {
            Some(item) => {
                greed::decode_symbols(&item.raw).map_or(Cow::Borrowed(&item.content), Cow::Owned)
            }
            None => Cow::Owned(self.get(index)),
        }
    }

    pub(super) fn intern_greed(&mut self, text: &str) -> Result<u32, String> {
        let bytes = greed::encode_symbols(text).ok_or(greed::INVALID_GRID)?;
        let content = decode_smart_slice(&bytes, self.encoding, self.auto_mixed);
        if let Some(index) = self.get_index(&content)
            && self.items[index].raw.as_ref() == bytes
        {
            return Ok(index as u32);
        }
        Ok(self.push(&content, bytes) as u32)
    }

    pub fn get_index(&self, s: &str) -> Option<usize> {
        self.index_by_content.get(s).copied()
    }

    pub fn add(&mut self, s: &str) -> usize {
        let enc = if self.auto_mixed {
            pick_lossless_encoding_for_str(s, self.encoding)
        } else {
            self.encoding
        };
        self.push(s, enc.encode(s))
    }

    fn push(&mut self, s: &str, raw: Vec<u8>) -> usize {
        Arc::make_mut(&mut self.version);
        let idx = self.items.len();
        let content: Arc<str> = s.into();
        self.index_by_content.entry(content.clone()).or_insert(idx);
        self.items.push(StringItem {
            raw: raw.into_boxed_slice(),
            content,
        });
        self.updated = true;
        if s == "[name]" && self.name_label.is_none() {
            self.name_label = Some(idx as i32);
        }
        idx
    }

    pub fn get_or_add(&mut self, s: &str) -> usize {
        if let Some(idx) = self.get_index(s) {
            idx
        } else {
            self.add(s)
        }
    }

    pub(crate) fn intern(&mut self, s: &str) -> Result<u32, String> {
        if let Some(index) = self.get_index(s) {
            return Ok(index as u32);
        }
        let mut encodings = vec![self.encoding];
        if self.auto_mixed {
            encodings.extend([
                TextEncoding::KR,
                TextEncoding::JP,
                TextEncoding::CN,
                TextEncoding::TW,
            ]);
        }
        for encoding in encodings {
            if encoding.can_encode(s) {
                let bytes = encoding.encode(s);
                if decode_smart_slice(&bytes, self.encoding, self.auto_mixed) == s
                    && encoding.decode(&bytes) == s
                    && !s.contains('\0')
                {
                    return Ok(self.push(s, bytes) as u32);
                }
            }
        }
        Err(format!(
            "字符串在 {} 编码下无法无损保存: {s}",
            self.encoding.short_name()
        ))
    }

    pub(crate) fn checkpoint(&self) -> TableCheckpoint {
        TableCheckpoint {
            version: self.version.clone(),
            len: self.len(),
            updated: self.updated,
            name_label: self.name_label,
        }
    }

    pub(crate) fn at_checkpoint(&self, expected: &TableCheckpoint) -> bool {
        self.checkpoint().matches(expected)
    }

    pub(crate) fn additions_since(&self, before: TableCheckpoint) -> Option<StringDelta> {
        (self.len() > before.len).then(|| StringDelta {
            added: self.items[before.len..].to_vec(),
            before,
            after: self.checkpoint(),
        })
    }

    /// Validate the entire chain before installing any changes. Callers supply
    /// deltas in chronological order, also for a backwards checkout.
    pub(crate) fn apply_deltas<'a>(
        &mut self,
        deltas: impl Iterator<Item = &'a StringDelta> + Clone,
        undo: bool,
    ) -> Result<(), String> {
        let Some(first) = deltas.clone().next() else {
            return Ok(());
        };
        let mut expected = &first.before;
        for delta in deltas.clone() {
            if !expected.matches(&delta.before) {
                return Err("字符串表历史不连续，已取消操作".into());
            }
            expected = &delta.after;
        }
        if !self.at_checkpoint(if undo { expected } else { &first.before }) {
            return Err("字符串表已变化，已取消操作".into());
        }
        if undo {
            self.rollback(first.before.clone());
        } else {
            for delta in deltas {
                for item in &delta.added {
                    let index = self.items.len();
                    self.index_by_content
                        .entry(item.content.clone())
                        .or_insert(index);
                    self.items.push(item.clone());
                }
            }
            self.restore_metadata(expected);
        }
        Ok(())
    }

    fn restore_metadata(&mut self, checkpoint: &TableCheckpoint) {
        self.version = checkpoint.version.clone();
        self.updated = checkpoint.updated;
        self.name_label = checkpoint.name_label;
    }

    pub(crate) fn without_changes<T>(&mut self, operation: impl FnOnce(&mut Self) -> T) -> T {
        let checkpoint = self.checkpoint();
        let result = operation(self);
        self.rollback(checkpoint);
        result
    }

    pub(super) fn rollback(&mut self, checkpoint: TableCheckpoint) {
        let len = checkpoint.len;
        for item in self.items.drain(len..) {
            if self
                .index_by_content
                .get(&item.content)
                .is_some_and(|&index| index >= len)
            {
                self.index_by_content.remove(&item.content);
            }
        }
        self.restore_metadata(&checkpoint);
    }

    pub fn find(&self, out: &mut HashSet<i32>, keyword: &str, start_match: bool, use_like: bool) {
        let matcher = KeywordMatcher::new(keyword, start_match, use_like);
        for (i, item) in self.items.iter().enumerate() {
            if matcher.matches(&item.content) {
                out.insert(i as i32);
            }
        }
    }

    /// Serializes the string table back to `stringtable.bin` format.
    pub fn create_string_table(&self) -> Vec<u8> {
        let count = self.items.len();
        let base_offset = count * 4 + 4 + self.prefix_padding.len();
        let total_data: usize = self.items.iter().map(|it| it.raw.len()).sum();

        let mut out = Vec::with_capacity(4 + base_offset + total_data + self.trailer.len());
        out.extend_from_slice(&(count as u32).to_le_bytes());

        let mut acc = 0usize;
        for it in &self.items {
            out.extend_from_slice(&((base_offset + acc) as u32).to_le_bytes());
            acc += it.raw.len();
        }
        out.extend_from_slice(&((base_offset + acc) as u32).to_le_bytes());
        out.extend_from_slice(&self.prefix_padding);

        for it in &self.items {
            out.extend_from_slice(&it.raw);
        }
        out.extend_from_slice(&self.trailer);
        out
    }
}

/// Extracts raw non-ASCII byte slices directly from a Classic `stringtable.bin` buffer
/// for archive-level CJK encoding detection.
pub fn collect_stringtable_samples(bytes: &[u8], limit: usize) -> Vec<&[u8]> {
    if bytes.len() < 4 {
        return Vec::new();
    }
    let count = read_i32_le(bytes, 0);
    if count <= 0 {
        return Vec::new();
    }
    let count = count as usize;
    if bytes.len() < 4 + (count + 1) * 4 {
        return Vec::new();
    }
    let step = (count / limit.max(1)).max(1);
    let mut out = Vec::with_capacity(count.min(limit));
    for i in (0..count).step_by(step) {
        let off1 = read_i32_le(bytes, i * 4 + 4);
        let off2 = read_i32_le(bytes, i * 4 + 8);
        if off1 < 0 || off2 <= off1 {
            continue;
        }
        let start = (off1 as usize).saturating_add(4);
        let end = (off2 as usize).saturating_add(4);
        if end > bytes.len() {
            break;
        }
        let slice = &bytes[start..end];
        if slice.iter().any(|&b| b >= 0x80) {
            out.push(slice);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn pick_lossless_encoding_for_str(s: &str, base: TextEncoding) -> TextEncoding {
    if s.is_ascii() || base.can_encode(s) {
        return base;
    }
    let has_hangul = s
        .chars()
        .any(|c| matches!(c, '\u{AC00}'..='\u{D7A3}' | '\u{3131}'..='\u{318E}'));
    let has_kana = s
        .chars()
        .any(|c| matches!(c, '\u{3041}'..='\u{3096}' | '\u{30A1}'..='\u{30FA}'));
    if has_hangul && TextEncoding::KR.can_encode(s) {
        return TextEncoding::KR;
    }
    if has_kana && TextEncoding::JP.can_encode(s) {
        return TextEncoding::JP;
    }
    for enc in [
        TextEncoding::CN,
        TextEncoding::TW,
        TextEncoding::JP,
        TextEncoding::KR,
    ] {
        if enc.can_encode(s) {
            return enc;
        }
    }
    base
}

// ---------------------------------------------------------------------------
// `.lst` code table (`ListFileTable`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct LstFileMap {
    primary: HashMap<String, i32>,
    /// Sparse map storing any additional distinct IDs when the same path is registered multiple times.
    extra: HashMap<String, Vec<i32>>,
}

impl LstFileMap {
    fn insert(&mut self, full: String, code: i32) {
        use std::collections::hash_map::Entry;
        match self.primary.entry(full) {
            Entry::Vacant(v) => {
                v.insert(code);
            }
            Entry::Occupied(o) => {
                if *o.get() != code {
                    let list = self.extra.entry(o.key().clone()).or_default();
                    if !list.contains(&code) {
                        list.push(code);
                    }
                }
            }
        }
    }

    fn get_with_extra(&self, key: &str) -> Option<(i32, Vec<i32>)> {
        let &first = self.primary.get(key)?;
        let extra = self.extra.get(key).cloned().unwrap_or_default();
        Some((first, extra))
    }

    fn is_empty(&self) -> bool {
        self.primary.is_empty()
    }

    fn all_lst_targets(&self) -> bool {
        self.primary.keys().all(|k| k.ends_with(".lst"))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ListFileTable {
    by_base: HashMap<String, (String, Arc<LstFileMap>)>,
    by_lst: BTreeMap<String, Arc<LstFileMap>>,
    pub(crate) all_lst_paths: Vec<String>,
}

fn path_fix(path: &str) -> String {
    let mut s = normalize_archive_path(path);
    if !s.is_empty() && !s.ends_with('/') {
        s.push('/');
    }
    s
}

/// Fast zero-allocation pre-filter on raw archive entry names before calling `normalized_key()`.
#[inline]
fn maybe_lst_raw_name(name: &str) -> bool {
    let b = name.as_bytes();
    let len = b.len();
    if len >= 4 && b[len - 4..].eq_ignore_ascii_case(b".lst") {
        return true;
    }
    if len >= 8 && b[len - 8..len - 3].eq_ignore_ascii_case(b".lst.") {
        return true;
    }
    false
}

/// Joins already-normalized `prefix` (ending with `/`) and raw `.lst` relative path in a single
/// allocation on the common clean-path fast path.
fn join_lst_entry_path(prefix: &str, raw_rel: &str) -> Option<String> {
    let trimmed = raw_rel.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let is_clean = !bytes.starts_with(b"/")
        && !bytes.contains(&b'\\')
        && !trimmed.contains("//")
        && !trimmed.contains("/.")
        && !trimmed.starts_with('.');
    if is_clean {
        let mut full = String::with_capacity(prefix.len() + trimmed.len());
        full.push_str(prefix);
        for ch in trimmed.chars() {
            full.push(ch.to_ascii_lowercase());
        }
        return Some(full);
    }
    let rel = crate::core::catalog::normalize_rel_path(trimmed);
    if rel.is_empty() {
        return None;
    }
    let mut full = String::with_capacity(prefix.len() + rel.len());
    full.push_str(prefix);
    full.push_str(&rel);
    Some(full)
}

fn resolve_classic_lst_target(
    pack: &ClassicPack,
    norm_lst_key: &str,
    prefix: &str,
    raw_rel: &str,
) -> Option<String> {
    if prefix == "list/" {
        let root = join_lst_entry_path("", raw_rel)?;
        if pack.index.contains_key(&root) {
            return Some(root);
        }
        for domain in crate::core::archive::lst::list_registry_domain_dirs(norm_lst_key) {
            let candidate = format!("{domain}/{root}");
            if pack.index.contains_key(&candidate) {
                return Some(candidate);
            }
        }
        let under_list = format!("list/{root}");
        if pack.index.contains_key(&under_list) {
            return Some(under_list);
        }
        return Some(root);
    }
    let full = join_lst_entry_path(prefix, raw_rel)?;
    if !pack.index.contains_key(&full)
        && let Some(root) = join_lst_entry_path("", raw_rel)
        && pack.index.contains_key(&root)
    {
        return Some(root);
    }
    Some(full)
}

fn parse_lst_entries(
    pack: &ClassicPack,
    idx: usize,
    norm_lst_key: &str,
    prefix: &str,
    scratch: &mut Vec<u8>,
) -> LstFileMap {
    let file = &pack.files[idx];
    let mut dic = LstFileMap::default();
    if pack.is_file_script(idx) && file.data_len >= 12 {
        pack.with_file_data(idx, scratch, |data| {
            let approx = (data.len().saturating_sub(2)) / 10;
            dic.primary.reserve(approx);
            let mut i = 2usize;
            while i + 5 <= data.len() {
                if data[i] == 11 && i + 6 <= data.len() && data[i + 1] == 7 {
                    i += 6;
                    continue;
                }
                if i + 10 <= data.len() && data[i] == 2 && matches!(data[i + 5], 6..=8) {
                    let code = read_i32_le(data, i + 1);
                    let str_idx = read_i32_le(data, i + 6);
                    if let Some(raw_rel) = pack.strtable.get_str(str_idx)
                        && let Some(full) =
                            resolve_classic_lst_target(pack, norm_lst_key, prefix, raw_rel)
                    {
                        dic.insert(full, code);
                    }
                    i += 10;
                    continue;
                }
                i += 5;
            }
        });
    } else if !pack.is_file_script(idx) {
        let raw = pack.file_data(idx);
        let text = pack.encoding.decode(&raw);
        for (code, rel) in crate::core::archive::classic::stringview::parse_text_n_string_lst(&text)
        {
            if let Some(full) = resolve_classic_lst_target(pack, norm_lst_key, prefix, &rel) {
                dic.insert(full, code);
            }
        }
    }
    dic
}

pub(crate) fn is_regional_lst_suffix(suf: &str) -> bool {
    matches!(
        suf,
        "chi" | "chn" | "jap" | "jpn" | "kor" | "twn" | "eng" | "usa"
    )
}

pub(crate) fn is_lst_file_path(norm_key: &str) -> bool {
    let fname = norm_key.rsplit('/').next().unwrap_or(norm_key);
    if fname.ends_with(".lst") {
        return true;
    }
    if let Some((_, suf)) = fname.rsplit_once(".lst.") {
        return is_regional_lst_suffix(suf);
    }
    false
}

/// Returns `true` for `.lst` tables that map numeric IDs to display strings or parameters
/// rather than archive file paths (e.g. root `*name.lst` tables and `operatingvalue.lst`).
pub(crate) fn is_non_file_index_lst(norm_key: &str) -> bool {
    let fname = norm_key.rsplit('/').next().unwrap_or(norm_key);
    if !norm_key.contains('/') {
        return !super::stringview::STRING_LINK_LST_CANDIDATES.contains(&norm_key)
            && !norm_key.starts_with("string.");
    }
    matches!(
        fname,
        "operatingvalue.lst" | "mapinfo.lst" | "notclearquestbyticket.lst" | "regionlinkindex.lst"
    )
}

pub(crate) fn is_regional_lst_path(norm_key: &str) -> bool {
    const REGIONAL_SUFFIXES: &[&str] = &[
        ".kor.lst", ".jpn.lst", ".chn.lst", ".twn.lst", ".usa.lst", "_kor.lst", "_jpn.lst",
        "_chn.lst", "_twn.lst", "_usa.lst",
    ];
    if REGIONAL_SUFFIXES.iter().any(|suf| norm_key.ends_with(suf)) {
        return true;
    }
    let fname = norm_key.rsplit('/').next().unwrap_or(norm_key);
    if let Some((_, suf)) = fname.rsplit_once(".lst.") {
        return is_regional_lst_suffix(suf);
    }
    false
}

pub(crate) fn is_backup_lst_path(norm_key: &str) -> bool {
    let fname = norm_key.rsplit('/').next().unwrap_or(norm_key);
    fname.starts_with("old ")
        || fname.starts_with("old_")
        || fname.contains("backup")
        || fname.contains(".bak")
}

fn is_redundant_regional_lst(norm_key: &str, pack: &ClassicPack) -> bool {
    const REGIONAL_SUFFIXES: &[&str] = &[
        ".kor.lst", ".jpn.lst", ".chn.lst", ".twn.lst", ".usa.lst", "_kor.lst", "_jpn.lst",
        "_chn.lst", "_twn.lst", "_usa.lst",
    ];
    for suf in REGIONAL_SUFFIXES {
        if let Some(stem) = norm_key.strip_suffix(suf) {
            let canonical_sibling = format!("{stem}.lst");
            if pack.get_file_index(&canonical_sibling).is_some() {
                return true;
            }
        }
    }
    false
}

fn is_canonical_dir_lst(base: &str, prefix: &str, norm_key: &str) -> bool {
    let leaf = base.rsplit('/').next().unwrap_or(base);
    let canonical = format!("{prefix}{leaf}.lst");
    norm_key == canonical || (base == "n_quest" && norm_key == format!("{prefix}quest.lst"))
}

impl ListFileTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load(&mut self, pack: &ClassicPack) {
        self.by_base.clear();
        self.by_lst.clear();
        self.all_lst_paths.clear();

        let mut parse_jobs: Vec<(usize, String, String, String)> = Vec::new();
        for (idx, file) in pack.files.iter().enumerate() {
            if !maybe_lst_raw_name(&file.name) {
                continue;
            }
            let norm_key = file.normalized_key();
            if !is_lst_file_path(&norm_key) {
                continue;
            }
            self.all_lst_paths.push(norm_key.clone());
            if file.data_len == 0
                || !norm_key.ends_with(".lst")
                || is_non_file_index_lst(&norm_key)
                || is_redundant_regional_lst(&norm_key, pack)
            {
                continue;
            }
            let Some((base, _)) = norm_key.rsplit_once('/') else {
                continue;
            };
            if base.is_empty() {
                continue;
            }
            let prefix = path_fix(base);
            let base_owned = base.to_owned();
            parse_jobs.push((idx, norm_key, base_owned, prefix));
        }

        let parsed: Vec<(String, String, String, LstFileMap)> = parse_jobs
            .into_par_iter()
            .map_init(Vec::new, |scratch, (idx, norm_key, base, prefix)| {
                let dic = parse_lst_entries(pack, idx, &norm_key, &prefix, scratch);
                (norm_key, base, prefix, dic)
            })
            .collect();

        for (norm_key, base, prefix, dic) in parsed {
            if dic.is_empty() || dic.all_lst_targets() {
                continue;
            }
            let dic = Arc::new(dic);
            if is_canonical_dir_lst(&base, &prefix, &norm_key) {
                self.by_base.insert(base, (norm_key.clone(), dic.clone()));
            }
            self.by_lst.insert(norm_key, dic);
        }
        self.all_lst_paths.sort_unstable();
        self.all_lst_paths.dedup();
    }

    fn reload_single_lst(&mut self, pack: &ClassicPack, norm_key: &str) {
        let Some(idx) = pack.get_file_index(norm_key) else {
            self.by_lst.remove(norm_key);
            if let Some((base, _)) = norm_key.rsplit_once('/')
                && self.by_base.get(base).is_some_and(|(p, _)| p == norm_key)
            {
                self.by_base.remove(base);
            }
            return;
        };
        let file = &pack.files[idx];
        let base_opt = norm_key.rsplit_once('/').map(|(b, _)| b);
        if file.data_len == 0
            || !norm_key.ends_with(".lst")
            || is_non_file_index_lst(norm_key)
            || is_redundant_regional_lst(norm_key, pack)
            || base_opt.is_none_or(str::is_empty)
        {
            self.by_lst.remove(norm_key);
            if let Some(base) = base_opt
                && self.by_base.get(base).is_some_and(|(p, _)| p == norm_key)
            {
                self.by_base.remove(base);
            }
            return;
        }
        let base = base_opt.unwrap();
        let prefix = path_fix(base);
        let mut scratch = Vec::new();
        let dic = parse_lst_entries(pack, idx, norm_key, &prefix, &mut scratch);
        if dic.is_empty() || dic.all_lst_targets() {
            self.by_lst.remove(norm_key);
            if self.by_base.get(base).is_some_and(|(p, _)| p == norm_key) {
                self.by_base.remove(base);
            }
            return;
        }
        let dic = Arc::new(dic);
        if is_canonical_dir_lst(base, &prefix, norm_key) {
            self.by_base
                .insert(base.to_owned(), (norm_key.to_owned(), dic.clone()));
        }
        self.by_lst.insert(norm_key.to_owned(), dic);
    }

    /// Incrementally reloads a single `.lst` file in-place (and refreshes sibling `.lst` files
    /// in the same directory so regional fallbacks and canonical `by_base` mappings stay in sync).
    pub(crate) fn reload_lst_file(&mut self, pack: &ClassicPack, norm_key: &str) {
        if !is_lst_file_path(norm_key) {
            return;
        }
        if pack.get_file_index(norm_key).is_none() {
            self.remove_lst_file(norm_key);
        } else if let Err(pos) = self
            .all_lst_paths
            .binary_search_by(|p| p.as_str().cmp(norm_key))
        {
            self.all_lst_paths.insert(pos, norm_key.to_owned());
        }
        self.reload_single_lst(pack, norm_key);
        if let Some((base, fname)) = norm_key.rsplit_once('/')
            && !base.is_empty()
        {
            let dir_prefix = format!("{base}/");
            let list_stem =
                (base == "list").then(|| fname.split_once(".lst").map_or(fname, |(s, _)| s));
            let siblings: Vec<String> = self
                .all_lst_paths
                .iter()
                .filter(|p| {
                    p.as_str() != norm_key
                        && p.starts_with(&dir_prefix)
                        && !p[dir_prefix.len()..].contains('/')
                        && list_stem.is_none_or(|stem| {
                            let sf = &p[dir_prefix.len()..];
                            sf.split_once(".lst").map_or(sf, |(s, _)| s) == stem
                        })
                })
                .cloned()
                .collect();
            for sibling in siblings {
                self.reload_single_lst(pack, &sibling);
            }
        }
    }

    pub(crate) fn remove_lst_file(&mut self, norm_key: &str) {
        if let Ok(pos) = self
            .all_lst_paths
            .binary_search_by(|p| p.as_str().cmp(norm_key))
        {
            self.all_lst_paths.remove(pos);
        }
        self.by_lst.remove(norm_key);
        if let Some((base, _)) = norm_key.rsplit_once('/')
            && self.by_base.get(base).is_some_and(|(p, _)| p == norm_key)
        {
            self.by_base.remove(base);
        }
    }

    pub fn get_code(&self, file: &PvfFile) -> i32 {
        self.get_code_with_lst_by_key(&file.normalized_key())
            .map_or(-1, |(code, _)| code)
    }

    pub fn get_code_with_lst_by_key(&self, key: &str) -> Option<(i32, &str)> {
        self.get_codes_with_lst_by_key(key)
            .map(|(code, _, lst)| (code, lst))
    }

    pub fn get_codes_with_lst_by_key(&self, key: &str) -> Option<(i32, Vec<i32>, &str)> {
        let (mut dir, _) = key.rsplit_once('/')?;
        loop {
            if dir.is_empty() {
                break;
            }
            if let Some((lst_path, dic)) = self.by_base.get(dir)
                && let Some((code, extra)) = dic.get_with_extra(key)
            {
                return Some((code, extra, lst_path.as_str()));
            }
            let dir_prefix = format!("{dir}/");
            let mut backup_hit: Option<(i32, Vec<i32>, &str)> = None;
            for (lst_key, dic) in self.by_lst.range(dir_prefix.clone()..) {
                if !lst_key.starts_with(&dir_prefix) {
                    break;
                }
                // Only inspect `.lst` files sitting directly inside `dir`.
                if lst_key[dir_prefix.len()..].contains('/') {
                    continue;
                }
                if let Some((code, extra)) = dic.get_with_extra(key) {
                    if is_backup_lst_path(lst_key) {
                        backup_hit.get_or_insert((code, extra, lst_key.as_str()));
                    } else {
                        return Some((code, extra, lst_key.as_str()));
                    }
                }
            }
            if let Some(hit) = backup_hit {
                return Some(hit);
            }
            match dir.rsplit_once('/') {
                Some((parent, _)) => dir = parent,
                None => break,
            }
        }
        None
    }

    /// Reverse-looks up all `(category_or_lst, normalized_path)` entries registered under `code`.
    pub fn lookup_by_code(&self, category: Option<&str>, code: i32) -> Vec<(String, String)> {
        let cat_l = category
            .map(|c| normalize_archive_path(c).trim_matches('/').to_owned())
            .filter(|c| !c.is_empty());
        let mut out = Vec::new();
        for (lst_key, dic) in &self.by_lst {
            if let Some(ref want) = cat_l {
                let want_lst = format!("{want}.lst");
                let want_dir = format!("{want}/");
                if lst_key != want && lst_key != &want_lst && !lst_key.starts_with(&want_dir) {
                    continue;
                }
            }
            let label = match lst_key.split_once('/') {
                Some((base, fname)) if fname == format!("{base}.lst") => base.to_owned(),
                _ => lst_key.clone(),
            };
            for (path, &c) in &dic.primary {
                if c == code {
                    out.push((label.clone(), path.clone()));
                }
            }
            for (path, extras) in &dic.extra {
                if extras.contains(&code) {
                    out.push((label.clone(), path.clone()));
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Suggests the next unused numeric `.lst` ID in `category` or explicit `.lst` path
    /// (starting from `min_code` if given, otherwise `max_used + 1`).
    pub fn suggest_next_free_code(&self, category: &str, min_code: Option<i32>) -> Option<i32> {
        let q = normalize_archive_path(category)
            .trim_matches('/')
            .to_owned();
        if q.is_empty() {
            return None;
        }
        let mut used: HashSet<i32> = HashSet::new();
        let collect = |dic: &LstFileMap, used: &mut HashSet<i32>| {
            used.extend(dic.primary.values().copied());
            used.extend(dic.extra.values().flat_map(|v| v.iter().copied()));
        };
        let q_lst = format!("{q}.lst");
        if let Some(dic) = self.by_lst.get(&q).or_else(|| self.by_lst.get(&q_lst)) {
            collect(dic, &mut used);
        } else {
            if let Some((_, dic)) = self.by_base.get(&q) {
                collect(dic, &mut used);
            }
            let dir_prefix = format!("{q}/");
            for (lst_key, dic) in self.by_lst.range(dir_prefix.clone()..) {
                if !lst_key.starts_with(&dir_prefix) {
                    break;
                }
                collect(dic, &mut used);
            }
        }
        if used.is_empty() {
            return None;
        }
        if let Some(start) = min_code {
            let mut cand = start;
            while used.contains(&cand) {
                cand = cand.checked_add(1)?;
            }
            return Some(cand);
        }
        let max_used = used.iter().copied().max().unwrap_or(0);
        max_used.checked_add(1)
    }
}

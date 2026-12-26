// SPDX-License-Identifier: GPL-3.0-only
//! Recovers CP949 text stored as UTF-16 after being misread as CP936 by the packer.

use std::collections::{HashMap, VecDeque, hash_map::Entry};
use std::sync::RwLock;

use encoding_rs::{EUC_KR, GBK};
#[cfg(test)]
use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::core::text::TextEncoding;
use crate::core::text::detect::{is_common_hangul, score_decoded_slice};
use crate::core::text::str_profile::is_str_key_bytes;

#[cfg(test)]
use super::decompiler::wide_strings;
use super::wide_pool::{WideEntry, WideStringPool};

const REPAIRED_CACHE_SHARDS: usize = 16;
const REPAIRED_SHARD_MAX: usize = 256; // 16 * 256 = 4,096 bounded entries

type RepairedShardMap = FxHashMap<i32, Option<Box<str>>>;

pub(crate) struct RepairedWideCache {
    shards: Box<[RwLock<RepairedShardMap>; REPAIRED_CACHE_SHARDS]>,
}

impl Default for RepairedWideCache {
    fn default() -> Self {
        Self {
            shards: Box::new(std::array::from_fn(|_| {
                RwLock::new(RepairedShardMap::default())
            })),
        }
    }
}

impl RepairedWideCache {
    #[inline]
    fn shard(&self, id: i32) -> &RwLock<RepairedShardMap> {
        &self.shards[((id as usize) >> 1) & (REPAIRED_CACHE_SHARDS - 1)]
    }

    pub(crate) fn get_or_repair(
        &self,
        pool: &WideStringPool,
        id: i32,
        stored: &str,
    ) -> Option<String> {
        let shard = self.shard(id);
        {
            let guard = shard.read().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.get(&id) {
                return cached.as_deref().map(str::to_owned);
            }
        }
        let repaired = repair_wide_entry_local_with_stored(pool, id, stored);
        let mut guard = shard.write().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= REPAIRED_SHARD_MAX {
            guard.clear();
        }
        guard.insert(id, repaired.as_deref().map(Box::from));
        repaired
    }

    pub(crate) fn clear(&self) {
        for shard in self.shards.iter() {
            let mut guard = shard.write().unwrap_or_else(|e| e.into_inner());
            guard.clear();
            guard.shrink_to_fit();
        }
    }
}

struct Candidate {
    text: String,
    strong: bool,
}

fn korean_candidate(stored: &str) -> Option<Candidate> {
    if !stored
        .chars()
        .any(|ch| matches!(ch, '\u{4e00}'..='\u{9fff}'))
    {
        return None;
    }
    let (bytes, _, invalid) = GBK.encode(stored);
    if invalid || GBK.decode_without_bom_handling_and_without_replacement(&bytes)? != stored {
        return None;
    }
    let korean = EUC_KR.decode_without_bom_handling_and_without_replacement(&bytes)?;
    let hangul = korean
        .chars()
        .filter(|&ch| matches!(ch, '\u{ac00}'..='\u{d7a3}'))
        .count();
    let common = korean.chars().filter(|&ch| is_common_hangul(ch)).count();
    let letters = korean
        .chars()
        .filter(|ch| !ch.is_ascii() && ch.is_alphabetic())
        .count();
    if common == 0 || common * 2 < hangul || hangul * 2 < letters {
        return None;
    }

    let (kr_score, _, _) = score_decoded_slice(&bytes, TextEncoding::KR, &korean);
    let (cn_score, _, _) = score_decoded_slice(&bytes, TextEncoding::CN, stored);
    if kr_score + 3.5 < cn_score {
        return None;
    }
    Some(Candidate {
        text: korean.into_owned(),
        strong: common >= 2 && kr_score >= cn_score + 2.0,
    })
}

#[cfg(test)]
pub(crate) fn repair_wide_pool(pool: &[u8]) -> HashMap<i32, String> {
    let units = pool.as_chunks::<2>().0;
    let candidates: Vec<(i32, Option<Candidate>)> = if units.len() < 32_768 {
        wide_strings(pool)
            .filter_map(|(id, entry)| {
                if entry.iter().all(|&[lo, hi]| hi == 0 && lo.is_ascii()) {
                    return None;
                }
                let candidate = encoding_rs::UTF_16LE
                    .decode_without_bom_handling_and_without_replacement(entry.as_flattened())
                    .and_then(|stored| korean_candidate(&stored));
                Some((id, candidate))
            })
            .collect()
    } else {
        // Split at UTF-16 NUL boundaries into ~64 chunks so candidate detection runs in parallel
        // while preserving exact pool order for the 9-neighbor corroboration pass below.
        let target_chunks = 64usize;
        let stride = (units.len() / target_chunks).max(4096);
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(target_chunks + 1);
        let mut start = 0usize;
        while start < units.len() {
            let mut end = (start + stride).min(units.len());
            while end < units.len() && units[end - 1] != [0, 0] {
                end += 1;
            }
            ranges.push((start, end));
            start = end;
        }
        let per_chunk: Vec<Vec<(i32, Option<Candidate>)>> = ranges
            .into_par_iter()
            .map(|(start_unit, end_unit)| {
                let mut local = Vec::new();
                let mut offset = start_unit * 2 + 1;
                for entry in units[start_unit..end_unit].split_inclusive(|&u| u == [0, 0]) {
                    let Ok(id) = i32::try_from(offset) else {
                        break;
                    };
                    offset += entry.len() * 2;
                    let trimmed = entry.strip_suffix(&[[0, 0]]).unwrap_or(entry);
                    if trimmed.iter().all(|&[lo, hi]| hi == 0 && lo.is_ascii()) {
                        continue;
                    }
                    let candidate = encoding_rs::UTF_16LE
                        .decode_without_bom_handling_and_without_replacement(trimmed.as_flattened())
                        .and_then(|stored| korean_candidate(&stored));
                    local.push((id, candidate));
                }
                local
            })
            .collect();
        let total: usize = per_chunk.iter().map(Vec::len).sum();
        let mut flat = Vec::with_capacity(total);
        for chunk in per_chunk {
            flat.extend(chunk);
        }
        flat
    };

    // A short Han string can be valid in both languages. Require corroboration
    // from nearby distinct strings in the same part of the pool.
    let mut repaired = HashMap::new();
    for (index, (id, candidate)) in candidates.iter().enumerate() {
        let Some(candidate) = candidate else {
            continue;
        };
        let neighbors = &candidates[index.saturating_sub(4)..(index + 5).min(candidates.len())];
        let mut distinct = [""; 9];
        let mut strong = 0;
        for (other_id, other) in neighbors {
            if id.abs_diff(*other_id) <= 2048
                && let Some(other) = other.as_ref().filter(|other| other.strong)
                && !distinct[..strong].contains(&other.text.as_str())
            {
                distinct[strong] = &other.text;
                strong += 1;
            }
        }
        let required = if candidate.strong { 3 } else { 5 };
        if strong >= required {
            repaired.insert(*id, candidate.text.clone());
        }
    }
    repaired
}

fn corroborates(id: i32, candidate: &Candidate, neighbors: &[(i32, Option<Candidate>)]) -> bool {
    let mut distinct = [""; 9];
    let mut strong = 0usize;
    for (other_id, other) in neighbors {
        if id.abs_diff(*other_id) <= 2048
            && let Some(other) = other.as_ref().filter(|other| other.strong)
            && !distinct[..strong].contains(&other.text.as_str())
        {
            distinct[strong] = &other.text;
            strong += 1;
        }
    }
    let required = if candidate.strong { 3 } else { 5 };
    strong >= required
}

/// On-demand O(1)-memory local-window Korean mojibake repair for a single wide-pool string ID.
/// Mathematically identical to `repair_wide_pool`, examining only ±4 non-ASCII neighbors within
/// `±2048` bytes of `id`.
#[cfg(test)]
pub(crate) fn repair_wide_entry_local(pool: &WideStringPool, id: i32) -> Option<String> {
    if id < 1 || (id & 1) == 0 {
        return None;
    }
    let byte_off = ((id as usize) >> 1) * 2;
    if byte_off >= (pool.base_len() & !1) {
        return None;
    }
    let stored = pool.read_cstr(byte_off, false);
    repair_wide_entry_local_with_stored(pool, id, &stored)
}

pub(crate) fn repair_wide_entry_local_with_stored(
    pool: &WideStringPool,
    id: i32,
    stored: &str,
) -> Option<String> {
    if id < 1 || (id & 1) == 0 {
        return None;
    }
    let base_len = pool.base_len() & !1;
    let byte_off = ((id as usize) >> 1) * 2;
    if byte_off >= base_len {
        return None;
    }
    if stored.is_ascii()
        || !stored
            .chars()
            .any(|ch| matches!(ch, '\u{4e00}'..='\u{9fff}'))
    {
        return None;
    }
    let candidate = korean_candidate(stored)?;

    // Gather up to 4 non-ASCII neighbors before `byte_off` with `id.abs_diff(other_id) <= 2048`.
    let left_limit = byte_off.saturating_sub(2048);
    let read_start = left_limit.saturating_sub(2);
    let right_read_end = (byte_off.saturating_add(2048).saturating_add(1024)).min(base_len);
    let mut win = Vec::new();
    pool.read_utf16_range(read_start, right_read_end, &mut win);

    // `repair_wide_pool` only visits entries starting at offset 0 or immediately after a UTF-16 NUL.
    // Reject mid-string offsets so local repair stays mathematically identical.
    if byte_off > 0 {
        let self_rel = byte_off - read_start;
        if self_rel < 2 || self_rel > win.len() || win[self_rel - 2] != 0 || win[self_rel - 1] != 0
        {
            return None;
        }
    }

    // Check whether `left_limit` is aligned on a string boundary (either offset 0 or preceded by NUL).
    let (mut cur_off, mut win_pos) = if left_limit == 0 {
        (0usize, 0usize)
    } else if win.len() >= 2 && win[0] == 0 && win[1] == 0 {
        (left_limit, 2usize)
    } else {
        // `left_limit` is mid-string (started < byte_off - 2048): skip past its NUL terminator.
        let mut p = 2usize;
        while p + 1 < win.len() && !(win[p] == 0 && win[p + 1] == 0) {
            p += 2;
        }
        if p + 1 >= win.len() {
            return None;
        }
        (read_start + p + 2, p + 2)
    };

    let mut left_non_ascii: VecDeque<(i32, Option<Candidate>)> = VecDeque::with_capacity(5);
    while cur_off < byte_off && win_pos + 1 < win.len() {
        let start_pos = win_pos;
        let entry_off = cur_off;
        while win_pos + 1 < win.len() && !(win[win_pos] == 0 && win[win_pos + 1] == 0) {
            win_pos += 2;
        }
        let slice = &win[start_pos..win_pos];
        let units = slice.as_chunks::<2>().0;
        if !units.iter().all(|&[lo, hi]| hi == 0 && lo.is_ascii()) {
            let Ok(other_id) = i32::try_from(entry_off.saturating_add(1)) else {
                break;
            };
            let cand = encoding_rs::UTF_16LE
                .decode_without_bom_handling_and_without_replacement(slice)
                .and_then(|s| korean_candidate(&s));
            if left_non_ascii.len() == 4 {
                left_non_ascii.pop_front();
            }
            left_non_ascii.push_back((other_id, cand));
        }
        if win_pos + 1 < win.len() {
            win_pos += 2; // consume NUL
        }
        cur_off = read_start + win_pos;
    }

    // Advance past the entry at `byte_off` itself.
    let mut right_pos = byte_off.saturating_sub(read_start);
    while right_pos + 1 < win.len() && !(win[right_pos] == 0 && win[right_pos + 1] == 0) {
        right_pos += 2;
    }
    let mut right_off = if right_pos + 1 < win.len() {
        right_pos += 2;
        read_start + right_pos
    } else {
        // Entry at `byte_off` extended past `right_read_end`; no right neighbor can have start <= byte_off + 2048.
        base_len
    };

    let mut neighbors: Vec<(i32, Option<Candidate>)> = Vec::with_capacity(9);
    neighbors.extend(left_non_ascii);
    let self_cand = Candidate {
        text: candidate.text.clone(),
        strong: candidate.strong,
    };
    neighbors.push((id, Some(self_cand)));

    let mut right_count = 0usize;
    let max_right_off = byte_off.saturating_add(2048).min(base_len);
    while right_count < 4 && right_off <= max_right_off && right_off < base_len {
        let entry_off = right_off;
        let start_pos = right_pos;
        let mut found_nul = false;
        while right_pos + 1 < win.len() {
            if win[right_pos] == 0 && win[right_pos + 1] == 0 {
                found_nul = true;
                break;
            }
            right_pos += 2;
        }
        let cand_opt = if found_nul {
            let slice = &win[start_pos..right_pos];
            let units = slice.as_chunks::<2>().0;
            right_pos += 2;
            right_off = read_start + right_pos;
            if units.iter().all(|&[lo, hi]| hi == 0 && lo.is_ascii()) {
                continue;
            }
            encoding_rs::UTF_16LE
                .decode_without_bom_handling_and_without_replacement(slice)
                .and_then(|s| korean_candidate(&s))
        } else {
            // Entry started within 2048 bytes of `byte_off` but extends past `right_read_end`.
            // Read raw UTF-16LE bytes strictly bounded by `base_len` (never crossing into `pool.tail`).
            let mut ext = Vec::new();
            let mut raw_entry = Vec::new();
            let mut scan_from = entry_off;
            let mut next_off = base_len;
            while scan_from < base_len {
                let chunk_end = scan_from.saturating_add(8192).min(base_len);
                pool.read_utf16_range(scan_from, chunk_end, &mut ext);
                let units = ext.as_chunks::<2>().0;
                if let Some(pos) = units.iter().position(|&u| u == [0, 0]) {
                    raw_entry.extend_from_slice(&ext[..pos * 2]);
                    next_off = scan_from + pos * 2 + 2;
                    break;
                }
                raw_entry.extend_from_slice(&ext);
                scan_from = chunk_end;
            }
            right_off = next_off;
            right_pos = win.len();
            let units = raw_entry.as_chunks::<2>().0;
            if units.iter().all(|&[lo, hi]| hi == 0 && lo.is_ascii()) {
                continue;
            }
            encoding_rs::UTF_16LE
                .decode_without_bom_handling_and_without_replacement(&raw_entry)
                .and_then(|s| korean_candidate(&s))
        };
        let Ok(other_id) = i32::try_from(entry_off.saturating_add(1)) else {
            break;
        };
        neighbors.push((other_id, cand_opt));
        right_count += 1;
    }

    corroborates(id, &candidate, &neighbors).then_some(candidate.text)
}

/// Computes the sorted set of base-pool string IDs that corroborate as Korean mojibake
/// under the ±4 / ±2048B local window rule. Computed once per archive and cached in a `OnceLock`.
pub(crate) fn compute_repaired_ids(pool: &WideStringPool) -> Box<[u32]> {
    let mut ids: Vec<u32> = Vec::new();
    let mut window: VecDeque<(i32, Option<Candidate>)> = VecDeque::with_capacity(9);
    let mut evaluated_prefix = 0usize;

    let mut check_at = |win: &VecDeque<(i32, Option<Candidate>)>, idx: usize| {
        let (id, Some(cand)) = &win[idx] else {
            return;
        };
        let lo = idx.saturating_sub(4);
        let hi = (idx + 5).min(win.len());
        let mut distinct = [""; 9];
        let mut strong = 0usize;
        for (other_id, other) in win.iter().take(hi).skip(lo) {
            if id.abs_diff(*other_id) <= 2048
                && let Some(other) = other.as_ref().filter(|other| other.strong)
                && !distinct[..strong].contains(&other.text.as_str())
            {
                distinct[strong] = &other.text;
                strong += 1;
            }
        }
        let required = if cand.strong { 3 } else { 5 };
        if strong >= required
            && let Ok(u) = u32::try_from(*id)
        {
            ids.push(u);
        }
    };

    pool.for_each_entry(false, |id, entry| {
        let WideEntry::Wide(units) = entry else {
            return true;
        };
        if units.iter().all(|&[lo, hi]| hi == 0 && lo.is_ascii()) {
            return true;
        }
        let cand = encoding_rs::UTF_16LE
            .decode_without_bom_handling_and_without_replacement(units.as_flattened())
            .and_then(|stored| korean_candidate(&stored));

        if window.len() == 9 {
            window.pop_front();
            evaluated_prefix = evaluated_prefix.saturating_sub(1);
        }
        window.push_back((id, cand));
        if window.len() >= 5 {
            let target = window.len() - 5;
            if target >= evaluated_prefix {
                check_at(&window, target);
                evaluated_prefix = target + 1;
            }
        }
        true
    });

    while evaluated_prefix < window.len() {
        check_at(&window, evaluated_prefix);
        evaluated_prefix += 1;
    }

    ids.sort_unstable();
    ids.dedup();
    ids.into_boxed_slice()
}

/// Streaming O(1)-memory pass over every entry in `pool` in natural ID order, yielding
/// repaired Hangul text for base IDs present in `repaired_ids` (precomputed via
/// [`compute_repaired_ids`]), or raw decoded text otherwise. Returning `false` stops early.
pub(crate) fn for_each_wide_pool_text(
    pool: &WideStringPool,
    repaired_ids: Option<&[u32]>,
    include_tail: bool,
    mut visit: impl FnMut(i32, &str) -> bool,
) {
    let Some(ids) = repaired_ids.filter(|ids| !ids.is_empty()) else {
        pool.for_each_entry(include_tail, |id, entry| match entry {
            WideEntry::Ascii(bytes) => {
                // SAFETY: `WideEntry::Ascii` contains only ASCII bytes.
                let text = unsafe { std::str::from_utf8_unchecked(bytes) };
                visit(id, text)
            }
            WideEntry::Wide(units) => {
                let text = encoding_rs::UTF_16LE
                    .decode_without_bom_handling(units.as_flattened())
                    .0;
                visit(id, &text)
            }
        });
        return;
    };

    let base_len = pool.base_len() & !1;
    let mut cursor = 0usize;

    pool.for_each_entry(include_tail, |id, entry| match entry {
        WideEntry::Ascii(bytes) => {
            // SAFETY: `WideEntry::Ascii` contains only ASCII bytes.
            visit(id, unsafe { std::str::from_utf8_unchecked(bytes) })
        }
        WideEntry::Wide(units) => {
            let byte_off = ((id as usize) >> 1) * 2;
            if byte_off < base_len
                && let Ok(id_u32) = u32::try_from(id)
            {
                while cursor < ids.len() && ids[cursor] < id_u32 {
                    cursor += 1;
                }
                if cursor < ids.len() && ids[cursor] == id_u32 {
                    cursor += 1;
                    if let Some(cand) = encoding_rs::UTF_16LE
                        .decode_without_bom_handling_and_without_replacement(units.as_flattened())
                        .and_then(|stored| korean_candidate(&stored))
                    {
                        return visit(id, &cand.text);
                    }
                }
            }
            let text = encoding_rs::UTF_16LE
                .decode_without_bom_handling(units.as_flattened())
                .0;
            visit(id, &text)
        }
    });
}

/// Streaming O(1)-memory sliding-window pass over `pool` invoking `visit(id, repaired_text)`
/// for every entry that `repair_wide_pool` would repair (used by parity tests).
#[cfg(test)]
pub(crate) fn for_each_repaired_wide_entry(
    pool: &WideStringPool,
    mut visit: impl FnMut(i32, &str),
) {
    // Keep up to 9 consecutive non-ASCII entries; index `center` is evaluated once 4 entries
    // follow it (or during tail flush).
    let mut window: VecDeque<(i32, Option<Candidate>)> = VecDeque::with_capacity(9);
    let mut evaluated_prefix = 0usize;

    let mut check_at = |win: &VecDeque<(i32, Option<Candidate>)>, idx: usize| {
        let (id, Some(cand)) = &win[idx] else {
            return;
        };
        let lo = idx.saturating_sub(4);
        let hi = (idx + 5).min(win.len());
        let mut distinct = [""; 9];
        let mut strong = 0usize;
        for (other_id, other) in win.iter().take(hi).skip(lo) {
            if id.abs_diff(*other_id) <= 2048
                && let Some(other) = other.as_ref().filter(|other| other.strong)
                && !distinct[..strong].contains(&other.text.as_str())
            {
                distinct[strong] = &other.text;
                strong += 1;
            }
        }
        let required = if cand.strong { 3 } else { 5 };
        if strong >= required {
            visit(*id, &cand.text);
        }
    };

    pool.for_each_entry(false, |id, entry| {
        let WideEntry::Wide(units) = entry else {
            return true;
        };
        if units.iter().all(|&[lo, hi]| hi == 0 && lo.is_ascii()) {
            return true;
        }
        let cand = encoding_rs::UTF_16LE
            .decode_without_bom_handling_and_without_replacement(units.as_flattened())
            .and_then(|stored| korean_candidate(&stored));

        if window.len() == 9 {
            window.pop_front();
            evaluated_prefix = evaluated_prefix.saturating_sub(1);
        }
        window.push_back((id, cand));
        if window.len() >= 5 {
            let target = window.len() - 5;
            if target >= evaluated_prefix {
                check_at(&window, target);
                evaluated_prefix = target + 1;
            }
        }
        true
    });

    while evaluated_prefix < window.len() {
        check_at(&window, evaluated_prefix);
        evaluated_prefix += 1;
    }
}

pub(crate) fn repair_korean_string_table(path: &str, text: &str) -> Option<String> {
    repair_table_checked(path, text, Default::default())
}

pub(crate) fn repair_table_checked(
    path: &str,
    text: &str,
    cancel: crate::core::archive::search::SearchCancel<'_>,
) -> Option<String> {
    let lower = path.as_bytes();
    let is_kor_str = (lower.len() >= 8
        && lower[lower.len() - 8..].eq_ignore_ascii_case(b".kor.str"))
        || (lower.len() >= 8 && lower[lower.len() - 8..].eq_ignore_ascii_case(b"_kor.str"));
    if !is_kor_str {
        return None;
    }
    let lines = text.split_inclusive(['\r', '\n']);
    let mut candidates = HashMap::new();
    let mut strong = 0;
    let mut in_entry = false;
    for line in lines.clone() {
        cancel.check().ok()?;
        if let Some(value) = table_value_or_continuation(line, &mut in_entry)
            && let Entry::Vacant(entry) = candidates.entry(value)
        {
            let candidate = korean_candidate(value);
            strong += usize::from(candidate.as_ref().is_some_and(|c| c.strong));
            entry.insert(candidate);
        }
    }
    if strong < 3 || strong * 2 < candidates.len() {
        return None;
    }

    let mut repaired = String::with_capacity(text.len());
    let mut in_entry = false;
    for line in lines {
        cancel.check().ok()?;
        if let Some(value) = table_value_or_continuation(line, &mut in_entry)
            && let Some(Some(candidate)) = candidates.get(value)
        {
            let end = line.trim_end_matches(['\r', '\n']).len();
            repaired.push_str(&line[..end - value.len()]);
            repaired.push_str(&candidate.text);
            repaired.push_str(&line[end..]);
        } else {
            repaired.push_str(line);
        }
    }
    Some(repaired)
}

fn table_value_or_continuation<'a>(line: &'a str, in_entry: &mut bool) -> Option<&'a str> {
    let body = line.trim_end_matches(['\r', '\n']);
    if body.trim_start().starts_with("//") {
        return None;
    }
    if let Some((key, value)) = body.split_once('>')
        && (!*in_entry || key.is_ascii())
        && is_str_key_bytes(key.as_bytes())
    {
        *in_entry = true;
        return (!value.is_ascii()).then_some(value);
    }
    if *in_entry && !body.is_empty() && !body.is_ascii() {
        return Some(body);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packer_mojibake(korean: &str) -> String {
        TextEncoding::CN.decode(&TextEncoding::KR.encode(korean))
    }

    #[test]
    fn wide_repair_uses_adjacent_evidence_for_short_names() {
        let mut pool = Vec::new();
        let mut put = |text: &str| {
            let id = pool.len() as i32 + 1;
            pool.extend(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            id
        };
        let proper_chinese = put("攻击力");
        let korean = put("던전앤파이터");
        let unsupported = put("破损\u{fffd}");
        let isolated_short = put("馆");
        put(&"X".repeat(1100));
        put(&packer_mojibake("시란"));
        let short = put("馆");
        for name in ["아간조", "아라드 레드", "꿈꾸는 랜돌프", "사자왕 리처드"]
        {
            put(&packer_mojibake(name));
        }

        let recovered = repair_wide_pool(&pool);
        assert_eq!(recovered.get(&short).map(String::as_str), Some("반"));
        for id in [proper_chinese, korean, unsupported, isolated_short] {
            assert!(!recovered.contains_key(&id));
        }

        // Verify on-demand local-window repair and streaming sliding-window pass match `repair_wide_pool`.
        let compact = WideStringPool::from_raw_bytes(&pool);
        for (id, _) in wide_strings(&pool) {
            assert_eq!(
                repair_wide_entry_local(&compact, id).as_deref(),
                recovered.get(&id).map(String::as_str),
                "local repair mismatch at id={id}"
            );
        }
        let mut streamed = HashMap::new();
        for_each_repaired_wide_entry(&compact, |id, text| {
            streamed.insert(id, text.to_owned());
        });
        assert_eq!(streamed, recovered);

        // Verify cached `compute_repaired_ids` + `for_each_wide_pool_text` yields identical
        // id -> text mapping for all entries (repaired, plain CJK, ASCII, and appended tail).
        let mut with_tail = WideStringPool::from_raw_bytes(&pool);
        let tail_id = with_tail.append_string(&packer_mojibake("시란")).unwrap();
        let repaired_ids = compute_repaired_ids(&with_tail);
        let mut got = HashMap::new();
        for_each_wide_pool_text(&with_tail, Some(&repaired_ids), true, |id, text| {
            got.insert(id, text.to_owned());
            true
        });
        let mut expected = HashMap::new();
        for (id, units) in wide_strings(&pool) {
            let text = recovered.get(&id).cloned().unwrap_or_else(|| {
                encoding_rs::UTF_16LE
                    .decode_without_bom_handling(units.as_flattened())
                    .0
                    .into_owned()
            });
            expected.insert(id, text);
        }
        // Tail entry must never be repaired.
        expected.insert(tail_id, packer_mojibake("시란"));
        assert_eq!(got, expected);
    }

    #[test]
    fn string_table_repair_preserves_keys_endings_and_valid_text() {
        let mut source = String::new();
        let mut expected = String::new();
        for name in ["사자왕 리처드", "아간조", "꿈꾸는 랜돌프"] {
            source.push_str(&format!("test>{}\r\n", packer_mojibake(name)));
            expected.push_str(&format!("test>{name}\r\n"));
        }
        for text in [&mut source, &mut expected] {
            text.push_str("localized>攻击力\nvalid>던전앤파이터");
        }
        assert_eq!(
            repair_korean_string_table("test.kor.str", &source),
            Some(expected.clone())
        );
        assert_eq!(repair_korean_string_table("test.chn.str", &source), None);
        assert_eq!(repair_korean_string_table("test.kor.str", &expected), None);
    }

    #[test]
    fn table_repair_requires_distinct_values_in_data_rows() {
        let duplicate = packer_mojibake("사자왕 리처드");
        let comment = packer_mojibake("아간조");
        let malformed = packer_mojibake("꿈꾸는 랜돌프");
        let text = format!(
            "first>{duplicate}\r\nsecond>{duplicate}\nthird>{duplicate}\r//>{comment}\ninvalid key>{malformed}"
        );
        assert_eq!(repair_korean_string_table("test_kor.str", &text), None);
    }

    #[test]
    fn wide_pool_duplicates_do_not_corroborate_each_other() {
        let duplicate = packer_mojibake("사자왕 리처드");
        let pool: Vec<u8> = (0..5)
            .flat_map(|_| {
                duplicate
                    .encode_utf16()
                    .chain([0])
                    .flat_map(u16::to_le_bytes)
            })
            .collect();
        assert!(repair_wide_pool(&pool).is_empty());
    }

    #[test]
    fn local_repair_rejects_mid_string_offsets_and_ignores_appended_tail() {
        let mut pool = Vec::new();
        let mut put = |text: &str| {
            let id = pool.len() as i32 + 1;
            pool.extend(text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
            id
        };
        let first = put(&packer_mojibake("시란아간조"));
        put(&packer_mojibake("아라드 레드"));
        put(&packer_mojibake("꿈꾸는 랜돌프"));
        put(&packer_mojibake("사자왕 리처드"));
        // Long right neighbor (> 1600 UTF-16 code units = > 3200 bytes) without trailing NUL.
        let long_tail = format!("{}尾部", packer_mojibake("사자왕 리처드").repeat(200));
        pool.extend(long_tail.encode_utf16().flat_map(u16::to_le_bytes));

        let expected = repair_wide_pool(&pool);
        let mut compact = WideStringPool::from_raw_bytes(&pool);
        // Append a mutable tail edit that must not affect base-pool repair.
        compact
            .append_string(&packer_mojibake("추가 문자열"))
            .unwrap();

        // Valid entry matches `repair_wide_pool`.
        assert_eq!(
            repair_wide_entry_local(&compact, first).as_deref(),
            expected.get(&first).map(String::as_str)
        );
        // Mid-string offset inside `first` (`first + 2`) must never be repaired.
        assert_eq!(repair_wide_entry_local(&compact, first + 2), None);
    }
}

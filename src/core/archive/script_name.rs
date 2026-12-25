// SPDX-License-Identifier: GPL-3.0-only
//! Cross-format PVF name extraction for tree annotations and search.

use crate::core::archive::classic::stringview::StringView;
use crate::core::archive::classic::tables::StringTable;
use crate::core::archive::crypto::read_i32_le;
use crate::core::catalog::is_classic_script_magic;
use crate::core::script::syntax::{TokenKind, parse_string_link, tokenize_line};
use crate::core::text::encoding::TextEncoding;
use crate::core::text::mixed::{GBK_MARKER_STR, TextCodec, decode_text_prefix};

/// Only these script types use `[name2]` as an alternate display title.
pub(super) fn supports_alternate_title(path: &str) -> bool {
    matches!(
        path.rsplit_once('.'),
        Some((_, "mob" | "skl" | "equ" | "stk"))
    )
}

/// Solid archives also store maps and some named scripts as UTF-16 text (type 3).
pub(super) fn solid_has_title(path: &str, data_type: Option<i32>) -> bool {
    match data_type {
        Some(2 | 4) => false,
        Some(3) => path.ends_with(".map") || supports_alternate_title(path),
        _ => true,
    }
}

/// Extracts `[name]` from a Classic `0xB0 0xD0` binary script slice.
pub fn extract_classic_binary_name(
    data: &[u8],
    strtable: &StringTable,
    strview: &StringView,
) -> Option<String> {
    extract_classic_binary_name_at("", data, strtable, strview)
}

pub(super) fn extract_classic_binary_name_at(
    path: &str,
    data: &[u8],
    strtable: &StringTable,
    strview: &StringView,
) -> Option<String> {
    if data.len() < 12 || !is_classic_script_magic(data) {
        return None;
    }
    let name_label = strtable.name_label;
    let map_label = path
        .ends_with(".map")
        .then(|| strtable.get_index("[map name]").map(|id| id as i32))
        .flatten();
    let alternate = supports_alternate_title(path)
        .then(|| strtable.get_index("[name2]").map(|id| id as i32))
        .flatten();
    let (preferred, secondary) = if map_label.is_some() {
        (map_label, name_label)
    } else {
        (name_label, alternate)
    };
    if preferred.is_none() && secondary.is_none() {
        return None;
    }
    let mut fallback = None;
    let len = data.len();
    let mut i = 2usize;
    while i + 9 < len {
        if data[i] == 11 && i + 5 < len && data[i + 1] == 7 {
            i += 6;
            continue;
        }
        if data[i] == 5 {
            let tag = Some(read_i32_le(data, i + 1));
            if tag != preferred && (tag != secondary || fallback.is_some()) {
                i += 5;
                continue;
            }
            let name = if i + 14 < len && data[i + 5] == 9 && data[i + 10] == 10 {
                let strid = read_i32_le(data, i + 6);
                let str_idx = read_i32_le(data, i + 11);
                let strname = strtable.get(str_idx);
                strview
                    .lookup_str_opt(strid, &strname)
                    .and_then(|s| clean_tree_name(&s))
            } else if matches!(data[i + 5], 6..=8 | 10) {
                let str_idx = read_i32_le(data, i + 6);
                clean_tree_name(&strtable.get(str_idx))
            } else {
                None
            };
            if let Some(name) = name {
                if tag == preferred || preferred.is_none() {
                    return Some(name);
                }
                fallback = Some(name);
            }
        }
        i += 5;
    }
    fallback
}

/// Extracts a plain-text script name from the first 4 KiB.
pub fn extract_plain_text_script_name(
    raw: &[u8],
    base_enc: TextEncoding,
    comment_enc: TextEncoding,
    strview: Option<&StringView>,
) -> Option<String> {
    extract_plain_text_script_name_at(
        "",
        raw,
        TextCodec {
            base: base_enc,
            comment: comment_enc,
        },
        |id, key| strview?.lookup_str_opt(id, key),
    )
}

pub(crate) fn extract_plain_text_script_name_at(
    path: &str,
    raw: &[u8],
    codec: TextCodec,
    resolve: impl Fn(i32, &str) -> Option<String>,
) -> Option<String> {
    if raw.is_empty() || is_classic_script_magic(raw) {
        return None;
    }
    // Maps can declare their title after the geometry and placement records.
    let limit = if path.ends_with(".map") {
        crate::core::catalog::dict::MAX_PLAIN_TEXT_BYTES
    } else {
        4096
    };
    let text = decode_text_prefix(path, raw, codec, limit);
    extract_text_script_name(path, &text, resolve)
}

pub(super) fn extract_text_script_name(
    path: &str,
    text: &str,
    resolve: impl Fn(i32, &str) -> Option<String>,
) -> Option<String> {
    #[derive(Clone, Copy)]
    enum NameTag {
        MapName,
        Name,
        Alternate,
        Growtype,
        Npc,
    }

    let text = text.trim_start_matches('\u{feff}');
    let map = path.ends_with(".map");
    let allow_alternate = supports_alternate_title(path);
    let mut field = None;
    let mut name = None;
    let mut alternate = None;
    let mut npc = None;
    let mut growtype = None;
    let mut string_start = None;
    let mut offset = 0;
    for raw_line in text.split_inclusive(['\r', '\n']) {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        if field.is_none() && string_start.is_none() && !line.contains(['[', '`']) {
            offset += raw_line.len();
            continue;
        }
        let (tokens, _) = tokenize_line(line, string_start.is_some());
        for token in tokens {
            let raw = &line[token.range.clone()];
            let value = match token.kind {
                TokenKind::Tag => {
                    let tag = raw[1..raw.len() - 1].trim();
                    field = if map && tag.eq_ignore_ascii_case("map name") {
                        Some(NameTag::MapName)
                    } else if tag.eq_ignore_ascii_case("name") || tag == "이름" {
                        Some(NameTag::Name)
                    } else if allow_alternate
                        && (tag.eq_ignore_ascii_case("name2") || tag == "영문 이름")
                    {
                        Some(NameTag::Alternate)
                    } else if tag.eq_ignore_ascii_case("growtype name") {
                        Some(NameTag::Growtype)
                    } else if tag.eq_ignore_ascii_case("npc") {
                        Some(NameTag::Npc)
                    } else {
                        None
                    };
                    continue;
                }
                TokenKind::Str => {
                    let start = string_start
                        .take()
                        .unwrap_or(offset + token.range.start + 1);
                    let end = offset + token.range.end;
                    if !raw.ends_with('`') || end <= start {
                        string_start = Some(start);
                        continue;
                    }
                    field
                        .filter(|tag| !matches!(tag, NameTag::Npc))
                        .and_then(|_| clean_tree_name(&text[start..end - 1]))
                }
                TokenKind::Link => {
                    if field.is_none() || matches!(field, Some(NameTag::Npc)) {
                        continue;
                    }
                    parse_string_link(raw)
                        .and_then(|(id, key)| resolve(id, key))
                        .and_then(|value| clean_tree_name(&value))
                }
                TokenKind::Comment => {
                    if matches!(field, Some(NameTag::Npc)) && npc.is_none() {
                        npc = clean_tree_name(&raw[2..]);
                    }
                    continue;
                }
                TokenKind::Text if raw.trim().is_empty() => continue,
                _ => None,
            };
            if !matches!(field, Some(NameTag::Npc)) {
                match (field.take(), value) {
                    (Some(NameTag::MapName), Some(value)) => return Some(value),
                    (Some(NameTag::Name), Some(value)) if !map => return Some(value),
                    (Some(NameTag::Name), Some(value)) if name.is_none() => name = Some(value),
                    (Some(NameTag::Alternate), Some(name)) if alternate.is_none() => {
                        alternate = Some(name);
                    }
                    (Some(NameTag::Growtype), Some(name)) if growtype.is_none() => {
                        growtype = Some(name);
                    }
                    _ => {}
                }
            }
        }
        if matches!(field, Some(NameTag::Npc)) {
            field = None;
        }
        offset += raw_line.len();
    }

    name.or(alternate).or(growtype).or(npc)
}

pub(crate) fn clean_tree_name(raw: &str) -> Option<String> {
    let raw = raw.trim_start();
    let text = raw.strip_prefix(GBK_MARKER_STR).unwrap_or(raw);
    let first_line = text.split(['\r', '\n']).next()?.trim();
    if first_line.is_empty() || first_line.starts_with("未找到字符串") {
        return None;
    }
    Some(first_line.to_owned())
}

/// Native names used as labels. Keep source values available in the script and search.
pub(crate) fn display_script_name<'a>(path: &str, name: &'a str) -> Option<&'a str> {
    if path.ends_with(".map") {
        let name = name.trim();
        // Samples in several languages reuse the same label for unrelated maps.
        if let Some(prefix) = name.get(..3)
            && prefix.eq_ignore_ascii_case("pvp")
            && [
                "无名",
                "無名",
                "노네임",
                "ノーネーム",
                "noname",
                "no name",
                "no-name",
            ]
            .iter()
            .any(|placeholder| name[3..].trim().eq_ignore_ascii_case(placeholder))
        {
            return None;
        }
        if parse_string_link(name).is_some()
            || name
                .strip_prefix("map_name_")
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return None;
        }
    }
    Some(name)
}

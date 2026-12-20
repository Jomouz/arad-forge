// SPDX-License-Identifier: GPL-3.0-only
//! Room-connection literals used by dungeon and map scripts.

use std::ops::Range;

use super::detect::starts_dbcs_pair;

const TAG: &[u8] = b"[greed]";
// The two client lookup tables use the same four-bit direction mask.
// Legacy CP949 pairs (A6 + tail) correspond to AA through PP.
const SYMBOLS: [u8; 16] = [
    0xab, 0xda, 0xdb, 0xde, 0xd9, 0xbb, 0xdd, 0xe1, 0xdc, 0xe0, 0xc0, 0xe4, 0xdf, 0xe2, 0xe3, 0xb6,
];
const MASKS: [u8; 256] = {
    let mut masks = [u8::MAX; 256];
    let mut mask = 0;
    while mask < SYMBOLS.len() {
        masks[SYMBOLS[mask] as usize] = mask as u8;
        mask += 1;
    }
    masks
};

pub(crate) const INVALID_GRID: &str = "[greed] 需要由 AA 至 PP 的成对房间连接码组成";
pub(crate) const MIXED_GRIDS: &str = "[greed] 包含多种存储形式或未识别值，请保留原有房间连接码";

pub(crate) fn is_tag(tag: &str) -> bool {
    tag.as_bytes().eq_ignore_ascii_case(TAG)
}

#[derive(Clone, Copy)]
enum Alphabet {
    Letters,
    Symbols,
}

fn validate(mut bytes: &[u8], alphabet: Alphabet) -> Option<()> {
    let mut has_cell = false;
    while let Some((&first, tail)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = tail;
            continue;
        }
        let (&second, tail) = tail.split_first()?;
        mask(first, second, alphabet)?;
        has_cell = true;
        bytes = tail;
    }
    has_cell.then_some(())
}

fn mask(first: u8, second: u8, alphabet: Alphabet) -> Option<u8> {
    match alphabet {
        Alphabet::Letters if (b'A'..=b'P').contains(&first) && second == first => {
            Some(first - b'A')
        }
        Alphabet::Symbols if first == 0xa6 && MASKS[second as usize] != u8::MAX => {
            Some(MASKS[second as usize])
        }
        _ => None,
    }
}

/// Same client direction bits for display and lossless storage.
pub(crate) fn letter_mask(byte: u8) -> Option<u8> {
    mask(byte, byte, Alphabet::Letters)
}

pub(crate) fn is_symbols(raw: &[u8]) -> bool {
    validate(raw, Alphabet::Symbols).is_some()
}

pub(crate) fn decode_symbols(raw: &[u8]) -> Option<String> {
    if !is_symbols(raw) {
        return None;
    }
    let mut output = raw.to_vec();
    convert(&mut output, Alphabet::Symbols);
    String::from_utf8(output).ok()
}

pub(crate) fn encode_symbols(text: &str) -> Option<Vec<u8>> {
    validate(text.as_bytes(), Alphabet::Letters)?;
    let mut output = text.as_bytes().to_vec();
    convert(&mut output, Alphabet::Letters);
    Some(output)
}

fn convert(bytes: &mut [u8], from: Alphabet) {
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset].is_ascii_whitespace() {
            offset += 1;
            continue;
        }
        let pair = match from {
            Alphabet::Letters => [0xa6, SYMBOLS[(bytes[offset] - b'A') as usize]],
            Alphabet::Symbols => [b'A' + MASKS[bytes[offset + 1] as usize]; 2],
        };
        bytes[offset..offset + 2].copy_from_slice(&pair);
        offset += 2;
    }
}

fn literal_end(mut bytes: &[u8]) -> Option<usize> {
    let len = bytes.len();
    while let Some((&first, tail)) = bytes.split_first() {
        if first == b'\x60' {
            return Some(len - bytes.len());
        }
        bytes = if starts_dbcs_pair(bytes) {
            &bytes[2..]
        } else {
            tail
        };
    }
    None
}

/// Only the first literal immediately following the tag is the grid. Later
/// literals can be unrelated notes or string-link previews.
fn plain_literals(mut bytes: &[u8]) -> impl Iterator<Item = Range<usize>> + '_ {
    let len = bytes.len();
    let mut pending = false;
    std::iter::from_fn(move || {
        while let Some((&first, tail)) = bytes.split_first() {
            match first {
                b'/' if tail.starts_with(b"/") => {
                    let end = tail
                        .iter()
                        .position(|b| matches!(b, b'\r' | b'\n'))
                        .unwrap_or(tail.len());
                    bytes = &tail[end..];
                }
                b'[' if bytes
                    .get(..TAG.len())
                    .is_some_and(|tag| tag.eq_ignore_ascii_case(TAG)) =>
                {
                    pending = true;
                    bytes = &bytes[TAG.len()..];
                }
                b'\x60' => {
                    let start = len - tail.len();
                    let end = literal_end(tail)?;
                    bytes = &tail[end + 1..];
                    if std::mem::take(&mut pending) {
                        return Some(start..start + end);
                    }
                }
                _ => {
                    pending &= first.is_ascii_whitespace();
                    bytes = if starts_dbcs_pair(bytes) {
                        &bytes[2..]
                    } else {
                        tail
                    };
                }
            }
        }
        None
    })
}

// Some early localized scripts wrap the value in a language key, and
// templates put // notes inside the quoted value. Normalize only complete
// runs of verified symbols. Decorated literals are preserved verbatim on save.
fn decorated_runs(raw: &[u8]) -> Option<Vec<Range<usize>>> {
    let mut offset = 0;
    if let Some(key) = raw.strip_prefix(b"\xa1\xbaLan\xa1\xbbfor japan_") {
        let digits = key.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || key.get(digits) != Some(&b':') {
            return None;
        }
        offset = raw.len() - key.len() + digits + 1;
    } else if !raw.windows(2).any(|p| p == b"//") {
        return None;
    }
    let mut runs = Vec::new();
    for line in raw[offset..].split_inclusive(|&b| b == b'\n' || b == b'\r') {
        let end = line
            .windows(2)
            .position(|p| p == b"//")
            .unwrap_or(line.len());
        let codes = &line[..end];
        if !codes.iter().all(u8::is_ascii_whitespace) {
            if !is_symbols(codes) {
                return None;
            }
            runs.push(offset..offset + end);
        }
        offset += line.len();
    }
    (!runs.is_empty()).then_some(runs)
}

pub(super) struct PlainGrids<'a> {
    original: &'a [u8],
    pub bytes: Vec<u8>,
    literals: Vec<Range<usize>>,
    mixed: bool,
}

pub(super) fn normalize_plain<'a>(path: &str, raw: &'a [u8]) -> Option<PlainGrids<'a>> {
    if !path
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("dgn") || ext.eq_ignore_ascii_case("map"))
        || !raw.contains(&0xa6)
    {
        return None;
    }
    let mut bytes = None;
    let mut mixed = false;
    let literals: Vec<_> = plain_literals(raw).collect();
    for range in &literals {
        let literal = &raw[range.clone()];
        if is_symbols(literal) {
            let output = bytes.get_or_insert_with(|| raw.to_vec());
            convert(&mut output[range.clone()], Alphabet::Symbols);
        } else {
            mixed = true;
            if let Some(runs) = decorated_runs(literal) {
                let output = bytes.get_or_insert_with(|| raw.to_vec());
                for run in runs {
                    convert(&mut output[range.clone()][run], Alphabet::Symbols);
                }
            }
        }
    }
    Some(PlainGrids {
        original: raw,
        bytes: bytes?,
        literals,
        mixed,
    })
}

impl PlainGrids<'_> {
    pub(super) fn restore(&self, bytes: &mut [u8]) -> Result<(), String> {
        let ranges: Vec<_> = plain_literals(bytes).collect();
        if self.mixed {
            if !ranges
                .iter()
                .map(|r| &bytes[r.clone()])
                .eq(self.literals.iter().map(|r| &self.bytes[r.clone()]))
            {
                return Err(MIXED_GRIDS.into());
            }
            for (range, old) in ranges.into_iter().zip(&self.literals) {
                bytes[range].copy_from_slice(&self.original[old.clone()]);
            }
            return Ok(());
        }
        for range in ranges {
            if validate(&bytes[range.clone()], Alphabet::Letters).is_none() {
                return Err(INVALID_GRID.into());
            }
            convert(&mut bytes[range], Alphabet::Letters);
        }
        Ok(())
    }
}

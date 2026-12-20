// SPDX-License-Identifier: GPL-3.0-only
//! Shared .str value sampling and filename fallback for editor and string-link decoding.
use std::borrow::Cow;

use super::detect::{detect_encoding_profile, score_slice_for_encoding};
use super::encoding::TextEncoding;
use super::mixed::GBK_MARKER;

#[derive(Clone, Copy, Debug)]
pub(crate) struct StrFileProfile {
    pub encoding: TextEncoding,
    pub bias: f64,
    pub localized_gbk: bool,
    prefer_gbk_values: bool,
}

impl StrFileProfile {
    pub fn decode_preferred_value<'a>(self, bytes: &'a [u8]) -> Option<Cow<'a, str>> {
        if !self.prefer_gbk_values {
            return None;
        }
        if let Ok(utf8) = std::str::from_utf8(bytes)
            && !utf8.is_ascii()
            && score_slice_for_encoding(bytes, TextEncoding::UTF8).0 > 0.0
        {
            return None;
        }
        decode_exact_gbk(bytes)
    }
}

pub(crate) fn decode_exact_gbk(bytes: &[u8]) -> Option<Cow<'_, str>> {
    let gbk = TextEncoding::CN.rs_encoding();
    let text = gbk.decode_without_bom_handling_and_without_replacement(bytes)?;
    if text
        .chars()
        .any(|ch| ('\u{E000}'..='\u{F8FF}').contains(&ch) || (ch.is_control() && ch != '\t'))
    {
        return None;
    }
    let (encoded, _, invalid) = gbk.encode(&text);
    (!invalid && encoded.as_ref() == bytes).then_some(text)
}

pub(crate) fn has_question_run(bytes: &[u8]) -> bool {
    bytes.windows(3).any(|window| window == b"???")
}

pub(crate) fn detect_str_file_profile(
    file_name: &str,
    raw: &[u8],
    fallback: TextEncoding,
) -> StrFileProfile {
    let lower = file_name.to_ascii_lowercase();
    let is_chn = lower.ends_with(".chn.str") || lower.ends_with("_chn.str");
    let samples = raw
        .split(|&b| matches!(b, b'\r' | b'\n'))
        .filter_map(|line| {
            if line.is_empty() || line.trim_ascii_start().starts_with(b"//") {
                return None;
            }
            let val = if let Some(gt) = line.iter().position(|&b| b == b'>')
                && gt > 0
                && is_str_key_bytes(&line[..gt])
            {
                &line[gt + 1..]
            } else {
                line
            };
            (!val.is_ascii() && !val.starts_with(GBK_MARKER)).then_some(val)
        });
    const SAMPLE_LIMIT: usize = 500;
    let mut remaining = samples.clone();
    let mut selected: Vec<_> = remaining.by_ref().take(SAMPLE_LIMIT).collect();
    if selected.len() == SAMPLE_LIMIT && remaining.next().is_some() {
        // Large files need a spread across the whole table. Small files only need one pass.
        let step = (SAMPLE_LIMIT + 1 + remaining.count()).div_ceil(SAMPLE_LIMIT);
        selected.clear();
        selected.extend(samples.step_by(step));
    }
    let samples = selected;
    let prof = (samples.len() >= 3).then(|| detect_encoding_profile(&samples));

    let by_name = if lower.contains(".jpn.")
        || lower.ends_with("_jpn.str")
        || lower.ends_with(".jap.str")
        || lower.ends_with("_jap.str")
    {
        TextEncoding::JP
    } else if lower.contains(".twn.") || lower.ends_with("_twn.str") {
        TextEncoding::TW
    } else if lower.contains(".chn.") || lower.ends_with("_chn.str") {
        TextEncoding::CN
    } else if lower.contains(".kor.") || lower.ends_with("_kor.str") {
        TextEncoding::KR
    } else if lower.contains(".usa.") || lower.ends_with("_usa.str") {
        TextEncoding::CN
    } else {
        fallback
    };
    let (encoding, bias) = match prof {
        Some(prof) if samples.len() >= 8 => {
            let bias = if samples.len() >= 32 && prof.secondary.is_none() {
                5.5
            } else {
                2.5
            };
            (prof.primary, bias)
        }
        _ => (by_name, 2.2),
    };
    let localized_gbk = is_chn && encoding == TextEncoding::CN;
    let prefer_gbk_values = localized_gbk
        && prof.is_some_and(|prof| prof.primary == TextEncoding::CN && prof.secondary.is_none())
        && samples
            .iter()
            .filter(|sample| decode_exact_gbk(sample).is_some())
            .count()
            * 10
            >= samples.len() * 9;
    StrFileProfile {
        encoding,
        bias,
        localized_gbk,
        prefer_gbk_values,
    }
}

pub(crate) fn is_str_key_bytes(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && bytes.len() <= 128
        && !bytes
            .iter()
            .any(|&b| matches!(b, b'<' | b'\t' | b' ' | b'\r' | b'\n'))
}

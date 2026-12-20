// SPDX-License-Identifier: GPL-3.0-only
//! Sound operands, tracked against the current (including unsaved) script text.
use super::syntax::{TokenKind, tokenize_line};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundReference {
    pub line: usize,
    pub range: Range<usize>,
    pub raw: String,
}

pub fn is_audio_path(raw: &str) -> bool {
    let s = raw.to_ascii_lowercase();
    s.ends_with(".wav") || s.ends_with(".ogg")
}

// String operands only: category names, frame numbers and probabilities are not sounds.
pub fn sound_tag(tag: &str) -> bool {
    matches!(
        tag,
        "move wav"
            | "hit wav"
            | "use wav"
            | "custom wav"
            | "popup wav"
            | "field wav"
            | "weapon wav"
            | "sound"
            | "sound probability"
            | "play sound"
            | "create sound"
            | "run sound tag"
            | "walk sound tag"
            | "wing sound tag"
            | "response sound tag"
            | "throw sound"
            | "die sound"
            | "damage sound"
            | "appear sound"
            | "attack sound"
            | "ambient sound"
            | "start sound"
            | "etc sound"
            | "sound tag"
            | "bgm"
            | "opening bgm"
            | "expand ani sound"
            | "loop sound tag"
            | "element sound"
            | "sound category"
            | "sound effect"
            | "sound info"
            | "back step sound"
            | "boosting sound"
            | "cooltime sound"
            | "creature command sound"
            | "dash attack sound"
            | "finish sound"
            | "jump attack sound"
            | "jump land sound"
            | "jump start sound"
            | "lack mp sound"
            | "play bgm"
            | "throw item sound"
    )
}

pub fn sound_references(lines: &[String]) -> Vec<SoundReference> {
    let mut result = Vec::new();
    let mut tag = String::new();
    let mut in_string = false;
    for (line, text) in lines.iter().enumerate() {
        if !text
            .as_bytes()
            .iter()
            .any(|byte| matches!(byte, b'[' | b'`'))
        {
            continue;
        }
        let started_in_string = in_string;
        let (tokens, next) = tokenize_line(text, in_string);
        in_string = next;
        for token in tokens {
            let raw = &text[token.range.clone()];
            match token.kind {
                TokenKind::Tag => tag = raw.trim_matches(['[', ']']).trim().to_ascii_lowercase(),
                TokenKind::CloseTag => tag.clear(),
                TokenKind::Str
                    if !(started_in_string && token.range.start == 0)
                        && raw.starts_with('`')
                        && raw.ends_with('`')
                        && raw.len() >= 2 =>
                {
                    let value = raw[1..raw.len() - 1].trim();
                    if !value.is_empty()
                        && !value.starts_with('[')
                        && (sound_tag(&tag) || is_audio_path(value))
                    {
                        result.push(SoundReference {
                            line,
                            range: token.range,
                            raw: value.into(),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    result
}

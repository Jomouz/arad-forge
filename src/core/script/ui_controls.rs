// SPDX-License-Identifier: GPL-3.0-only
//! Texture operands in the UI automation control format.

use std::ops::Range;

use super::syntax::{TokenKind, tokenize_line};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operand {
    pub line: usize,
    pub range: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef {
    pub path: String,
    pub operand: Operand,
    pub count_operand: Operand,
    pub frames: Vec<(usize, Operand)>,
}

struct Token<'a> {
    value: &'a str,
    kind: TokenKind,
    operand: Operand,
}

impl<'a> Token<'a> {
    fn string(&self) -> Option<&'a str> {
        if self.kind != TokenKind::Str {
            return None;
        }
        self.value.strip_prefix('`')?.strip_suffix('`')
    }

    fn integer(&self) -> Option<i32> {
        match self.kind {
            TokenKind::Number => self.value.parse().ok(),
            _ => None,
        }
    }

    fn is_string(&self) -> bool {
        self.kind == TokenKind::Link || self.string().is_some()
    }
}

/// Parses one control body. The caller supplies the lines inside its section and their offset.
/// The client reads a string array and an integer array before dispatching to a control loader.
/// Numeric operands keep their positions so a preview can distinguish a frame from a parameter.
pub fn image_refs(lines: &[String], first_line: usize) -> Option<Vec<ImageRef>> {
    let mut in_string = false;
    let mut tokens = lines.iter().enumerate().flat_map(|(line, text)| {
        let (tokens, next) = tokenize_line(text, in_string);
        in_string = next;
        tokens.into_iter().filter_map(move |token| {
            let value = &text[token.range.clone()];
            (!matches!(token.kind, TokenKind::Comment) && !value.trim().is_empty()).then_some(
                Token {
                    value,
                    kind: token.kind,
                    operand: Operand {
                        line: first_line + line,
                        range: token.range,
                    },
                },
            )
        })
    });

    let first = tokens.next()?;
    let kind = first
        .string()
        .unwrap_or(first.value)
        .trim()
        .to_ascii_lowercase();
    if kind.ends_with(".img") {
        // Some editor snippets omit the control header and keep just the image and its list.
        let (count, numbers) = integers(&mut tokens)?;
        return Some(
            make_image(first, count, numbers.into_iter())
                .into_iter()
                .collect(),
        );
    }
    if !kind.starts_with('[') || !kind.ends_with(']') {
        return None;
    }

    // Control name
    if !tokens.next()?.is_string() {
        return None;
    }
    tokens.next()?.integer()?; // X
    tokens.next()?.integer()?; // Y
    let count = usize::try_from(tokens.next()?.integer()?).ok()?;
    let mut strings = Vec::new();
    for _ in 0..count {
        let token = tokens.next()?;
        if !token.is_string() {
            return None;
        }
        strings.push(token);
    }
    let (count, numbers) = integers(&mut tokens)?;
    let refs = strings
        .into_iter()
        .enumerate()
        .filter_map(|(slot, token)| {
            let positions = frame_positions(&kind, slot, &numbers);
            if positions.is_empty() {
                return None;
            }
            make_image(
                token,
                count.clone(),
                positions.into_iter().map(|i| numbers[i].clone()),
            )
        })
        .collect();
    Some(refs)
}

fn integers<'a>(
    tokens: &mut impl Iterator<Item = Token<'a>>,
) -> Option<(Operand, Vec<(i32, Operand)>)> {
    let token = tokens.next()?;
    let count = usize::try_from(token.integer()?).ok()?;
    let mut numbers = Vec::new();
    for _ in 0..count {
        let token = tokens.next()?;
        numbers.push((token.integer()?, token.operand));
    }
    Some((token.operand, numbers))
}

fn frame_positions(kind: &str, slot: usize, numbers: &[(i32, Operand)]) -> Vec<usize> {
    let end = numbers.len();
    let positions = match (kind, slot) {
        ("[image]" | "[numberset]" | "[time]", 0) => 0..1,
        ("[editbox]", 0) if numbers.first().is_some_and(|n| n.0 > 0) => 0..1,
        ("[button]" | "[checkbox]" | "[text button]", 0) => 0..4,
        // These layouts are also present in the UI scripts of released PVFs.
        ("[board image]", 0) if end == 11 => 0..end,
        ("[control]", 0) if matches!(end, 3 | 5) => 2..3,
        ("[vscroll]", 0) => 0..8,
        ("[vscroll]", 1) => 8..10,
        ("[radiobutton]", 0) => {
            let Some((count, _)) = numbers.first() else {
                return Vec::new();
            };
            // Four image states and two coordinates for each radio button.
            return (1..end.saturating_sub(5))
                .step_by(6)
                .take(usize::try_from(*count).unwrap_or_default())
                .flat_map(|start| start..start + 4)
                .collect();
        }
        _ => return Vec::new(),
    };
    positions.take_while(|&index| index < end).collect()
}

fn make_image(
    token: Token<'_>,
    count_operand: Operand,
    numbers: impl Iterator<Item = (i32, Operand)>,
) -> Option<ImageRef> {
    let path = token.string()?.trim();
    if !path
        .get(path.len().saturating_sub(4)..)?
        .eq_ignore_ascii_case(".img")
    {
        return None;
    }
    Some(ImageRef {
        path: path.to_owned(),
        operand: token.operand,
        count_operand,
        frames: numbers
            .filter_map(|(value, operand)| Some((usize::try_from(value).ok()?, operand)))
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(body: &str) -> Vec<(String, Vec<usize>)> {
        let lines = body.lines().map(str::to_owned).collect::<Vec<_>>();
        image_refs(&lines, 0)
            .expect("control body")
            .into_iter()
            .map(|image| {
                (
                    image.path,
                    image.frames.into_iter().map(|(index, _)| index).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn reads_frame_fields_by_control_and_image_slot() {
        assert_eq!(
            frames("`[image]` `191` 190 114 1 `Profile.img` 2 28 1"),
            [("Profile.img".into(), vec![28])]
        );
        assert_eq!(
            frames("`[image]` `test image` 150 50 2 `Example.img` `linear` 1 5"),
            [("Example.img".into(), vec![5])]
        );
        let malformed = ["`[image]` `test image` 150 50 1 `Example.img` `linear` 1 5".into()];
        assert!(image_refs(&malformed, 0).is_none());
        assert_eq!(
            frames(
                "`[board image]` `412` 0 0 1 `WindowCommon.img` 11\n268 299 213 214 215 216 217 218 219 220 221"
            ),
            [(
                "WindowCommon.img".into(),
                vec![268, 299, 213, 214, 215, 216, 217, 218, 219, 220, 221]
            )]
        );
        assert_eq!(
            frames(
                "[vscroll] `scroll` 200 90 2 `Buttons.img` `Track.img`\n11 0 0 1 0 2 2 3 2 6 8 10"
            ),
            [
                ("Buttons.img".into(), vec![0, 0, 1, 0, 2, 2, 3, 2]),
                ("Track.img".into(), vec![6, 8])
            ]
        );
        assert_eq!(
            frames(
                "`[text button]` `ok` 100 55 2 `Buttons.img` <20::ok`확인 > 계속`> // label\n5 12 13 14 15 13032"
            ),
            [("Buttons.img".into(), vec![12, 13, 14, 15])]
        );
        assert_eq!(
            frames(
                "`[radiobutton]` `radio` 0 0 1 `Buttons.img` 14 2 98 99 100 98 4 26 101 102 103 101 129 26 0"
            ),
            [(
                "Buttons.img".into(),
                vec![98, 99, 100, 98, 101, 102, 103, 101]
            )]
        );
        assert_eq!(
            frames("`[control]` `background` 97 40 1 `Background.img` 3 448 368 28"),
            [("Background.img".into(), vec![28])]
        );
        assert!(frames("`[editbox]` `edit` 0 0 1 `Edit.img` 6 0 100 17 50 50 0").is_empty());
        assert!(
            frames("`[numberset]` `counter` 0 0 1 `Digits.img` 7 -1 2 -3 2 0 0 1")[0]
                .1
                .is_empty()
        );
        assert!(frames("`[radiobutton]` `radio` 0 0 1 `Buttons.img` 2 0 0").is_empty());
        assert!(frames("`[unknown]` `item` 0 0 1 `Item.img` 2 3 4").is_empty());
    }
}

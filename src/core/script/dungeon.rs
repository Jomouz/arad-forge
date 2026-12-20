// SPDX-License-Identifier: GPL-3.0-only
//! Read-only projection of live `[greed]` sections. Never infer adjacent rooms
//! from a map's list of direction codes without a dungeon `[size]`.

use std::sync::Arc;

use super::{buffer::Pos, structure::Section};
use crate::core::catalog::summary::section_symbol_value;
use crate::core::text::greed;

const MAX_SIDE: usize = 32;

#[derive(Debug)]
pub struct Layout {
    pub first_line: usize,
    pub greed_line: usize,
    pub grid: Result<Grid, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Dungeon,
    Entrances,
    Unplaced,
}

#[derive(Debug)]
pub struct Grid {
    pub width: usize,
    pub height: usize,
    pub rooms: Vec<Room>,
    pub kind: Kind,
    pub image: Option<Arc<str>>,
}

#[derive(Debug)]
pub struct Room {
    pub pos: Pos,
    pub(crate) mask: u8,
    len: usize,
    pub start: bool,
    pub boss: bool,
    pub maps: Vec<i32>,
    pub boss_maps: Vec<i32>,
}

impl Room {
    pub fn code(&self) -> &'static str {
        const CODES: &str = "AABBCCDDEEFFGGHHIIJJKKLLMMNNOOPP";
        let start = 2 * usize::from(self.mask);
        &CODES[start..start + self.len]
    }

    pub fn end(&self) -> Pos {
        Pos::new(self.pos.line, self.pos.col + self.len)
    }

    pub fn directions(&self) -> &'static str {
        [
            "无出口",
            "右",
            "上",
            "右上",
            "左",
            "左右",
            "左上",
            "左上右",
            "下",
            "右下",
            "上下",
            "右上下",
            "左下",
            "左右下",
            "左上下",
            "四向",
        ][self.mask as usize]
    }
}

/// `[maze info]` commonly has no closing tag. Each following size / greed
/// begins a fresh layout even when that optional header was omitted.
pub fn layouts(lines: &[String], sections: &[Section]) -> Vec<Layout> {
    let mut result = Vec::new();
    let mut first = None;
    let mut size = None;
    let mut image = None;
    let mut dungeon = false;
    let mut field_start = 0;
    for (i, section) in sections.iter().enumerate() {
        match section.norm.as_str() {
            "minimap image" => image = section_symbol_value(section, lines).map(Arc::from),
            "dungeon type" => dungeon = true,
            "maze info" => {
                dungeon = true;
                first = Some(section.line);
                size = None;
                field_start = i + 1;
            }
            "size" => {
                size = Some(section);
                field_start = i + 1;
            }
            "greed" => {
                let mut grid = parse_grid(lines, section, size, dungeon, image.clone());
                if let Ok(grid) = &mut grid
                    && grid.kind == Kind::Dungeon
                {
                    // Repeated lists replace, rather than append to, earlier
                    // candidates. Apply only the final list for each role.
                    let (mut start, mut boss) = (None, None);
                    for field in sections[field_start..i].iter().chain(&sections[i + 1..]) {
                        match field.norm.as_str() {
                            "size" | "greed" | "maze info" => break,
                            "start map" => start = Some(field),
                            "boss map" => boss = Some(field),
                            "map specification" | "boss map specification" => {
                                grid.mark(field, lines)
                            }
                            _ => (),
                        }
                    }
                    for field in [start, boss].into_iter().flatten() {
                        grid.mark(field, lines);
                    }
                }
                result.push(Layout {
                    first_line: first
                        .take()
                        .or_else(|| size.map(|s| s.line))
                        .unwrap_or(section.line),
                    greed_line: section.line,
                    grid,
                });
                size = None;
                field_start = i + 1;
            }
            _ => (),
        }
    }
    result
}

fn contents<'a>(
    section: &'a Section,
    lines: &'a [String],
) -> impl Iterator<Item = (usize, &'a str)> {
    (section.line..=section.end_line.min(lines.len().saturating_sub(1))).filter_map(move |i| {
        let text = lines.get(i)?;
        let start = if i == section.line {
            section.col.end
        } else {
            0
        };
        let end = section
            .close
            .as_ref()
            .filter(|(line, _)| *line == i)
            .map_or(text.len(), |(_, span)| span.start);
        Some((i, text.get(start..end)?))
    })
}

fn numbers<'a>(
    section: &'a Section,
    lines: &'a [String],
) -> impl Iterator<Item = Result<i32, std::num::ParseIntError>> + 'a {
    contents(section, lines).flat_map(|(_, s)| {
        s.split_once("//")
            .map_or(s, |(text, _)| text)
            .split_ascii_whitespace()
            .map(str::parse)
    })
}

impl Grid {
    fn mark(&mut self, field: &Section, lines: &[String]) {
        let mut values = numbers(field, lines).map_while(Result::ok);
        // Specifications have ONE coordinate followed by an arbitrary list of IDs.
        // In contrast, the start/boss fields are lists of coordinate pairs.
        let index = |x: i32, y: i32| {
            let (x, y) = (x as usize, y as usize);
            (x < self.width && y < self.height).then(|| y * self.width + x)
        };
        if matches!(
            field.norm.as_str(),
            "map specification" | "boss map specification"
        ) {
            if let (Some(x), Some(y)) = (values.next(), values.next())
                && let Some(i) = index(x, y)
            {
                let room = &mut self.rooms[i];
                let ids = if field.norm == "map specification" {
                    &mut room.maps
                } else {
                    &mut room.boss_maps
                };
                ids.clear();
                ids.extend(values);
            }
            return;
        }
        let start = field.norm == "start map";
        while let (Some(x), Some(y)) = (values.next(), values.next()) {
            if let Some(i) = index(x, y) {
                let room = &mut self.rooms[i];
                if start {
                    room.start = true;
                } else {
                    room.boss = true;
                }
            }
        }
    }
}

const TOO_LARGE: &str = "小地图尺寸超过预览范围";

fn dimensions(size: &Section, lines: &[String]) -> Result<(usize, usize), &'static str> {
    let mut values = numbers(size, lines);
    let (Some(Ok(w)), Some(Ok(h)), None) = (values.next(), values.next(), values.next()) else {
        return Err("[size] 需要列数和行数");
    };
    if w <= 0 || h <= 0 {
        return Err("[size] 列数和行数必须为正数");
    }
    if w as usize > MAX_SIDE || h as usize > MAX_SIDE {
        return Err(TOO_LARGE);
    }
    Ok((w as usize, h as usize))
}

/// Early plain scripts may include a localization key before the actual codes.
fn skip_language_key(s: &str) -> &str {
    if let Some((key, value)) = s.split_once(':')
        && let Some((prefix, digits)) = key.split_once("for japan_")
        && prefix.chars().count() == 5
        && prefix.chars().skip(1).take(3).eq("Lan".chars())
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return value;
    }
    s
}

fn letters(lines: &[String], section: &Section) -> Result<Vec<(Pos, u8)>, &'static str> {
    let mut result = Vec::new();
    let mut opened = false;
    for (line, text) in contents(section, lines) {
        let mut s = text.trim_start();
        if !opened {
            if s.is_empty() || s.starts_with("//") {
                continue;
            }
            s = skip_language_key(s.strip_prefix('`').ok_or("[greed] 缺少反引号字符串")?);
            opened = true;
        }
        let offset = if line == section.line {
            section.col.end
        } else {
            0
        };
        let offset = offset + text.len() - s.len();
        for (col, b) in s.bytes().enumerate() {
            if b == b'`' {
                return if result.is_empty() {
                    Err("[greed] 未填写房间码")
                } else {
                    Ok(result)
                };
            }
            if b == b'/' && s.as_bytes().get(col + 1) == Some(&b'/') {
                break;
            }
            if b.is_ascii_whitespace() {
                continue;
            }
            if result.len() >= 2 * MAX_SIDE * MAX_SIDE {
                return Err(TOO_LARGE);
            }
            result.push((
                Pos::new(line, offset + col),
                greed::letter_mask(b).ok_or("[greed] 存在无法识别的方向码")?,
            ));
        }
    }
    Err("[greed] 缺少完整的反引号字符串")
}

fn adjacent(a: Pos, b: Pos) -> bool {
    a.line == b.line && a.col + 1 == b.col
}

fn parse_grid(
    lines: &[String],
    section: &Section,
    size: Option<&Section>,
    dungeon: bool,
    image: Option<Arc<str>>,
) -> Result<Grid, String> {
    let declared = size.map(|size| dimensions(size, lines)).transpose()?;
    let codes = letters(lines, section)?;
    // Never repair a truncated, doubled grid by splitting valid pairs. Accept
    // compact grids only with an exact size or distinct single-letter tokens.
    let (pairs, tail) = codes.as_chunks::<2>();
    let paired = tail.is_empty()
        && pairs
            .iter()
            .all(|[(a, x), (b, y)]| adjacent(*a, *b) && x == y);
    let len = if paired {
        2
    } else if declared.map_or_else(
        || codes.windows(2).all(|c| !adjacent(c[0].0, c[1].0)),
        |(w, h)| codes.len() == w * h,
    ) {
        1
    } else {
        return Err("[greed] 方向码与尺寸不符或混用了单字母和双字母码".into());
    };
    let count = codes.len() / len;
    let (width, height, kind) = if let Some((width, height)) = declared {
        if count != width * height {
            return Err(format!(
                "{width} × {height} 需要 {} 格，实际 {count} 格",
                width * height
            ));
        }
        (width, height, Kind::Dungeon)
    } else if dungeon {
        (count, 1, Kind::Unplaced)
    } else {
        // Map scripts serialize pairs, not rows. Whitespace is not a boundary.
        if !count.is_multiple_of(2) {
            return Err("房间出入口方向码需要两两成组".into());
        }
        (2, count / 2, Kind::Entrances)
    };
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(TOO_LARGE.into());
    }
    let rooms = codes
        .into_iter()
        .step_by(len)
        .map(|(pos, mask)| Room {
            pos,
            mask,
            len,
            start: false,
            boss: false,
            maps: vec![],
            boss_maps: vec![],
        })
        .collect();
    Ok(Grid {
        width,
        height,
        rooms,
        kind,
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::script::{buffer::TextBuffer, structure::analyze, syntax::line_string_states};

    fn parse(text: &str) -> Vec<Layout> {
        let buf = TextBuffer::from_text(text);
        let lines = buf.lines();
        layouts(lines, &analyze(lines, &line_string_states(lines)).sections)
    }

    #[test]
    fn sized_grids_are_row_major_and_candidates_are_local() {
        let layouts = parse(
            "[minimap image] `Map/MiniMap/Act1.img`\n[maze info]\n[size] 2 2 // columns, rows\n[greed] `JJ\n MM DDGG`\n[start map] 0 0\n[start map] -1 1 0 1 1 1\n[boss map] 1 1\n[map specification] 2 0 0 0 17\n[map specification] 0 1 21\n[map specification] 0 1 23 24\n[boss map specification] 0 1 25\n[maze info]\n[size] 1 1\n[greed] `AA`\n[start map] 0 0\n[boss map] 0 0",
        );
        assert_eq!(layouts.len(), 2);
        let grid = layouts[0].grid.as_ref().unwrap();
        assert_eq!((grid.width, grid.height), (2, 2));
        let rooms = &grid.rooms;
        assert_eq!(
            rooms.iter().map(Room::directions).collect::<Vec<_>>(),
            ["右下", "左下", "右上", "左上"]
        );
        assert!(rooms[0].maps.is_empty() && !rooms[0].start);
        assert_eq!(rooms[0].pos, Pos::new(3, 9));
        assert_eq!(rooms[2].pos, Pos::new(4, 4));
        assert_eq!(rooms[2].maps, [23, 24]);
        assert_eq!(rooms[2].boss_maps, [25]);
        assert!(rooms[2].start && !rooms[2].boss && rooms[3].start && rooms[3].boss);
        let next = layouts[1].grid.as_ref().unwrap();
        assert_eq!(next.image.as_deref(), Some("Map/MiniMap/Act1.img"));
        assert!(next.rooms[0].start && next.rooms[0].boss && next.rooms[0].maps.is_empty());
        assert_eq!(next.rooms[0].mask, 0);
    }

    #[test]
    fn map_pairs_ignore_wrapping_and_select_original_spelling() {
        for (text, expected) in [("`JJ JJ FF\nEE`", "EE"), ("`J J F E`", "E")] {
            let script = format!("[greed] {text}\n`unrelated`");
            let grid = parse(&script).pop().unwrap().grid.unwrap();
            assert_eq!(grid.kind, Kind::Entrances);
            assert_eq!((grid.width, grid.height), (2, 2));
            let r = &grid.rooms[3];
            assert_eq!(r.code(), expected);
            assert_eq!(
                &script.lines().nth(r.pos.line).unwrap()[r.pos.col..r.end().col],
                expected
            );
        }
        let grid = parse("[size] 3 2\n[greed] `JFM\nDFG`")
            .pop()
            .unwrap()
            .grid
            .unwrap();
        assert_eq!(grid.rooms[2].mask, 12);
        assert_eq!(grid.rooms[2].pos, Pos::new(1, 11));
        let grid = parse("[dungeon type] `tower`\n[greed] `FFFF`")
            .pop()
            .unwrap()
            .grid
            .unwrap();
        assert_eq!(grid.kind, Kind::Unplaced);
    }

    #[test]
    fn malformed_inputs_do_not_fabricate_rooms() {
        for s in [
            "[greed] `AA`",
            "[greed] `BB EE",
            "[greed] `月`",
            "[greed] `BAD?`",
            "[greed] `AA B`",
            "[size] 0 2\n[greed] `AA`",
            "[size] 2147483647 2147483647\n[greed] `AA`",
            "[size] 2 1\n[greed] `BB`",
            "[size] 1 2\n[greed] ``",
        ] {
            assert!(parse(s)[0].grid.is_err(), "{s}");
        }
        assert!(parse("// [greed] `BB BB`\n[name]\n`example\n[greed]\n`").is_empty());
    }
}

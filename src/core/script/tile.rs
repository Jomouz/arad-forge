// SPDX-License-Identifier: GPL-3.0-only
//! Live tile references. A board is an ordered list of pairs, not a map strip.

use super::{
    buffer::Pos,
    structure::Section,
    syntax::{TokenKind, tokenize_line, visit_line},
};
use std::{collections::HashMap, ops::Range};

#[derive(Debug)]
pub struct Cell<T> {
    pub span: Range<Pos>,
    pub value: T,
}

#[derive(Debug)]
pub enum Layer {
    Board(Vec<Cell<(i32, i32)>>),
    Strip(Vec<Cell<MapTile>>),
}

#[derive(Debug, PartialEq, Eq)]
pub enum MapTile {
    Path(String),
    Unregistered(i32),
}

const MAX_BOARD_CELLS: usize = 256;
const MAX_MAP_CELLS: usize = 4096;

fn values<'a>(lines: &'a [String], section: &Section, limit: usize) -> Option<Vec<Cell<&'a str>>> {
    let fields = read_prefix(lines, section, limit + 1)?;
    (fields.len() <= limit).then_some(fields)
}

fn read_prefix<'a>(
    lines: &'a [String],
    section: &Section,
    limit: usize,
) -> Option<Vec<Cell<&'a str>>> {
    enum Stop {
        Complete,
        Invalid,
    }

    let mut out = Vec::new();
    for i in section.line..=section.end_line {
        let line = lines.get(i)?;
        let offset = if i == section.line {
            section.col.end
        } else {
            0
        };
        let body = line.get(offset..)?;
        match visit_line(body, false, |token| {
            let s = &body[token.range.clone()];
            match token.kind {
                TokenKind::Comment => (),
                TokenKind::Text if s.trim().is_empty() => (),
                TokenKind::CloseTag if crate::core::catalog::normalize_tag(s) == section.norm => {
                    return Err(Stop::Complete);
                }
                TokenKind::Number | TokenKind::Str
                    if s.len() <= 1024 && (token.kind != TokenKind::Str || quoted(s).is_some()) =>
                {
                    out.push(Cell {
                        span: Pos::new(i, offset + token.range.start)
                            ..Pos::new(i, offset + token.range.end),
                        value: s,
                    });
                    if out.len() == limit {
                        return Err(Stop::Complete);
                    }
                }
                _ => return Err(Stop::Invalid),
            }
            Ok(())
        }) {
            Ok(false) => (),
            Err(Stop::Complete) => return Some(out),
            Ok(true) | Err(Stop::Invalid) => return None,
        }
    }
    Some(out)
}

fn quoted(raw: &str) -> Option<&str> {
    raw.strip_prefix('`')?.strip_suffix('`')
}

pub fn pairs(lines: &[String], section: &Section) -> Option<Vec<Cell<(i32, i32)>>> {
    let fields = values(lines, section, MAX_BOARD_CELLS * 2)?;
    let (pairs, rest) = fields.as_chunks::<2>();
    if pairs.is_empty() || !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|[id, param]| {
            Some(Cell {
                span: id.span.start..param.span.end,
                value: (id.value.parse().ok()?, param.value.parse().ok()?),
            })
        })
        .collect()
}

pub fn parse(
    path: &str,
    lines: &[String],
    section: &Section,
    outline: &[Section],
) -> Result<Layer, &'static str> {
    if path.ends_with(".bm") && section.norm == "tile" {
        return pairs(lines, section)
            .map(Layer::Board)
            .ok_or("棋盘需要成对的整数：格子 ID、参数（最多 256 格）");
    }
    if !path.ends_with(".map") || !matches!(section.norm.as_str(), "tile" | "extended tile") {
        return Err("不支持的图层");
    }
    let cells = if section.norm == "extended tile"
        && let Some(cells) = indexed_tiles(lines, section, outline)?
    {
        cells
    } else {
        map_values(lines, section, MAX_MAP_CELLS)?
            .into_iter()
            .map(|field| {
                Ok(Cell {
                    span: field.span,
                    value: MapTile::Path(tile_path(field.value)?.into()),
                })
            })
            .collect::<Result<Vec<_>, &'static str>>()?
    };
    Ok(Layer::Strip(cells))
}

fn map_values<'a>(
    lines: &'a [String],
    section: &Section,
    limit: usize,
) -> Result<Vec<Cell<&'a str>>, &'static str> {
    let fields = read_prefix(lines, section, limit + 1).ok_or("图块列表格式无效")?;
    if fields.len() > limit {
        return Err(if section.norm == "tile files" {
            "[tile files] 超过预览上限（4096 个路径）"
        } else {
            "图块列表超过预览上限（每层 4096 格）"
        });
    }
    Ok(fields)
}

fn tile_path(raw: &str) -> Result<&str, &'static str> {
    let path = quoted(raw).ok_or("需要用反引号包围的图块路径")?;
    if path.trim().is_empty() {
        return Err("图块路径为空");
    }
    Ok(path)
}

fn indexed_tiles(
    lines: &[String],
    section: &Section,
    outline: &[Section],
) -> Result<Option<Vec<Cell<MapTile>>>, &'static str> {
    let start = outline.partition_point(|s| s.line <= section.line);
    let mut files = None;
    let mut grid = None;
    for child in outline[start..]
        .iter()
        .take_while(|s| s.line < section.end_line)
        .filter(|s| s.depth == section.depth + 1)
    {
        let slot = match child.norm.as_str() {
            "tile files" => &mut files,
            "tile map" => &mut grid,
            _ => continue,
        };
        if slot.replace(child).is_some() {
            return Err("扩展图块含重复的 [tile files] 或 [tile map]");
        }
    }
    let (files, grid) = match (files, grid) {
        (None, None) => return Ok(None),
        (Some(files), Some(grid)) => (files, grid),
        _ => return Err("扩展图块需要同时包含 [tile files] 和 [tile map]"),
    };

    let fields = map_values(lines, files, MAX_MAP_CELLS * 2)?;
    let (pairs, tail) = fields.as_chunks::<2>();
    if !tail.is_empty() {
        return Err("[tile files] 需要成对的编号和路径");
    }
    let mut paths = HashMap::with_capacity(pairs.len());
    for [id, path] in pairs {
        let id = id
            .value
            .parse::<i32>()
            .map_err(|_| "[tile files] 编号无效")?;
        if paths.insert(id, tile_path(path.value)?).is_some() {
            return Err("[tile files] 含重复编号");
        }
    }

    let cells = map_values(lines, grid, MAX_MAP_CELLS)?
        .into_iter()
        .map(|cell| {
            let id = cell
                .value
                .parse::<i32>()
                .map_err(|_| "[tile map] 编号无效")?;
            Ok(Cell {
                span: cell.span,
                value: match paths.get(&id) {
                    Some(&path) => MapTile::Path(path.to_owned()),
                    None => MapTile::Unregistered(id),
                },
            })
        })
        .collect::<Result<Vec<_>, &'static str>>()?;
    Ok(Some(cells))
}

/// Some renderers put the next ID on the same line as the previous path.
pub fn registry(text: &str) -> std::collections::HashMap<i32, String> {
    let mut index = std::collections::HashMap::new();
    let mut pending = None;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let (tokens, open) = tokenize_line(line, false);
        if open {
            pending = None;
            continue;
        }
        for token in tokens {
            let raw = &line[token.range];
            match token.kind {
                TokenKind::Text if raw.trim().is_empty() => (),
                TokenKind::Comment | TokenKind::Header => break,
                TokenKind::Number => pending = raw.parse().ok(),
                TokenKind::Str => {
                    if let (Some(id), Some(path)) = (pending.take(), quoted(raw))
                        && path.len() <= 1024
                    {
                        index.insert(id, path.to_owned());
                    }
                }
                _ => pending = None,
            }
        }
    }
    index
}

#[derive(Debug, Default)]
pub struct Tile {
    pub images: Vec<(String, usize)>,
    pub offset: Option<i32>,
    pub base_height: Option<usize>,
}

/// A map variant may sit one directory below its sibling Tile folder. Only
/// suggest that exact file when neither the local nor archive-root path exists.
pub fn resolve_tile(
    base: &str,
    raw: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<(String, bool)> {
    resolve_map_asset(base, raw, "tile/", ".til", exists)
}

pub fn resolve_animation(
    base: &str,
    raw: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<(String, bool)> {
    resolve_map_asset(base, raw, "animation/", ".ani", exists)
}

fn resolve_map_asset(
    base: &str,
    raw: &str,
    folder: &str,
    extension: &str,
    exists: impl Fn(&str) -> bool,
) -> Option<(String, bool)> {
    if let Some(path) = super::paths::resolve_ref(base, raw, &exists) {
        return Some((path, false));
    }
    let dir = base.strip_prefix("map/")?.rsplit_once('/')?.0;
    let parent = dir.rsplit_once('/')?.0;
    let raw = raw.replace('\\', "/").to_ascii_lowercase();
    let name = raw.strip_prefix(folder)?;
    if name.contains('/') || !name.ends_with(extension) {
        return None;
    }
    let path = format!("map/{parent}/{folder}{name}");
    exists(&path).then_some((path, true))
}

/// Keep every IMAGE occurrence; an explicit empty path is a transparent slot.
pub fn tile(lines: &[String], sections: &[Section]) -> Option<Tile> {
    let mut tile = Tile::default();
    for section in sections.iter().filter(|s| s.depth == 0) {
        match section.norm.as_str() {
            "image" => {
                let fields = values(lines, section, 2)?;
                let [image, index] = fields.as_slice() else {
                    return None;
                };
                if tile.images.len() >= 16 {
                    return None;
                }
                tile.images
                    .push((quoted(image.value)?.to_owned(), index.value.parse().ok()?));
            }
            "img pos" => {
                let fields = values(lines, section, 1)?;
                let offset = fields.first()?.value.parse().ok()?;
                if !(-4096..=4096).contains(&offset) {
                    return None;
                }
                tile.offset = Some(offset);
            }
            "pass type" => {
                // One collision cell is 16 x 12 px. Rows may wrap arbitrarily.
                tile.base_height = values(lines, section, 14 * 256)
                    .filter(|v| {
                        !v.is_empty()
                            && v.len().is_multiple_of(14)
                            && v.iter().all(|c| c.value.parse::<i32>().is_ok())
                    })
                    .map(|v| 120 + v.len() / 14 * 12);
            }
            _ => {}
        }
    }
    (!tile.images.is_empty()).then_some(tile)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Strip,
    Screen([i32; 2]),
    World([i32; 3]),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Backdrop {
    pub path: String,
    pub layer: String,
    pub upper: bool,
    pub anchor: Anchor,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Backdrops {
    pub records: Vec<Backdrop>,
    pub incomplete: bool,
}

impl Backdrops {
    fn add(&mut self, path: &str, layer: &str, order: &str, anchor: Anchor) {
        let layer = layer.to_ascii_lowercase();
        let order = order
            .strip_prefix('[')
            .and_then(|o| o.strip_suffix(']'))
            .unwrap_or(order);
        if !path.is_empty()
            && matches!(
                layer.as_str(),
                "[distantback]"
                    | "[middleback]"
                    | "[closeback]"
                    | "[bottom]"
                    | "[normal]"
                    | "[close]"
                    | "[cover]"
            )
            && (order.eq_ignore_ascii_case("below") || order.eq_ignore_ascii_case("upper"))
        {
            self.records.push(Backdrop {
                path: path.into(),
                layer,
                upper: order.eq_ignore_ascii_case("upper"),
                anchor,
            });
        } else {
            self.incomplete = true;
        }
    }
}

/// Both flat triples and nested ANI records are in use. Never consume fields
/// from the following record when a script is only partially edited.
pub fn backdrops(lines: &[String], sections: &[Section]) -> Backdrops {
    const PLACED: usize = 256;
    const STRIPS: usize = 64;
    let mut result = Backdrops::default();
    if let Some(section) = sections
        .iter()
        .rfind(|s| s.norm == "animation" && s.depth == 0)
    {
        let fields = read_prefix(lines, section, 5 * PLACED + 1);
        result.incomplete = fields.is_none();
        let fields = fields.unwrap_or_default();
        let (records, tail) = fields.as_chunks::<5>();
        result.incomplete |= !tail.is_empty();
        for [p, l, x, y, z] in records {
            if let (Some(path), Some(layer), Ok(x), Ok(y), Ok(z)) = (
                quoted(p.value),
                quoted(l.value),
                x.value.parse::<i32>(),
                y.value.parse::<i32>(),
                z.value.parse::<i32>(),
            ) && [x, y, z].iter().all(|n| n.unsigned_abs() <= 131072)
            {
                result.add(path, layer, "[below]", Anchor::World([x, y, z]));
            } else {
                result.incomplete = true;
            }
        }
    }
    let Some(last) = sections
        .iter()
        .rposition(|s| s.norm == "background animation" && s.depth == 0)
    else {
        return result;
    };
    let section = &sections[last];
    if let Some(fields) = read_prefix(lines, section, STRIPS * 3 + 1) {
        let (records, tail) = fields.as_chunks::<3>();
        result.incomplete |= !tail.is_empty();
        for [p, l, o] in records {
            if let (Some(path), Some(layer), Some(order)) =
                (quoted(p.value), quoted(l.value), quoted(o.value))
            {
                result.add(path, layer, order, Anchor::Strip);
            } else {
                result.incomplete = true;
            }
        }
    } else {
        // Legacy flat lists replace earlier lists. Nested lists can instead
        // split the same sequence into adjacent one-record containers.
        let is_nested = |i: usize, s: &Section| {
            s.norm == "background animation"
                && sections
                    .get(i + 1)
                    .is_some_and(|a| a.depth == 1 && a.norm == "ani info")
        };
        let Some(first) = sections[..=last]
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, s)| s.depth == 0)
            .take_while(|&(i, s)| is_nested(i, s))
            .map(|(i, _)| i)
            .last()
        else {
            result.incomplete = true;
            return result;
        };
        let mut count = 0;
        for (i, block) in sections
            .iter()
            .enumerate()
            .take(last + 1)
            .skip(first)
            .filter(|(_, s)| s.depth == 0)
        {
            let children = &sections[i + 1..];
            for (j, ani) in children
                .iter()
                .enumerate()
                .take_while(|(_, s)| s.line < block.end_line)
                .filter(|(_, s)| s.depth == 1 && s.norm == "ani info")
            {
                if count == STRIPS {
                    result.incomplete = true;
                    return result;
                }
                count += 1;
                if ani.close.is_none() {
                    result.incomplete = true;
                    continue;
                }
                let child = |name: &str| {
                    children[j + 1..]
                        .iter()
                        .take_while(|s| s.line < ani.end_line)
                        .find(|s| s.depth == ani.depth + 1 && s.norm == name)
                };
                let field = |name: &str| quoted(values(lines, child(name)?, 1)?.first()?.value);
                let mut anchor = Anchor::Strip;
                if let Some(pos) = child("screen pos") {
                    let Some([x, y]) = screen_pos(lines, pos) else {
                        result.incomplete = true;
                        continue;
                    };
                    anchor = Anchor::Screen([x, y]);
                }
                if let (Some(path), Some(layer), Some(order)) =
                    (field("filename"), field("layer"), field("order"))
                {
                    result.add(path, layer, order, anchor);
                } else {
                    result.incomplete = true;
                }
            }
        }
    }
    result
}

fn screen_pos(lines: &[String], section: &Section) -> Option<[i32; 2]> {
    let fields = values(lines, section, 2)?;
    let [x, y] = fields.as_slice() else {
        return None;
    };
    let pos: [i32; 2] = [x.value.parse().ok()?, y.value.parse().ok()?];
    pos.iter()
        .all(|v| v.unsigned_abs() <= 131072)
        .then_some(pos)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::script::{structure::analyze, syntax::line_string_states};
    fn doc(text: &str) -> (Vec<String>, Vec<Section>) {
        let lines: Vec<_> = text.lines().map(str::to_owned).collect();
        let sections = analyze(&lines, &line_string_states(&lines)).sections;
        (lines, sections)
    }
    #[test]
    fn spans_and_signed_pairs_across_lines() {
        let (lines, s) = doc("[tile] 1 1 // 99\n 12\n -3 3 3046 [/tile]");
        let Layer::Board(cells) = parse("x.bm", &lines, &s[0], &s).unwrap() else {
            panic!()
        };
        assert_eq!(cells.len(), 3);
        assert_eq!(cells[1].span, Pos::new(1, 1)..Pos::new(2, 3));
        assert_eq!(cells[1].value, (12, -3));
        assert_eq!(cells[2].value, (3, 3046));
        assert!(parse("x.map", &lines, &s[0], &s).is_err());
        for bad in [
            "[tile] 1 1 2",
            "[tile] 1 `2`",
            "[tile] 1 2.5",
            "[tile] 1 1 broken 2 3",
        ] {
            let (l, s) = doc(bad);
            assert!(parse("x.bm", &l, &s[0], &s).is_err());
        }
    }
    #[test]
    fn prefer_local_tiles_and_bound_variant_lookup() {
        let map = "map/area/variant/a.map";
        let sibling = "map/area/tile/a.til";
        assert_eq!(
            resolve_tile(map, "Tile\\A.til", |p| p == sibling),
            Some((sibling.to_owned(), true))
        );
        assert_eq!(
            resolve_tile(map, "Tile/A.til", |_| true),
            Some(("map/area/variant/tile/a.til".into(), false))
        );
        assert_eq!(
            resolve_tile("map/area/a.map", "Tile/A.til", |p| p == "map/tile/a.til"),
            None
        );
        let animation = "map/area/animation/sky.ani";
        assert_eq!(
            resolve_animation(map, "Animation\\Sky.ani", |p| p == animation),
            Some((animation.into(), true))
        );
        assert_eq!(
            resolve_animation(map, "Animation/Sky.ani", |_| true),
            Some(("map/area/variant/animation/sky.ani".into(), false))
        );
        assert!(
            resolve_animation(map, "Animation/sub/Sky.ani", |p| p
                == "map/area/animation/sub/sky.ani")
            .is_none()
        );
        assert!(
            resolve_animation("map/area/a.map", "Animation/Sky.ani", |p| p
                == "map/animation/sky.ani")
            .is_none()
        );
    }

    #[test]
    fn registry_ignores_row_boundaries() {
        let index =
            registry("#PVF_File\n1\n`tile/start.bt`\t2\n`tile/end.bt` 12 `tile/move.bt` // 3");
        assert_eq!(index.len(), 3);
        assert_eq!(index[&2], "tile/end.bt");
        assert_eq!(index[&12], "tile/move.bt");
        assert!(!registry("1 `unterminated\n`other.bt`").contains_key(&1));
    }

    #[test]
    fn normalized_closing_tag_and_empty_path_are_unambiguous() {
        let (l, s) = doc("[extended tile]\n`a.til`\n[/EXTENDED   TILE]");
        assert!(parse("a.map", &l, &s[0], &s).is_ok());
        let (l, s) = doc("[tile] `  `");
        assert!(parse("a.map", &l, &s[0], &s).is_err());
        let (l, s) = doc("[IMAGE] `` 0");
        assert_eq!(tile(&l, &s).unwrap().images[0], (String::new(), 0));
    }

    #[test]
    fn background_records_support_flat_and_nested_forms_without_crossing_records() {
        let (l, s) = doc(
            "[background animation]\n`sky.ani`\n`[MIDDLEBACK]` `[below]`\n`fog.ani` `[close]` `[upper]`\n[/background animation]",
        );
        let flat = backdrops(&l, &s).records;
        assert_eq!(flat.len(), 2);
        assert_eq!(flat[0].layer, "[middleback]");
        assert!(flat[1].upper);
        let (l, s) =
            doc("[background animation]\n`fog.ani` `[close]` `upper`\n[/background animation]");
        assert_eq!(backdrops(&l, &s).records, flat[1..]);
        let (l, s) = doc(
            "[background animation]\n[ani info]\n[filename] `missing.ani`\n[/ani info]\n[ani info]\n[filename] `sky.ani`\n[layer] `[middleback]`\n[order] `[below]`\n[/ani info]\n[/background animation]",
        );
        assert_eq!(backdrops(&l, &s).records, flat[..1]);
        let (l, s) = doc(
            "[animation]\n`a.ani` `[bottom]` -4 200 3 `b.ani` `[normal]` 0 0 -2147483648\n[/animation]",
        );
        let placed = backdrops(&l, &s).records;
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].anchor, Anchor::World([-4, 200, 3]));
        for (n, expected) in [
            (42, Some(156)),
            (280, Some(360)),
            (420, Some(480)),
            (518, Some(564)),
            (560, Some(600)),
            (279, None),
        ] {
            let (l, s) = doc(&format!("[image] `` 0\n[pass type]\n{}", "0 ".repeat(n)));
            assert_eq!(tile(&l, &s).unwrap().base_height, expected);
        }
    }

    #[test]
    fn nested_blocks_preserve_screen_anchors_and_flat_lists_replace() {
        let block = |name: &str, pos: &str| {
            format!(
                "[background animation]\n[ani info]\n[filename] `{name}.ani`\n[layer] `[cover]`\n[order] `upper`\n{pos}\n[/ani info]\n[/background animation]\n"
            )
        };
        let (l, s) = doc(&(block("far", "[screen pos] 355 409")
            + &block("bad", "[screen pos] 0 -2147483648")
            + &block("fog", "")));
        let parsed = backdrops(&l, &s);
        assert!(parsed.incomplete);
        assert_eq!(parsed.records.len(), 2);
        assert_eq!(parsed.records[0].anchor, Anchor::Screen([355, 409]));
        assert_eq!(parsed.records[1].anchor, Anchor::Strip);
        assert_eq!(parsed.records[1].path, "fog.ani");
        let (l, s) = doc(
            "[background animation] `first.ani` `[close]` `upper`\n[/background animation]\n[background animation] `last.ani` `[close]` `below`\n[/background animation]",
        );
        let parsed = backdrops(&l, &s);
        assert!(!parsed.incomplete);
        assert_eq!(parsed.records.len(), 1);
        assert_eq!(parsed.records[0].path, "last.ani");
    }

    #[test]
    fn long_animations_keep_a_bounded_prefix_and_report_incomplete_records() {
        for n in [65, 199, 256, 257] {
            let (l, s) = doc(&format!(
                "[animation]\n{}[/animation]\n[background animation] `sky.ani` `[middleback]` `below`",
                "`fog.ani` `[normal]` 4 9 0\n".repeat(n)
            ));
            let parsed = backdrops(&l, &s);
            assert_eq!(parsed.records.len(), n.min(256) + 1);
            assert_eq!(parsed.records.last().unwrap().path, "sky.ani");
            assert_eq!(parsed.incomplete, n > 256);
        }
        let (l, s) = doc("[background animation] `far.ani` `[close]` `below` `unfinished.ani`");
        let parsed = backdrops(&l, &s);
        assert_eq!(parsed.records.len(), 1);
        assert!(parsed.incomplete);
    }

    #[test]
    fn long_nested_background_runs_keep_the_same_prefix_as_flat_lists() {
        let blocks = (0..70).map(|i| format!("[background animation]\n[ani info]\n[filename] `a{i}.ani`\n[layer] `[close]`\n[order] `below`\n[/ani info]\n[/background animation]\n")).collect::<String>();
        let (l, s) = doc(&blocks);
        let parsed = backdrops(&l, &s);
        assert!(parsed.incomplete);
        assert_eq!(parsed.records.len(), 64);
        assert_eq!(parsed.records[0].path, "a0.ani");
        assert_eq!(parsed.records[63].path, "a63.ani");
    }

    #[test]
    fn tile_geometry_ignores_nested_fields() {
        let (lines, sections) = doc(&format!(
            "[image] `base.img` 0\n[pass type] {}\n[other]\n[image] `unrelated.img` 2\n[img pos] 200\n[pass type] 1\n[/other]",
            "1 ".repeat(14)
        ));
        let tile = tile(&lines, &sections).unwrap();
        assert_eq!(tile.images, [("base.img".into(), 0)]);
        assert_eq!(tile.offset, None);
        assert_eq!(tile.base_height, Some(132));
    }

    #[test]
    fn legacy_and_structured_fields() {
        let (l, s) = doc("[extended tile] `Tile/一 1.til` `Tile/一 1.til`\n[/extended tile]");
        let Layer::Strip(cells) = parse("x.map", &l, &s[0], &s).unwrap() else {
            panic!()
        };
        assert_eq!(cells.len(), 2);
        let span = &cells[1].span;
        assert_eq!(&l[0][span.start.col..span.end.col], "`Tile/一 1.til`");
        let (l, s) =
            doc("[IMAGE] `Map/a.img` 0\n[IMAGE]\n`Map/a.img` 3\n[img pos] -80\n[pass type] 2 2");
        let t = tile(&l, &s).unwrap();
        assert_eq!(t.offset, Some(-80));
        assert_eq!(t.images[1].1, 3);
    }

    #[test]
    fn indexed_extension_preserves_grid_order_source_spans_and_unknown_ids() {
        let (lines, sections) = doc("[extended tile]\n[extended fullview]\n[TILE   FILES] 8\n\
             `Tile/b.til` 2 `Tile/a.til` [/tile files]\n\
             [tile map]\n 2 8 99 2 // 4\n[/tile map]\n[/extended tile]");
        let Layer::Strip(cells) = parse("x.map", &lines, &sections[0], &sections).unwrap() else {
            panic!()
        };
        assert_eq!(
            cells.iter().map(|cell| &cell.value).collect::<Vec<_>>(),
            [
                &MapTile::Path("Tile/a.til".into()),
                &MapTile::Path("Tile/b.til".into()),
                &MapTile::Unregistered(99),
                &MapTile::Path("Tile/a.til".into()),
            ]
        );
        for (cell, id) in cells.iter().zip(["2", "8", "99", "2"]) {
            let span = &cell.span;
            assert_eq!(span.start.line, 5);
            assert_eq!(&lines[5][span.start.col..span.end.col], id);
        }
        assert_ne!(cells[0].span, cells[3].span);
    }

    #[test]
    fn map_limits_count_cells_and_distinguish_invalid_syntax() {
        let path = "`Tile/a-long-name.til` ";
        for (count, valid) in [
            (300, true),
            (MAX_MAP_CELLS, true),
            (MAX_MAP_CELLS + 1, false),
        ] {
            let (lines, sections) = doc(&format!("[tile] {}", path.repeat(count)));
            match parse("x.map", &lines, &sections[0], &sections) {
                Ok(Layer::Strip(cells)) if valid => assert_eq!(cells.len(), count),
                Err(e) if !valid => assert!(e.contains("4096")),
                result => panic!("unexpected result for {count} cells: {result:?}"),
            }
        }
        for (body, message) in [
            ("[tile files] 0 `a.til`", "同时包含"),
            ("[tile files] 0 `a.til` 0 `b.til`\n[tile map] 0", "重复编号"),
            ("[tile files] 0 `a.til`\n[tile map] 1.5", "编号无效"),
        ] {
            let (lines, sections) = doc(&format!("[extended tile]\n{body}\n[/extended tile]"));
            let err = parse("x.map", &lines, &sections[0], &sections).unwrap_err();
            assert!(err.contains(message), "{err}");
        }
        let (lines, sections) = doc(&format!("[tile] {}", "1 0 ".repeat(257)));
        assert!(parse("x.bm", &lines, &sections[0], &sections).is_err());
    }
}

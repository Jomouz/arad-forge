// SPDX-License-Identifier: GPL-3.0-only
//! Only read referenced scripts from the same archive. Never hold its lock during NPK IO.

use super::{Grid, Item, ROW_HEIGHT, Scene, TILE_WIDTH, cache::Content};
use crate::core::archive::npk::normalize_img_path;
use crate::core::archive::{DecompileMode, Rendered, Source};
use crate::core::catalog::summary::section_symbol_value;
use crate::core::media::{ImagePackLibrary, ImgFrameMeta};
use crate::core::script::{
    paths::resolve_ref,
    structure::{Section, analyze},
    syntax::line_string_states,
    tile::{self, MapTile},
};
use cpui::Bitmap;
use std::collections::HashMap;
use std::sync::RwLock;

pub(super) struct Assets<'a> {
    pub source: Option<&'a RwLock<Source>>,
    pub packs: Option<&'a ImagePackLibrary>,
    pub active: &'a (dyn Fn() -> bool + Sync),
}

fn document(text: &str) -> (Vec<String>, Vec<Section>) {
    let lines: Vec<_> = text.lines().map(str::to_owned).collect();
    let sections = analyze(&lines, &line_string_states(&lines)).sections;
    (lines, sections)
}

#[derive(Clone)]
pub(super) struct Picture {
    pub image: Bitmap,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Assets<'_> {
    fn read(&self, base: &str, raw: &str) -> Option<String> {
        self.read_path(|s| resolve_ref(base, raw, |p| s.entry_size(p).is_some()))
    }

    fn read_path(&self, resolve: impl FnOnce(&Source) -> Option<String>) -> Option<String> {
        if !(self.active)() {
            return None;
        }
        let source = self.source?.read().ok()?;
        if !(self.active)() {
            return None;
        }
        let path = resolve(&source)?;
        if source.entry_size(&path)? > 128 * 1024 {
            return None;
        }
        match source.render(&path, DecompileMode::Structured, false) {
            Rendered::Script { text, .. } | Rendered::Text { text, .. }
                if text.len() <= 256 * 1024 =>
            {
                Some(text)
            }
            _ => None,
        }
    }

    fn board(&self, path: &str, cells: &[(i32, i32)]) -> Option<Scene> {
        let base = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let dir = base.strip_suffix("/map").unwrap_or(base);
        let list = format!("{dir}/bluemarbletile.lst");
        let index: HashMap<_, _> = self
            .read("", &list)
            .map(|text| tile::registry(&text))
            .unwrap_or_default();
        let mut kinds = HashMap::new();
        let mut items = Vec::with_capacity(cells.len());
        let endpoints = (cells.first().map(|c| c.0), cells.last().map(|c| c.0));
        for &(id, param) in cells {
            if !(self.active)() {
                return None;
            }
            let kind = kinds.entry(id).or_insert_with(|| {
                let raw = index.get(&id)?;
                let text = self.read(&list, raw)?;
                let (lines, sections) = document(&text);
                let field = sections.iter().find(|s| s.norm == "type")?;
                Some(section_symbol_value(field, &lines)?.to_ascii_lowercase())
            });
            let name = kind.as_deref().unwrap_or("未知");
            let (label, color) = symbol(name);
            let mut item = Item::new(format!("{label} · {name} · ID {id} · 参数 {param}"));
            item.missing = kind.is_none();
            item.label = if item.missing {
                id.to_string()
            } else {
                label.into()
            };
            item.color = color;
            items.push(item);
        }
        let coords = self
            .read(&list, "bluemarble.blu")
            .and_then(|text| {
                let (lines, sections) = document(&text);
                let section = sections.iter().find(|s| s.norm == "tile pos")?;
                let pos = tile::pairs(&lines, section)?;
                (pos.len() == items.len()
                    && pos
                        .iter()
                        .all(|p| (0..=725).contains(&p.value.0) && (0..=539).contains(&p.value.1)))
                .then_some(pos)
            })
            .and_then(|mut coords| {
                // The stock board stores END first. Never guess the script's direction
                // when a registry entry is missing or the endpoints were edited.
                let stock = coords.len() == 32
                    && coords[0].value == (212, 135)
                    && coords[31].value == (241, 500);
                if stock {
                    let kind = |id| kinds.get(&id).and_then(Option::as_deref);
                    match (endpoints.0.and_then(kind), endpoints.1.and_then(kind)) {
                        (Some("start"), Some("end")) => coords.reverse(),
                        (Some("end"), Some("start")) => (),
                        _ => return None,
                    }
                }
                Some((coords, stock))
            });
        let positioned = coords.is_some();
        let mut background = None;
        if let Some((coords, stock)) = coords {
            for (item, p) in items.iter_mut().zip(coords) {
                item.xy = p.value;
            }
            if stock
                && (self.active)()
                && let Some(packs) = self.packs
                && let Ok(frame) = packs.decode_img_frame_exact(
                    "map/event/bluemarble/board.img",
                    0,
                    Some(self.active),
                )
                && (frame.width, frame.height) == (800, 600)
            {
                background = Bitmap::from_rgba(800, 600, frame.rgba);
            }
        } else {
            for (i, item) in items.iter_mut().enumerate() {
                item.xy = ((i % 8) as i32 * 96 + 26, (i / 8) as i32 * 78 + 8);
            }
        }
        let height = if positioned {
            600
        } else {
            items.len().div_ceil(8) * 78
        };
        Some(
            Scene {
                items,
                background,
                width: 800,
                height,
                info: String::new(),
                board: true,
                grid: None,
                base_height: 0,
                screen_origin: (0, 0),
            }
            .with_info(if !positioned {
                "顺序示意"
            } else {
                "坐标示意"
            }),
        )
    }

    pub(super) fn load(&self, path: &str, content: &Content) -> Option<Scene> {
        match content {
            Content::Board(cells) => self.board(path, cells),
            Content::Map {
                cells,
                grid,
                base_cells,
            } => self.map(path, cells, *grid, base_cells),
        }
    }

    pub(super) fn picture(
        &self,
        img: &str,
        frame: usize,
        pose: Option<&crate::core::media::AniFrame>,
        budget: &mut usize,
    ) -> Result<Picture, FrameError> {
        if *budget == 0 {
            return Err(FrameError::Limit);
        }
        self.picture_with_meta(img, frame, pose, budget, |_| {})
    }

    fn picture_with_meta(
        &self,
        img: &str,
        frame: usize,
        pose: Option<&crate::core::media::AniFrame>,
        budget: &mut usize,
        layout: impl FnOnce(&ImgFrameMeta),
    ) -> Result<Picture, FrameError> {
        let mut a = self
            .packs
            .ok_or(FrameError::Missing)?
            .decode_tight_if(img, frame, self.active, |meta| {
                if !bounded_frame(meta) {
                    return false;
                }
                layout(meta);
                meta.width as usize * meta.height as usize <= *budget
            })
            .map_err(|_| FrameError::Missing)?
            .ok_or(FrameError::Limit)?;
        let (w, h) = (a.width, a.height);
        *budget -= w as usize * h as usize;
        if let Some(f) = pose
            && (f.additive || f.rgba != [255; 4])
        {
            for (i, pixel) in a.rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                if i % 16384 == 0 && !(self.active)() {
                    return Err(FrameError::Limit);
                }
                for (value, factor) in pixel.iter_mut().zip(f.rgba) {
                    *value = (u16::from(*value) * u16::from(factor) / 255) as u8;
                }
                if f.additive {
                    // Approximate additive blending on the source-over UI surface:
                    // preserve emitted RGB on black without painting an opaque box.
                    let peak = u16::from(pixel[0].max(pixel[1]).max(pixel[2]));
                    pixel[3] = (u16::from(pixel[3]) * peak / 255) as u8;
                    for value in &mut pixel[..3] {
                        *value = (u16::from(*value) * 255 / peak.max(1)) as u8;
                    }
                }
            }
        }
        let image = Bitmap::from_rgba(w, h, a.rgba).ok_or(FrameError::Missing)?;
        Ok(Picture {
            image,
            x: a.key_x,
            y: a.key_y,
            w,
            h,
        })
    }

    fn read_tile(&self, path: &str, cell: &str) -> Option<(tile::Tile, bool)> {
        let mut candidate = false;
        let text = self.read_path(|source| {
            let (resolved, fallback) =
                tile::resolve_tile(path, cell, |p| source.entry_size(p).is_some())?;
            candidate = fallback;
            Some(resolved)
        })?;
        let (lines, sections) = document(&text);
        Some((tile::tile(&lines, &sections)?, candidate))
    }

    fn map(
        &self,
        path: &str,
        cells: &[MapTile],
        grid: Option<Grid>,
        base_cells: &[MapTile],
    ) -> Option<Scene> {
        let mut tiles = HashMap::new();
        let mut pictures = HashMap::new();
        let mut budget = 16_000_000usize;
        let mut items = Vec::with_capacity(cells.len());
        let columns = grid.map_or(cells.len(), |g| g.columns);
        let first = base_cells.first().or_else(|| cells.first());
        let mut base_height = 480;
        if let Some(MapTile::Path(first)) = first {
            let spec = self.read_tile(path, first);
            base_height = spec
                .as_ref()
                .and_then(|(tile, _)| tile.base_height)
                .unwrap_or(base_height);
            tiles.insert(first, spec);
        }
        let combined = grid.is_some_and(|g| g.combined);
        let mut bounds = MapBounds::new(columns, grid, base_height);
        if cells.is_empty() {
            // Old town gates have an explicit empty tile list and use only ANI.
            // Give their static camera a viewport for the background and objects.
            bounds.right = 640;
        }
        for (i, cell) in cells.iter().enumerate() {
            if !(self.active)() {
                return None;
            }
            let row = i / columns;
            let y = if combined && row > 0 {
                base_height + (row - 1) * ROW_HEIGHT
            } else {
                row * ROW_HEIGHT
            };
            let xy = (((i % columns) * TILE_WIDTH) as i32, y as i32);
            let cell = match cell {
                MapTile::Path(cell) => cell,
                MapTile::Unregistered(id) => {
                    let mut item = Item::new(format!("编号 {id} 未在 [tile files] 定义"));
                    item.xy = xy;
                    item.missing = true;
                    items.push(item);
                    continue;
                }
            };
            let mut item = Item::new(cell.clone());
            item.xy = xy;
            let spec = tiles
                .entry(cell)
                .or_insert_with(|| self.read_tile(path, cell));
            if let Some((spec, candidate)) = spec {
                if *candidate {
                    item.candidate = true;
                    item.detail.push_str(" · 上级目录候选");
                }
                for (img, frame) in &spec.images {
                    if img.is_empty() {
                        item.detail.push_str(" · 空白");
                        continue;
                    }
                    item.detail.push_str(&format!(" · {img} #{frame}"));
                    if !(self.active)() {
                        return None;
                    }
                    let Some(key) = normalize_img_path(img) else {
                        item.missing = true;
                        continue;
                    };
                    let (geometry, picture) = pictures.entry((key, *frame)).or_insert_with(|| {
                        let mut geometry = None;
                        let picture =
                            self.picture_with_meta(img, *frame, None, &mut budget, |meta| {
                                geometry = Some(FrameGeometry::from(meta));
                            });
                        (geometry, picture)
                    });
                    // Layout must be the same with a valid bitmap, a broken payload, or a
                    // frame outside the pixel budget. The hidden base uses these same fields.
                    let mut offset_y = 0;
                    if let Some(mut geometry) = *geometry {
                        if grid.is_none() || (combined && row == 0) {
                            let (y, inferred) = geometry.base_y(spec, base_height);
                            offset_y = y - geometry.y;
                            geometry.y = y;
                            if inferred {
                                item.detail.push_str(" · 按图像底边对齐（推定偏移 80）");
                            }
                        }
                        bounds.include(item.xy, geometry);
                    }
                    match picture {
                        Ok(pic) => {
                            let mut pic = pic.clone();
                            pic.y += offset_y;
                            item.pictures.push(pic);
                        }
                        Err(FrameError::Missing) => item.missing = true,
                        Err(FrameError::Limit) => {
                            item.limited = true;
                            item.detail.push_str(" · 超出预览限制");
                        }
                    }
                }
            } else {
                item.missing = true;
                item.detail.push_str(" · 无法读取图块");
            }
            items.push(item);
        }
        let (width, height) = bounds.fit(&mut items);
        let mut screen_origin = (0, 0);
        if !base_cells.is_empty() {
            // The extension is a crop of the composite for screen-relative artwork.
            // Use header geometry for the hidden row; do not decode its pixels.
            let mut frames = HashMap::new();
            let (mut base_left, mut base_top) = (0, 0);
            if let Some(packs) = self.packs {
                for (column, cell) in base_cells.iter().enumerate() {
                    if !(self.active)() {
                        return None;
                    }
                    let MapTile::Path(cell) = cell else { continue };
                    let Some((spec, _)) = tiles
                        .entry(cell)
                        .or_insert_with(|| self.read_tile(path, cell))
                    else {
                        continue;
                    };
                    for (img, index) in &spec.images {
                        let Some(key) = normalize_img_path(img) else {
                            continue;
                        };
                        let Some(geometry) =
                            frames.entry((key, *index)).or_insert_with_key(|key| {
                                if let Some((geometry, _)) = pictures.get(key) {
                                    return *geometry;
                                }
                                packs
                                    .tight_frame_meta(img, *index, self.active)
                                    .ok()
                                    .filter(bounded_frame)
                                    .as_ref()
                                    .map(FrameGeometry::from)
                            })
                        else {
                            continue;
                        };
                        let (y, _) = geometry.base_y(spec, base_height);
                        base_left = base_left.min(column as i32 * TILE_WIDTH as i32 + geometry.x);
                        base_top = base_top.min(y);
                    }
                }
            }
            let (x, y) = items[0].xy;
            let y = y - base_height as i32;
            screen_origin = (x + base_left.min(-x), y + base_top.min(-y));
        }
        Some(
            Scene {
                width,
                height,
                items,
                background: None,
                info: String::new(),
                board: false,
                grid,
                base_height,
                screen_origin,
            }
            .with_info(if self.packs.is_some() {
                "NPK"
            } else {
                "未挂载 NPK"
            }),
        )
    }
}

fn bounded_frame(meta: &ImgFrameMeta) -> bool {
    (1..=4096).contains(&meta.width)
        && (1..=4096).contains(&meta.height)
        && meta.key_x.unsigned_abs() <= 4096
        && meta.key_y.unsigned_abs() <= 4096
}

#[derive(Clone, Copy)]
struct FrameGeometry {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl From<&ImgFrameMeta> for FrameGeometry {
    fn from(meta: &ImgFrameMeta) -> Self {
        Self {
            x: meta.key_x,
            y: meta.key_y,
            w: meta.width,
            h: meta.height,
        }
    }
}

impl FrameGeometry {
    fn base_y(self, spec: &tile::Tile, height: usize) -> (i32, bool) {
        if let Some(offset) = spec.offset {
            return (self.y - offset, false);
        }
        // Older TILs can reference replacement art that is taller than their logical base.
        let inferred = height == 480
            && spec.base_height == Some(480)
            && spec.images.len() == 1
            && self.x == 0
            && self.w == TILE_WIDTH as i32
            && self.y >= 0
            && self.y + self.h == 560;
        (if inferred { self.y - 80 } else { self.y }, inferred)
    }
}

pub(super) enum FrameError {
    Missing,
    Limit,
}

struct MapBounds {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl MapBounds {
    fn new(columns: usize, grid: Option<Grid>, base_height: usize) -> Self {
        Self {
            left: 0,
            top: 0,
            right: (TILE_WIDTH * columns) as i32,
            bottom: grid.map_or(base_height, |g| {
                if g.combined {
                    base_height + (g.rows - 1) * ROW_HEIGHT
                } else {
                    g.rows * ROW_HEIGHT
                }
            }) as i32,
        }
    }

    fn include(&mut self, (x, y): (i32, i32), frame: FrameGeometry) {
        let x = x + frame.x;
        let y = y + frame.y;
        self.left = self.left.min(x);
        self.right = self.right.max(x + frame.w);
        self.top = self.top.min(y);
        self.bottom = self.bottom.max(y + frame.h);
    }

    fn fit(&self, items: &mut [Item]) -> (usize, usize) {
        for item in items {
            item.xy.0 -= self.left;
            item.xy.1 -= self.top;
        }
        (
            (self.right - self.left) as usize,
            (self.bottom - self.top) as usize,
        )
    }
}

impl Scene {
    fn with_info(mut self, fallback: &str) -> Self {
        let count = self.items.iter().filter(|c| c.missing).count();
        let limited = self.items.iter().filter(|c| c.limited).count();
        let candidates = self.items.iter().filter(|c| c.candidate).count();
        let source = if self.background.is_some() {
            "NPK"
        } else if !self.board
            && count == 0
            && limited == 0
            && self.items.iter().all(|c| c.pictures.is_empty())
        {
            "透明层"
        } else {
            fallback
        };
        let mut info = if let Some(grid) = self.grid {
            let mut size = if grid.combined && grid.rows == 1 {
                format!("{} 列 · 仅基础层，扩展不足一行", grid.columns)
            } else if grid.combined {
                format!("{} 列 · 基础 + {} 行", grid.columns, grid.rows - 1)
            } else {
                format!("{} 列 × {} 行", grid.columns, grid.rows)
            };
            if grid.remainder != 0 {
                size.push_str(&format!(" · 末行不足，忽略 {} 格", grid.remainder));
            }
            format!("{size} · {source}")
        } else if self.items.is_empty() {
            "基础层无图块".to_owned()
        } else {
            format!("{} 格 · {source}", self.items.len())
        };
        for (n, label) in [
            (candidates, "上级目录候选"),
            (count, "缺资源"),
            (limited, "超出预览限制"),
        ] {
            if n != 0 {
                info.push_str(&format!(" · {n} 格{label}"));
            }
        }
        self.info = info;
        self
    }
}

fn symbol(kind: &str) -> (&'static str, u32) {
    match kind {
        "start" => ("起", 0x006553),
        "end" => ("终", 0xa92e35),
        "move" => ("移", 0x14619b),
        "jump" => ("跳", 0x3452a0),
        "rope" => ("绳", 0x84313a),
        "kick" => ("踢", 0x84313a),
        "gold goblin" => ("宝", 0x8b4803),
        "gold" => ("金", 0x8b4803),
        "boss unique" => ("领", 0x802863),
        "unique item" => ("稀", 0x802863),
        "item" => ("物", 0x60498c),
        "exp" => ("经", 0x24634a),
        "drop" => ("掉", 0x24634a),
        _ => ("?", 0x485465),
    }
}

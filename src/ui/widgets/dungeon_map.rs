// SPDX-License-Identifier: GPL-3.0-only
//! Dungeon layout preview shared by the editor hover and the outline pane.

use std::sync::{Arc, OnceLock, Weak};

use cpui::{Bitmap, Color, Font, IconName, Painter, Rect, Style, Ui};

use super::CodeEditor;
use crate::core::archive::npk::normalize_img_path;
use crate::core::media::ImagePackLibrary;
use crate::core::script::dungeon::{Grid, Kind, Room};
use crate::ui::theme::EditorPalette;

/// Only standard ACT atlases are recognized. Load a representative lit variant
/// of each nonzero mask off the UI thread; a missing or custom atlas stays
/// schematic. Remounting a pack drops the previous results, even mid-load.
#[derive(Default)]
pub(crate) struct MapTiles {
    packs: Weak<ImagePackLibrary>,
    path: Option<Arc<str>>,
    images: Arc<OnceLock<Option<Vec<Bitmap>>>>,
}

impl MapTiles {
    fn get(
        &mut self,
        ui: &mut Ui<'_>,
        packs: Option<&Arc<ImagePackLibrary>>,
        grid: &Grid,
    ) -> Option<&[Bitmap]> {
        if grid.kind != Kind::Dungeon {
            return None;
        }
        let packs = packs?;
        let path = grid.image.as_ref()?;
        if self.path.as_ref() != Some(path) || self.packs.as_ptr() != Arc::as_ptr(packs) {
            self.packs = Arc::downgrade(packs);
            self.path = Some(path.clone());
            self.images = Arc::default();
            let result = Arc::downgrade(&self.images);
            let library = self.packs.clone();
            let path = path.clone();
            rayon::spawn(move || {
                if let (Some(slot), Some(packs)) = (result.upgrade(), library.upgrade()) {
                    let _ = slot.set(load_tiles(&packs, &path));
                }
            });
        }
        if let Some(images) = self.images.get() {
            images.as_deref()
        } else {
            ui.request_repaint_after(std::time::Duration::from_millis(50));
            None
        }
    }
}

fn load_tiles(packs: &ImagePackLibrary, path: &str) -> Option<Vec<Bitmap>> {
    let path = normalize_img_path(path)?;
    let name = path.strip_prefix("sprite/map/minimap/")?;
    if !matches!(name, "act1.img" | "act2.img" | "act3.img" | "act6.img") {
        return None;
    }
    (0..15)
        .map(|i| {
            let frame = packs
                .decode_img_frame_exact_with_metadata(&path, i * 8 + 4)
                .ok()?;
            let image = frame.image;
            if frame.total_frames != 122 || (image.width, image.height) != (18, 18) {
                return None;
            }
            Bitmap::from_rgba(image.width, image.height, image.rgba)
        })
        .collect()
}

pub(crate) fn height(grid: &Grid, width: f32, limit: f32) -> f32 {
    let pitch = if grid.kind == Kind::Dungeon {
        32.0
    } else {
        64.0
    };
    ((width / grid.width as f32).min(pitch) * grid.height as f32).min(limit)
}

fn cell(grid: &Grid, area: Rect, i: usize) -> Rect {
    let pitch = (area.w / grid.width as f32).min(area.h / grid.height as f32);
    let x = area.x + (area.w - grid.width as f32 * pitch) * 0.5 + (i % grid.width) as f32 * pitch;
    let y = area.y + (area.h - grid.height as f32 * pitch) * 0.5 + (i / grid.width) as f32 * pitch;
    Rect::new(x, y, pitch, pitch)
}

pub(crate) fn paint(
    p: &mut Painter<'_>,
    grid: &Grid,
    area: Rect,
    pal: EditorPalette,
    textured: bool,
    focus: Option<usize>,
) {
    for (i, room) in grid.rooms.iter().enumerate() {
        let r = cell(grid, area, i);
        let pitch = r.w;
        let label = grid.kind != Kind::Dungeon && pitch >= 48.0;
        let side = if grid.kind == Kind::Dungeon {
            pitch
        } else {
            pitch * 0.56
        };
        let (cx, cy) = (
            r.x + pitch * 0.5,
            r.y + if label { side * 0.5 } else { pitch * 0.5 },
        );
        let centered = |s: f32| Rect::new(cx - s * 0.5, cy - s * 0.5, s, s);
        if focus == Some(i) {
            p.rounded(centered(side), 3.0, pal.accent.alpha(0.28));
        }
        if room.mask == 0
            && grid.kind == Kind::Dungeon
            && !room.start
            && !room.boss
            && room.maps.is_empty()
            && room.boss_maps.is_empty()
        {
            p.rounded(centered(side * 0.13), 1.5, pal.border);
            continue;
        }
        if !textured || room.mask == 0 {
            p.rounded(
                centered(side * 0.79),
                side * 0.15,
                pal.surface.mix(pal.accent, 0.14),
            );
            let weight = side * 0.14;
            for (bit, dx, dy) in [(1, 1., 0.), (2, 0., -1.), (4, -1., 0.), (8, 0., 1.)] {
                if room.mask & bit != 0 {
                    p.line(
                        (cx, cy),
                        (cx + dx * side * 0.5, cy + dy * side * 0.5),
                        weight,
                        pal.accent,
                    );
                }
            }
            p.rounded(centered(side * 0.27), side * 0.08, pal.accent);
        }
        if label {
            let font = Font::ui(11.0);
            let mut text = format!("{} {}", room.code(), room.directions());
            if p.measure(font, &text) > pitch - 4.0 {
                text = room.code().to_owned();
            }
            let w = p.measure(font, &text);
            p.text(font, (cx - w * 0.5, r.y + side + 4.), text, pal.fg);
        }
        if room.start || room.boss {
            let (name, color) = match (room.start, room.boss) {
                (true, true) => ("SB", 0x7043b5),
                (true, false) => ("S", 0x006254),
                _ => ("B", 0xae2542),
            };
            let d = (side * 0.7).min(21.0);
            p.rounded(centered(d + 1.0), d * 0.35, Color::hex(0xffffff));
            p.rounded(centered(d), d * 0.35, Color::hex(color));
            if d >= 10. {
                let size = d * if name == "SB" { 0.54 } else { 0.7 };
                let font = Font::mono(size).bold();
                let w = p.measure(font, name);
                p.text(
                    font,
                    (cx - w * 0.5, cy - size * 0.59),
                    name,
                    Color::hex(0xffffff),
                );
            }
        }
    }
}

impl MapTiles {
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui<'_>,
        editor: &mut CodeEditor,
        packs: Option<&Arc<ImagePackLibrary>>,
        pal: EditorPalette,
    ) {
        let layouts = editor.dungeon_layouts();
        if layouts.is_empty() {
            return;
        }
        let caret = editor.caret();
        let index = layouts
            .partition_point(|l| l.first_line <= caret.line)
            .saturating_sub(1);
        let layout = &layouts[index];
        let mut jump = None;
        let grid = layout.grid.as_ref();
        let title = match grid {
            Ok(g) if g.kind == Kind::Dungeon => format!("副本小地图  {} × {}", g.width, g.height),
            Ok(g) if g.kind == Kind::Entrances => "房间形状 / 可用入口".to_owned(),
            Ok(_) => "房间方向码（未指定尺寸）".to_owned(),
            Err(_) => "房间连接码".to_owned(),
        };
        ui.row().w_fill().gap(3).items_center().children(|ui| {
            ui.text(&title).text_sm().font_medium().truncate().w_fill();
            if layouts.len() > 1 {
                let arrow = |ui: &mut Ui<'_>, label: &str, icon| {
                    ui.button(label)
                        .small()
                        .ghost()
                        .icon(icon)
                        .icon_only()
                        .tooltip(label)
                        .clicked()
                };
                if arrow(ui, "上一布局", IconName::ChevronLeft) {
                    jump = Some(layouts[(index + layouts.len() - 1) % layouts.len()].greed_line);
                }
                ui.text(format_args!("{}/{}", index + 1, layouts.len()))
                    .text_sm();
                if arrow(ui, "下一布局", IconName::ChevronRight) {
                    jump = Some(layouts[(index + 1) % layouts.len()].greed_line);
                }
            }
        });
        let grid = match grid {
            Ok(g) => g,
            Err(reason) => {
                ui.text(reason).text_sm().muted().truncate().tooltip(reason);
                if let Some(line) = jump {
                    editor.goto_line(line);
                    ui.request_repaint();
                }
                return;
            }
        };
        let width = ui.available_width().max(1.0);
        let h = height(grid, width, (ui.window_size().1 * 0.23).min(180.0));
        let area = Rect::new(0., 0., width, h);
        let tiles = self.get(ui, packs, grid);
        let mut focused = grid.rooms.iter().position(|room| {
            room.pos.line == caret.line && (room.pos.col..room.end().col).contains(&caret.col)
        });
        let mut chosen = None;
        ui.column().w(width).h(h).children(|ui| {
            if let Some(images) = tiles {
                for (i, room) in grid
                    .rooms
                    .iter()
                    .enumerate()
                    .filter(|(_, room)| room.mask != 0)
                {
                    let r = cell(grid, area, i);
                    ui.container(Style::column().absolute().left(r.x).top(r.y).size(r.w, r.h))
                        .children(|ui| {
                            ui.image(&images[room.mask as usize - 1])
                                .size(r.w, r.h)
                                .alt("小地图图块");
                        });
                }
            }
            let pointer = ui.input().pointer;
            let canvas = ui
                .canvas(width, h)
                .aria_label("房间连接预览")
                .track_pointer();
            canvas.paint(|p| {
                let resp = p.response();
                let r = resp.rect();
                if resp.hovered()
                    && let Some((x, y)) = pointer
                {
                    focused = (0..grid.rooms.len())
                        .find(|&i| cell(grid, area, i).contains(x - r.x, y - r.y));
                    if resp.clicked() {
                        chosen = focused.map(|i| &grid.rooms[i]);
                    }
                }
                paint(p, grid, area, pal, tiles.is_some(), focused);
            });
        });
        let detail = if let Some(i) = focused {
            room_detail(grid, i, &grid.rooms[i])
        } else if grid.kind == Kind::Dungeon {
            let source = if tiles.is_some() { "NPK" } else { "示意图" };
            format!("S 起点 · B 领主（候选）· {source} · 点击定位")
        } else if grid.kind == Kind::Entrances {
            "左：房间形状 · 右：可用入口 · 点击定位".into()
        } else {
            "点击图块定位到对应的房间码".into()
        };
        ui.text(&detail)
            .text_sm()
            .muted()
            .truncate()
            .tooltip(&detail);
        if let Some(line) = jump {
            editor.goto_line(line);
            ui.request_repaint();
        } else if let Some(room) = chosen {
            // Keep the caret on the chosen cell, not on its neighbour.
            editor.select_range(room.end(), room.pos);
            ui.request_repaint();
        }
    }
}

fn room_detail(grid: &Grid, i: usize, room: &Room) -> String {
    let mut detail = if grid.kind == Kind::Dungeon {
        format!(
            "({}, {})  {} · {}",
            i % grid.width,
            i / grid.width,
            room.code(),
            room.directions()
        )
    } else if grid.kind == Kind::Entrances {
        let role = if i.is_multiple_of(2) {
            "房间形状"
        } else {
            "可用入口"
        };
        format!(
            "第 {} 组 · {role} · {} · {}",
            i / 2 + 1,
            room.code(),
            room.directions()
        )
    } else {
        format!("{} · {}", room.code(), room.directions())
    };
    if room.start {
        detail.push_str(" · 起点");
    }
    if room.boss {
        detail.push_str(" · 领主");
    }
    for (label, ids) in [("地图", &room.maps), ("领主地图", &room.boss_maps)] {
        if !ids.is_empty() {
            let shown = &ids[..ids.len().min(12)];
            detail.push_str(&format!(" · {label} {shown:?}"));
            if shown.len() < ids.len() {
                detail.push_str(&format!("…共 {} 个", ids.len()));
            }
        }
    }
    detail
}

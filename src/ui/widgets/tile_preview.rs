// SPDX-License-Identifier: GPL-3.0-only
//! Collapsible tile layer in the active text pane, independent of the outline.
mod actors;
mod backdrop;
mod cache;
mod load;
mod pose;

use super::CodeEditor;
use crate::core::script::buffer::Pos;
use crate::service::WorkspaceSession;
use crate::ui::theme::EditorPalette;
use cache::{Cache, RegistryCache};
use cpui::{Bitmap, Color, Font, IconName, Rect, Style, Ui};
use load::Picture;
use std::{ops::Range, time::Duration};

const TILE_WIDTH: usize = 224;
const ROW_HEIGHT: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Grid {
    columns: usize,
    rows: usize,
    remainder: usize,
    combined: bool,
}

impl Grid {
    // The script is row-major, but the client draws each column top to bottom.
    fn paint_index(self, index: usize) -> usize {
        (index % self.rows) * self.columns + index / self.rows
    }
}

struct Item {
    detail: String,
    label: String,
    color: u32,
    missing: bool,
    limited: bool,
    candidate: bool,
    xy: (i32, i32),
    pictures: Vec<Picture>,
}

impl Item {
    fn new(detail: String) -> Self {
        Self {
            detail,
            label: String::new(),
            color: 0,
            missing: false,
            limited: false,
            candidate: false,
            xy: (0, 0),
            pictures: Vec::new(),
        }
    }
}

struct Scene {
    items: Vec<Item>,
    background: Option<Bitmap>,
    width: usize,
    height: usize,
    board: bool,
    grid: Option<Grid>,
    base_height: usize,
    screen_origin: (i32, i32),
    info: String,
}

#[derive(Default)]
pub(crate) struct TilePreview {
    collapsed: bool,
    separate: Option<String>,
    visible: actors::Visibility,
    cache: Option<Cache>,
    registry: RegistryCache,
}

impl TilePreview {
    pub(crate) fn clear(&mut self, session: &WorkspaceSession) {
        self.cache = None;
        self.separate = None;
        self.registry.retain_source(session.source.as_ref());
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut Ui<'_>,
        ed: &mut CodeEditor,
        session: &WorkspaceSession,
        pal: EditorPalette,
    ) {
        let path = session.selected_path.as_deref().unwrap_or_default();
        self.registry.retain_source(session.source.as_ref());
        let board = path.ends_with(".bm");
        if !board && !path.ends_with(".map") {
            self.cache = None;
            return;
        }
        let find = |name: &str| {
            ed.outline()
                .iter()
                .rfind(|s| s.depth == 0 && s.norm == name)
        };
        let base = find("tile");
        let extra = if board { None } else { find("extended tile") };
        if self.separate.as_deref() != Some(path) {
            self.separate = None;
        }
        let combined = self.separate.is_none() && base.is_some() && extra.is_some();
        let caret = ed.caret();
        // Clicking an actor in the extended strip moves the caret outside [extended tile].
        let extended = extra.is_some_and(|s| {
            combined
                || base.is_none()
                || (s.line..=s.end_line).contains(&caret.line)
                || self
                    .cache
                    .as_ref()
                    .is_some_and(|c| c.extended(path) && c.actors.contains(caret))
        });
        let Some(section) = (if extended { extra } else { base }) else {
            self.cache = None;
            return;
        };
        let mut jump = None;
        let mut ready = false;
        ui.row()
            .items_center()
            .w_fill()
            .flex_wrap()
            .gap(6)
            .children(|ui| {
                let title = if board {
                    "棋盘路线"
                } else {
                    "图块图层"
                };
                let icon = if self.collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                };
                if ui.button(title).small().ghost().icon(icon).clicked() {
                    self.collapsed = !self.collapsed;
                    ui.request_repaint();
                }
                if !self.collapsed
                    && let (Some(base), Some(extra)) = (base, extra)
                {
                    let current = if combined {
                        0
                    } else if extended {
                        2
                    } else {
                        1
                    };
                    let mut mode = current;
                    ui.segmented(&mut mode).small().children(|g| {
                        g.item(0, "合成");
                        g.item(1, "基础");
                        g.item(2, "扩展");
                    });
                    if mode != current {
                        self.separate = (mode != 0).then(|| path.to_owned());
                        jump = match mode {
                            1 => Some(base.line),
                            2 => Some(extra.line),
                            _ => None,
                        };
                        ui.request_repaint();
                    }
                }
                if self.collapsed {
                    self.cache = None;
                    return;
                }
                if jump.is_some() {
                    return;
                }
                self.refresh(session, path, ed, section, base, combined);
                if let Some(cache) = &self.cache
                    && let Some(scene) = cache.scene.get()
                {
                    ready = true;
                    let mut info = scene.info.clone();
                    cache.actors.controls(ui, &mut self.visible, &mut info);
                    if !cache.scenery.strips(&mut info, ui).is_empty() {
                        ui.checkbox(&mut self.visible.scenery, "背景贴图")
                            .tooltip("按背景 ANI 的静态姿态预览，不模拟镜头滚动");
                    }
                    if !scene.board {
                        ui.checkbox(&mut self.visible.gray, "灰色背景");
                    }
                    ui.text(&info)
                        .text_sm()
                        .muted()
                        .truncate()
                        .w_fill()
                        .tooltip(&info);
                }
            });
        if let Some(line) = jump {
            ed.goto_line(line);
            ui.request_repaint();
            return;
        }
        let Some(cache) = &self.cache else { return };
        // A worker may finish between the toolbar and canvas. Present both together.
        match (&cache.spans, cache.scene.get().filter(|_| ready)) {
            (Err(e), _) => {
                ui.text(*e).text_sm().text_color(pal.warn).truncate();
            }
            (Ok(_), None) => {
                ui.text("正在读取图层…").text_sm().muted();
                ui.request_repaint_after(Duration::from_millis(40));
            }
            (Ok(spans), Some(scene)) => scene.paint(ui, ed, pal, spans, cache, &self.visible),
        }
    }
}

fn image(ui: &mut Ui<'_>, bitmap: &Bitmap, r: Rect, label: &str) {
    ui.container(Style::column().absolute().left(r.x).top(r.y).size(r.w, r.h))
        .children(|ui| {
            ui.image(bitmap).size(r.w, r.h).alt(label);
        });
}

impl Scene {
    fn paint(
        &self,
        ui: &mut Ui<'_>,
        ed: &mut CodeEditor,
        pal: EditorPalette,
        spans: &[Range<Pos>],
        cache: &Cache,
        visible: &actors::Visibility,
    ) {
        let width = ui.available_width().max(1.);
        let combined = self.grid.is_some_and(|g| g.combined);
        let limit = if self.board {
            0.36
        } else if combined {
            0.43
        } else {
            0.26
        };
        let scale = (width / self.width as f32)
            .min(ui.window_size().1 * limit / self.height as f32)
            .min(1.);
        let h = self.height as f32 * scale;
        let w = self.width as f32 * scale;
        let sprites = cache.actors.layout(self, scale, visible);
        let scenery = cache
            .scenery
            .layout()
            .map_or(&[][..], |l| l.strips.as_slice());
        let layers = if visible.scenery { scenery } else { &[] };
        let background_split = layers.partition_point(backdrop::Strip::behind);
        let split = sprites.partition_point(|a| a.behind());
        let mut actor = sprites.iter().position(|a| a.selected(ed.caret()));
        let rect = |item: &Item| {
            let x = item.xy.0 as f32 * scale;
            if self.board {
                Rect::new(x, item.xy.1 as f32 * scale, 75. * scale, 61. * scale)
            } else if self.grid.is_some() {
                let base = combined && item.xy.1 == self.items[0].xy.1;
                Rect::new(
                    x,
                    if base { 0. } else { item.xy.1 as f32 * scale },
                    TILE_WIDTH as f32 * scale,
                    if base {
                        (self.base_height as f32 + item.xy.1 as f32) * scale
                    } else {
                        ROW_HEIGHT as f32 * scale
                    },
                )
            } else {
                Rect::new(x, 0., TILE_WIDTH as f32 * scale, h)
            }
        };
        let mut focus = spans.iter().position(|span| span.contains(&ed.caret()));
        let mut clicked = false;
        ui.row().w_fill().justify_center().children(|ui| {
            let mut canvas = ui.column().w(w).h(h).overflow_hidden();
            if !self.board && visible.gray {
                canvas = canvas.bg(crate::ui::views::media::gray_matte());
            }
            canvas.children(|ui| {
                if let Some(bg) = &self.background {
                    image(ui, bg, Rect::new(0., 0., w, h), "图层贴图");
                }
                self.paint_layers(
                    ui,
                    &sprites[..split],
                    &layers[..background_split],
                    true,
                    scale,
                );
                for index in 0..self.items.len() {
                    let item = &self.items[self.grid.map_or(index, |g| g.paint_index(index))];
                    for pic in &item.pictures {
                        let x = (item.xy.0 + pic.x) as f32 * scale;
                        let y = (item.xy.1 + pic.y) as f32 * scale;
                        let right = (item.xy.0 + pic.x + pic.w as i32) as f32 * scale;
                        let bottom = (item.xy.1 + pic.y + pic.h as i32) as f32 * scale;
                        image(
                            ui,
                            &pic.image,
                            Rect::new(
                                x.round(),
                                y.round(),
                                (right.round() - x.round()).max(1.),
                                (bottom.round() - y.round()).max(1.),
                            ),
                            "图层贴图",
                        );
                    }
                }
                self.paint_layers(
                    ui,
                    &sprites[split..],
                    &layers[background_split..],
                    false,
                    scale,
                );
                let pointer = ui.input().pointer;
                let canvas = ui.canvas(w, h).aria_label("图块定位").track_pointer();
                canvas.paint(|p| {
                    let resp = p.response();
                    let area = resp.rect();
                    if resp.hovered()
                        && let Some((x, y)) = pointer
                    {
                        let (x, y) = (x - area.x, y - area.y);
                        actor = sprites.iter().rposition(|a| a.hit(x, y));
                        focus = self.items.iter().position(|c| rect(c).contains(x, y));
                        clicked = resp.clicked();
                    }
                    if self.board && self.background.is_none() {
                        let center = |r: Rect| (r.x + r.w * 0.5, r.y + r.h * 0.5);
                        for pair in self.items.windows(2) {
                            p.line(
                                center(rect(&pair[0])),
                                center(rect(&pair[1])),
                                2.,
                                pal.border,
                            );
                        }
                    }
                    for (i, c) in self.items.iter().enumerate() {
                        let r = rect(c);
                        let active = actor.is_none() && focus == Some(i);
                        if self.board {
                            let size = r.h * 0.92;
                            let cx = r.x + r.w * 0.5;
                            let cy = r.y + r.h * 0.5;
                            let square = |d: f32| Rect::new(cx - d * 0.5, cy - d * 0.5, d, d);
                            p.rounded(
                                square(size + if active { 5. } else { 1. }),
                                size,
                                if active {
                                    Color::hex(0xffce48)
                                } else {
                                    Color::hex(0xffffff)
                                },
                            );
                            p.rounded(square(size), size, Color::hex(c.color));
                            let f = Font::ui(12.).bold();
                            let tw = p.measure(f, &c.label);
                            if size >= 14. && tw < size {
                                p.text(f, (cx - tw * 0.5, cy - 7.), &c.label, Color::hex(0xffffff));
                            }
                        } else {
                            let unavailable = c.missing || c.limited;
                            if unavailable {
                                p.rect(r, pal.warn.alpha(0.16));
                            }
                            if active {
                                p.rect(r, pal.accent.alpha(0.22));
                                p.rect(Rect::new(r.x, r.y, r.w, r.h.min(3.)), pal.accent);
                            }
                            if (active
                                || unavailable
                                || (!combined && c.pictures.is_empty() && scenery.is_empty()))
                                && r.w > 26.
                                && r.h >= 18.
                            {
                                let text = format!(
                                    "{}{}",
                                    self.cell_label(i),
                                    if unavailable { "?" } else { "" }
                                );
                                let f = Font::mono(11.);
                                let tw = p.measure(f, &text);
                                let bottom = r.y + r.h;
                                p.rounded(
                                    Rect::new(r.x + 1., bottom - 17., tw + 6., 16.),
                                    3.,
                                    pal.surface,
                                );
                                p.text(f, (r.x + 4., bottom - 16.), text, pal.fg);
                            }
                        }
                    }
                    for (i, a) in sprites.iter().enumerate() {
                        a.mark(p, actor == Some(i));
                    }
                });
            });
        });
        let detail = if let Some(i) = actor {
            if clicked {
                sprites[i].select(ed);
                ui.request_repaint();
            }
            sprites[i].detail()
        } else if let Some(i) = focus {
            let c = &self.items[i];
            if clicked {
                ed.select_range(spans[i].end, spans[i].start);
                ui.request_repaint();
            }
            format!("第 {} 格 · {}", self.cell_label(i), c.detail)
        } else if self.board {
            "起 起点 · 终 终点 · 移 移动 · 跳 跳转 · 经 经验 · 金 金币 · 物 物品".into()
        } else {
            format!("{} × {} px", self.width, self.height)
        };
        ui.text(&detail)
            .text_sm()
            .muted()
            .truncate()
            .tooltip(&detail);
    }

    fn cell_label(&self, i: usize) -> String {
        match self.grid {
            Some(g) if g.combined && i >= g.columns => format!("扩{}", i + 1 - g.columns),
            Some(g) if g.combined => format!("基{}", i + 1),
            _ => (i + 1).to_string(),
        }
    }
}

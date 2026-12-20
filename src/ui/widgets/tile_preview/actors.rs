// SPDX-License-Identifier: GPL-3.0-only
//! Live placements and immutable, independently cached first-pose artwork.
use super::{
    CodeEditor, Picture, Pos, ROW_HEIGHT, Scene, cache, image,
    load::{Assets, FrameError},
};
use crate::core::{
    archive::Source,
    game_data::{MapAppearance, MapLayer, MapPlacement, MapRegistry, PlacementKind},
    media::{AniData, ImagePackLibrary},
};
use cpui::{Color, Painter, Rect, Ui};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::{Arc, OnceLock, RwLock, Weak},
};

const MAX_PLACEMENTS: usize = 512;
const MAX_SPRITES: usize = 128;
const PIXEL_BUDGET: usize = 12_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    monster: bool,
    id: i32,
}

struct Record {
    key: Key,
    placement: MapPlacement,
    id: Range<Pos>,
    end: Pos,
}

#[derive(Default)]
struct Art {
    name: String,
    layer: MapLayer,
    picture: Option<Picture>,
    repeat: Option<i32>,
    facing_left: Option<Picture>,
    note: &'static str,
    cost: usize,
    limited: bool,
}

type Sprites = BTreeMap<Key, Arc<Art>>;

struct DrawOrder {
    entries: Vec<(usize, Option<Arc<Art>>)>,
    missing: usize,
}

#[derive(Default)]
pub(super) struct Actors {
    records: Vec<Record>,
    keys: BTreeSet<Key>,
    sprites: Arc<OnceLock<Sprites>>,
    order: OnceLock<DrawOrder>,
    rejected: usize,
    truncated: bool,
}

pub(super) struct Visibility {
    objects: bool,
    monsters: bool,
    pub(super) gray: bool,
    pub(super) scenery: bool,
}

impl Default for Visibility {
    fn default() -> Self {
        Self {
            objects: true,
            monsters: true,
            gray: true,
            scenery: true,
        }
    }
}

impl Actors {
    pub fn refresh(
        ed: &CodeEditor,
        previous: Option<&Self>,
        source: Weak<RwLock<Source>>,
        packs: Weak<ImagePackLibrary>,
        registry: &Arc<OnceLock<MapRegistry>>,
    ) -> Self {
        let mut actors = Self::parse(ed);
        if let Some(old) = previous {
            // Edits to coordinates, whitespace, ordering or spawn conditions never
            // re-decode images. Byte positions always come from the current text.
            if old.keys == actors.keys {
                actors.sprites = old.sprites.clone();
                return actors;
            }
        }
        if actors.keys.is_empty() {
            return actors;
        }
        if packs.strong_count() == 0 {
            let marker = Arc::new(Art {
                note: "未挂载 NPK",
                ..Art::default()
            });
            let markers = actors.keys.iter().map(|&k| (k, marker.clone())).collect();
            let _ = actors.sprites.set(markers);
        } else {
            let keys = actors.keys.clone();
            let registry = Arc::clone(registry);
            // Retain only the intersection, never an old job or a chain of old maps.
            let mut reuse = Self::reusable(previous, &keys);
            actors.sprites = cache::spawn(source, packs, move |assets| {
                let source = assets.source?;
                let index = registry.get_or_init(|| {
                    let guard = source.read().unwrap_or_else(|err| err.into_inner());
                    MapRegistry::read(&guard)
                });
                assets.load_sprites(index, keys, &mut reuse)
            });
        }
        actors
    }

    fn reusable(previous: Option<&Self>, keys: &BTreeSet<Key>) -> Sprites {
        let Some(old) = previous.and_then(|a| a.sprites.get()) else {
            return Sprites::new();
        };
        keys.iter()
            .filter_map(|key| {
                let art = old.get(key)?;
                (art.picture.is_some() && !art.limited).then(|| (*key, art.clone()))
            })
            .collect()
    }

    fn draw_order(&self) -> Option<&DrawOrder> {
        let art = self.sprites.get()?;
        Some(self.order.get_or_init(|| {
            let mut entries: Vec<_> = self
                .records
                .iter()
                .enumerate()
                .map(|(i, r)| (i, art.get(&r.key).cloned()))
                .collect();
            let missing = |a: &Option<Arc<Art>>| a.as_ref().is_none_or(|a| a.picture.is_none());
            // Markers are painted on top. Stable sorting keeps ties in script order.
            entries.sort_by_key(|(i, a)| {
                (
                    missing(a),
                    a.as_ref().map(|a| a.layer).unwrap_or_default(),
                    self.records[*i].placement.y,
                )
            });
            let count = entries.iter().rev().take_while(|(_, a)| missing(a)).count();
            DrawOrder {
                entries,
                missing: count,
            }
        }))
    }

    fn parse(ed: &CodeEditor) -> Self {
        let mut result = Self::default();
        let lines = ed.lines();
        let mut sections_left = 64usize;
        for section in ed.outline().iter().filter(|s| s.depth == 0) {
            let monster = match section.norm.as_str() {
                "monster" | "monster condition" => true,
                "passive object" | "special passive object" => false,
                _ => continue,
            };
            if sections_left == 0 {
                result.truncated = true;
                break;
            }
            sections_left -= 1;
            let Some(records) = MapPlacement::parse(lines, section) else {
                result.rejected += 1;
                continue;
            };
            let mut records = records.into_iter().peekable();
            while let Some(p) = records.next() {
                if p.id < 0 {
                    continue;
                }
                let key = Key { monster, id: p.id };
                if result.records.len() == MAX_PLACEMENTS {
                    result.truncated = true;
                    return result;
                }
                if result.keys.len() < MAX_SPRITES {
                    result.keys.insert(key);
                }
                let start = Pos::new(p.line, p.col);
                let len = lines[p.line][p.col..]
                    .bytes()
                    .take_while(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-'))
                    .count();
                let end = records.peek().map_or_else(
                    || {
                        section
                            .close
                            .as_ref()
                            .map_or(Pos::new(section.end_line + 1, 0), |(line, col)| {
                                Pos::new(*line, col.start)
                            })
                    },
                    |next| Pos::new(next.line, next.col),
                );
                result.records.push(Record {
                    key,
                    id: start..Pos::new(p.line, p.col + len),
                    end,
                    placement: p,
                });
            }
        }
        result
    }

    pub fn contains(&self, pos: Pos) -> bool {
        self.records.iter().any(|r| r.contains(pos))
    }

    pub fn controls(&self, ui: &mut Ui<'_>, visible: &mut Visibility, info: &mut String) {
        let mobs = self.records.iter().filter(|r| r.key.monster).count();
        let objects = self.records.len() - mobs;
        if objects > 0 {
            ui.checkbox(&mut visible.objects, format_args!("被动对象 {objects}"))
                .tooltip("含特殊被动对象，显示基础动作的首个可见帧。点击对象定位到编号。");
        }
        if mobs > 0 {
            ui.checkbox(&mut visible.monsters, format_args!("怪物 {mobs}"))
                .tooltip(
                    "显示待机姿态，含条件和随机候选，不代表必定同时出现。点击怪物定位到编号。",
                );
        }
        if self.rejected > 0 {
            info.push_str(&format!(" · {} 段放置数据无效", self.rejected));
        }
        if self.truncated {
            info.push_str(" · 放置数据超出预览限制");
        }
        if let Some(order) = self.draw_order() {
            let missing = order.missing;
            if missing > 0 {
                info.push_str(&format!(" · {missing} 个仅标点"));
            }
        } else if !self.keys.is_empty() {
            info.push_str(" · 正在读取对象…");
            ui.request_repaint_after(std::time::Duration::from_millis(40));
        }
    }

    pub fn layout(&self, scene: &Scene, scale: f32, visible: &Visibility) -> Vec<Actor<'_>> {
        let Some(order) = self.draw_order() else {
            return Vec::new();
        };
        let (dx, dy) = scene.origin();
        let dy = dy + ROW_HEIGHT as i32;
        let mut actors = Vec::with_capacity(self.records.len());
        let mut repeats_left = 128;
        for (i, sprite) in &order.entries {
            let record = &self.records[*i];
            let show = if record.key.monster {
                visible.monsters
            } else {
                visible.objects
            };
            if !show {
                continue;
            }
            let p = &record.placement;
            let x = i64::from(p.x) + i64::from(dx);
            let y = i64::from(p.y) - i64::from(p.z.unwrap_or(0)) + i64::from(dy);
            let sprite = sprite.as_deref();
            let original = sprite.and_then(|a| a.picture.as_ref());
            let left = sprite
                .and_then(|a| a.facing_left.as_ref())
                .filter(|_| original.is_some_and(|pic| x + i64::from(pic.x) >= scene.width as i64));
            let pic = left.or(original);
            let anchor = (x as f32 * scale, y as f32 * scale);
            let rect = if let Some(pic) = pic {
                Rect::new(
                    ((x + i64::from(pic.x)) as f32 * scale).round(),
                    ((y + i64::from(pic.y)) as f32 * scale).round(),
                    (pic.w as f32 * scale).round().max(1.),
                    (pic.h as f32 * scale).round().max(1.),
                )
            } else {
                Rect::new(anchor.0 - 5., anchor.1 - 5., 10., 10.)
            };
            if rect.x + rect.w <= 0.
                || rect.y + rect.h <= 0.
                || rect.x >= scene.width as f32 * scale
                || rect.y >= scene.height as f32 * scale
            {
                continue;
            }
            let actor = Actor {
                record,
                sprite,
                rect,
                anchor,
                mirrored: left.is_some(),
            };
            actors.push(actor);
            if let Some(step) = sprite.and_then(|s| s.repeat)
                && let Some(pic) = pic
                && p.x == 0
                && step as u32 == pic.w
            {
                // Only tile a matching, explicitly spaced backdrop. Round both
                // edges together so fractional zoom cannot leave a seam.
                let origin = x + i64::from(pic.x);
                let limit = repeats_left;
                for n in 1..=limit {
                    let x = origin + n * i64::from(step);
                    if x >= scene.width as i64 {
                        break;
                    }
                    repeats_left -= 1;
                    let next = (x as f32 * scale).round();
                    let last = actors.last_mut().unwrap();
                    last.rect.w = (next - last.rect.x).max(1.);
                    actors.push(Actor {
                        rect: Rect::new(next, rect.y, rect.w, rect.h),
                        ..actor
                    });
                }
            }
        }
        actors
    }
}

impl Assets<'_> {
    fn load_sprites(
        &self,
        index: &MapRegistry,
        keys: BTreeSet<Key>,
        reuse: &mut Sprites,
    ) -> Option<Sprites> {
        let mut sprites = Sprites::new();
        let mut budget = PIXEL_BUDGET;
        for key in keys {
            if !(self.active)() {
                return None;
            }
            let art = if let Some(cached) = reuse.remove(&key).filter(|a| a.cost <= budget) {
                budget -= cached.cost;
                cached
            } else {
                let before = budget;
                let mut art = self.actor(index, key, &mut budget);
                art.cost = before - budget;
                Arc::new(art)
            };
            sprites.insert(key, art);
        }
        Some(sprites)
    }

    fn actor(&self, index: &MapRegistry, key: Key, budget: &mut usize) -> Art {
        let paths = if key.monster {
            &index.monsters
        } else {
            &index.objects
        };
        let Some(path) = paths.get(&key.id) else {
            return Art {
                note: "未登记",
                ..Art::default()
            };
        };
        if *budget == 0 {
            return Art {
                note: "超出预览限制",
                ..Art::default()
            };
        }
        // Release the PVF mutex before looking up or inflating any IMG data.
        let Some(meta) = self
            .source
            .and_then(|s| s.read().ok())
            .filter(|_| (self.active)())
            .and_then(|source| MapAppearance::read(&source, path, key.monster))
        else {
            return Art {
                note: "脚本不可读",
                ..Art::default()
            };
        };
        let mut art = Art {
            name: meta.name,
            layer: meta.layer,
            repeat: meta.repeat,
            note: "无可见动作帧",
            ..Art::default()
        };
        if let Some(animation) = meta.animation {
            self.try_pose(&mut art, &animation, key.monster, budget);
        }
        if key.monster
            && art.picture.is_none()
            && *budget > 0
            && (self.active)()
            && let Some(movement) = self
                .source
                .and_then(|s| s.read().ok())
                .filter(|_| (self.active)())
                .and_then(|source| MapAppearance::movement(&source, path))
        {
            self.try_pose(&mut art, &movement, true, budget);
            if art.picture.is_some() {
                art.note = "移动姿态替代";
            }
        }
        art
    }

    fn try_pose(&self, art: &mut Art, animation: &AniData, monster: bool, budget: &mut usize) {
        for f in super::pose::candidates(animation) {
            if !(self.active)() || *budget == 0 {
                break;
            }
            match self.picture(&f.image_path, f.frame_index, Some(f), budget) {
                Ok(pic) => {
                    let Some(pose) = pic.clone().pose(f, budget, self.active) else {
                        art.limited = true;
                        art.note = "姿态超出预览限制";
                        continue;
                    };
                    if !pose.visible() {
                        continue;
                    }
                    // A few stationary monsters are anchored just beyond the right
                    // wall. Only offer an inward-facing pose if all art is to the
                    // right of the pivot; never translate the scripted position.
                    if monster && pose.x >= 0 && f.rotate == 0. {
                        let mut left = f.clone();
                        left.rate_x = -left.rate_x;
                        art.facing_left = pic.pose(&left, budget, self.active);
                        art.limited |= art.facing_left.is_none();
                    }
                    art.picture = Some(pose);
                    art.note = "";
                    break;
                }
                Err(FrameError::Missing) => art.note = "缺少图像帧",
                Err(FrameError::Limit) => {
                    art.limited = true;
                    art.note = "超出预览限制";
                }
            }
        }
    }
}

impl Record {
    fn contains(&self, pos: Pos) -> bool {
        self.id.start <= pos && pos < self.end
    }
}

#[derive(Clone, Copy)]
pub(super) struct Actor<'a> {
    mirrored: bool,
    record: &'a Record,
    sprite: Option<&'a Art>,
    rect: Rect,
    anchor: (f32, f32),
}

impl Actor<'_> {
    pub(super) fn depth(&self) -> i32 {
        self.record.placement.y
    }

    pub(super) fn layer(&self) -> MapLayer {
        self.sprite.map(|s| s.layer).unwrap_or_default()
    }
    fn picture(&self) -> Option<&Picture> {
        if self.mirrored {
            self.sprite?.facing_left.as_ref()
        } else {
            self.sprite?.picture.as_ref()
        }
    }
    pub fn behind(&self) -> bool {
        self.picture().is_some() && self.layer() < MapLayer::Bottom
    }
    pub fn selected(&self, pos: Pos) -> bool {
        self.record.contains(pos)
    }
    pub fn hit(&self, x: f32, y: f32) -> bool {
        let r = self.rect;
        if !r.contains(x, y) {
            return false;
        }
        let Some(pic) = self.picture() else {
            return true;
        };
        // Backdrops cover entire columns. Only their missing-art markers
        // compete with tile hits; real scenery is selected from the script.
        if self.behind() {
            return false;
        }
        let (w, h) = pic.image.size();
        let u = (((x - r.x) / r.w * w as f32) as u32).min(w - 1);
        let v = (((y - r.y) / r.h * h as f32) as u32).min(h - 1);
        pic.image.rgba()[((v * w + u) * 4 + 3) as usize] > 8
    }
    pub fn paint(&self, ui: &mut Ui<'_>) {
        if let Some(pic) = self.picture() {
            image(
                ui,
                &pic.image,
                self.rect,
                if self.record.key.monster {
                    "怪物贴图"
                } else {
                    "被动对象贴图"
                },
            );
        }
    }
    pub fn mark(&self, p: &mut Painter<'_>, active: bool) {
        if self.picture().is_some() && !active {
            return;
        }
        let color = if self.record.key.monster {
            Color::hex(0xff704a)
        } else {
            Color::hex(0x43dbef)
        };
        let r = self.rect;
        if active {
            let (x, y, u, v) = (r.x, r.y, r.x + r.w, r.y + r.h);
            for (a, b) in [
                ((x, y), (u, y)),
                ((u, y), (u, v)),
                ((u, v), (x, v)),
                ((x, v), (x, y)),
            ] {
                p.line(a, b, 1.5, color);
            }
        }
        p.circle(self.anchor, 3.5, 3., Color::hex(0x15202c));
        p.circle(self.anchor, 3.5, 1.5, color);
    }
    pub fn select(&self, ed: &mut CodeEditor) {
        ed.select_range(self.record.id.end, self.record.id.start);
    }
    pub fn detail(&self) -> String {
        let p = &self.record.placement;
        let kind = match p.kind {
            PlacementKind::Monster {
                conditional: true, ..
            } => "条件怪物",
            PlacementKind::Monster { rank: "boss", .. } => "怪物 · BOSS",
            PlacementKind::Monster { .. } => "怪物",
            PlacementKind::Special { .. } => "特殊被动对象",
            _ => "被动对象",
        };
        let (name, note) = self
            .sprite
            .map_or(("", "超出预览限制"), |a| (a.name.as_str(), a.note));
        let mut detail = format!(
            "{kind} #{} {name} · X {}  Y {}  Z {}",
            p.id,
            p.x,
            p.y,
            p.z.unwrap_or(0)
        );
        if !note.is_empty() {
            detail.push_str(" · ");
            detail.push_str(note);
        }
        if self.mirrored {
            detail.push_str(" · 向左示意");
        }
        detail
    }
}

#[cfg(test)]
mod tests {
    use super::super::Item;
    use super::*;

    #[test]
    fn partial_reuse_respects_kind_cancellation_and_the_new_budget() {
        let mut ed = CodeEditor::new();
        ed.set_text(
            "[passive object] 1 20 20 0 2 20 20 0 3 20 20 0".into(),
            false,
        );
        let old = Actors::parse(&ed);
        let art = |cost, limited| {
            Arc::new(Art {
                cost,
                limited,
                picture: Some(Picture {
                    image: cpui::Bitmap::from_rgba(1, 1, vec![255; 4]).unwrap(),
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 1,
                }),
                ..Art::default()
            })
        };
        let [first, second, third] = [0, 1, 2].map(|i| old.records[i].key);
        let monster = Key {
            monster: true,
            id: first.id,
        };
        let original = art(PIXEL_BUDGET, false);
        assert!(
            old.sprites
                .set(Sprites::from([
                    (first, original.clone()),
                    (second, art(1, false)),
                    (third, art(1, true)),
                ]))
                .is_ok()
        );
        let keys = BTreeSet::from([first, second, third, monster]);
        let mut reuse = Actors::reusable(Some(&old), &keys);
        assert_eq!(reuse.len(), 2);
        let mut assets = Assets {
            source: None,
            packs: None,
            active: &|| false,
        };
        let registry = MapRegistry::default();
        assert!(
            assets
                .load_sprites(&registry, keys.clone(), &mut reuse)
                .is_none()
        );
        assets.active = &|| true;
        let new = assets.load_sprites(&registry, keys, &mut reuse).unwrap();
        assert!(Arc::ptr_eq(&original, &new[&first]));
        assert!(new[&second].picture.is_none());
        assert!(new[&third].picture.is_none());
        assert!(new[&monster].picture.is_none());
    }

    #[test]
    fn overhang_alignment_transparent_hits_and_cancelled_cache_reuse() {
        let mut ed = CodeEditor::new();
        ed.set_text(
            "[passive object] 10 80 56 30 10 80 56 -2147483648".into(),
            false,
        );
        let a = Actors::parse(&ed);
        let sprite = Art {
            picture: Some(Picture {
                image: cpui::Bitmap::from_rgba(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 0]).unwrap(),
                x: -8,
                y: -10,
                w: 40,
                h: 20,
            }),
            ..Art::default()
        };
        assert!(
            a.sprites
                .set(Sprites::from([(a.records[0].key, Arc::new(sprite))]))
                .is_ok()
        );
        let mut cell = Item::new(String::new());
        cell.xy = (12, 8);
        let scene = Scene {
            items: vec![cell],
            background: None,
            width: 236,
            height: 488,
            board: false,
            grid: None,
            base_height: 480,
            screen_origin: (0, 0),
            info: String::new(),
        };
        let visible = Visibility::default();
        let sprites = a.layout(&scene, 0.5, &visible);
        assert_eq!(sprites.len(), 1);
        assert_eq!(sprites[0].anchor, (46., 77.));
        assert!(sprites[0].hit(44., 73.));
        assert!(!sprites[0].hit(60., 73.));
        ed.set_text("// moved\n[passive object] 10 40 56 30".into(), false);
        let registry = Arc::default();
        let b = Actors::refresh(&ed, Some(&a), Weak::new(), Weak::new(), &registry);
        assert!(Arc::ptr_eq(&a.sprites, &b.sprites));
        assert_eq!(b.layout(&scene, 0.5, &visible)[0].anchor, (26., 77.));
        ed.set_text("[passive object] 11 40 56 30".into(), false);
        let c = Actors::refresh(&ed, Some(&b), Weak::new(), Weak::new(), &registry);
        assert!(!Arc::ptr_eq(&b.sprites, &c.sprites));
        assert!(registry.get().is_none());
        assert_eq!(c.draw_order().unwrap().missing, 1);
        assert!(
            c.layout(&scene, 0.5, &visible)[0]
                .detail()
                .contains("未挂载 NPK")
        );
    }
}

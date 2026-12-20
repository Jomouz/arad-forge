// SPDX-License-Identifier: GPL-3.0-only
//! Static camera at the map origin. Background ANI strips repeat horizontally.
use super::{Picture, ROW_HEIGHT, Scene, actors::Actor, cache::spawn, image, load::Assets};
use crate::core::{
    archive::Source,
    game_data::{MapLayer, read_animation},
    media::ImagePackLibrary,
    script::tile::{Anchor, Backdrops, resolve_animation},
};
use cpui::{Rect, Ui};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, OnceLock, RwLock, Weak},
    time::Duration,
};

type Art = HashMap<String, (Picture, bool)>;

#[derive(Default)]
pub(super) struct Scenery {
    records: Backdrops,
    keys: Vec<String>,
    art: Option<Arc<OnceLock<Art>>>,
    layout: OnceLock<Layout>,
}

pub(super) struct Layout {
    pub strips: Vec<Strip>,
    info: String,
}

impl Scenery {
    pub fn refresh(
        records: Backdrops,
        mut previous: Option<Self>,
        path: &str,
        source: Weak<RwLock<Source>>,
        packs: Weak<ImagePackLibrary>,
    ) -> Self {
        if previous.as_ref().is_some_and(|p| p.records == records) {
            return previous.unwrap();
        }
        // Reordering records must not change which images fit under the decode budget.
        // Give the repeating background strips priority over optional world effects.
        let (mut world, mut strips) = (BTreeSet::new(), BTreeSet::new());
        for record in &records.records {
            let keys = if matches!(record.anchor, Anchor::World(_)) {
                &mut world
            } else {
                &mut strips
            };
            keys.insert(record.path.as_str());
        }
        let keys: Vec<_> = strips
            .iter()
            .copied()
            .chain(world.difference(&strips).copied())
            .map(str::to_owned)
            .collect();
        let art = if let Some(p) = previous.as_mut().filter(|p| p.keys == keys) {
            p.art.take()
        } else if keys.is_empty() || packs.strong_count() == 0 {
            None
        } else {
            let path = path.to_owned();
            let keys = keys.clone();
            Some(spawn(source, packs, move |assets| {
                assets.scenery(&path, keys)
            }))
        };
        Self {
            records,
            keys,
            art,
            layout: OnceLock::new(),
        }
    }

    pub fn layout(&self) -> Option<&Layout> {
        let art = match &self.art {
            Some(job) => Some(job.get()?),
            None => None,
        };
        Some(self.layout.get_or_init(|| {
            let mut strips = Vec::new();
            let mut candidates = 0;
            for record in &self.records.records {
                let Some((picture, candidate)) = art.and_then(|a| a.get(&record.path)) else {
                    continue;
                };
                candidates += usize::from(*candidate);
                strips.push(Strip {
                    layer: MapLayer::from_tag(&record.layer),
                    anchor: record.anchor,
                    depth: match record.anchor {
                        Anchor::World([_, y, _]) => y,
                        _ if record.upper => i32::MAX,
                        _ => i32::MIN,
                    },
                    picture: picture.clone(),
                });
            }
            strips.sort_by_key(|s| (s.layer, s.depth));
            let mut info = String::new();
            let skipped = self.records.records.len() - strips.len();
            if art.is_some() && skipped > 0 {
                info.push_str(&format!(" · {skipped} 个背景未显示"));
            }
            if candidates > 0 {
                info.push_str(&format!(" · {candidates} 个背景采用上级目录候选"));
            }
            if self.records.incomplete {
                info.push_str(" · 背景记录无效或超出预览限制");
            }
            Layout { strips, info }
        }))
    }

    pub fn strips(&self, info: &mut String, ui: &mut Ui<'_>) -> &[Strip] {
        if let Some(layout) = self.layout() {
            info.push_str(&layout.info);
            &layout.strips
        } else {
            info.push_str(" · 正在读取背景…");
            ui.request_repaint_after(Duration::from_millis(40));
            &[]
        }
    }
}

pub(super) struct Strip {
    layer: MapLayer,
    anchor: Anchor,
    depth: i32,
    picture: Picture,
}

impl Strip {
    pub fn behind(&self) -> bool {
        self.layer < MapLayer::Bottom
    }
}

impl Assets<'_> {
    fn scenery(&self, path: &str, keys: Vec<String>) -> Option<Art> {
        let mut pictures = HashMap::new();
        let mut budget = 8_000_000;
        for key in keys {
            if !(self.active)() {
                return None;
            }
            if let Some(picture) = self.scenery_pose(path, &key, &mut budget) {
                pictures.insert(key, picture);
            }
        }
        Some(pictures)
    }

    fn scenery_pose(&self, path: &str, raw: &str, budget: &mut usize) -> Option<(Picture, bool)> {
        if *budget == 0 {
            return None;
        }
        let (ani, candidate) = {
            let source = self.source?.read().ok()?;
            if !(self.active)() {
                return None;
            }
            let (file, candidate) =
                resolve_animation(path, raw, |p| source.entry_size(p).is_some())?;
            (read_animation(&source, &file)?, candidate)
        };
        let pic = super::pose::candidates(&ani).find_map(|f| {
            self.picture(&f.image_path, f.frame_index, Some(f), budget)
                .ok()?
                .pose(f, budget, self.active)
                .filter(Picture::visible)
        })?;
        Some((pic, candidate))
    }
}

impl Scene {
    pub(super) fn origin(&self) -> (i32, i32) {
        let (x, y) = self.items.first().map_or((0, 0), |item| item.xy);
        if self.grid.is_some_and(|g| !g.combined) {
            (x, y - self.base_height as i32)
        } else {
            (x, y)
        }
    }

    pub(super) fn paint_layers(
        &self,
        ui: &mut Ui<'_>,
        actors: &[Actor<'_>],
        strips: &[Strip],
        behind: bool,
        scale: f32,
    ) {
        let mut strips = strips.iter().peekable();
        // Repeats share a cap, but cannot prevent later distinct items from drawing.
        let mut remaining = 512;
        let (x, y) = self.origin();
        let (sx, sy) = self.screen_origin;
        let mut draw = |ui: &mut Ui<'_>, strip: &Strip| {
            let pic = &strip.picture;
            // Unpositioned sky strips cover the viewport, including the extra
            // headroom above a tall base. Foreground overlays follow the floor.
            let top = pic.y
                + match strip.anchor {
                    Anchor::World([_, py, z]) => y + py - z + ROW_HEIGHT as i32,
                    Anchor::Screen([_, py]) => sy + py,
                    Anchor::Strip if !behind => y,
                    Anchor::Strip => sy,
                };
            if top >= self.height as i32 || top + pic.h as i32 <= 0 {
                return;
            }
            let step = pic.w as i32;
            let mut left = match strip.anchor {
                Anchor::World([px, _, _]) => x + px + pic.x,
                Anchor::Screen([px, _]) => -(-(sx + px + pic.x)).rem_euclid(step),
                Anchor::Strip => -(-(x + pic.x)).rem_euclid(step),
            };
            if left + step <= 0 {
                return;
            }
            while left < self.width as i32 {
                let l = (left as f32 * scale).round();
                let r = ((left + step) as f32 * scale).round();
                let t = (top as f32 * scale).round();
                let b = ((top + pic.h as i32) as f32 * scale).round();
                image(
                    ui,
                    &pic.image,
                    Rect::new(l, t, (r - l).max(1.), (b - t).max(1.)),
                    "背景动画贴图",
                );
                if matches!(strip.anchor, Anchor::World(_)) || remaining == 0 {
                    break;
                }
                remaining -= 1;
                left += step;
            }
        };
        for a in actors {
            while let Some(s) = strips.next_if(|s| (s.layer, s.depth) <= (a.layer(), a.depth())) {
                draw(ui, s);
            }
            a.paint(ui);
        }
        for s in strips {
            draw(ui, s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::script::tile::Backdrop;

    #[test]
    fn positions_and_order_reuse_background_art_but_keys_do_not() {
        let a = |path: &str, y| Backdrop {
            path: path.into(),
            layer: "[normal]".into(),
            anchor: Anchor::World([0, y, 0]),
            upper: false,
        };
        let records = |records| Backdrops {
            records,
            incomplete: false,
        };
        let previous = Scenery::refresh(
            records(vec![a("a.ani", 20), a("b.ani", 10)]),
            None,
            "map/a.map",
            Weak::new(),
            Weak::new(),
        );
        let art = Arc::new(OnceLock::from(Art::new()));
        let previous = Scenery {
            art: Some(art.clone()),
            ..previous
        };
        let moved = Scenery::refresh(
            records(vec![a("b.ani", 5), a("a.ani", 30)]),
            Some(previous),
            "map/a.map",
            Weak::new(),
            Weak::new(),
        );
        assert!(Arc::ptr_eq(moved.art.as_ref().unwrap(), &art));
        assert_eq!(moved.records.records[0].anchor, Anchor::World([0, 5, 0]));
        let different = Scenery::refresh(
            records(vec![a("c.ani", 5), a("a.ani", 30)]),
            Some(moved),
            "map/a.map",
            Weak::new(),
            Weak::new(),
        );
        assert!(different.art.is_none());
    }
}

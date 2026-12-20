// SPDX-License-Identifier: GPL-3.0-only
//! Keep editor positions live without reloading identical layer artwork.
use super::{
    CodeEditor, Grid, Scene, TilePreview, WorkspaceSession, actors::Actors, backdrop::Scenery,
    load::Assets,
};
use crate::core::{
    archive::Source,
    game_data::MapRegistry,
    media::ImagePackLibrary,
    script::{
        buffer::Pos,
        structure::Section,
        tile::{self, Layer, MapTile},
    },
};
use std::{
    ops::Range,
    sync::{Arc, OnceLock, RwLock, Weak},
};

type Spans = Vec<Range<Pos>>;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Content {
    Board(Vec<(i32, i32)>),
    Map {
        cells: Vec<MapTile>,
        grid: Option<Grid>,
        base_cells: Vec<MapTile>,
    },
}

impl Content {
    fn parse(
        path: &str,
        ed: &CodeEditor,
        section: &Section,
        base: Option<&Section>,
        combined: bool,
    ) -> Result<(Self, Spans), &'static str> {
        let lines = ed.lines();
        let outline = ed.outline();
        match tile::parse(path, lines, section, outline)? {
            Layer::Board(cells) => {
                let (values, spans) = cells.into_iter().map(|c| (c.value, c.span)).unzip();
                Ok((Self::Board(values), spans))
            }
            Layer::Strip(mut cells) => {
                let mut base_cells = Vec::new();
                let grid = if section.norm == "extended tile" {
                    let Some(Layer::Strip(mut row)) =
                        base.and_then(|s| tile::parse(path, lines, s, outline).ok())
                    else {
                        return Err("基础图块列表缺失或无效，无法确定扩展层列数");
                    };
                    let columns = row.len();
                    if columns == 0 {
                        return Err("基础图块列表为空，无法确定扩展层列数");
                    }
                    let rows = cells.len() / columns;
                    if rows == 0 && !combined {
                        return Err("扩展图块不足一行，客户端不绘制");
                    }
                    let remainder = cells.len() % columns;
                    // The client never indexes an incomplete last row.
                    cells.truncate(rows * columns);
                    if combined {
                        row.append(&mut cells);
                        cells = row;
                    } else {
                        base_cells = row.into_iter().map(|cell| cell.value).collect();
                    }
                    Some(Grid {
                        columns,
                        rows: rows + usize::from(combined),
                        remainder,
                        combined,
                    })
                } else {
                    None
                };
                let (values, spans) = cells.into_iter().map(|c| (c.value, c.span)).unzip();
                Ok((
                    Self::Map {
                        cells: values,
                        grid,
                        base_cells,
                    },
                    spans,
                ))
            }
        }
    }
}

pub(super) struct Cache {
    path: String,
    edit: u64,
    line: usize,
    combined: bool,
    revision: u64,
    encoding: u64,
    source: Weak<RwLock<Source>>,
    packs: Weak<ImagePackLibrary>,
    content: Option<Arc<Content>>,
    pub spans: Result<Spans, &'static str>,
    pub scene: Arc<OnceLock<Scene>>,
    pub actors: Actors,
    pub scenery: Scenery,
}

impl Cache {
    pub fn extended(&self, path: &str) -> bool {
        self.path == path
            && matches!(
                self.content.as_deref(),
                Some(Content::Map { grid: Some(_), .. })
            )
    }
}

#[derive(Default)]
pub(super) struct RegistryCache {
    source: Weak<RwLock<Source>>,
    revision: u64,
    encoding: u64,
    data: Arc<OnceLock<MapRegistry>>,
}

impl RegistryCache {
    fn get(
        &mut self,
        source: &Weak<RwLock<Source>>,
        revision: u64,
        encoding: u64,
    ) -> &Arc<OnceLock<MapRegistry>> {
        if self.revision != revision || self.encoding != encoding || !self.source.ptr_eq(source) {
            *self = Self {
                source: source.clone(),
                revision,
                encoding,
                data: Arc::default(),
            };
        }
        &self.data
    }

    pub(super) fn retain_source(&mut self, source: Option<&Arc<RwLock<Source>>>) {
        let source = source.map_or_else(|| Weak::new().as_ptr(), Arc::as_ptr);
        if self.source.as_ptr() != source {
            *self = Self::default();
        }
    }
}

impl TilePreview {
    pub(super) fn refresh(
        &mut self,
        session: &WorkspaceSession,
        path: &str,
        ed: &CodeEditor,
        section: &Section,
        base: Option<&Section>,
        combined: bool,
    ) {
        let slot = &mut self.cache;
        let revision = session.history.revision();
        let encoding = session.encoding_revision;
        let edit = ed.edit_version();
        let line = section.line;
        let source = session
            .source
            .as_ref()
            .map(Arc::downgrade)
            .unwrap_or_default();
        let packs = session
            .media
            .packs()
            .map(Arc::downgrade)
            .unwrap_or_default();
        let same_assets = slot.as_ref().is_some_and(|c| {
            c.revision == revision
                && c.encoding == encoding
                && c.source.ptr_eq(&source)
                && c.packs.ptr_eq(&packs)
        });
        if same_assets
            && slot.as_ref().is_some_and(|c| {
                c.path == path && (c.edit, c.line, c.combined) == (edit, line, combined)
            })
        {
            return;
        }
        let (content, spans) = match Content::parse(path, ed, section, base, combined) {
            Ok((content, spans)) => (Some(Arc::new(content)), Ok(spans)),
            Err(e) => (None, Err(e)),
        };
        let scene = if let Some(previous) = slot
            .as_ref()
            .filter(|c| same_assets && c.path == path && c.content == content)
        {
            previous.scene.clone()
        } else if let Some(content) = content.clone() {
            let path = path.to_owned();
            spawn(source.clone(), packs.clone(), move |assets| {
                assets.load(&path, &content)
            })
        } else {
            Arc::default()
        };
        let actors = if matches!(content.as_deref(), Some(Content::Map { .. })) {
            let previous = slot
                .as_ref()
                .filter(|c| same_assets && c.path == path)
                .map(|c| &c.actors);
            let registry = self.registry.get(&source, revision, encoding);
            Actors::refresh(ed, previous, source.clone(), packs.clone(), registry)
        } else {
            Actors::default()
        };
        let scenery = if path.ends_with(".map") {
            let previous = slot
                .as_mut()
                .filter(|c| same_assets && c.path == path)
                .map(|c| std::mem::take(&mut c.scenery));
            Scenery::refresh(
                tile::backdrops(ed.lines(), ed.outline()),
                previous,
                path,
                source.clone(),
                packs.clone(),
            )
        } else {
            Scenery::default()
        };
        *slot = Some(Cache {
            path: path.to_owned(),
            edit,
            line,
            combined,
            revision,
            encoding,
            source,
            packs,
            content,
            spans,
            scene,
            actors,
            scenery,
        });
    }
}

pub(super) fn spawn<T: Send + Sync + 'static>(
    source: Weak<RwLock<Source>>,
    packs: Weak<ImagePackLibrary>,
    load: impl FnOnce(&Assets<'_>) -> Option<T> + Send + 'static,
) -> Arc<OnceLock<T>> {
    let result = Arc::new(OnceLock::new());
    let slot = Arc::downgrade(&result);
    rayon::spawn(move || {
        let active = || slot.strong_count() != 0;
        if !active() {
            return;
        }
        let source = source.upgrade();
        let packs = packs.upgrade();
        let assets = Assets {
            source: source.as_deref(),
            packs: packs.as_deref(),
            active: &active,
        };
        if let Some(scene) = load(&assets)
            && let Some(slot) = slot.upgrade()
        {
            let _ = slot.set(scene);
        }
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_rebind_positions_but_only_asset_changes_replace_the_job() {
        let mut preview = TilePreview::default();
        let session = WorkspaceSession::new();
        let mut ed = CodeEditor::new();
        let mut update = |text: &str| {
            ed.set_text(text.into(), false);
            let sections = ed.outline();
            preview.refresh(
                &session,
                "map/a.map",
                &ed,
                sections.iter().find(|s| s.norm == "extended tile").unwrap(),
                sections.iter().find(|s| s.norm == "tile"),
                false,
            );
            let cache = preview.cache.as_ref().unwrap();
            (Arc::downgrade(&cache.scene), cache.spans.clone())
        };
        let (first, _) = update("[tile] `a.til`\n[extended tile] `1.til` `2.til`");
        let (shifted, spans) =
            update("// changed\n[tile] `a.til`\n[extended tile]\n `1.til` `2.til`");
        assert!(first.ptr_eq(&shifted));
        assert_eq!(spans.unwrap()[0].start, Pos::new(3, 1));
        let (moved, _) = update(
            "[animation] `sky.ani` `[normal]` 0 0 12\n[tile] `a.til`\n[extended tile] `1.til` `2.til`",
        );
        assert!(first.ptr_eq(&moved));
        let (moved_again, _) = update(
            "[animation] `sky.ani` `[normal]` 20 -8 10\n[tile] `a.til`\n[extended tile] `1.til` `2.til`",
        );
        assert!(moved.ptr_eq(&moved_again));
        let (wider, _) = update("[tile] `a.til` `b.til`\n[extended tile] `1.til` `2.til`");
        assert!(!first.ptr_eq(&wider));
        let (changed, _) = update("[tile] `a.til` `b.til`\n[extended tile] `1.til` `3.til`");
        assert!(!wider.ptr_eq(&changed));
        assert!(
            update("[tile] `a.til` `b.til`\n[extended tile] `1.til`")
                .1
                .is_err()
        );
        assert!(update("[tile]\n[extended tile] `1.til`").1.is_err());
    }

    #[test]
    fn non_square_grid_draws_columns_but_keeps_script_order_for_selection() {
        let grid = Grid {
            columns: 3,
            rows: 2,
            remainder: 1,
            combined: false,
        };
        assert_eq!(
            [0, 1, 2, 3, 4, 5].map(|i| grid.paint_index(i)),
            [0, 3, 1, 4, 2, 5]
        );
    }
}

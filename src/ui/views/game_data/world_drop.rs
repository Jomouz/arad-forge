// SPDX-License-Identifier: GPL-3.0-only
use std::{
    cmp::{Ordering, Reverse},
    collections::HashMap,
};

use cpui::{Align, Scrollbar, Sort, SortDirection, Style, TableColumn, Ui};

use super::{
    Action, Arc, AtomicBool, RowIcons, RwLock, Source, WorkspaceSession, mpsc, short, weight_share,
};
use crate::core::game_data::{Detail, Document, DropBand, DropEdit, DropTable, GameIndex, View};
use crate::ui::views::row_icons::render_icon;

const DIALOG: &str = "world-drop-edit";
const UNKNOWN_ITEM: &str = "未识别物品";

type DropDocuments = Vec<(usize, Result<Document, String>)>;

struct PendingDrops {
    revision: u64,
    results: mpsc::Receiver<DropDocuments>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for PendingDrops {
    fn drop(&mut self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct DropRow {
    file: usize,
    band: usize,
    item: Option<usize>,
}

struct Filter {
    mode: usize,
    source: usize,
    level: String,
    item: String,
    pool: Option<DropRow>,
    sort: Option<Sort>,
}

struct Results {
    filter: Filter,
    rows: Vec<DropRow>,
    selected_index: Option<usize>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
enum Draft {
    Band {
        file: usize,
        band: Option<usize>,
        position: usize,
        level: String,
        gate: String,
    },
    Item {
        row: DropRow,
        id: String,
        weight: String,
        share: String,
    },
    Delete(DropRow),
}

struct DropDraft {
    original: Draft,
    input: Draft,
    // Reuse the loaded document. Row ordinals alone cannot identify duplicate
    // levels/items after undo, or even the same file after rebuilding the index.
    target: Arc<Document>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct RecoveredDrop {
    path: String,
    base: Vec<u8>,
    original: Draft,
    input: Draft,
}

#[derive(Default)]
pub(super) struct DropWorkspace {
    documents: Vec<Option<Result<Arc<Document>, String>>>,
    pending: Option<PendingDrops>,
    results: Option<Results>,
    mode: usize,
    source: usize,
    level: String,
    query: String,
    pool: Option<DropRow>,
    sorts: [Option<Sort>; 2],
    selected: Option<DropRow>,
    // Opening an unchanged form (including a delete confirmation) is not an edit.
    draft: Option<DropDraft>,
    applied_revision: Option<u64>,
}

impl DropWorkspace {
    pub(super) fn select_file(&mut self, index: &GameIndex, path: &str) -> bool {
        if let Some(pos) = index.drops.iter().position(|candidate| candidate == path) {
            self.source = pos + 1;
            self.pool = None;
            self.level.clear();
            self.query.clear();
            self.selected = None;
            self.results = None;
            true
        } else {
            false
        }
    }

    pub(super) fn dirty_draft(&self) -> Option<impl std::hash::Hash + '_> {
        let draft = self.draft.as_ref()?;
        (draft.original != draft.input).then_some((&draft.target.path, &draft.input))
    }

    pub(super) fn dirty_path(&self) -> Option<&str> {
        self.draft
            .as_ref()
            .filter(|d| d.original != d.input)
            .map(|d| d.target.path.as_str())
    }

    pub(super) fn pending_edit(&self) -> Result<Option<(&Document, DropEdit)>, String> {
        let Some(draft) = self.draft.as_ref().filter(|d| d.original != d.input) else {
            return Ok(None);
        };
        let (_, edit) = draft.input.edit(&draft.target);
        Ok(Some((&draft.target, edit?)))
    }

    pub(super) fn recovery_draft(&self) -> Option<RecoveredDrop> {
        let draft = self.draft.as_ref().filter(|d| d.original != d.input)?;
        Some(RecoveredDrop {
            path: draft.target.path.clone(),
            base: draft.target.original().to_vec(),
            original: draft.original.clone(),
            input: draft.input.clone(),
        })
    }

    pub(super) fn restore_draft(
        &mut self,
        session: &WorkspaceSession,
        recovered: RecoveredDrop,
    ) -> Result<(), String> {
        let src = session.source_clone().ok_or("封包不可用")?;
        let src = src.read().map_err(|_| "封包不可用")?;
        let target = Document::load_from_bytes(
            &src,
            &recovered.path,
            recovered.base,
            View::Drops,
            crate::core::game_data::ShopFormat::Auto,
        )?;
        self.draft = Some(DropDraft {
            original: recovered.original,
            input: recovered.input,
            target: Arc::new(target),
        });
        Ok(())
    }

    pub(super) fn invalidate(&mut self) {
        let draft = self.draft.take().filter(|d| d.original != d.input);
        *self = Self {
            draft,
            ..Self::default()
        };
    }

    pub(super) fn refresh(&mut self, index: &GameIndex, path: &str, revision: u64) {
        if let Some(file) = index.drops.iter().position(|candidate| candidate == path) {
            self.results = None;
            if self
                .draft
                .as_ref()
                .is_some_and(|d| d.target.path == path && d.original == d.input)
            {
                self.draft = None;
            }
            self.pending = None;
            if let Some(doc) = self.documents.get_mut(file) {
                *doc = None;
            }
            if self.applied_revision != Some(revision) {
                self.selected = self.selected.filter(|row| row.file != file);
                self.pool = self.pool.filter(|row| row.file != file);
            }
        } else if path.ends_with(".equ") || path.ends_with(".stk") {
            // Other incremental edits cannot affect item searches or name sorting.
            self.results = None;
        }
        self.applied_revision = None;
    }

    fn loaded(&self, file: usize) -> Option<&Arc<Document>> {
        self.documents.get(file)?.as_ref()?.as_ref().ok()
    }

    pub(super) fn document(&self, file: usize) -> Option<&Document> {
        self.loaded(file).map(Arc::as_ref)
    }

    fn install(&mut self, file: usize, result: Result<Document, String>) {
        let result = result.map(Arc::new);
        // Compare bytes once on reload, not every frame of a large drop table.
        if let (Some(draft), Ok(doc)) = (&mut self.draft, &result)
            && draft.target.path == doc.path
            && draft.target.original() == doc.original()
        {
            draft.original.set_file(file);
            draft.input.set_file(file);
            draft.target = Arc::clone(doc);
        }
        self.documents[file] = Some(result);
    }

    pub(super) fn clear_draft(&mut self, ui: &mut Ui<'_>) {
        self.draft = None;
        ui.close_dialog(DIALOG);
    }

    pub(super) fn applied(&mut self, ui: &mut Ui<'_>, file: usize, edit: DropEdit, revision: u64) {
        self.clear_draft(ui);
        self.applied_revision = Some(revision);
        self.selected = match edit {
            DropEdit::InsertBand { first, .. } => {
                self.mode = 1;
                self.source = file + 1;
                self.level.clear();
                self.query.clear();
                self.pool = None;
                let band = if first {
                    0
                } else {
                    self.table(file).map_or(0, |t| t.bands.len())
                };
                Some(DropRow {
                    file,
                    band,
                    item: None,
                })
            }
            DropEdit::UpdateBand { .. } | DropEdit::SetItem { item: Some(_), .. } => self.selected,
            DropEdit::RemoveBand { .. } => {
                self.pool = None;
                None
            }
            DropEdit::SetItem {
                band, item: None, ..
            } => {
                self.show_pool(file, band);
                let item = self.table(file).map(|t| t.bands[band].items.len());
                Some(DropRow { file, band, item })
            }
            DropEdit::RemoveItem { band, .. } => {
                if self
                    .table(file)
                    .is_some_and(|t| t.bands[band].items.len() == 1)
                {
                    self.mode = 1;
                    self.pool = None;
                    Some(DropRow {
                        file,
                        band,
                        item: None,
                    })
                } else {
                    None
                }
            }
        };
        ui.request_repaint();
    }

    fn table(&self, file: usize) -> Option<&DropTable> {
        match &self.document(file)?.detail {
            Detail::Drops(table) => Some(table),
            _ => None,
        }
    }

    fn band(&self, row: DropRow) -> &DropBand {
        &self.table(row.file).expect("displayed drop table").bands[row.band]
    }

    fn poll(&mut self, revision: u64) {
        // A worker can have observed intermediate bytes even when an undo
        // returned the history cursor to the previously rendered position.
        if self
            .pending
            .as_ref()
            .is_some_and(|p| p.revision != revision)
        {
            self.pending = None;
        }
        if let Some(pending) = &self.pending {
            match pending.results.try_recv() {
                Ok(results) => {
                    for (file, result) in results {
                        self.install(file, result);
                    }
                    self.results = None;
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    for doc in &mut self.documents {
                        if doc.is_none() {
                            *doc = Some(Err("掉落表读取中断".into()));
                        }
                    }
                    self.pending = None;
                    self.results = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn load(
        &mut self,
        ui: &mut Ui<'_>,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        idle: bool,
        revision: u64,
    ) {
        self.documents.resize_with(index.drops.len(), || None);
        self.poll(revision);
        if !idle || self.pending.is_some() {
            return;
        }
        let missing: Vec<_> = self
            .documents
            .iter()
            .enumerate()
            .filter(|(_, doc)| doc.is_none())
            .map(|(i, _)| (i, index.drops[i].clone()))
            .collect();
        if missing.is_empty() {
            return;
        }
        let (tx, results) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let source = Arc::clone(source);
        let waker = ui.waker();
        match std::thread::Builder::new()
            .name("pvf-world-drop".into())
            .spawn(move || {
                let mut loaded = Vec::with_capacity(missing.len());
                for (file, path) in missing {
                    let guard = source.read().unwrap_or_else(|e| e.into_inner());
                    if worker_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    loaded.push((file, Document::load(&guard, &path, View::Drops)));
                }
                if tx.send(loaded).is_ok() {
                    waker.wake();
                }
            }) {
            Ok(_) => {
                self.pending = Some(PendingDrops {
                    revision,
                    results,
                    cancelled,
                });
            }
            Err(_) => {
                for doc in &mut self.documents {
                    if doc.is_none() {
                        *doc = Some(Err("无法启动掉落表读取".into()));
                    }
                }
            }
        }
    }

    pub(super) fn render(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        row_icons: &mut RowIcons,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        can_write: bool,
    ) -> Option<Action> {
        let mut action = None;
        if index.drops.is_empty() {
            ui.text("当前 PVF 没有世界掉落表").muted();
            self.render_draft(ui, index, false, &mut action);
            return None;
        }
        self.load(ui, source, index, can_write, session.history.revision());
        self.toolbar(ui, index, can_write, &mut action);
        let width = ui.available_width();
        let scale = ui.theme().text_scale.max(1.0);
        let side = width >= 930.0 * scale;
        let panel_height = (ui.window_size().1 * 0.21).clamp(116.0, 180.0);
        let layout = if side { Style::row() } else { Style::column() };
        ui.container(layout.fill().min_h(0).gap(12)).children(|ui| {
            ui.column().fill().min_w(0).min_h(0).gap(8).children(|ui| {
                self.filters(ui, index);
                self.grid(ui, session, row_icons, index, can_write);
                self.status(ui, index, session.media.packs().is_some(), &mut action);
            });
            let panel = ui
                .column()
                .min_h(0)
                .p(if side { 12 } else { 6 })
                .gap(6)
                .rounded_md()
                .bg_surface();
            let panel = if side {
                panel
                    .w((width * 0.26).clamp(284.0 * scale, 340.0 * scale))
                    .h_fill()
            } else {
                panel.w_fill().h(panel_height)
            };
            panel.children(|ui| {
                if side {
                    ui.heading("掉落详情");
                }
                ui.scroll()
                    .fill()
                    .min_h(0)
                    .gap(8)
                    .scrollbar_gutter()
                    .children(|ui| {
                        self.inspector(ui, index, can_write, &mut action, side);
                    });
            });
        });
        self.render_draft(ui, index, can_write, &mut action);
        action
    }

    fn toolbar(
        &mut self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        can_write: bool,
        action: &mut Option<Action>,
    ) {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let previous = self.mode;
            ui.segmented(&mut self.mode).children(|g| {
                g.item(0, "掉落物品");
                g.item(1, "等级档位");
            });
            if self.mode != previous {
                if let Some(row) = &mut self.selected {
                    row.item = None;
                }
                self.pool = None;
            }
            let target = self
                .source
                .checked_sub(1)
                .or(self.selected.map(|row| row.file));
            let writable = |file| self.document(file).is_some_and(|doc| doc.editable);
            let writable_file = match target {
                Some(file) => Some(file).filter(|&file| writable(file)),
                None => (0..index.drops.len()).find(|&file| writable(file)),
            };
            if ui
                .button("新增档位")
                .primary()
                .small()
                .disabled(!can_write || writable_file.is_none())
                .clicked()
                && let Some(file) = writable_file
            {
                self.open(
                    ui,
                    Draft::Band {
                        file,
                        band: None,
                        position: usize::from(self.table(file).is_some_and(DropTable::can_append)),
                        level: String::new(),
                        gate: String::from("0"),
                    },
                );
            }
            ui.spacer();
            if ui
                .button("另存 PVF")
                .outline()
                .small()
                .disabled(
                    !can_write
                        || !self
                            .documents
                            .iter()
                            .flatten()
                            .any(|doc| doc.as_ref().is_ok_and(|doc| doc.editable)),
                )
                .clicked()
            {
                *action = Some(Action::SavePvf);
            }
        });
    }

    fn filters(&mut self, ui: &mut Ui<'_>, index: &GameIndex) {
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            let mut sources = Vec::with_capacity(index.drops.len() + 1);
            sources.push((0, "全部掉落表"));
            sources.extend(
                index
                    .drops
                    .iter()
                    .enumerate()
                    .map(|(i, path)| (i + 1, drop_name(path))),
            );
            let scale = ui.theme().text_scale.max(1.0);
            let previous = self.source;
            ui.select(&mut self.source, &sources)
                .w(126.0 * scale)
                .aria_label("掉落表");
            if previous != self.source {
                self.pool = None;
            }
            let previous_level = self.level.clone();
            ui.text_input(&mut self.level)
                .w(68.0 * scale)
                .placeholder("等级")
                .aria_label("筛选等级");
            if self.level != previous_level {
                self.pool = None;
            }
            ui.text_input(&mut self.query)
                .w_fill()
                .placeholder("物品名称、ID 或路径")
                .aria_label("筛选掉落物品");
            if ui
                .button("清除")
                .small()
                .ghost()
                .disabled(
                    self.source == 0
                        && self.level.is_empty()
                        && self.query.is_empty()
                        && self.pool.is_none(),
                )
                .clicked()
            {
                self.source = 0;
                self.level.clear();
                self.query.clear();
                self.pool = None;
            }
        });
        if let Some(row) = self.pool.filter(|row| self.table(row.file).is_some()) {
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text(format_args!(
                    "当前档位 · {} · Lv.{}",
                    drop_name(&index.drops[row.file]),
                    self.band(row).level
                ))
                .text_sm()
                .muted();
                if ui.button("返回档位").small().ghost().clicked() {
                    self.mode = 1;
                    self.pool = None;
                    self.selected = Some(row);
                }
            });
        }
    }

    fn grid(
        &mut self,
        ui: &mut Ui<'_>,
        session: &WorkspaceSession,
        row_icons: &mut RowIcons,
        index: &GameIndex,
        can_write: bool,
    ) {
        let level = self.level.trim();
        let item = self.query.trim();
        let sort = self.sorts[self.mode];
        let rebuild = self.results.as_ref().is_none_or(|r| {
            let filter = &r.filter;
            filter.mode != self.mode
                || filter.source != self.source
                || filter.level != level
                || filter.item != item
                || filter.pool != self.pool
                || filter.sort != sort
        });
        let mut results = if rebuild {
            let filter = Filter {
                mode: self.mode,
                source: self.source,
                level: level.into(),
                item: item.into(),
                pool: self.pool,
                sort,
            };
            let rows = self.project(&filter, index);
            let selected_index = self
                .selected
                .and_then(|selected| rows.iter().position(|&row| row == selected));
            let waiting_for_selection = self
                .selected
                .is_some_and(|row| self.documents[row.file].is_none());
            let selected_index = if waiting_for_selection {
                None
            } else {
                selected_index.or_else(|| (!rows.is_empty()).then_some(0))
            };
            Results {
                filter,
                rows,
                selected_index,
            }
        } else {
            self.results.take().expect("projection was computed")
        };
        let items = self.mode == 0;
        let scale = ui.theme().text_scale.max(1.0);
        let columns = drop_columns(items, ui.available_width(), scale);
        let mut sort = self.sorts[self.mode];
        let mut visible_icons = Vec::new();
        let icons = items && session.media.packs().is_some();
        let response =
            ui.key(("world-drop-grid", self.mode), |ui| {
                ui.table(&columns, results.rows.len())
                    .h_fill()
                    .scrollbar(Scrollbar::Auto)
                    .scrollbar_gutter()
                    .selected(&mut results.selected_index)
                    .sort(&mut sort)
                    .show(|row, i| {
                        let key = results.rows[i];
                        let band = self.band(key);
                        let name = drop_name(&index.drops[key.file]);
                        if let Some(item) = key.item {
                            let (id, weight) = band.items[item];
                            if let Some(entry) = index.item(id) {
                                let name = index.item_name(entry);
                                row.cell(|ui| {
                                    ui.row().w_fill().min_w(0).gap(6).items_center().children(
                                        |ui| {
                                            if icons {
                                                row_icons
                                                    .queue_visible(&mut visible_icons, &entry.path);
                                            }
                                            let bitmap = icons
                                                .then(|| row_icons.get(&entry.path))
                                                .flatten()
                                                .and_then(|preview| preview.bitmap.as_ref());
                                            render_icon(ui, bitmap, &entry.path);
                                            ui.text(name).w_fill().text_sm().truncate();
                                        },
                                    );
                                });
                                row.tooltip(format_args!("{name} · {id}\n{}", entry.path));
                            } else {
                                row.text(UNKNOWN_ITEM).text_sm().muted();
                            }
                            row.text(id).mono().text_sm();
                            if columns.len() >= 3 {
                                row.text(band.level).mono().text_sm();
                            }
                            if columns.len() >= 4 {
                                row.text(weight).mono().text_sm();
                            }
                            if columns.len() >= 5 {
                                row.text(drop_share(id, weight, band)).mono().text_sm();
                            }
                            if columns.len() >= 6 {
                                row.text(band.gate).mono().text_sm();
                            }
                            if columns.len() >= 7 {
                                row.text(name).text_sm().truncate();
                            }
                        } else {
                            row.text(band.level).mono().text_sm();
                            row.text(name).text_sm().truncate();
                            if columns.len() >= 3 {
                                row.text(band.gate).mono().text_sm();
                            }
                            if columns.len() >= 4 {
                                row.text(band.items.len()).mono().text_sm();
                            }
                            if columns.len() >= 5 {
                                row.text(band.total_weight).mono().text_sm();
                            }
                            row.tooltip(&index.drops[key.file]);
                        }
                    })
            });
        if icons {
            row_icons.collect_visible(visible_icons);
        }
        if results.selected_index.is_some()
            || !self
                .selected
                .is_some_and(|row| self.documents[row.file].is_none())
        {
            self.selected = results.selected_index.map(|i| results.rows[i]);
        }
        if response.sort_changed() {
            self.sorts[self.mode] = sort;
            ui.request_repaint();
        }
        if rebuild && let Some(i) = results.selected_index {
            ui.scroll_to_row(&response.response(), i);
        }
        if let Some(row) = response.activated().map(|i| results.rows[i]) {
            if let Some(item) = row.item {
                if can_write && self.document(row.file).is_some_and(|doc| doc.editable) {
                    let (id, weight) = self.band(row).items[item];
                    self.open(
                        ui,
                        Draft::Item {
                            row,
                            id: id.to_string(),
                            weight: weight.to_string(),
                            share: String::new(),
                        },
                    );
                } else {
                    ui.toast("当前掉落表不可编辑");
                }
            } else {
                self.show_pool(row.file, row.band);
                ui.request_repaint();
            }
        }
        self.results = Some(results);
    }

    fn project(&self, filter: &Filter, index: &GameIndex) -> Vec<DropRow> {
        let search = ItemSearch::new(&filter.item);
        let filter_items = !search.is_empty();
        let mut matching = HashMap::new();
        let mut is_match = |id| {
            !filter_items
                || *matching
                    .entry(id)
                    .or_insert_with(|| search.matches(id, index))
        };
        let level = filter.level.parse::<i32>().ok();
        let mut rows = Vec::new();
        for file in 0..self.documents.len() {
            if filter.source != 0 && filter.source != file + 1 {
                continue;
            }
            let Some(table) = self.table(file) else {
                continue;
            };
            for (band, pool) in table.bands.iter().enumerate() {
                let row = DropRow {
                    file,
                    band,
                    item: None,
                };
                if filter.pool.is_some_and(|selected| selected != row)
                    || (!filter.level.is_empty() && level != Some(pool.level))
                {
                    continue;
                }
                if filter.mode == 0 {
                    rows.extend(
                        pool.items
                            .iter()
                            .enumerate()
                            .filter_map(|(item, &(id, _))| {
                                is_match(id).then_some(DropRow {
                                    item: Some(item),
                                    ..row
                                })
                            }),
                    );
                } else if !filter_items || pool.items.iter().any(|&(id, _)| is_match(id)) {
                    rows.push(row);
                }
            }
        }
        if let Some(sort) = filter.sort {
            if filter.mode == 0 && sort.column == 0 {
                let name = |row: &DropRow| {
                    let id = self.band(*row).items[row.item.expect("item row")].0;
                    index
                        .item(id)
                        .map_or(UNKNOWN_ITEM, |entry| index.item_name(entry))
                };
                // Equal names retain source order. Resolve names once per row instead of per comparison.
                match sort.direction {
                    SortDirection::Ascending => rows.sort_by_cached_key(name),
                    SortDirection::Descending => rows.sort_by_cached_key(|row| Reverse(name(row))),
                }
            } else {
                rows.sort_unstable_by(|&a, &b| {
                    sort.order(self.compare(index, sort.column, a, b))
                        .then(a.cmp(&b))
                });
            }
        }
        rows
    }

    fn compare(&self, index: &GameIndex, column: usize, a: DropRow, b: DropRow) -> Ordering {
        let (left, right) = (self.band(a), self.band(b));
        let source = || drop_name(&index.drops[a.file]).cmp(drop_name(&index.drops[b.file]));
        if let (Some(i), Some(j)) = (a.item, b.item) {
            let (id_a, weight_a) = left.items[i];
            let (id_b, weight_b) = right.items[j];
            match column {
                1 => id_a.cmp(&id_b),
                2 => left.level.cmp(&right.level),
                3 => weight_a.cmp(&weight_b),
                4 => {
                    let a = i128::from(effective_weight(id_a, weight_a))
                        * i128::from(right.total_weight.max(1));
                    let b = i128::from(effective_weight(id_b, weight_b))
                        * i128::from(left.total_weight.max(1));
                    a.cmp(&b)
                }
                5 => left.gate.cmp(&right.gate),
                _ => source(),
            }
        } else {
            match column {
                0 => left.level.cmp(&right.level),
                1 => source(),
                2 => left.gate.cmp(&right.gate),
                3 => left.items.len().cmp(&right.items.len()),
                _ => left.total_weight.cmp(&right.total_weight),
            }
        }
    }

    fn status(
        &self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        has_packs: bool,
        action: &mut Option<Action>,
    ) {
        let shown = self
            .results
            .as_ref()
            .map_or(0, |results| results.rows.len());
        let noun = if self.mode == 0 {
            "条物品记录"
        } else {
            "个档位"
        };
        ui.row().w_fill().gap(8).items_center().children(|ui| {
            ui.text(format_args!("{shown} {noun}")).text_sm().muted();
            if self.documents.iter().any(Option::is_none) {
                ui.text(if self.pending.is_some() {
                    "正在读取掉落表…"
                } else {
                    "等待封包操作完成…"
                })
                .text_sm()
                .muted();
            } else if shown == 0 {
                ui.text("没有匹配记录").text_sm().muted();
            }
            ui.spacer();
            let mut issues = self
                .documents
                .iter()
                .zip(&index.drops)
                .enumerate()
                .filter(|(i, _)| self.source == 0 || self.source == i + 1)
                .filter_map(|(_, (doc, path))| match doc.as_ref()? {
                    Err(err) => Some(format!("{} · {err}", short(path))),
                    Ok(doc) => match &doc.detail {
                        Detail::Drops(table) if table.skipped_records > 0 => Some(format!(
                            "{} · {} 个档位格式未识别",
                            short(path),
                            table.skipped_records
                        )),
                        _ => None,
                    },
                })
                .peekable();
            if issues.peek().is_some() {
                ui.text("部分档位无法读取")
                    .text_sm()
                    .tooltip(issues.collect::<Vec<_>>().join("\n"));
            }
            if self.mode == 0
                && shown > 0
                && !has_packs
                && ui
                    .button("指定 ImagePacks2…")
                    .small()
                    .ghost()
                    .tooltip("选择与 PVF 对应的客户端资源目录以显示掉落物品图标")
                    .clicked()
            {
                *action = Some(Action::ChooseImagePacks);
            }
        });
    }

    fn inspector(
        &mut self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        can_write: bool,
        action: &mut Option<Action>,
        side: bool,
    ) {
        if !side && self.selected.is_none() && self.pool.is_none() {
            ui.heading("掉落详情");
        }
        let row = self
            .selected
            .or(self.pool)
            .filter(|row| self.table(row.file).is_some());
        let current_file = row
            .map(|row| row.file)
            .or_else(|| self.source.checked_sub(1));
        let Some(file) = current_file else {
            ui.text("选择一个档位或物品以查看详情").muted().text_sm();
            return;
        };
        let path = &index.drops[file];
        let mut source = |ui: &mut Ui<'_>| {
            ui.text(path)
                .w_fill()
                .text_sm()
                .mono()
                .truncate()
                .tooltip(path);
            if ui.button("打开源脚本").small().ghost().clicked() {
                *action = Some(Action::Source(path.clone()));
            }
        };
        if side {
            source(ui);
        } else {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if row.is_some() {
                    ui.heading("掉落详情");
                }
                source(ui);
            });
        }
        let Some(row) = row else { return };
        let band = self.band(row);
        let level = band.level;
        let gate = band.gate;
        let count = band.items.len();
        let writable = can_write && self.document(file).is_some_and(|doc| doc.editable);
        if let Some(item) = row.item {
            let (id, weight) = band.items[item];
            let fraction = drop_share(id, weight, band);
            let entry = index.item(id);
            let name = entry.map_or(UNKNOWN_ITEM, |e| index.item_name(e));
            if side {
                ui.heading(name).line_clamp(2).tooltip(name);
            }
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                if !side {
                    ui.heading(name).w_fill().truncate().tooltip(name);
                }
                if ui
                    .button("编辑物品")
                    .small()
                    .outline()
                    .disabled(!writable)
                    .clicked()
                {
                    self.open(
                        ui,
                        Draft::Item {
                            row,
                            id: id.to_string(),
                            weight: weight.to_string(),
                            share: String::new(),
                        },
                    );
                }
                if ui
                    .button("删除物品")
                    .small()
                    .ghost()
                    .disabled(!writable)
                    .clicked()
                {
                    self.open(ui, Draft::Delete(row));
                }
                if !side
                    && let Some(entry) = entry
                    && ui.button("打开物品图鉴").small().ghost().clicked()
                {
                    *action = Some(Action::Item(entry.path.clone()));
                }
            });
            ui.text(format_args!("ID {id}  ·  权重 {weight}  ·  {fraction}"))
                .text_sm();
            if side
                && let Some(entry) = entry
                && ui.button("打开物品图鉴").small().ghost().clicked()
            {
                *action = Some(Action::Item(entry.path.clone()));
            }
            ui.separator();
        }
        ui.heading(format_args!("等级 {level}"));
        ui.text(format_args!("触发值 {gate}  ·  {count} 条物品记录"))
            .text_sm();
        ui.flow().w_fill().gap(6).children(|ui| {
            if ui
                .button("编辑档位")
                .small()
                .outline()
                .disabled(!writable)
                .clicked()
            {
                self.open(
                    ui,
                    Draft::Band {
                        file,
                        band: Some(row.band),
                        position: 0,
                        level: level.to_string(),
                        gate: gate.to_string(),
                    },
                );
            }
            if ui
                .button("新增物品")
                .small()
                .outline()
                .disabled(!writable)
                .clicked()
            {
                self.open(
                    ui,
                    Draft::Item {
                        row: DropRow { item: None, ..row },
                        id: String::new(),
                        weight: String::from("0"),
                        share: String::new(),
                    },
                );
            }
            if self.mode == 1
                && ui
                    .button("删除档位")
                    .small()
                    .ghost()
                    .disabled(!writable)
                    .clicked()
            {
                self.open(ui, Draft::Delete(row));
            }
        });
        if self.pool.is_none() && ui.button("查看该档位全部物品").small().ghost().clicked()
        {
            self.show_pool(file, row.band);
            ui.request_repaint();
        }
        if !self.document(file).is_some_and(|doc| doc.editable) {
            ui.text("此表为只读").text_sm().muted();
        }
    }

    fn show_pool(&mut self, file: usize, band: usize) {
        self.mode = 0;
        self.source = file + 1;
        self.level.clear();
        self.query.clear();
        self.pool = Some(DropRow {
            file,
            band,
            item: None,
        });
        self.selected = None;
    }

    fn open(&mut self, ui: &mut Ui<'_>, draft: Draft) {
        if self.dirty_draft().is_some() {
            return;
        }
        let Some(target) = self.loaded(draft.file()).cloned() else {
            return;
        };
        self.draft = Some(DropDraft {
            original: draft.clone(),
            input: draft,
            target,
        });
        ui.open_dialog(DIALOG);
    }

    fn render_draft(
        &mut self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        can_write: bool,
        action: &mut Option<Action>,
    ) {
        let Some(DropDraft {
            original,
            input: mut draft,
            mut target,
        }) = self.draft.take()
        else {
            ui.close_dialog(DIALOG);
            return;
        };
        if !ui.is_dialog_open(DIALOG) {
            if original == draft {
                return;
            }
            ui.open_dialog(DIALOG);
        }
        let bound = self
            .loaded(draft.file())
            .is_some_and(|current| Arc::ptr_eq(current, &target));
        let title = match &draft {
            Draft::Band { band: Some(_), .. } => "编辑掉落档位",
            Draft::Band { .. } => "新增掉落档位",
            Draft::Item { row, .. } if row.item.is_some() => "编辑掉落物品",
            Draft::Item { .. } => "新增掉落物品",
            Draft::Delete(row) if row.item.is_some() => "删除掉落物品",
            Draft::Delete(_) => "删除掉落档位",
        };
        let mut cancelled = false;
        let width = (ui.window_size().0 - 56.0).clamp(200.0, 390.0);
        ui.dialog(DIALOG).title(title).children(|ui| {
            ui.column().w(width).gap(10).children(|ui| {
                match &mut draft {
                    Draft::Band {
                        file,
                        band,
                        position,
                        level,
                        gate,
                    } => {
                        if band.is_none() && bound {
                            let options: Vec<_> = index
                                .drops
                                .iter()
                                .enumerate()
                                .filter(|(i, _)| self.document(*i).is_some_and(|doc| doc.editable))
                                .map(|(i, path)| (i, drop_name(path)))
                                .collect();
                            let previous = *file;
                            ui.select(file, &options).w_fill().aria_label("目标掉落表");
                            if previous != *file
                                && let Some(doc) = self.loaded(*file)
                            {
                                target = Arc::clone(doc);
                            }
                            let positions = if self.table(*file).is_some_and(DropTable::can_append)
                            {
                                &[(0, "表首插入"), (1, "表尾插入")][..]
                            } else {
                                *position = 0;
                                &[(0, "表首插入")][..]
                            };
                            ui.select(position, positions)
                                .w_fill()
                                .aria_label("插入位置");
                        }
                        input(ui, "等级", level);
                        input(ui, "触发值", gate);
                    }
                    Draft::Item {
                        id,
                        weight,
                        share,
                        row,
                    } => {
                        input(ui, "物品 ID", id);
                        if let Ok(id) = id.trim().parse::<i32>()
                            && id > 0
                        {
                            ui.text(
                                index.item(id).map_or("物品 ID 未收录于图鉴", |entry| {
                                    index.item_name(entry)
                                }),
                            )
                            .text_sm()
                            .muted()
                            .truncate();
                        }
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text("池内占比").text_sm().w(64);
                            ui.text_input(share).w_fill().aria_label("池内占比");
                            ui.text("%").text_sm();
                        });
                        let mut shown = if share.trim().is_empty() {
                            weight.clone()
                        } else {
                            parse_share(share, other_weight(&target, row.band, row.item))
                                .map(|w| w.to_string())
                                .unwrap_or_default()
                        };
                        let before = shown.clone();
                        input(ui, "物品权重", &mut shown);
                        if shown != before {
                            *weight = shown;
                            share.clear();
                        }
                    }
                    Draft::Delete(row) => {
                        let band = self.band(*row);
                        if let Some(item) = row.item {
                            let (id, _) = band.items[item];
                            ui.text(format_args!("从等级 {} 移除物品 ID {id}？", band.level));
                        } else {
                            ui.text(format_args!(
                                "移除等级 {} 的档位及其 {} 条物品记录？",
                                band.level,
                                band.items.len()
                            ));
                        }
                    }
                }
                let (file, edit) = draft.edit(&target);
                if let Ok(DropEdit::SetItem {
                    band, item, weight, ..
                }) = &edit
                {
                    let other = other_weight(&target, *band, *item);
                    ui.text(format!(
                        "权重 {weight}  ·  池内占比 {}",
                        weight_share(i64::from(*weight), other + i64::from(*weight))
                    ))
                    .text_sm();
                }
                ui.text(&target.path).text_sm().muted().mono().truncate();
                if !bound {
                    ui.text(if self.documents.get(file).is_some_and(Option::is_none) {
                        "正在核对掉落表，草稿已保留。"
                    } else {
                        "掉落表已变更或不可用，草稿仅供核对。"
                    })
                    .text_sm();
                }
                if let Err(error) = edit {
                    ui.text(error).text_sm().muted();
                }
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancelled = true;
                        ui.close_dialog(DIALOG);
                    }
                    let label = if matches!(draft, Draft::Delete(_)) {
                        "确认删除"
                    } else {
                        "应用修改"
                    };
                    let button = ui
                        .button(label)
                        .disabled(!can_write || !bound || !target.editable || edit.is_err());
                    let button = if matches!(draft, Draft::Delete(_)) {
                        button.danger()
                    } else {
                        button.primary()
                    };
                    if button.clicked()
                        && let Ok(edit) = edit
                    {
                        *action = Some(Action::EditDrop(file, edit));
                    }
                });
            });
        });
        if !cancelled && !ui.dialog_dismissed(DIALOG) {
            self.draft = Some(DropDraft {
                original,
                input: draft,
                target,
            });
        }
    }
}

impl Draft {
    fn set_file(&mut self, new_file: usize) {
        match self {
            Self::Band { file, .. } => *file = new_file,
            Self::Item { row, .. } | Self::Delete(row) => row.file = new_file,
        }
    }

    fn file(&self) -> usize {
        match self {
            Self::Band { file, .. } => *file,
            Self::Item { row, .. } | Self::Delete(row) => row.file,
        }
    }

    fn edit(&self, target: &Document) -> (usize, Result<DropEdit, &'static str>) {
        match self {
            Self::Band {
                file,
                band,
                position,
                level,
                gate,
            } => {
                let numbers = parse_number(level, 0).zip(parse_number(gate, 0));
                (
                    *file,
                    numbers
                        .map(|(level, gate)| match *band {
                            Some(band) => DropEdit::UpdateBand { band, level, gate },
                            None => DropEdit::InsertBand {
                                first: *position == 0,
                                level,
                                gate,
                            },
                        })
                        .ok_or("等级和触发值须为非负整数"),
                )
            }
            Self::Item {
                row,
                id,
                weight,
                share,
            } => {
                let numbers = parse_number(id, 1)
                    .ok_or("请输入正整数物品 ID")
                    .and_then(|id| {
                        if share.trim().is_empty() {
                            parse_number(weight, 0).ok_or("物品权重应为非负整数")
                        } else {
                            parse_share(share, other_weight(target, row.band, row.item))
                        }
                        .map(|weight| (id, weight))
                    });
                (
                    row.file,
                    numbers.map(|(id, weight)| DropEdit::SetItem {
                        band: row.band,
                        item: row.item,
                        id,
                        weight,
                    }),
                )
            }
            Self::Delete(row) => (
                row.file,
                Ok(match row.item {
                    Some(item) => DropEdit::RemoveItem {
                        band: row.band,
                        item,
                    },
                    None => DropEdit::RemoveBand { band: row.band },
                }),
            ),
        }
    }
}

#[derive(Default)]
struct ItemSearch {
    ids: std::collections::HashSet<i32>,
    names: Vec<String>,
}

impl ItemSearch {
    fn new(query: &str) -> Self {
        let mut search = Self::default();
        for part in query
            .split([',', '，', ';', '；', '、', '\n', '\t'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if part
                .split_whitespace()
                .all(|word| word.parse::<i32>().is_ok())
            {
                search.ids.extend(
                    part.split_whitespace()
                        .filter_map(|word| word.parse::<i32>().ok()),
                );
            } else {
                search.names.push(part.to_lowercase());
            }
        }
        search
    }

    fn is_empty(&self) -> bool {
        self.ids.is_empty() && self.names.is_empty()
    }

    fn matches(&self, id: i32, index: &GameIndex) -> bool {
        self.ids.contains(&id)
            || (!self.names.is_empty()
                && index.item(id).is_some_and(|entry| {
                    let name = index.item_name(entry).to_lowercase();
                    self.names
                        .iter()
                        .any(|part| name.contains(part) || entry.path.contains(part))
                }))
    }
}

fn other_weight(target: &Document, band: usize, item: Option<usize>) -> i64 {
    let Detail::Drops(table) = &target.detail else {
        unreachable!()
    };
    let pool = &table.bands[band];
    pool.total_weight
        - item.map_or(0, |i| {
            let (id, w) = pool.items[i];
            i64::from(effective_weight(id, w))
        })
}

fn parse_share(value: &str, other: i64) -> Result<i32, &'static str> {
    let percent = value.trim().strip_suffix(['%', '％']).unwrap_or(value);
    let p = percent
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|p| (0.0..=100.0).contains(p))
        .ok_or("池内占比应在 0% 至 100% 之间")?;
    if p == 0.0 {
        return Ok(0);
    }
    if other == 0 {
        return if p == 100.0 {
            Ok(1)
        } else {
            Err("其余权重为零，池内占比只能为 0% 或 100%")
        };
    }
    if p == 100.0 {
        return Err("其他物品仍有权重，无法设为 100%");
    }
    let weight = (other as f64 * p / (100.0 - p)).round();
    if !(1.0..=i32::MAX as f64).contains(&weight) {
        return Err("占比超出可用整数权重范围");
    }
    Ok(weight as i32)
}

fn parse_number(value: &str, min: i32) -> Option<i32> {
    value.trim().parse().ok().filter(|&value| value >= min)
}

fn drop_name(path: &str) -> &str {
    match path {
        "etc/worlddrop.etc" => "普通世界掉落",
        "etc/worlddropnetcafe.etc" => "网吧掉落",
        "etc/worlddroppcroom.etc" => "网吧掉落（PC 房）",
        "etc/worlddroppcroom2.etc" => "网吧掉落（PC 房 2）",
        "etc/worlddropwararea.etc" => "战争区域掉落",
        "etc/worlddropwarareapcroom.etc" => "战争区域网吧掉落",
        "event/eventworlddrop.etc" => "活动世界掉落",
        _ => short(path),
    }
}

// Keep a stable prefix at every width so a resize cannot reinterpret a sort
// key. The flexible column gets the first allocation, not the last few pixels.
fn drop_columns(items: bool, width: f32, scale: f32) -> Vec<TableColumn<'static>> {
    let number = |title, width: f32| {
        TableColumn::new(title)
            .w(width * scale)
            .align(Align::Center)
            .sortable()
            .resizable()
    };
    let name = |title| TableColumn::new(title).sortable().resizable();
    let (mut columns, fixed) = if items {
        (vec![name("物品名称"), number("物品 ID", 88.0)], 88.0)
    } else {
        (vec![number("等级", 68.0), name("来源表")], 68.0)
    };
    // Cell gaps, outer padding and scrollbar gutter are logical pixels.
    let mut remaining = width - (180.0 + fixed) * scale - 54.0;
    let rest = if items {
        &[
            ("等级", 64.0),
            ("权重", 82.0),
            ("池内占比", 108.0),
            ("触发值", 82.0),
            ("来源表", 126.0),
        ][..]
    } else {
        &[("触发值", 96.0), ("物品数", 96.0), ("总权重", 112.0)][..]
    };
    for &(title, width) in rest {
        remaining -= width * scale + 12.0;
        if remaining < 0.0 {
            break;
        }
        columns.push(if title == "来源表" {
            name(title).w(width * scale)
        } else {
            number(title, width)
        });
    }
    columns
}

fn effective_weight(id: i32, weight: i32) -> i32 {
    if id > 0 { weight.max(0) } else { 0 }
}

fn drop_share(id: i32, weight: i32, band: &DropBand) -> String {
    weight_share(i64::from(effective_weight(id, weight)), band.total_weight)
}

fn input(ui: &mut Ui<'_>, label: &str, value: &mut String) {
    ui.row().w_fill().gap(8).items_center().children(|ui| {
        ui.text(label).text_sm().w(64);
        ui.text_input(value).w_fill().aria_label(label);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    };
    use crate::{service::UserPrefs, ui::AradForgeApp};
    use cpui::{Context, Offscreen, TextScale};

    #[test]
    fn share_converts_against_other_items_only() {
        assert_eq!(parse_share("10", 900), Ok(100));
        assert_eq!(parse_share("12.5", 700), Ok(100));
        assert_eq!(parse_share("25%", 300), Ok(100));
        assert_eq!(parse_share("12.5％", 700), Ok(100));
        assert_eq!(parse_share("0", 0), Ok(0));
        assert_eq!(parse_share("100", 0), Ok(1));
        for (input, other) in [
            ("50%", 0),
            ("100%", 1),
            ("NaN%", 100),
            ("99%", i64::MAX),
            ("0.01%", 1),
        ] {
            assert!(parse_share(input, other).is_err());
        }
    }

    #[test]
    fn stale_drop_worker_cannot_install_intermediate_results_after_undo() {
        let (tx, results) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut workspace = DropWorkspace {
            documents: vec![None],
            pending: Some(PendingDrops {
                revision: 3,
                results,
                cancelled: cancelled.clone(),
            }),
            ..DropWorkspace::default()
        };
        assert!(tx.send(vec![(0, Err("stale".into()))]).is_ok());
        workspace.poll(5);
        assert!(workspace.documents[0].is_none());
        assert!(workspace.pending.is_none());
        assert!(cancelled.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn large_text_keeps_world_drop_names_in_the_grid_at_minimum_size() {
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"drop-layout".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("stackable/stackable.lst", b"123456\t`test.stk`\n"),
                (
                    "stackable/test.stk",
                    "[name]\n`测试掉落物品名称`\n".as_bytes(),
                ),
                (
                    "etc/worlddrop.etc",
                    b"[world drop]\n5\t2400\t123456\t800\t-1\n[/world drop]\n",
                ),
            ],
        ));
        let index = GameIndex::build(&source);
        let drops = Document::load(&source, &index.drops[0], View::Drops).unwrap();
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(source);
        app.game_data.index = Some(index);
        app.game_data.open = true;
        app.game_data.location.mode = 1;
        app.game_data.drops.documents = vec![Some(Ok(Arc::new(drops)))];
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
        ctx.frame(&mut target, &mut app);
        ctx.set_text_scale(TextScale::Fixed(1.5));
        for _ in 0..3 {
            ctx.frame(&mut target, &mut app);
        }
        let tree = ctx.accessibility();
        let rect = |text: &str| {
            tree.nodes
                .iter()
                .find_map(|(_, n)| {
                    (n.label() == Some(text) || n.value() == Some(text))
                        .then(|| n.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("missing {text}"))
        };
        let name = rect("测试掉落物品名称");
        let id = rect("物品 ID");
        let details = rect("掉落详情");
        assert!(
            name.y0 >= id.y1 && name.y1 <= details.y0,
            "{name:?} {id:?} {details:?}"
        );
        assert!(
            name.x1 - name.x0 >= 145.0 && name.x1 <= id.x0,
            "{name:?} {id:?}"
        );
        assert!(rect("编辑物品").y1 <= 620.0);
        assert!(rect("权重").x1 <= 960.0);
    }
}

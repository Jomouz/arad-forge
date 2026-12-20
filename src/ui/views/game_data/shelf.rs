// SPDX-License-Identifier: GPL-3.0-only
use std::time::Duration;

use super::*;
use crate::core::game_data::{Shop, ShopTab};
use crate::core::media::{DecodedImage, ImagePackLibrary};

mod catalog;
pub(super) use catalog::Catalog;

#[derive(Default)]
pub(super) struct Selection {
    rows: std::collections::BTreeSet<usize>,
    anchor: Option<usize>,
}

impl Selection {
    // No anchor means the default slot from navigation. An empty selection
    // with an anchor means the user explicitly toggled off the last item.
    fn cleared(&self) -> bool {
        self.rows.is_empty() && self.anchor.is_some()
    }

    fn click(&mut self, ui: &mut Ui<'_>, i: usize, valid: impl Fn(usize) -> bool) {
        let start = if ui.input().shift {
            self.anchor.unwrap_or(i)
        } else {
            i
        };
        let mut rows = if ui.input().command {
            self.rows.clone()
        } else {
            Default::default()
        };
        if ui.input().command && !ui.input().shift && rows.contains(&i) {
            rows.remove(&i);
        } else {
            for pos in start.min(i)..=start.max(i) {
                if valid(pos) {
                    rows.insert(pos);
                }
                if rows.len() > 512 {
                    ui.toast("每次最多选择 512 件");
                    return;
                }
            }
        }
        self.rows = rows;
        self.anchor = Some(start);
    }
}

struct ShelfDrag {
    path: String,
    tab: usize,
    // A stock drag swaps slots; a catalog drag only writes the destination.
    index: Option<usize>,
    id: i32,
    batch: Vec<i32>,
    revision: HistoryPosition,
    format: ShopFormat,
}

impl ShelfDrag {
    fn new(state: &GameDataUi, index: Option<usize>, id: i32) -> Self {
        Self {
            path: state.location.path.clone(),
            tab: state.location.sub,
            index,
            id,
            batch: Vec::new(),
            revision: state.revision,
            format: state.location.shop_format,
        }
    }

    fn belongs_to(&self, state: &GameDataUi, tab: &ShopTab) -> bool {
        self.path == state.location.path
            && self.tab == state.location.sub
            && self.revision == state.revision
            && self.format == state.location.shop_format
            && self
                .index
                .is_none_or(|i| tab.slots.get(i).is_some_and(|(id, _)| *id == self.id))
    }
}

struct ShelfLayout {
    rows: usize,
    pitch: f32,
    artwork: Option<Bitmap>,
    label: &'static str,
}

const COLUMNS: usize = 7;
const WINDOW_COMMON: &str = "sprite/interface/windowcommon.img";
const CELL_FRAME: usize = 57;
const CELL_SIZE: usize = 30;

pub(super) struct ShelfTile {
    image: DecodedImage,
    client_rows: Option<usize>,
}

impl ShelfTile {
    fn read(packs: &ImagePackLibrary) -> Option<Self> {
        let frame = packs
            .decode_img_frame(WINDOW_COMMON, CELL_FRAME, true)
            .ok()?;
        let image = frame.image;
        if frame.requested_frame != CELL_FRAME
            || (image.width, image.height) != (CELL_SIZE as u32, CELL_SIZE as u32)
        {
            return None;
        }
        // The frame is shared across releases. Require a known asset revision when
        // inferring the layout without a matching PVF revision.
        let client_rows = match (frame.total_frames, crc32fast::hash(&image.rgba)) {
            (148 | 313 | 371, 0x38EF_E370) => Some(7),
            _ => None,
        };
        Some(Self { image, client_rows })
    }

    fn row(&self) -> Option<Bitmap> {
        let mut row = Vec::with_capacity(CELL_SIZE * CELL_SIZE * 4 * COLUMNS);
        for scanline in self.image.rgba.as_chunks::<{ CELL_SIZE * 4 }>().0 {
            for _ in 0..COLUMNS {
                row.extend_from_slice(scanline);
            }
        }
        Bitmap::from_rgba((CELL_SIZE * COLUMNS) as u32, CELL_SIZE as u32, row)
    }
}

impl GameDataUi {
    pub(super) fn shelf(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        row_icons: &mut RowIcons,
        index: &GameIndex,
        shop: &Shop,
        writable: bool,
    ) -> Option<Action> {
        let tab = &shop.tabs[self.location.sub];
        let mut visible = Vec::new();
        let mut layout = self.shelf_layout(session, shop, index.shop_rows);
        let scale = ui.theme().text_scale.max(1.0);
        let width = COLUMNS as f32 * layout.pitch + 16.0;
        let wide = ui.available_width() >= width + 12.0 + 260.0 * scale;
        let reserve = 338.0 + 175.0 * (scale - 1.0) + if shop.tabs.len() > 1 { 78.0 } else { 0.0 };
        let available = (ui.window_size().1 - reserve).max(0.0);
        let total = (tab.slots.len() + usize::from(tab.can_append()))
            .div_ceil(COLUMNS)
            .max(layout.rows);
        if wide && self.shelf_profile == 0 && !shop.kind.contains("disjoint") {
            layout.rows = ((available / layout.pitch) as usize).clamp(layout.rows, total);
        }
        let last_row = total - layout.rows;
        self.location.shelf_row = self.location.shelf_row.min(last_row);
        self.location.selected = self.location.selected.min(if tab.can_remove() {
            tab.slots.len()
        } else {
            (total * COLUMNS - 1).min(tab.slots.len() + 48)
        });
        ui.flow().w_fill().items_center().gap(10).children(|ui| {
            ui.heading("在售商品");
            let invalid = tab
                .slots
                .iter()
                .enumerate()
                .filter(|(_, (id, _))| *id > 0 && index.item(*id).is_none())
                .map(|(i, _)| i);
            let count = invalid.clone().count();
            if count > 0
                && ui
                    .button(format!("未注册 {count}"))
                    .danger()
                    .small()
                    .tooltip("定位下一个未在物品列表中登记的编号")
                    .clicked()
            {
                let i = invalid
                    .clone()
                    .find(|&i| i > self.location.selected)
                    .or_else(|| invalid.into_iter().next())
                    .unwrap();
                self.location.selected = i;
                self.location.shelf_row = (i / COLUMNS).min(last_row);
                self.shelf_restore = true;
                self.shop_picker = None;
                self.stock_selection = Selection::default();
            }
            ui.text(format!(
                "{} 件 · {} × {} · {}",
                tab.slots.iter().filter(|(id, _)| *id > 0).count(),
                COLUMNS,
                layout.rows,
                layout.label
            ))
            .muted()
            .text_sm();
            ui.spacer();
            if !shop.kind.contains("disjoint") {
                ui.select(
                    &mut self.shelf_profile,
                    &[(0, "自适应"), (1, "7 列 × 6 行"), (2, "7 列 × 7 行")],
                )
                .w(122)
                .aria_label("客户端货架布局");
            }
            if writable && tab.can_append() && ui.button("添加商品").small().outline().clicked()
            {
                self.location.selected = tab.slots.len();
                self.stock_selection = Selection::default();
                self.location.shelf_row = last_row;
                self.shelf_restore = true;
                self.shop_picker = Some(ShopPicker::default());
            }
        });

        let mut result = None;
        let mut content = |ui: &mut Ui<'_>| {
            ui.column().w(width).gap(6).children(|ui| {
                // Keep the bitmap pitch independent of text scaling. The list
                // supplies wheel, thumb drag, clipping and row virtualization.
                let grid_theme = cpui::Theme {
                    text_scale: 1.0,
                    ..ui.theme()
                };
                let mut edge = None;
                let list = ui.with_theme(grid_theme, |ui| {
                    ui.list(total)
                        .row_height(layout.pitch)
                        .h(layout.pitch * layout.rows as f32)
                        .scrollbar(Scrollbar::Auto)
                        .scrollbar_gutter()
                        .snap_start()
                        .show(|ui, row| {
                            if let Some(edit) = self.shelf_row(
                                ui,
                                session,
                                index,
                                tab,
                                &layout,
                                row * COLUMNS,
                                writable,
                                row_icons,
                                &mut visible,
                                &mut edge,
                            ) {
                                result = Some(edit);
                            }
                        })
                });
                if std::mem::take(&mut self.shelf_restore) {
                    ui.set_top_row(&list, self.location.shelf_row, 0.0);
                } else {
                    self.location.shelf_row = ui.top_row(&list).0.min(last_row);
                }
                if last_row > 0 {
                    let first = self.location.shelf_row;
                    self.shelf_navigation(ui, tab, first, first + layout.rows, last_row, edge);
                    if first != self.location.shelf_row {
                        ui.set_top_row(&list, self.location.shelf_row, 0.0);
                    }
                }
            });
            ui.column().w_fill().min_w(0).gap(10).children(|ui| {
                ui.row()
                    .w_fill()
                    .min_h(34)
                    .items_center()
                    .gap(10)
                    .children(|ui| {
                        if self.stock_selection.cleared() {
                            ui.text("未选择货架格位").muted();
                            return;
                        }
                        if let Some(bitmap) = tab
                            .slots
                            .get(self.location.selected)
                            .and_then(|(id, _)| self.shop_bitmap(session, *id))
                        {
                            preview_bitmap(ui, &bitmap, 34.0, "商品图标");
                        }
                        ui.text(format!(
                            "第 {} 格 · 第 {} 行 / 第 {} 列",
                            self.location.selected + 1,
                            self.location.selected / COLUMNS + 1,
                            self.location.selected % COLUMNS + 1
                        ))
                        .text_sm()
                        .muted();
                    });
                let inspected = if self.stock_selection.cleared() {
                    None
                } else if self.stock_selection.rows.len() > 1 {
                    let count = self.stock_selection.rows.len();
                    ui.flow().gap(6).children(|ui| {
                        if ui.button("复制所选 ID").small().clicked() {
                            self.copy_stock(ui, tab);
                        }
                        if ui.button("取消多选").small().ghost().clicked() {
                            self.stock_selection = Selection::default();
                        }
                        (writable
                            && ui
                                .button(format!("批量移除 {count} 件"))
                                .small()
                                .danger()
                                .clicked())
                        .then(|| self.remove_stock())
                    })
                } else if self.shop_picker.is_some() && writable {
                    self.shop_search(ui, index, tab, writable)
                } else {
                    self.shop_slot(ui, index, tab, writable)
                };
                result = result.take().or(inspected);
                if self.shop_picker.is_none() {
                    ui.separator();
                    let h = if wide {
                        (available - 206.0 * scale).max(118.0)
                    } else {
                        196.0
                    };
                    let edit = self.catalog(ui, row_icons, index, tab, writable, h);
                    result = result.take().or(edit);
                }
            });
        };
        if wide {
            ui.row()
                .w_fill()
                .items_start()
                .gap(12)
                .children(&mut content);
        } else {
            ui.column().w_fill().gap(10).children(&mut content);
        }
        row_icons.collect_visible(visible);
        if let Some(drag) = ui
            .drag_payload::<ShelfDrag>()
            .filter(|drag| drag.belongs_to(self, tab))
        {
            let id = drag.id;
            let count = drag.batch.len();
            let bitmap = self
                .shop_bitmap(session, id)
                .or_else(|| row_icons.get(&index.item(id)?.path)?.bitmap.clone());
            ui.drag_preview(|ui| {
                ui.row().items_center().gap(6).children(|ui| {
                    if let Some(bitmap) = &bitmap {
                        preview_bitmap(ui, bitmap, 26.0, "正在移动的商品");
                    }
                    ui.text(item_label(index, id));
                    if count > 1 {
                        ui.badge(format!("共 {count} 件"));
                    }
                });
            });
        }
        result
    }

    fn shelf_navigation(
        &mut self,
        ui: &mut Ui<'_>,
        tab: &ShopTab,
        first: usize,
        end: usize,
        last_row: usize,
        edge: Option<bool>,
    ) {
        let mut hover = edge.filter(|forward| {
            if *forward {
                first < last_row
            } else {
                first > 0
            }
        });
        ui.row().gap(8).items_center().children(|ui| {
            let up = ui
                .button("上一行")
                .icon(IconName::ChevronUp)
                .icon_only()
                .small()
                .outline()
                .disabled(self.location.shelf_row == 0)
                .tooltip("拖动商品到这里可向上滚动")
                .response();
            ui.text(format!("第 {}–{} 行", first + 1, end))
                .text_sm()
                .muted();
            let down = ui
                .button("下一行")
                .icon(IconName::ChevronDown)
                .icon_only()
                .small()
                .outline()
                .disabled(self.location.shelf_row >= last_row)
                .tooltip("拖动商品到这里可向下滚动")
                .response();
            for (forward, response, enabled) in [
                (false, up, self.location.shelf_row > 0),
                (true, down, self.location.shelf_row < last_row),
            ] {
                if !enabled {
                    continue;
                }
                if response.clicked() {
                    self.scroll_shelf(forward);
                }
                if ui.is_dragging()
                    && ui
                        .drop_target::<ShelfDrag>(&response)
                        .payload()
                        .is_some_and(|drag| drag.belongs_to(self, tab))
                {
                    hover = Some(forward);
                }
            }
        });
        if let Some(forward) = hover {
            let now = ui.elapsed();
            let next = self
                .shelf_scroll
                .filter(|(direction, _)| *direction == forward)
                .map_or(now + Duration::from_millis(330), |(_, next)| next);
            if now >= next {
                self.scroll_shelf(forward);
                self.shelf_scroll = Some((forward, now + Duration::from_millis(170)));
                ui.request_repaint();
            } else {
                self.shelf_scroll = Some((forward, next));
                ui.request_repaint_after(next - now);
            }
        } else {
            self.shelf_scroll = None;
        }
    }

    fn scroll_shelf(&mut self, forward: bool) {
        self.location.shelf_row = if forward {
            self.location.shelf_row + 1
        } else {
            self.location.shelf_row.saturating_sub(1)
        };
    }

    fn shelf_layout(
        &mut self,
        session: &WorkspaceSession,
        shop: &Shop,
        client_rows: Option<usize>,
    ) -> ShelfLayout {
        let kind = shop.kind.trim_matches(['[', ']']);
        let disjoint = kind.eq_ignore_ascii_case("disjoint shop");
        let tile = self
            .shelf_tile
            .get_or_insert_with(|| {
                session
                    .media
                    .packs()
                    .map(Arc::as_ref)
                    .and_then(ShelfTile::read)
            })
            .as_ref();
        let profile = match self.shelf_profile {
            1 => Some(6),
            2 => Some(7),
            _ => client_rows.or_else(|| tile.and_then(|tile| tile.client_rows)),
        };
        if profile == Some(7) {
            let rows = if disjoint { 3 } else { 7 };
            let artwork = self
                .shelf_art
                .entry(WINDOW_COMMON)
                .or_insert_with(|| tile.and_then(ShelfTile::row))
                .clone();
            return ShelfLayout {
                rows,
                pitch: CELL_SIZE as f32,
                label: if artwork.is_some() {
                    "NPK 货架"
                } else {
                    "客户端布局"
                },
                artwork,
            };
        }
        let classic_panel = if kind.eq_ignore_ascii_case("weapon shop") {
            Some("sprite/interface/equipmentshopwindow.img")
        } else if kind.eq_ignore_ascii_case("etc shop") {
            Some("sprite/interface/stackableshopwindow.img")
        } else {
            None
        };
        let artwork = classic_panel
            .filter(|_| profile == Some(6))
            .and_then(|path| {
                self.shelf_art
                    .entry(path)
                    .or_insert_with(|| {
                        let decoded = session
                            .media
                            .packs()?
                            .decode_img_frame(path, 0, true)
                            .ok()?
                            .image;
                        if (decoded.width, decoded.height) != (291, 380) {
                            return None;
                        }
                        // Frame zero of the classic panel has the first cell at (24, 132).
                        let mut rgba = Vec::with_capacity(224 * 32 * 4);
                        for row in 132..164 {
                            let offset = (291 * row + 24) * 4;
                            rgba.extend_from_slice(decoded.rgba.get(offset..offset + 224 * 4)?);
                        }
                        Bitmap::from_rgba(224, 32, rgba)
                    })
                    .clone()
            });
        let label = if artwork.is_some() {
            "NPK 货架"
        } else if profile.is_some() {
            "客户端布局"
        } else {
            "脚本顺序预览"
        };
        ShelfLayout {
            rows: if disjoint { 3 } else { 6 },
            pitch: 32.0,
            artwork,
            label,
        }
    }

    pub(super) fn shop_bitmap(
        &mut self,
        session: &mut WorkspaceSession,
        id: i32,
    ) -> Option<Bitmap> {
        let icon = self.shop_icons.get(&id)?.clone()?;
        self.bitmap(session, &icon)
    }

    #[allow(clippy::too_many_arguments)]
    fn shelf_row(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        index: &GameIndex,
        tab: &ShopTab,
        layout: &ShelfLayout,
        first: usize,
        writable: bool,
        icons: &RowIcons,
        visible: &mut Vec<String>,
        edge: &mut Option<bool>,
    ) -> Option<Action> {
        let pitch = layout.pitch;
        let width = COLUMNS as f32 * pitch;
        let height = pitch;
        if session.media.packs().is_some() {
            let slots = tab
                .slots
                .get(first..tab.slots.len().min(first + COLUMNS))
                .unwrap_or_default();
            if let Some(source) = session.source.as_ref().and_then(|s| s.try_read().ok()) {
                for &(id, _) in slots {
                    if id > 0 {
                        self.shop_icons.entry(id).or_insert_with(|| {
                            index
                                .item(id)
                                .and_then(|item| Document::item_icon(&source, &item.path))
                        });
                    }
                }
            } else {
                ui.request_repaint_after(Duration::from_millis(40));
            }
        }
        let cell_theme = cpui::Theme {
            control_height_lg: pitch - 2.0,
            font_size: pitch - 7.0,
            radius: 2.0,
            ..ui.theme()
        };
        ui.column().w(width).h(height).bg_surface().children(|ui| {
            if let Some(artwork) = &layout.artwork {
                ui.container(
                    Style::column()
                        .absolute()
                        .top(0)
                        .left(0)
                        .size(width, height),
                )
                .children(|ui| {
                    ui.image(artwork).size(width, height).alt("NPK 货架格线");
                });
            }
            let mut action = None;
            for local in 0..COLUMNS {
                let slot = first + local;
                let id = tab.slots.get(slot).map_or(-1, |(id, _)| *id);
                let valid = valid_slot(tab, slot);
                let label = if id > 0 {
                    item_label(index, id)
                } else {
                    format!("空格位 {}", slot + 1)
                };
                let bitmap = self.shop_bitmap(session, id);
                let selected = self.stock_selection.rows.contains(&slot)
                    || (self.stock_selection.anchor.is_none() && slot == self.location.selected);
                let entry = index.item(id);
                let invalid = id > 0 && entry.is_none();
                let color = entry.and_then(|e| {
                    icons.queue_tree_visible(visible, &e.path);
                    super::super::explorer::item_rarity_color(
                        icons.get(&e.path)?.rarity?,
                        self.dark,
                    )
                });
                let style = Style::column()
                    .absolute()
                    .left(local as f32 * pitch)
                    .top(0)
                    .size(pitch, pitch)
                    .items_center()
                    .justify_center();
                let style = if invalid {
                    style.border(2, ui.theme().danger)
                } else if let Some(c) = color {
                    style.border(1, c)
                } else {
                    style
                };
                ui.key(slot, |ui| {
                    ui.container(style).children(|ui| {
                        let response = ui.with_theme(cell_theme, |ui| {
                            let mut cell = ui
                                .button(&label)
                                .large()
                                .tooltip(format!(
                                    "第 {} 格 · {label}{}",
                                    slot + 1,
                                    if invalid { " · 未注册 ID" } else { "" }
                                ))
                                .icon_only()
                                .disabled(!valid);
                            if let Some(bitmap) = &bitmap {
                                cell = cell.icon(bitmap);
                            } else if id > 0 {
                                cell = cell.icon(IconName::Package);
                            } else {
                                // Keep the underlying NPK grid visible in empty cells.
                                cell = cell.icon(&empty_cell());
                            }
                            if selected {
                                cell.primary().response()
                            } else if layout.artwork.is_some() {
                                cell.ghost().response()
                            } else {
                                cell.outline().response()
                            }
                        });
                        if response.clicked() || (response.secondary_clicked() && !selected) {
                            if response.secondary_clicked() {
                                self.stock_selection = Selection::default();
                            } else if self.stock_selection.anchor.is_none()
                                && (ui.input().shift || ui.input().command)
                            {
                                let current = self.location.selected;
                                if tab.slots.get(current).is_some_and(|s| s.0 > 0) {
                                    self.stock_selection.anchor = Some(current);
                                    self.stock_selection.rows.insert(current);
                                }
                            }
                            self.stock_selection
                                .click(ui, slot, |i| tab.slots.get(i).is_some_and(|s| s.0 > 0));
                            if self.stock_selection.rows.is_empty() && id <= 0 {
                                self.stock_selection = Selection::default();
                            }
                            self.location.selected = if self.stock_selection.rows.contains(&slot) {
                                slot
                            } else {
                                self.stock_selection.rows.first().copied().unwrap_or(slot)
                            };
                            self.shop_picker = None;
                        }
                        if response.double_clicked()
                            && !ui.input().command
                            && !ui.input().shift
                            && let Some(e) = entry
                        {
                            action = Some(Action::Item(e.path.clone()));
                        }
                        if writable
                            && selected
                            && !self.stock_selection.cleared()
                            && id > 0
                            && ui.key_pressed_on(&response, cpui::Key::Delete)
                        {
                            action = Some(self.remove_stock());
                        }
                        let mut menu_open = false;
                        if valid {
                            menu_open = ui
                                .context_menu(&response)
                                .children(|ui| {
                                    if let Some(e) = entry {
                                        if ui.menu_item("查看详情").clicked() {
                                            action = Some(Action::Item(e.path.clone()));
                                        }
                                        if ui.menu_item("打开物品脚本").clicked() {
                                            action = Some(Action::Source(e.path.clone()));
                                        }
                                    }
                                    if id > 0 && ui.menu_item("复制 ID").clicked() {
                                        self.copy_stock(ui, tab);
                                    }
                                    if writable
                                        && ui
                                            .menu_item(if id > 0 {
                                                "更换商品"
                                            } else {
                                                "放入商品"
                                            })
                                            .clicked()
                                    {
                                        self.stock_selection = Selection::default();
                                        self.location.selected = slot;
                                        self.shop_picker = Some(ShopPicker {
                                            replace: true,
                                            ..Default::default()
                                        });
                                    }
                                    if writable
                                        && id > 0
                                        && tab.can_append()
                                        && ui.menu_item("复制到末尾").clicked()
                                    {
                                        action = self.place_stock(tab, tab.slots.len(), id);
                                    }
                                    if writable
                                        && id > 0
                                        && ui
                                            .menu_item(if self.stock_selection.rows.len() > 1 {
                                                "移除所选商品"
                                            } else {
                                                "移除商品"
                                            })
                                            .clicked()
                                    {
                                        action = Some(self.remove_stock());
                                    }
                                })
                                .is_some();
                        }
                        if selected || menu_open {
                            // Paint on top of an opaque icon, inside the rarity/error frame.
                            let accent = ui.theme().accent;
                            ui.container(Style::column().absolute().inset(2).border(2, accent))
                                .children(|_| {});
                        }
                        if writable && id > 0 {
                            ui.drag_source(&response, || ShelfDrag::new(self, Some(slot), id));
                        }
                        if writable && valid {
                            let copy = ui.input().command;
                            let mut target = ui.drop_target::<ShelfDrag>(&response);
                            if target.payload().is_some_and(|d| d.belongs_to(self, tab)) {
                                let row = first / COLUMNS;
                                if row == self.location.shelf_row {
                                    *edge = Some(false);
                                }
                                if row + 1 == self.location.shelf_row + layout.rows {
                                    *edge = Some(true);
                                }
                            }
                            if target.payload().is_some_and(|drag| {
                                drag.belongs_to(self, tab)
                                    && drag.index != Some(slot)
                                    && (drag.id != id || !drag.batch.is_empty())
                            }) {
                                if let Some(drag) = target.drop() {
                                    let edit = match drag.index {
                                        Some(_) if copy => self.place_stock(tab, slot, drag.id),
                                        Some(from) => self.move_stock(tab, from, slot, drag.id),
                                        None if !drag.batch.is_empty() => {
                                            self.place_batch(ui, tab, slot, &drag.batch)
                                        }
                                        None if index.item(drag.id).is_some() => {
                                            self.place_stock(tab, slot, drag.id)
                                        }
                                        None => None,
                                    };
                                    if let Some(edit) = edit {
                                        action = Some(edit);
                                    }
                                } else {
                                    let color = ui.theme().accent;
                                    ui.container(
                                        Style::column()
                                            .absolute()
                                            .top(1)
                                            .left(1)
                                            .size(pitch - 2.0, pitch - 2.0)
                                            .border(2, color),
                                    )
                                    .children(|_| {});
                                }
                            }
                        }
                    });
                });
            }
            action
        })
    }

    fn selected_stock(&self) -> Vec<usize> {
        if self.stock_selection.anchor.is_none() {
            vec![self.location.selected]
        } else {
            self.stock_selection.rows.iter().copied().collect()
        }
    }
    fn copy_stock(&self, ui: &mut Ui<'_>, tab: &ShopTab) {
        ui.copy_text(
            self.selected_stock()
                .into_iter()
                .filter_map(|i| Some(tab.slots.get(i)?.0.to_string()))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    fn remove_stock(&self) -> Action {
        Action::Apply(
            Vec::new(),
            Some(ShopSlotChange::RemoveMany {
                tab: self.location.sub,
                indices: self.selected_stock(),
            }),
        )
    }
    fn place_batch(
        &mut self,
        ui: &mut Ui<'_>,
        tab: &ShopTab,
        start: usize,
        items: &[i32],
    ) -> Option<Action> {
        let mut edits = Vec::new();
        let mut ids = items.iter().copied();
        for (_, field) in tab.slots.iter().skip(start).filter(|s| s.0 <= 0) {
            let Some(id) = ids.next() else { break };
            edits.push((field.clone(), id.to_string()));
        }
        let items: Vec<_> = ids.collect();
        if start > tab.slots.len() || (!items.is_empty() && !tab.can_append()) {
            ui.toast("空格位不足，请从已有格位或末尾开始");
            return None;
        }
        let append = (!items.is_empty()).then_some(ShopSlotChange::Append {
            tab: self.location.sub,
            items,
        });
        self.location.selected = start;
        self.location.shelf_row = start / COLUMNS;
        self.shelf_restore = true;
        Some(Action::Apply(edits, append))
    }

    pub(super) fn place_stock(&mut self, tab: &ShopTab, slot: usize, id: i32) -> Option<Action> {
        if id <= 0 || !valid_slot(tab, slot) {
            return None;
        }
        self.location.selected = slot;
        self.shop_picker = None;
        if let Some((old, field)) = tab.slots.get(slot) {
            (*old != id).then(|| Action::Apply(vec![(field.clone(), id.to_string())], None))
        } else {
            Some(Action::Apply(
                Vec::new(),
                Some(ShopSlotChange::Place {
                    tab: self.location.sub,
                    index: slot,
                    item_id: id,
                }),
            ))
        }
    }

    fn move_stock(&mut self, tab: &ShopTab, from: usize, to: usize, id: i32) -> Option<Action> {
        let mut edits = Vec::new();
        let slot = if let Some((target_id, target)) = tab.slots.get(to) {
            if *target_id == id {
                return None;
            }
            edits.push((target.clone(), id.to_string()));
            edits.push((tab.slots[from].1.clone(), target_id.to_string()));
            None
        } else {
            if tab.can_remove() {
                if from + 1 == to {
                    return None;
                }
                Some(ShopSlotChange::MoveToEnd {
                    tab: self.location.sub,
                    from,
                })
            } else {
                edits.push((tab.slots[from].1.clone(), "-1".into()));
                Some(ShopSlotChange::Place {
                    tab: self.location.sub,
                    index: to,
                    item_id: id,
                })
            }
        };
        self.location.selected = if tab.can_remove() {
            to.min(tab.slots.len() - 1)
        } else {
            to
        };
        self.shop_picker = None;
        Some(Action::Apply(edits, slot))
    }
}

fn valid_slot(tab: &ShopTab, slot: usize) -> bool {
    slot < tab.slots.len()
        || tab.can_append() && slot - tab.slots.len() <= if tab.can_remove() { 0 } else { 48 }
}

fn empty_cell() -> Bitmap {
    static EMPTY: std::sync::OnceLock<Bitmap> = std::sync::OnceLock::new();
    EMPTY
        .get_or_init(|| Bitmap::from_rgba(1, 1, vec![0; 4]).expect("transparent pixel"))
        .clone()
}

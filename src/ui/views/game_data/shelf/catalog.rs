// SPDX-License-Identifier: GPL-3.0-only
use super::*;
use crate::core::game_data::{ShopItemInfo, ShopItemKind};

const SHOP_RARITY_OPTIONS: [(Option<i32>, &str); 10] = [
    (None, "全部稀有度"),
    (Some(0), "0 · 普通"),
    (Some(1), "1 · 高级"),
    (Some(2), "2 · 稀有"),
    (Some(3), "3 · 神器"),
    (Some(4), "4 · 史诗"),
    (Some(5), "5 · 勇者"),
    (Some(6), "6 · 传说"),
    (Some(7), "7 · 神话"),
    (Some(8), "8 · 太初"),
];

#[derive(Default, Clone, PartialEq, Eq)]
struct Filter {
    text: String,
    kind: Option<ShopItemKind>,
    rarity: Option<i32>,
}

#[derive(Default)]
pub(crate) struct Catalog {
    filter: Filter,
    last: Option<Filter>,
    hits: Vec<usize>,
    selected: Option<i32>,
    selection: Selection,
}

impl Catalog {
    fn ids(&self, index: &GameIndex) -> Vec<i32> {
        self.selection
            .rows
            .iter()
            .filter_map(|&row| index.items[self.hits[row]].id)
            .collect()
    }

    pub(crate) fn cancel(&mut self) {
        self.hits.clear();
        self.hits.shrink_to_fit();
        self.last = None;
    }

    pub(crate) fn invalidate(&mut self) {
        *self = Self {
            filter: std::mem::take(&mut self.filter),
            ..Self::default()
        };
    }

    fn search(&mut self, index: &GameIndex) -> bool {
        if self.last.as_ref() == Some(&self.filter) {
            return false;
        }
        let query = self.filter.text.trim().to_lowercase();
        let kind = self.filter.kind;
        let rarity = self.filter.rarity;
        let accepts = |&i: &usize| {
            if kind.is_none() && rarity.is_none() {
                return true;
            }
            let info = ShopItemInfo::from_summary(&index.items[i].path, index.item_summary(i));
            let matches_kind = match kind {
                None => true,
                Some(k) => info.kind == k,
            };
            matches_kind && rarity.is_none_or(|r| info.rarity == Some(r))
        };
        self.hits.clear();
        if let Ok(id) = query.parse::<i32>() {
            self.hits
                .extend(index.item_index(id).filter(|_| id > 0).filter(accepts));
        } else {
            self.hits
                .extend(index.matching_listing_items(&query).filter(accepts));
        }
        self.last = Some(self.filter.clone());
        self.selection = Selection::default();
        self.selected = None;
        true
    }

    fn controls(&mut self, ui: &mut Ui<'_>) {
        use ShopItemKind::*;
        ui.flow().w_fill().items_center().gap(6).children(|ui| {
            ui.column().w_fill().min_w(156).children(|ui| {
                ui.text_input(&mut self.filter.text)
                    .w_fill()
                    .placeholder("物品名称或 LST ID")
                    .aria_label("搜索物品词典");
            });
            ui.select(
                &mut self.filter.kind,
                &[
                    (None, "全部种类"),
                    (Some(Equipment), "装备"),
                    (Some(Consumable), "消耗品"),
                    (Some(Material), "材料"),
                    (Some(Quest), "任务物品"),
                    (Some(Other), "其他道具"),
                ],
            )
            .w(114)
            .aria_label("词典物品种类");
            ui.select(&mut self.filter.rarity, &SHOP_RARITY_OPTIONS)
                .w(126)
                .aria_label("词典稀有度");
            if ui
                .button("重置筛选")
                .icon(IconName::Close)
                .icon_only()
                .ghost()
                .tooltip("清空词典筛选")
                .clicked()
            {
                self.filter = Filter::default();
            }
        });
    }
}

impl GameDataUi {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn catalog(
        &mut self,
        ui: &mut Ui<'_>,
        row_icons: &mut RowIcons,
        index: &GameIndex,
        tab: &ShopTab,
        writable: bool,
        height: f32,
    ) -> Option<Action> {
        let mut catalog = std::mem::take(&mut self.shop_catalog);
        let mut edit = None;
        ui.key("stock catalog", |ui| {
            ui.row()
                .w_fill()
                .min_h(26)
                .gap(8)
                .items_center()
                .children(|ui| {
                    ui.heading("物品词典");
                    if !writable {
                        ui.text("只读").text_sm().muted();
                    } else if catalog.selection.rows.len() > 1 {
                        if ui
                            .button(format!("批量上架 {} 件", catalog.selection.rows.len()))
                            .small()
                            .disabled(!tab.can_append())
                            .tooltip("按词典顺序追加到当前货架末尾")
                            .clicked()
                        {
                            edit = self.place_batch(ui, tab, tab.slots.len(), &catalog.ids(index));
                        }
                        if ui.button("取消多选").small().ghost().clicked() {
                            catalog.selection = Selection::default();
                            catalog.selected = None;
                        }
                    } else if let Some(id) = catalog.selected
                        && !self.stock_selection.cleared()
                    {
                        let slot = self.location.selected;
                        let old = tab.slots.get(slot).map_or(-1, |(id, _)| *id);
                        let verb = if old > 0 { "替换" } else { "放入" };
                        if ui
                            .button(format!("{verb}第 {} 格", slot + 1))
                            .small()
                            .disabled(old == id || !valid_slot(tab, slot))
                            .tooltip(item_label(index, id))
                            .clicked()
                        {
                            edit = self.place_stock(tab, slot, id);
                        }
                        let name = item_label(index, id);
                        ui.text(&name).muted().text_sm().truncate().tooltip(&name);
                    }
                });
            catalog.controls(ui);
            let changed = catalog.search(index);
            if catalog.hits.is_empty() {
                ui.text("没有匹配的已登记物品").muted().text_sm();
                return;
            }
            ui.text(format!("{} 个结果", catalog.hits.len()))
                .muted()
                .text_sm();
            let mut visible = Vec::new();
            let list = ui
                .list(catalog.hits.len())
                .row_height(32)
                .h(height)
                .scrollbar(Scrollbar::Auto)
                .scrollbar_gutter()
                .show(|ui, row| {
                    let i = catalog.hits[row];
                    let entry = &index.items[i];
                    let Some(id) = entry.id else {
                        return;
                    };
                    row_icons.queue_tree_visible(&mut visible, &entry.path);
                    let preview = row_icons.get(&entry.path);
                    let name = index.item_name(entry);
                    let hint = if writable {
                        format!("{name} · {id}\n{}\n拖至货架格位放入或替换", entry.path)
                    } else {
                        entry.path.clone()
                    };
                    ui.key(id, |ui| {
                        let icon = preview
                            .and_then(|p| p.bitmap.as_ref())
                            .map_or_else(|| IconName::Package.into(), Into::into);
                        let rarity = index
                            .item_summary(i)
                            .rarity
                            .or_else(|| preview.and_then(|p| p.rarity));
                        let response = sidebar_row(
                            ui,
                            &format!("{id} · {name}"),
                            &hint,
                            Some(icon),
                            rarity.map(|r| format!("稀有度 {r}")),
                            catalog.selection.rows.contains(&row),
                        );
                        if response.clicked() || response.changed() {
                            catalog.selection.click(ui, row, |_| true);
                            catalog.selected = catalog
                                .selection
                                .rows
                                .first()
                                .and_then(|&r| index.items[catalog.hits[r]].id);
                        }
                        if writable {
                            ui.drag_source(&response, || {
                                let mut drag = ShelfDrag::new(self, None, id);
                                if catalog.selection.rows.len() > 1
                                    && catalog.selection.rows.contains(&row)
                                {
                                    drag.batch = catalog.ids(index);
                                }
                                drag
                            });
                        }
                    });
                });
            row_icons.collect_visible(visible);
            if changed {
                ui.set_top_row(&list, 0, 0.0);
            }
        });
        self.shop_catalog = catalog;
        edit
    }
}

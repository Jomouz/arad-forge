// SPDX-License-Identifier: GPL-3.0-only
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    hash::{Hash, Hasher},
    path::Path,
    sync::{Arc, RwLock},
};

use cpui::{Bitmap, IconName, Style, Ui};

use crate::{
    core::{
        archive::{Source, npk::NpkArchive},
        game_data::{
            CashButtons, CashEdit, CashListing, CashProduct, CashRuleKind, CashSection, CashShop,
            CashShopFormat, Detail, Document, GameIndex, Icon, NumberField, search_mask,
        },
        media::{ImgDocument, ImgVersion},
    },
    service::WorkspaceSession,
};

use super::{Action, FormPage, GameDataUi, item_link, preview_bitmap};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum CashLayout {
    Shelf,
    Categories,
    Cera,
    CeraS4A3,
    CeraSao,
}

impl CashLayout {
    const OPTIONS: [(Option<Self>, &'static str); 6] = [
        (None, "自动匹配客户端"),
        (Some(Self::Shelf), Self::Shelf.label()),
        (Some(Self::Categories), Self::Categories.label()),
        (Some(Self::Cera), Self::Cera.label()),
        (Some(Self::CeraS4A3), Self::CeraS4A3.label()),
        (Some(Self::CeraSao), Self::CeraSao.label()),
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Shelf => "初版六格货架",
            Self::Categories => "NewCashShop 分类页",
            Self::Cera => "新版 CeraShop 通用预览",
            Self::CeraS4A3 => "新版 CeraShop · JP S4A3",
            Self::CeraSao => "新版 CeraShop · JP SAO",
        }
    }

    const fn is_cera(self) -> bool {
        matches!(self, Self::Cera | Self::CeraS4A3 | Self::CeraSao)
    }

    const fn from_format(format: CashShopFormat) -> Self {
        match format {
            CashShopFormat::Standalone => Self::Shelf,
            CashShopFormat::Indexed => Self::Categories,
            CashShopFormat::Catalog => Self::Cera,
        }
    }

    const fn grid(self) -> (usize, usize) {
        match self {
            Self::Shelf | Self::Cera => (2, 3),
            Self::Categories | Self::CeraS4A3 => (2, 4),
            Self::CeraSao => (2, 5),
        }
    }

    const fn page_size(self) -> usize {
        let (columns, rows) = self.grid();
        columns * rows
    }

    fn detect(root: &Path) -> Option<Self> {
        const SHELF_PANEL: &str = "sprite/interface/cashshop/cashshopimg.img";
        const CATEGORY_PANEL: &str = "sprite/interface/cashshop/newcashshop.img";
        const JP_ADDON: &str = "sprite/interface2/cs_shop/cs_shop_add_jp.img";
        const JP_ROULETTE: &str = "sprite/interface2/cs_shop/japan/roulette_btn.img";
        let mut layout = None;
        let mut early_shelf = false;
        let mut cera = false;
        let mut addon_frames = None;
        let mut roulette_frames = None;
        for file in std::fs::read_dir(root).ok()?.flatten() {
            let name = file.file_name().to_string_lossy().to_ascii_lowercase();
            if !matches!(
                name.as_str(),
                "sprite_interface_cashshop.npk"
                    | "sprite_interface2_cs_shop.npk"
                    | "sprite_interface2_cs_shop_japan.npk"
                    | "sprite_cerashop_cs_shop.npk"
                    | "sprite_interface_newstyle_windows_cerashop_cs_shop.npk"
            ) {
                continue;
            }
            let jp_image = match name.as_str() {
                "sprite_interface2_cs_shop.npk" => Some((JP_ADDON, &mut addon_frames)),
                "sprite_interface2_cs_shop_japan.npk" => Some((JP_ROULETTE, &mut roulette_frames)),
                _ => None,
            };
            let entries = if jp_image.is_some() || name == "sprite_interface_cashshop.npk" {
                let Ok(pack) = NpkArchive::open(&file.path()) else {
                    continue;
                };
                let img = |path| {
                    pack.read_slice(path)
                        .and_then(|raw| ImgDocument::parse(raw).ok())
                };
                if let Some((path, frames)) = jp_image {
                    *frames = img(path).map(|img| img.frame_count());
                } else {
                    // This early client ships both panels as V1. The later category
                    // clients also ship the legacy panel, but with indexed IMG files.
                    early_shelf |= img(SHELF_PANEL).is_some_and(|img| {
                        img.version == ImgVersion::V1 && img.frame_count() == 49
                    }) && img(CATEGORY_PANEL).is_some_and(|img| {
                        img.version == ImgVersion::V1 && img.frame_count() == 109
                    });
                }
                pack.entries
            } else {
                let Ok(entries) = NpkArchive::read_index_only(&file.path()) else {
                    continue;
                };
                entries
            };
            if entries.iter().any(|entry| {
                entry.size != 0
                    && matches!(
                        entry.path_lower.as_str(),
                        "sprite/interface2/cs_shop/cs_shop.img"
                            | "sprite/cerashop/cs_shop/cs_shop.img"
                            | "sprite/interface/newstyle/windows/cerashop/cs_shop/cs_shop.img"
                    )
            }) {
                cera = true;
            }
            if entries
                .iter()
                .any(|entry| entry.size != 0 && entry.path_lower == CATEGORY_PANEL)
            {
                layout = Some(Self::Categories);
            } else if layout.is_none()
                && entries.iter().any(|entry| {
                    entry.size != 0
                        && entry.path_lower == "sprite/interface/cashshop/cashshopbtn.img"
                })
            {
                layout = Some(Self::Shelf);
            }
        }
        match (cera, addon_frames, roulette_frames) {
            // The Japanese clients share a base panel and differ in the optional packs.
            (true, Some(35), Some(33)) => Some(Self::CeraS4A3),
            (true, Some(26), Some(39)) => Some(Self::CeraSao),
            _ if early_shelf => Some(Self::Shelf),
            // Some clients also ship Cera assets while still using NewCashShop.
            (true, _, _) if layout != Some(Self::Categories) => Some(Self::Cera),
            _ => layout,
        }
    }
}

fn cera_category(tag: &str) -> &'static str {
    match tag.strip_prefix("national ").unwrap_or(tag) {
        "package"
        | "package avatar pack"
        | "regular package"
        | "community package"
        | "season package"
        | "package related"
        | "charac premium package" => "礼包",
        "avatar" | "dont trade avatar" | "avatar coin" | "avatar list" | "weapon avatar"
        | "avatar dye" | "avatar cube" => "装扮",
        "item" | "sell item" | "coin" | "item second" | "item etc" | "item mod or ext"
        | "community item" | "material" | "recoveryitem" | "extend" | "visual" => "道具",
        "item event" | "item event second category" | "item event third category" => "活动",
        "creature" | "creature coupon" => "宠物",
        "premium"
        | "cho service"
        | "cargo upgrade kit"
        | "item period or contract"
        | "selectable character premium"
        | "privilege service" => "增值服务",
        "mileage item" => "里程",
        _ => "其他",
    }
}

const CERA_AVATAR_TABS: [(&str, &str, bool); 7] = [
    ("avatar list", "轮盘", false),
    ("avatar coin", "道具", false),
    ("weapon avatar", "武器装扮", false),
    ("avatar", "普通装扮", true),
    ("dont trade avatar", "不可交易装扮", true),
    ("avatar dye", "染色剂", true),
    ("avatar cube", "装扮魔盒", true),
];

fn normalize_cera_avatar_tag(tag: &str) -> &str {
    tag.strip_prefix("national ").unwrap_or(tag)
}

fn cera_avatar_tabs(ui: &mut Ui<'_>, shop: &CashShop, selected: &mut usize) {
    ui.row().w_fill().gap(6).children(|ui| {
        for (tag, label, optional) in CERA_AVATAR_TABS {
            let section = shop
                .sections
                .iter()
                .position(|section| normalize_cera_avatar_tag(&section.tag) == tag);
            if optional && section.is_none() {
                continue;
            }
            let button = ui
                .button(label)
                .small()
                .aria_label(format!("装扮分组 · {label}"));
            let button = if section == Some(*selected) {
                button.primary()
            } else {
                button.outline()
            };
            if button.disabled(section.is_none()).clicked()
                && let Some(section) = section
            {
                *selected = section;
            }
        }
    });
}

fn job_label(job: &str) -> &str {
    match job {
        "swordman" => "鬼剑士（男）／黑暗武士",
        "at swordman" | "atswordman" => "鬼剑士（女）",
        "fighter" => "格斗家（女）",
        "at fighter" | "atfighter" => "格斗家（男）",
        "gunner" => "神枪手（男）",
        "at gunner" | "atgunner" => "神枪手（女）",
        "mage" => "魔法师（女）／缔造者",
        "at mage" | "atmage" => "魔法师（男）",
        "priest" => "圣职者（男）",
        "at priest" | "atpriest" => "圣职者（女）",
        "thief" => "暗夜使者",
        "knight" => "守护者",
        "demonic swordman" | "demonicswordman" | "dsswordman" => "黑暗武士",
        "creator" | "creator mage" | "creatormage" => "缔造者",
        "demonic lancer" | "demoniclancer" | "lancer" => "魔枪士",
        "gunblader" | "agent" => "枪剑士",
        "archer" => "弓箭手",
        _ => job,
    }
}

fn cera_tabs(ui: &mut Ui<'_>, shop: &CashShop, selected: &mut usize) {
    let sections = &shop.sections;
    let current = cera_category(&sections[*selected].tag);
    let categories: Vec<_> = if let Some(buttons) = &shop.buttons {
        let mut list: Vec<&str> = buttons
            .order
            .iter()
            .map(|id| match id.as_str() {
                "event" => "活动",
                "hotandnew" => "Hot & New",
                "mileage" => "里程",
                "derivative" => "周边商城",
                "exit" => "退出",
                "package" | "avatar" | "item" | "creature" | "premium" => cera_category(id),
                _ => id,
            })
            .collect();
        let mut deduped = Vec::with_capacity(list.len());
        for cat in list {
            if !deduped.contains(&cat) {
                deduped.push(cat);
            }
        }
        list = deduped;
        for cat in [
            "活动",
            "礼包",
            "装扮",
            "道具",
            "宠物",
            "增值服务",
            "里程",
            "其他",
        ] {
            if !list.contains(&cat)
                && sections.iter().any(|s| {
                    cera_category(&s.tag) == cat
                        && s.products.as_ref().is_some_and(|p| !p.is_empty())
                })
            {
                if let Some(exit_pos) = list.iter().position(|&c| c == "退出") {
                    list.insert(exit_pos, cat);
                } else {
                    list.push(cat);
                }
            }
        }
        list
    } else {
        vec![
            "活动",
            "礼包",
            "装扮",
            "道具",
            "宠物",
            "增值服务",
            "里程",
            "其他",
        ]
    };
    ui.container(Style::row().flex_wrap().w_fill().gap(6).p(6))
        .bg_surface()
        .rounded_md()
        .children(|ui| {
            for category in categories {
                let matches = |section: &crate::core::game_data::CashSection| {
                    cera_category(&section.tag) == category
                };
                let first = sections
                    .iter()
                    .position(|section| {
                        matches(section) && section.products.as_ref().is_some_and(|p| !p.is_empty())
                    })
                    .or_else(|| sections.iter().position(matches));
                let Some(first) = first else {
                    if shop.buttons.is_some() {
                        ui.text(category).text_sm().muted();
                    }
                    continue;
                };
                let button = ui.button(category).small();
                let button = if current == category {
                    button.primary()
                } else {
                    button.ghost()
                };
                if button
                    .aria_label(format!("商城分类 · {category}"))
                    .clicked()
                    && current != category
                {
                    *selected = first;
                }
            }
        });
}

fn button_order(input: &str) -> Vec<String> {
    input
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，'))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

#[derive(Clone, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct ButtonDraft {
    original: Vec<String>,
    input: String,
}

fn cash_button_editor(
    ui: &mut Ui<'_>,
    buttons: &CashButtons,
    path: &str,
    inputs: &mut BTreeMap<String, ButtonDraft>,
    writable: bool,
) -> Option<Action> {
    if writable
        && !inputs.contains_key(path)
        && ui.button("配置顶部按钮").small().outline().clicked()
    {
        inputs.insert(
            path.to_owned(),
            ButtonDraft {
                original: buttons.order.clone(),
                input: buttons.order.join(" "),
            },
        );
    }
    let draft = inputs.get_mut(path)?;
    let conflict = draft.original != buttons.order;
    if conflict {
        ui.text("顶部按钮已变更，请核对后取消并重新配置。");
    }
    ui.text(format!("可用按钮 · {}", CashButtons::KNOWN.join(" · ")))
        .text_sm()
        .muted();
    let mut action = None;
    let mut close = false;
    ui.row().w_fill().items_center().gap(8).children(|ui| {
        ui.text_input(&mut draft.input)
            .w_fill()
            .aria_label("顶部按钮顺序");
        if ui
            .button("保存按钮配置")
            .small()
            .primary()
            .disabled(!writable || conflict)
            .clicked()
        {
            let order = button_order(&draft.input);
            action = Some(Action::EditCash(CashEdit::Buttons(order)));
        }
        close = ui.button("取消").small().ghost().clicked();
    });
    if close {
        inputs.remove(path);
    }
    action
}

pub(super) struct CashFilter {
    section: usize,
    rows: Vec<SearchProduct>,
    query: String,
    job: String,
    hits: Vec<usize>,
}

struct SearchProduct {
    mask: u128,
    id: i32,
    item: i32,
    name: Box<str>,
}

impl CashFilter {
    fn new(section: usize, products: &[CashProduct], index: &GameIndex) -> Self {
        let rows = products
            .iter()
            .map(|product| {
                let name = product_name(index, product).to_lowercase();
                SearchProduct {
                    mask: search_mask(&name),
                    id: product.id,
                    item: product.item,
                    name: name.into_boxed_str(),
                }
            })
            .collect();
        Self {
            section,
            rows,
            query: String::new(),
            job: String::new(),
            hits: (0..products.len()).collect(),
        }
    }

    fn update(&mut self, input: &str, job: &str, jobs: Option<&CashWeaponJobs>) {
        let input = input.trim();
        if self.query == input && self.job == job {
            return;
        }
        input.clone_into(&mut self.query);
        job.clone_into(&mut self.job);
        let query = input.to_lowercase();
        let id = query.parse::<i32>().ok();
        let mask = search_mask(&query);
        self.hits.clear();
        self.hits
            .extend(self.rows.iter().enumerate().filter_map(|(i, row)| {
                let matches = query.is_empty()
                    || id == Some(row.id)
                    || id == Some(row.item)
                    || (row.mask & mask == mask && row.name.contains(&query));
                (matches
                    && (job.is_empty()
                        || jobs
                            .and_then(|jobs| jobs.by_item.get(&row.item))
                            .is_some_and(|list| {
                                list.iter().any(|name| name == job || name == "all")
                            })))
                .then_some(i)
            }));
    }
}

pub(super) struct CashWeaponJobs {
    section: usize,
    by_item: HashMap<i32, Vec<String>>,
    options: Vec<(String, String)>,
}

mod draft_rows {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<K: Serialize, V: Serialize, S: Serializer>(
        rows: &BTreeMap<K, V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(rows)
    }

    pub(super) fn deserialize<'de, K, V, D>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Ok(Vec::<(K, V)>::deserialize(deserializer)?
            .into_iter()
            .collect())
    }
}

#[derive(Clone, Default)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub(super) struct CashDrafts {
    buttons: BTreeMap<String, ButtonDraft>,
    #[serde(with = "draft_rows")]
    additions: BTreeMap<(String, usize), CashAddDraft>,
    #[serde(with = "draft_rows")]
    listings: BTreeMap<(String, usize, usize), CashDraft>,
}

impl CashDrafts {
    pub(super) fn paths(&self) -> impl Iterator<Item = &str> {
        self.buttons
            .keys()
            .map(String::as_str)
            .chain(self.additions.keys().map(|(path, _)| path.as_str()))
            .chain(self.listings.keys().map(|(path, _, _)| path.as_str()))
    }

    pub(super) fn pending_edit(
        &self,
        doc: &crate::core::game_data::Document,
        index: Option<&GameIndex>,
    ) -> Result<CashEdit, String> {
        let super::Detail::CashShop(shop) = &doc.detail else {
            return Err("当前条目不是商城".into());
        };
        if let Some(draft) = self.buttons.get(&doc.path) {
            if shop
                .buttons
                .as_ref()
                .is_none_or(|buttons| buttons.order != draft.original)
            {
                return Err("商城顶部按钮已变更".into());
            }
            return Ok(CashEdit::Buttons(button_order(&draft.input)));
        }
        let index = index.ok_or("请等待商城物品索引加载完成")?;
        if let Some(((_, section), draft)) =
            self.additions.iter().find(|(key, _)| key.0 == doc.path)
        {
            let products = shop
                .sections
                .get(*section)
                .and_then(|section| section.products.as_deref())
                .ok_or("商城分类已变化")?;
            let template = shop
                .listing_template(*section)
                .ok_or("当前分类没有可用模板")?;
            if !draft.template.matches(&shop.sections[*section], template) {
                return Err("商城模板商品已变化".into());
            }
            let items = if draft.gift_boxes {
                gift_box_ids(index, products, &draft.items)?
            } else {
                vec![listing_item(index, &draft.items)?.0]
            };
            let rows = append_rows(shop, template, &draft.id, &draft.price, items)?;
            if rows.is_empty() {
                return Err("请填写要新增的商城商品".into());
            }
            return Ok(CashEdit::Append {
                section: *section,
                listings: rows,
                gift_boxes: draft.gift_boxes,
            });
        }
        let ((_, section, row), draft) = self
            .listings
            .iter()
            .find(|(key, _)| key.0 == doc.path)
            .ok_or("找不到商城草稿")?;
        let category = shop.sections.get(*section).ok_or("商城分类已变化")?;
        let product = category
            .products
            .as_ref()
            .and_then(|rows| rows.get(*row))
            .ok_or("商城商品已变化")?;
        if !draft.template.matches(category, product) {
            return Err("商城模板商品已变化".into());
        }
        let (id, item) = listing_item(index, &draft.item)?;
        if draft.append {
            let row_value = append_rows(shop, product, &draft.id, &draft.price, [id])?.remove(0);
            Ok(CashEdit::Listing {
                section: *section,
                row: *row,
                item: id,
                item_path: item.path.clone(),
                append_id: Some(row_value.id),
                price: row_value.price,
            })
        } else {
            Ok(CashEdit::Listing {
                section: *section,
                row: *row,
                item: id,
                item_path: item.path.clone(),
                append_id: None,
                price: None,
            })
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.buttons.is_empty() && self.additions.is_empty() && self.listings.is_empty()
    }

    pub(super) fn hash_inputs(&self, state: &mut impl Hasher) {
        self.buttons.hash(state);
        self.additions.len().hash(state);
        for (key, d) in &self.additions {
            (
                key,
                &d.template,
                d.gift_boxes,
                &d.items,
                &d.lookup,
                &d.id,
                &d.price,
            )
                .hash(state);
        }
        self.listings.len().hash(state);
        for (key, d) in &self.listings {
            (key, &d.template, d.append, &d.item, &d.id, &d.price).hash(state);
        }
    }

    pub(super) fn invalidate_results(&mut self) {
        for d in self.additions.values_mut() {
            d.search = None;
            d.gift_preview = None;
        }
        for d in self.listings.values_mut() {
            d.search = None;
        }
    }

    pub(super) fn applied(&mut self, path: &str, edit: &CashEdit) {
        match edit {
            CashEdit::Buttons(_) => {
                self.buttons.remove(path);
            }
            CashEdit::Append { section, .. } => {
                self.additions.remove(&(path.to_owned(), *section));
            }
            CashEdit::Listing { section, row, .. } => {
                self.listings.remove(&(path.to_owned(), *section, *row));
            }
            CashEdit::Rule { .. } => {}
        }
    }
}

#[cfg(test)]
#[test]
fn recovery_roundtrips_cash_drafts_keyed_by_section_and_row() {
    let path = "etc/cashshop.etc";
    let mut before = CashDrafts::default();
    before.additions.insert(
        (path.into(), 2),
        CashAddDraft {
            id: "31".into(),
            items: "1001\n1002".into(),
            price: "7".into(),
            gift_boxes: true,
            ..Default::default()
        },
    );
    before.listings.insert(
        (path.into(), 1, 3),
        CashDraft {
            template: CashTarget::default(),
            append: false,
            item: "1003".into(),
            id: String::new(),
            price: String::new(),
            search: Some(("obsolete query".into(), vec![9])),
        },
    );
    let json = serde_json::to_vec(&before).unwrap();
    let after: CashDrafts = serde_json::from_slice(&json).unwrap();
    assert_eq!(after.additions[&(path.into(), 2)].items, "1001\n1002");
    let listing = &after.listings[&(path.into(), 1, 3)];
    assert_eq!(listing.item, "1003");
    assert!(listing.search.is_none());
}

// Section and row numbers can be reused after undo. Keep the semantic
// template, not byte spans (a different product's edit can move those).
#[derive(Clone, Default, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct CashTarget {
    tag: String,
    group: Option<i32>,
    id: i32,
    item: i32,
    name: String,
    extra: Vec<String>,
    fields: Vec<(String, String)>,
}

impl CashTarget {
    fn capture(section: &CashSection, product: &CashProduct) -> Self {
        Self {
            tag: section.tag.clone(),
            group: section.group,
            id: product.id,
            item: product.item,
            name: product.name.clone(),
            extra: product.extra.clone(),
            fields: product
                .fields
                .iter()
                .map(|f| (f.label.clone(), f.value.clone()))
                .collect(),
        }
    }

    fn matches(&self, section: &CashSection, product: &CashProduct) -> bool {
        self.tag == section.tag
            && self.group == section.group
            && self.id == product.id
            && self.item == product.item
            && self.name == product.name
            && self.extra == product.extra
            && self
                .fields
                .iter()
                .map(|(k, v)| (k, v))
                .eq(product.fields.iter().map(|f| (&f.label, &f.value)))
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct CashDraft {
    template: CashTarget,
    append: bool,
    item: String,
    id: String,
    price: String,
    #[serde(skip)]
    search: Option<(String, Vec<usize>)>,
}

#[derive(Clone, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub(super) struct ProductDraft {
    pub(super) section: usize,
    pub(super) row: usize,
    target: CashTarget,
    rules: Vec<RuleDraft>,
}

#[derive(Clone, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct RuleDraft {
    kind: CashRuleKind,
    original: bool,
    blocked: bool,
}

impl ProductDraft {
    pub(super) fn rebind_fields<'a>(
        &self,
        doc: &'a crate::core::game_data::Document,
        page: &'a FormPage,
    ) -> Result<Vec<(&'a NumberField, &'a str)>, String> {
        let super::Detail::CashShop(shop) = &doc.detail else {
            return Err("当前条目不是商城".into());
        };
        let section = shop.sections.get(self.section).ok_or("商城分类已变化")?;
        let product = section
            .products
            .as_ref()
            .and_then(|rows| rows.get(self.row))
            .ok_or("商城商品已变化")?;
        if !self.target.matches(section, product)
            || !self
                .rules
                .iter()
                .map(|rule| (rule.kind, rule.original))
                .eq(shop
                    .rules
                    .iter()
                    .filter(|_| product.id > 0)
                    .map(|rule| (rule.kind, rule.blocks(product.id))))
        {
            return Err("商城商品或规则已变化，请核对草稿".into());
        }
        let fields = Self::numeric_fields(product);
        if fields.clone().count() != page.fields.len()
            || page.fields.len() != page.values.len()
            || !fields
                .clone()
                .zip(&page.fields)
                .all(|(current, saved)| saved.same_input(current))
        {
            return Err("商城商品字段已变化，请核对草稿".into());
        }
        Ok(fields
            .zip(&page.values)
            .filter_map(|(field, value)| {
                (field.value != value.trim()).then_some((field, value.as_str()))
            })
            .collect())
    }

    fn numeric_fields(product: &CashProduct) -> impl Iterator<Item = &NumberField> + Clone {
        product
            .fields
            .iter()
            .filter(|field| !matches!(field.label.as_str(), "物品 ID" | "商品编号"))
    }

    fn bind(
        page: &mut FormPage,
        shop: &CashShop,
        section: usize,
        row: usize,
        product: &CashProduct,
    ) {
        let current = shop
            .rules
            .iter()
            .filter(|_| product.id > 0)
            .map(|rule| (rule.kind, rule.blocks(product.id)));
        if let Some(draft) = &page.cash {
            if draft.target.matches(&shop.sections[section], product)
                && draft
                    .rules
                    .iter()
                    .map(|r| (r.kind, r.original))
                    .eq(current.clone())
            {
                return;
            }
            if page.changed() {
                page.conflict = true;
                return;
            }
        }
        page.cash = Some(Self {
            section,
            row,
            target: CashTarget::capture(&shop.sections[section], product),
            rules: current
                .map(|(kind, original)| RuleDraft {
                    kind,
                    original,
                    blocked: original,
                })
                .collect(),
        });
    }

    pub(super) fn changes(&self) -> impl Iterator<Item = (CashRuleKind, bool)> {
        self.rules
            .iter()
            .filter(|r| r.original != r.blocked)
            .map(|r| (r.kind, r.blocked))
    }

    pub(super) fn preview(&self, ui: &mut Ui<'_>, page: &FormPage) {
        let fields = page.edits().map(|(field, value)| {
            let value = value.trim();
            let next = if value.is_empty() { "（空）" } else { value };
            format!("{}：{} → {next}", field.label, field.value)
        });
        let rules = self.changes().map(|(kind, blocked)| {
            let change = if blocked {
                "否 → 是"
            } else {
                "是 → 否"
            };
            format!("{}：{change}", kind.label())
        });
        let preview = fields.chain(rules).collect::<Vec<_>>().join("　·　");
        ui.text(&preview)
            .w_fill()
            .text_sm()
            .line_clamp(2)
            .tooltip(&preview);
    }
}

#[derive(Clone)]
struct GiftPreview {
    input: String,
    items: Result<Vec<i32>, String>,
}

#[derive(Clone, Default)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct CashAddDraft {
    template: CashTarget,
    gift_boxes: bool,
    items: String,
    lookup: String,
    id: String,
    price: String,
    #[serde(skip)]
    search: Option<(String, Vec<usize>)>,
    #[serde(skip)]
    gift_preview: Option<GiftPreview>,
}

impl GameDataUi {
    fn cash_layout(&self, format: CashShopFormat) -> CashLayout {
        self.location
            .cash_layout
            .or(self.detected_cash_layout.flatten())
            .unwrap_or_else(|| CashLayout::from_format(format))
    }

    pub(super) fn focus_cash_listing(
        &mut self,
        section: usize,
        row: usize,
        format: CashShopFormat,
    ) {
        let page_size = self.cash_layout(format).page_size();
        self.location.sub = section;
        self.location.selected = row;
        self.location.shelf_row = row / page_size;
        self.location.cash_query.clear();
        self.location.cash_page_input.clear();
        self.location.cash_job.clear();
        self.cash_filter = None;
    }

    pub(super) fn cash_shop_detail(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        doc: &Document,
        writable: bool,
    ) -> Option<Action> {
        let Detail::CashShop(shop) = &doc.detail else {
            return None;
        };
        if self.detected_cash_layout.is_none() {
            self.detected_cash_layout =
                Some(session.media.packs_root().and_then(CashLayout::detect));
        }
        let previous = self.location.cash_layout;
        let current_layout = self.cash_layout(shop.format);
        let text_scale = ui.theme().text_scale.max(1.0);
        ui.flow().w_fill().items_center().gap(10).children(|ui| {
            ui.heading(current_layout.label());
            ui.text(shop.format.label()).text_sm().muted();
            ui.spacer();
            ui.select(&mut self.location.cash_layout, &CashLayout::OPTIONS)
                .w(185.0 * text_scale)
                .aria_label("商城界面布局");
        });
        if previous != self.location.cash_layout {
            self.location.shelf_row = 0;
            self.location.cash_page_input.clear();
            self.location.cash_job.clear();
        }
        let layout = self.cash_layout(shop.format);
        if let Some(buttons) = &shop.buttons
            && let Some(action) = cash_button_editor(
                ui,
                buttons,
                &self.location.path,
                &mut self.cash_drafts.buttons,
                writable,
            )
        {
            return Some(action);
        }
        if shop.sections.is_empty() {
            ui.text("此商城资源没有已识别的商品表").muted();
            return None;
        }
        let location = &mut self.location;
        location.sub = location.sub.min(shop.sections.len() - 1);
        let previous = location.sub;
        if layout.is_cera() {
            cera_tabs(ui, shop, &mut location.sub);
        }
        let labels: Vec<_> = shop
            .sections
            .iter()
            .enumerate()
            .map(|(i, section)| {
                let name = section.group.map_or_else(
                    || section.tag.clone(),
                    |group| format!("{} · 组 {group}", section.tag),
                );
                let count = section
                    .products
                    .as_ref()
                    .map_or_else(|| "未识别".into(), |rows| rows.len().to_string());
                (i, format!("{} · {name} ({count})", i + 1))
            })
            .collect();
        let mut avatar_tags = HashSet::new();
        if layout.is_cera()
            && cera_category(&shop.sections[location.sub].tag) == "装扮"
            && shop.sections.iter().any(CashSection::is_weapon_avatar)
            && shop
                .sections
                .iter()
                .filter(|section| cera_category(&section.tag) == "装扮")
                .all(|section| {
                    let tag = normalize_cera_avatar_tag(&section.tag);
                    CERA_AVATAR_TABS.iter().any(|(key, _, _)| *key == tag)
                        && avatar_tags.insert(tag)
                })
        {
            cera_avatar_tabs(ui, shop, &mut location.sub);
        }
        ui.select(&mut location.sub, &labels)
            .w_fill()
            .aria_label(if layout.is_cera() {
                "全部商城商品表"
            } else {
                "商城分类"
            });
        if previous != location.sub {
            location.selected = 0;
            location.shelf_row = 0;
            location.cash_page_input.clear();
            location.cash_query.clear();
            location.cash_job.clear();
        }
        let section = &shop.sections[location.sub];
        let category = cera_category(&section.tag);
        let Some(products) = &section.products else {
            ui.text("这一分类的记录结构尚未识别，请在源脚本中查看。");
            return None;
        };
        let (columns, rows) = layout.grid();
        let page_size = layout.page_size();
        let mut query_changed = false;
        let add_key = (location.path.clone(), location.sub);
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            if writable
                && !self.cash_drafts.additions.contains_key(&add_key)
                && let Some(template) = shop.listing_template(location.sub)
            {
                let add = ui.button("新增商品").small().primary().clicked();
                let bulk = section.accepts_gift_boxes()
                    && ui.button("批量上架礼盒").small().outline().clicked();
                if add || bulk {
                    self.cash_drafts.additions.insert(
                        add_key.clone(),
                        CashAddDraft {
                            template: CashTarget::capture(section, template),
                            gift_boxes: bulk,
                            id: shop
                                .next_listing_id()
                                .map_or_else(String::new, |id| id.to_string()),
                            price: template
                                .price
                                .map_or_else(String::new, |price| price.to_string()),
                            ..CashAddDraft::default()
                        },
                    );
                }
            }
            query_changed = ui
                .text_input(&mut location.cash_query)
                .w_fill()
                .placeholder("搜索商品编号、物品 ID 或名称")
                .aria_label("搜索商城商品")
                .changed();
        });
        if query_changed {
            location.shelf_row = 0;
            location.cash_page_input.clear();
        }
        if writable && let Some(draft) = self.cash_drafts.additions.get_mut(&add_key) {
            self.cash_adding = true;
            let (edit, closed) = ui.key(&add_key, |ui| {
                add_draft(ui, index, shop, draft, location.sub, page_size)
            });
            if closed {
                self.cash_drafts.additions.remove(&add_key);
            }
            return edit;
        }
        if products.is_empty() {
            ui.text(if shop.listing_template(location.sub).is_some() {
                "本分类暂无商品"
            } else {
                "本分类暂无商品，当前资源缺少可确认的同类记录作为上架模板"
            })
            .muted();
            return None;
        }
        let old_job = location.cash_job.clone();
        if section.is_weapon_avatar() && layout.is_cera() {
            if self
                .cash_weapon_jobs
                .as_ref()
                .is_none_or(|jobs| jobs.section != location.sub)
            {
                if let Ok(source) = source.try_read() {
                    let mut by_item = HashMap::new();
                    for product in products {
                        by_item.entry(product.item).or_insert_with(|| {
                            index.item(product.item).map_or_else(Vec::new, |entry| {
                                CashShop::weapon_avatar_jobs(&source, &entry.path)
                            })
                        });
                    }
                    let keys: BTreeSet<_> = by_item
                        .values()
                        .flatten()
                        .filter(|key| key.as_str() != "all")
                        .map(String::as_str)
                        .collect();
                    let options = std::iter::once((String::new(), "全部职业".to_owned()))
                        .chain(
                            keys.into_iter()
                                .map(|key| (key.to_owned(), job_label(key).to_owned())),
                        )
                        .collect();
                    self.cash_weapon_jobs = Some(CashWeaponJobs {
                        section: location.sub,
                        by_item,
                        options,
                    });
                } else {
                    ui.request_repaint();
                    if !location.cash_job.is_empty() {
                        // Do not cache a false empty result while the archive is locked.
                        ui.text("正在读取武器装扮职业…").muted();
                        return None;
                    }
                }
            }
            if let Some(jobs) = self
                .cash_weapon_jobs
                .as_ref()
                .filter(|jobs| jobs.section == location.sub)
            {
                if !jobs
                    .options
                    .iter()
                    .any(|(key, _)| key == &location.cash_job)
                {
                    location.cash_job.clear();
                }
                if jobs.options.len() > 1 {
                    ui.select(&mut location.cash_job, &jobs.options)
                        .w(190.0 * text_scale)
                        .aria_label("武器装扮职业");
                }
            }
        } else {
            location.cash_job.clear();
        }
        if self
            .cash_filter
            .as_ref()
            .is_none_or(|f| f.section != location.sub)
        {
            self.cash_filter = Some(CashFilter::new(location.sub, products, index));
        }
        let filter = self.cash_filter.as_mut()?;
        filter.update(
            &location.cash_query,
            &location.cash_job,
            self.cash_weapon_jobs
                .as_ref()
                .filter(|jobs| jobs.section == location.sub),
        );
        let hits = &filter.hits;
        if old_job != location.cash_job {
            location.shelf_row = 0;
            location.cash_page_input.clear();
        }
        let pages = hits.len().div_ceil(page_size).max(1);
        location.shelf_row = location.shelf_row.min(pages.saturating_sub(1));
        let previous = location.shelf_row;
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            if ui
                .button("上一页")
                .small()
                .outline()
                .disabled(location.shelf_row == 0)
                .clicked()
            {
                location.shelf_row -= 1;
            }
            ui.text(format!("第 {} / {} 页", location.shelf_row + 1, pages))
                .mono();
            if ui
                .button("下一页")
                .small()
                .outline()
                .disabled(location.shelf_row + 1 == pages)
                .clicked()
            {
                location.shelf_row += 1;
            }
            if pages > 1 {
                let submitted = ui
                    .text_input(&mut location.cash_page_input)
                    .w(60)
                    .placeholder("页码")
                    .aria_label("跳到页码")
                    .submitted();
                let page = location
                    .cash_page_input
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|page| (1..=pages).contains(page));
                if (ui
                    .button("跳转")
                    .small()
                    .ghost()
                    .disabled(page.is_none())
                    .clicked()
                    || submitted)
                    && let Some(page) = page
                {
                    location.shelf_row = page - 1;
                    location.cash_page_input.clear();
                }
            }
            ui.spacer();
            let count = if hits.len() == products.len() {
                format!("共 {} 件商品", products.len())
            } else {
                format!("{} / {} 件商品", hits.len(), products.len())
            };
            ui.text(count).text_sm().muted();
        });
        if hits.is_empty() {
            ui.text("没有匹配的商品").muted();
            return None;
        }
        if previous != location.shelf_row {
            location.cash_page_input.clear();
            ui.request_repaint();
        }
        let start = location.shelf_row * page_size;
        let shown = hits[start..(start + page_size).min(hits.len())].to_vec();
        if !shown.contains(&location.selected) {
            location.selected = shown[0];
        }
        if session.media.packs().is_some()
            && let Ok(source) = source.try_read()
        {
            for &entry in &shown {
                let item = products[entry].item;
                self.shop_icons.entry(item).or_insert_with(|| {
                    index
                        .item(item)
                        .and_then(|entry| Icon::read_item(&source, &entry.path))
                });
            }
        }
        let bitmaps: Vec<_> = shown
            .iter()
            .map(|&i| self.shop_bitmap(session, products[i].item))
            .collect();
        let available = ui.available_width();
        let wide = available >= 660.0 * text_scale;
        let (style, width) = if wide {
            (Style::row().items_start(), (available * 0.54).min(675.0))
        } else {
            (Style::column(), available)
        };
        let mut action = None;
        ui.container(style.w_fill().gap(14)).children(|ui| {
            let selection = self.location.selected;
            let shelf = if wide {
                Style::column().w(width)
            } else {
                Style::column().w_fill()
            };
            ui.container(shelf)
                .min_w(0)
                .gap(10)
                .p(12)
                .rounded_md()
                .bg_surface()
                .children(|ui| {
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        let title = match layout {
                            CashLayout::Shelf => "货架",
                            CashLayout::Categories => "分类商品",
                            _ if section.is_weapon_avatar() => "武器装扮",
                            _ => category,
                        };
                        ui.heading(title);
                        ui.spacer();
                        ui.text(format!("{columns} 栏 × {rows} 行"))
                            .text_sm()
                            .muted();
                        ui.text(format!("本页 {}–{}", start + 1, start + shown.len()))
                            .text_sm()
                            .muted();
                    });
                    let card_width = (width - 24.0 - (columns - 1) as f32 * 8.0) / columns as f32;
                    for row in 0..rows {
                        ui.row().w_fill().gap(8).children(|ui| {
                            for col in 0..columns {
                                let slot = row * columns + col;
                                ui.column().w_fill().min_w(0).gap(4).children(|ui| {
                                    if let Some(&entry) = shown.get(slot) {
                                        ui.key(entry, |ui| {
                                            if product_card(
                                                ui,
                                                index,
                                                &products[entry],
                                                bitmaps[slot].as_ref(),
                                                selection == entry,
                                                card_width,
                                                layout,
                                            ) {
                                                self.location.selected = entry;
                                            }
                                        });
                                    } else if layout == CashLayout::Shelf {
                                        ui.button("空格位").w_fill().outline().disabled(true);
                                    }
                                });
                            }
                        });
                    }
                });
            let row = self.location.selected;
            let bitmap = shown
                .iter()
                .position(|i| *i == row)
                .and_then(|i| bitmaps[i].as_ref());
            let product = &products[row];
            ui.column()
                .w_fill()
                .min_w(0)
                .gap(8)
                .p(12)
                .rounded_md()
                .bg_surface()
                .children(|ui| {
                    ui.row().gap(8).items_center().children(|ui| {
                        if let Some(bitmap) = bitmap {
                            preview_bitmap(ui, bitmap, 30.0, "商城商品图标");
                        }
                        ui.heading(format!("商品 {}", product.id));
                    });
                    action = item_link(ui, index, product.item);
                    if writable {
                        let key = (self.location.path.clone(), self.location.sub, row);
                        if !self.cash_drafts.listings.contains_key(&key) {
                            ui.flow().gap(8).children(|ui| {
                                let append = ui.button("按模板上架").small().outline().clicked();
                                let replace = ui.button("替换物品").small().ghost().clicked();
                                if append || replace {
                                    let id = shop
                                        .next_listing_id()
                                        .map_or_else(String::new, |id| id.to_string());
                                    self.cash_drafts.listings.insert(
                                        key.clone(),
                                        CashDraft {
                                            template: CashTarget::capture(section, product),
                                            append,
                                            item: if append {
                                                product.item.to_string()
                                            } else {
                                                String::new()
                                            },
                                            id,
                                            price: product
                                                .price
                                                .map_or_else(String::new, |price| {
                                                    price.to_string()
                                                }),
                                            search: None,
                                        },
                                    );
                                }
                            });
                        }
                        if let Some(draft) = self.cash_drafts.listings.get_mut(&key) {
                            let (edit, closed) = ui.key(&key, |ui| {
                                listing_draft(
                                    ui,
                                    index,
                                    shop,
                                    draft,
                                    self.location.sub,
                                    row,
                                    product,
                                )
                            });
                            action = edit.or(action.take());
                            if closed {
                                self.cash_drafts.listings.remove(&key);
                            }
                            return;
                        }
                    }
                    ui.separator();
                    self.form.activate_bound(
                        format!(
                            "{}:{}:{row}:{}",
                            self.location.path, self.location.sub, product.id
                        ),
                        ProductDraft::numeric_fields(product),
                        doc,
                        crate::core::game_data::View::CashShop,
                    );
                    let page = self.form.pages.get_mut(&self.form.key).unwrap();
                    ProductDraft::bind(page, shop, self.location.sub, row, product);
                    self.form.fields(ui, writable);
                    self.form.show_footer = true;
                    let page = self.form.pages.get_mut(&self.form.key).unwrap();
                    if let Some(cash) = &mut page.cash
                        && !cash.rules.is_empty()
                    {
                        ui.separator();
                        ui.text("按钮规则 · 与商品数值一起应用")
                            .text_sm()
                            .font_bold();
                        for rule in &mut cash.rules {
                            ui.checkbox(&mut rule.blocked, rule.kind.label())
                                .disabled(!writable || page.conflict);
                        }
                    }
                    if !product.extra.is_empty() {
                        ui.text(format!("附加列　{}", product.extra.join(" / ")))
                            .text_sm()
                            .muted();
                    }
                });
        });
        action
    }
}

fn product_card(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    product: &CashProduct,
    bitmap: Option<&Bitmap>,
    active: bool,
    width: f32,
    layout: CashLayout,
) -> bool {
    let title = product_name(index, product);
    let mut label = format!("{} · {title} · 物品 {}", product.id, product.item);
    if let Some(price) = product.price {
        label.push_str(&format!(" · {price} {}", product.price_unit()));
    }
    let mut remaining = (width / ui.theme().text_scale.max(1.0) - 60.0).max(0.0);
    let title = title
        .char_indices()
        .find_map(|(at, ch)| {
            remaining -= if ch.is_ascii() { 8.0 } else { 14.0 };
            (remaining < 0.0).then_some(at)
        })
        .map_or_else(
            || std::borrow::Cow::Borrowed(title),
            |end| format!("{}…", &title[..end]).into(),
        );
    let button = ui.button(title).w_fill();
    let button = if active {
        button.primary()
    } else {
        button.outline()
    };
    let button = if layout.is_cera() {
        button
    } else if let Some(bitmap) = bitmap {
        button.icon(bitmap)
    } else {
        button.icon(IconName::Package)
    };
    let clicked = button.tooltip(&label).aria_label(&label).clicked();
    let style = Style::row().w_fill().items_center().gap(6);
    let footer = if layout.is_cera() {
        ui.container(style.h(30).px(6)).bg_muted().rounded_md()
    } else {
        ui.container(style.px(3))
    };
    footer.children(|ui| {
        if layout.is_cera() {
            if let Some(bitmap) = bitmap {
                preview_bitmap(ui, bitmap, 24.0, "商品图标");
            } else {
                ui.icon(IconName::Package);
            }
        }
        ui.text(format!("#{}", product.id)).text_sm().muted().mono();
        ui.spacer();
        if let Some(price) = product.price {
            ui.text(format!("{price} {}", product.price_unit()))
                .text_sm()
                .mono();
        }
    });
    clicked
}

fn listing_draft(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    shop: &CashShop,
    draft: &mut CashDraft,
    section: usize,
    row: usize,
    product: &CashProduct,
) -> (Option<Action>, bool) {
    ui.separator();
    ui.heading(if draft.append {
        "上架新商品"
    } else {
        "换入其他物品"
    });
    let item = item_search(ui, index, &mut draft.item, &mut draft.search, "新物品 ID");
    if let Some((_, entry)) = item {
        ui.text(index.item_name(entry)).text_sm();
    } else {
        ui.text("请选择当前 PVF 中的物品").text_sm().muted();
    }
    let mut append_id = None;
    if draft.append {
        ui.text_input(&mut draft.id)
            .w_fill()
            .placeholder("新商品编号")
            .aria_label("新商品编号");
        append_id = draft.id.trim().parse::<i32>().ok().filter(|id| *id > 0);
        if let Some(id) = append_id
            && !shop.listing_id_available(id)
        {
            ui.text(format!("商品编号 {id} 已被商品或规则占用"))
                .text_sm();
            append_id = None;
        }
    }
    let mut price = None;
    if draft.append && product.price.is_some() {
        let label = format!("新{}价格", product.price_unit());
        ui.text_input(&mut draft.price)
            .w_fill()
            .placeholder(&label)
            .aria_label(&label);
        price = draft
            .price
            .trim()
            .parse::<i32>()
            .ok()
            .filter(|price| *price >= 0);
    }
    let valid = if !draft.template.matches(&shop.sections[section], product) {
        ui.text("模板商品已变更，请核对后取消并重新选择。");
        false
    } else if draft.append {
        item.is_some() && append_id.is_some() && (product.price.is_none() || price.is_some())
    } else {
        item.is_some_and(|(id, _)| id != product.item)
    };
    ui.row().gap(8).children(|ui| {
        let confirm = ui
            .button(if draft.append {
                "确认上架"
            } else {
                "确认替换"
            })
            .small()
            .primary()
            .disabled(!valid)
            .clicked();
        let closed = ui.button("取消").small().ghost().clicked();
        let edit = item.filter(|_| confirm).map(|(id, entry)| {
            Action::EditCash(CashEdit::Listing {
                section,
                row,
                item: id,
                item_path: entry.path.clone(),
                append_id,
                price,
            })
        });
        (edit, closed)
    })
}

fn item_search<'a>(
    ui: &mut Ui<'_>,
    index: &'a GameIndex,
    input: &mut String,
    search: &mut Option<(String, Vec<usize>)>,
    label: &str,
) -> Option<(i32, &'a crate::core::game_data::Entry)> {
    ui.text_input(input)
        .w_fill()
        .placeholder("按物品名称或 ID 搜索")
        .aria_label(label);
    let query = input.trim().to_lowercase();
    if !query.is_empty() && query.parse::<i32>().is_err() {
        if search.as_ref().is_none_or(|(last, _)| *last != query) {
            *search = Some((
                query.clone(),
                index.matching_listing_items(&query).take(6).collect(),
            ));
        }
        let hits = &search.as_ref().unwrap().1;
        for &i in hits {
            let entry = &index.items[i];
            let id = entry.id.unwrap();
            if ui
                .button(format!("{} · {id}", index.item_name(entry)))
                .small()
                .outline()
                .w_fill()
                .clicked()
            {
                *input = id.to_string();
            }
        }
    }
    listing_item(index, input).ok()
}

fn gift_box_ids(
    index: &GameIndex,
    products: &[CashProduct],
    input: &str,
) -> Result<Vec<i32>, String> {
    let mut seen: HashSet<_> = products.iter().map(|product| product.item).collect();
    input
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '、' | ';' | '；'))
        .filter(|value| !value.is_empty())
        .map(|value| {
            let id = value
                .parse::<i32>()
                .ok()
                .filter(|id| *id > 0 && index.item(*id).is_some())
                .ok_or_else(|| format!("找不到物品 ID {value}"))?;
            if !seen.insert(id) {
                return Err(format!("物品 {id} 已在当前分类或本批次中"));
            }
            Ok(id)
        })
        .collect()
}

fn listing_item<'a>(
    index: &'a GameIndex,
    input: &str,
) -> Result<(i32, &'a crate::core::game_data::Entry), String> {
    input
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|id| *id > 0)
        .and_then(|id| index.item(id).map(|entry| (id, entry)))
        .ok_or_else(|| format!("找不到物品 ID {input}"))
}

fn append_rows(
    shop: &CashShop,
    template: &CashProduct,
    first: &str,
    price: &str,
    items: impl IntoIterator<Item = i32>,
) -> Result<Vec<CashListing>, String> {
    let first = first.trim().parse::<i32>().ok().filter(|id| *id > 0);
    let price = price.trim().parse::<i32>().ok().filter(|price| *price >= 0);
    items
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            let id = first
                .and_then(|first| first.checked_add(i32::try_from(i).ok()?))
                .ok_or("请输入有效的商品编号，批量编号必须在整数范围内")?;
            if !shop.listing_id_available(id) {
                return Err(format!("商品编号 {id} 已被商品或规则占用"));
            }
            if template.price.is_some() && price.is_none() {
                return Err(format!("请输入有效的{}价格", template.price_unit()));
            }
            Ok(CashListing { id, item, price })
        })
        .collect()
}

fn add_draft(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    shop: &CashShop,
    draft: &mut CashAddDraft,
    section: usize,
    page_size: usize,
) -> (Option<Action>, bool) {
    let Some(template) = shop.listing_template(section) else {
        ui.text("当前分类不再有可用模板，无法新增商品。");
        return (None, ui.button("取消新增").small().ghost().clicked());
    };
    let products = shop.sections[section]
        .products
        .as_deref()
        .unwrap_or_default();
    ui.column()
        .w_fill()
        .max_w(600)
        .gap(10)
        .p(14)
        .rounded_md()
        .bg_surface()
        .children(|ui| {
            ui.row().items_center().gap(10).children(|ui| {
                ui.heading(if draft.gift_boxes {
                    "批量上架现有礼盒"
                } else {
                    "新增商品"
                });
                ui.text(format!("沿用商品 #{} 的其余字段", template.id))
                    .text_sm()
                    .muted();
            });
            let picked = if draft.gift_boxes {
                ui.textarea(&mut draft.items)
                    .multiline(2)
                    .max_rows(4)
                    .w_fill()
                    .placeholder("粘贴礼盒物品 ID，按换行、空格或逗号分隔")
                    .aria_label("礼盒物品 ID 列表");
                if let Some((id, entry)) = item_search(
                    ui,
                    index,
                    &mut draft.lookup,
                    &mut draft.search,
                    "查找礼盒物品",
                ) && ui
                    .button(format!("加入清单 · {}", index.item_name(entry)))
                    .small()
                    .outline()
                    .clicked()
                {
                    if !draft.items.trim().is_empty() {
                        draft.items.push('\n');
                    }
                    draft.items.push_str(&id.to_string());
                    draft.lookup.clear();
                }
                if draft
                    .gift_preview
                    .as_ref()
                    .is_none_or(|preview| preview.input != draft.items)
                {
                    draft.gift_preview = Some(GiftPreview {
                        input: draft.items.clone(),
                        items: gift_box_ids(index, products, &draft.items),
                    });
                }
                draft.gift_preview.as_ref().unwrap().items.clone()
            } else {
                let item = item_search(
                    ui,
                    index,
                    &mut draft.items,
                    &mut draft.search,
                    "新增物品 ID",
                );
                Ok(item.map(|(id, _)| id).into_iter().collect())
            };
            ui.row().w_fill().gap(8).children(|ui| {
                ui.column().gap(4).children(|ui| {
                    ui.text(if draft.gift_boxes {
                        "起始商品编号"
                    } else {
                        "商品编号"
                    })
                    .text_sm();
                    ui.text_input(&mut draft.id)
                        .w(170)
                        .aria_label("新增商品编号");
                });
                if template.price.is_some() {
                    let unit = template.price_unit();
                    ui.column().gap(4).children(|ui| {
                        let prefix = if draft.gift_boxes { "统一" } else { "" };
                        ui.text(format!("{prefix}{unit}价格")).text_sm();
                        ui.text_input(&mut draft.price)
                            .w(170)
                            .aria_label(format!("新增{unit}价格"));
                    });
                }
            });
            let listings = picked.and_then(|items| {
                if !draft.template.matches(&shop.sections[section], template) {
                    return Err("分类或模板商品已变更，请核对后取消并重新新增。".into());
                }
                append_rows(shop, template, &draft.id, &draft.price, items)
            });
            match &listings {
                Ok(rows) if !rows.is_empty() => {
                    let old_pages = products.len().div_ceil(page_size);
                    let new_pages = (products.len() + rows.len()).div_ceil(page_size);
                    ui.text(format!(
                        "新增 {} 件 · 分类预览 {} → {} 页",
                        rows.len(),
                        old_pages,
                        new_pages
                    ))
                    .text_sm()
                    .font_bold();
                    for row in rows.iter().take(4) {
                        let entry = index.item(row.item).unwrap();
                        ui.text(format!(
                            "#{}　{}　·　物品 {}",
                            row.id,
                            index.item_name(entry),
                            row.item
                        ))
                        .text_sm();
                    }
                    if rows.len() > 4 {
                        ui.text(format!("另有 {} 件待上架", rows.len() - 4))
                            .text_sm()
                            .muted();
                    }
                }
                Err(error) => {
                    ui.text(error).text_sm();
                }
                _ => {}
            }
            ui.row().gap(8).children(|ui| {
                let submit = ui
                    .button(if draft.gift_boxes {
                        "确认批量上架"
                    } else {
                        "确认新增"
                    })
                    .small()
                    .primary()
                    .disabled(!listings.as_ref().is_ok_and(|rows| !rows.is_empty()))
                    .clicked();
                let close = ui.button("取消新增").small().ghost().clicked();
                let edit = listings.ok().filter(|_| submit).map(|listings| {
                    Action::EditCash(CashEdit::Append {
                        section,
                        listings,
                        gift_boxes: draft.gift_boxes,
                    })
                });
                (edit, close)
            })
        })
}

fn product_name<'a>(index: &'a GameIndex, product: &'a CashProduct) -> &'a str {
    let name = product.name.trim();
    if !name.is_empty() && !name.starts_with('[') && !name.starts_with("未找到字符串链接") {
        return name;
    }
    index
        .item(product.item)
        .map_or(if name.is_empty() { "—" } else { name }, |entry| {
            index.item_name(entry)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_product_fields_rebind_after_an_earlier_row_grows() {
        use crate::core::{
            archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
            game_data::{Detail, Document, View},
            text::TextEncoding,
        };
        let path = "etc/newcashshop.etc";
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"product offsets".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(
                path,
                b"[avatar]\n7001 801 1 0 0 5 0 0 -1\n7002 802 2 0 0 7 0 0 -1\n",
            )],
        ));
        let doc = Document::load(&source, path, View::CashShop).unwrap();
        let Detail::CashShop(shop) = &doc.detail else {
            unreachable!()
        };
        let product = &shop.sections[0].products.as_ref().unwrap()[1];
        let mut ui = GameDataUi::default();
        let key = "test product";
        ui.form.activate_bound(
            key.into(),
            ProductDraft::numeric_fields(product),
            &doc,
            View::CashShop,
        );
        let page = ui.form.pages.get_mut(key).unwrap();
        ProductDraft::bind(page, shop, 0, 1, product);
        page.values[3] = "345".into();
        source
            .replace_entry(
                path,
                b"[avatar]\n7001 801 1 0 0 100 0 0 -1\n7002 802 2 0 0 7 0 0 -1\n",
            )
            .unwrap();
        let shifted = Document::load(&source, path, View::CashShop).unwrap();
        let fields = page
            .cash
            .as_ref()
            .unwrap()
            .rebind_fields(&shifted, page)
            .unwrap();
        let encoded = shifted
            .encode_cash_form(&source, 0, 1, &fields, &[])
            .unwrap();
        assert_eq!(
            encoded,
            b"[avatar]\n7001 801 1 0 0 100 0 0 -1\n7002 802 2 0 0 345 0 0 -1\n"
        );
        source
            .replace_entry(
                path,
                b"[avatar]\n7001 801 1 0 0 100 0 0 -1\n7002 803 2 0 0 7 0 0 -1\n",
            )
            .unwrap();
        let changed = Document::load(&source, path, View::CashShop).unwrap();
        assert!(
            page.cash
                .as_ref()
                .unwrap()
                .rebind_fields(&changed, page)
                .is_err()
        );
    }

    #[test]
    fn listing_template_rejects_reused_product_ids_and_changed_terms() {
        use crate::core::{
            archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
            game_data::{Detail, Document, View},
            text::TextEncoding,
        };
        let path = "etc/newcashshop.etc";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"template".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(path, b"[avatar]\n7001 801 1 0 0 -1\n")],
        ));
        let Detail::CashShop(shop) = Document::load(&source, path, View::CashShop)
            .unwrap()
            .detail
        else {
            unreachable!()
        };
        let mut section = shop.sections[0].clone();
        let mut product = section.products.as_ref().unwrap()[0].clone();
        let template = CashTarget::capture(&section, &product);
        assert!(template.matches(&section, &product));
        product.item = 802;
        assert!(!template.matches(&section, &product));
        product.item = 801;
        product.fields[2].value = "2".into();
        assert!(!template.matches(&section, &product));
        product.fields[2].value = "1".into();
        section.group = Some(1);
        assert!(!template.matches(&section, &product));
    }

    #[test]
    fn product_filter_preserves_id_name_order_and_job_semantics() {
        let rows = [(101, 12, "sword"), (102, 13, "限定12"), (12, 14, "sword")]
            .into_iter()
            .map(|(id, item, name)| SearchProduct {
                id,
                item,
                mask: search_mask(name),
                name: name.into(),
            })
            .collect();
        let mut filter = CashFilter {
            section: 1,
            rows,
            query: String::new(),
            job: String::new(),
            hits: (0..3).collect(),
        };
        let jobs = CashWeaponJobs {
            section: 1,
            by_item: HashMap::from([(12, vec!["all".into()]), (13, vec!["mage".into()])]),
            options: vec![],
        };
        for (text, job, expected) in [
            (" SWo ", "", vec![0, 2]),
            ("12", "", vec![0, 1, 2]),
            ("12", "mage", vec![0, 1]),
            ("12", "fighter", vec![0]),
            ("限定", "", vec![1]),
            ("10", "", vec![]),
            ("", "", vec![0, 1, 2]),
        ] {
            filter.update(text, job, Some(&jobs));
            assert_eq!(filter.hits, expected);
        }
    }

    #[test]
    fn rule_only_drafts_change_the_stamp_and_survive_navigation() {
        let mut ui = GameDataUi::default();
        let key = "etc/test.etc:0:0:42".to_owned();
        ui.form.activate(key.clone(), std::iter::empty());
        let page = ui.form.pages.get_mut(&key).unwrap();
        page.cash = Some(ProductDraft {
            section: 0,
            row: 0,
            target: CashTarget::default(),
            rules: [CashRuleKind::Cart, CashRuleKind::Gift]
                .map(|kind| RuleDraft {
                    kind,
                    original: false,
                    blocked: false,
                })
                .to_vec(),
        });
        assert_eq!(ui.draft_stamp(), 0);
        let toggle = |ui: &mut GameDataUi, index: usize| {
            let cash = ui.form.pages.get_mut(&key).unwrap().cash.as_mut().unwrap();
            cash.rules[index].blocked = !cash.rules[index].blocked;
        };
        toggle(&mut ui, 0);
        let stamp = ui.draft_stamp();
        assert_ne!(stamp, 0);
        ui.form.activate("other".into(), std::iter::empty());
        assert_eq!(ui.draft_stamp(), stamp);
        toggle(&mut ui, 1);
        assert_ne!(ui.draft_stamp(), stamp);
        toggle(&mut ui, 0);
        assert_ne!(ui.draft_stamp(), stamp);
        toggle(&mut ui, 1);
        assert!(!ui.has_drafts());
        assert_eq!(ui.draft_stamp(), 0);
    }

    #[test]
    fn stamp_keeps_pending_listings_separate_from_button_changes_and_caches() {
        let mut ui = GameDataUi::default();
        let path = "cashshop/test.shp";
        let key = (path.to_owned(), 0);
        ui.cash_drafts.additions.insert(
            key.clone(),
            CashAddDraft {
                items: "12".into(),
                search: Some(("swo".into(), vec![1])),
                ..Default::default()
            },
        );
        let stamp = ui.draft_stamp();
        assert_ne!(stamp, 0);
        ui.reset_detail();
        assert_eq!(stamp, ui.draft_stamp());
        ui.cash_drafts.buttons.insert(
            path.into(),
            ButtonDraft {
                original: Vec::new(),
                input: "exit".into(),
            },
        );
        assert_ne!(stamp, ui.draft_stamp());
        ui.cash_drafts.applied(path, &CashEdit::Buttons(vec![]));
        assert_eq!(stamp, ui.draft_stamp());
        ui.cash_drafts
            .additions
            .get_mut(&key)
            .unwrap()
            .items
            .push('3');
        assert_ne!(stamp, ui.draft_stamp());
    }
}

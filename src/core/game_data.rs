// SPDX-License-Identifier: GPL-3.0-only
//! Content adapters for the PVF visual workbench.

mod appearance;
mod cash_shop;
mod index;
pub(crate) mod index_cache;
pub mod item;
mod map;
mod outfit;
mod quest;
mod references;
mod script;
#[cfg(feature = "gui")]
pub(crate) mod usages;
mod world_drop;

use std::{collections::BTreeMap, ops::Range};

use crate::core::{
    archive::Source,
    media::{DecodedImage, ImagePackLibrary},
    text::mixed::TextCodec,
};

pub use appearance::{EquipmentSet, Visual, VisualRow};
#[cfg(feature = "gui")]
pub(crate) use appearance::{MapAppearance, MapLayer, read_animation};
pub use cash_shop::{
    CashButtons, CashEdit, CashListing, CashProduct, CashRule, CashRuleKind, CashSection, CashShop,
    CashShopFormat,
};

pub fn is_cash_shop_path(path_lower: &str) -> bool {
    cash_shop::is_catalog(path_lower) || cash_shop::is_shop_file(path_lower)
}
pub use index::{Entry, GameIndex, PartSetEntry, PartSetSlot, SkillGroup, SkillJob};
#[cfg(feature = "gui")]
pub(crate) use index::{IndexProgress, MapRegistry, search_mask};
pub use index_cache::{
    CacheDirSource, CacheUsage, IndexCacheConfig, apply_cache_config, clear_cache_dir,
    default_cache_directory, inspect_cache_usage, resolve_cache_status, resolve_cache_status_for,
    validate_custom_cache_dir,
};
pub use item::{
    AvatarOption, Emancipate, EnchantEntry, Item, ItemKind, ItemSummary, JOB_OPTIONS, MonsterCard,
    PART_OPTIONS, PackageCategory, PackageContents, Recipe, SUBTYPE_OPTIONS, SkillEffect,
    UseEffect, UseEffectLink, clean_display_text, job_bit, job_label, normalize_job_key,
    part_label, rarity_name, rarity_short, subtype_label,
};
pub use map::{MapPlacement, PlacementKind};
pub use outfit::{Outfit, OutfitImage};
pub use quest::{
    ClearGoal, ConditionKind, DropSourceKind, GRADES, HuntEnemyGoal, HuntMonsterGoal, OTHER_GRADE,
    Quest, QuestCondition, QuestConditionData, QuestDropRow, QuestEdit, QuestNode, QuestRewards,
    QuestSummary, RewardItem, RewardKind, SeekingGoal, clear_sub_type_label, clear_sub_type_params,
    difficulty_label, enemy_type_label, grade_label, job_id_label,
};
pub use references::{Reference, ReferenceKind};
use script::{Atom, Script, Section, Value};
pub use world_drop::{DropBand, DropEdit, DropTable};

const MAX_FORM_FIELDS: usize = 512;

type ScriptPatch = (Range<usize>, Vec<u8>);

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct NumberField {
    pub label: String,
    pub value: String,
    span: Range<usize>,
    kind: NumberKind,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
enum NumberKind {
    Int { min: i32, max: i32 },
    Float,
}

impl NumberField {
    #[cfg(feature = "gui")]
    pub(crate) fn same_input(&self, other: &Self) -> bool {
        self.kind == other.kind && self.label == other.label && self.value == other.value
    }

    fn int(label: impl Into<String>, atom: &Atom, min: i32, max: i32) -> Option<Self> {
        Some(Self {
            label: label.into(),
            value: atom.int()?.to_string(),
            span: atom.span.clone(),
            kind: NumberKind::Int { min, max },
        })
    }

    fn number(label: String, atom: &Atom) -> Option<Self> {
        if matches!(atom.value, Value::Float(n) if n.is_finite()) {
            Some(Self {
                label,
                value: atom.label(),
                span: atom.span.clone(),
                kind: NumberKind::Float,
            })
        } else {
            Self::int(label, atom, i32::MIN, i32::MAX)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Icon {
    pub path: String,
    pub frame: usize,
}

impl Icon {
    pub(crate) fn read_script(source: &Source, path: &str) -> Option<Self> {
        image_ref(&Script::read(source, path)?, "icon")
    }

    #[cfg(feature = "gui")]
    pub(crate) fn read_item(source: &Source, path: &str) -> Option<Self> {
        let script = Script::read(source, path)?;
        let item_name = script
            .string("name")
            .or_else(|| script.string("name2"))
            .unwrap_or_default()
            .trim();
        let item_name = item_name
            .strip_prefix(crate::core::text::mixed::GBK_MARKER_STR)
            .unwrap_or(item_name)
            .trim_start();
        if matches!(
            item_name,
            "不使用" | "未使用" | "미사용" | "사용안함" | "사용 안 함" | "使用しない"
        ) || item_name.eq_ignore_ascii_case("unused")
        {
            return None;
        }
        image_ref(&script, "icon")
    }

    pub fn decode(&self, packs: &ImagePackLibrary) -> Option<DecodedImage> {
        self.decode_while(packs, None)
    }

    pub(crate) fn decode_while(
        &self,
        packs: &ImagePackLibrary,
        active: Option<&(dyn Fn() -> bool + Sync)>,
    ) -> Option<DecodedImage> {
        let image = packs
            .decode_img_frame_exact(&self.path, self.frame, active)
            .ok()?;
        image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[3] != 0)
            .then_some(image)
    }
}

#[cfg(feature = "gui")]
pub(crate) fn read_item_tree_fields(
    source: &Source,
    path: &str,
    include_icon: bool,
) -> (Option<i32>, Option<Icon>, Option<String>) {
    let Some(script) = Script::read(source, path) else {
        return (None, None, None);
    };
    let icon = include_icon.then(|| image_ref(&script, "icon")).flatten();
    let title = ["name", "name2"]
        .into_iter()
        .find_map(|key| crate::core::archive::script_name::clean_tree_name(script.string(key)?));
    (item_rarity(&script), icon, title)
}

#[cfg(feature = "gui")]
#[derive(Default)]
pub(crate) struct ScriptTreeFields {
    pub icon: Option<Icon>,
    pub title: Option<String>,
    pub description: Option<String>,
}

fn skill_description(script: &Script, max_chars: usize) -> String {
    // Join valid atoms and expand escaped line breaks as we go. A short hover
    // should never assemble a second, full-size copy of a long description.
    for key in ["explain", "basic explain"] {
        let mut chars = script
            .field(key)
            .iter()
            .filter_map(|atom| atom.text())
            .map(|text| {
                text.trim()
                    .trim_start_matches(crate::core::text::mixed::GBK_MARKER_STR)
                    .trim()
            })
            .filter(|text| {
                !text.is_empty()
                    && !text.starts_with("未找到字符串")
                    && crate::core::script::syntax::parse_string_link(text).is_none()
            })
            .flat_map(|text| text.split("\\n"))
            .flat_map(|line| std::iter::once('\n').chain(line.chars()))
            .skip(1);
        let mut description: String = chars.by_ref().take(max_chars).collect();
        if chars.next().is_some() {
            description.push('…');
        }
        if !description.is_empty() {
            return description;
        }
    }
    String::new()
}

#[cfg(feature = "gui")]
pub(crate) fn read_script_tree_fields(
    source: &Source,
    path: &str,
    raw: &[u8],
    include_icon: bool,
) -> ScriptTreeFields {
    let archive_title = || source.script_name_from_bytes_typed(path, raw, None);
    if path.ends_with(".map") {
        return ScriptTreeFields {
            title: archive_title(),
            ..Default::default()
        };
    }
    let valid_title = |title: &String| {
        !title.is_empty()
            && title != file_name(path)
            && !title.starts_with("未找到字符串")
            && crate::core::script::syntax::parse_string_link(title).is_none()
    };
    // Use the cheap title reader first when we don't need an icon or skill details.
    let title_only = !path.ends_with(".skl") && !include_icon;
    if title_only && let Some(title) = archive_title().filter(valid_title) {
        return ScriptTreeFields {
            title: Some(title),
            ..Default::default()
        };
    }
    let script = Script::parse(source, path, raw);
    let title = script
        .as_ref()
        .and_then(|script| {
            ["name", "name2"].into_iter().find_map(|key| {
                crate::core::archive::script_name::clean_tree_name(script.string(key)?)
                    .filter(valid_title)
            })
        })
        .or_else(|| {
            if path.ends_with(".skl") || (path.ends_with(".mob") && !title_only) {
                archive_title().filter(valid_title)
            } else {
                None
            }
        });
    let icon = script
        .as_ref()
        .filter(|_| include_icon)
        .and_then(|s| image_ref(s, "icon"));
    let description = script
        .as_ref()
        .filter(|_| path.ends_with(".skl"))
        .map(|script| skill_description(script, 512))
        .filter(|s| !s.is_empty());
    ScriptTreeFields {
        icon,
        title,
        description,
    }
}

#[derive(Debug)]
pub struct SkillPreview {
    pub name: String,
    pub icon: Option<Icon>,
}

impl SkillPreview {
    pub fn from_bytes(source: &Source, path: &str, raw: &[u8]) -> Option<Self> {
        if !path.ends_with(".skl") {
            return None;
        }
        Some(match Script::parse(source, path, raw) {
            Some(script) => Self::from_script(&script, path),
            None => Self {
                name: file_name(path).into(),
                icon: None,
            },
        })
    }

    fn from_script(script: &Script, path: &str) -> Self {
        Self {
            name: name(script, path, &["name", "name2"]),
            icon: image_ref(script, "icon"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Shop {
    pub daily: bool,
    pub npc: Option<i32>,
    pub kind: String,
    pub message: Option<String>,
    pub tabs: Vec<ShopTab>,
    pub format: ShopFormat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShopFormat {
    #[default]
    Auto,
    Fixed,
    Tabbed,
}

#[derive(Clone, Debug)]
pub struct ShopTab {
    pub name: String,
    pub category: Option<i32>,
    pub slots: Vec<(i32, NumberField)>,
    page: (usize, usize),
    append_at: Option<usize>,
    dynamic: bool,
}

#[derive(Clone, Debug)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub icon: Option<Icon>,
    pub learning: SkillLearning,
    pub groups: Vec<(String, Vec<NumberField>)>,
    pub level_columns: BTreeMap<usize, usize>,
}

impl Skill {
    pub fn level_row(&self, group: usize, rank: usize) -> Option<&[NumberField]> {
        let columns = *self.level_columns.get(&group)?;
        let start = rank.checked_sub(1)?.checked_mul(columns)?;
        self.groups
            .get(group)?
            .1
            .get(start..start.checked_add(columns)?)
    }
}

#[derive(Clone, Debug, Default)]
pub struct SkillLearning {
    pub first: Option<i32>,
    pub interval: Option<i32>,
    pub maximum: Option<i32>,
    pub prerequisite: Vec<(i32, i32)>,
    pub growtype_caps: Option<Vec<i32>>,
    pub awakening_caps: Option<Vec<i32>>,
    /// When `Some(n)`, `awakening_caps` uses the 110-version stage-major layout
    /// (`[awakening maximum level]`, `caps[stage * n + growtype]`).
    /// When `None`, `awakening_caps` uses the legacy growtype-major layout
    /// (`[second growtype maximum level]`, `caps[growtype * 2 + stage]`).
    pub awakening_slots: Option<usize>,
    pub growtype_fitness: Option<Vec<i32>>,
    pub awakening_fitness: Option<Vec<i32>>,
    pub sp: Vec<i32>,
    pub tp: Vec<i32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Awakening {
    #[default]
    None,
    First,
    Second,
    Third,
}

impl Awakening {
    pub const ALL: [Self; 4] = [Self::None, Self::First, Self::Second, Self::Third];

    pub fn stage(self) -> usize {
        self as usize
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SkillContext {
    pub growtype: Option<usize>,
    pub awakening: Awakening,
}

#[derive(Clone, Copy)]
pub struct SkillLimits {
    pub cap: Option<i32>,
    first: Option<i32>,
    interval: Option<i32>,
}

impl SkillLearning {
    pub fn storage_cap(&self) -> Option<i32> {
        // Both client loaders enlarge the global capacity to hold every
        // regular growtype. The selected growtype controls learning itself.
        self.maximum
            .into_iter()
            .chain(self.growtype_caps.iter().flatten().copied())
            .max()
    }

    pub fn awakening_cap(&self, job: usize, stage: usize) -> Option<i32> {
        let caps = self.awakening_caps.as_deref().filter(|c| !c.is_empty())?;
        if let Some(slots) = self.awakening_slots {
            (job < slots)
                .then(|| caps.get(stage.checked_mul(slots)? + job).copied())
                .flatten()
        } else {
            caps.chunks(2).nth(job)?.get(stage).copied()
        }
    }

    pub(crate) fn awakening_slot_count(&self) -> usize {
        let Some(caps) = self.awakening_caps.as_deref().filter(|c| !c.is_empty()) else {
            return 0;
        };
        self.awakening_slots
            .unwrap_or_else(|| caps.len().div_ceil(2))
    }

    pub fn limits(&self, context: SkillContext) -> SkillLimits {
        let ordinary = self
            .growtype_caps
            .as_deref()
            .filter(|caps| !caps.is_empty());
        let awakened = self
            .awakening_caps
            .as_deref()
            .filter(|caps| !caps.is_empty());
        let cap = match (context.growtype, ordinary, awakened) {
            (_, None, None) => self.maximum,
            (Some(job), _, _) => {
                let regular = match ordinary {
                    Some(caps) => caps.get(job).copied(),
                    None => (job < self.awakening_slot_count()).then_some(0),
                };
                let stage_cap =
                    context.awakening.stage().checked_sub(1).and_then(|stage| {
                        (0..=stage).rev().find_map(|s| self.awakening_cap(job, s))
                    });
                regular.into_iter().chain(stage_cap).max()
            }
            (None, _, _) => None,
        };
        SkillLimits {
            cap: cap.filter(|&cap| cap >= 0),
            first: self.first,
            interval: self.interval,
        }
    }

    pub fn learning_cost(&self, rank: i32) -> Option<(i32, i32)> {
        let index = usize::try_from(rank.checked_sub(1)?).ok()?;
        let cost = |table: &[i32]| table.get(index).or_else(|| table.last()).copied();
        match (cost(&self.sp), cost(&self.tp)) {
            (None, None) => None,
            (sp, tp) => Some((sp.unwrap_or_default(), tp.unwrap_or_default())),
        }
    }
}

impl SkillLimits {
    pub fn next_rank(&self, level: i32) -> Option<(i32, i32)> {
        self.next_rank_after(level, 0)
    }

    pub fn next_rank_after(&self, level: i32, granted: i32) -> Option<(i32, i32)> {
        let rank = self.rank_at_level(level)?.max(granted).checked_add(1)?;
        self.level_for_rank(rank).map(|threshold| (rank, threshold))
    }

    /// Character level for purchasing this rank, before other learning conditions.
    pub fn level_for_rank(&self, rank: i32) -> Option<i32> {
        if rank < 1 || self.cap.is_some_and(|maximum| rank > maximum) {
            return None;
        }
        let first = self.first?;
        if rank == 1 {
            return Some(first);
        }
        first.checked_add(
            self.interval
                .filter(|interval| *interval > 0)?
                .checked_mul(rank - 1)?,
        )
    }

    pub fn rank_at_level(&self, level: i32) -> Option<i32> {
        let cap = self.cap?;
        if cap == 0 {
            return Some(0);
        }
        let difference = level.checked_sub(self.first?)?;
        if difference < 0 {
            return Some(0);
        }
        if cap == 1 {
            return Some(1);
        }
        Some(
            self.interval
                .filter(|&interval| interval > 0)
                .map_or(1, |interval| {
                    1_i32.saturating_add(difference / interval).min(cap)
                }),
        )
    }

    pub fn has_known_rank_interval(&self) -> bool {
        self.interval.is_some_and(|interval| interval > 0)
    }

    pub fn rank_starting_at(&self, level: i32) -> Option<i32> {
        let first = self.first?;
        if level == first {
            return self.level_for_rank(1).map(|_| 1);
        }
        let difference = level.checked_sub(first)?;
        let interval = self.interval.filter(|interval| *interval > 0)?;
        if difference < 0 || difference % interval != 0 {
            return None;
        }
        let rank = (difference / interval).checked_add(1)?;
        self.level_for_rank(rank).map(|_| rank)
    }
}

#[derive(Clone, Debug)]
pub struct SkillTree {
    pub variants: Vec<SkillBranch>,
}

#[derive(Clone, Debug)]
pub struct SkillBranch {
    pub name: String,
    pub key: String,
    pub slot: Option<usize>,
    pub nodes: Vec<SkillNode>,
}

#[derive(Clone, Debug)]
pub struct SkillNode {
    pub id: i32,
    pub x: i32,
    pub y: i32,
    pub pixels: bool,
    pub fields: Vec<NumberField>,
}

#[derive(Clone, Debug)]
pub struct PrizePool {
    pub kind: String,
    pub fallback: Option<(i32, i32)>,
    pub prizes: Vec<(i32, i32, i32)>,
    pub rate_base: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum View {
    Quest,
    Shop,
    CashShop,
    Drops,
    Skill,
    Tree,
    Item,
}

#[derive(Clone, Debug)]
pub enum Detail {
    Quest(Box<Quest>),
    Shop(Shop),
    CashShop(CashShop),
    Drops(DropTable),
    Skill(Skill),
    Tree(SkillTree),
    Item(Box<Item>),
}

pub struct Document {
    pub path: String,
    pub detail: Detail,
    pub editable: bool,
    original: Vec<u8>,
    #[cfg(feature = "gui")]
    draft_base: std::sync::OnceLock<(usize, u32)>,
    text: Option<String>,
    codec: TextCodec,
}

impl Document {
    pub fn item_icon(source: &Source, path: &str) -> Option<Icon> {
        Icon::read_script(source, path)
    }

    pub fn load(source: &Source, path: &str, view: View) -> Result<Self, String> {
        Self::load_with_shop_format(source, path, view, ShopFormat::Auto)
    }

    pub fn load_with_shop_format(
        source: &Source,
        path: &str,
        view: View,
        format: ShopFormat,
    ) -> Result<Self, String> {
        let original = source.read_file(path);
        Self::load_from_bytes(source, path, original, view, format)
    }

    pub fn load_from_bytes(
        source: &Source,
        path: &str,
        original: Vec<u8>,
        view: View,
        format: ShopFormat,
    ) -> Result<Self, String> {
        Self::load_from_bytes_inner(source, path, original, view, format, true, None)
    }

    #[cfg(feature = "gui")]
    pub(crate) fn load_readonly_bytes(
        source: &Source,
        path: &str,
        original: &[u8],
        view: View,
        nkpi_type: Option<i32>,
    ) -> Result<Self, String> {
        Self::load_from_bytes_inner(
            source,
            path,
            original.to_vec(),
            view,
            ShopFormat::Auto,
            false,
            nkpi_type,
        )
    }

    fn load_from_bytes_inner(
        source: &Source,
        path: &str,
        original: Vec<u8>,
        view: View,
        format: ShopFormat,
        check_editable: bool,
        nkpi_type: Option<i32>,
    ) -> Result<Self, String> {
        let script = if view == View::CashShop
            && original.is_empty()
            && source.entry_size(path) == Some(0)
        {
            Script {
                atoms: Vec::new(),
                sections: Vec::new(),
                text: Some(String::new()),
                partial_tail: false,
            }
        } else {
            Script::parse_with_type(source, path, &original, nkpi_type)
                .ok_or("无法读取此条目的结构化数据")?
        };
        let detail = match view {
            View::Quest => Detail::Quest(Box::new(Quest::read(
                &script,
                &original,
                matches!(source, Source::Classic(_)),
                source.effective_encoding(),
            ))),
            View::Shop => Detail::Shop(shop(
                &script,
                script.text.as_ref().map_or(original.len(), String::len),
                format,
            )?),
            View::CashShop => Detail::CashShop(cash_shop::read(
                &script,
                cash_shop::format(source, path).ok_or("不是已知的商城资源")?,
                cash_shop::is_mileage_catalog(path),
                script.text.as_ref().map_or(original.len(), String::len),
            )?),
            View::Drops => Detail::Drops(world_drop::read(&script)?),
            View::Skill => Detail::Skill(skill(&script, path)),
            View::Tree => Detail::Tree(skill_tree(&script)),
            View::Item => Detail::Item(Box::new(item::parse_item(&script, path))),
        };
        let editable = check_editable
            && !matches!(&detail, Detail::Shop(shop) if shop.daily || shop.tabs.is_empty())
            && !script.partial_tail
            && source.can_edit()
            && script.text.as_ref().is_none_or(|text| {
                encode_text(source, path, text, &original, text)
                    .is_ok_and(|bytes| bytes == original)
            });
        Ok(Self {
            path: path.into(),
            detail,
            editable,
            original,
            #[cfg(feature = "gui")]
            draft_base: std::sync::OnceLock::new(),
            text: script.text,
            codec: source.text_codec(),
        })
    }

    pub(crate) fn original(&self) -> &[u8] {
        &self.original
    }

    #[cfg(feature = "gui")]
    pub(crate) fn draft_base(&self) -> (usize, u32) {
        *self
            .draft_base
            .get_or_init(|| (self.original.len(), crc32fast::hash(&self.original)))
    }

    fn numeric_patches(
        &self,
        numbers: &[(&NumberField, &str)],
        owns: impl Fn(&NumberField) -> bool,
    ) -> Result<Vec<ScriptPatch>, String> {
        let mut patches = Vec::with_capacity(numbers.len());
        for (field, value) in numbers {
            if !owns(field) {
                return Err("字段不属于当前表单".into());
            }
            let value = value.trim();
            if value == field.value {
                continue;
            }
            let (bits, text) = match field.kind {
                NumberKind::Int { min, max } => {
                    let n: i32 = value
                        .parse()
                        .map_err(|_| format!("{}需要整数", field.label))?;
                    if !(min..=max).contains(&n) {
                        return Err(format!("{}的范围为 {min} 至 {max}", field.label));
                    }
                    (encode_binary_int_span(n, field.span.len()), n.to_string())
                }
                NumberKind::Float => {
                    let n: f32 = value
                        .parse()
                        .map_err(|_| format!("{}需要数值", field.label))?;
                    if !n.is_finite() {
                        return Err(format!("{}需要有限数值", field.label));
                    }
                    (
                        n.to_le_bytes().to_vec(),
                        crate::core::archive::classic::compiler::format_float(n),
                    )
                }
            };
            let bytes = if self.text.is_some() {
                text.into_bytes()
            } else {
                bits
            };
            patches.push((field.span.clone(), bytes));
        }
        Ok(patches)
    }

    pub(crate) fn encode(
        &self,
        source: &Source,
        numbers: &[(&NumberField, &str)],
        slot_change: Option<ShopSlotChange>,
    ) -> Result<Vec<u8>, String> {
        self.check_writable(source)?;
        let mut patches = self.numeric_patches(numbers, |field| self.contains_field(field))?;
        if let Detail::Quest(q) = &self.detail {
            q.validate(numbers)?;
        }
        if let Some(change) = slot_change {
            let Detail::Shop(shop) = &self.detail else {
                return Err("当前条目不是商店".into());
            };
            match change {
                ShopSlotChange::Append { tab, items } => {
                    let tab = shop.tabs.get(tab).ok_or("货架不存在")?;
                    if items.is_empty() || items.len() > 512 || items.iter().any(|&id| id <= 0) {
                        return Err("批量上架需要 1 至 512 个有效编号".into());
                    }
                    self.append_shop_ids(source, tab, items, &mut patches)?;
                }
                ShopSlotChange::RemoveMany { tab, indices } => {
                    let tab = shop.tabs.get(tab).ok_or("货架不存在")?;
                    if indices.is_empty()
                        || indices.len() > 512
                        || !indices.is_sorted_by(|a, b| a < b)
                    {
                        return Err("请选择 1 至 512 个不同格位".into());
                    }
                    for i in indices {
                        let (id, field) = tab.slots.get(i).ok_or("货架格不存在")?;
                        if *id <= 0 {
                            return Err("选中商品已不存在".into());
                        }
                        if tab.dynamic {
                            let start = field.span.start - usize::from(self.text.is_none());
                            patches.push((start..field.span.end, Vec::new()));
                        } else {
                            patches.extend(self.numeric_patches(&[(field, "-1")], |_| true)?);
                        }
                    }
                }
                ShopSlotChange::Remove { tab, index } => {
                    let tab = shop.tabs.get(tab).ok_or("货架不存在")?;
                    if !tab.dynamic {
                        return Err("固定货架使用空格位".into());
                    }
                    let (_, field) = tab.slots.get(index).ok_or("货架格不存在")?;
                    let start = field.span.start - usize::from(self.text.is_none());
                    patches.push((start..field.span.end, Vec::new()));
                }
                ShopSlotChange::Place {
                    tab,
                    index,
                    item_id,
                } => {
                    let tab = shop.tabs.get(tab).ok_or("货架不存在")?;
                    let gap = index.checked_sub(tab.slots.len()).ok_or("货架格已存在")?;
                    if item_id <= 0 || gap > 48 || gap > 0 && tab.dynamic {
                        return Err("无法在该格位放入商品".into());
                    }
                    self.append_shop_ids(
                        source,
                        tab,
                        std::iter::repeat_n(-1, gap).chain([item_id]),
                        &mut patches,
                    )?;
                }
                ShopSlotChange::MoveToEnd { tab, from } => {
                    let tab = shop.tabs.get(tab).ok_or("货架不存在")?;
                    let (id, field) = tab.slots.get(from).ok_or("货架格不存在")?;
                    if !tab.dynamic || *id <= 0 {
                        return Err("无法把该商品移到货架末尾".into());
                    }
                    if from + 1 < tab.slots.len() {
                        let start = field.span.start - usize::from(self.text.is_none());
                        patches.push((start..field.span.end, Vec::new()));
                        self.append_shop_ids(source, tab, [*id], &mut patches)?;
                    }
                }
            }
        }

        let cash_to_validate = match &self.detail {
            Detail::CashShop(shop) if self.cash_numeric_edit_needs_check(shop, &patches) => {
                Some(shop)
            }
            _ => None,
        };
        let bytes = self.encode_patches(source, patches)?;
        if let Some(shop) = cash_to_validate {
            self.checked_cash_layout(source, shop, &bytes)?;
        }
        Ok(bytes)
    }

    fn check_writable(&self, source: &Source) -> Result<(), String> {
        if !self.editable || !source.can_edit() {
            return Err("当前条目不能以表单方式写入".into());
        }
        if self.codec != source.text_codec() {
            return Err("封包编码已切换，请重新打开表单后再提交".into());
        }
        Ok(())
    }

    fn encode_patches(
        &self,
        source: &Source,
        patches: Vec<(Range<usize>, Vec<u8>)>,
    ) -> Result<Vec<u8>, String> {
        if patches.is_empty() {
            return Ok(self.original.clone());
        }
        if let Some(text) = &self.text {
            let new_text = String::from_utf8(splice(text.as_bytes(), patches)?)
                .map_err(|_| "修改后的文本编码无效")?;
            let encoded = encode_text(source, &self.path, &new_text, &self.original, text)?;
            let rendered = source.render_bytes(
                &self.path,
                &encoded,
                crate::core::archive::DecompileMode::Compatible,
                false,
            );
            if matches!(rendered, crate::core::archive::Rendered::Text { text, .. } if text == new_text)
            {
                Ok(encoded)
            } else {
                Err("修改后的脚本无法保持原编码，请在源脚本中检查".into())
            }
        } else {
            splice(&self.original, patches)
        }
    }

    fn append_shop_ids(
        &self,
        source: &Source,
        tab: &ShopTab,
        ids: impl IntoIterator<Item = i32>,
        patches: &mut Vec<(Range<usize>, Vec<u8>)>,
    ) -> Result<(), String> {
        let at = tab.append_at.ok_or("未识别到可插入的货架边界")?;
        let mut bytes = Vec::new();
        if let Some(text) = &self.text {
            let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
            for id in ids {
                bytes.extend(format!("{newline}{id}{newline}").bytes());
            }
        } else {
            let op = if matches!(source, Source::Classic(_)) {
                2
            } else {
                0
            };
            for id in ids {
                bytes.push(op);
                bytes.extend(id.to_le_bytes());
            }
        }
        patches.push((at..at, bytes));
        Ok(())
    }

    fn contains_field(&self, field: &NumberField) -> bool {
        match &self.detail {
            Detail::Shop(shop) => shop
                .tabs
                .iter()
                .flat_map(|tab| &tab.slots)
                .any(|(_, candidate)| candidate == field),
            Detail::CashShop(shop) => shop
                .sections
                .iter()
                .filter_map(|section| section.products.as_ref())
                .flatten()
                .any(|product| product.owns_numeric(field)),
            Detail::Skill(skill) => skill
                .groups
                .iter()
                .any(|(_, fields)| fields.contains(field)),
            Detail::Tree(tree) => tree
                .variants
                .iter()
                .flat_map(|branch| &branch.nodes)
                .any(|node| node.fields.contains(field)),
            Detail::Quest(q) => q.fields.contains(field),
            Detail::Drops(_) | Detail::Item(_) => false,
        }
    }
}

#[derive(Clone)]
pub enum ShopSlotChange {
    Append {
        tab: usize,
        items: Vec<i32>,
    },
    RemoveMany {
        tab: usize,
        indices: Vec<usize>,
    },
    Remove {
        tab: usize,
        index: usize,
    },
    Place {
        tab: usize,
        index: usize,
        item_id: i32,
    },
    MoveToEnd {
        tab: usize,
        from: usize,
    },
}

fn encode_text(
    source: &Source,
    path: &str,
    text: &str,
    original: &[u8],
    before: &str,
) -> Result<Vec<u8>, String> {
    let is_utf16_entry = matches!(
        source,
        Source::Nkpi(pack) if pack.find(path).is_some_and(|e| e.data_type == 3)
    ) || matches!(
        source,
        Source::Protected(pack) if pack.find(path).is_some_and(|r| r.data_type == 3)
    );
    if is_utf16_entry {
        // Keep the BOM and trailing NULs stripped by the archive text renderer.
        let mut out = Vec::new();
        if original.starts_with(&[0xff, 0xfe]) {
            out.extend_from_slice(&[0xff, 0xfe]);
        }
        out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let marker = usize::from(original.starts_with(&[0xff, 0xfe])) * 2;
        let used = marker + before.encode_utf16().count() * 2;
        out.extend(original.get(used..).ok_or("UTF-16LE 文本范围无效")?);
        return Ok(out);
    }
    source.encode_entry_text(path, text, original)
}

pub(super) fn encode_binary_int_span(n: i32, span_len: usize) -> Vec<u8> {
    if span_len == 9 {
        // Paired NKPI op=9 i64 token: `[9, hi..4, 9, lo..4]`, where `span` covers `[hi..4, 9, lo..4]`.
        let hi = (i64::from(n) >> 32) as i32;
        let mut out = Vec::with_capacity(9);
        out.extend_from_slice(&hi.to_le_bytes());
        out.push(9);
        out.extend_from_slice(&n.to_le_bytes());
        out
    } else {
        n.to_le_bytes().to_vec()
    }
}

fn splice(original: &[u8], mut patches: Vec<(Range<usize>, Vec<u8>)>) -> Result<Vec<u8>, String> {
    patches.sort_unstable_by_key(|(range, _)| range.start);
    let mut bytes = Vec::with_capacity(original.len());
    let mut from = 0;
    let mut previous_start = None;
    for (range, value) in patches {
        if range.start < from || previous_start == Some(range.start) {
            return Err("修改范围重叠".into());
        }
        if range.start > range.end || range.end > original.len() {
            return Err("修改范围无效".into());
        }
        bytes.extend(&original[from..range.start]);
        bytes.extend(value);
        from = range.end;
        previous_start = Some(range.start);
    }
    bytes.extend(&original[from..]);
    Ok(bytes)
}

fn shop(script: &Script, end: usize, format: ShopFormat) -> Result<Shop, String> {
    // Old event shops can contain a dummy, empty [sell item] or [sell info],
    // or neither. A forced ordinary layout must not make the placeholder writable.
    let daily = script.first("one a day item").is_some();
    if daily
        && (script.first("one a day start time").is_none()
            || script.sections.iter().any(|s| {
                s.name == "tab"
                    || (matches!(s.name.as_str(), "item list" | "sell item" | "sell info")
                        && !s.direct.is_empty())
                    || (s.name == "sell item list" && !script.children(s).is_empty())
            }))
    {
        return Err("每日商品缺少起始时间或与普通货架混用，请核对源脚本。".into());
    }
    let fixed = script.first("sell item").is_some();
    let tabbed = script.first("sell info").is_some()
        || script
            .sections
            .iter()
            .any(|s| s.name == "tab" && script.parent(s).is_none());
    let format = match (format, fixed, tabbed) {
        _ if daily => ShopFormat::Tabbed,
        (ShopFormat::Auto, true, true) => {
            return Err("同时找到固定格位和分页标签，请选择要读取的商店格式。".into());
        }
        (ShopFormat::Auto, true, false) => ShopFormat::Fixed,
        (ShopFormat::Auto, false, true) => ShopFormat::Tabbed,
        (ShopFormat::Auto, false, false) => {
            return Err(
                "未找到 [sell item]、[sell info] 或货架标签 [tab]，请核对商店脚本。".into(),
            );
        }
        (format, _, _) => format,
    };
    let mut tabs = Vec::new();
    let mut sections = script.sections.iter().peekable();
    while let Some(section) = sections.next() {
        match section.name.as_str() {
            "sell item" if format == ShopFormat::Fixed && script.parent(section).is_none() => {
                tabs.extend(shop_pages(script, section, section, "货架", false, end)?);
            }
            "item list" | "sell item list" if !daily && format == ShopFormat::Tabbed => {
                let parent = script.parent(section);
                let (shelf, category) = match parent {
                    Some(parent) if matches!(parent.name.as_str(), "tab" | "sell info") => {
                        (parent, None)
                    }
                    Some(parent) if parent.name == "category entry" => {
                        let mut container = script.parent(parent);
                        while let Some(outer) =
                            container.filter(|outer| outer.name == "category entry")
                        {
                            container = script.parent(outer);
                        }
                        let container = container
                            .filter(|shelf| matches!(shelf.name.as_str(), "tab" | "sell info"));
                        let category = script
                            .nested(parent, "id")
                            .find(|id| {
                                script
                                    .parent(id)
                                    .is_some_and(|owner| owner.tag == parent.tag)
                            })
                            .and_then(|id| script.data(id).first())
                            .and_then(Atom::int);
                        let (Some(container), Some(category)) = (container, category) else {
                            return Err("[category entry] 缺少分类 ID 或上级货架。".into());
                        };
                        (container, Some(category))
                    }
                    _ => {
                        return Err(format!(
                            "[{}] 的所在层级无效，请检查货架边界。",
                            section.name
                        ));
                    }
                };
                if section.close.is_none()
                    && parent.and_then(|parent| parent.close) != Some(section.direct.end)
                {
                    // Some shipped shops end the list with a second opening tag.
                    // It is a delimiter only when empty and immediately before the owner's close.
                    let repeated_end = sections.peek().is_some_and(|next| {
                        next.tag == section.direct.end
                            && next.name == section.name
                            && next.close.is_none()
                            && next.direct.is_empty()
                            && parent.and_then(|parent| parent.close) == Some(next.direct.end)
                    });
                    if !repeated_end {
                        return Err(format!("[{}] 缺少结束标签。", section.name));
                    }
                    sections.next();
                }
                let name = (shelf.name == "tab")
                    .then(|| script.data(shelf).iter().find_map(Atom::text))
                    .flatten()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or("货架");
                if section.name == "sell item list" {
                    let mut slots = Vec::new();
                    for item_sec in script.nested(section, "item").filter(|it| {
                        script
                            .parent(it)
                            .is_some_and(|owner| owner.tag == section.tag)
                    }) {
                        let Some(index_sec) = script.nested(item_sec, "index").find(|ix| {
                            script
                                .parent(ix)
                                .is_some_and(|owner| owner.tag == item_sec.tag)
                        }) else {
                            continue;
                        };
                        let Some(atom) = script.data(index_sec).first() else {
                            continue;
                        };
                        let Some(id) = atom.int().filter(|&id| id >= -1) else {
                            return Err(format!(
                                "[sell item list] 的第 {} 项需要有效的物品 ID。",
                                slots.len() + 1
                            ));
                        };
                        if let Some(field) = NumberField::int(
                            format!("货架格 {}", slots.len() + 1),
                            atom,
                            -1,
                            i32::MAX,
                        ) {
                            slots.push((id, field));
                        }
                    }
                    tabs.push(ShopTab {
                        name: name.to_owned(),
                        category,
                        slots,
                        page: (shelf.tag, 0),
                        append_at: None,
                        dynamic: false,
                    });
                } else {
                    let mut shelves = shop_pages(script, section, shelf, name, true, end)?;
                    shelves
                        .iter_mut()
                        .for_each(|shelf| shelf.category = category);
                    tabs.extend(shelves);
                }
            }
            _ => {}
        }
    }
    if daily {
        for s in script
            .sections
            .iter()
            .filter(|s| s.name == "one a day item")
        {
            if s.close != Some(s.direct.end) || script.parent(s).is_some() || s.direct.is_empty() {
                return Err("每日商品记录不完整，请检查源脚本。".into());
            }
            let mut tab = shop_tab(
                script,
                s,
                s.direct.clone(),
                format!("第 {} 组", tabs.len() + 1),
                (s.tag, 0),
                false,
                end,
            )?;
            tab.append_at = None;
            tabs.push(tab);
        }
    }
    let empty_config = format == ShopFormat::Tabbed
        && script.first("npc").is_some()
        && script
            .first("sell info")
            .is_some_and(|s| s.direct.is_empty() && s.close.is_some())
        && script.sections.iter().all(|s| {
            matches!(
                s.name.as_str(),
                "npc" | "type" | "sell info" | "use category" | "message"
            )
        });
    if tabs.is_empty() && !empty_config {
        return Err(if format == ShopFormat::Fixed {
            "固定格位格式需要顶层 [sell item]。请选择其他格式。".into()
        } else {
            "分页格式需要 [tab] 或 [sell info] 下有效的 [item list] / [sell item list]。请选择其他格式或检查脚本。"
                .into()
        });
    }
    Ok(Shop {
        daily,
        npc: script.field("npc").first().and_then(Atom::int),
        kind: script.string("type").unwrap_or_default().into(),
        message: script.string("message").map(str::to_owned),
        tabs,
        format,
    })
}

fn shop_pages(
    script: &Script,
    section: &Section,
    shelf: &Section,
    label: &str,
    dynamic: bool,
    end: usize,
) -> Result<Vec<ShopTab>, String> {
    let data = script.data(section);
    let has_separator = data.iter().any(|atom| atom.int() == Some(-2));
    let names = script.field("tab name");
    let mut page_start = section.direct.start;
    let mut pages = Vec::new();
    for (i, page) in data.split(|atom| atom.int() == Some(-2)).enumerate() {
        let page_end = page_start + page.len();
        let name = if !dynamic || has_separator {
            names.get(i).and_then(Atom::text)
        } else {
            None
        };
        let name = name.filter(|name| !name.trim().is_empty()).map_or_else(
            || {
                if has_separator {
                    format!("{label} {}", i + 1)
                } else {
                    label.into()
                }
            },
            str::to_owned,
        );
        pages.push(shop_tab(
            script,
            section,
            page_start..page_end,
            name,
            if has_separator {
                (section.tag, i)
            } else {
                (shelf.tag, 0)
            },
            dynamic && !has_separator,
            end,
        )?);
        page_start = page_end + 1;
    }
    Ok(pages)
}

fn shop_tab(
    script: &Script,
    section: &Section,
    range: Range<usize>,
    name: String,
    page: (usize, usize),
    dynamic: bool,
    end: usize,
) -> Result<ShopTab, String> {
    let end_atom = range.end;
    let data = &script.atoms[range];
    if let Some(index) = data.iter().position(|a| a.int().is_none_or(|id| id < -1)) {
        return Err(format!(
            "[{}] 的第 {} 项需要有效的物品 ID 或空位。",
            section.name,
            index + 1
        ));
    }
    let dynamic = dynamic && !data.iter().any(|atom| atom.int().is_some_and(|id| id <= 0));
    let slots = data
        .iter()
        .enumerate()
        .filter_map(|(i, atom)| {
            let field = NumberField::int(
                format!("货架格 {}", i + 1),
                atom,
                if dynamic { 1 } else { -1 },
                i32::MAX,
            )?;
            Some((atom.int()?, field))
        })
        .collect();
    let append_at = Some({
        script.atoms.get(end_atom).map_or(end, |atom| {
            atom.span.start - usize::from(script.text.is_none())
        })
    });
    Ok(ShopTab {
        name,
        category: None,
        slots,
        page,
        append_at,
        dynamic,
    })
}

impl ShopTab {
    pub fn shares_page(&self, other: &Self) -> bool {
        self.page == other.page
    }

    pub fn can_append(&self) -> bool {
        self.append_at.is_some()
    }

    pub fn can_remove(&self) -> bool {
        self.dynamic
    }
}

fn name(script: &Script, path: &str, fields: &[&str]) -> String {
    fields
        .iter()
        .find_map(|key| {
            let text = script.string(key)?.trim();
            let text = text
                .strip_prefix(crate::core::text::mixed::GBK_MARKER_STR)
                .unwrap_or(text)
                .trim();
            (!text.is_empty()).then_some(text)
        })
        .unwrap_or_else(|| file_name(path))
        .into()
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn image_ref(script: &Script, tag: &str) -> Option<Icon> {
    let [path, frame, ..] = script.field(tag) else {
        return None;
    };
    let path = path.text()?;
    Some(Icon {
        path: path.into(),
        frame: frame.int()?.try_into().ok()?,
    })
}

fn skill(script: &Script, path: &str) -> Skill {
    let mut groups = Vec::new();
    let mut level_columns = BTreeMap::new();
    for (tag, label) in [
        ("required level", "学习等级"),
        ("required level range", "升级等级间隔"),
        ("maximum level", "技能等级上限"),
        ("growtype maximum level", "转职等级上限"),
        ("second growtype maximum level", "觉醒等级上限"),
        ("awakening maximum level", "觉醒等级上限"),
        ("purchase cost", "SP 消耗"),
        ("special purchase cost", "TP 消耗"),
        ("skill class", "技能系编号"),
        ("pre required skill", "前置技能"),
    ] {
        let atoms = script.field(tag);
        let fields = atoms
            .iter()
            .enumerate()
            .filter_map(|(i, atom)| {
                let key = if tag == "pre required skill" {
                    let field = if i % 2 == 0 {
                        "技能 ID"
                    } else {
                        "技能等级"
                    };
                    format!("{field} {}", i / 2 + 1)
                } else if tag == "second growtype maximum level" {
                    let stage = if i % 2 == 0 { "一觉" } else { "二觉" };
                    format!("转职 #{} · {stage}上限", i / 2)
                } else if tag == "awakening maximum level" {
                    let grow_len = script.field("growtype maximum level").len();
                    let slots = if grow_len > 0 && atoms.len().is_multiple_of(grow_len) {
                        grow_len
                    } else if atoms.len().is_multiple_of(3) {
                        atoms.len() / 3
                    } else {
                        atoms.len().div_ceil(3).max(1)
                    };
                    let stage = ["一觉", "二觉", "三觉"]
                        .get(i / slots)
                        .copied()
                        .unwrap_or("觉醒");
                    format!("转职 #{} · {stage}上限", i % slots)
                } else if tag == "growtype maximum level" {
                    format!("转职 #{i} · 上限")
                } else {
                    indexed_label(label, i, atoms.len())
                };
                NumberField::int(key, atom, 0, i32::MAX)
            })
            .collect::<Vec<_>>();
        if !fields.is_empty() {
            groups.push((label.into(), fields));
        }
    }

    // The same field names can appear in several modes of a single skill.
    // Keep each mode's token spans distinct so edits affect only that mode.
    for (mode, mode_label) in [
        (None, ""),
        (Some("dungeon"), "地下城"),
        (Some("pvp"), "决斗场"),
        (Some("death tower"), "死亡之塔"),
        (Some("warroom"), "战争区域"),
    ] {
        let label = |field| {
            if mode.is_some() {
                format!("{mode_label} · {field}")
            } else {
                String::from(field)
            }
        };
        let sections = |tag| {
            script.sections.iter().filter(move |section| {
                section.name == tag && script.parent(section).map(|p| p.name.as_str()) == mode
            })
        };
        let mut costs = Vec::new();
        for (tag, title) in [
            ("cool time", "冷却时间"),
            ("consume mp", "MP 消耗"),
            ("casting time", "施放时间"),
        ] {
            for section in sections(tag) {
                let atoms = script.data(section);
                costs.extend(atoms.iter().enumerate().filter_map(|(i, atom)| {
                    NumberField::number(indexed_label(title, i, atoms.len()), atom)
                }));
            }
        }
        if !costs.is_empty() {
            groups.push((label("冷却与消耗"), costs));
        }
        for (tag, title) in [("static data", "静态参数"), ("level info", "逐级参数")] {
            for section in sections(tag) {
                let atoms = script.data(section);
                let table = if tag == "level info" {
                    atoms.split_first().and_then(|(head, rows)| {
                        let columns = usize::try_from(head.int()?).ok()?;
                        (columns > 0
                            && !rows.is_empty()
                            && rows.len().is_multiple_of(columns)
                            && rows
                                .iter()
                                .all(|atom| matches!(atom.value, Value::Int(_) | Value::Float(_))))
                        .then_some((columns, rows))
                    })
                } else {
                    None
                };
                let (fields, columns) = if let Some((columns, rows)) = table {
                    let fields = rows
                        .iter()
                        .enumerate()
                        .map(|(i, atom)| {
                            NumberField::number(format!("参数 {}", i % columns + 1), atom)
                        })
                        .collect::<Option<Vec<_>>>();
                    match fields {
                        Some(fields) => (fields, Some(columns)),
                        None => (numeric_fields(title, atoms), None),
                    }
                } else {
                    (numeric_fields(title, atoms), None)
                };
                if !fields.is_empty() {
                    if let Some(columns) = columns {
                        level_columns.insert(groups.len(), columns);
                    }
                    let title = if tag == "level info" && columns.is_none() {
                        "逐级参数（原始字段）"
                    } else {
                        title
                    };
                    groups.push((label(title), fields));
                }
            }
        }
        if let Some(section) = mode.and_then(|tag| script.first(tag)) {
            let fields = numeric_fields("参数", script.data(section));
            if !fields.is_empty() {
                groups.push((label("参数"), fields));
            }
        }
    }
    let SkillPreview { name, icon } = SkillPreview::from_script(script, path);
    Skill {
        name,
        description: skill_description(script, usize::MAX),
        icon,
        learning: skill_learning(script),
        groups,
        level_columns,
    }
}

fn skill_learning(script: &Script) -> SkillLearning {
    let single = |tag| match script.field(tag) {
        [atom] => atom.int().filter(|n| *n >= 0),
        _ => None,
    };
    let mut prerequisite = Vec::new();
    let integers = |tag| {
        script
            .first(tag)
            .and_then(|section| script.data(section).iter().map(Atom::int).collect())
    };
    let data = script.field("pre required skill");
    if data.len().is_multiple_of(2) && data.iter().all(|a| a.int().is_some()) {
        prerequisite.extend(
            data.as_chunks::<2>()
                .0
                .iter()
                .filter_map(|p| Some((p[0].int()?, p[1].int()?))),
        );
    }
    let growtype_caps = integers("growtype maximum level");
    let (awakening_caps, awakening_slots) = if let Some(caps) =
        integers("awakening maximum level").filter(|c: &Vec<i32>| !c.is_empty())
    {
        let slots = growtype_caps
            .as_deref()
            .filter(|g| !g.is_empty() && caps.len().is_multiple_of(g.len()))
            .map(|g| g.len())
            .unwrap_or_else(|| {
                if caps.len().is_multiple_of(3) {
                    caps.len() / 3
                } else {
                    caps.len().div_ceil(3).max(1)
                }
            });
        (Some(caps), Some(slots))
    } else {
        (integers("second growtype maximum level"), None)
    };
    SkillLearning {
        first: single("required level"),
        interval: single("required level range"),
        maximum: single("maximum level"),
        prerequisite,
        growtype_caps,
        awakening_caps,
        awakening_slots,
        growtype_fitness: integers("skill fitness growtype"),
        awakening_fitness: integers("skill fitness second growtype"),
        sp: integers("purchase cost").unwrap_or_default(),
        tp: integers("special purchase cost").unwrap_or_default(),
    }
}

fn indexed_label(label: &str, index: usize, len: usize) -> String {
    if len == 1 {
        label.into()
    } else {
        format!("{label} {}", index + 1)
    }
}

fn numeric_fields(label: &str, atoms: &[Atom]) -> Vec<NumberField> {
    atoms
        .iter()
        .take(MAX_FORM_FIELDS)
        .enumerate()
        .filter_map(|(i, atom)| NumberField::number(indexed_label(label, i, atoms.len()), atom))
        .collect()
}

fn skill_tree(script: &Script) -> SkillTree {
    let variants = script
        .sections
        .iter()
        .filter(|s| s.name == "character job")
        .filter_map(|job| {
            let name = script
                .data(job)
                .iter()
                .map(Atom::label)
                .collect::<Vec<_>>()
                .join(" · ");
            let key = script.data(job).get(1).and_then(Atom::text).unwrap_or("");
            let slot = script
                .data(job)
                .get(1)
                .and_then(Atom::int)
                .and_then(|slot| usize::try_from(slot).ok());
            let nodes: Vec<_> = script
                .nested(job, "skill info")
                .filter_map(|node| {
                    let id = script
                        .nested(node, "index")
                        .next()
                        .and_then(|s| script.data(s).first())?
                        .int()?;
                    let pos = script
                        .nested(node, "cell pos")
                        .next()
                        .or_else(|| script.nested(node, "icon pos").next())?;
                    let pixels = pos.name == "icon pos";
                    let [x, y] = script.data(pos) else {
                        return None;
                    };
                    let fields = [("列", x), ("行", y)]
                        .into_iter()
                        .filter_map(|(label, atom)| {
                            let label = match (label, pixels) {
                                ("列", true) => "横坐标（像素）",
                                ("行", true) => "纵坐标（像素）",
                                _ => label,
                            };
                            NumberField::int(label, atom, 0, if pixels { 10000 } else { 255 })
                        })
                        .collect();
                    Some(SkillNode {
                        id,
                        x: x.int()?,
                        y: y.int()?,
                        pixels,
                        fields,
                    })
                })
                .collect();
            (!nodes.is_empty()).then(|| SkillBranch {
                name,
                key: key.to_owned(),
                slot,
                nodes,
            })
        })
        .collect();
    SkillTree { variants }
}

#[cfg(feature = "gui")]
fn item_rarity(script: &Script) -> Option<i32> {
    script.field("rarity").first().and_then(Atom::int)
}

#[cfg(feature = "gui")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ShopItemKind {
    Equipment,
    Consumable,
    Material,
    Quest,
    #[default]
    Other,
}

#[cfg(feature = "gui")]
#[derive(Clone, Copy, Default)]
pub(crate) struct ShopItemInfo {
    pub kind: ShopItemKind,
    pub rarity: Option<i32>,
}

#[cfg(feature = "gui")]
impl ShopItemInfo {
    pub fn from_summary(path: &str, summary: ItemSummary) -> Self {
        let kind = if path.ends_with(".equ") {
            ShopItemKind::Equipment
        } else {
            match summary.kind {
                ItemKind::Material => ShopItemKind::Material,
                ItemKind::Quest => ShopItemKind::Quest,
                ItemKind::Consumable | ItemKind::BoxOrJar | ItemKind::Recipe => {
                    ShopItemKind::Consumable
                }
                _ => ShopItemKind::Other,
            }
        };
        Self {
            kind,
            rarity: summary.rarity,
        }
    }
}

#[cfg(test)]
mod binary_span_tests {
    use super::encode_binary_int_span;

    #[test]
    fn encode_binary_int_span_preserves_9_byte_nkpi_i64_pair() {
        assert_eq!(encode_binary_int_span(42, 4), 42i32.to_le_bytes().to_vec());
        let pos = encode_binary_int_span(42, 9);
        assert_eq!(pos.len(), 9);
        assert_eq!(&pos[0..4], &0i32.to_le_bytes());
        assert_eq!(pos[4], 9);
        assert_eq!(&pos[5..9], &42i32.to_le_bytes());

        let neg = encode_binary_int_span(-5, 9);
        assert_eq!(neg.len(), 9);
        assert_eq!(&neg[0..4], &(-1i32).to_le_bytes());
        assert_eq!(neg[4], 9);
        assert_eq!(&neg[5..9], &(-5i32).to_le_bytes());
    }

    #[test]
    fn skill_learning_limits_fall_back_across_stages_for_third_awakening() {
        use super::{Awakening, SkillContext, SkillLearning};
        let learning = SkillLearning {
            first: Some(15),
            interval: Some(2),
            maximum: Some(10),
            growtype_caps: Some(vec![20]),
            awakening_caps: Some(vec![25, 30]),
            awakening_slots: Some(1),
            ..SkillLearning::default()
        };
        let limits = learning.limits(SkillContext {
            growtype: Some(0),
            awakening: Awakening::Third,
        });
        assert_eq!(limits.cap, Some(30));
    }
}

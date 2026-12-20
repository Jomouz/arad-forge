// SPDX-License-Identifier: GPL-3.0-only
//! Cross-version item classification, metadata summaries, and structured detail parsing.

use rustc_hash::FxHashMap;

use crate::core::archive::Source;
use crate::core::archive::nkpi::decompiler::{combine_i64, is_nkpi_script, split_token_stream};
use crate::core::archive::script_name::clean_tree_name;
use crate::core::catalog::is_classic_script_magic;
use crate::core::script::syntax::parse_string_link;

use super::{
    Atom, EquipmentSet, Icon, PrizePool, Script, Section, appearance, image_ref, name,
    script::Value,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ItemKind {
    Equipment,
    Avatar,
    Title,
    Consumable,
    Material,
    ExpertJob,
    Card,
    Bead,
    Recipe,
    Quest,
    Emblem,
    Creature,
    PetEquipment,
    CreatureSupply,
    BoxOrJar,
    Contract,
    #[default]
    Other,
}

impl ItemKind {
    pub const ALL: [Self; 17] = [
        Self::Equipment,
        Self::Avatar,
        Self::Title,
        Self::Consumable,
        Self::Material,
        Self::ExpertJob,
        Self::Card,
        Self::Bead,
        Self::Recipe,
        Self::Quest,
        Self::Emblem,
        Self::Creature,
        Self::PetEquipment,
        Self::CreatureSupply,
        Self::BoxOrJar,
        Self::Contract,
        Self::Other,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Equipment => "角色装备",
            Self::Avatar => "时装装扮",
            Self::Title => "称号",
            Self::Consumable => "消耗品",
            Self::Material => "材料",
            Self::ExpertJob => "副职业",
            Self::Card => "怪物卡片",
            Self::Bead => "附魔宝珠",
            Self::Recipe => "制作图纸",
            Self::Quest => "任务道具",
            Self::Emblem => "装扮徽章",
            Self::Creature => "宠物",
            Self::PetEquipment => "宠物装备",
            Self::CreatureSupply => "宠物用品",
            Self::BoxOrJar => "礼盒 / 袖珍罐",
            Self::Contract => "契约 / 点券",
            Self::Other => "其他道具",
        }
    }

    pub fn from_path(path: &str) -> Self {
        let lower = path.to_ascii_lowercase();
        if lower.ends_with(".equ") {
            if lower.contains("/avatar/") || lower.contains("/at_avatar/") {
                Self::Avatar
            } else if lower.contains("/title/") {
                Self::Title
            } else if lower.contains("/artifact") {
                Self::PetEquipment
            } else if lower.contains("/creature/") {
                Self::Creature
            } else {
                Self::Equipment
            }
        } else if lower.contains("/monstercard/") {
            Self::Card
        } else if lower.starts_with("stackable/recipe/")
            || lower.starts_with("stackable/professional/recipe/")
        {
            Self::Recipe
        } else if lower.starts_with("stackable/emblem/") {
            Self::Emblem
        } else if lower.starts_with("stackable/quest/") {
            Self::Quest
        } else if lower.starts_with("stackable/material/") {
            Self::Material
        } else if lower.starts_with("stackable/professional/") {
            Self::ExpertJob
        } else if lower.starts_with("stackable/cash/") || lower.contains("/booster/") {
            Self::BoxOrJar
        } else if lower.ends_with(".stk") {
            Self::Consumable
        } else {
            Self::Other
        }
    }
}

/// Bit positions for normalized character jobs (`job_mask: u32`).
pub const JOB_OPTIONS: [(u32, &str, &str); 18] = [
    (1 << 0, "all", "全职业 / 通用"),
    (1 << 1, "swordman", "鬼剑士（男）"),
    (1 << 2, "atswordman", "鬼剑士（女）"),
    (1 << 3, "fighter", "格斗家（女）"),
    (1 << 4, "atfighter", "格斗家（男）"),
    (1 << 5, "gunner", "神枪手（男）"),
    (1 << 6, "atgunner", "神枪手（女）"),
    (1 << 7, "mage", "魔法师（女）"),
    (1 << 8, "atmage", "魔法师（男）"),
    (1 << 9, "priest", "圣职者（男）"),
    (1 << 10, "atpriest", "圣职者（女）"),
    (1 << 11, "thief", "暗夜使者"),
    (1 << 12, "knight", "守护者"),
    (1 << 13, "demonicswordman", "黑暗武士"),
    (1 << 14, "creatormage", "缔造者"),
    (1 << 15, "lancer", "魔枪士"),
    (1 << 16, "gunblader", "枪剑士"),
    (1 << 17, "archer", "弓箭手"),
];

pub const PART_OPTIONS: [(&str, &str); 28] = [
    ("weapon", "武器"),
    ("coat", "上衣"),
    ("shoulder", "头肩"),
    ("pants", "下装"),
    ("shoes", "鞋"),
    ("waist", "腰带"),
    ("amulet", "项链"),
    ("wrist", "手镯"),
    ("ring", "戒指"),
    ("support", "辅助装备"),
    ("magicstone", "魔法石"),
    ("earring", "耳环"),
    ("title", "称号"),
    ("hat", "帽子"),
    ("hair", "头发"),
    ("face", "脸部"),
    ("breast", "胸部"),
    ("skin", "皮肤"),
    ("aurora", "光环"),
    ("weapon_avatar", "武器装扮"),
    ("creature", "宠物"),
    ("artifact_red", "红宠物装备"),
    ("artifact_blue", "蓝宠物装备"),
    ("artifact_green", "绿宠物装备"),
    ("charm", "护符 / 副手"),
    ("talisman", "护石"),
    ("odd", "辟邪玉"),
    ("amalgamation_stone", "融合石"),
];

pub const SUBTYPE_OPTIONS: [(&str, &str); 47] = [
    // Armor materials
    ("cloth", "布甲"),
    ("leather", "皮甲"),
    ("larmor", "轻甲"),
    ("harmor", "重甲"),
    ("plate", "板甲"),
    // Swordman / Knight / Demonic Swordman
    ("ssword", "短剑"),
    ("katana", "太刀"),
    ("hsword", "巨剑"),
    ("club", "钝器"),
    ("beamsword", "光剑"),
    ("shield", "盾牌"),
    // Fighter
    ("boxglove", "拳套"),
    ("knuckle", "手套 / 指虎"),
    ("tonfa", "东方棍"),
    ("claw", "爪"),
    ("gauntlet", "臂铠"),
    // Mage / Creator
    ("spear", "矛"),
    ("pole", "棍棒"),
    ("staff", "法杖"),
    ("rod", "魔杖"),
    ("broom", "扫把"),
    // Gunner
    ("revolver", "左轮枪"),
    ("automatic", "自动手枪"),
    ("bowgun", "手弩"),
    ("musket", "步枪 / 火枪"),
    ("hcannon", "手炮"),
    // Priest
    ("cross", "十字架"),
    ("rosary", "念珠"),
    ("totem", "图腾"),
    ("scythe", "镰刀"),
    ("axe", "战斧"),
    // Thief
    ("dagger", "匕首"),
    ("twinsword", "双剑"),
    ("wand", "权杖"),
    ("chakraweapon", "苦无"),
    // Higher-version weapons (DemonicLancer / GunBlader / Archer)
    ("longlance", "长枪"),
    ("halberd", "战戟"),
    ("beam_spear", "光枪"),
    ("javelin", "暗矛"),
    ("odachi", "长刀"),
    ("kodachi", "小太刀"),
    ("squaresword", "重剑"),
    ("coreblade", "源力剑"),
    ("sbow", "神弦弓"),
    ("lbow", "玄机弓"),
    ("cbow", "强攻弩"),
    ("ebow", "妖影弓"),
];

pub fn part_label(key: &str) -> &'static str {
    PART_OPTIONS
        .iter()
        .find(|&&(k, _)| k == key)
        .map_or("", |&(_, v)| v)
}

pub fn subtype_label(key: &str) -> &'static str {
    SUBTYPE_OPTIONS
        .iter()
        .find(|&&(k, _)| k == key)
        .map_or("", |&(_, v)| v)
}

pub fn rarity_name(rarity: i32, is_avatar: bool) -> &'static str {
    if is_avatar {
        match rarity {
            0 => "普通装扮",
            1 => "高级装扮",
            2 => "稀有装扮",
            3 => "神器装扮",
            _ => "特殊装扮",
        }
    } else {
        match rarity {
            0 => "普通",
            1 => "高级",
            2 => "稀有",
            3 => "神器",
            4 => "史诗",
            5 => "勇者",
            6 => "传说",
            7 => "神话",
            8 => "太初",
            _ => "特殊",
        }
    }
}

pub fn rarity_short(rarity: i32) -> &'static str {
    match rarity {
        0 => "白",
        1 => "蓝",
        2 => "紫",
        3 => "粉",
        4 => "橙",
        5 => "勇",
        6 => "传",
        7 => "神",
        8 => "太",
        _ => "特",
    }
}

pub fn job_label(key: &str) -> &'static str {
    if key == "common" {
        return "通用";
    }
    JOB_OPTIONS
        .iter()
        .find(|&&(_, k, _)| k == key)
        .map_or("其他", |&(_, _, label)| label)
}

pub fn normalize_job_key(raw: &str) -> Option<&'static str> {
    let cleaned = raw
        .trim()
        .trim_matches(['[', ']', '`'])
        .replace([' ', '_', '-'], "")
        .to_ascii_lowercase();
    match cleaned.as_str() {
        "all" | "common" | "account" | "모두" | "공통" => Some("all"),
        "swordman" | "귀검사" | "검사" => Some("swordman"),
        "atswordman" | "여귀검사" => Some("atswordman"),
        "fighter" | "격투가" => Some("fighter"),
        "atfighter" | "atfigher" | "남격투가" => Some("atfighter"),
        "gunner" | "거너" => Some("gunner"),
        "atgunner" | "여거너" => Some("atgunner"),
        "mage" | "마법사" => Some("mage"),
        "atmage" | "남마법사" => Some("atmage"),
        "priest" | "프리스트" => Some("priest"),
        "atpriest" | "여프리스트" => Some("atpriest"),
        "thief" | "도적" => Some("thief"),
        "knight" | "나이트" => Some("knight"),
        "demonicswordman" | "dsswordman" | "다크나이트" => Some("demonicswordman"),
        "creatormage" | "creator" | "크리에이터" => Some("creatormage"),
        "demoniclancer" | "lancer" | "마창사" => Some("lancer"),
        "gunblader" | "agent" | "총검사" => Some("gunblader"),
        "archer" | "아처" | "궁수" | "弓箭手" => Some("archer"),
        _ => None,
    }
}

pub fn job_bit(key: &str) -> u32 {
    JOB_OPTIONS
        .iter()
        .find(|&&(_, k, _)| k == key)
        .map_or(0, |&(bit, _, _)| bit)
}

pub fn clean_display_text(raw: &str) -> String {
    let trimmed = raw
        .trim_start()
        .strip_prefix(crate::core::text::mixed::GBK_MARKER_STR)
        .unwrap_or(raw)
        .trim();
    trimmed.replace("%%", "%").replace("\\n", "\n")
}

/// Compact per-item metadata for fast multi-axis filtering across 200k+ items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItemSummary {
    pub kind: ItemKind,
    pub part: &'static str,
    pub subtype: &'static str,
    pub job_mask: u32,
    pub rarity: Option<i32>,
    pub level: Option<i32>,
    pub part_set_index: Option<i32>,
}

impl ItemSummary {
    pub fn read(source: &Source, path: &str) -> Self {
        let Some(size) = source.entry_size(path) else {
            return Self::from_path_only(path);
        };
        if size == 0 || size > crate::core::catalog::dict::MAX_PLAIN_TEXT_BYTES {
            return Self::from_path_only(path);
        }
        let raw = source.read_file(path);
        Self::from_bytes(source, path, &raw, None)
    }

    pub(crate) fn from_bytes(
        source: &Source,
        path: &str,
        raw: &[u8],
        nkpi_type: Option<i32>,
    ) -> Self {
        if raw.is_empty() || raw.len() > crate::core::catalog::dict::MAX_PLAIN_TEXT_BYTES {
            return Self::from_path_only(path);
        }
        let Some(script) = Script::parse_with_type(source, path, raw, nkpi_type) else {
            return Self::from_path_only(path);
        };
        Self::from_script(&script, path)
    }

    pub fn from_path_only(path: &str) -> Self {
        let kind = ItemKind::from_path(path);
        let part = part_from_path(path);
        let subtype = subtype_from_path(path);
        let job_mask = job_from_path(path).map_or(0, job_bit);
        Self {
            kind,
            part,
            subtype,
            job_mask,
            rarity: None,
            level: None,
            part_set_index: None,
        }
    }

    pub(super) fn from_script(script: &Script, path: &str) -> Self {
        let eq_raw = script.string("equipment type").unwrap_or_default();
        let stk_raw = script.string("stackable type").unwrap_or_default();
        let kind = classify_item(path, eq_raw, stk_raw, script);
        let part = detect_part(path, eq_raw);
        let subtype = detect_subtype(path, part, script);
        let job_mask = detect_job_mask(path, script);
        let rarity = script.field("rarity").first().and_then(Atom::int);
        let level = script
            .field("minimum level")
            .first()
            .and_then(Atom::int)
            .filter(|&lv| lv > 0);
        let part_set_index = script
            .field("part set index")
            .first()
            .or_else(|| script.field("dynamic part set index").first())
            .or_else(|| script.field("custom ability part set index").first())
            .or_else(|| script.field("overwrite part set index").first())
            .and_then(Atom::int)
            .filter(|&id| id > 0);
        Self {
            kind,
            part,
            subtype,
            job_mask,
            rarity,
            level,
            part_set_index,
        }
    }
}

/// Dense 20-byte representation of [`ItemSummary`] (vs 64 bytes with two `&'static str`s),
/// stored contiguously inside `GameIndex` and serialized verbatim in the v3 columnar cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PackedItemSummary {
    pub kind: u8,
    pub part: u8,
    pub subtype: u8,
    pub flags: u8,
    pub job_mask: u32,
    pub rarity: i32,
    pub level: i32,
    pub part_set_index: i32,
}

impl Default for PackedItemSummary {
    fn default() -> Self {
        Self::from_summary(ItemSummary::default())
    }
}

impl PackedItemSummary {
    pub(crate) const WIRE_LEN: usize = 20;

    pub(crate) fn kind_code(kind: ItemKind) -> u8 {
        ItemKind::ALL
            .iter()
            .position(|&k| k == kind)
            .unwrap_or(ItemKind::ALL.len() - 1) as u8
    }

    pub(crate) fn part_code(part: &str) -> u8 {
        if part.is_empty() {
            0
        } else {
            PART_OPTIONS
                .iter()
                .position(|&(k, _)| k == part)
                .map_or(0, |idx| (idx + 1) as u8)
        }
    }

    pub(crate) fn subtype_code(subtype: &str) -> u8 {
        if subtype.is_empty() {
            0
        } else {
            SUBTYPE_OPTIONS
                .iter()
                .position(|&(k, _)| k == subtype)
                .map_or(0, |idx| (idx + 1) as u8)
        }
    }

    pub(crate) fn from_summary(s: ItemSummary) -> Self {
        let kind = Self::kind_code(s.kind);
        let part = Self::part_code(s.part);
        let subtype = Self::subtype_code(s.subtype);
        let flags = u8::from(s.rarity.is_some())
            | (u8::from(s.level.is_some()) << 1)
            | (u8::from(s.part_set_index.is_some()) << 2);
        Self {
            kind,
            part,
            subtype,
            flags,
            job_mask: s.job_mask,
            rarity: s.rarity.unwrap_or(0),
            level: s.level.unwrap_or(0),
            part_set_index: s.part_set_index.unwrap_or(0),
        }
    }

    pub(crate) fn to_summary(self) -> ItemSummary {
        let kind = ItemKind::ALL
            .get(self.kind as usize)
            .copied()
            .unwrap_or(ItemKind::Other);
        let part = if self.part == 0 {
            ""
        } else {
            PART_OPTIONS
                .get((self.part - 1) as usize)
                .map_or("", |&(k, _)| k)
        };
        let subtype = if self.subtype == 0 {
            ""
        } else {
            SUBTYPE_OPTIONS
                .get((self.subtype - 1) as usize)
                .map_or("", |&(k, _)| k)
        };
        ItemSummary {
            kind,
            part,
            subtype,
            job_mask: self.job_mask,
            rarity: (self.flags & 1 != 0).then_some(self.rarity),
            level: (self.flags & 2 != 0).then_some(self.level),
            part_set_index: (self.flags & 4 != 0).then_some(self.part_set_index),
        }
    }

    pub(crate) fn write_bytes(self, out: &mut Vec<u8>) {
        out.push(self.kind);
        out.push(self.part);
        out.push(self.subtype);
        out.push(self.flags);
        out.extend_from_slice(&self.job_mask.to_le_bytes());
        out.extend_from_slice(&self.rarity.to_le_bytes());
        out.extend_from_slice(&self.level.to_le_bytes());
        out.extend_from_slice(&self.part_set_index.to_le_bytes());
    }

    pub(crate) fn from_wire_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < Self::WIRE_LEN {
            return None;
        }
        let kind = bytes[0];
        let part = bytes[1];
        let subtype = bytes[2];
        let flags = bytes[3];
        if (kind as usize) >= ItemKind::ALL.len()
            || (part as usize) > PART_OPTIONS.len()
            || (subtype as usize) > SUBTYPE_OPTIONS.len()
        {
            return None;
        }
        Some(Self {
            kind,
            part,
            subtype,
            flags,
            job_mask: u32::from_le_bytes(bytes[4..8].try_into().ok()?),
            rarity: i32::from_le_bytes(bytes[8..12].try_into().ok()?),
            level: i32::from_le_bytes(bytes[12..16].try_into().ok()?),
            part_set_index: i32::from_le_bytes(bytes[16..20].try_into().ok()?),
        })
    }
}

const ITEM_TAG_NAME: u8 = 0;
const ITEM_TAG_EQUIPMENT_TYPE: u8 = 1;
const ITEM_TAG_STACKABLE_TYPE: u8 = 2;
const ITEM_TAG_ITEM_GROUP_NAME: u8 = 3;
const ITEM_TAG_SUB_TYPE: u8 = 4;
const ITEM_TAG_USABLE_JOB: u8 = 5;
const ITEM_TAG_RARITY: u8 = 6;
const ITEM_TAG_MINIMUM_LEVEL: u8 = 7;
const ITEM_TAG_PART_SET_0: u8 = 8;
const ITEM_TAG_PART_SET_1: u8 = 9;
const ITEM_TAG_PART_SET_2: u8 = 10;
const ITEM_TAG_PART_SET_3: u8 = 11;
const ITEM_TAG_STRING_DATA: u8 = 12;
const ITEM_TAG_MONSTER_CARD_ID: u8 = 13;
const ITEM_TAG_MONSTER_CARD_ITEM_INDEX: u8 = 14;
const ITEM_TAG_PACKAGE_DATA: u8 = 15;
const ITEM_TAG_PACKAGE_DATA_SELECTION: u8 = 16;
const ITEM_TAG_BOOSTER_INFO: u8 = 17;

const ITEM_FAST_TAG_QUERIES: &[(&str, bool)] = &[
    ("[name]", true),
    ("[equipment type]", true),
    ("[stackable type]", true),
    ("[item group name]", true),
    ("[sub type]", true),
    ("[usable job]", true),
    ("[rarity]", true),
    ("[minimum level]", true),
    ("[part set index]", true),
    ("[dynamic part set index]", true),
    ("[custom ability part set index]", true),
    ("[overwrite part set index]", true),
    ("[string data]", true),
    ("[monster card id]", true),
    ("[monster card item index]", true),
    ("[package data]", true),
    ("[package data selection]", true),
    ("[booster info]", true),
];

fn canonical_item_tag_slot(raw: &str) -> Option<u8> {
    let trimmed = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
        .to_ascii_lowercase();
    if trimmed.starts_with('/') {
        return None;
    }
    match trimmed.as_str() {
        "name" | "이름" => Some(ITEM_TAG_NAME),
        "equipment type" | "장비 타입" => Some(ITEM_TAG_EQUIPMENT_TYPE),
        "stackable type" | "소모품 타입" | "스택커블 타입" => {
            Some(ITEM_TAG_STACKABLE_TYPE)
        }
        "item group name" => Some(ITEM_TAG_ITEM_GROUP_NAME),
        "sub type" | "서브 타입" => Some(ITEM_TAG_SUB_TYPE),
        "usable job" | "사용 가능 직업" => Some(ITEM_TAG_USABLE_JOB),
        "rarity" | "레어리티" => Some(ITEM_TAG_RARITY),
        "minimum level" | "최소레벨" => Some(ITEM_TAG_MINIMUM_LEVEL),
        "part set index" => Some(ITEM_TAG_PART_SET_0),
        "dynamic part set index" => Some(ITEM_TAG_PART_SET_1),
        "custom ability part set index" => Some(ITEM_TAG_PART_SET_2),
        "overwrite part set index" => Some(ITEM_TAG_PART_SET_3),
        "string data" | "문자열 자료" => Some(ITEM_TAG_STRING_DATA),
        "monster card id" => Some(ITEM_TAG_MONSTER_CARD_ID),
        "monster card item index" => Some(ITEM_TAG_MONSTER_CARD_ITEM_INDEX),
        "package data" => Some(ITEM_TAG_PACKAGE_DATA),
        "package data selection" => Some(ITEM_TAG_PACKAGE_DATA_SELECTION),
        "booster info" => Some(ITEM_TAG_BOOSTER_INFO),
        _ => None,
    }
}

/// Pre-resolved pool ID -> tag slot table built once per `GameIndex` cold scan so binary item
/// scripts can extract `[name]` and [`PackedItemSummary`] in a single zero-AST linear pass.
#[derive(Default)]
pub(crate) struct ItemFastTagTable {
    nkpi_tags: FxHashMap<i32, u8>,
    classic_tags: FxHashMap<i32, u8>,
}

impl ItemFastTagTable {
    pub(crate) fn for_source(source: &Source) -> Self {
        match source {
            Source::Nkpi(pack) => {
                let hits = crate::core::archive::source::bg_pool()
                    .install(|| pack.lookup_all_matching_string_ids(ITEM_FAST_TAG_QUERIES));
                let mut nkpi_tags = FxHashMap::default();
                for (slot, ids) in hits.into_iter().enumerate() {
                    for id in ids {
                        nkpi_tags.insert(id, slot as u8);
                    }
                }
                Self {
                    nkpi_tags,
                    classic_tags: FxHashMap::default(),
                }
            }
            Source::Protected(pack) => {
                let hits = crate::core::archive::source::bg_pool()
                    .install(|| pack.lookup_all_matching_string_ids(ITEM_FAST_TAG_QUERIES));
                let mut nkpi_tags = FxHashMap::default();
                for (slot, ids) in hits.into_iter().enumerate() {
                    for id in ids {
                        nkpi_tags.insert(id, slot as u8);
                    }
                }
                Self {
                    nkpi_tags,
                    classic_tags: FxHashMap::default(),
                }
            }
            Source::Classic(pack) => {
                let mut classic_tags = FxHashMap::default();
                for idx in 0..pack.strtable.len() {
                    if let Some(s) = pack.strtable.get_str(idx as i32)
                        && s.trim_start().starts_with('[')
                        && let Some(slot) = canonical_item_tag_slot(s)
                    {
                        classic_tags.insert(idx as i32, slot);
                    }
                }
                Self {
                    nkpi_tags: FxHashMap::default(),
                    classic_tags,
                }
            }
            _ => Self::default(),
        }
    }
}

#[derive(Default)]
struct FastItemFields {
    name: Option<String>,
    eq_raw: Option<String>,
    stk_raw: Option<String>,
    item_group_name: Option<String>,
    sub_type_int: Option<i32>,
    job_mask: u32,
    rarity: Option<i32>,
    level: Option<i32>,
    /// `None` = tag has no direct atoms; `Some(None)` = first atom was non-int; `Some(Some(v))` = first atom was `Int(v)`.
    part_sets: [Option<Option<i32>>; 4],
    has_card_string_data: bool,
    has_monster_card_tag: bool,
    has_package_or_booster: bool,
}

impl FastItemFields {
    fn finish(self, path: &str) -> (Option<String>, PackedItemSummary) {
        let eq_raw = self.eq_raw.as_deref().unwrap_or("");
        let stk_raw = self.stk_raw.as_deref().unwrap_or("");
        let kind = classify_item_fields(
            path,
            eq_raw,
            stk_raw,
            self.has_card_string_data,
            self.has_monster_card_tag,
            self.has_package_or_booster,
        );
        let part = detect_part(path, eq_raw);
        let subtype = detect_subtype_fields(
            path,
            part,
            self.item_group_name.as_deref(),
            self.sub_type_int,
        );
        let job_mask = if self.job_mask != 0 {
            self.job_mask
        } else {
            job_from_path(path).map_or(0, job_bit)
        };
        let part_set_index = self.part_sets[0]
            .or(self.part_sets[1])
            .or(self.part_sets[2])
            .or(self.part_sets[3])
            .flatten()
            .filter(|&id| id > 0);
        let summary = ItemSummary {
            kind,
            part,
            subtype,
            job_mask,
            rarity: self.rarity,
            level: self.level,
            part_set_index,
        };
        (self.name, PackedItemSummary::from_summary(summary))
    }
}

/// Extracts both `[name]` and [`PackedItemSummary`] in a single pass.
///
/// For NKPI / Protected / Classic binary scripts this scans the 5-byte token stream directly
/// with zero AST allocations; plain-text and Legacy scripts fall back to `Script::parse_with_type`.
pub(crate) fn extract_item_name_and_summary(
    source: &Source,
    tags: &ItemFastTagTable,
    path: &str,
    raw: &[u8],
    nkpi_type: Option<i32>,
) -> (Option<String>, PackedItemSummary) {
    if raw.is_empty() {
        return (
            None,
            PackedItemSummary::from_summary(ItemSummary::from_path_only(path)),
        );
    }
    let too_big = raw.len() > crate::core::catalog::dict::MAX_PLAIN_TEXT_BYTES;
    match source {
        Source::Nkpi(pack) => {
            let dt = nkpi_type.or_else(|| pack.find(path).map(|e| e.data_type));
            if matches!(dt, Some(2 | 4)) {
                return (
                    None,
                    PackedItemSummary::from_summary(ItemSummary::from_path_only(path)),
                );
            }
            if dt == Some(1)
                && !too_big
                && !tags.nkpi_tags.is_empty()
                && let Some(pair) = extract_nkpi_item_fast(
                    path,
                    raw,
                    &tags.nkpi_tags,
                    |n| pack.resolve_string(n),
                    pack.has_string_links()
                        .then_some(&|id, key| pack.lookup_string_link(id, key)),
                )
            {
                return pair;
            }
        }
        Source::Protected(pack) => {
            let dt = nkpi_type.or_else(|| pack.find(path).map(|r| r.data_type as i32));
            if matches!(dt, Some(2 | 4)) {
                return (
                    None,
                    PackedItemSummary::from_summary(ItemSummary::from_path_only(path)),
                );
            }
            let is_binary = dt == Some(1)
                || (dt != Some(3) && (is_classic_script_magic(raw) || is_nkpi_script(raw)));
            if is_binary
                && !too_big
                && !tags.nkpi_tags.is_empty()
                && let Some(pair) = extract_nkpi_item_fast(
                    path,
                    raw,
                    &tags.nkpi_tags,
                    |n| pack.resolve_string(n),
                    pack.has_string_links()
                        .then_some(&|id, key| pack.lookup_string_link(id, key)),
                )
            {
                return pair;
            }
        }
        Source::Classic(pack) if is_classic_script_magic(raw) && !too_big => {
            if let Some(pair) =
                extract_classic_binary_item_fast(pack, &tags.classic_tags, path, raw)
            {
                return pair;
            }
        }
        _ => {}
    }

    let name = source.script_name_from_bytes_typed(path, raw, nkpi_type);
    let summary = ItemSummary::from_bytes(source, path, raw, nkpi_type);
    (name, PackedItemSummary::from_summary(summary))
}

type LinkResolver<'a> = &'a dyn Fn(i32, &str) -> Option<String>;

fn extract_nkpi_item_fast(
    path: &str,
    raw: &[u8],
    tag_map: &FxHashMap<i32, u8>,
    resolve: impl Fn(i32) -> String,
    resolve_link: Option<LinkResolver<'_>>,
) -> Option<(Option<String>, PackedItemSummary)> {
    let (_, tokens) = split_token_stream(raw)?;
    let valid_nkpi = is_nkpi_script(raw);
    let mut fields = FastItemFields::default();
    let mut seen_mask: u32 = 0;
    let mut active_tag: Option<u8> = None;

    let mut i = 0usize;
    while i < tokens.len() {
        let [op, b0, b1, b2, b3] = tokens[i];
        let n = i32::from_le_bytes([b0, b1, b2, b3]);

        // Paired opcode 9 encodes a 64-bit integer atom.
        if op == 9 && i + 1 < tokens.len() && tokens[i + 1][0] == 9 {
            if let Some(tag) = active_tag {
                let lo = i32::from_le_bytes(tokens[i + 1][1..5].try_into().unwrap());
                let v64 = combine_i64(n, lo);
                let int_val = i32::try_from(v64).ok();
                let text_val = int_val.is_none().then(|| v64.to_string());
                apply_fast_atom(&mut fields, &mut active_tag, tag, int_val, text_val);
            }
            i += 2;
            continue;
        }

        if op == 3 || op == 4 {
            active_tag = None;
            if let Some(&slot) = tag_map.get(&n) {
                if slot == ITEM_TAG_NAME {
                    if valid_nkpi
                        && fields.name.is_none()
                        && let Some(&[next_op, nb0, nb1, nb2, nb3]) = tokens.get(i + 1)
                        && matches!(next_op, 5..=8)
                    {
                        let nm = resolve(i32::from_le_bytes([nb0, nb1, nb2, nb3]));
                        if next_op == 8
                            && let Some(rl) = resolve_link
                            && let Some((id, key)) = parse_string_link(&nm)
                            && let Some(resolved) = rl(id, key)
                            && let Some(clean) = clean_tree_name(&resolved.replace("\\n", "\n"))
                        {
                            fields.name = Some(clean);
                        } else if let Some(clean) = clean_tree_name(&nm) {
                            fields.name = Some(clean);
                        }
                    }
                } else {
                    let bit = 1u32 << slot;
                    if seen_mask & bit == 0 {
                        seen_mask |= bit;
                        match slot {
                            ITEM_TAG_MONSTER_CARD_ID | ITEM_TAG_MONSTER_CARD_ITEM_INDEX => {
                                fields.has_monster_card_tag = true;
                            }
                            ITEM_TAG_PACKAGE_DATA
                            | ITEM_TAG_PACKAGE_DATA_SELECTION
                            | ITEM_TAG_BOOSTER_INFO => {
                                fields.has_package_or_booster = true;
                            }
                            _ => {
                                active_tag = Some(slot);
                            }
                        }
                    }
                }
            }
            i += 1;
            continue;
        }

        if let Some(tag) = active_tag {
            match op {
                0 | 1 => apply_fast_atom(&mut fields, &mut active_tag, tag, Some(n), None),
                5..=7 => {
                    let text = resolve(n);
                    apply_fast_atom(&mut fields, &mut active_tag, tag, None, Some(text));
                }
                8 => {
                    let raw_s = resolve(n);
                    let resolved = resolve_link
                        .and_then(|rl| parse_string_link(&raw_s).and_then(|(id, k)| rl(id, k)))
                        .map(|s| s.replace("\\n", "\n"))
                        .unwrap_or(raw_s);
                    apply_fast_atom(&mut fields, &mut active_tag, tag, None, Some(resolved));
                }
                10 => {
                    let text = format!("{{{}}}", resolve(n));
                    apply_fast_atom(&mut fields, &mut active_tag, tag, None, Some(text));
                }
                _ => {
                    apply_fast_atom(&mut fields, &mut active_tag, tag, None, None);
                }
            }
        }
        i += 1;
    }

    Some(fields.finish(path))
}

fn extract_classic_binary_item_fast(
    pack: &crate::core::archive::classic::pack::ClassicPack,
    tag_map: &FxHashMap<i32, u8>,
    path: &str,
    raw: &[u8],
) -> Option<(Option<String>, PackedItemSummary)> {
    let mut fields = FastItemFields::default();
    let mut seen_mask: u32 = 0;
    let mut active_tag: Option<u8> = None;
    let mut link_group: Option<i32> = None;
    let mut offset = 2usize;
    let mut atom_count = 0usize;
    let mut first_atom_is_tag = false;
    let mut had_non6_other = false;
    let mut saw_open_section = false;
    let name_label = pack.strtable.name_label;

    while let Some(token) = raw.get(offset..offset + 5) {
        if token.starts_with(&[11, 7]) && offset + 6 <= raw.len() {
            atom_count += 1;
            if let Some(tag) = active_tag {
                apply_fast_atom(&mut fields, &mut active_tag, tag, None, None);
            }
            offset += 6;
            continue;
        }
        let op = token[0];
        let n = i32::from_le_bytes(token[1..5].try_into().ok()?);
        if op == 9 && raw.get(offset + 5) == Some(&10) {
            link_group = Some(n);
            offset += 5;
            continue;
        }
        if atom_count == 0 {
            first_atom_is_tag = op == 5;
        }
        atom_count += 1;

        match op {
            5 => {
                active_tag = None;
                // Extract `[name]` with exact `extract_classic_binary_name` behavior, plus
                // case/whitespace/Korean `[이름]` parity from `tag_map`.
                if fields.name.is_none()
                    && (name_label == Some(n) || tag_map.get(&n) == Some(&ITEM_TAG_NAME))
                {
                    if offset + 14 < raw.len() && raw[offset + 5] == 9 && raw[offset + 10] == 10 {
                        let strid =
                            i32::from_le_bytes(raw[offset + 6..offset + 10].try_into().ok()?);
                        let str_idx =
                            i32::from_le_bytes(raw[offset + 11..offset + 15].try_into().ok()?);
                        let strname = pack.strtable.get(str_idx);
                        if let Some(found) = pack
                            .strview
                            .lookup_str_opt(strid, &strname)
                            .and_then(|s| clean_tree_name(&s))
                        {
                            fields.name = Some(found);
                        }
                    } else if offset + 9 < raw.len() && matches!(raw[offset + 5], 6..=8 | 10) {
                        let str_idx =
                            i32::from_le_bytes(raw[offset + 6..offset + 10].try_into().ok()?);
                        if let Some(found) = clean_tree_name(&pack.strtable.get(str_idx)) {
                            fields.name = Some(found);
                        }
                    }
                }
                if !saw_open_section
                    && let Some(raw_tag) = pack.strtable.get_str(n)
                    && !raw_tag.trim().trim_start_matches('[').starts_with('/')
                {
                    saw_open_section = true;
                }
                if let Some(&slot) = tag_map.get(&n)
                    && slot != ITEM_TAG_NAME
                {
                    let bit = 1u32 << slot;
                    if seen_mask & bit == 0 {
                        seen_mask |= bit;
                        match slot {
                            ITEM_TAG_MONSTER_CARD_ID | ITEM_TAG_MONSTER_CARD_ITEM_INDEX => {
                                fields.has_monster_card_tag = true;
                            }
                            ITEM_TAG_PACKAGE_DATA
                            | ITEM_TAG_PACKAGE_DATA_SELECTION
                            | ITEM_TAG_BOOSTER_INFO => {
                                fields.has_package_or_booster = true;
                            }
                            _ => {
                                active_tag = Some(slot);
                            }
                        }
                    }
                }
            }
            2 => {
                if let Some(tag) = active_tag {
                    apply_fast_atom(&mut fields, &mut active_tag, tag, Some(n), None);
                }
            }
            4 => {
                if let Some(tag) = active_tag {
                    apply_fast_atom(&mut fields, &mut active_tag, tag, None, None);
                }
            }
            6..=8 => {
                if let Some(tag) = active_tag {
                    let text = pack.strtable.get(n);
                    apply_fast_atom(&mut fields, &mut active_tag, tag, None, Some(text));
                }
            }
            10 => {
                let group = link_group.take();
                if let Some(tag) = active_tag {
                    let key = pack.strtable.get(n);
                    let text = group.map_or(key.clone(), |g| {
                        pack.strview.get_str_text(g, &key).replace("\\n", "\n")
                    });
                    apply_fast_atom(&mut fields, &mut active_tag, tag, None, Some(text));
                }
            }
            _ => {
                had_non6_other = true;
                if let Some(tag) = active_tag {
                    apply_fast_atom(&mut fields, &mut active_tag, tag, None, None);
                }
            }
        }
        offset += 5;
    }

    if offset != raw.len() {
        let valid_partial = raw.len().is_multiple_of(4)
            && raw.len() - offset <= 3
            && first_atom_is_tag
            && atom_count >= 2
            && !had_non6_other
            && saw_open_section;
        if !valid_partial {
            return Some((
                fields.name,
                PackedItemSummary::from_summary(ItemSummary::from_path_only(path)),
            ));
        }
    }

    Some(fields.finish(path))
}

#[inline]
fn apply_fast_atom(
    fields: &mut FastItemFields,
    active_tag: &mut Option<u8>,
    tag: u8,
    int_val: Option<i32>,
    text_val: Option<String>,
) {
    match tag {
        ITEM_TAG_EQUIPMENT_TYPE => {
            if let Some(s) = text_val
                && !s.trim().is_empty()
            {
                fields.eq_raw = Some(s);
            }
            *active_tag = None;
        }
        ITEM_TAG_STACKABLE_TYPE => {
            if let Some(s) = text_val
                && !s.trim().is_empty()
            {
                fields.stk_raw = Some(s);
            }
            *active_tag = None;
        }
        ITEM_TAG_ITEM_GROUP_NAME => {
            if let Some(s) = text_val
                && !s.trim().is_empty()
            {
                fields.item_group_name = Some(s);
            }
            *active_tag = None;
        }
        ITEM_TAG_SUB_TYPE => {
            fields.sub_type_int = int_val;
            *active_tag = None;
        }
        ITEM_TAG_USABLE_JOB => {
            if let Some(ref s) = text_val
                && let Some(key) = normalize_job_key(s)
            {
                fields.job_mask |= job_bit(key);
            }
        }
        ITEM_TAG_RARITY => {
            fields.rarity = int_val;
            *active_tag = None;
        }
        ITEM_TAG_MINIMUM_LEVEL => {
            fields.level = int_val.filter(|&lv| lv > 0);
            *active_tag = None;
        }
        ITEM_TAG_PART_SET_0..=ITEM_TAG_PART_SET_3 => {
            fields.part_sets[(tag - ITEM_TAG_PART_SET_0) as usize] = Some(int_val);
            *active_tag = None;
        }
        ITEM_TAG_STRING_DATA => {
            if let Some(ref s) = text_val
                && s.to_ascii_lowercase().contains("monstercard")
            {
                fields.has_card_string_data = true;
            }
            *active_tag = None;
        }
        _ => {
            *active_tag = None;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillEffect {
    LevelUp {
        job: String,
        skill_id: i32,
        delta: i32,
    },
    DataUp {
        job: String,
        skill_id: i32,
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AvatarOption {
    SkillLevel {
        job: String,
        skill_id: i32,
        delta: i32,
    },
    Stat(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UseEffectLink {
    Item(i32),
    Monster(i32),
    Apc(i32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UseEffect {
    pub text: String,
    pub link: Option<UseEffectLink>,
    pub count: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnchantEntry {
    Stat(String),
    SkillLevel {
        job: String,
        skill_id: i32,
        delta: i32,
    },
    SkillDataUp {
        job: String,
        skill_id: i32,
        detail: String,
    },
    UpgradeGroup {
        level: i32,
        entries: Vec<EnchantEntry>,
        pvp_diff: Vec<String>,
    },
}

impl EnchantEntry {
    pub fn plain_text(&self) -> String {
        match self {
            Self::Stat(s) => s.clone(),
            Self::SkillLevel {
                job,
                skill_id,
                delta,
            } => format!(
                "{}技能 #{skill_id} Lv {}",
                job_label(job),
                format_signed_number(*delta as f32)
            ),
            Self::SkillDataUp {
                job,
                skill_id,
                detail,
            } => format!("{}技能 #{skill_id} {detail}", job_label(job)),
            Self::UpgradeGroup {
                level,
                entries,
                pvp_diff,
            } => {
                let mut body = entries
                    .iter()
                    .map(Self::plain_text)
                    .collect::<Vec<_>>()
                    .join("，");
                if !pvp_diff.is_empty() {
                    let pvp_text = pvp_diff.join("，");
                    if body.is_empty() {
                        body = format!("决斗场：{pvp_text}");
                    } else {
                        body.push_str(&format!("（决斗场：{pvp_text}）"));
                    }
                }
                let prefix = if *level == 0 {
                    "初始".to_owned()
                } else {
                    format!("升级 +{level}")
                };
                format!("{prefix}：{body}")
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct MonsterCard {
    pub image: Option<Icon>,
    pub monster_id: Option<i32>,
    pub slots: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Recipe {
    pub craft_skill: Option<String>,
    pub creation_rate: Option<i32>,
    pub gold: i32,
    pub materials: Vec<(i32, i32)>,
    pub bead_materials: Vec<(i32, i32)>,
    pub products: Vec<(i32, i32)>,
}

#[derive(Clone, Debug)]
pub struct Emancipate {
    pub explain: Option<String>,
    pub inputs: Vec<(i32, i32)>,
    pub outputs: Vec<(i32, i32)>,
}

#[derive(Clone, Debug)]
pub struct PackageCategory {
    pub label: String,
    pub recommend: Vec<i32>,
    pub items: Vec<(i32, i32)>,
}

#[derive(Clone, Debug)]
pub struct PackageContents {
    pub kind_label: String,
    pub selection_num: Option<i32>,
    pub guaranteed: Vec<(i32, i32)>,
    pub selections: Vec<(i32, i32)>,
    pub categories: Vec<PackageCategory>,
    pub preview_image: Option<Icon>,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub name: String,
    pub name2: Option<String>,
    pub description: String,
    pub explain: Option<String>,
    pub basic_explain: Option<String>,
    pub detail_explain: Option<String>,
    pub skill_explain: Option<String>,
    pub buff_explain: Option<String>,
    pub flavor_text: Option<String>,
    pub icon: Option<Icon>,
    pub icon_mark: Option<Icon>,
    pub field_image: Option<Icon>,
    pub kind: ItemKind,
    pub part: &'static str,
    pub subtype: &'static str,
    pub jobs: Vec<String>,
    pub equipment_type_raw: Option<String>,
    pub stackable_type_raw: Option<String>,
    pub rarity: Option<i32>,
    pub level: Option<i32>,
    pub grade: Option<i32>,
    pub attach_type: Option<String>,
    pub durability: Option<i32>,
    pub stack_limit: Option<i32>,
    pub weight: Option<i32>,
    pub price: Option<i32>,
    pub repair_price: Option<i32>,
    pub value: Option<i32>,
    pub cool_time: Option<i32>,
    pub anti_evil: Option<i32>,
    pub creation_rate: Option<i32>,
    pub minimum_rank: Option<i32>,
    pub minimum_itemmaking_level: Option<i32>,
    pub usable_world: Option<String>,
    pub usable_period: Option<i32>,
    pub expiration_date: Option<String>,
    pub cash_price: Option<i32>,
    pub enable_dye: bool,
    pub possible_kiri_protect: bool,
    pub random_option: bool,
    pub part_set_index: Option<i32>,
    /// Legacy raw attributes kept for backward compatibility.
    pub attributes: Vec<(String, String)>,
    /// Formatted base combat stats.
    pub stats: Vec<String>,
    /// Top-level `[pvp]` stat overrides on equipment.
    pub pvp_stats: Vec<String>,
    /// `[need material]` NPC shop purchase / exchange requirements on `.equ` and `.stk` items.
    pub exchange_materials: Vec<(i32, i32)>,
    /// `[skill levelup]` and `[skill data up]` entries.
    pub skill_effects: Vec<SkillEffect>,
    /// Rendered `[if]`/`[then]` conditional trigger lines.
    pub conditional_effects: Vec<String>,
    /// Rendered `[item aura]` / `[aura]` lines.
    pub aura_effects: Vec<String>,
    /// Rendered `[enchant]` / `[enchant table]` plain summary lines (cards, beads, emblems).
    pub enchant: Vec<String>,
    /// Structured enchant entries preserving skill links and upgrade tiers.
    pub enchant_entries: Vec<EnchantEntry>,
    /// Emblem / jewel socket targets (`[avatar emblem target type]` / `[avatar jewel target type]`).
    pub emblem_sockets: Vec<String>,
    /// Linked monster card item ID on enchant beads (`[monster card id]`).
    pub monster_card_id: Option<i32>,
    /// Target equipment item IDs for limited enchant beads (`[target item id]` / `[bead limited usable item]`).
    pub bead_target_items: Vec<i32>,
    /// Avatar selectable abilities (`[avatar select ability]`).
    pub avatar_options: Vec<AvatarOption>,
    /// Avatar socket slots (`[avatar type select]`).
    pub avatar_sockets: Vec<String>,
    /// Consumable usage effects (`[hp recovery]`, `[stat change]`, `[buff]`, etc.).
    pub use_effects: Vec<UseEffect>,
    pub monster_card: Option<MonsterCard>,
    pub recipe: Option<Recipe>,
    pub emancipate: Option<Emancipate>,
    pub prize_pool: Option<PrizePool>,
    pub package: Option<PackageContents>,
    pub set: Option<Box<EquipmentSet>>,
    pub is_avatar: bool,
    pub partial_tail: bool,
}

impl Item {
    /// Read-only item detail parse without round-trip editability checks.
    pub fn read(source: &Source, path: &str) -> Option<Self> {
        let script = Script::read(source, path)?;
        Some(parse_item(&script, path))
    }
}

pub(super) fn parse_item(script: &Script, path: &str) -> Item {
    let fields: Vec<_> = appearance::base_fields(script).collect();
    let attributes = legacy_attributes(script, &fields);
    let summary = ItemSummary::from_script(script, path);
    let is_avatar = appearance::is_avatar(script) || summary.kind == ItemKind::Avatar;

    let item_name = name(script, path, &["name", "name2"]);
    let name2 = script
        .string("name2")
        .map(clean_display_text)
        .filter(|s| !s.is_empty() && s != &item_name);

    let explain = script
        .string("explain")
        .or_else(|| script.string("color tag explain"))
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let basic_explain = script
        .string("basic explain")
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let detail_explain = script
        .string("detail explain")
        .or_else(|| script.string("detail explain for stackable"))
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let skill_explain = script
        .string("skill explain")
        .or_else(|| script.string("equipment skill explain"))
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let buff_explain = script
        .string("buff detail explain")
        .or_else(|| script.string("buff basic explain"))
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let flavor_text = script
        .string("flavor text")
        .map(clean_display_text)
        .filter(|s| !s.is_empty());

    let explain_raw = script
        .string("explain")
        .or_else(|| script.string("color tag explain"));
    let description = [explain_raw, script.string("flavor text")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
        .replace("\\n", "\n");

    let jobs = extract_job_labels(script, path);
    let stats = extract_stats(script, &fields);
    let pvp_stats = extract_pvp_stats(script);
    let exchange_materials = extract_need_materials(script);
    let skill_effects = extract_skill_effects(script, &fields);
    let mut conditional_effects = extract_top_active_status(script, &fields);
    conditional_effects.extend(extract_conditionals(script, None));
    let aura_effects = extract_auras(script, &fields);
    let (enchant_entries, emblem_sockets) = extract_enchant(script);
    let enchant: Vec<String> = enchant_entries
        .iter()
        .map(EnchantEntry::plain_text)
        .collect();
    let monster_card_id = script
        .field("monster card id")
        .first()
        .or_else(|| script.field("monster card item index").first())
        .and_then(Atom::int)
        .filter(|&id| id > 0);
    let bead_target_items = extract_bead_targets(script);
    let (avatar_options, avatar_sockets) = extract_avatar_options(script);
    let use_effects = extract_use_effects(script);
    let monster_card = extract_monster_card(script, summary.kind);
    let recipe = extract_recipe(script, summary.kind);
    let emancipate = extract_emancipate(script);
    let prize_pool = extract_prize_pool(script);
    let package = extract_package(script);

    let int_field = |tag: &str| {
        fields
            .iter()
            .find(|s| s.name == tag)
            .and_then(|s| script.data(s).first())
            .and_then(Atom::int)
    };
    let attach_type = script
        .string("attach type")
        .map(translate_attach_type)
        .or_else(|| int_field("attach type").and_then(translate_attach_type_int));
    let usable_world = script
        .string("usable world")
        .map(translate_usable_world)
        .filter(|s| !s.is_empty());
    let usable_period = int_field("usable period").filter(|&v| v > 0);
    let expiration_date = parse_expiration_date(script, &fields);

    Item {
        name: item_name,
        name2,
        description,
        explain,
        basic_explain,
        detail_explain,
        skill_explain,
        buff_explain,
        flavor_text,
        icon: image_ref(script, "icon"),
        icon_mark: image_ref(script, "icon mark"),
        field_image: image_ref(script, "field image"),
        kind: summary.kind,
        part: summary.part,
        subtype: summary.subtype,
        jobs,
        equipment_type_raw: script
            .string("equipment type")
            .map(|s| s.trim_matches(['[', ']']).to_owned()),
        stackable_type_raw: script
            .string("stackable type")
            .map(|s| s.trim_matches(['[', ']']).to_owned()),
        rarity: summary.rarity,
        level: summary.level,
        grade: int_field("grade"),
        attach_type,
        durability: int_field("durability").filter(|&v| v > 0),
        stack_limit: int_field("stack limit").filter(|&v| v > 0),
        weight: int_field("weight").filter(|&v| v > 0),
        price: int_field("price").filter(|&v| v > 0),
        repair_price: int_field("repair price").filter(|&v| v > 0),
        value: int_field("value").filter(|&v| v > 0),
        cool_time: int_field("cool time").filter(|&v| v > 0),
        anti_evil: int_field("anti evil").filter(|&v| v != 0),
        creation_rate: int_field("creation rate").filter(|&v| v > 0),
        minimum_rank: int_field("minimum rank").filter(|&v| v > 0),
        minimum_itemmaking_level: int_field("minimum itemmaking level").filter(|&v| v > 0),
        usable_world,
        usable_period,
        expiration_date,
        cash_price: int_field("cash").filter(|&v| v > 0),
        enable_dye: int_field("enable dye").is_some_and(|v| v != 0),
        possible_kiri_protect: script.first("possible kiri protect").is_some()
            && int_field("possible kiri protect") != Some(0),
        random_option: script.first("random option").is_some()
            && int_field("random option") != Some(0),
        part_set_index: summary.part_set_index,
        attributes,
        stats,
        pvp_stats,
        exchange_materials,
        skill_effects,
        conditional_effects,
        aura_effects,
        enchant,
        enchant_entries,
        emblem_sockets,
        monster_card_id,
        bead_target_items,
        avatar_options,
        avatar_sockets,
        use_effects,
        monster_card,
        recipe,
        emancipate,
        prize_pool,
        package,
        set: EquipmentSet::read(script).map(Box::new),
        is_avatar,
        partial_tail: script.partial_tail,
    }
}

fn legacy_attributes(script: &Script, fields: &[&Section]) -> Vec<(String, String)> {
    [
        ("equipment type", "装备类型"),
        ("stackable type", "道具类型"),
        ("usable job", "职业"),
        ("minimum level", "最低等级"),
        ("grade", "品级"),
        ("price", "价格"),
        ("trade price", "交易价格"),
        ("attach type", "绑定方式"),
        ("weight", "重量"),
        ("durability", "耐久"),
        ("physical attack", "物理攻击"),
        ("magical attack", "魔法攻击"),
        ("physical defense", "物理防御"),
        ("magical defense", "魔法防御"),
        ("separate attack", "独立攻击"),
        ("equipment physical attack", "装备物攻"),
        ("equipment magical attack", "装备魔攻"),
        ("critical hit", "物理暴击"),
        ("strength", "力量"),
        ("intelligence", "智力"),
        ("vitality", "体力"),
        ("spirit", "精神"),
        ("stack limit", "堆叠上限"),
    ]
    .into_iter()
    .filter_map(|(tag, label)| {
        let section = fields.iter().find(|s| s.name == tag)?;
        let data = script.data(section);
        (!data.is_empty()).then(|| {
            (
                label.into(),
                data.iter().map(Atom::label).collect::<Vec<_>>().join(" / "),
            )
        })
    })
    .collect()
}

// =========================================================================
// Classification helpers
// =========================================================================

fn clean_tag_token(raw: &str) -> String {
    raw.trim()
        .trim_matches(['[', ']', '`'])
        .to_ascii_lowercase()
}

fn classify_item(path: &str, eq_raw: &str, stk_raw: &str, script: &Script) -> ItemKind {
    let has_card_str = has_card_string_data(script);
    let has_monster_card = script.first("monster card id").is_some()
        || script.first("monster card item index").is_some();
    let has_package_or_booster = script.first("package data").is_some()
        || script.first("package data selection").is_some()
        || script.first("booster info").is_some();
    classify_item_fields(
        path,
        eq_raw,
        stk_raw,
        has_card_str,
        has_monster_card,
        has_package_or_booster,
    )
}

fn classify_item_fields(
    path: &str,
    eq_raw: &str,
    stk_raw: &str,
    has_card_str: bool,
    has_monster_card: bool,
    has_package_or_booster: bool,
) -> ItemKind {
    let lower = path.to_ascii_lowercase();
    if lower.contains("/monstercard/") {
        return ItemKind::Card;
    }
    let eq = clean_tag_token(eq_raw);
    if !eq.is_empty() {
        if eq.ends_with(" avatar") || eq.ends_with("아바타") {
            return ItemKind::Avatar;
        }
        return match eq.as_str() {
            "title name" | "special title" | "modifier" | "name tag" | "칭호" => ItemKind::Title,
            "creature" => ItemKind::Creature,
            "artifact red" | "artifact blue" | "artifact green" => ItemKind::PetEquipment,
            _ => ItemKind::Equipment,
        };
    }
    let stk = clean_tag_token(stk_raw);
    if !stk.is_empty() {
        return match stk.as_str() {
            "recipe" | "dungeon and life recipe" | "레서피" | "레시피" => ItemKind::Recipe,
            "avatar emblem" | "avatar jewel" | "flag gem" => ItemKind::Emblem,
            "quest" | "quest receive" | "퀘스트" => ItemKind::Quest,
            "material"
            | "meterial"
            | "material instant item"
            | "monster collection piece"
            | "play point items"
            | "재료" => {
                // Early monster cards used `[material]` with card image in `[string data]`.
                if has_card_str {
                    ItemKind::Card
                } else {
                    ItemKind::Material
                }
            }
            "material expert job" => {
                if has_card_str {
                    ItemKind::Card
                } else {
                    ItemKind::ExpertJob
                }
            }
            "enchant waste" | "auto enchant" => {
                if has_monster_card {
                    ItemKind::Bead
                } else {
                    ItemKind::ExpertJob
                }
            }
            "expert town potion" => ItemKind::ExpertJob,
            "creature" | "feed" | "creature expitem" => ItemKind::CreatureSupply,
            "contract" | "coupon" | "cera coupon" | "achievements item" | "upgrade limit cube" => {
                ItemKind::Contract
            }
            "legacy"
            | "항아리"
            | "유물"
            | "뽑기"
            | "upgradable legacy"
            | "stackable legacy"
            | "multi upgradable legacy"
            | "multi upgradable legacy bonus cera"
            | "random upgradable legacy"
            | "random goblin upgradable legacy"
            | "random ss upgradable legacy"
            | "apc legacy"
            | "lucky bag lottery"
            | "avatar pottery"
            | "booster"
            | "booster random"
            | "booster selection"
            | "cera booster"
            | "cera package"
            | "usable cera package"
            | "avatar gift"
            | "random reward item"
            | "grouped random box"
            | "smart drop"
            | "retry booster"
            | "lucky box"
            | "new lucky box"
            | "new lucky box gold"
            | "remodel lottery"
            | "dungeon and life booster" => ItemKind::BoxOrJar,
            "set" | "세트" | "설치" => {
                if has_package_or_booster {
                    ItemKind::BoxOrJar
                } else {
                    ItemKind::Consumable
                }
            }
            "waste"
            | "waste instant item"
            | "gold kaleido"
            | "소모"
            | "unlimited waste"
            | "consume"
            | "consumable"
            | "throw"
            | "투척"
            | "town and dungeon"
            | "unlimited town and dungeon"
            | "town status potion"
            | "teleport potion"
            | "npc teleport potion"
            | "disguise"
            | "random disguise"
            | "reusable disguise"
            | "auto use special buff"
            | "roulette buff"
            | "item upgrad buff usual upgrade"
            | "item upgrad buff amplify upgrade"
            | "global effect"
            | "only effect"
            | "scale effect"
            | "dye"
            | "equipment effect" => ItemKind::Consumable,
            _ => ItemKind::Other,
        };
    }
    ItemKind::from_path(path)
}

fn has_card_string_data(script: &Script) -> bool {
    script
        .field("string data")
        .first()
        .and_then(Atom::text)
        .is_some_and(|s| s.to_ascii_lowercase().contains("monstercard"))
}

fn detect_part(path: &str, eq_raw: &str) -> &'static str {
    let eq = clean_tag_token(eq_raw);
    let from_tag = match eq.as_str() {
        "weapon" | "skill weapon" | "support weapon" | "무기" => "weapon",
        "coat" | "coat avatar" | "skill coat" | "상의" | "상의 아바타" => "coat",
        "shoulder" | "어깨" => "shoulder",
        "pants" | "pants avatar" | "하의" | "하의 아바타" => "pants",
        "shoes" | "shoes avatar" | "신발" | "신발 아바타" => "shoes",
        "waist" | "waist avatar" | "허리" | "허리 아바타" => "waist",
        "amulet" | "목걸이" => "amulet",
        "wrist" | "팔찌" => "wrist",
        "ring" | "반지" => "ring",
        "support" | "보조장비" => "support",
        "magic stone" | "마법석" => "magicstone",
        "earring" | "귀걸이" => "earring",
        "title name" | "special title" | "modifier" | "name tag" | "칭호" => "title",
        "hat avatar" | "모자 아바타" => "hat",
        "hair avatar" | "머리 아바타" => "hair",
        "face avatar" | "얼굴 아바타" => "face",
        "breast avatar" | "목가슴 아바타" => "breast",
        "skin avatar" | "피부 아바타" => "skin",
        "aurora avatar" | "오라 아바타" => "aurora",
        "weapon avatar" | "무기 아바타" => "weapon_avatar",
        "creature" => "creature",
        "artifact red" => "artifact_red",
        "artifact blue" => "artifact_blue",
        "artifact green" => "artifact_green",
        "charm" => "charm",
        "talisman" => "talisman",
        "odd" => "odd",
        "amalgamation stone" => "amalgamation_stone",
        _ => "",
    };
    if !from_tag.is_empty() {
        return from_tag;
    }
    part_from_path(path)
}

pub(super) fn part_label_from_raw(raw: &str) -> String {
    let key = detect_part("", raw);
    if !key.is_empty() {
        let label = part_label(key);
        if !label.is_empty() {
            return label.to_owned();
        }
    }
    clean_tag_token(raw)
}

fn part_from_path(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("equipment/creature/") {
        if lower.contains("/artifact_red/") {
            return "artifact_red";
        }
        if lower.contains("/artifact_blue/") {
            return "artifact_blue";
        }
        if lower.contains("/artifact_green/") {
            return "artifact_green";
        }
        return "creature";
    }
    if lower.starts_with("equipment/title/") {
        return "title";
    }
    let Some(rest) = lower.strip_prefix("equipment/character/") else {
        return "";
    };
    let is_avatar_path = rest.contains("/avatar/") || rest.contains("/at_avatar/");
    let mut parts = rest.split('/');
    let _job = parts.next();
    for seg in parts {
        if seg.ends_with(".equ") {
            break;
        }
        let mapped = match seg {
            "weapon" if is_avatar_path => "weapon_avatar",
            "weapon" => "weapon",
            "jacket" | "coat" => "coat",
            "shoulder" => "shoulder",
            "pants" => "pants",
            "shoes" => "shoes",
            "belt" | "waist" => "waist",
            "amulet" => "amulet",
            "wrist" => "wrist",
            "ring" => "ring",
            "support" => "support",
            "magicstone" => "magicstone",
            "earring" => "earring",
            "title" => "title",
            "cap" | "hat" => "hat",
            "hair" => "hair",
            "face" => "face",
            "neck" | "breast" => "breast",
            "skin" => "skin",
            "aurora" | "aura" => "aurora",
            "talisman" => "talisman",
            "odd" => "odd",
            "amalgamation" | "amalgamation_stone" => "amalgamation_stone",
            _ => "",
        };
        if !mapped.is_empty() {
            return mapped;
        }
    }
    ""
}

fn detect_subtype(path: &str, part: &str, script: &Script) -> &'static str {
    detect_subtype_fields(
        path,
        part,
        script.string("item group name"),
        script.field("sub type").first().and_then(Atom::int),
    )
}

fn detect_subtype_fields(
    path: &str,
    part: &str,
    item_group_name: Option<&str>,
    sub_type_int: Option<i32>,
) -> &'static str {
    if let Some(group) = item_group_name {
        let g = clean_tag_token(group);
        for token in g.split_whitespace() {
            let mapped = match token {
                "cloth" | "cl" => "cloth",
                "leather" | "lt" => "leather",
                "larmor" | "la" | "light" => "larmor",
                "harmor" | "ha" | "heavy" => "harmor",
                "plate" | "pl" => "plate",
                other => match_weapon_subtype(other),
            };
            if !mapped.is_empty() {
                return mapped;
            }
        }
        let full = match_weapon_subtype(&g.replace(' ', ""));
        if !full.is_empty() {
            return full;
        }
    }
    let from_path = subtype_from_path(path);
    if !from_path.is_empty() {
        return from_path;
    }
    if matches!(part, "coat" | "shoulder" | "pants" | "shoes" | "waist")
        && let Some(sub) = sub_type_int
    {
        return match sub {
            0 => "cloth",
            1 => "leather",
            2 => "larmor",
            3 => "harmor",
            4 => "plate",
            _ => "",
        };
    }
    ""
}

fn subtype_from_path(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    for seg in lower.split('/') {
        if seg.ends_with(".equ") {
            break;
        }
        let mapped = match seg {
            "cloth" => "cloth",
            "leather" => "leather",
            "larmor" => "larmor",
            "harmor" => "harmor",
            "plate" => "plate",
            other => match_weapon_subtype(other),
        };
        if !mapped.is_empty() {
            return mapped;
        }
    }
    ""
}

fn match_weapon_subtype(token: &str) -> &'static str {
    match token {
        "ssword" | "shortsword" => "ssword",
        "katana" => "katana",
        "hsword" | "greatsword" | "lgswd" => "hsword",
        "club" | "bludgeon" => "club",
        "beamsword" | "beamswd" | "lightsabre" => "beamsword",
        "boxglove" | "boxingglove" | "bglove" => "boxglove",
        "knuckle" => "knuckle",
        "tonfa" => "tonfa",
        "claw" => "claw",
        "gauntlet" => "gauntlet",
        "spear" => "spear",
        "pole" => "pole",
        "staff" => "staff",
        "rod" => "rod",
        "broom" | "broomstick" => "broom",
        "revolver" => "revolver",
        "automatic" | "auto" | "autopistol" => "automatic",
        "bowgun" => "bowgun",
        "musket" => "musket",
        "hcannon" | "handcannon" | "cannon" => "hcannon",
        "cross" => "cross",
        "rosary" => "rosary",
        "totem" => "totem",
        "scythe" => "scythe",
        "axe" | "battleaxe" => "axe",
        "dagger" => "dagger",
        "twinsword" | "dualblade" => "twinsword",
        "wand" => "wand",
        "chakraweapon" | "kunai" | "chakram" | "vajra" => "chakraweapon",
        "longlance" | "lance" | "pike" => "longlance",
        "halberd" => "halberd",
        "beamspear" | "beam_spear" => "beam_spear",
        "javelin" => "javelin",
        "odachi" | "lblade" => "odachi",
        "kodachi" | "sblade" => "kodachi",
        "squaresword" | "mswd" => "squaresword",
        "coreblade" | "coreswd" => "coreblade",
        "shield" => "shield",
        "sbow" | "lyricbow" => "sbow",
        "lbow" | "longbow" => "lbow",
        "cbow" | "compoundbow" => "cbow",
        "ebow" | "elderbow" => "ebow",
        _ => "",
    }
}

fn detect_job_mask(path: &str, script: &Script) -> u32 {
    let mut mask = 0u32;
    for atom in script.field("usable job") {
        if let Some(raw) = atom.text()
            && let Some(key) = normalize_job_key(raw)
        {
            mask |= job_bit(key);
        }
    }
    if mask != 0 {
        return mask;
    }
    job_from_path(path).map_or(0, job_bit)
}

fn job_from_path(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    let rest = lower.strip_prefix("equipment/character/")?;
    let mut parts = rest.split('/');
    let first = parts.next()?;
    let second = parts.next().unwrap_or("");
    if second == "at_avatar" {
        return match first {
            "gunner" => Some("atgunner"),
            "fighter" => Some("atfighter"),
            "mage" => Some("atmage"),
            "swordman" => Some("atswordman"),
            "priest" => Some("atpriest"),
            _ => normalize_job_key(first),
        };
    }
    normalize_job_key(first)
}

fn extract_job_labels(script: &Script, path: &str) -> Vec<String> {
    let mut labels = Vec::new();
    for atom in script.field("usable job") {
        if let Some(raw) = atom.text() {
            let label = normalize_job_key(raw)
                .map(|k| job_label(k).to_owned())
                .unwrap_or_else(|| clean_tag_token(raw));
            if !label.is_empty() && !labels.contains(&label) {
                labels.push(label);
            }
        }
    }
    if labels.is_empty()
        && let Some(key) = job_from_path(path)
    {
        labels.push(job_label(key).to_owned());
    }
    labels
}

pub fn translate_attach_type(raw: &str) -> String {
    match clean_tag_token(raw).as_str() {
        "free" | "자유" => "可自由交易".into(),
        "trade" | "거래" | "교환" => "无法交易".into(),
        "trade delete" | "교환삭제" => "无法交易 / 不可丢弃".into(),
        "sealing" | "밀봉" => "封装（解封后无法交易）".into(),
        "sealing trade" => "封装（可重新封装）".into(),
        "sealing not resealing for equip" => "封装（解封后无法再次封装）".into(),
        "account" => "账号绑定".into(),
        "account equipped not trade" => "账号绑定（穿戴后无法交易）".into(),
        "account equipped seal" => "账号绑定（穿戴后封装）".into(),
        "trade limit account" => "账号绑定（限定交易）".into(),
        "trade only auction" => "仅限拍卖行交易".into(),
        "avatar trade" => "装扮可交易".into(),
        "trade count" => "限定交易次数".into(),
        other => other.to_owned(),
    }
}

fn translate_attach_type_int(code: i32) -> Option<String> {
    match code {
        0 => Some("可自由交易".into()),
        1 => Some("无法交易".into()),
        2 => Some("无法交易 / 不可丢弃".into()),
        _ => None,
    }
}

fn parse_expiration_date(script: &Script, fields: &[&Section]) -> Option<String> {
    let sec = fields.iter().find(|s| s.name == "expiration date")?;
    let data = script.data(sec);
    if let Some(raw) = data.first().and_then(Atom::text) {
        let cleaned = clean_display_text(raw);
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    let val = data.first().and_then(Atom::int)?;
    if val <= 0 {
        return None;
    }
    if val >= 100_000_000 {
        Some(format_unix_utc(i64::from(val)))
    } else if (20_000_101..=20_991_231).contains(&val) {
        let y = val / 10_000;
        let m = (val / 100) % 100;
        let d = val % 100;
        if (1..=12).contains(&m) && (1..=31).contains(&d) {
            return Some(format!("{y:04}-{m:02}-{d:02}"));
        }
        Some(format!("{val} 天"))
    } else {
        Some(format!("{val} 天"))
    }
}

/// Howard Hinnant's civil-from-days algorithm: formats Unix seconds as `YYYY-MM-DD HH:MM UTC`.
fn format_unix_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02} UTC")
}

// =========================================================================
// Base combat stats & stat labels
// =========================================================================

pub const STAT_TAGS: &[(&str, &str)] = &[
    ("equipment physical attack", "物理攻击力"),
    ("equipment magical attack", "魔法攻击力"),
    ("separate attack", "独立攻击力"),
    ("equipment physical defense", "物理防御力"),
    ("equipment magical defense", "魔法防御力"),
    ("physical attack", "力量"),
    ("magical attack", "智力"),
    ("physical defense", "体力"),
    ("magical defense", "精神"),
    ("strength", "力量"),
    ("intelligence", "智力"),
    ("vitality", "体力"),
    ("spirit", "精神"),
    ("hp max", "HP MAX"),
    ("mp max", "MP MAX"),
    ("hp regen speed", "HP 恢复"),
    ("mp regen speed", "MP 恢复"),
    ("mp regen speed rate", "MP 恢复速度"),
    ("attack speed", "攻击速度"),
    ("cast speed", "施放速度"),
    ("move speed", "移动速度"),
    ("room list move speed rate", "城镇移动速度"),
    ("physical critical hit", "物理暴击"),
    ("magical critical hit", "魔法暴击"),
    ("physical critical hit rate", "物理暴击率"),
    ("magical critical hit rate", "魔法暴击率"),
    ("critical hit", "暴击"),
    ("critical hit rate", "暴击率"),
    ("attack success", "命中率"),
    ("stuck", "命中率"),
    ("stuck resistance", "回避率"),
    ("hit recovery", "硬直"),
    ("rigidity", "僵直度"),
    ("jump power", "跳跃力"),
    ("inventory limit", "负重上限"),
    ("all elemental attack", "所有属性强化"),
    ("fire attack", "火属性强化"),
    ("water attack", "冰属性强化"),
    ("light attack", "光属性强化"),
    ("dark attack", "暗属性强化"),
    ("all elemental resistance", "所有属性抗性"),
    ("fire resistance", "火属性抗性"),
    ("water resistance", "冰属性抗性"),
    ("light resistance", "光属性抗性"),
    ("dark resistance", "暗属性抗性"),
    ("all activestatus resistance", "所有异常状态抗性"),
    ("stun resistance", "眩晕抗性"),
    ("freeze resistance", "冰冻抗性"),
    ("poison resistance", "中毒抗性"),
    ("bleed resistance", "出血抗性"),
    ("bleeding resistance", "出血抗性"),
    ("weapon break resistance", "武器破坏抗性"),
    ("armor break resistance", "防具破坏抗性"),
    ("burn resistance", "灼烧抗性"),
    ("curse resistance", "诅咒抗性"),
    ("blind resistance", "失明抗性"),
    ("confuse resistance", "混乱抗性"),
    ("slow resistance", "减速抗性"),
    ("stone resistance", "石化抗性"),
    ("hold resistance", "束缚抗性"),
    ("sleep resistance", "睡眠抗性"),
    ("piercing resistance", "穿刺抗性"),
    ("lightning resistance", "感电抗性"),
    ("deelement resistance", "除魔抗性"),
    ("deadlystrike resistance", "即死抗性"),
    ("ignore defense", "无视防御"),
    ("hp drain", "HP 吸收"),
    ("mp drain", "MP 吸收"),
    // Creature & pet artifact stat tags
    ("creature physical attack", "宠物物理攻击力"),
    ("creature magical attack", "宠物魔法攻击力"),
    ("creature separate attack", "宠物独立攻击力"),
    ("creature physical critical hit", "宠物物理暴击"),
    ("creature magical critical hit", "宠物魔法暴击"),
    ("creature mp max", "宠物 MP MAX"),
    ("creature food consume rate", "宠物饱食度消耗"),
    ("creature skill charge time rate", "宠物技能蓄气时间"),
    ("creature expbonus", "宠物经验加成"),
    // Higher-version (S4A3 / V23) additive / growth stat tags
    ("add equipment physical attack", "附加物理攻击力"),
    ("add equipment magical attack", "附加魔法攻击力"),
    ("add separate attack", "附加独立攻击力"),
    ("add equipment physical defense", "附加物理防御力"),
    ("add equipment magical defense", "附加魔法防御力"),
    ("add physical attack", "附加力量"),
    ("add magical attack", "附加智力"),
    ("add physical defense", "附加体力"),
    ("add magical defense", "附加精神"),
    ("add hp max", "附加 HP MAX"),
    ("add mp max", "附加 MP MAX"),
    ("add attack speed", "附加攻击速度"),
    ("add cast speed", "附加施放速度"),
    ("add move speed", "附加移动速度"),
    ("add physical critical hit", "附加物理暴击"),
    ("add magical critical hit", "附加魔法暴击"),
    ("add stuck", "附加命中率"),
    ("add stuck resistance", "附加回避率"),
    ("add absolute damage", "附加伤害（白字）"),
    ("add absolute defense percent", "伤害减免"),
    ("add all elemental attack", "附加所有属性强化"),
    ("add fire attack", "附加火属性强化"),
    ("add water attack", "附加冰属性强化"),
    ("add light attack", "附加光属性强化"),
    ("add dark attack", "附加暗属性强化"),
    ("add all elemental resistance", "附加所有属性抗性"),
    // 110-cap equipment stats
    ("fame value", "冒险家名望"),
    ("add fame value", "附加名望"),
    ("unique option fame value", "固有词条名望"),
    ("minimum fame value", "名望要求"),
    ("add anti evil", "附加抗魔值"),
    ("equipment damage", "攻击强化"),
    ("add equipment damage", "附加攻击强化"),
    ("equipment damage rate", "攻击强化增幅"),
    ("equipment buff", "增益量"),
    ("add equipment buff", "附加增益量"),
    ("equipment buff rate", "增益量增幅"),
    ("hp max rate", "HP MAX"),
    ("mp max rate", "MP MAX"),
    ("all damage rate", "技能伤害"),
    ("skill cooltime set item rate", "技能冷却时间"),
    ("physical back attack critical hit", "物理背击暴击"),
    ("magical back attack critical hit", "魔法背击暴击"),
    ("physical damage reduce", "物理伤害减免"),
    ("magical damage reduce", "魔法伤害减免"),
];

pub fn stat_label(tag: &str) -> Option<&'static str> {
    let lower = tag
        .trim()
        .trim_matches(['[', ']', '`'])
        .to_ascii_lowercase();
    match lower.as_str() {
        "hp" => Some("HP"),
        "mp" => Some("MP"),
        "all" => Some("全属性"),
        "fire resist" => Some("火属性抗性"),
        "water resist" => Some("冰属性抗性"),
        "light resist" => Some("光属性抗性"),
        "dark resist" => Some("暗属性抗性"),
        _ => STAT_TAGS
            .iter()
            .find(|&&(k, _)| k == lower)
            .map(|&(_, v)| v),
    }
}

pub fn element_label(raw: &str) -> String {
    let lower = clean_tag_token(raw);
    let stripped = lower.strip_suffix(" element").unwrap_or(&lower).trim();
    match stripped {
        "fire" | "화" => "火".into(),
        "water" | "수" => "冰".into(),
        "light" | "명" => "光".into(),
        "dark" | "암" => "暗".into(),
        "none" | "무" => String::new(),
        other => other.to_owned(),
    }
}

pub fn format_signed_number(val: f32) -> String {
    if (val - val.trunc()).abs() < 1e-4 {
        let i = val as i64;
        if i > 0 {
            format!("+{i}")
        } else {
            i.to_string()
        }
    } else if val > 0.0 {
        format!("+{}", format_clean_float(val))
    } else {
        format_clean_float(val)
    }
}

fn format_clean_float(val: f32) -> String {
    let s = format!("{val:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

pub(super) fn format_stat_entry(tag: &str, label: &str, atoms: &[Atom]) -> Option<String> {
    let nums: Vec<f32> = atoms.iter().filter_map(Atom::float).collect();
    if nums.is_empty() {
        return None;
    }
    let lower = tag.to_ascii_lowercase();
    let format_single = |v: f32| -> String {
        match lower.as_str() {
            "attack speed"
            | "cast speed"
            | "move speed"
            | "stuck resistance"
            | "add attack speed"
            | "add cast speed"
            | "add move speed"
            | "add stuck resistance" => {
                let pct = v / 10.0;
                format!("{}%", format_signed_number(pct))
            }
            "room list move speed rate" => {
                let pct = if v.abs() <= 5.0 { v * 100.0 } else { v };
                format!("{}%", format_signed_number(pct))
            }
            "mp regen speed rate"
            | "hp max rate"
            | "mp max rate"
            | "all damage rate"
            | "skill cooltime set item rate"
            | "equipment damage rate"
            | "equipment buff rate" => {
                let pct = if v.abs() > 0.0 && v.abs() < 1.0 {
                    v * 100.0
                } else {
                    v
                };
                format!("{}%", format_signed_number(pct))
            }
            "inventory limit" if v.abs() >= 100.0 => {
                format!("{} kg", format_signed_number(v / 1000.0))
            }
            "stuck" | "add stuck" => {
                // In DNF scripts, negative `stuck` reduces miss rate -> positive hit rate.
                format!("{}%", format_signed_number(-v))
            }
            "physical critical hit"
            | "magical critical hit"
            | "physical critical hit rate"
            | "magical critical hit rate"
            | "physical back attack critical hit"
            | "magical back attack critical hit"
            | "critical hit"
            | "critical hit rate"
            | "attack success"
            | "creature physical critical hit"
            | "creature magical critical hit"
            | "creature food consume rate"
            | "creature skill charge time rate"
            | "creature expbonus"
            | "add physical critical hit"
            | "add magical critical hit"
            | "add absolute damage"
            | "add absolute defense percent" => format!("{}%", format_signed_number(v)),
            _ => format_signed_number(v),
        }
    };
    if nums.len() >= 2
        && matches!(
            lower.as_str(),
            "equipment physical attack"
                | "equipment magical attack"
                | "equipment physical defense"
                | "equipment magical defense"
                | "separate attack"
                | "add equipment physical attack"
                | "add equipment magical attack"
                | "add equipment physical defense"
                | "add equipment magical defense"
                | "add separate attack"
        )
    {
        let a = nums[0] as i64;
        let b = nums[1] as i64;
        if a == 0 && b == 0 {
            return None;
        }
        if a == b {
            return Some(format!("{label} {}", format_signed_number(a as f32)));
        }
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        return Some(format!(
            "{label} {} ~ {}",
            format_signed_number(lo as f32),
            format_signed_number(hi as f32)
        ));
    }
    if nums[0].abs() < 1e-6 {
        return None;
    }
    Some(format!("{label} {}", format_single(nums[0])))
}

fn extract_stats(script: &Script, fields: &[&Section]) -> Vec<String> {
    let mut out = Vec::new();
    for &(tag, label) in STAT_TAGS {
        if let Some(sec) = fields.iter().find(|s| s.name == tag)
            && let Some(line) = format_stat_entry(tag, label, script.data(sec))
        {
            out.push(line);
        }
    }
    if let Some(sec) = fields.iter().find(|s| s.name == "elemental property") {
        for atom in script.data(sec) {
            if let Some(raw) = atom.text() {
                let elem = element_label(raw);
                if !elem.is_empty() {
                    out.push(format!("{elem}属性攻击"));
                }
            }
        }
    }
    out
}

fn extract_pvp_stats(script: &Script) -> Vec<String> {
    let mut out = Vec::new();
    for sec in script.all("pvp") {
        // Only top-level `[pvp]` on equipment (ignore `[pvp]` nested in `[enchant index]`)
        if script.parent(sec).is_some() {
            continue;
        }
        let children: Vec<&Section> = script
            .children(sec)
            .iter()
            .filter(|c| script.parent(c).map(|p| p.tag) == Some(sec.tag))
            .collect();
        for line in extract_stats(script, &children) {
            if !out.contains(&line) {
                out.push(line);
            }
        }
    }
    out
}

fn extract_need_materials(script: &Script) -> Vec<(i32, i32)> {
    let mut out = Vec::new();
    for sec in script.all("need material") {
        if script.parent(sec).is_some() {
            continue;
        }
        for pair in script.data(sec).as_chunks::<2>().0 {
            if let (Some(id), Some(cnt)) = (pair[0].int(), pair[1].int())
                && id > 0
                && cnt > 0
            {
                out.push((id, cnt));
            }
        }
    }
    out
}

fn extract_top_active_status(script: &Script, fields: &[&Section]) -> Vec<String> {
    let mut out = Vec::new();
    for sec in fields {
        if sec.name != "active status" {
            continue;
        }
        let data = script.data(sec);
        let Some(raw_st) = data.iter().find_map(Atom::text) else {
            continue;
        };
        if matches!(clean_tag_token(raw_st).as_str(), "" | "none" | "없음") {
            continue;
        }
        let st = status_name(raw_st);
        let nums: Vec<f32> = data.iter().filter_map(Atom::float).collect();
        let line = match (nums.first(), nums.get(1)) {
            (Some(&prob), Some(&lv)) if prob > 0.0 && lv > 0.0 => format!(
                "攻击时有 {}% 几率使敌人进入【{st}】状态（Lv.{}）",
                format_clean_float(prob),
                lv as i32
            ),
            (Some(&prob), _) if prob > 0.0 => {
                format!(
                    "攻击时有 {}% 几率使敌人进入【{st}】状态",
                    format_clean_float(prob)
                )
            }
            _ => format!("攻击时有几率使敌人进入【{st}】状态"),
        };
        out.push(line);
    }
    out
}

fn extract_bead_targets(script: &Script) -> Vec<i32> {
    let mut out = Vec::new();
    for tag in ["target item id", "bead limited usable item"] {
        for sec in script.all(tag) {
            for atom in script.data(sec) {
                if let Some(id) = atom.int()
                    && id > 0
                    && !out.contains(&id)
                {
                    out.push(id);
                }
            }
        }
    }
    out
}

fn translate_usable_world(raw: &str) -> String {
    match clean_tag_token(raw).as_str() {
        "fair" | "fair pvp" => "公平决斗场专用".into(),
        "pvp" => "决斗场专用".into(),
        "dungeon" => "地下城专用".into(),
        "tower" => "绝望/死亡之塔专用".into(),
        other => other.to_owned(),
    }
}

// =========================================================================
// Skill effects ([skill levelup] / [skill data up])
// =========================================================================

fn extract_skill_effects(script: &Script, fields: &[&Section]) -> Vec<SkillEffect> {
    let mut out = Vec::new();
    for sec in fields {
        if sec.name == "skill levelup" {
            parse_skill_levelup_atoms(script.data(sec), &mut out);
        } else if sec.name == "skill data up" {
            parse_skill_data_up_atoms(script.data(sec), &mut out);
        }
    }
    out
}

pub(super) fn parse_skill_levelup_atoms(atoms: &[Atom], out: &mut Vec<SkillEffect>) {
    let mut i = 0;
    while i + 2 < atoms.len() {
        if let (Some(job), Some(skill_id), Some(delta)) =
            (atoms[i].text(), atoms[i + 1].int(), atoms[i + 2].int())
        {
            out.push(SkillEffect::LevelUp {
                job: normalize_job_key(job)
                    .map(str::to_owned)
                    .unwrap_or_else(|| clean_tag_token(job)),
                skill_id,
                delta,
            });
            i += 3;
        } else {
            i += 1;
        }
    }
}

pub(super) fn parse_skill_data_up_atoms(atoms: &[Atom], out: &mut Vec<SkillEffect>) {
    // Entries start with: Text(job_tag), Int(skill_id), followed by qualifiers until next job tag.
    let mut i = 0;
    while i + 1 < atoms.len() {
        let Some(raw_job) = atoms[i].text() else {
            i += 1;
            continue;
        };
        let Some(job_key) = normalize_job_key(raw_job) else {
            i += 1;
            continue;
        };
        let Some(skill_id) = atoms[i + 1].int() else {
            i += 1;
            continue;
        };
        let mut j = i + 2;
        while j < atoms.len() {
            if let Some(next_text) = atoms[j].text()
                && normalize_job_key(next_text).is_some()
                && atoms.get(j + 1).and_then(Atom::int).is_some()
            {
                break;
            }
            j += 1;
        }
        let detail = format_skill_data_detail(&atoms[i + 2..j]);
        out.push(SkillEffect::DataUp {
            job: job_key.to_owned(),
            skill_id,
            detail,
        });
        i = j;
    }
}

fn format_skill_data_detail(tokens: &[Atom]) -> String {
    // Typical patterns:
    //   `[dungeon type]` `[cooltime]` 0 `+` -400   -> 地下城 冷却时间 -400毫秒 (-0.4秒)
    //   `[dungeon type]` `[cooltime]` 0 `%` -15    -> 地下城 冷却时间 -15%
    //   `[dungeon type]` `[mp]` 0 `%` -10          -> 地下城 MP消耗 -10%
    //   `[dungeon type]` `[skill consume item]` 0 `+` 1 -> 地下城 消耗道具 +1
    //   `[all]` `[level]` 0 `%` 20                 -> 技能数据 #0 +20%
    let mut scope = "";
    let mut field = "";
    let mut op = "";
    let mut nums: Vec<f32> = Vec::new();
    for atom in tokens {
        if let Some(text) = atom.text() {
            let key = clean_tag_token(text);
            match key.as_str() {
                "all" => scope = "",
                "dungeon" | "dungeon type" => scope = "地下城 ",
                "pvp" | "pvp type" => scope = "决斗场 ",
                "cooltime" => field = "cooltime",
                "mp" => field = "mp",
                "skill consume item" => field = "consume",
                "level" => field = "level",
                "static" => field = "static",
                "+" | "-" | "%" => {
                    op = if key == "%" {
                        "%"
                    } else if key == "-" {
                        "-"
                    } else {
                        "+"
                    }
                }
                _ => {}
            }
        } else if let Some(v) = atom.float() {
            nums.push(v);
        }
    }
    if let Some(&val) = nums.last()
        && !field.is_empty()
    {
        let signed_val = if op == "-" { -val.abs() } else { val };
        let formatted_val = if op == "%" {
            format!("{}%", format_signed_number(signed_val))
        } else if field == "cooltime" && signed_val.abs() >= 100.0 {
            let sign = if signed_val < 0.0 { "-" } else { "+" };
            format!("{sign}{}", millis_text(signed_val.abs() as i32))
        } else {
            format_signed_number(signed_val)
        };
        return match field {
            "cooltime" => format!("{scope}冷却时间 {formatted_val}"),
            "mp" => format!("{scope}MP 消耗 {formatted_val}"),
            "consume" => format!("{scope}消耗道具 {formatted_val}"),
            "level" | "static" => {
                if let Some(&idx) = nums.first()
                    && nums.len() >= 2
                {
                    let kind = if field == "level" {
                        "成长项"
                    } else {
                        "固定项"
                    };
                    format!("{scope}{kind} #{} {formatted_val}", idx as i32)
                } else {
                    format!("{scope}技能效果 {formatted_val}")
                }
            }
            _ => format!("{scope}{field} {formatted_val}"),
        };
    }
    tokens
        .iter()
        .map(format_skill_data_token)
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_skill_data_token(atom: &Atom) -> String {
    if let Some(text) = atom.text() {
        let key = clean_tag_token(text);
        match key.as_str() {
            "all" => "全部".into(),
            "dungeon" | "dungeon type" => "地下城".into(),
            "pvp" | "pvp type" => "决斗场".into(),
            "level" => "逐级".into(),
            "static" => "静态".into(),
            "cooltime" => "冷却".into(),
            "mp" => "MP消耗".into(),
            "common" => "通用".into(),
            "+" | "-" | "%" => key,
            other => other.to_owned(),
        }
    } else {
        atom.label()
    }
}

// =========================================================================
// Conditional effects ([if] ... [/if] [then] ... [/then])
// =========================================================================

pub(super) fn extract_conditionals(script: &Script, range: Option<(usize, usize)>) -> Vec<String> {
    let in_range = |sec: &Section| match range {
        Some((start, end)) => sec.tag >= start && sec.tag < end,
        None => {
            // Skip [if]/[then] nested inside [set ability] or [piece set ability] or [enchant]
            let mut parent = script.parent(sec);
            while let Some(p) = parent {
                if matches!(
                    p.name.as_str(),
                    "set ability"
                        | "piece set ability"
                        | "enchant"
                        | "enchant table"
                        | "enchant index"
                        | "pvp"
                ) {
                    return false;
                }
                parent = script.parent(p);
            }
            true
        }
    };
    let blocks: Vec<&Section> = script
        .sections
        .iter()
        .filter(|s| matches!(s.name.as_str(), "if" | "then") && in_range(s))
        .collect();
    let mut result = Vec::new();
    let mut i = 0;
    while i < blocks.len() {
        if blocks[i].name == "if" {
            let cond = render_cond_side(script, blocks[i], true);
            let mut outcomes = Vec::new();
            let mut j = i + 1;
            while j < blocks.len() && blocks[j].name == "then" {
                let outcome = render_cond_side(script, blocks[j], false);
                if !outcome.is_empty() {
                    outcomes.push(outcome);
                }
                j += 1;
            }
            let outcome = outcomes.join("；");
            if !cond.is_empty() || !outcome.is_empty() {
                let mut line = if cond.is_empty() {
                    "触发效果".into()
                } else {
                    cond
                };
                if !outcome.is_empty() {
                    line.push_str(" → ");
                    line.push_str(&outcome);
                }
                result.push(line);
            }
            i = j;
        } else {
            // Standalone [then] without preceding [if]
            let outcome = render_cond_side(script, blocks[i], false);
            if !outcome.is_empty() {
                result.push(format!("触发效果 → {outcome}"));
            }
            i += 1;
        }
    }
    result
}

fn render_cond_side(script: &Script, block: &Section, is_if: bool) -> String {
    let mut parts = Vec::new();
    for child in script.children(block) {
        let rendered = render_cond_tag(&child.name, script.data(child), is_if);
        if !rendered.is_empty() {
            parts.push(rendered);
        }
    }
    parts.join("，")
}

fn millis_text(ms: i32) -> String {
    let ms = ms.max(0);
    if ms < 60_000 {
        if ms >= 1000 && ms % 1000 == 0 {
            format!("{}秒", ms / 1000)
        } else if ms >= 1000 {
            format!("{}秒", format_clean_float(ms as f32 / 1000.0))
        } else {
            format!("{ms}毫秒")
        }
    } else if ms < 3_600_000 {
        let rem = ms % 60_000;
        if rem == 0 {
            format!("{}分钟", ms / 60_000)
        } else {
            format!("{}分{}", ms / 60_000, millis_text(rem))
        }
    } else {
        let rem = ms % 3_600_000;
        if rem == 0 {
            format!("{}小时", ms / 3_600_000)
        } else {
            format!("{}小时{}", ms / 3_600_000, millis_text(rem))
        }
    }
}

fn status_name(raw: &str) -> String {
    match clean_tag_token(raw).as_str() {
        "stun" | "스턴" => "眩晕".into(),
        "bleed" | "bleeding" | "블리딩" => "出血".into(),
        "burn" => "灼烧".into(),
        "freeze" | "프리즈" => "冰冻".into(),
        "poison" | "포이즌" => "中毒".into(),
        "curse" | "커스" => "诅咒".into(),
        "blind" | "블라인드" => "失明".into(),
        "lightning" | "라이트닝" => "感电".into(),
        "slow" | "슬로우" => "减速".into(),
        "stone" | "petrification" | "스톤" => "石化".into(),
        "sleep" | "슬립" => "睡眠".into(),
        "confuse" | "confusion" | "컨퓨즈" => "混乱".into(),
        "hold" | "홀드" => "束缚".into(),
        "bless" | "블레스" => "祝福".into(),
        "haste" | "헤이스트" => "迅捷".into(),
        "darkness" => "黑暗".into(),
        "recover" => "恢复".into(),
        "armor break" => "破甲".into(),
        "weapon break" => "断武".into(),
        "disease" => "疾病".into(),
        "mindcontrol" => "精神控制".into(),
        "silence" => "沉默".into(),
        "deelement" | "디엘레먼트" => "除魔".into(),
        "deadlystrike" | "즉사" => "即死".into(),
        "all" | "any" => "随机异常状态".into(),
        other => other.to_owned(),
    }
}

fn buff_name(raw: &str) -> String {
    match clean_tag_token(raw).as_str() {
        "superarmor" => "霸体".into(),
        "unbreakable" => "无敌".into(),
        "camoflage" | "camouflage" => "隐身".into(),
        other => other.to_owned(),
    }
}

fn target_name(raw: &str) -> String {
    match clean_tag_token(raw).as_str() {
        "enemy" => "敌人".into(),
        "my" | "me" | "myself" => "自身".into(),
        "party" | "my party" => "队友".into(),
        "all party" => "己方全队".into(),
        "target" => "目标".into(),
        "all" => "全体".into(),
        "all enemy" => "全体敌人".into(),
        "all enemy by near enemy pos" => "目标周围全体敌人".into(),
        "all enemy by my pos" => "自身周围全体敌人".into(),
        "enemy near" | "near enemy" => "近身敌人".into(),
        "enemy far" | "far enemy" => "远处敌人".into(),
        "enemy hp min" => "低血量敌人".into(),
        "enemy hp max" => "高血量敌人".into(),
        other => other.to_owned(),
    }
}

fn render_cond_tag(tag: &str, data: &[Atom], is_if: bool) -> String {
    let first_int = data.iter().find_map(Atom::int);
    let first_float = data.iter().find_map(Atom::float);
    let first_text = data.iter().find_map(Atom::text);
    let has_percent = data.iter().any(|a| a.text() == Some("%"));

    match tag {
        "cooltime" => first_int.map_or("内置冷却".into(), |n| {
            format!("内置冷却 {}", millis_text(n))
        }),
        "duration" => first_int.map_or("持续".into(), |n| format!("持续 {}", millis_text(n))),
        "probability" => first_float.map_or("几率".into(), |v| {
            format!("几率 {}%", format_clean_float(v))
        }),
        "then probability" => first_float.map_or("连锁几率".into(), |v| {
            format!("连锁几率 {}%", format_clean_float(v))
        }),
        "attack success" | "hit rate" => "攻击命中时".into(),
        "hit" => "被击时".into(),
        "casting" => "施放技能时".into(),
        "attack" => "攻击时".into(),
        "kill" => "击杀敌人时".into(),
        "dead" | "my death" => "自身死亡时".into(),
        "party death" => "队友死亡时".into(),
        "target death" => "目标死亡时".into(),
        "overkill" => "过量击杀时".into(),
        "revive" => "复活时".into(),
        "stand" => "站立时".into(),
        "active status" => {
            let st = first_text.map(status_name).unwrap_or_default();
            if let Some(lv) = first_int {
                format!("施加【{st}】Lv.{lv}")
            } else {
                format!("施加【{st}】")
            }
        }
        "target" => format!("对{}", first_text.map(target_name).unwrap_or_default()),
        "target type" => {
            let sp = match first_text.map(clean_tag_token).as_deref() {
                Some("human") => "人型",
                Some("undead") => "不死族",
                Some("spirit") => "精灵",
                Some("devil") => "恶魔",
                Some("dragon") => "龙族",
                Some("machine") => "机械",
                Some("insect") => "昆虫",
                Some("plant") => "植物",
                Some("beast") => "野兽",
                Some("hybrid") => "混种",
                _ => first_text.unwrap_or(""),
            };
            format!("目标是{sp}")
        }
        "my state" => match first_text.map(clean_tag_token).as_deref() {
            Some("dash") => "冲刺中".into(),
            Some("dash attack") => "冲刺攻击中".into(),
            Some("attack") => "攻击中".into(),
            Some("jump attack") => "跳跃攻击中".into(),
            Some("stand") => "站立中".into(),
            Some("down") => "倒地中".into(),
            _ => first_text.map(clean_tag_token).unwrap_or_default(),
        },
        "attack condition" => match first_text.map(clean_tag_token).as_deref() {
            Some("counter") => "反击时".into(),
            Some("critical") => "暴击时".into(),
            Some("back attack") => "背击时".into(),
            _ => first_text.map(clean_tag_token).unwrap_or_default(),
        },
        "target active status" => format!(
            "目标处于{}",
            first_text.map(status_name).unwrap_or_default()
        ),
        "my active status" => format!(
            "自身处于{}",
            first_text.map(status_name).unwrap_or_default()
        ),
        "attack type" => match first_text.map(clean_tag_token).as_deref() {
            Some("magical") => "魔法攻击命中时".into(),
            _ => "物理攻击命中时".into(),
        },
        "distance" => match first_text.map(clean_tag_token).as_deref() {
            Some("far") => "远距离命中时".into(),
            _ => "近距离命中时".into(),
        },
        "element" => format!(
            "{}属性攻击",
            first_text.map(element_label).unwrap_or_default()
        ),
        "elemental weapon" => format!(
            "武器附加{}属性",
            first_text.map(element_label).unwrap_or_default()
        ),
        "module" => {
            let names: Vec<String> = data
                .iter()
                .filter_map(Atom::text)
                .map(|w| match clean_tag_token(w).as_str() {
                    "dead tower" => "死亡之塔".into(),
                    "dungeon" => "地下城".into(),
                    "war room" => "势力战".into(),
                    "blood system" => "无尽的祭坛".into(),
                    "pvp" => "PVP".into(),
                    "village" => "城镇".into(),
                    "assault" => "突袭".into(),
                    "tower" => "塔".into(),
                    other => other.to_owned(),
                })
                .collect();
            if names.is_empty() {
                "地图限定".into()
            } else {
                format!("地图限定：{}", names.join(" · "))
            }
        }
        "attacker" => {
            let who = match first_text.map(clean_tag_token).as_deref() {
                Some("character") => "角色",
                Some("monster") => "怪物",
                Some("apc") => "APC",
                _ => first_text.unwrap_or(""),
            };
            format!("攻击者是{who}")
        }
        "time" => first_int.map_or("时段".into(), |n| {
            format!("进入战斗 {}内", millis_text(n))
        }),
        "skill" | "use skill" | "event use skill" => {
            let mut pairs = Vec::new();
            let mut i = 0;
            while i + 1 < data.len() {
                if let (Some(job), Some(id)) = (data[i].text(), data[i + 1].int()) {
                    let who = normalize_job_key(job).map(job_label).unwrap_or(job);
                    pairs.push(format!("{who}技能 #{id}"));
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if pairs.is_empty() {
                "使用技能时".into()
            } else {
                format!("使用 {}", pairs.join("、"))
            }
        }
        "buff" => {
            let b = first_text.map(buff_name).unwrap_or_default();
            if let Some(ms) = first_int {
                format!("获得{b}状态（{}）", millis_text(ms))
            } else {
                format!("获得{b}状态")
            }
        }
        "increase damage" => first_float.map_or("增伤".into(), |v| {
            format!(
                "增伤 {}{}",
                format_clean_float(v),
                if has_percent { "%" } else { "" }
            )
        }),
        "increase critical damage" => first_float.map_or("暴击伤害增加".into(), |v| {
            format!(
                "暴击伤害增加 {}{}",
                format_clean_float(v),
                if has_percent { "%" } else { "" }
            )
        }),
        "add absolute damage" => first_float.map_or("附加白字伤害".into(), |v| {
            if has_percent {
                format!("附加伤害（白字）{}%", format_signed_number(v))
            } else {
                format!("追加固定伤害 {}", format_signed_number(v))
            }
        }),
        "add absolute defense" => first_int.map_or("追加固定防御".into(), |n| {
            format!("追加 {n} 点固定防御")
        }),
        "restore" => {
            let key = match first_text.map(clean_tag_token).as_deref() {
                Some("mp") => "MP",
                _ => "HP",
            };
            let nums: Vec<f32> = data.iter().filter_map(Atom::float).collect();
            if nums.is_empty() {
                format!("恢复 {key}")
            } else {
                let amt = format!(
                    "{}{}",
                    format_clean_float(nums[0]),
                    if has_percent { "%" } else { "" }
                );
                if nums.len() > 1 && nums[1] > 0.0 {
                    format!("恢复 {key} {amt}（{}内）", millis_text(nums[1] as i32))
                } else {
                    format!("恢复 {key} {amt}")
                }
            }
        }
        "reduction" => {
            let scope = match first_text.map(clean_tag_token).as_deref() {
                Some("weapon") => "武器",
                Some("all") => "全部",
                Some("physical") => "物理",
                Some("magical") => "魔法",
                _ => first_text.unwrap_or(""),
            };
            first_float.map_or(format!("减伤（{scope}）"), |v| {
                format!("减伤（{scope}）{}", format_clean_float(v))
            })
        }
        "stat" => {
            if let Some(raw) = first_text {
                let cleaned = clean_tag_token(raw);
                let label = stat_label(&cleaned)
                    .map(str::to_owned)
                    .unwrap_or_else(|| cleaned.clone());
                let op = data.iter().skip(1).find_map(Atom::text).unwrap_or("+");
                if let Some(v) = first_float {
                    if op == "%" {
                        format!("属性：{label} {}%", format_signed_number(v))
                    } else {
                        let signed = if op == "-" { -v.abs() } else { v };
                        let dummy = [Atom {
                            value: Value::Float(signed),
                            span: 0..0,
                        }];
                        if let Some(formatted) = format_stat_entry(&cleaned, &label, &dummy) {
                            format!("属性：{formatted}")
                        } else {
                            format!("属性：{label} {}", format_signed_number(signed))
                        }
                    }
                } else {
                    format!("属性：{label}")
                }
            } else {
                "属性变化".into()
            }
        }
        "stat change" => {
            let key = first_text
                .map(|w| {
                    stat_label(w)
                        .map(str::to_owned)
                        .unwrap_or_else(|| clean_tag_token(w))
                })
                .unwrap_or_default();
            let cmp = if data.iter().any(|a| a.text() == Some("<")) {
                "低于"
            } else if data.iter().any(|a| a.text() == Some(">")) {
                "高于"
            } else {
                "变化"
            };
            let val = first_float
                .map(|v| {
                    format!(
                        "{}{}",
                        format_clean_float(v),
                        if has_percent { "%" } else { "" }
                    )
                })
                .unwrap_or_default();
            format!("{key} {cmp} {val}").trim().to_owned()
        }
        "aura active" => {
            let word = first_text.unwrap_or("");
            let label = stat_label(word)
                .map(str::to_owned)
                .unwrap_or_else(|| clean_tag_token(word));
            let nums: Vec<i32> = data.iter().filter_map(Atom::int).collect();
            let val = nums.first().map_or(String::new(), |n| {
                format!(" {}", format_signed_number(*n as f32))
            });
            let range = nums
                .get(1)
                .map_or(String::new(), |r| format!("（范围 {r}）"));
            format!("光环触发：{label}{val}{range}")
        }
        "passive object" => first_int.map_or("生成物件".into(), |n| format!("生成物件 #{n}")),
        "summon monster" | "summon apc" => {
            let kind_name = if tag == "summon monster" {
                "怪物"
            } else {
                "APC"
            };
            let ints: Vec<i32> = data.iter().filter_map(Atom::int).collect();
            match ints.as_slice() {
                [] => format!("召唤{kind_name}"),
                [id] => format!("召唤{kind_name} #{id}"),
                [id, lv] if *lv > 0 => format!("召唤{kind_name} #{id}（Lv.{lv}）"),
                [id, lv, cnt, ..] => {
                    let mut out = format!("召唤{kind_name} #{id}");
                    if *lv > 0 {
                        out.push_str(&format!("（Lv.{lv}）"));
                    }
                    if *cnt > 1 {
                        out.push_str(&format!(" ×{cnt}"));
                    }
                    out
                }
                [id, ..] => format!("召唤{kind_name} #{id}"),
            }
        }
        "skill levelup" => {
            let mut out = Vec::new();
            parse_skill_levelup_atoms(data, &mut out);
            if let Some(SkillEffect::LevelUp {
                job,
                skill_id,
                delta,
            }) = out.first()
            {
                format!(
                    "{}技能 #{skill_id} Lv {}",
                    job_label(job),
                    format_signed_number(*delta as f32)
                )
            } else {
                "技能强化".into()
            }
        }
        "check damage" => first_int.map_or("伤害限制".into(), |n| {
            let has_non_pct_op = data
                .iter()
                .filter_map(Atom::text)
                .any(|t| matches!(t.trim(), "+" | "-"));
            if has_percent || !has_non_pct_op {
                format!("伤害限制 {n}%")
            } else {
                format!("伤害限制 {n}")
            }
        }),
        "reduce duration" => first_int.map_or("持续缩短".into(), |n| format!("持续缩短 {n}%")),
        "reduce probability" => {
            first_int.map_or("几率降低".into(), |n| format!("几率降低 {n}%"))
        }
        "reduce duration at pvp module" => {
            first_int.map_or("PVP 持续缩短".into(), |n| format!("PVP 持续缩短 {n}%"))
        }
        "reduce probability at pvp module" => {
            first_int.map_or("PVP 几率降低".into(), |n| format!("PVP 几率降低 {n}%"))
        }
        "reduce duration to human armor at pvp module" => first_int
            .map_or("PVP 对人型持续缩短".into(), |n| {
                format!("PVP 对人型持续缩短 {n}%")
            }),
        "reduce probability to human armor at pvp module" => first_int
            .map_or("PVP 对人型几率降低".into(), |n| {
                format!("PVP 对人型几率降低 {n}%")
            }),
        "event attack success" => "攻击命中事件".into(),
        "disable pvp" => "决斗场不生效".into(),
        "stat by condition" | "unique stat by condition" => {
            let prefix = if tag.starts_with("unique") {
                "唯一条件属性"
            } else {
                "条件属性"
            };
            if let Some(raw) = first_text {
                let label = stat_label(raw)
                    .map(str::to_owned)
                    .unwrap_or_else(|| clean_tag_token(raw));
                if let Some(v) = first_float {
                    format!(
                        "{prefix}：{label} {}{}",
                        format_signed_number(v),
                        if has_percent { "%" } else { "" }
                    )
                } else {
                    format!("{prefix}：{label}")
                }
            } else {
                prefix.into()
            }
        }
        "unique increase damage" => first_float.map_or("黄字增伤".into(), |v| {
            format!(
                "黄字增伤 {}{}",
                format_clean_float(v),
                if has_percent { "%" } else { "" }
            )
        }),
        "unique increase critical damage" => {
            first_float.map_or("暴击伤害增加（取最高）".into(), |v| {
                format!(
                    "暴击伤害增加（取最高） {}{}",
                    format_clean_float(v),
                    if has_percent { "%" } else { "" }
                )
            })
        }
        "equipment duration" => first_int.map_or("穿戴时长".into(), |n| {
            format!("穿戴达到 {}", millis_text(n))
        }),
        "equipment upgrade" => {
            first_int.map_or("强化等级条件".into(), |n| format!("强化等级 +{n}"))
        }
        "start cooltime" => first_int.map_or("进图初始冷却".into(), |n| {
            format!("进图初始冷却 {}", millis_text(n))
        }),
        "cooltime group" => first_int.map_or("共享冷却组".into(), |n| format!("冷却组 #{n}")),
        "party count" => first_int.map_or("队伍人数条件".into(), |n| format!("队伍人数 {n}")),
        "target grade" => first_text
            .map(|w| format!("目标品阶：{}", clean_tag_token(w)))
            .unwrap_or_else(|| "目标品阶".into()),
        "change status" => first_text
            .map(|w| format!("状态变化：{}", status_name(w)))
            .unwrap_or_else(|| "状态变化".into()),
        "set my state" => first_text
            .map(|w| format!("自身进入状态：{}", clean_tag_token(w)))
            .unwrap_or_else(|| "设定自身状态".into()),
        "apply status in range" => first_text
            .map(|w| format!("范围施加【{}】", status_name(w)))
            .unwrap_or_else(|| "范围施加异常状态".into()),
        "my appendage" => "自身存在附加效果".into(),
        "not my appendage" => "自身无该附加效果".into(),
        "appendage control" => "附加效果控制".into(),
        "dungeon check" => "地下城条件检查".into(),
        "speech on" => "触发台词".into(),
        "indexes" => {
            let ids: Vec<String> = data
                .iter()
                .filter_map(Atom::int)
                .take(4)
                .map(|n| format!("#{n}"))
                .collect();
            if ids.is_empty() {
                "限定目标编号".into()
            } else {
                format!("限定目标 {}", ids.join("、"))
            }
        }
        "skill data up" => {
            let mut effects = Vec::new();
            parse_skill_data_up_atoms(data, &mut effects);
            if let Some(SkillEffect::DataUp {
                job,
                skill_id,
                detail,
            }) = effects.first()
            {
                format!("{}技能 #{skill_id} 数据强化 {detail}", job_label(job))
            } else {
                "技能数据强化".into()
            }
        }
        "weakness" => "施加弱点".into(),
        "thorn" => "反伤".into(),
        "knockback" => "击退".into(),
        "disenchant" => "驱散".into(),
        "consume item" => first_int.map_or("消耗道具".into(), |n| format!("消耗道具 #{n}")),
        "appendage" => "附带效果".into(),
        _ => {
            let _ = is_if;
            let vals: Vec<String> = data
                .iter()
                .take(4)
                .map(|a| clean_tag_token(&a.label()))
                .filter(|s| !s.is_empty())
                .collect();
            if vals.is_empty() {
                tag.to_owned()
            } else {
                format!("{tag}: {}", vals.join(" "))
            }
        }
    }
}

// =========================================================================
// Auras ([item aura] / [aura])
// =========================================================================

fn extract_auras(script: &Script, fields: &[&Section]) -> Vec<String> {
    let mut out = Vec::new();
    for sec in fields {
        if sec.name == "item aura" || sec.name == "aura" {
            let data = script.data(sec);
            if let Some(line) = render_aura_atoms(data) {
                out.push(line);
            }
        }
    }
    out
}

pub(super) fn render_aura_atoms(data: &[Atom]) -> Option<String> {
    let word = data.iter().find_map(Atom::text)?;
    let lower = clean_tag_token(word);
    let label = if lower.ends_with(" element") {
        format!("{}属性攻击", element_label(&lower))
    } else {
        stat_label(&lower)
            .map(str::to_owned)
            .unwrap_or_else(|| lower.clone())
    };
    let nums: Vec<i32> = data.iter().filter_map(Atom::int).collect();
    let op = data.iter().skip(1).find_map(Atom::text).unwrap_or("+");
    let val = nums.first().map_or(String::new(), |&n| {
        if op == "-" {
            format!(" -{}", n.unsigned_abs())
        } else {
            format!(" {}", format_signed_number(n as f32))
        }
    });
    let range = nums
        .get(1)
        .map_or(String::new(), |r| format!("（范围 {r}）"));
    Some(format!("光环：{label}{val}{range}"))
}

// =========================================================================
// Enchant & Emblem Sockets
// =========================================================================

fn socket_label(raw: &str) -> Option<String> {
    let cleaned = clean_tag_token(raw);
    let letter = cleaned
        .strip_suffix(" socket")
        .map(str::trim)
        .unwrap_or(&cleaned);
    let text = match letter {
        "a" => "红色孔 (A)",
        "b" => "黄色孔 (B)",
        "c" => "绿色孔 (C)",
        "d" => "蓝色孔 (D)",
        "s" => "白金孔 (S)",
        "m" => "彩色孔 (M)",
        other if other.len() == 1 && other.bytes().all(|b| b.is_ascii_alphabetic()) => {
            return Some(format!("{} 孔", other.to_ascii_uppercase()));
        }
        _ => return None,
    };
    Some(text.to_owned())
}

fn extract_enchant(script: &Script) -> (Vec<EnchantEntry>, Vec<String>) {
    let mut entries = Vec::new();
    let mut sockets = Vec::new();
    for tag in ["avatar emblem target type", "avatar jewel target type"] {
        for sec in script.all(tag) {
            for atom in script.data(sec) {
                if let Some(raw) = atom.text()
                    && let Some(label) = socket_label(raw)
                    && !sockets.contains(&label)
                {
                    sockets.push(label);
                }
            }
        }
    }
    for sec in script.all("enchant") {
        let Some(end) = sec.close else {
            // Unclosed [enchant] at EOF (older monster cards)
            let start = script.sections.partition_point(|s| s.tag <= sec.tag);
            for child in &script.sections[start..] {
                if matches!(
                    child.name.as_str(),
                    "avatar emblem target type" | "avatar jewel target type"
                ) {
                    break;
                }
                append_enchant_child(script, child, &mut entries);
            }
            continue;
        };
        let mut skip_until = 0;
        let mut cond_done = false;
        for child in script.children(sec) {
            if child.tag < skip_until {
                continue;
            }
            if child.name == "if" {
                if !cond_done {
                    cond_done = true;
                    for cond in extract_conditionals(script, Some((sec.tag, end))) {
                        entries.push(EnchantEntry::Stat(cond));
                    }
                }
                if let Some(c_end) = child.close {
                    skip_until = c_end;
                }
                continue;
            }
            if child.name == "then" {
                if let Some(c_end) = child.close {
                    skip_until = c_end;
                }
                continue;
            }
            append_enchant_child(script, child, &mut entries);
            if let Some(c_end) = child.close {
                skip_until = c_end;
            }
        }
    }
    // Higher-version upgradable monster cards (Season 4 Act 3+):
    // `[enchant table]` -> one or more `[enchant index]` levels, each with optional `[pvp]`.
    for table in script.all("enchant table") {
        let mut levels: Vec<(i32, Vec<EnchantEntry>, Vec<EnchantEntry>)> = Vec::new();
        for idx_sec in script.children(table) {
            if idx_sec.name != "enchant index" {
                continue;
            }
            let level = script
                .data(idx_sec)
                .first()
                .and_then(Atom::int)
                .unwrap_or(levels.len() as i32);
            let mut pve = Vec::new();
            let mut pvp = Vec::new();
            let mut skip_until = 0;
            let mut cond_done = false;
            for child in script.children(idx_sec) {
                if child.tag < skip_until {
                    continue;
                }
                if child.name == "pvp" {
                    let mut pvp_skip = 0;
                    let mut pvp_cond_done = false;
                    for p in script.children(child) {
                        if p.tag < pvp_skip {
                            continue;
                        }
                        if p.name == "if" {
                            if !pvp_cond_done && let Some(p_end) = child.close {
                                pvp_cond_done = true;
                                for cond in extract_conditionals(script, Some((child.tag, p_end))) {
                                    pvp.push(EnchantEntry::Stat(cond));
                                }
                            }
                            if let Some(c_end) = p.close {
                                pvp_skip = c_end;
                            }
                            continue;
                        }
                        if p.name == "then" {
                            if let Some(c_end) = p.close {
                                pvp_skip = c_end;
                            }
                            continue;
                        }
                        append_enchant_child(script, p, &mut pvp);
                        if let Some(c_end) = p.close {
                            pvp_skip = c_end;
                        }
                    }
                    if let Some(end) = child.close {
                        skip_until = end;
                    }
                    continue;
                }
                if child.name == "if" {
                    if !cond_done && let Some(end) = idx_sec.close {
                        cond_done = true;
                        for cond in extract_conditionals(script, Some((idx_sec.tag, end))) {
                            pve.push(EnchantEntry::Stat(cond));
                        }
                    }
                    if let Some(c_end) = child.close {
                        skip_until = c_end;
                    }
                    continue;
                }
                if child.name == "then" {
                    if let Some(c_end) = child.close {
                        skip_until = c_end;
                    }
                    continue;
                }
                append_enchant_child(script, child, &mut pve);
                if let Some(c_end) = child.close {
                    skip_until = c_end;
                }
            }
            if !pve.is_empty() || !pvp.is_empty() {
                levels.push((level, pve, pvp));
            }
        }
        let multi = levels.len() > 1;
        for (level, pve, pvp) in levels {
            let pve_plain: Vec<String> = pve.iter().map(EnchantEntry::plain_text).collect();
            let pvp_plain: Vec<String> = pvp.iter().map(EnchantEntry::plain_text).collect();
            let pvp_diff = if !pvp_plain.is_empty() && pvp_plain != pve_plain {
                pvp_plain
            } else {
                Vec::new()
            };
            if multi {
                entries.push(EnchantEntry::UpgradeGroup {
                    level,
                    entries: pve,
                    pvp_diff,
                });
            } else {
                entries.extend(pve);
                if !pvp_diff.is_empty() {
                    entries.push(EnchantEntry::Stat(format!(
                        "决斗场：{}",
                        pvp_diff.join("，")
                    )));
                }
            }
        }
    }
    (entries, sockets)
}

fn append_enchant_child(script: &Script, child: &Section, out: &mut Vec<EnchantEntry>) {
    let data = script.data(child);
    match child.name.as_str() {
        "elemental property" => {
            for atom in data {
                if let Some(raw) = atom.text() {
                    out.push(EnchantEntry::Stat(format!(
                        "{}属性攻击",
                        element_label(raw)
                    )));
                }
            }
        }
        "skill levelup" => {
            let mut effects = Vec::new();
            parse_skill_levelup_atoms(data, &mut effects);
            for eff in effects {
                if let SkillEffect::LevelUp {
                    job,
                    skill_id,
                    delta,
                } = eff
                {
                    out.push(EnchantEntry::SkillLevel {
                        job,
                        skill_id,
                        delta,
                    });
                }
            }
        }
        "skill data up" => {
            let mut effects = Vec::new();
            parse_skill_data_up_atoms(data, &mut effects);
            for eff in effects {
                if let SkillEffect::DataUp {
                    job,
                    skill_id,
                    detail,
                } = eff
                {
                    out.push(EnchantEntry::SkillDataUp {
                        job,
                        skill_id,
                        detail,
                    });
                }
            }
        }
        other => {
            if let Some(label) = stat_label(other) {
                if let Some(formatted) = format_stat_entry(other, label, data) {
                    out.push(EnchantEntry::Stat(formatted));
                } else {
                    out.push(EnchantEntry::Stat(label.to_owned()));
                }
            } else {
                let rendered = render_cond_tag(other, data, false);
                if !rendered.is_empty() {
                    out.push(EnchantEntry::Stat(rendered));
                }
            }
        }
    }
}

// =========================================================================
// Avatar Options & Sockets
// =========================================================================

fn avatar_stat_name(key: &str) -> Option<(&'static str, &'static str)> {
    match key.to_ascii_uppercase().as_str() {
        "PHYSICAL_ATTACK" | "힘" => Some(("力量", "")),
        "PHYSICAL_DEFENSE" | "체력" => Some(("体力", "")),
        "MAGICAL_ATTACK" | "지능" => Some(("智力", "")),
        "MAGICAL_DEFENSE" | "정신력" => Some(("精神", "")),
        "HP_REGENRATE" | "HP 회복" | "HP 회복율" => Some(("每分钟恢复 HP", "")),
        "MP_REGENRATE" | "MP 회복" | "MP 회복율" => Some(("每分钟恢复 MP", "")),
        "MP 회복율 증가" => Some(("MP 恢复速度", "%")),
        "CAST_SPEED" | "캐스트 속도" | "캐스팅 속도" => Some(("施放速度", "tenth_pct")),
        "ATTACK_SPEED" | "공격 속도" => Some(("攻击速度", "tenth_pct")),
        "MOVE_SPEED" | "이동 속도" => Some(("移动速度", "tenth_pct")),
        "EQUIPMENT_PHYSICAL_ATTACK" | "물리 공격력" => Some(("物理攻击力", "")),
        "EQUIPMENT_MAGICAL_ATTACK" | "마법 공격력" => Some(("魔法攻击力", "")),
        "EQUIPMENT_PHYSICAL_DEFENSE" | "물리 방어력" => Some(("物理防御力", "")),
        "EQUIPMENT_MAGICAL_DEFENSE" | "마법 방어력" => Some(("魔法防御力", "")),
        "SEPARATE_ATTACK" => Some(("独立攻击力", "")),
        "ACTIVESTATUS_TOLERANCE_ALL" | "모든 상태이상 저항" => {
            Some(("所有异常状态抗性", ""))
        }
        "HIT_RECOVERY" | "경직도" | "히트리커버리" => Some(("硬直", "")),
        "HP MAX" | "HP_MAX" | "최대 HP" => Some(("HP MAX", "")),
        "MP MAX" | "MP_MAX" | "최대 MP" => Some(("MP MAX", "")),
        "STUCK ON ATTACK" | "공격시 스턱율" => Some(("攻击未命中率", "%")),
        "ELEMENT_TOLERANCE_FIRE" | "화속성 저항" => Some(("火属性抗性", "")),
        "ELEMENT_TOLERANCE_WATER" | "수속성 저항" => Some(("冰属性抗性", "")),
        "ELEMENT_TOLERANCE_DARK" | "암속성 저항" => Some(("暗属性抗性", "")),
        "ELEMENT_TOLERANCE_LIGHT" | "명속성 저항" => Some(("光属性抗性", "")),
        "ELEMENT_TOLERANCE_ALL" | "모든 속성 저항" => Some(("所有属性抗性", "")),
        "ALL_ELEMENTAL_ATTACK" => Some(("所有属性强化", "")),
        "FIRE_ATTACK" => Some(("火属性强化", "")),
        "WATER_ATTACK" => Some(("冰属性强化", "")),
        "LIGHT_ATTACK" => Some(("光属性强化", "")),
        "DARK_ATTACK" => Some(("暗属性强化", "")),
        "슬로우 저항" => Some(("减速抗性", "")),
        "프리즈 저항" => Some(("冰冻抗性", "")),
        "포이즌 저항" => Some(("中毒抗性", "")),
        "스턴 저항" => Some(("眩晕抗性", "")),
        "커스 저항" => Some(("诅咒抗性", "")),
        "블라인드 저항" => Some(("失明抗性", "")),
        "라이트닝 저항" => Some(("感电抗性", "")),
        "스톤 저항" => Some(("石化抗性", "")),
        "슬립 저항" => Some(("睡眠抗性", "")),
        "디엘리먼트 저항" => Some(("除魔抗性", "")),
        "데들리스트라이크 저항" => Some(("即死抗性", "")),
        "블리딩 저항" => Some(("出血抗性", "")),
        "피어스 저항" => Some(("穿刺抗性", "")),
        "컨퓨즈" => Some(("混乱抗性", "")),
        "홀드 저항" => Some(("束缚抗性", "")),
        "ACTIVESTATUS_TOLERANCE_STUCK" | "피격시 스턱율" => Some(("回避率", "tenth_pct")),
        "INVENTORY_MAX_WEIGHT" | "최대 무게" => Some(("负重上限", "kg")),
        "JUMP_POWER" | "점프력" => Some(("跳跃力", "")),
        "PHYSICAL ABSOLUTE DEFENSE" => Some(("物理伤害减免", "%")),
        "MAGICAL ABSOLUTE DEFENSE" => Some(("魔法伤害减免", "%")),
        "PHYSICAL_CRITICAL_HIT" => Some(("物理暴击", "%")),
        "MAGICAL_CRITICAL_HIT" => Some(("魔法暴击", "%")),
        "크리티컬확율" => Some(("暴击率", "%")),
        _ => None,
    }
}

fn extract_avatar_options(script: &Script) -> (Vec<AvatarOption>, Vec<String>) {
    let mut options = Vec::new();
    let mut sockets = Vec::new();
    for sec in script.all("avatar type select") {
        for atom in script.data(sec) {
            if let Some(raw) = atom.text()
                && let Some(label) = socket_label(raw)
            {
                sockets.push(label);
            }
        }
    }
    for sec in script.all("avatar select ability") {
        let data = script.data(sec);
        let mut i = 0;
        while i < data.len() {
            // Skip optional option-index integer (present in S2A5/S4/S4A3, absent in 2006)
            if data[i].int().is_some() && data.get(i + 1).and_then(Atom::text).is_some() {
                i += 1;
            }
            let Some(raw_tag) = data.get(i).and_then(Atom::text) else {
                i += 1;
                continue;
            };
            let tag = clean_tag_token(raw_tag);
            if matches!(tag.as_str(), "skill_level" | "skill level" | "스킬레벨") {
                if let (Some(job), Some(skill_id), Some(delta)) = (
                    data.get(i + 1).and_then(Atom::text),
                    data.get(i + 2).and_then(Atom::int),
                    data.get(i + 3).and_then(Atom::int),
                ) {
                    options.push(AvatarOption::SkillLevel {
                        job: normalize_job_key(job)
                            .map(str::to_owned)
                            .unwrap_or_else(|| clean_tag_token(job)),
                        skill_id,
                        delta,
                    });
                    i += 4;
                    continue;
                }
            } else if let (Some(op), Some(val)) = (
                data.get(i + 1).and_then(Atom::text),
                data.get(i + 2).and_then(Atom::float),
            ) {
                let text = if let Some((label, unit_mode)) = avatar_stat_name(&tag) {
                    if op == "%" {
                        format!("{label} {}%", format_signed_number(val))
                    } else if op == "*" {
                        format!("{label} ×{}", format_clean_float(val))
                    } else {
                        match unit_mode {
                            "tenth_pct" => format!("{label} {}%", format_signed_number(val / 10.0)),
                            "kg" => format!("{label} {} kg", format_signed_number(val / 1000.0)),
                            "%" => format!("{label} {}%", format_signed_number(val)),
                            _ => format!("{label} {}", format_signed_number(val)),
                        }
                    }
                } else {
                    format!("{tag} {op} {}", format_clean_float(val))
                };
                options.push(AvatarOption::Stat(text));
                i += 3;
                continue;
            }
            i += 1;
        }
    }
    (options, sockets)
}

// =========================================================================
// Consumable Use Effects
// =========================================================================

fn extract_use_effects(script: &Script) -> Vec<UseEffect> {
    let mut out = Vec::new();
    let push_text = |out: &mut Vec<UseEffect>, text: String| {
        out.push(UseEffect {
            text,
            link: None,
            count: None,
        });
    };

    for (tag, what) in [("hp recovery", "HP"), ("mp recovery", "MP")] {
        for sec in script.all(tag) {
            let d = script.data(sec);
            let mode = d.first().and_then(Atom::text).unwrap_or("+");
            let Some(val) = d.get(1).and_then(Atom::float) else {
                continue;
            };
            let dur = d.get(2).and_then(Atom::int).unwrap_or(0);
            let target = d.get(3).and_then(Atom::text).unwrap_or("myself");
            let mut notes = Vec::new();
            if dur > 1000 {
                notes.push(format!("{}内", millis_text(dur)));
            }
            if clean_tag_token(target) == "party" {
                notes.push("全队".into());
            }
            let note = if notes.is_empty() {
                String::new()
            } else {
                format!("（{}）", notes.join("，"))
            };
            let line = if mode.trim() == "%" {
                format!("使用时恢复 {what} {}%{note}", format_clean_float(val))
            } else {
                format!("使用时恢复 {what} {}{note}", format_signed_number(val))
            };
            push_text(&mut out, line);
        }
    }

    let mut has_stat_or_exp = false;
    for sec in script.all("stat change") {
        // Ignore [stat change] nested inside [if]/[then]
        if script.parent(sec).is_some() {
            continue;
        }
        let d = script.data(sec);
        let mut i = 0;
        while i + 2 < d.len() {
            if let (Some(op), Some(val), Some(word)) =
                (d[i].text(), d[i + 1].float(), d[i + 2].text())
            {
                let label = stat_label(word)
                    .map(str::to_owned)
                    .unwrap_or_else(|| clean_tag_token(word));
                let val_text = if op.trim() == "-" {
                    format!("-{}", format_clean_float(val.abs()))
                } else {
                    format_signed_number(val)
                };
                push_text(&mut out, format!("{label} {val_text}"));
                has_stat_or_exp = true;
                i += 3;
            } else {
                i += 1;
            }
        }
    }

    for sec in script.all("exp bonus rate") {
        if let Some(rate) = script.data(sec).first().and_then(Atom::float) {
            let pct = if rate >= 100.0 { rate } else { rate * 100.0 };
            push_text(&mut out, format!("经验获取 +{}%", format_clean_float(pct)));
            has_stat_or_exp = true;
        }
    }

    if has_stat_or_exp && let Some(sec) = script.first("stat change duration") {
        let d = script.data(sec);
        if let Some(ms) = d.first().and_then(Atom::int) {
            let target = d.get(1).and_then(Atom::text).unwrap_or("myself");
            let suffix = if clean_tag_token(target) == "party" {
                "（全队）"
            } else {
                ""
            };
            push_text(
                &mut out,
                format!("以上效果持续 {}{suffix}", millis_text(ms)),
            );
        }
    }

    for tag in ["active status recovery", "except status recovery"] {
        for sec in script.all(tag) {
            let d = script.data(sec);
            let Some(st) = d.first().and_then(Atom::text) else {
                continue;
            };
            let lv = d.get(1).and_then(Atom::int).unwrap_or(-1);
            let target = d.get(2).and_then(Atom::text).unwrap_or("myself");
            let mut notes = Vec::new();
            if lv >= 0 {
                notes.push(format!("Lv.{lv}"));
            }
            if clean_tag_token(target) == "party" {
                notes.push("全队".into());
            }
            let note = if notes.is_empty() {
                String::new()
            } else {
                format!("（{}）", notes.join("，"))
            };
            push_text(&mut out, format!("使用时解除：{}{note}", status_name(st)));
        }
    }

    for sec in script.all("buff") {
        if script.parent(sec).is_some() {
            continue;
        }
        let d = script.data(sec);
        if let (Some(b), Some(ms)) = (d.first().and_then(Atom::text), d.get(1).and_then(Atom::int))
        {
            let target = d.get(2).and_then(Atom::text).unwrap_or("myself");
            let suffix = if clean_tag_token(target) == "party" {
                "，全队"
            } else {
                ""
            };
            push_text(
                &mut out,
                format!("获得{}状态（{}{suffix}）", buff_name(b), millis_text(ms)),
            );
        }
    }

    for sec in script.all("my status") {
        let d = script.data(sec);
        if let (Some(st), Some(rate), Some(ms)) = (
            d.first().and_then(Atom::text),
            d.get(1).and_then(Atom::float),
            d.get(2).and_then(Atom::int),
        ) {
            push_text(
                &mut out,
                format!(
                    "副作用：{}% 几率自身陷入{}（{}）",
                    format_clean_float(rate),
                    status_name(st),
                    millis_text(ms)
                ),
            );
        }
    }

    for sec in script.all("consume item") {
        if script.parent(sec).is_some() {
            continue;
        }
        for pair in script.data(sec).as_chunks::<2>().0 {
            if let (Some(id), Some(count)) = (pair[0].int(), pair[1].int())
                && id > 0
            {
                out.push(UseEffect {
                    text: "使用时消耗".into(),
                    link: Some(UseEffectLink::Item(id)),
                    count: Some(count),
                });
            }
        }
    }

    for (tag, is_monster) in [("monster summons", true), ("summon apc", false)] {
        for sec in script.all(tag) {
            let d = script.data(sec);
            if let (Some(id), Some(lv_min), Some(lv_max), Some(ms), Some(count)) = (
                d.first().and_then(Atom::int),
                d.get(1).and_then(Atom::int),
                d.get(2).and_then(Atom::int),
                d.get(3).and_then(Atom::int),
                d.get(4).and_then(Atom::int),
            ) {
                let lv = if lv_min == lv_max {
                    format!("Lv.{lv_min}")
                } else {
                    format!("Lv.{lv_min}~{lv_max}")
                };
                out.push(UseEffect {
                    text: format!("召唤（{lv}，{}）", millis_text(ms)),
                    link: Some(if is_monster {
                        UseEffectLink::Monster(id)
                    } else {
                        UseEffectLink::Apc(id)
                    }),
                    count: (count > 1).then_some(count),
                });
            }
        }
    }

    out
}

// =========================================================================
// Monster Cards, Recipes, Emancipate, Packages & Prize Pools
// =========================================================================

fn extract_monster_card(script: &Script, kind: ItemKind) -> Option<MonsterCard> {
    if kind != ItemKind::Card && !has_card_string_data(script) {
        return None;
    }
    let strings: Vec<&str> = script
        .field("string data")
        .iter()
        .filter_map(Atom::text)
        .collect();
    let ints: Vec<i32> = script
        .field("int data")
        .iter()
        .filter_map(Atom::int)
        .collect();
    let frame = ints.first().copied().unwrap_or(0).max(0) as usize;
    let monster_id = ints.get(1).copied().filter(|&id| id > 0);
    let image = strings
        .first()
        .filter(|s| s.to_ascii_lowercase().ends_with(".img"))
        .map(|path| Icon {
            path: (*path).to_owned(),
            frame,
        });
    let slots: Vec<String> = strings
        .iter()
        .skip(usize::from(image.is_some()))
        .map(|s| {
            let part = detect_part("", s);
            if !part.is_empty() {
                part_label(part).to_owned()
            } else {
                clean_tag_token(s)
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    if image.is_none() && monster_id.is_none() && slots.is_empty() {
        return None;
    }
    Some(MonsterCard {
        image,
        monster_id,
        slots,
    })
}

fn craft_skill_label(raw: &str) -> String {
    match clean_tag_token(raw).as_str() {
        "weaving" => "纺织".into(),
        "craftmanship" | "craftsmanship" => "工艺".into(),
        "machinary" | "machinery" => "机械".into(),
        "chemistry" => "化学".into(),
        "enchant" => "附魔".into(),
        "alchemist" => "炼金".into(),
        "doll" | "animator" => "控偶".into(),
        other => other.to_owned(),
    }
}

pub(super) fn extract_recipe(script: &Script, kind: ItemKind) -> Option<Recipe> {
    let is_recipe = kind == ItemKind::Recipe
        || script.string("stackable type").is_some_and(|s| {
            matches!(
                clean_tag_token(s).as_str(),
                "recipe" | "dungeon and life recipe" | "레서피" | "레시피"
            )
        });
    if !is_recipe {
        return None;
    }
    let craft_skill = script
        .field("string data")
        .first()
        .and_then(Atom::text)
        .map(craft_skill_label)
        .filter(|s| !s.is_empty());
    let creation_rate = script
        .field("creation rate")
        .first()
        .and_then(Atom::int)
        .filter(|&r| r > 0);

    let mut bead_materials = Vec::new();
    for sec in script.all("bead item") {
        for pair in script.data(sec).as_chunks::<2>().0 {
            if let (Some(id), Some(qty)) = (pair[0].int(), pair[1].int())
                && id > 0
                && qty > 0
            {
                bead_materials.push((id, qty));
            }
        }
    }

    // Higher-version format (Season 4 V16–V23+): explicit `[input item]` and `[output item]` blocks.
    let input_atoms = script.field("input item");
    let output_atoms = script.field("output item");
    if !input_atoms.is_empty() || !output_atoms.is_empty() {
        let mut gold = 0;
        let mut materials = Vec::new();
        for pair in input_atoms.as_chunks::<2>().0 {
            if let (Some(id), Some(qty)) = (pair[0].int(), pair[1].int()) {
                if id == 0 && qty > 0 {
                    gold += qty;
                } else if id > 0 && qty > 0 {
                    materials.push((id, qty));
                }
            }
        }
        let mut products = Vec::new();
        for pair in output_atoms.as_chunks::<2>().0 {
            if let (Some(id), Some(qty)) = (pair[0].int(), pair[1].int())
                && id > 0
                && qty > 0
            {
                products.push((id, qty));
            }
        }
        if !materials.is_empty() || !products.is_empty() || gold > 0 {
            return Some(Recipe {
                craft_skill,
                creation_rate,
                gold,
                materials,
                bead_materials,
                products,
            });
        }
    }

    let ints: Vec<i32> = script
        .field("int data")
        .iter()
        .filter_map(Atom::int)
        .collect();
    if ints.len() < 3 {
        return None;
    }
    let mat_count = usize::try_from(ints[0]).ok()?;
    let mat_end = 1usize.checked_add(mat_count.checked_mul(2)?)?;
    if mat_end > ints.len() {
        return None;
    }
    let mut gold = 0;
    let mut materials = Vec::with_capacity(mat_count);
    for pair in ints[1..mat_end].as_chunks::<2>().0 {
        if pair[0] == 0 {
            gold += pair[1];
        } else if pair[0] > 0 && pair[1] > 0 {
            materials.push((pair[0], pair[1]));
        }
    }
    let rest = &ints[mat_end..];
    let mut products = Vec::new();
    // Format A (early 2006–2008 / S2 / S4): prod_count, (prod_id, qty)*, [optional trailing byproduct/flags]
    if let Some(&pcount_i32) = rest.first()
        && let Ok(pcount) = usize::try_from(pcount_i32)
        && pcount > 0
        && pcount <= 32
        && pcount * 2 < rest.len()
        && rest[1] > 0
        && rest[2] > 0
    {
        for pair in rest[1..1 + pcount * 2].as_chunks::<2>().0 {
            if pair[0] > 0 && pair[1] > 0 {
                products.push((pair[0], pair[1]));
            }
        }
    } else if rest.len() == 2 && rest[0] > 0 && rest[1] > 0 {
        // Format B (classic): prod_id, prod_qty directly without leading count
        products.push((rest[0], rest[1]));
    }
    if materials.is_empty() && products.is_empty() && gold == 0 {
        return None;
    }
    Some(Recipe {
        craft_skill,
        creation_rate,
        gold,
        materials,
        bead_materials,
        products,
    })
}

fn extract_emancipate(script: &Script) -> Option<Emancipate> {
    let sec = script.first("emancipate")?;
    let explain = script
        .string("emancipate explain")
        .map(clean_display_text)
        .filter(|s| !s.is_empty());
    let mut inputs = Vec::new();
    let mut outputs = Vec::new();
    for child in script.children(sec) {
        let data = script.data(child);
        if child.name == "input" {
            for pair in data.as_chunks::<2>().0 {
                if let (Some(id), Some(cnt)) = (pair[0].int(), pair[1].int())
                    && id > 0
                {
                    inputs.push((id, cnt));
                }
            }
        } else if child.name == "output" {
            for pair in data.as_chunks::<2>().0 {
                if let (Some(id), Some(cnt)) = (pair[0].int(), pair[1].int())
                    && id > 0
                {
                    outputs.push((id, cnt));
                }
            }
        }
    }
    if explain.is_none() && inputs.is_empty() && outputs.is_empty() {
        return None;
    }
    Some(Emancipate {
        explain,
        inputs,
        outputs,
    })
}

pub(super) fn extract_prize_pool(script: &Script) -> Option<PrizePool> {
    if let Some(pool) = legacy_prize_pool(script) {
        return Some(pool);
    }
    booster_info_prize_pool(script)
}

fn legacy_prize_pool(script: &Script) -> Option<PrizePool> {
    let kind = clean_tag_token(script.string("stackable type").unwrap_or_default());
    let (fallback_prefix, stride) = match kind.as_str() {
        "legacy" | "apc legacy" | "뽑기" | "항아리" | "유물" => (1, 2),
        "upgradable legacy"
        | "stackable legacy"
        | "multi upgradable legacy"
        | "multi upgradable legacy bonus cera"
        | "random upgradable legacy"
        | "random goblin upgradable legacy"
        | "random ss upgradable legacy"
        | "lucky bag lottery"
        | "avatar pottery" => (2, 3),
        _ => return None,
    };
    let data = script
        .field("int data")
        .iter()
        .map(Atom::int)
        .collect::<Option<Vec<_>>>()?;
    let prefix = if data.len() % stride == 0 {
        0
    } else {
        fallback_prefix
    };
    let head = data.get(..prefix)?;
    let rows = data.get(prefix..)?.chunks_exact(stride);
    if !rows.remainder().is_empty()
        || head.first().is_some_and(|&n| n < 0)
        || head.get(1).is_some_and(|&n| n <= 0)
        || data.is_empty()
    {
        return None;
    }
    let prizes = rows
        .map(|row| {
            let count = row.get(2).copied().unwrap_or(1);
            (row[0] >= 0 && row[1] >= 0 && count > 0).then_some((row[0], row[1], count))
        })
        .collect::<Option<Vec<_>>>()?;
    let fallback = head
        .first()
        .copied()
        .filter(|&id| id > 0)
        .map(|id| (id, head.get(1).copied().unwrap_or(1)));
    let rate_base = (prefix > 0).then_some(100_000);
    Some(PrizePool {
        kind,
        fallback,
        prizes,
        rate_base,
    })
}

struct BoosterSubPool {
    roll_count: i32,
    entries: Vec<(i32, i32, i32)>,
}

fn parse_booster_subpools(script: &Script) -> Vec<BoosterSubPool> {
    let Some(info) = script.first("booster info") else {
        return Vec::new();
    };
    let mut pools = Vec::new();
    for child in script.children(info) {
        if !matches!(
            child.name.as_str(),
            "cera"
                | "equipment"
                | "stackable"
                | "avatar"
                | "creature"
                | "item"
                | "etc"
                | "material"
                | "consume"
                | "recipe"
                | "title"
        ) {
            continue;
        }
        let ints: Vec<i32> = script.data(child).iter().filter_map(Atom::int).collect();
        let (roll_count, body) = if ints.len() >= 4 && (ints.len() - 1).is_multiple_of(3) {
            (ints[0].max(1), &ints[1..])
        } else if ints.len() >= 3 && ints.len().is_multiple_of(3) {
            (1, &ints[..])
        } else {
            continue;
        };
        let mut entries = Vec::new();
        for row in body.as_chunks::<3>().0 {
            if row[0] > 0 && row[1] >= 0 && row[2] > 0 {
                entries.push((row[0], row[1], row[2]));
            }
        }
        if !entries.is_empty() {
            pools.push(BoosterSubPool {
                roll_count,
                entries,
            });
        }
    }
    pools
}

fn booster_info_prize_pool(script: &Script) -> Option<PrizePool> {
    // 1-entry sub-blocks with positive weight are deterministic guaranteed items (handled by
    // `extract_package`); only multi-entry sub-blocks represent random lottery pools.
    let random_pools: Vec<BoosterSubPool> = parse_booster_subpools(script)
        .into_iter()
        .filter(|p| p.entries.len() > 1)
        .collect();
    if random_pools.is_empty() {
        return None;
    }
    let kind = clean_tag_token(script.string("stackable type").unwrap_or("booster"));
    if random_pools.len() == 1 {
        return Some(PrizePool {
            kind,
            fallback: None,
            prizes: random_pools.into_iter().next()?.entries,
            rate_base: None,
        });
    }
    // Multiple independent random sub-pools: normalize each sub-pool onto a 1,000,000 base so
    // every prize's displayed percentage matches its own sub-pool per-roll probability `w / sub_total`.
    const RATE_BASE: i64 = 1_000_000;
    let mut prizes = Vec::new();
    for pool in random_pools {
        let sub_total: i64 = pool.entries.iter().map(|&(_, w, _)| i64::from(w)).sum();
        if sub_total <= 0 {
            continue;
        }
        for (id, w, count) in pool.entries {
            let scaled = if w <= 0 {
                0
            } else {
                ((i64::from(w) * RATE_BASE + sub_total / 2) / sub_total).clamp(1, RATE_BASE) as i32
            };
            prizes.push((id, scaled, count));
        }
    }
    if prizes.is_empty() {
        return None;
    }
    Some(PrizePool {
        kind,
        fallback: None,
        prizes,
        rate_base: Some(RATE_BASE as i32),
    })
}

pub(super) fn extract_package(script: &Script) -> Option<PackageContents> {
    let mut guaranteed = Vec::new();
    for sec in script.all("package data") {
        for pair in script.data(sec).as_chunks::<2>().0 {
            if let (Some(id), Some(cnt)) = (pair[0].int(), pair[1].int())
                && id > 0
                && cnt > 0
            {
                guaranteed.push((id, cnt));
            }
        }
    }
    for pool in parse_booster_subpools(script) {
        if pool.entries.len() == 1 && pool.entries[0].1 > 0 {
            let (id, _, count) = pool.entries[0];
            guaranteed.push((id, count.saturating_mul(pool.roll_count)));
        }
    }
    let mut selections = Vec::new();
    for sec in script.all("package data selection") {
        for pair in script.data(sec).as_chunks::<2>().0 {
            if let (Some(id), Some(cnt)) = (pair[0].int(), pair[1].int())
                && id > 0
                && cnt > 0
            {
                selections.push((id, cnt));
            }
        }
    }
    let selection_num = script
        .field("booster selection num")
        .first()
        .and_then(Atom::int)
        .filter(|&n| n > 0);
    let mut categories = Vec::new();
    for (idx, sec) in script.all("booster select category").enumerate() {
        let mut recommend = Vec::new();
        let mut items = Vec::new();
        for child in script.children(sec) {
            let ints: Vec<i32> = script.data(child).iter().filter_map(Atom::int).collect();
            match child.name.as_str() {
                "recommend" => {
                    let body = if ints
                        .first()
                        .and_then(|&n| usize::try_from(n).ok())
                        .is_some_and(|c| c.saturating_add(1) == ints.len())
                    {
                        &ints[1..]
                    } else {
                        &ints[..]
                    };
                    recommend.extend(body.iter().copied().filter(|&id| id > 0));
                }
                "avatar" => {
                    // `[avatar]` inside booster select category uses 4-tuples `(id, count, rarity, period)` or pairs `(id, count)`.
                    let stride = if ints.len() >= 4 && ints.len().is_multiple_of(4) {
                        4
                    } else {
                        2
                    };
                    for row in ints.chunks_exact(stride) {
                        if row[0] > 0 && row[1] > 0 {
                            items.push((row[0], row[1]));
                        }
                    }
                }
                "equipment" | "stackable" | "cera" | "creature" | "item" => {
                    for pair in ints.as_chunks::<2>().0 {
                        if pair[0] > 0 && pair[1] > 0 {
                            items.push((pair[0], pair[1]));
                        }
                    }
                }
                _ => {}
            }
        }
        if !items.is_empty() {
            categories.push(PackageCategory {
                label: format!("可选分类 #{}", idx + 1),
                recommend,
                items,
            });
        }
    }
    if guaranteed.is_empty() && selections.is_empty() && categories.is_empty() {
        return None;
    }
    let kind_label = if !categories.is_empty() {
        "自选礼盒内容".into()
    } else {
        "礼包内容".into()
    };
    Some(PackageContents {
        kind_label,
        selection_num,
        guaranteed,
        selections,
        categories,
        preview_image: image_ref(script, "avatar package preview info"),
    })
}

/// Format a set bonus section (`[set ability]` or `[piece set ability]`) into human-readable lines.
pub(super) fn format_set_bonus_block(
    script: &Script,
    section: &Section,
    close: usize,
) -> Vec<String> {
    let mut lines = Vec::new();
    let start = script.sections.partition_point(|s| s.tag <= section.tag);
    let end = script.sections.partition_point(|s| s.tag < close);
    let children = &script.sections[start..end];

    let mut skip_until = 0usize;
    let mut cond_done = false;
    for child in children {
        if child.tag < skip_until {
            continue;
        }
        let data = script.data(child);
        match child.name.as_str() {
            "fullset basic explain"
            | "fullset detail explain"
            | "parameter basic explain"
            | "parameter detail explain" => {
                if let Some(raw) = data.first().and_then(Atom::text) {
                    let cleaned = clean_display_text(raw);
                    for l in cleaned.lines().map(str::trim).filter(|l| !l.is_empty()) {
                        lines.push(l.to_owned());
                    }
                }
            }
            "if" => {
                if !cond_done {
                    cond_done = true;
                    lines.extend(extract_conditionals(script, Some((section.tag, close))));
                }
                if let Some(end_tag) = child.close {
                    skip_until = end_tag;
                }
            }
            "then" => {
                if let Some(end_tag) = child.close {
                    skip_until = end_tag;
                }
            }
            "item aura" | "aura" => {
                if let Some(aura) = render_aura_atoms(data) {
                    lines.push(aura);
                }
                if let Some(end_tag) = child.close {
                    skip_until = end_tag;
                }
            }
            "skill levelup" => {
                let mut effects = Vec::new();
                parse_skill_levelup_atoms(data, &mut effects);
                for eff in effects {
                    if let SkillEffect::LevelUp {
                        job,
                        skill_id,
                        delta,
                    } = eff
                    {
                        lines.push(format!(
                            "{}技能 #{skill_id} Lv {}",
                            job_label(&job),
                            format_signed_number(delta as f32)
                        ));
                    }
                }
                if let Some(end_tag) = child.close {
                    skip_until = end_tag;
                }
            }
            "skill data up" => {
                let mut effects = Vec::new();
                parse_skill_data_up_atoms(data, &mut effects);
                for eff in effects {
                    if let SkillEffect::DataUp {
                        job,
                        skill_id,
                        detail,
                    } = eff
                    {
                        lines.push(format!(
                            "{}技能 #{skill_id} 数据强化 {detail}",
                            job_label(&job)
                        ));
                    }
                }
                if let Some(end_tag) = child.close {
                    skip_until = end_tag;
                }
            }
            "elemental property" => {
                for atom in data {
                    if let Some(raw) = atom.text() {
                        lines.push(format!("{}属性攻击", element_label(raw)));
                    }
                }
            }
            other => {
                if let Some(label) = stat_label(other)
                    && let Some(formatted) = format_stat_entry(other, label, data)
                {
                    lines.push(formatted);
                }
                if let Some(end_tag) = child.close {
                    skip_until = end_tag;
                }
            }
        }
    }
    lines
}

/// Format an `Atom` slice containing plain text without `Value::Other` leaks.
#[allow(dead_code)]
fn _assert_atom_value_used(_: &Value) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        archive::{Source, classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    };

    #[test]
    fn parses_110_archer_weapons_primeval_rarity_parts_and_stats() {
        let bow_script = "\
[name]
`雾神玄机弓`
[usable job]
`[archer]`
[/usable job]
[rarity]
8
[minimum level]
110
[equipment type]
`[weapon]`
[item group name]
`lbow`
[fame value]
3600
[equipment damage]
2048
[equipment buff]
487
[buff basic explain]
`30级增益技能等级 +1`
[dynamic part set index]
16073
[/dynamic part set index]
";
        let odd_script = "\
[name]
`辟邪玉`
[equipment type]
`[odd]`
";
        let mswd_script = "\
[name]
`重剑`
[usable job]
`[gunblader]`
[/usable job]
[equipment type]
`[weapon]`
[item group name]
`mswd`
";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"item-110".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                (
                    "equipment/character/archer/weapon/lbow/test.equ",
                    bow_script.as_bytes(),
                ),
                (
                    "equipment/character/common/odd/test.equ",
                    odd_script.as_bytes(),
                ),
                (
                    "equipment/character/gunblader/weapon/mswd/test.equ",
                    mswd_script.as_bytes(),
                ),
            ],
        ));

        let bow = Item::read(&source, "equipment/character/archer/weapon/lbow/test.equ").unwrap();
        assert_eq!(bow.rarity, Some(8));
        assert_eq!(rarity_name(8, false), "太初");
        assert_eq!(rarity_short(8), "太");
        assert_eq!(bow.jobs, vec!["弓箭手"]);
        assert_eq!(bow.part, "weapon");
        assert_eq!(bow.subtype, "lbow");
        assert_eq!(subtype_label(bow.subtype), "玄机弓");
        assert_eq!(bow.part_set_index, Some(16073));
        assert_eq!(bow.buff_explain.as_deref(), Some("30级增益技能等级 +1"));
        assert!(bow.stats.iter().any(|s| s == "冒险家名望 +3600"));
        assert!(bow.stats.iter().any(|s| s == "攻击强化 +2048"));
        assert!(bow.stats.iter().any(|s| s == "增益量 +487"));

        let odd = Item::read(&source, "equipment/character/common/odd/test.equ").unwrap();
        assert_eq!(odd.part, "odd");
        assert_eq!(part_label(odd.part), "辟邪玉");

        let mswd = Item::read(
            &source,
            "equipment/character/gunblader/weapon/mswd/test.equ",
        )
        .unwrap();
        assert_eq!(mswd.subtype, "squaresword");
        assert_eq!(subtype_label(mswd.subtype), "重剑");

        let bead_script = "\
[name]
`附魔宝珠`
[stackable type]
`[enchant waste]`
[monster card item index]
55555
[attach type]
`[avatar trade]`
[bleeding resistance]
10
";
        let aura_script = "[name]\n`国服光环`\n";
        let extra_source = Source::Classic(ClassicPack::from_memory_files(
            b"v110-extra".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("stackable/bead.stk", bead_script.as_bytes()),
                (
                    "equipment/character/archer/avatar/aura/chn_417590000.equ",
                    aura_script.as_bytes(),
                ),
            ],
        ));
        let bead = Item::read(&extra_source, "stackable/bead.stk").unwrap();
        assert_eq!(bead.kind, ItemKind::Bead);
        assert_eq!(bead.monster_card_id, Some(55555));
        assert_eq!(bead.attach_type.as_deref(), Some("装扮可交易"));
        assert!(bead.stats.iter().any(|s| s == "出血抗性 +10"));
        let aura = Item::read(
            &extra_source,
            "equipment/character/archer/avatar/aura/chn_417590000.equ",
        )
        .unwrap();
        assert_eq!(aura.part, "aurora");
    }

    #[test]
    fn fast_binary_item_extractor_matches_full_ast_parser_across_nkpi_and_classic() {
        // 1. PackedItemSummary lossless wire roundtrip.
        let sample = ItemSummary {
            kind: ItemKind::Equipment,
            part: "weapon",
            subtype: "lbow",
            job_mask: job_bit("archer") | job_bit("swordman"),
            rarity: Some(8),
            level: Some(110),
            part_set_index: Some(16073),
        };
        let packed = PackedItemSummary::from_summary(sample);
        assert_eq!(packed.to_summary(), sample);
        let mut wire = Vec::new();
        packed.write_bytes(&mut wire);
        assert_eq!(wire.len(), PackedItemSummary::WIRE_LEN);
        assert_eq!(PackedItemSummary::from_wire_bytes(&wire), Some(packed));

        // 2. NKPI binary token stream with op 9 i64, empty `[part set index]` falling through to
        //    `[dynamic part set index]`, multi-token `[usable job]`, and string link `[name]`.
        let pool = [
            "[name]",
            "<3::item_001>",
            "[equipment type]",
            "[weapon]",
            "[item group name]",
            "[lbow]",
            "[usable job]",
            "[archer]",
            "[swordman]",
            "[rarity]",
            "[minimum level]",
            "[part set index]",
            "[dynamic part set index]",
            "[explain]",
            "very long description never decoded",
        ];
        let mut tag_map = FxHashMap::default();
        for (i, &s) in pool.iter().enumerate() {
            if let Some(slot) = canonical_item_tag_slot(s) {
                tag_map.insert(i as i32, slot);
            }
        }
        let mut raw = vec![0xB0, 0xD0];
        let push = |buf: &mut Vec<u8>, op: u8, v: i32| {
            buf.push(op);
            buf.extend_from_slice(&v.to_le_bytes());
        };
        push(&mut raw, 3, 0); // [name]
        push(&mut raw, 8, 1); // <3::item_001>
        push(&mut raw, 3, 2); // [equipment type]
        push(&mut raw, 5, 3); // [weapon]
        push(&mut raw, 3, 4); // [item group name]
        push(&mut raw, 5, 5); // [lbow]
        push(&mut raw, 3, 6); // [usable job]
        push(&mut raw, 5, 7); // [archer]
        push(&mut raw, 5, 8); // [swordman]
        push(&mut raw, 3, 9); // [rarity]
        push(&mut raw, 9, 0); // i64 hi=0
        push(&mut raw, 9, 8); // i64 lo=8
        push(&mut raw, 3, 10); // [minimum level]
        push(&mut raw, 0, 110);
        push(&mut raw, 3, 11); // [part set index] (empty!)
        push(&mut raw, 3, 12); // [dynamic part set index]
        push(&mut raw, 0, 16073);
        push(&mut raw, 3, 13); // [explain]
        push(&mut raw, 5, 14);

        let (fast_name, fast_packed) = extract_nkpi_item_fast(
            "equipment/test.equ",
            &raw,
            &tag_map,
            |id| pool[id as usize].to_owned(),
            Some(&|id, key| (id == 3 && key == "item_001").then(|| "太初之弓".to_owned())),
        )
        .expect("fast nkpi extract");
        assert_eq!(fast_name.as_deref(), Some("太初之弓"));
        assert_eq!(fast_packed.to_summary(), sample);

        // 3. Stackable `[material]` with `monstercard` in `[string data]` -> ItemKind::Card,
        //    and `[set]` with empty `[package data]` -> ItemKind::BoxOrJar.
        let stk_pool = [
            "[stackable type]",
            "[material]",
            "[string data]",
            "item/monstercard/boss.img",
            "[set]",
            "[package data]",
        ];
        let mut stk_map = FxHashMap::default();
        for (i, &s) in stk_pool.iter().enumerate() {
            if let Some(slot) = canonical_item_tag_slot(s) {
                stk_map.insert(i as i32, slot);
            }
        }
        let mut card_raw = vec![0xB0, 0xD0];
        push(&mut card_raw, 3, 0);
        push(&mut card_raw, 5, 1);
        push(&mut card_raw, 3, 2);
        push(&mut card_raw, 5, 3);
        let (_, card_packed) = extract_nkpi_item_fast(
            "stackable/card.stk",
            &card_raw,
            &stk_map,
            |id| stk_pool[id as usize].to_owned(),
            None,
        )
        .unwrap();
        assert_eq!(card_packed.to_summary().kind, ItemKind::Card);

        let mut box_raw = vec![0xB0, 0xD0];
        push(&mut box_raw, 3, 0);
        push(&mut box_raw, 5, 4);
        push(&mut box_raw, 3, 5); // [package data] with 0 atoms
        let (_, box_packed) = extract_nkpi_item_fast(
            "stackable/box.stk",
            &box_raw,
            &stk_map,
            |id| stk_pool[id as usize].to_owned(),
            None,
        )
        .unwrap();
        assert_eq!(box_packed.to_summary().kind, ItemKind::BoxOrJar);
    }

    #[test]
    fn stackable_classification_and_shop_kind_match_dnf_taxonomy() {
        let scripts: &[(&str, &str)] = &[
            (
                "stackable/book_exp1.stk",
                "[name]\n`+100 경험치책`\n[stackable type]\n`[etc]`\t1\n",
            ),
            (
                "stackable/cash/bell_letheunlimited.stk",
                "[name]\n`무한 레테의 방울`\n[stackable type]\n`[unlimited etc]`\t0\n",
            ),
            (
                "stackable/typo_mat.stk",
                "[name]\n`活动材料`\n[stackable type]\n`[meterial]`\t1\n",
            ),
            (
                "stackable/legacy_card.stk",
                "[name]\n`哥布林卡片`\n[stackable type]\n`[material]`\t1\n[string data]\n`Interface/MonsterCard/MonsterCard_image.img`\n[/string data]\n",
            ),
            ("stackable/potion_default.stk", "[name]\n`未标注类型药水`\n"),
            (
                "stackable/material/ore_default.stk",
                "[name]\n`未标注类型矿石`\n",
            ),
            (
                "stackable/quest/token_default.stk",
                "[name]\n`未标注类型任务道具`\n",
            ),
        ];
        let mem: Vec<(&str, &[u8])> = scripts.iter().map(|&(p, s)| (p, s.as_bytes())).collect();
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"stk-taxonomy".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &mem,
        ));

        let exp_book = ItemSummary::read(&source, "stackable/book_exp1.stk");
        assert_eq!(exp_book.kind, ItemKind::Other);

        let lethe_bell = ItemSummary::read(&source, "stackable/cash/bell_letheunlimited.stk");
        assert_eq!(lethe_bell.kind, ItemKind::Other);

        let typo_mat = ItemSummary::read(&source, "stackable/typo_mat.stk");
        assert_eq!(typo_mat.kind, ItemKind::Material);

        let legacy_card = ItemSummary::read(&source, "stackable/legacy_card.stk");
        assert_eq!(legacy_card.kind, ItemKind::Card);

        let default_potion = ItemSummary::read(&source, "stackable/potion_default.stk");
        assert_eq!(default_potion.kind, ItemKind::Consumable);

        let default_ore = ItemSummary::read(&source, "stackable/material/ore_default.stk");
        assert_eq!(default_ore.kind, ItemKind::Material);

        let default_quest = ItemSummary::read(&source, "stackable/quest/token_default.stk");
        assert_eq!(default_quest.kind, ItemKind::Quest);

        #[cfg(feature = "gui")]
        {
            use crate::core::game_data::{ShopItemInfo, ShopItemKind};
            assert_eq!(
                ShopItemInfo::from_summary("stackable/book_exp1.stk", exp_book).kind,
                ShopItemKind::Other
            );
            assert_eq!(
                ShopItemInfo::from_summary("stackable/cash/bell_letheunlimited.stk", lethe_bell)
                    .kind,
                ShopItemKind::Other
            );
            assert_eq!(
                ShopItemInfo::from_summary("stackable/typo_mat.stk", typo_mat).kind,
                ShopItemKind::Material
            );
            assert_eq!(
                ShopItemInfo::from_summary("stackable/legacy_card.stk", legacy_card).kind,
                ShopItemKind::Other
            );
            assert_eq!(
                ShopItemInfo::from_summary("stackable/potion_default.stk", default_potion).kind,
                ShopItemKind::Consumable
            );
            assert_eq!(
                ShopItemInfo::from_summary("stackable/material/ore_default.stk", default_ore).kind,
                ShopItemKind::Material
            );
            assert_eq!(
                ShopItemInfo::from_summary("stackable/quest/token_default.stk", default_quest).kind,
                ShopItemKind::Quest
            );
        }
    }

    #[test]
    fn fast_classic_binary_extractor_handles_whitespace_and_korean_tags() {
        let mut pack = ClassicPack::from_memory_files(
            b"classic-bin-fast".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[],
        );
        let idx_name = pack.strtable.add(" [이름]") as i32;
        let idx_val_name = pack.strtable.add("테스트 무기") as i32;
        let idx_eq_tag = pack.strtable.add("\t[장비 타입]") as i32;
        let idx_eq_val = pack.strtable.add("[무기]") as i32;
        let idx_rarity = pack.strtable.add("[레어리티]") as i32;
        let idx_min_lv = pack.strtable.add("[최소레벨]") as i32;

        let mut raw = vec![0xB0, 0xD0];
        let push = |buf: &mut Vec<u8>, op: u8, v: i32| {
            buf.push(op);
            buf.extend_from_slice(&v.to_le_bytes());
        };
        push(&mut raw, 5, idx_name);
        push(&mut raw, 7, idx_val_name);
        push(&mut raw, 5, idx_eq_tag);
        push(&mut raw, 7, idx_eq_val);
        push(&mut raw, 5, idx_rarity);
        push(&mut raw, 2, 4);
        push(&mut raw, 5, idx_min_lv);
        push(&mut raw, 2, 60);

        let source = Source::Classic(pack);
        let tags = ItemFastTagTable::for_source(&source);
        let (fast_name, fast_packed) = extract_item_name_and_summary(
            &source,
            &tags,
            "equipment/character/swordman/weapon/test.equ",
            &raw,
            None,
        );
        let slow_summary = ItemSummary::from_bytes(
            &source,
            "equipment/character/swordman/weapon/test.equ",
            &raw,
            None,
        );
        assert_eq!(fast_name.as_deref(), Some("테스트 무기"));
        assert_eq!(fast_packed.to_summary(), slow_summary);
        assert_eq!(slow_summary.kind, ItemKind::Equipment);
        assert_eq!(slow_summary.part, "weapon");
        assert_eq!(slow_summary.rarity, Some(4));
        assert_eq!(slow_summary.level, Some(60));
    }
}

// SPDX-License-Identifier: GPL-3.0-only
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
};

use super::{
    Atom, Detail, Document, Entry, MAX_FORM_FIELDS, NumberField, Script, ScriptPatch, Section,
    Source,
};
use crate::core::text::TextEncoding;

// Localized quest tags are also used by the editor's live numeric references.
// In particular, [정수 자료] has a different meaning in skill scripts.
pub(super) fn tag(name: &str) -> &str {
    match name {
        "npc 인덱스" => "npc index",
        "완료 npc 인덱스" => "complete npc index",
        "제거 npc 인덱스" => "delete npc index",
        "레벨" => "level",
        "선행 퀘스트" => "pre required quest",
        "충돌 퀘스트" => "collision quest",
        "연계 퀘스트" => "relation quest",
        "타입" => "type",
        "서브 타입" => "sub type",
        "성장형" => "grow type",
        "직업" => "job",
        "정수 자료" => "int data",
        "몬스터 보상 아이템" => "monster reward item",
        "적 보상 아이템" => "enemy reward item",
        "클리어 보상 아이템" => "clear reward item",
        "보상 타입" => "reward type",
        "보상 정수 자료" => "reward int data",
        "보상 선택 정수 자료" => "reward selection int data",
        "의뢰 메시지" => "depend message",
        "조건 메시지" => "condition message",
        "해결 메시지" => "solve message",
        "의뢰 부여 아이템" => "depend give item",
        "전직 퀘스트" => "job change quest",
        "등장 맵" => "appear map",
        "클리어 영향" => "effect after clear quest",
        _ => name,
    }
}

pub(super) fn discriminator(value: &str) -> String {
    match value.trim().trim_matches(['[', ']']) {
        "아이템" => "item".into(),
        "구해오기" => "seeking".into(),
        "몬스터 사냥" => "hunt monster".into(),
        "적 사냥" => "hunt enemy".into(),
        "조건부 클리어" => "condition under clear".into(),
        "npc 만남" | "NPC 만남" => "meet npc".into(),
        "맵 클리어" => "clear map".into(),
        "성장형" => "grow type".into(),
        "각성형" => "awakening type".into(),
        other => other.to_ascii_lowercase(),
    }
}

/// Official DNF quest grade categories verified against `DNF.exe` (`QuestGrade_` enum 0..=38
/// in the client `.qst` loader, `QuestListFilter.etc`, and `QuestBookClassifyScript.cos`),
/// plus legacy `[challenge]` / `[schedule]`. Index `0` is the filter-all sentinel and
/// `OTHER_GRADE` (`GRADES.len() - 1`) is the fallback for missing/unknown `[grade]` tags.
pub const GRADES: [&str; 38] = [
    "全部任务", // 0
    "主线",     // 1: [epic]
    "事件",     // 2: [episode]
    "外传",     // 3: [side]
    "支线",     // 4: [sub]
    "普通",     // 5: [common unique], [character]
    "使命",     // 6: [mission]
    "自动使命", // 7: [automission]
    "每日", // 8: [daily], [special daily], [daily random], [daily mission], [auto daily mission]
    "重复", // 9: [normaly repeat], [repeat]
    "循环", // 10: [circle]
    "成就", // 11: [achievement]
    "账号成就", // 12: [account achievement]
    "称号", // 13: [title]
    "挑战", // 14: [challenge]
    "紧急", // 15: [urgent]
    "修炼", // 16: [training], [training_usa]
    "特殊", // 17: [special], [season event]
    "引导", // 18: [guide]
    "成长指南", // 19: [110lv growth guide]
    "生活", // 20: [dungeon and life], [dungeon and life normal]
    "隐藏", // 21: [hidden]
    "隐形", // 22: [invisible]
    "裂缝", // 23: [crack]
    "强袭", // 24: [assault]
    "希望", // 25: [op hope mission]
    "觉醒", // 26: [realization]
    "证明", // 27: [proof]
    "极速升级", // 28: [lvacc]
    "回归", // 29: [returnee]
    "系统", // 30: [system]
    "婚庆", // 31: [wedding]
    "异界", // 32: [blackhole]
    "远古", // 33: [ancient]
    "镇魂", // 34: [requiem]
    "安徒恩", // 35: [anton]
    "限时", // 36: [schedule]
    "其他", // 37: fallback / missing
];

pub const OTHER_GRADE: usize = GRADES.len() - 1;

pub fn grade_label(grade: usize) -> &'static str {
    GRADES.get(grade).copied().unwrap_or(GRADES[OTHER_GRADE])
}

pub fn difficulty_label(diff: i32) -> &'static str {
    match diff {
        -1 => "任意难度",
        0 => "普通 (Easy)",
        1 => "冒险 (Normal)",
        2 => "勇士 (Hard)",
        3 => "王者 (VeryHard)",
        4 => "英雄 (Hero)",
        _ => "指定难度",
    }
}

pub fn enemy_type_label(kind: i32) -> &'static str {
    match kind {
        1 => "怪物",
        2 => "APC",
        3 => "被动对象",
        _ => "未知类型",
    }
}

pub fn job_id_label(job: i32) -> &'static str {
    match job {
        0 => "鬼剑士（男）",
        1 => "格斗家（女）",
        2 => "神枪手（男）",
        3 => "魔法师（女）",
        4 => "圣职者（男）",
        5 => "神枪手（女）",
        6 => "暗夜使者",
        7 => "格斗家（男）",
        8 => "魔法师（男）",
        9 => "黑暗武士",
        10 => "缔造者",
        11 => "鬼剑士（女）",
        12 => "守护者",
        13 => "魔枪士",
        14 => "圣职者（女）",
        15 => "枪剑士",
        16 => "弓箭手",
        _ => "其他职业",
    }
}

pub fn clear_sub_type_label(sub_type: i32) -> &'static str {
    match sub_type {
        0 => "限时通关",
        1 => "被击次数上限",
        2 => "技巧评分要求",
        3 => "操作/风格评分",
        4 => "不使用复活币通关",
        5 => "指定人数/组队通关",
        6 => "普通通关副本",
        7 => "综合评分/连击率",
        8 => "背击次数要求",
        9 => "破招次数要求",
        10 => "最大连击数要求",
        11 => "通关房间数要求",
        12 => "技能使用次数",
        13 => "消耗品使用限制",
        14 => "材料消耗限制",
        15 => "同时命中怪物数",
        16 => "破坏对象数量",
        _ => "自定义通关条件",
    }
}

pub fn clear_sub_type_params(sub_type: i32) -> (Option<&'static str>, Option<&'static str>) {
    match sub_type {
        0 => (Some("最大时间（秒）"), None),
        1 => (Some("最大被击次数"), None),
        2 => (Some("最低技巧评分（%）"), None),
        3 => (Some("最低操作评分（%）"), None),
        4 => (None, None),
        5 => (Some("通关人数（1=单人）"), None),
        6 => (Some("通关次数（可选）"), None),
        7 => (Some("最低评分 / 连击率"), None),
        8 => (Some("最少背击次数"), None),
        9 => (Some("最少破招次数"), None),
        10 => (Some("目标最大连击数"), None),
        11 => (Some("目标房间数"), Some("附加参数（可选）")),
        12 => (Some("技能 ID"), Some("最少使用次数")),
        13 => (Some("消耗品 ID（-1 任意）"), Some("限制次数")),
        14 => (Some("材料 ID（-1 任意）"), Some("限制次数")),
        15 => (Some("最少同时命中怪物数"), Some("成功次数")),
        16 => (Some("对象 ID（-1 任意）"), Some("限制数量")),
        _ => (Some("条件参数 1"), Some("条件参数 2")),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum ConditionKind {
    Seeking,
    MeetNpc,
    ConditionUnderClear,
    HuntMonster,
    HuntEnemy,
    ClearMap,
    PvpRank,
    ClearQuest,
    ClearQuestByGrade,
    CustomQuest,
    DisjointItem,
    GetScore,
    PowerwarPoint,
    Mobile,
    QuestAccept,
    UseItem,
    EquippedItem,
    AmplifyItem,
    GetItem,
    SeekAndMeetNpc,
    ComboSuccess,
    CheckTime,
    LevelUp,
    MeetApc,
    PvpMatch,
    EventAction,
    ClearDungeon,
    ReachRange,
    UseSkill,
    LookCinematic,
    AccountAchievement,
    Question,
    RaidPhaseClear,
    PlayOnly,
    CombatChallenge,
    Advancement,
    EquipmentSystem,
    LegionClear,
    EnterMap,
    #[default]
    Other,
}

impl ConditionKind {
    pub(crate) const fn to_u8(self) -> u8 {
        match self {
            Self::Seeking => 0,
            Self::MeetNpc => 1,
            Self::ConditionUnderClear => 2,
            Self::HuntMonster => 3,
            Self::HuntEnemy => 4,
            Self::ClearMap => 5,
            Self::PvpRank => 6,
            Self::ClearQuest => 7,
            Self::ClearQuestByGrade => 8,
            Self::CustomQuest => 9,
            Self::DisjointItem => 10,
            Self::GetScore => 11,
            Self::PowerwarPoint => 12,
            Self::Mobile => 13,
            Self::QuestAccept => 14,
            Self::UseItem => 15,
            Self::EquippedItem => 16,
            Self::AmplifyItem => 17,
            Self::GetItem => 18,
            Self::SeekAndMeetNpc => 19,
            Self::ComboSuccess => 20,
            Self::CheckTime => 21,
            Self::LevelUp => 22,
            Self::MeetApc => 23,
            Self::PvpMatch => 24,
            Self::EventAction => 25,
            Self::ClearDungeon => 26,
            Self::ReachRange => 27,
            Self::UseSkill => 28,
            Self::LookCinematic => 29,
            Self::AccountAchievement => 30,
            Self::Question => 31,
            Self::RaidPhaseClear => 32,
            Self::PlayOnly => 33,
            Self::CombatChallenge => 34,
            Self::Advancement => 35,
            Self::EquipmentSystem => 36,
            Self::LegionClear => 37,
            Self::EnterMap => 38,
            Self::Other => 39,
        }
    }

    pub(crate) const fn from_u8(byte: u8) -> Option<Self> {
        Some(match byte {
            0 => Self::Seeking,
            1 => Self::MeetNpc,
            2 => Self::ConditionUnderClear,
            3 => Self::HuntMonster,
            4 => Self::HuntEnemy,
            5 => Self::ClearMap,
            6 => Self::PvpRank,
            7 => Self::ClearQuest,
            8 => Self::ClearQuestByGrade,
            9 => Self::CustomQuest,
            10 => Self::DisjointItem,
            11 => Self::GetScore,
            12 => Self::PowerwarPoint,
            13 => Self::Mobile,
            14 => Self::QuestAccept,
            15 => Self::UseItem,
            16 => Self::EquippedItem,
            17 => Self::AmplifyItem,
            18 => Self::GetItem,
            19 => Self::SeekAndMeetNpc,
            20 => Self::ComboSuccess,
            21 => Self::CheckTime,
            22 => Self::LevelUp,
            23 => Self::MeetApc,
            24 => Self::PvpMatch,
            25 => Self::EventAction,
            26 => Self::ClearDungeon,
            27 => Self::ReachRange,
            28 => Self::UseSkill,
            29 => Self::LookCinematic,
            30 => Self::AccountAchievement,
            31 => Self::Question,
            32 => Self::RaidPhaseClear,
            33 => Self::PlayOnly,
            34 => Self::CombatChallenge,
            35 => Self::Advancement,
            36 => Self::EquipmentSystem,
            37 => Self::LegionClear,
            38 => Self::EnterMap,
            39 => Self::Other,
            _ => return None,
        })
    }

    pub const EDITABLE: [Self; 6] = [
        Self::Seeking,
        Self::MeetNpc,
        Self::ConditionUnderClear,
        Self::HuntMonster,
        Self::HuntEnemy,
        Self::ClearMap,
    ];

    pub const FILTER_OPTIONS: [(Option<Self>, &'static str); 8] = [
        (None, "全部条件"),
        (Some(Self::Seeking), "收集物品"),
        (Some(Self::ConditionUnderClear), "条件通关"),
        (Some(Self::HuntMonster), "击杀怪物"),
        (Some(Self::HuntEnemy), "击杀敌人"),
        (Some(Self::MeetNpc), "对话 NPC"),
        (Some(Self::ClearMap), "通关房间"),
        (Some(Self::Other), "其他条件"),
    ];

    pub fn from_disc(disc: &str) -> Self {
        match disc {
            "seeking" => Self::Seeking,
            "meet npc" | "meet secret npc" | "npc" => Self::MeetNpc,
            "condition under clear" => Self::ConditionUnderClear,
            "hunt monster" => Self::HuntMonster,
            "hunt enemy" => Self::HuntEnemy,
            "clear map" => Self::ClearMap,
            "pvp rank" | "pvp quest" => Self::PvpRank,
            "clear quest" | "quest clear" | "new clear quest" | "clear multi quest"
            | "clear main mission" | "qust clesr" => Self::ClearQuest,
            "clear quest by grade" => Self::ClearQuestByGrade,
            "custom quest" | "custom multi condition" => Self::CustomQuest,
            "disjoint item" | "self disjoint item" => Self::DisjointItem,
            "get score" | "compare clear score" => Self::GetScore,
            "powerwar point" | "powerwar win" => Self::PowerwarPoint,
            "mobile" => Self::Mobile,
            "quest accept" => Self::QuestAccept,
            "use item" | "use stackable" | "use item n meet npc" | "use monster piece" => {
                Self::UseItem
            }
            "equipped item"
            | "new equipped item"
            | "equipped item index"
            | "equipped switch item index" => Self::EquippedItem,
            "amplify item" => Self::AmplifyItem,
            "get item" | "get item check index" => Self::GetItem,
            "seek n meet npc" => Self::SeekAndMeetNpc,
            "combo success" => Self::ComboSuccess,
            "check time" => Self::CheckTime,
            "level up" | "user level" => Self::LevelUp,
            "meet apc" | "meet monster" | "meet passive object" => Self::MeetApc,
            "pvp match" | "pvp win" | "pvp lose" | "pvp total match" | "pvp total win" => {
                Self::PvpMatch
            }
            "send chatting"
            | "ui click"
            | "use fortune coin"
            | "mission roulette"
            | "turn gold card"
            | "assault count"
            | "outlaw value"
            | "contract"
            | "encyclopedia bookmark"
            | "open item ranking window"
            | "register adventure collection equip item"
            | "town" => Self::EventAction,
            "clear a dungeon"
            | "clear dungeon index"
            | "clear treasure dungeon"
            | "clear elvenmere dungeon"
            | "clear max 9 dungeon"
            | "season special clear" => Self::ClearDungeon,
            "reach the range" => Self::ReachRange,
            "use skill" => Self::UseSkill,
            "look cinematic" => Self::LookCinematic,
            "account achievement conquer" | "account achievement" => Self::AccountAchievement,
            "question" => Self::Question,
            "raid phase clear" => Self::RaidPhaseClear,
            "play only" => Self::PlayOnly,
            "enemy action check"
            | "damage by enemy"
            | "check active status"
            | "check control"
            | "check my team dead count"
            | "enemy kill order"
            | "enemy few kill"
            | "check life" => Self::CombatChallenge,
            "first grow" | "awakening" | "expert job" => Self::Advancement,
            "equipment system"
            | "use option upgrade"
            | "epic production"
            | "enchant"
            | "upgrade item"
            | "upgrade item separate"
            | "change equipment texture"
            | "try change option" => Self::EquipmentSystem,
            "legion content clear" | "legion operation clear" | "exceed clear" => Self::LegionClear,
            "enter map" | "area base" => Self::EnterMap,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Seeking => "收集物品",
            Self::MeetNpc => "对话 NPC",
            Self::ConditionUnderClear => "条件通关",
            Self::HuntMonster => "击杀怪物",
            Self::HuntEnemy => "击杀敌人",
            Self::ClearMap => "通关房间",
            Self::PvpRank => "决斗场任务",
            Self::ClearQuest => "完成前置任务",
            Self::ClearQuestByGrade => "按类型完成任务",
            Self::CustomQuest => "自定义任务",
            Self::DisjointItem => "分解装备",
            Self::GetScore => "达成评分",
            Self::PowerwarPoint => "势力战",
            Self::Mobile => "移动端联动",
            Self::QuestAccept => "接取即完成",
            Self::UseItem => "使用道具",
            Self::EquippedItem => "穿戴装备",
            Self::AmplifyItem => "强化 / 增幅装备",
            Self::GetItem => "获得道具",
            Self::SeekAndMeetNpc => "收集并对话 NPC",
            Self::ComboSuccess => "连击训练",
            Self::CheckTime => "在线 / 计时",
            Self::LevelUp => "角色升级",
            Self::MeetApc => "对话 APC",
            Self::PvpMatch => "决斗场对局",
            Self::EventAction => "活动条件",
            Self::ClearDungeon => "通关指定地下城",
            Self::ReachRange => "到达指定区域",
            Self::UseSkill => "使用技能",
            Self::LookCinematic => "观看剧情动画",
            Self::AccountAchievement => "账号成就",
            Self::Question => "问答条件",
            Self::RaidPhaseClear => "攻坚队阶段通关",
            Self::PlayOnly => "剧情体验",
            Self::CombatChallenge => "战斗技巧挑战",
            Self::Advancement => "转职 / 觉醒",
            Self::EquipmentSystem => "装备养成系统",
            Self::LegionClear => "军团地下城通关",
            Self::EnterMap => "进入指定区域",
            Self::Other => "其他条件",
        }
    }

    pub fn script_value(self, korean: bool) -> Option<&'static str> {
        if korean {
            return match self {
                Self::Seeking => Some("구해오기"),
                Self::MeetNpc => Some("NPC 만남"),
                Self::ConditionUnderClear => Some("조건부 클리어"),
                Self::HuntMonster => Some("몬스터 사냥"),
                Self::HuntEnemy => Some("적 사냥"),
                Self::ClearMap => Some("맵 클리어"),
                _ => None,
            };
        }
        match self {
            Self::Seeking => Some("[seeking]"),
            Self::MeetNpc => Some("[meet npc]"),
            Self::ConditionUnderClear => Some("[condition under clear]"),
            Self::HuntMonster => Some("[hunt monster]"),
            Self::HuntEnemy => Some("[hunt enemy]"),
            Self::ClearMap => Some("[clear map]"),
            Self::PvpRank => Some("[pvp rank]"),
            Self::ClearQuest => Some("[clear quest]"),
            Self::ClearQuestByGrade => Some("[clear quest by grade]"),
            Self::CustomQuest => Some("[custom quest]"),
            Self::DisjointItem => Some("[disjoint item]"),
            Self::GetScore => Some("[get score]"),
            Self::PowerwarPoint => Some("[powerwar point]"),
            Self::Mobile => Some("[mobile]"),
            Self::QuestAccept => Some("[quest accept]"),
            Self::UseItem => Some("[use item]"),
            Self::EquippedItem => Some("[equipped item]"),
            Self::AmplifyItem => Some("[amplify item]"),
            Self::GetItem => Some("[get item]"),
            Self::SeekAndMeetNpc => Some("[seek n meet npc]"),
            Self::ComboSuccess => Some("[combo success]"),
            Self::CheckTime => Some("[check time]"),
            Self::LevelUp => Some("[level up]"),
            Self::MeetApc => Some("[meet apc]"),
            Self::PvpMatch => Some("[pvp match]"),
            Self::ClearDungeon => Some("[clear a dungeon]"),
            Self::ReachRange => Some("[reach the range]"),
            Self::UseSkill => Some("[use skill]"),
            Self::LookCinematic => Some("[look cinematic]"),
            Self::AccountAchievement => Some("[account achievement conquer]"),
            Self::Question => Some("[question]"),
            Self::RaidPhaseClear => Some("[raid phase clear]"),
            Self::PlayOnly => Some("[play only]"),
            Self::Advancement => Some("[awakening]"),
            Self::EquipmentSystem => Some("[equipment system]"),
            Self::LegionClear => Some("[legion content clear]"),
            Self::EnterMap => Some("[enter map]"),
            Self::EventAction | Self::CombatChallenge | Self::Other => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum RewardKind {
    #[default]
    Item,
    Title,
    CircleDungeon,
    GrowType,
    AwakeningType,
    ExpertJob,
    CreatureEvolution,
    HellChallenge,
    InfernoChallenge,
    HellLegend,
    Hero,
    SlotExpansion,
    Ridable,
    EventSkill,
    EventCreatureEvolution,
    PercentExp,
    AutoMission,
    Tp,
    CrackOfDimension,
    BeastDungeonChallenge,
    Assault,
    CosmoChallenge,
    OperationHope,
    Other,
}

impl RewardKind {
    pub const EDITABLE: [Self; 11] = [
        Self::Item,
        Self::Title,
        Self::GrowType,
        Self::AwakeningType,
        Self::ExpertJob,
        Self::HellChallenge,
        Self::Hero,
        Self::SlotExpansion,
        Self::CreatureEvolution,
        Self::CircleDungeon,
        Self::PercentExp,
    ];

    pub fn from_disc(disc: &str) -> Self {
        match disc {
            "" | "item" => Self::Item,
            "title" => Self::Title,
            "circle dungeon" => Self::CircleDungeon,
            "grow type" => Self::GrowType,
            "awakening type" => Self::AwakeningType,
            "expert job" | "pro job" => Self::ExpertJob,
            "creature evolution" => Self::CreatureEvolution,
            "hell challenge" => Self::HellChallenge,
            "inferno challenge" => Self::InfernoChallenge,
            "hell legend" => Self::HellLegend,
            "hero" => Self::Hero,
            "slot expansion" => Self::SlotExpansion,
            "ridable" => Self::Ridable,
            "event skill" => Self::EventSkill,
            "event creature evolution" => Self::EventCreatureEvolution,
            "percent exp" => Self::PercentExp,
            "automission" => Self::AutoMission,
            "tp" => Self::Tp,
            "crack of dimension" => Self::CrackOfDimension,
            "beast dungeon challenge" => Self::BeastDungeonChallenge,
            "assault" => Self::Assault,
            "cosmo challenge" => Self::CosmoChallenge,
            "operation hope" => Self::OperationHope,
            _ => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Item => "物品 / 金币",
            Self::Title => "点亮称号",
            Self::CircleDungeon => "循环地下城物品",
            Self::GrowType => "角色转职",
            Self::AwakeningType => "职业觉醒",
            Self::ExpertJob => "学习副职业",
            Self::CreatureEvolution => "宠物进化",
            Self::HellChallenge => "开启深渊",
            Self::InfernoChallenge => "开启地狱深渊",
            Self::HellLegend => "开启传说深渊",
            Self::Hero => "开启英雄级",
            Self::SlotExpansion => "左右槽扩展",
            Self::Ridable => "骑乘能力",
            Self::EventSkill => "活动技能",
            Self::EventCreatureEvolution => "活动宠物进化",
            Self::PercentExp => "百分比经验",
            Self::AutoMission => "自动使命奖励",
            Self::Tp => "TP 点数",
            Self::CrackOfDimension => "次元裂缝",
            Self::BeastDungeonChallenge => "魔兽地下城",
            Self::Assault => "强袭模式",
            Self::CosmoChallenge => "超时空挑战",
            Self::OperationHope => "代号：希望",
            Self::Other => "其他奖励",
        }
    }

    pub fn uses_item_stream(self) -> bool {
        matches!(self, Self::Item | Self::Title | Self::CircleDungeon)
    }

    pub fn script_value(self, korean: bool) -> Option<&'static str> {
        if korean {
            return match self {
                Self::Item => Some("아이템"),
                Self::GrowType => Some("성장형"),
                Self::AwakeningType => Some("각성형"),
                _ => None,
            };
        }
        match self {
            Self::Item => Some("[item]"),
            Self::Title => Some("[title]"),
            Self::CircleDungeon => Some("[circle dungeon]"),
            Self::GrowType => Some("[grow type]"),
            Self::AwakeningType => Some("[awakening type]"),
            Self::ExpertJob => Some("[expert job]"),
            Self::CreatureEvolution => Some("[creature evolution]"),
            Self::HellChallenge => Some("[hell challenge]"),
            Self::InfernoChallenge => Some("[inferno challenge]"),
            Self::HellLegend => Some("[hell legend]"),
            Self::Hero => Some("[hero]"),
            Self::SlotExpansion => Some("[slot expansion]"),
            Self::Ridable => Some("[ridable]"),
            Self::EventSkill => Some("[event skill]"),
            Self::EventCreatureEvolution => Some("[event creature evolution]"),
            Self::PercentExp => Some("[percent exp]"),
            Self::AutoMission => Some("[automission]"),
            Self::Tp => Some("[tp]"),
            Self::CrackOfDimension => Some("[crack of dimension]"),
            Self::BeastDungeonChallenge => Some("[beast dungeon challenge]"),
            Self::Assault => Some("[assault]"),
            Self::CosmoChallenge => Some("[cosmo challenge]"),
            Self::OperationHope => Some("[operation hope]"),
            Self::Other => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeekingGoal {
    pub item_id: i32,
    pub count: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClearGoal {
    pub sub_type: i32,
    pub dungeon_id: i32,
    pub difficulty: i32,
    pub param1: Option<i32>,
    pub param2: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HuntMonsterGoal {
    pub dungeon_id: i32,
    pub difficulty: i32,
    pub monster_id: i32,
    pub count: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HuntEnemyGoal {
    pub dungeon_id: i32,
    pub difficulty: i32,
    pub enemy_id: i32,
    pub enemy_type: i32,
    pub count: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestConditionData {
    Seeking(Vec<SeekingGoal>),
    MeetNpc {
        npc_id: i32,
        extra: Option<i32>,
    },
    ConditionUnderClear(ClearGoal),
    HuntMonster(Vec<HuntMonsterGoal>),
    HuntEnemy(Vec<HuntEnemyGoal>),
    ClearMap {
        map_id: i32,
        apc_id: Option<i32>,
    },
    Numeric {
        kind: ConditionKind,
        values: Vec<i32>,
    },
    Raw {
        raw_type: String,
        values: Vec<String>,
    },
}

impl Default for QuestConditionData {
    fn default() -> Self {
        Self::Raw {
            raw_type: String::new(),
            values: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct QuestCondition {
    pub kind: ConditionKind,
    pub raw_type: String,
    pub sub_type: Option<i32>,
    pub data: QuestConditionData,
    pub editable: bool,
    type_loc: Option<SectionLoc>,
    sub_type_loc: Option<SectionLoc>,
    data_loc: Option<SectionLoc>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RewardItem {
    Gold(i32),
    Item {
        id: i32,
        count: i32,
    },
    JobItem {
        id: i32,
        job: i32,
        grow_type: i32,
        count: i32,
    },
}

#[derive(Clone, Debug, Default)]
pub struct QuestRewards {
    pub kind: RewardKind,
    pub raw_type: String,
    pub type_omitted: bool,
    pub fixed: Vec<RewardItem>,
    pub special_values: Vec<i32>,
    pub selection: Vec<RewardItem>,
    pub editable: bool,
    pub can_edit_selection: bool,
    type_locs: Vec<SectionLoc>,
    fixed_loc: Option<SectionLoc>,
    selection_loc: Option<SectionLoc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum DropSourceKind {
    Monster,
    Enemy,
    Clear,
}

impl DropSourceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Monster => "怪物掉落",
            Self::Enemy => "敌人掉落",
            Self::Clear => "通关掉落",
        }
    }

    fn tag_names(self, korean: bool) -> (&'static str, &'static str) {
        match (self, korean) {
            (Self::Monster, true) => ("[몬스터 보상 아이템]", "[/몬스터 보상 아이템]"),
            (Self::Monster, false) => ("[monster reward item]", "[/monster reward item]"),
            (Self::Enemy, true) => ("[적 보상 아이템]", "[/적 보상 아이템]"),
            (Self::Enemy, false) => ("[enemy reward item]", "[/enemy reward item]"),
            (Self::Clear, true) => ("[클리어 보상 아이템]", "[/클리어 보상 아이템]"),
            (Self::Clear, false) => ("[clear reward item]", "[/clear reward item]"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestDropRow {
    pub source: DropSourceKind,
    pub enemy_id: i32,
    pub enemy_type: i32,
    pub dungeon_id: i32,
    pub difficulty: i32,
    pub item_id: i32,
    pub count: i32,
    pub rate: i32,
    pub max_owned: i32,
}

#[derive(Clone, Debug)]
struct SectionLoc {
    tag_span: Range<usize>,
    body_span: Option<Range<usize>>,
    full_span: Option<Range<usize>>,
    empty_insert_at: usize,
    close_same_line: bool,
    after_section: usize,
    korean_tag: bool,
    first_opcode: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestEdit {
    SetCondition {
        kind: ConditionKind,
        sub_type: Option<i32>,
        data: QuestConditionData,
    },
    SetRewards {
        kind: RewardKind,
        fixed: Vec<RewardItem>,
        special_values: Vec<i32>,
        selection: Vec<RewardItem>,
    },
    SetDrops {
        source: DropSourceKind,
        rows: Vec<QuestDropRow>,
    },
    SetAllDropRates(i32),
    SetPrerequisites(Vec<i32>),
}

/// Indices into the owning GameIndex's quests. Don't guess when two scripts
/// in the same registry claim the same ID.
#[derive(Default)]
pub struct QuestNode {
    pub entry: usize,
    pub previous: Vec<(i32, Option<usize>)>,
    pub next: Vec<usize>,
    pub relations: Vec<(i32, Option<usize>)>,
    pub collisions: Vec<(i32, Option<usize>)>,
}

pub(super) fn graph(
    entries: &[Entry],
    info: &HashMap<String, QuestSummary>,
) -> HashMap<String, QuestNode> {
    let mut lookup = HashMap::new();
    let mut global_lookup = HashMap::new();
    let mut nodes = HashMap::with_capacity(entries.len());
    for (i, e) in entries.iter().enumerate() {
        nodes.insert(
            e.path.clone(),
            QuestNode {
                entry: i,
                ..Default::default()
            },
        );
        if let Some(id) = e.id {
            lookup
                .entry((e.path.split('/').next(), id))
                .and_modify(|v| *v = None)
                .or_insert(Some(i));
            global_lookup
                .entry(id)
                .and_modify(|v| *v = None)
                .or_insert(Some(i));
        }
    }
    let resolve = |root: Option<&str>, id: i32| {
        lookup
            .get(&(root, id))
            .copied()
            .flatten()
            .or_else(|| global_lookup.get(&id).copied().flatten())
    };
    for (i, e) in entries.iter().enumerate() {
        let Some(q) = info.get(&e.path) else { continue };
        let root = e.path.split('/').next();
        let mut seen = HashSet::new();
        for &id in &q.prerequisites {
            if !seen.insert(id) {
                continue;
            }
            let from = resolve(root, id);
            nodes.get_mut(&e.path).unwrap().previous.push((id, from));
            if let Some(from) = from {
                nodes.get_mut(&entries[from].path).unwrap().next.push(i);
            }
        }
        seen.clear();
        for &id in &q.relations {
            if !seen.insert(id) {
                continue;
            }
            let target = resolve(root, id);
            nodes.get_mut(&e.path).unwrap().relations.push((id, target));
        }
        seen.clear();
        for &id in &q.collisions {
            if !seen.insert(id) {
                continue;
            }
            let target = resolve(root, id);
            nodes
                .get_mut(&e.path)
                .unwrap()
                .collisions
                .push((id, target));
        }
    }
    nodes
}

#[derive(Clone, Debug)]
pub struct QuestSummary {
    pub name: String,
    pub grade: usize,
    pub prerequisites: Vec<i32>,
    pub relations: Vec<i32>,
    pub collisions: Vec<i32>,
    pub npc: Option<i32>,
    pub complete_npc: Option<i32>,
    pub min_level: Option<i32>,
    pub max_level: Option<i32>,
    pub condition_kind: ConditionKind,
}

impl QuestSummary {
    pub fn load(source: &Source, path: &str) -> Option<Self> {
        (source.entry_size(path)? <= 2 * 1024 * 1024).then_some(())?;
        let raw = source.read_file(path);
        Self::from_bytes(source, path, &raw, None)
    }

    pub(crate) fn from_bytes(
        source: &Source,
        path: &str,
        raw: &[u8],
        nkpi_type: Option<i32>,
    ) -> Option<Self> {
        if raw.is_empty() || raw.len() > 2 * 1024 * 1024 {
            return None;
        }
        Some(Self::read(
            &Script::parse_with_type(source, path, raw, nkpi_type)?,
            source.effective_encoding(),
        ))
    }

    fn read(s: &Script, encoding: TextEncoding) -> Self {
        let preferred_parent = preferred_region_parent(encoding);
        let mut name: Option<&str> = None;
        let mut name_preferred = false;
        let mut grade_raw: Option<&str> = None;
        let mut grade_preferred = false;
        let mut prerequisites = Vec::new();
        let mut relations = Vec::new();
        let mut collisions = Vec::new();
        let mut npc = None;
        let mut complete_npc = None;
        let mut min_level = None;
        let mut max_level = None;
        let mut type_disc: Option<String> = None;
        let mut type_consistent = true;

        for sec in &s.sections {
            let parent = s.parent(sec).map(|p| p.name.as_str());
            let is_pref = parent.is_none() || parent == preferred_parent;
            let a = s.data(sec);
            match sec.name.as_str() {
                "name" => {
                    if let Some(text) = a
                        .first()
                        .and_then(Atom::text)
                        .filter(|t| !t.trim().is_empty())
                        && (name.is_none() || (is_pref && !name_preferred))
                    {
                        name = Some(text);
                        name_preferred = is_pref;
                    }
                    continue;
                }
                "grade" => {
                    if let Some(text) = a
                        .first()
                        .and_then(Atom::text)
                        .filter(|t| !t.trim().is_empty())
                        && (grade_raw.is_none() || (is_pref && !grade_preferred))
                    {
                        grade_raw = Some(text);
                        grade_preferred = is_pref;
                    }
                    continue;
                }
                _ => {}
            }
            if !is_active_region(s, sec, encoding) {
                continue;
            }
            match sec.name.as_str() {
                "pre required quest" => {
                    for id in a.iter().filter_map(Atom::int).filter(|&id| id >= 0) {
                        prerequisites.push(id);
                    }
                }
                "relation quest" => {
                    for id in a.iter().filter_map(Atom::int).filter(|&id| id >= 0) {
                        relations.push(id);
                    }
                }
                "collision quest" => {
                    for id in a.iter().filter_map(Atom::int).filter(|&id| id >= 0) {
                        collisions.push(id);
                    }
                }
                "npc index" if npc.is_none() => {
                    npc = a.first().and_then(Atom::int);
                }
                "complete npc index" if complete_npc.is_none() => {
                    complete_npc = a.first().and_then(Atom::int);
                }
                "level" if min_level.is_none() && a.len() == 2 => {
                    min_level = a[0].int();
                    max_level = a[1].int();
                }
                "type" if type_consistent => {
                    if let [v] = a {
                        let disc = discriminator(v.text().unwrap_or_default());
                        if disc.is_empty() {
                            type_consistent = false;
                        } else if let Some(prev) = &type_disc {
                            if prev != &disc {
                                type_consistent = false;
                            }
                        } else {
                            type_disc = Some(disc);
                        }
                    } else {
                        type_consistent = false;
                    }
                }
                _ => {}
            }
        }

        let condition_kind = if type_consistent {
            type_disc
                .as_deref()
                .map(ConditionKind::from_disc)
                .unwrap_or(ConditionKind::Other)
        } else {
            ConditionKind::Other
        };
        Self {
            name: name.unwrap_or_default().to_owned(),
            grade: grade_index(grade_raw.unwrap_or_default()),
            prerequisites,
            relations,
            collisions,
            npc,
            complete_npc,
            min_level,
            max_level,
            condition_kind,
        }
    }
}

fn grade_index(raw: &str) -> usize {
    match raw
        .trim()
        .trim_matches(['[', ']'])
        .to_ascii_lowercase()
        .as_str()
    {
        "epic" | "에픽" => 1,
        "episode" => 2,
        "side" => 3,
        "sub" => 4,
        "common unique" | "일반유니크" | "character" => 5,
        "mission" => 6,
        "automission" => 7,
        "daily" | "special daily" | "daily special" | "daily random" | "daily mission"
        | "auto daily mission" => 8,
        "normaly repeat" | "repeat" | "일반반복" => 9,
        "circle" => 10,
        "achievement" => 11,
        "account achievement" => 12,
        "title" => 13,
        "challenge" => 14,
        "urgent" => 15,
        "training" | "training_usa" => 16,
        "special" | "season event" => 17,
        "guide" => 18,
        "110lv growth guide" => 19,
        "dungeon and life" | "dungeon and life normal" => 20,
        "hidden" => 21,
        "invisible" => 22,
        "crack" => 23,
        "assault" => 24,
        "op hope mission" => 25,
        "realization" | "realzation" => 26,
        "proof" => 27,
        "lvacc" => 28,
        "returnee" => 29,
        "system" => 30,
        "wedding" => 31,
        "blackhole" => 32,
        "ancient" => 33,
        "requiem" => 34,
        "anton" => 35,
        "schedule" => 36,
        _ => OTHER_GRADE,
    }
}

fn preferred_region_parent(encoding: TextEncoding) -> Option<&'static str> {
    match encoding {
        TextEncoding::JP => Some("for japan"),
        TextEncoding::KR => Some("for korea"),
        TextEncoding::CN => Some("for china"),
        TextEncoding::TW => Some("for taiwan"),
        _ => None,
    }
}

fn is_active_region(s: &Script, sec: &Section, encoding: TextEncoding) -> bool {
    let mut cur = s.parent(sec);
    let preferred = preferred_region_parent(encoding)
        .filter(|&pref| s.sections.iter().any(|cand| cand.name == pref))
        .or_else(|| {
            s.sections
                .iter()
                .find(|cand| cand.name.starts_with("for "))
                .map(|cand| cand.name.as_str())
        });
    while let Some(parent) = cur {
        if parent.name.starts_with("for ") {
            return preferred == Some(parent.name.as_str());
        }
        cur = s.parent(parent);
    }
    true
}

fn quest_string<'a>(s: &'a Script, name: &str, encoding: TextEncoding) -> Option<&'a str> {
    let preferred_parent = preferred_region_parent(encoding);
    let mut fallback = None;
    for sec in s.sections.iter().filter(|sec| sec.name == name) {
        let Some(text) = s
            .data(sec)
            .first()
            .and_then(Atom::text)
            .filter(|t| !t.trim().is_empty())
        else {
            continue;
        };
        let parent = s.parent(sec).map(|p| p.name.as_str());
        if parent.is_none() || parent == preferred_parent {
            return Some(text);
        }
        if fallback.is_none() {
            fallback = Some(text);
        }
    }
    fallback
}

fn consistent_discriminator(s: &Script, tag: &str, encoding: TextEncoding) -> Option<String> {
    let mut found: Option<String> = None;
    for sec in s
        .sections
        .iter()
        .filter(|sec| sec.name == tag && is_active_region(s, sec, encoding))
    {
        let a = s.data(sec);
        let [v] = a else {
            return None;
        };
        let disc = discriminator(v.text().unwrap_or_default());
        if disc.is_empty() {
            return None;
        }
        if let Some(prev) = &found {
            if prev != &disc {
                return None;
            }
        } else {
            found = Some(disc);
        }
    }
    found
}

fn parse_reward_stream(atoms: &[Atom]) -> Option<Vec<RewardItem>> {
    let mut items = Vec::new();
    let mut i = 0;
    while i < atoms.len() {
        let id = atoms[i].int()?;
        if atoms
            .get(i + 1)
            .and_then(Atom::text)
            .is_some_and(|t| t.eq_ignore_ascii_case("[job]") || t == "[직업]" || t == "직업")
        {
            let job = atoms.get(i + 2)?.int()?;
            let grow_type = atoms.get(i + 3)?.int()?;
            let count = atoms.get(i + 4)?.int()?;
            items.push(RewardItem::JobItem {
                id,
                job,
                grow_type,
                count,
            });
            i += 5;
        } else {
            let count = atoms.get(i + 1)?.int()?;
            if id == 0 {
                items.push(RewardItem::Gold(count));
            } else {
                items.push(RewardItem::Item { id, count });
            }
            i += 2;
        }
    }
    Some(items)
}

#[derive(Clone, Debug, Default)]
pub struct Quest {
    pub name: String,
    pub grade: usize,
    pub difficulty: Option<String>,
    pub job: Option<String>,
    pub grow_type: Option<i32>,
    pub target_characters: Vec<(String, i32, i32)>,
    pub job_change: Option<i32>,
    pub cant_giveup: bool,
    pub is_event: bool,
    pub ignore_level_exp: bool,
    pub depend_message: String,
    pub condition_message: String,
    pub solve_message: String,
    pub npc: Option<i32>,
    pub complete_npc: Option<i32>,
    pub min_level: Option<i32>,
    pub max_level: Option<i32>,
    pub gold_multiple: Option<i32>,
    pub quest_point: Option<i32>,
    pub fame_value: Option<i32>,
    pub prerequisites: Vec<i32>,
    pub relations: Vec<i32>,
    pub collisions: Vec<i32>,
    pub depend_give_items: Vec<(i32, i32)>,
    pub condition: QuestCondition,
    pub rewards: QuestRewards,
    pub drops: Vec<QuestDropRow>,
    pub basic_fields: Vec<NumberField>,
    pub fields: Vec<NumberField>,
    pub items: Vec<(i32, &'static str)>,
    pub partial: bool,
    pub prerequisites_editable: bool,
    levels: Option<usize>,
    prereq_locs: Vec<SectionLoc>,
    prereq_anchor: Option<usize>,
    drop_locs: HashMap<u8, Option<SectionLoc>>,
    drop_anchor: Option<usize>,
    korean_script: bool,
}

impl Quest {
    pub fn can_edit_drops(&self, source: DropSourceKind) -> bool {
        match self.drop_locs.get(&drop_key(source)) {
            Some(Some(_)) => true,
            Some(None) => false,
            None => self.drop_anchor.is_some(),
        }
    }

    pub fn can_edit_all_drops(&self) -> bool {
        !self.drops.is_empty()
            && self
                .drops
                .iter()
                .all(|d| matches!(self.drop_locs.get(&drop_key(d.source)), Some(Some(_))))
    }

    pub fn can_clear_prerequisites(&self) -> bool {
        !self.prereq_locs.is_empty()
    }

    pub(super) fn read(s: &Script, raw: &[u8], is_classic: bool, encoding: TextEncoding) -> Self {
        let mut q = Self {
            name: quest_string(s, "name", encoding)
                .unwrap_or_default()
                .to_owned(),
            grade: grade_index(quest_string(s, "grade", encoding).unwrap_or_default()),
            difficulty: quest_string(s, "difficulty", encoding).map(str::to_owned),
            job: quest_string(s, "job", encoding).map(str::to_owned),
            grow_type: s.field("grow type").first().and_then(Atom::int),
            job_change: s.field("job change quest").first().and_then(Atom::int),
            cant_giveup: s
                .field("cant giveup")
                .first()
                .and_then(Atom::int)
                .is_some_and(|v| v != 0),
            is_event: s
                .field("event")
                .first()
                .and_then(Atom::int)
                .is_some_and(|v| v != 0),
            ignore_level_exp: s
                .field("ignore quest level 4 exp")
                .first()
                .and_then(Atom::int)
                .is_some_and(|v| v != 0),
            depend_message: quest_string(s, "depend message", encoding)
                .unwrap_or_default()
                .replace("\\n", "\n"),
            condition_message: quest_string(s, "condition message", encoding)
                .unwrap_or_default()
                .replace("\\n", "\n"),
            solve_message: quest_string(s, "solve message", encoding)
                .unwrap_or_default()
                .replace("\\n", "\n"),
            ..Self::default()
        };

        let make_loc = |sec: &Section| section_loc(s, raw, sec, is_classic);
        let read_type = |a: &[Atom]| match a {
            [v] => discriminator(v.text().unwrap_or_default()),
            _ => String::new(),
        };

        let type_disc = consistent_discriminator(s, "type", encoding).unwrap_or_default();
        let reward_disc_opt = consistent_discriminator(s, "reward type", encoding);
        let reward_has_tag = s
            .sections
            .iter()
            .any(|sec| sec.name == "reward type" && is_active_region(s, sec, encoding));
        let reward_disc = match &reward_disc_opt {
            Some(disc) => disc.clone(),
            None if !reward_has_tag => "item".into(),
            None => String::new(),
        };

        q.condition.raw_type = s
            .sections
            .iter()
            .find(|sec| sec.name == "type" && is_active_region(s, sec, encoding))
            .and_then(|sec| s.data(sec).first())
            .and_then(Atom::text)
            .unwrap_or_default()
            .to_owned();
        q.condition.kind = ConditionKind::from_disc(&type_disc);
        q.condition.sub_type = s
            .sections
            .iter()
            .find(|sec| sec.name == "sub type" && is_active_region(s, sec, encoding))
            .and_then(|sec| s.data(sec).first())
            .and_then(Atom::int);

        q.rewards.raw_type = s
            .sections
            .iter()
            .find(|sec| sec.name == "reward type" && is_active_region(s, sec, encoding))
            .and_then(|sec| s.data(sec).first())
            .and_then(Atom::text)
            .unwrap_or_default()
            .to_owned();
        q.rewards.type_omitted = !reward_has_tag;
        q.rewards.kind = if reward_has_tag && reward_disc.is_empty() {
            RewardKind::Other
        } else {
            RewardKind::from_disc(&reward_disc)
        };

        let mut kind = type_disc;
        let mut reward = reward_disc;
        let mut int_data_count = 0usize;
        let mut reward_int_count = 0usize;
        let mut reward_sel_count = 0usize;
        let mut type_count = 0usize;
        let mut sub_type_count = 0usize;
        let mut drop_section_counts = [0usize; 3];
        let mut seen_int_data = false;
        let mut seen_reward_data = false;
        let mut cond_parse_failed = false;
        let mut reward_parse_failed = false;
        let mut fallback_anchor: Option<usize> = None;

        for sec in &s.sections {
            if !is_active_region(s, sec, encoding) {
                continue;
            }
            let a = s.data(sec);
            let tag = sec.name.as_str();
            let numeric = a.iter().all(|v| v.int().is_some());
            let loc = make_loc(sec);
            q.korean_script |= loc.korean_tag;

            match tag {
                "type" => {
                    fallback_anchor.get_or_insert(loc.after_section);
                    type_count += 1;
                    if type_count == 1 {
                        q.condition.type_loc = Some(loc);
                    } else {
                        q.condition.type_loc = None;
                    }
                    kind = read_type(a);
                }
                "sub type" => {
                    sub_type_count += 1;
                    if sub_type_count == 1 {
                        q.condition.sub_type_loc = Some(loc);
                        q.condition.sub_type = a.first().and_then(Atom::int);
                    } else {
                        q.condition.sub_type_loc = None;
                    }
                }
                "reward type" => {
                    q.rewards.type_locs.push(loc);
                    let next = read_type(a);
                    if !next.is_empty() {
                        reward = next;
                    }
                }
                "npc index" if numeric && a.len() == 1 && q.npc.is_none() => {
                    fallback_anchor = Some(loc.after_section);
                    q.npc = a[0].int();
                    q.add_basic("接取 NPC", &a[0], -1, i32::MAX);
                }
                "complete npc index" if numeric && a.len() == 1 && q.complete_npc.is_none() => {
                    fallback_anchor = Some(loc.after_section);
                    q.complete_npc = a[0].int();
                    q.add_basic("交付 NPC", &a[0], -1, i32::MAX);
                }
                "job" | "grade" => {
                    fallback_anchor.get_or_insert(loc.after_section);
                }
                "level" if numeric && a.len() == 2 && q.levels.is_none() => {
                    q.min_level = a[0].int();
                    q.max_level = a[1].int();
                    if q.fields.len() + 2 <= MAX_FORM_FIELDS {
                        q.levels = Some(q.fields.len());
                    }
                    q.prereq_anchor = Some(loc.after_section);
                    q.drop_anchor.get_or_insert(loc.after_section);
                    q.add_basic("最低等级", &a[0], 0, i32::MAX);
                    q.add_basic("最高等级", &a[1], -1, i32::MAX);
                }
                "level" => {
                    q.partial |= !a.is_empty();
                }
                "gold multiple" if numeric && a.len() == 1 && q.gold_multiple.is_none() => {
                    q.gold_multiple = a[0].int();
                    q.add_basic("金币倍率", &a[0], 0, i32::MAX);
                }
                "quest point" if numeric && a.len() == 1 && q.quest_point.is_none() => {
                    q.quest_point = a[0].int();
                    q.add_basic("任务点数 (QP)", &a[0], 0, i32::MAX);
                }
                "fame value" if numeric && a.len() == 1 && q.fame_value.is_none() => {
                    q.fame_value = a[0].int();
                    q.add_basic("名望要求", &a[0], 0, i32::MAX);
                }
                "pre required quest" => {
                    q.prereq_locs.push(loc.clone());
                    q.drop_anchor = Some(loc.after_section);
                    for id in a.iter().filter_map(Atom::int).filter(|&id| id >= 0) {
                        if !q.prerequisites.contains(&id) {
                            q.prerequisites.push(id);
                        }
                    }
                }
                "relation quest" => {
                    for id in a.iter().filter_map(Atom::int).filter(|&id| id >= 0) {
                        if !q.relations.contains(&id) {
                            q.relations.push(id);
                        }
                    }
                }
                "collision quest" => {
                    for id in a.iter().filter_map(Atom::int).filter(|&id| id >= 0) {
                        if !q.collisions.contains(&id) {
                            q.collisions.push(id);
                        }
                    }
                }
                "target character" => {
                    for chunk in a.as_chunks::<3>().0 {
                        if let (Some(job), Some(grow), Some(awake)) =
                            (chunk[0].text(), chunk[1].int(), chunk[2].int())
                        {
                            q.target_characters.push((job.to_owned(), grow, awake));
                        }
                    }
                }
                "depend give item" if numeric && a.len().is_multiple_of(2) => {
                    for pair in a.as_chunks::<2>().0 {
                        let id = pair[0].int().unwrap();
                        let count = pair[1].int().unwrap();
                        if id > 0 {
                            q.depend_give_items.push((id, count));
                            q.items.push((id, "接取赠送"));
                        }
                    }
                }
                "monster reward item" | "enemy reward item" | "clear reward item" => {
                    let (source_kind, slot, stride) = match tag {
                        "monster reward item" => (DropSourceKind::Monster, 0, 7),
                        "enemy reward item" => (DropSourceKind::Enemy, 1, 8),
                        _ => (DropSourceKind::Clear, 2, 6),
                    };
                    drop_section_counts[slot] += 1;
                    let key = drop_key(source_kind);
                    if !numeric || !a.len().is_multiple_of(stride) {
                        q.drop_locs.insert(key, None);
                        q.partial |= !a.is_empty();
                        continue;
                    }
                    if drop_section_counts[slot] == 1 {
                        q.drop_locs.insert(key, Some(loc));
                    } else {
                        q.drop_locs.insert(key, None);
                    }
                    for row in a.chunks_exact(stride) {
                        let (drop, role, offset) = match stride {
                            6 => (
                                QuestDropRow {
                                    source: DropSourceKind::Clear,
                                    enemy_id: 0,
                                    enemy_type: 0,
                                    dungeon_id: row[0].int().unwrap(),
                                    difficulty: row[1].int().unwrap(),
                                    item_id: row[2].int().unwrap(),
                                    count: row[3].int().unwrap(),
                                    rate: row[4].int().unwrap(),
                                    max_owned: row[5].int().unwrap(),
                                },
                                "通关掉落",
                                2,
                            ),
                            7 => {
                                q.add("掉落敌人 ID", &row[0], 0, i32::MAX);
                                q.add("掉落概率 %", &row[5], 0, 100);
                                q.add("获得上限", &row[6], -1, i32::MAX);
                                (
                                    QuestDropRow {
                                        source: DropSourceKind::Monster,
                                        enemy_id: row[0].int().unwrap(),
                                        enemy_type: 1,
                                        dungeon_id: row[1].int().unwrap(),
                                        difficulty: row[2].int().unwrap(),
                                        item_id: row[3].int().unwrap(),
                                        count: row[4].int().unwrap(),
                                        rate: row[5].int().unwrap(),
                                        max_owned: row[6].int().unwrap(),
                                    },
                                    "任务掉落",
                                    3,
                                )
                            }
                            _ => {
                                q.add("掉落敌人 ID", &row[0], 0, i32::MAX);
                                q.add("掉落概率 %", &row[6], 0, 100);
                                q.add("获得上限", &row[7], -1, i32::MAX);
                                (
                                    QuestDropRow {
                                        source: DropSourceKind::Enemy,
                                        enemy_id: row[0].int().unwrap(),
                                        enemy_type: row[1].int().unwrap(),
                                        dungeon_id: row[2].int().unwrap(),
                                        difficulty: row[3].int().unwrap(),
                                        item_id: row[4].int().unwrap(),
                                        count: row[5].int().unwrap(),
                                        rate: row[6].int().unwrap(),
                                        max_owned: row[7].int().unwrap(),
                                    },
                                    "任务掉落",
                                    4,
                                )
                            }
                        };
                        let id = drop.item_id;
                        if id > 0 {
                            q.items.push((id, role));
                            q.add(&format!("{role} ID"), &row[offset], 1, i32::MAX);
                            q.add(&format!("{role}数量"), &row[offset + 1], 1, i32::MAX);
                        }
                        q.drops.push(drop);
                    }
                }
                "int data" => {
                    int_data_count += 1;
                    if int_data_count == 1 {
                        q.condition.data_loc = Some(loc);
                    } else {
                        q.condition.data_loc = None;
                    }
                    seen_int_data = true;
                    let cond_kind = ConditionKind::from_disc(&kind);
                    q.condition.kind = cond_kind;
                    if !numeric {
                        if !a.is_empty() {
                            q.partial = true;
                            cond_parse_failed = true;
                            q.condition.data = QuestConditionData::Raw {
                                raw_type: q.condition.raw_type.clone(),
                                values: a.iter().map(Atom::label).collect(),
                            };
                        }
                        continue;
                    }
                    let nums: Vec<i32> = a.iter().filter_map(Atom::int).collect();
                    match cond_kind {
                        ConditionKind::Seeking => {
                            if !a.len().is_multiple_of(2) {
                                q.partial = true;
                                cond_parse_failed = true;
                                q.condition.data = QuestConditionData::Raw {
                                    raw_type: q.condition.raw_type.clone(),
                                    values: a.iter().map(Atom::label).collect(),
                                };
                                continue;
                            }
                            let mut goals = Vec::with_capacity(a.len() / 2);
                            for row in a.as_chunks::<2>().0 {
                                let id = row[0].int().unwrap();
                                let count = row[1].int().unwrap();
                                goals.push(SeekingGoal { item_id: id, count });
                                if id > 0 {
                                    q.items.push((id, "任务需求"));
                                    q.add("任务需求 ID", &row[0], 1, i32::MAX);
                                    q.add("任务需求数量", &row[1], 1, i32::MAX);
                                } else if id == 0 {
                                    q.add("交付金币", &row[1], 0, i32::MAX);
                                }
                            }
                            q.condition.data = QuestConditionData::Seeking(goals);
                        }
                        ConditionKind::MeetNpc if matches!(a.len(), 1 | 2) => {
                            let npc_id = nums[0];
                            let extra = nums.get(1).copied();
                            q.condition.data = QuestConditionData::MeetNpc { npc_id, extra };
                            q.add("对话 NPC", &a[0], -1, i32::MAX);
                        }
                        ConditionKind::ConditionUnderClear if (2..=4).contains(&a.len()) => {
                            let sub = q.condition.sub_type.unwrap_or(6);
                            let (p1_label, p2_label) = clear_sub_type_params(sub);
                            q.add("目标副本 ID", &a[0], -10, i32::MAX);
                            q.add("副本难度", &a[1], -1, 10);
                            if let Some(atom) = a.get(2) {
                                q.add(p1_label.unwrap_or("条件参数 1"), atom, -1, i32::MAX);
                            }
                            if let Some(atom) = a.get(3) {
                                q.add(p2_label.unwrap_or("条件参数 2"), atom, -1, i32::MAX);
                            }
                            q.condition.data = QuestConditionData::ConditionUnderClear(ClearGoal {
                                sub_type: sub,
                                dungeon_id: nums[0],
                                difficulty: nums[1],
                                param1: nums.get(2).copied(),
                                param2: nums.get(3).copied(),
                            });
                        }
                        ConditionKind::HuntMonster if a.len().is_multiple_of(4) => {
                            let mut goals = Vec::with_capacity(a.len() / 4);
                            for row in a.as_chunks::<4>().0 {
                                goals.push(HuntMonsterGoal {
                                    dungeon_id: row[0].int().unwrap(),
                                    difficulty: row[1].int().unwrap(),
                                    monster_id: row[2].int().unwrap(),
                                    count: row[3].int().unwrap(),
                                });
                                q.add("击杀怪物 ID", &row[2], 1, i32::MAX);
                                q.add("击杀数量", &row[3], 1, i32::MAX);
                            }
                            q.condition.data = QuestConditionData::HuntMonster(goals);
                        }
                        ConditionKind::HuntMonster if a.len() == 5 && nums[0] < 0 => {
                            // Urgent quest template (e.g. -2 19 0 -3 1)
                            q.condition.data = QuestConditionData::Numeric {
                                kind: ConditionKind::HuntMonster,
                                values: nums,
                            };
                        }
                        ConditionKind::HuntEnemy if a.len().is_multiple_of(5) => {
                            let mut goals = Vec::with_capacity(a.len() / 5);
                            for row in a.as_chunks::<5>().0 {
                                goals.push(HuntEnemyGoal {
                                    dungeon_id: row[0].int().unwrap(),
                                    difficulty: row[1].int().unwrap(),
                                    enemy_id: row[2].int().unwrap(),
                                    enemy_type: row[3].int().unwrap(),
                                    count: row[4].int().unwrap(),
                                });
                                q.add("击杀敌人 ID", &row[2], -1, i32::MAX);
                                q.add("击杀数量", &row[4], 1, i32::MAX);
                            }
                            q.condition.data = QuestConditionData::HuntEnemy(goals);
                        }
                        ConditionKind::ClearMap if matches!(a.len(), 1 | 2) => {
                            q.add("目标地图 ID", &a[0], 0, i32::MAX);
                            if let Some(apc) = a.get(1) {
                                q.add("同行 APC ID", apc, 0, i32::MAX);
                            }
                            q.condition.data = QuestConditionData::ClearMap {
                                map_id: nums[0],
                                apc_id: nums.get(1).copied(),
                            };
                        }
                        ConditionKind::PvpRank
                        | ConditionKind::ClearQuest
                        | ConditionKind::ClearQuestByGrade
                        | ConditionKind::CustomQuest
                        | ConditionKind::DisjointItem
                        | ConditionKind::GetScore
                        | ConditionKind::PowerwarPoint
                        | ConditionKind::Mobile
                        | ConditionKind::QuestAccept
                        | ConditionKind::UseItem
                        | ConditionKind::EquippedItem
                        | ConditionKind::AmplifyItem
                        | ConditionKind::GetItem
                        | ConditionKind::SeekAndMeetNpc
                        | ConditionKind::ComboSuccess
                        | ConditionKind::CheckTime
                        | ConditionKind::LevelUp
                        | ConditionKind::MeetApc
                        | ConditionKind::PvpMatch
                        | ConditionKind::EventAction
                        | ConditionKind::ClearDungeon
                        | ConditionKind::ReachRange
                        | ConditionKind::UseSkill
                        | ConditionKind::LookCinematic
                        | ConditionKind::AccountAchievement
                        | ConditionKind::Question
                        | ConditionKind::RaidPhaseClear
                        | ConditionKind::PlayOnly
                        | ConditionKind::CombatChallenge
                        | ConditionKind::Advancement
                        | ConditionKind::EquipmentSystem
                        | ConditionKind::LegionClear
                        | ConditionKind::EnterMap => {
                            q.condition.data = QuestConditionData::Numeric {
                                kind: cond_kind,
                                values: nums,
                            };
                        }
                        _ => {
                            if !a.is_empty() {
                                q.partial = true;
                                cond_parse_failed = true;
                                q.condition.data = QuestConditionData::Raw {
                                    raw_type: q.condition.raw_type.clone(),
                                    values: a.iter().map(Atom::label).collect(),
                                };
                            }
                        }
                    }
                }
                "reward int data" | "reward selection int data" => {
                    let is_selection = tag == "reward selection int data";
                    if is_selection {
                        reward_sel_count += 1;
                        if reward_sel_count == 1 {
                            q.rewards.selection_loc = Some(loc);
                        } else {
                            q.rewards.selection_loc = None;
                        }
                    } else {
                        seen_reward_data = true;
                        reward_int_count += 1;
                        if reward_int_count == 1 {
                            q.rewards.fixed_loc = Some(loc);
                        } else {
                            q.rewards.fixed_loc = None;
                        }
                    }
                    let rkind = if reward_has_tag && reward.is_empty() {
                        RewardKind::Other
                    } else {
                        RewardKind::from_disc(&reward)
                    };
                    if !is_selection {
                        q.rewards.kind = rkind;
                    }
                    let role = if is_selection {
                        "可选奖励"
                    } else if rkind == RewardKind::Title {
                        "称号奖励"
                    } else {
                        "任务奖励"
                    };

                    if is_selection && rkind == RewardKind::EventCreatureEvolution && numeric {
                        // Special event evolution table: pairs of (creature_id, target_id)
                        q.rewards
                            .special_values
                            .extend(a.iter().filter_map(Atom::int));
                    } else if !is_selection
                        && rkind == RewardKind::CircleDungeon
                        && numeric
                        && a.len() == 1
                    {
                        q.rewards.special_values = a.iter().filter_map(Atom::int).collect();
                    } else if is_selection || rkind.uses_item_stream() {
                        if let Some(stream) = parse_reward_stream(a) {
                            let mut idx = 0usize;
                            for entry in &stream {
                                match *entry {
                                    RewardItem::Gold(_) => {
                                        if !is_selection {
                                            q.add("金币奖励", &a[idx + 1], 0, i32::MAX);
                                        }
                                        idx += 2;
                                    }
                                    RewardItem::Item { id, .. } => {
                                        if id > 0 {
                                            q.items.push((id, role));
                                            q.add(&format!("{role} ID"), &a[idx], 1, i32::MAX);
                                            q.add(&format!("{role}数量"), &a[idx + 1], 1, i32::MAX);
                                        }
                                        idx += 2;
                                    }
                                    RewardItem::JobItem { id, .. } => {
                                        if id > 0 {
                                            q.items.push((id, role));
                                            q.add(&format!("{role} ID"), &a[idx], 1, i32::MAX);
                                            q.add(&format!("{role}数量"), &a[idx + 4], 1, i32::MAX);
                                        }
                                        idx += 5;
                                    }
                                }
                            }
                            if is_selection {
                                q.rewards.selection = stream;
                            } else {
                                q.rewards.fixed = stream;
                            }
                        } else if !a.is_empty() {
                            q.partial = true;
                            reward_parse_failed = true;
                        }
                    } else if numeric {
                        q.rewards.special_values = a.iter().filter_map(Atom::int).collect();
                        if a.len() == 1 {
                            q.add(rkind.label(), &a[0], -1, i32::MAX);
                        }
                    } else if !a.is_empty() {
                        q.partial = true;
                        reward_parse_failed = true;
                    }
                }
                _ => {}
            }
        }

        // If the quest had [type] `[quest accept]` without [int data], keep clean condition data.
        if !seen_int_data && q.condition.kind == ConditionKind::QuestAccept {
            q.condition.data = QuestConditionData::Numeric {
                kind: ConditionKind::QuestAccept,
                values: Vec::new(),
            };
        }

        if q.prereq_anchor.is_none() {
            q.prereq_anchor = fallback_anchor;
        }
        if q.drop_anchor.is_none() {
            q.drop_anchor = q.prereq_anchor.or(fallback_anchor);
        }

        q.condition.editable = q.condition.type_loc.is_some()
            && q.condition.data_loc.is_some()
            && !cond_parse_failed
            && sub_type_count <= 1
            && int_data_count == 1
            && type_count == 1;
        q.rewards.editable = seen_reward_data
            && !reward_parse_failed
            && reward_int_count == 1
            && reward_sel_count <= 1
            && (!reward_has_tag || !q.rewards.type_locs.is_empty());
        q.rewards.can_edit_selection = q.rewards.editable
            && (q.rewards.selection_loc.is_some() || q.rewards.fixed_loc.is_some());
        q.prerequisites_editable =
            q.prereq_locs.len() <= 1 && (q.prereq_locs.len() == 1 || q.prereq_anchor.is_some());

        q
    }

    fn add_basic(&mut self, label: &str, a: &Atom, min: i32, max: i32) {
        if self.fields.len() >= MAX_FORM_FIELDS {
            self.partial = true;
        } else if let Some(field) = NumberField::int(label, a, min, max) {
            self.basic_fields.push(field.clone());
            self.fields.push(field);
        }
    }

    fn add(&mut self, label: &str, a: &Atom, min: i32, max: i32) {
        if self.fields.len() >= MAX_FORM_FIELDS {
            self.partial = true;
        } else if let Some(field) = NumberField::int(label, a, min, max) {
            self.fields.push(field);
        }
    }

    pub(super) fn validate(&self, edits: &[(&NumberField, &str)]) -> Result<(), String> {
        if let Some(i) = self.levels {
            let value = |f: &NumberField| {
                edits
                    .iter()
                    .find(|(field, _)| *field == f)
                    .map_or(f.value.as_str(), |(_, v)| *v)
                    .trim()
                    .parse::<i32>()
                    .unwrap_or_default()
            };
            let (lo, hi) = (value(&self.fields[i]), value(&self.fields[i + 1]));
            if hi > 0 && lo > hi {
                return Err("最低等级不能高于最高等级".into());
            }
        }
        Ok(())
    }
}

fn drop_key(source: DropSourceKind) -> u8 {
    match source {
        DropSourceKind::Monster => 0,
        DropSourceKind::Enemy => 1,
        DropSourceKind::Clear => 2,
    }
}

fn classic_text_token_start(raw: &[u8], opcode_at: usize) -> usize {
    if opcode_at >= 7 && raw[opcode_at] == 10 && raw[opcode_at - 5] == 9 {
        opcode_at - 5
    } else {
        opcode_at
    }
}

fn atom_full_start(script: &Script, raw: &[u8], index: usize, is_classic: bool) -> usize {
    let atom = &script.atoms[index];
    if script.text.is_some() {
        atom.span.start
    } else if is_classic {
        classic_text_token_start(raw, atom.span.start - 1)
    } else {
        atom.span.start - 1
    }
}

fn line_end_after(text: &str, pos: usize) -> usize {
    let tail = &text[pos..];
    tail.find(['\r', '\n']).map_or(text.len(), |rel| pos + rel)
}

fn contains_hangul(s: &str) -> bool {
    s.chars().any(|c| {
        ('\u{AC00}'..='\u{D7A3}').contains(&c)
            || ('\u{1100}'..='\u{11FF}').contains(&c)
            || ('\u{3130}'..='\u{318F}').contains(&c)
    })
}

fn format_disc_for_script(base: &str, korean: bool, raw_existing: &str) -> String {
    if korean && raw_existing.trim().starts_with('[') && !base.starts_with('[') {
        format!("[{base}]")
    } else {
        base.to_owned()
    }
}

fn section_loc(s: &Script, raw: &[u8], sec: &Section, is_classic: bool) -> SectionLoc {
    let tag_atom = &s.atoms[sec.tag];
    let tag_start = atom_full_start(s, raw, sec.tag, is_classic);
    let tag_span = tag_start..tag_atom.span.end;
    let raw_tag_label = tag_atom.label();
    let korean_tag = contains_hangul(&raw_tag_label);
    let first_opcode = if s.text.is_none() && !sec.direct.is_empty() {
        raw.get(s.atoms[sec.direct.start].span.start - 1).copied()
    } else {
        None
    };

    let body_span = (!sec.direct.is_empty()).then(|| {
        let start = atom_full_start(s, raw, sec.direct.start, is_classic);
        let end = s.atoms[sec.direct.end - 1].span.end;
        start..end
    });

    if let Some(text) = &s.text {
        let (empty_insert_at, close_same_line) = if let Some(close) = sec.close {
            let close_start = s.atoms[close].span.start;
            let between = &text[tag_atom.span.end..close_start];
            let same_line = !between.contains(['\r', '\n']);
            if same_line {
                (close_start, true)
            } else {
                (tag_atom.span.end, false)
            }
        } else {
            (tag_atom.span.end, false)
        };
        let tail_pos = sec
            .close
            .map(|close| s.atoms[close].span.end)
            .or_else(|| body_span.as_ref().map(|r| r.end))
            .unwrap_or(tag_atom.span.end);
        let next_atom_idx = sec.close.map(|c| c + 1).unwrap_or(sec.direct.end);
        let has_inline_sibling = s.atoms.get(next_atom_idx).is_some_and(|next| {
            next.span.start >= tail_pos && !text[tail_pos..next.span.start].contains(['\r', '\n'])
        });
        let after_section = if has_inline_sibling {
            tail_pos
        } else {
            line_end_after(text, tail_pos)
        };
        let full_span = sec.close.map(|_| {
            let line_start = text[..tag_span.start].rfind('\n').map_or(0, |i| i + 1);
            let can_drop_line = text[line_start..tag_span.start]
                .bytes()
                .all(|b| b == b' ' || b == b'\t')
                && !has_inline_sibling;
            if can_drop_line {
                let mut end = after_section;
                if text[end..].starts_with("\r\n") {
                    end += 2;
                } else if text[end..].starts_with('\n') {
                    end += 1;
                }
                line_start..end
            } else {
                tag_span.start..after_section
            }
        });
        SectionLoc {
            tag_span,
            body_span,
            full_span,
            empty_insert_at,
            close_same_line,
            after_section,
            korean_tag,
            first_opcode,
        }
    } else {
        let empty_insert_at = tag_atom.span.end;
        let after_section = sec
            .close
            .map(|close| s.atoms[close].span.end)
            .or_else(|| body_span.as_ref().map(|r| r.end))
            .unwrap_or(tag_atom.span.end);
        let full_span = sec.close.map(|_| tag_span.start..after_section);
        SectionLoc {
            tag_span,
            body_span,
            full_span,
            empty_insert_at,
            close_same_line: false,
            after_section,
            korean_tag,
            first_opcode,
        }
    }
}

#[derive(Clone, Debug)]
enum QuestToken {
    Int(i32),
    Str(String),
}

impl Document {
    pub(crate) fn encode_quest(
        &self,
        source: &Source,
        edit: &QuestEdit,
    ) -> Result<Vec<u8>, String> {
        self.check_writable(source)?;
        let Detail::Quest(q) = &self.detail else {
            return Err("当前条目不是任务脚本".into());
        };
        let newline = self
            .text
            .as_deref()
            .map_or("\n", |t| if t.contains("\r\n") { "\r\n" } else { "\n" });

        let mut patches: Vec<ScriptPatch> = Vec::new();
        match edit {
            QuestEdit::SetCondition {
                kind,
                sub_type,
                data,
            } => {
                if !q.condition.editable {
                    return Err("此任务的完成条件结构较特殊，请在源脚本中修改".into());
                }
                let type_loc = q.condition.type_loc.as_ref().ok_or("缺少 [type] 标签")?;
                let data_loc = q
                    .condition
                    .data_loc
                    .as_ref()
                    .ok_or("缺少 [int data] 标签")?;
                let (expected_sub, tokens) = encode_condition_tokens(*kind, *sub_type, data)?;

                // 1) Update [type] (preserve original raw_type when kind is unchanged)
                if q.condition.kind != *kind {
                    let type_base = kind
                        .script_value(type_loc.korean_tag)
                        .or_else(|| kind.script_value(false))
                        .ok_or("不支持写入此任务完成条件类型")?;
                    let type_str = format_disc_for_script(
                        type_base,
                        type_loc.korean_tag,
                        &q.condition.raw_type,
                    );
                    let bytes = self.encode_quest_tokens(
                        source,
                        &[QuestToken::Str(type_str)],
                        type_loc.first_opcode,
                        newline,
                        None,
                    )?;
                    patches.push(replace_section_body(
                        type_loc,
                        bytes,
                        self.text.is_some(),
                        newline,
                    ));
                }

                // 2) Update or insert [sub type]
                let desired_sub = expected_sub.unwrap_or(-1);
                if let Some(sub_loc) = &q.condition.sub_type_loc {
                    if q.condition.sub_type != Some(desired_sub) {
                        let bytes = self.encode_quest_tokens(
                            source,
                            &[QuestToken::Int(desired_sub)],
                            None,
                            newline,
                            None,
                        )?;
                        patches.push(replace_section_body(
                            sub_loc,
                            bytes,
                            self.text.is_some(),
                            newline,
                        ));
                    }
                } else if expected_sub.is_some_and(|v| v >= 0) {
                    let tag_name = if type_loc.korean_tag {
                        "[서브 타입]"
                    } else {
                        "[sub type]"
                    };
                    let section_bytes = self.encode_new_section(
                        source,
                        tag_name,
                        None,
                        &[QuestToken::Int(desired_sub)],
                        newline,
                        None,
                    )?;
                    patches.push((
                        type_loc.after_section..type_loc.after_section,
                        section_bytes,
                    ));
                }

                // 3) Update [int data]
                let cond_stride = match kind {
                    ConditionKind::Seeking => Some(2),
                    ConditionKind::HuntMonster => Some(4),
                    ConditionKind::HuntEnemy => Some(5),
                    _ => None,
                };
                let body_bytes =
                    self.encode_quest_tokens(source, &tokens, None, newline, cond_stride)?;
                patches.push(replace_section_body(
                    data_loc,
                    body_bytes,
                    self.text.is_some(),
                    newline,
                ));
            }
            QuestEdit::SetRewards {
                kind,
                fixed,
                special_values,
                selection,
            } => {
                if !q.rewards.editable {
                    return Err("此任务的完成奖励结构较特殊，请在源脚本中修改".into());
                }
                let fixed_loc = q
                    .rewards
                    .fixed_loc
                    .as_ref()
                    .ok_or("缺少 [reward int data] 标签")?;

                // Validate rewards
                if kind.uses_item_stream() {
                    validate_reward_items(fixed)?;
                }
                validate_reward_items(selection)?;

                // 1) Update or insert [reward type]
                let needs_type_write = q.rewards.kind != *kind
                    || (q.rewards.type_omitted && *kind != RewardKind::Item);
                if needs_type_write {
                    if q.rewards.type_locs.is_empty() {
                        let tag_name = if fixed_loc.korean_tag {
                            "[보상 타입]"
                        } else {
                            "[reward type]"
                        };
                        let rbase = kind
                            .script_value(fixed_loc.korean_tag)
                            .or_else(|| kind.script_value(false))
                            .ok_or("不支持写入此奖励类型")?;
                        let rstr = format_disc_for_script(
                            rbase,
                            fixed_loc.korean_tag,
                            &q.rewards.raw_type,
                        );
                        let section_bytes = self.encode_new_section(
                            source,
                            tag_name,
                            None,
                            &[QuestToken::Str(rstr)],
                            newline,
                            None,
                        )?;
                        let at = fixed_loc.tag_span.start;
                        let mut with_sep = section_bytes;
                        if self.text.is_some() {
                            with_sep.extend_from_slice(newline.as_bytes());
                        }
                        patches.push((at..at, with_sep));
                    } else {
                        for loc in &q.rewards.type_locs {
                            let rbase = kind
                                .script_value(loc.korean_tag)
                                .or_else(|| kind.script_value(false))
                                .ok_or("不支持写入此奖励类型")?;
                            let rstr =
                                format_disc_for_script(rbase, loc.korean_tag, &q.rewards.raw_type);
                            let bytes = self.encode_quest_tokens(
                                source,
                                &[QuestToken::Str(rstr)],
                                loc.first_opcode,
                                newline,
                                None,
                            )?;
                            patches.push(replace_section_body(
                                loc,
                                bytes,
                                self.text.is_some(),
                                newline,
                            ));
                        }
                    }
                }

                // 2) Update [reward int data]
                let job_marker = resolve_job_marker(source, fixed_loc.korean_tag);
                let fixed_tokens = if kind.uses_item_stream() {
                    encode_reward_stream(fixed, job_marker)
                } else {
                    special_values
                        .iter()
                        .copied()
                        .map(QuestToken::Int)
                        .collect()
                };
                let fixed_bytes =
                    self.encode_quest_tokens(source, &fixed_tokens, None, newline, None)?;
                patches.push(replace_section_body(
                    fixed_loc,
                    fixed_bytes,
                    self.text.is_some(),
                    newline,
                ));

                // 3) Update or insert [reward selection int data]
                if let Some(sel_loc) = &q.rewards.selection_loc {
                    if q.rewards.selection != *selection {
                        let sel_job_marker = resolve_job_marker(source, sel_loc.korean_tag);
                        let sel_tokens = encode_reward_stream(selection, sel_job_marker);
                        let sel_bytes =
                            self.encode_quest_tokens(source, &sel_tokens, None, newline, None)?;
                        patches.push(replace_section_body(
                            sel_loc,
                            sel_bytes,
                            self.text.is_some(),
                            newline,
                        ));
                    }
                } else if !selection.is_empty() {
                    let (open_tag, close_tag) = if fixed_loc.korean_tag {
                        ("[보상 선택 정수 자료]", "[/보상 선택 정수 자료]")
                    } else {
                        (
                            "[reward selection int data]",
                            "[/reward selection int data]",
                        )
                    };
                    let sel_tokens = encode_reward_stream(selection, job_marker);
                    let section_bytes = self.encode_new_section(
                        source,
                        open_tag,
                        Some(close_tag),
                        &sel_tokens,
                        newline,
                        None,
                    )?;
                    patches.push((
                        fixed_loc.after_section..fixed_loc.after_section,
                        section_bytes,
                    ));
                }
            }
            QuestEdit::SetDrops {
                source: drop_src,
                rows,
            } => {
                for row in rows {
                    if row.item_id <= 0 || row.count <= 0 || !(0..=100).contains(&row.rate) {
                        return Err("掉落物品 ID 和数量必须大于 0，概率须在 0 至 100 之间".into());
                    }
                    if row.source != *drop_src {
                        return Err("掉落记录来源类型不一致".into());
                    }
                }
                let drop_stride = Some(match drop_src {
                    DropSourceKind::Monster => 7,
                    DropSourceKind::Enemy => 8,
                    DropSourceKind::Clear => 6,
                });
                let tokens = encode_drop_rows(*drop_src, rows);
                match q.drop_locs.get(&drop_key(*drop_src)) {
                    Some(Some(loc)) => {
                        let body =
                            self.encode_quest_tokens(source, &tokens, None, newline, drop_stride)?;
                        patches.push(replace_section_body(
                            loc,
                            body,
                            self.text.is_some(),
                            newline,
                        ));
                    }
                    Some(None) => {
                        return Err("存在重复或格式异常的同名掉落区段，请在源脚本中修改".into());
                    }
                    None if !rows.is_empty() => {
                        let anchor = q
                            .drop_anchor
                            .ok_or("无法确定插入任务掉落标签的位置，请在源脚本中编辑")?;
                        let (open_tag, close_tag) = drop_src.tag_names(q.korean_script);
                        let section_bytes = self.encode_new_section(
                            source,
                            open_tag,
                            Some(close_tag),
                            &tokens,
                            newline,
                            drop_stride,
                        )?;
                        patches.push((anchor..anchor, section_bytes));
                    }
                    None => {}
                }
            }
            QuestEdit::SetAllDropRates(rate) => {
                if !(0..=100).contains(rate) {
                    return Err("掉落概率须在 0 至 100 之间".into());
                }
                if q.drops.is_empty() {
                    return Ok(self.original.clone());
                }
                for src_kind in [
                    DropSourceKind::Monster,
                    DropSourceKind::Enemy,
                    DropSourceKind::Clear,
                ] {
                    let matching: Vec<_> = q
                        .drops
                        .iter()
                        .filter(|d| d.source == src_kind)
                        .cloned()
                        .map(|mut d| {
                            d.rate = *rate;
                            d
                        })
                        .collect();
                    if matching.is_empty() {
                        continue;
                    }
                    let loc = q
                        .drop_locs
                        .get(&drop_key(src_kind))
                        .and_then(Option::as_ref)
                        .ok_or("存在多个同名或格式异常的掉落区段，请在源脚本中修改")?;
                    let drop_stride = Some(match src_kind {
                        DropSourceKind::Monster => 7,
                        DropSourceKind::Enemy => 8,
                        DropSourceKind::Clear => 6,
                    });
                    let tokens = encode_drop_rows(src_kind, &matching);
                    let body =
                        self.encode_quest_tokens(source, &tokens, None, newline, drop_stride)?;
                    patches.push(replace_section_body(
                        loc,
                        body,
                        self.text.is_some(),
                        newline,
                    ));
                }
            }
            QuestEdit::SetPrerequisites(ids) => {
                if ids.iter().any(|&id| id < 0) {
                    return Err("前置任务编号不能为负数".into());
                }
                let mut deduped = Vec::with_capacity(ids.len());
                for &id in ids {
                    if !deduped.contains(&id) {
                        deduped.push(id);
                    }
                }
                let tokens: Vec<_> = deduped.iter().copied().map(QuestToken::Int).collect();
                if q.prereq_locs.is_empty() {
                    if !deduped.is_empty() {
                        let anchor = q
                            .prereq_anchor
                            .ok_or("找不到可插入 [pre required quest] 的位置")?;
                        let (open, close) = if q.korean_script {
                            ("[선행 퀘스트]", "[/선행 퀘스트]")
                        } else {
                            ("[pre required quest]", "[/pre required quest]")
                        };
                        let section = self.encode_new_section(
                            source,
                            open,
                            Some(close),
                            &tokens,
                            newline,
                            None,
                        )?;
                        patches.push((anchor..anchor, section));
                    }
                } else if q.prereq_locs.len() == 1 {
                    let loc = &q.prereq_locs[0];
                    let body = self.encode_quest_tokens(source, &tokens, None, newline, None)?;
                    patches.push(replace_section_body(
                        loc,
                        body,
                        self.text.is_some(),
                        newline,
                    ));
                } else if deduped.is_empty() {
                    // Clearing all OR prerequisite groups is unambiguous: empty the first group
                    // and remove extra closed groups so future single-group edits are unlocked.
                    for (idx, loc) in q.prereq_locs.iter().enumerate() {
                        if idx > 0
                            && let Some(full) = &loc.full_span
                        {
                            patches.push((full.clone(), Vec::new()));
                        } else {
                            patches.push(replace_section_body(
                                loc,
                                Vec::new(),
                                self.text.is_some(),
                                newline,
                            ));
                        }
                    }
                } else {
                    return Err("此任务包含多组 OR 前置条件，请先清空或在源脚本中编辑".into());
                }
            }
        }

        // Coalesce adjacent zero-width insertions at the exact same offset so `splice` never
        // rejects them as overlapping (e.g., empty unclosed section + inserted following tag).
        let mut merged: Vec<ScriptPatch> = Vec::with_capacity(patches.len());
        for patch in patches {
            if patch.0.is_empty() && patch.1.is_empty() {
                continue;
            }
            if patch.0.is_empty()
                && let Some(prev) = merged
                    .iter_mut()
                    .find(|p| p.0.is_empty() && p.0.start == patch.0.start)
            {
                prev.1.extend_from_slice(&patch.1);
                continue;
            }
            merged.push(patch);
        }

        let bytes = self.encode_patches(source, merged)?;
        let updated = Script::parse(source, &self.path, &bytes)
            .ok_or("修改后的任务脚本无法解析，已取消写入")?;
        let parsed = Quest::read(
            &updated,
            &bytes,
            matches!(source, Source::Classic(_)),
            source.effective_encoding(),
        );
        verify_quest_edit(&parsed, edit)?;
        Ok(bytes)
    }

    fn encode_quest_tokens(
        &self,
        source: &Source,
        tokens: &[QuestToken],
        preferred_str_op: Option<u8>,
        newline: &str,
        row_stride: Option<usize>,
    ) -> Result<Vec<u8>, String> {
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        if self.text.is_some() {
            let mut out = String::new();
            for (i, tok) in tokens.iter().enumerate() {
                if i > 0 {
                    if row_stride.is_some_and(|stride| stride > 0 && i.is_multiple_of(stride)) {
                        out.push_str(newline);
                        out.push('\t');
                    } else {
                        out.push('\t');
                    }
                }
                match tok {
                    QuestToken::Int(n) => out.push_str(&n.to_string()),
                    QuestToken::Str(s) => {
                        if s.contains(['`', '\r', '\n', '\0']) {
                            return Err("字符串包含无法写入脚本的字符".into());
                        }
                        out.push('`');
                        out.push_str(s);
                        out.push('`');
                    }
                }
            }
            return Ok(out.into_bytes());
        }

        let mut bytes = Vec::with_capacity(tokens.len() * 5);
        for tok in tokens {
            match tok {
                QuestToken::Int(n) => {
                    let op = if matches!(source, Source::Classic(_)) {
                        2
                    } else {
                        0
                    };
                    bytes.push(op);
                    bytes.extend_from_slice(&n.to_le_bytes());
                }
                QuestToken::Str(s) => {
                    let (op, id) = lookup_binary_string(source, s, preferred_str_op, false)?;
                    bytes.push(op);
                    bytes.extend_from_slice(&id.to_le_bytes());
                }
            }
        }
        Ok(bytes)
    }

    fn encode_new_section(
        &self,
        source: &Source,
        open_tag: &str,
        close_tag: Option<&str>,
        tokens: &[QuestToken],
        newline: &str,
        row_stride: Option<usize>,
    ) -> Result<Vec<u8>, String> {
        if self.text.is_some() {
            let body = String::from_utf8(
                self.encode_quest_tokens(source, tokens, None, newline, row_stride)?,
            )
            .map_err(|_| "脚本文本编码无效")?;
            let mut out = String::new();
            out.push_str(newline);
            out.push_str(open_tag);
            if !body.is_empty() {
                out.push_str(newline);
                out.push('\t');
                out.push_str(&body);
            }
            if let Some(close) = close_tag {
                out.push_str(newline);
                out.push_str(close);
            }
            return Ok(out.into_bytes());
        }

        let mut bytes = Vec::new();
        let (open_op, open_id) = lookup_binary_string(source, open_tag, None, true)?;
        bytes.push(open_op);
        bytes.extend_from_slice(&open_id.to_le_bytes());
        bytes.extend(self.encode_quest_tokens(source, tokens, None, newline, row_stride)?);
        if let Some(close) = close_tag {
            let (close_op, close_id) = lookup_binary_string(source, close, None, true)?;
            bytes.push(close_op);
            bytes.extend_from_slice(&close_id.to_le_bytes());
        }
        Ok(bytes)
    }
}

fn lookup_binary_string(
    source: &Source,
    text: &str,
    preferred_op: Option<u8>,
    is_tag: bool,
) -> Result<(u8, i32), String> {
    match source {
        Source::Classic(pack) => {
            let id = pack
                .strtable
                .get_index(text)
                .or_else(|| {
                    (0..pack.strtable.len()).find(|&idx| {
                        pack.strtable
                            .get_str(idx as i32)
                            .is_some_and(|s| s.eq_ignore_ascii_case(text))
                    })
                })
                .and_then(|id| i32::try_from(id).ok())
                .ok_or_else(|| format!("当前 PVF 字符串表不包含 {text}，无法直接写入"))?;
            let op = if is_tag { 5 } else { 7 };
            Ok((op, id))
        }
        Source::Nkpi(pack) => {
            let ids = pack.lookup_existing_string_ids(&[(text, false), (text, true)]);
            let id = ids[0]
                .or(ids[1])
                .ok_or_else(|| format!("当前 NKPI 字符串池不包含 {text}，无法直接写入"))?;
            let op = if is_tag {
                3
            } else {
                preferred_op
                    .filter(|&op| (5..=8).contains(&op))
                    .unwrap_or(5)
            };
            Ok((op, id))
        }
        Source::Protected(pack) => {
            let ids = pack.lookup_existing_string_ids(&[(text, false), (text, true)]);
            let id = ids[0]
                .or(ids[1])
                .ok_or_else(|| format!("当前分段保护 PVF 字符串池不包含 {text}，无法直接写入"))?;
            let op = if is_tag {
                3
            } else {
                preferred_op
                    .filter(|&op| (5..=8).contains(&op))
                    .unwrap_or(5)
            };
            Ok((op, id))
        }
        _ => Err("当前封包格式不支持写入二进制任务令牌".into()),
    }
}

fn replace_section_body(
    loc: &SectionLoc,
    body: Vec<u8>,
    is_text: bool,
    newline: &str,
) -> ScriptPatch {
    if let Some(span) = &loc.body_span {
        (span.clone(), body)
    } else if body.is_empty() {
        (loc.empty_insert_at..loc.empty_insert_at, Vec::new())
    } else if !is_text {
        (loc.empty_insert_at..loc.empty_insert_at, body)
    } else {
        let mut out = Vec::new();
        out.extend_from_slice(newline.as_bytes());
        out.push(b'\t');
        out.extend_from_slice(&body);
        if loc.close_same_line {
            out.extend_from_slice(newline.as_bytes());
        }
        (loc.empty_insert_at..loc.empty_insert_at, out)
    }
}

fn encode_condition_tokens(
    kind: ConditionKind,
    sub_type: Option<i32>,
    data: &QuestConditionData,
) -> Result<(Option<i32>, Vec<QuestToken>), String> {
    let mut tokens = Vec::new();
    match (kind, data) {
        (ConditionKind::Seeking, QuestConditionData::Seeking(goals)) => {
            if goals.is_empty() {
                return Err("收集物品条件至少需要 1 条目标".into());
            }
            for g in goals {
                if g.item_id < 0 || g.count <= 0 {
                    return Err("收集目标的物品 ID 须为非负整数（0 为金币），数量须大于 0".into());
                }
                tokens.push(QuestToken::Int(g.item_id));
                tokens.push(QuestToken::Int(g.count));
            }
            Ok((Some(sub_type.unwrap_or(-1)), tokens))
        }
        (ConditionKind::MeetNpc, QuestConditionData::MeetNpc { npc_id, extra }) => {
            if *npc_id < 0 {
                return Err("对话 NPC 编号不能为负数".into());
            }
            tokens.push(QuestToken::Int(*npc_id));
            if let Some(extra) = extra {
                tokens.push(QuestToken::Int(*extra));
            }
            Ok((Some(sub_type.unwrap_or(-1)), tokens))
        }
        (ConditionKind::ConditionUnderClear, QuestConditionData::ConditionUnderClear(goal)) => {
            tokens.push(QuestToken::Int(goal.dungeon_id));
            tokens.push(QuestToken::Int(goal.difficulty));
            if let Some(p1) = goal.param1 {
                tokens.push(QuestToken::Int(p1));
            }
            if let Some(p2) = goal.param2 {
                if goal.param1.is_none() {
                    return Err("填写参数 2 前请先填写参数 1".into());
                }
                tokens.push(QuestToken::Int(p2));
            }
            Ok((Some(goal.sub_type), tokens))
        }
        (ConditionKind::HuntMonster, QuestConditionData::HuntMonster(goals)) => {
            if goals.is_empty() {
                return Err("击杀怪物条件至少需要 1 条目标".into());
            }
            for g in goals {
                if g.monster_id <= 0 || g.count <= 0 {
                    return Err("击杀怪物 ID 和数量必须大于 0".into());
                }
                tokens.push(QuestToken::Int(g.dungeon_id));
                tokens.push(QuestToken::Int(g.difficulty));
                tokens.push(QuestToken::Int(g.monster_id));
                tokens.push(QuestToken::Int(g.count));
            }
            Ok((Some(sub_type.unwrap_or(-1)), tokens))
        }
        (ConditionKind::HuntEnemy, QuestConditionData::HuntEnemy(goals)) => {
            if goals.is_empty() {
                return Err("击杀敌人条件至少需要 1 条目标".into());
            }
            for g in goals {
                if g.count <= 0 || !(1..=3).contains(&g.enemy_type) {
                    return Err(
                        "击杀数量须大于 0，敌人类型须为 1（怪物）、2（APC）或 3（对象）".into(),
                    );
                }
                tokens.push(QuestToken::Int(g.dungeon_id));
                tokens.push(QuestToken::Int(g.difficulty));
                tokens.push(QuestToken::Int(g.enemy_id));
                tokens.push(QuestToken::Int(g.enemy_type));
                tokens.push(QuestToken::Int(g.count));
            }
            Ok((Some(sub_type.unwrap_or(-1)), tokens))
        }
        (ConditionKind::ClearMap, QuestConditionData::ClearMap { map_id, apc_id }) => {
            if *map_id < 0 {
                return Err("地图 ID 不能为负数".into());
            }
            tokens.push(QuestToken::Int(*map_id));
            let expected_sub = if let Some(apc) = apc_id {
                if *apc < 0 {
                    return Err("同行 APC ID 不能为负数".into());
                }
                tokens.push(QuestToken::Int(*apc));
                Some(0)
            } else {
                Some(sub_type.unwrap_or(-1))
            };
            Ok((expected_sub, tokens))
        }
        (k, QuestConditionData::Numeric { kind: dk, values }) if k == *dk => {
            tokens.extend(values.iter().copied().map(QuestToken::Int));
            Ok((sub_type, tokens))
        }
        _ => Err("任务条件类型与参数数据不匹配".into()),
    }
}

fn validate_reward_items(items: &[RewardItem]) -> Result<(), String> {
    for item in items {
        match *item {
            RewardItem::Gold(amount) if amount < 0 => {
                return Err("金币奖励不能为负数".into());
            }
            RewardItem::Item { id, count } if id <= 0 || count <= 0 => {
                return Err("奖励物品 ID 和数量必须大于 0".into());
            }
            RewardItem::JobItem { id, count, .. } if id <= 0 || count <= 0 => {
                return Err("职业专属奖励物品 ID 和数量必须大于 0".into());
            }
            _ => {}
        }
    }
    Ok(())
}

fn resolve_job_marker(source: &Source, korean_tag: bool) -> &'static str {
    let candidates: [&str; 3] = if korean_tag {
        ["[직업]", "직업", "[job]"]
    } else {
        ["[job]", "[직업]", "직업"]
    };
    for &cand in &candidates {
        if lookup_binary_string(source, cand, None, false).is_ok() {
            return cand;
        }
    }
    if korean_tag { "[직업]" } else { "[job]" }
}

fn encode_reward_stream(items: &[RewardItem], job_marker: &str) -> Vec<QuestToken> {
    let mut tokens = Vec::new();
    for item in items {
        match *item {
            RewardItem::Gold(amount) => {
                tokens.push(QuestToken::Int(0));
                tokens.push(QuestToken::Int(amount));
            }
            RewardItem::Item { id, count } => {
                tokens.push(QuestToken::Int(id));
                tokens.push(QuestToken::Int(count));
            }
            RewardItem::JobItem {
                id,
                job,
                grow_type,
                count,
            } => {
                tokens.push(QuestToken::Int(id));
                tokens.push(QuestToken::Str(job_marker.to_owned()));
                tokens.push(QuestToken::Int(job));
                tokens.push(QuestToken::Int(grow_type));
                tokens.push(QuestToken::Int(count));
            }
        }
    }
    tokens
}

fn encode_drop_rows(source: DropSourceKind, rows: &[QuestDropRow]) -> Vec<QuestToken> {
    let mut tokens = Vec::new();
    for r in rows {
        match source {
            DropSourceKind::Monster => {
                for n in [
                    r.enemy_id,
                    r.dungeon_id,
                    r.difficulty,
                    r.item_id,
                    r.count,
                    r.rate,
                    r.max_owned,
                ] {
                    tokens.push(QuestToken::Int(n));
                }
            }
            DropSourceKind::Enemy => {
                for n in [
                    r.enemy_id,
                    r.enemy_type,
                    r.dungeon_id,
                    r.difficulty,
                    r.item_id,
                    r.count,
                    r.rate,
                    r.max_owned,
                ] {
                    tokens.push(QuestToken::Int(n));
                }
            }
            DropSourceKind::Clear => {
                for n in [
                    r.dungeon_id,
                    r.difficulty,
                    r.item_id,
                    r.count,
                    r.rate,
                    r.max_owned,
                ] {
                    tokens.push(QuestToken::Int(n));
                }
            }
        }
    }
    tokens
}

fn verify_quest_edit(parsed: &Quest, edit: &QuestEdit) -> Result<(), String> {
    let ok = match edit {
        QuestEdit::SetCondition {
            kind,
            sub_type,
            data,
        } => {
            let sub_ok = match encode_condition_tokens(*kind, *sub_type, data) {
                Ok((Some(expected), _)) if expected >= 0 => {
                    parsed.condition.sub_type == Some(expected)
                }
                Ok((Some(expected), _)) => {
                    parsed.condition.sub_type.is_none()
                        || parsed.condition.sub_type == Some(expected)
                }
                _ => true,
            };
            parsed.condition.kind == *kind && parsed.condition.data == *data && sub_ok
        }
        QuestEdit::SetRewards {
            kind,
            fixed,
            special_values,
            selection,
        } => {
            parsed.rewards.kind == *kind
                && parsed.rewards.selection == *selection
                && if kind.uses_item_stream() {
                    parsed.rewards.fixed == *fixed
                } else {
                    parsed.rewards.special_values == *special_values
                }
        }
        QuestEdit::SetDrops { source, rows } => {
            let actual: Vec<_> = parsed
                .drops
                .iter()
                .filter(|d| d.source == *source)
                .cloned()
                .collect();
            actual == *rows
        }
        QuestEdit::SetAllDropRates(rate) => parsed.drops.iter().all(|d| d.rate == *rate),
        QuestEdit::SetPrerequisites(ids) => {
            let mut deduped = Vec::new();
            for &id in ids {
                if !deduped.contains(&id) {
                    deduped.push(id);
                }
            }
            parsed.prerequisites == deduped
        }
    };
    ok.then_some(())
        .ok_or_else(|| "修改后的任务数据与预期不一致，已取消写入".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grade_index_covers_all_dnf_exe_quest_grades() {
        let cases = [
            ("[epic]", "主线"),
            ("에픽", "主线"),
            ("[episode]", "事件"),
            ("[side]", "外传"),
            ("[sub]", "支线"),
            ("[common unique]", "普通"),
            ("일반유니크", "普通"),
            ("[character]", "普通"),
            ("[mission]", "使命"),
            ("[automission]", "自动使命"),
            ("[daily]", "每日"),
            ("[special daily]", "每日"),
            ("[daily special]", "每日"),
            ("[daily random]", "每日"),
            ("[daily mission]", "每日"),
            ("[auto daily mission]", "每日"),
            ("[normaly repeat]", "重复"),
            ("[repeat]", "重复"),
            ("일반반복", "重复"),
            ("[circle]", "循环"),
            ("[achievement]", "成就"),
            ("[account achievement]", "账号成就"),
            ("[title]", "称号"),
            ("[challenge]", "挑战"),
            ("[urgent]", "紧急"),
            ("[training]", "修炼"),
            ("[training_usa]", "修炼"),
            ("[special]", "特殊"),
            ("[season event]", "特殊"),
            ("[guide]", "引导"),
            ("[110lv growth guide]", "成长指南"),
            ("[dungeon and life]", "生活"),
            ("[dungeon and life normal]", "生活"),
            ("[hidden]", "隐藏"),
            ("[invisible]", "隐形"),
            ("[crack]", "裂缝"),
            ("[assault]", "强袭"),
            ("[op hope mission]", "希望"),
            ("[realization]", "觉醒"),
            ("[realzation]", "觉醒"),
            ("[proof]", "证明"),
            ("[lvacc]", "极速升级"),
            ("[returnee]", "回归"),
            ("[system]", "系统"),
            ("[wedding]", "婚庆"),
            ("[blackhole]", "异界"),
            ("[ancient]", "远古"),
            ("[requiem]", "镇魂"),
            ("[anton]", "安徒恩"),
            ("[schedule]", "限时"),
            ("", "其他"),
            ("[unknown_future_grade]", "其他"),
        ];
        for (raw, expected) in cases {
            let idx = grade_index(raw);
            assert_eq!(
                grade_label(idx),
                expected,
                "grade {raw:?} mapped to {:?}, expected {expected:?}",
                grade_label(idx)
            );
        }
        assert_eq!(grade_label(999), "其他");
        assert_eq!(GRADES[OTHER_GRADE], "其他");
    }

    #[test]
    fn condition_and_reward_kinds_cover_modern_dnf_types() {
        assert_eq!(
            ConditionKind::from_disc("new equipped item"),
            ConditionKind::EquippedItem
        );
        assert_eq!(
            ConditionKind::from_disc("play only"),
            ConditionKind::PlayOnly
        );
        assert_eq!(
            ConditionKind::from_disc("legion content clear"),
            ConditionKind::LegionClear
        );
        assert_eq!(
            ConditionKind::from_disc("equipment system"),
            ConditionKind::EquipmentSystem
        );
        assert_eq!(
            ConditionKind::from_disc("awakening"),
            ConditionKind::Advancement
        );
        assert_eq!(
            ConditionKind::from_disc("enemy action check"),
            ConditionKind::CombatChallenge
        );
        assert_eq!(
            ConditionKind::from_disc("enter map"),
            ConditionKind::EnterMap
        );
        assert_eq!(RewardKind::from_disc("percent exp"), RewardKind::PercentExp);
        assert_eq!(
            RewardKind::from_disc("automission"),
            RewardKind::AutoMission
        );
        assert_eq!(RewardKind::from_disc("tp"), RewardKind::Tp);
        assert_eq!(
            RewardKind::from_disc("operation hope"),
            RewardKind::OperationHope
        );
        assert_eq!(job_id_label(9), "黑暗武士");
        assert_eq!(job_id_label(10), "缔造者");
        assert_eq!(job_id_label(11), "鬼剑士（女）");

        // `[for usa]` section must remain active under KR when `[for kr]` is absent.
        let usa_only = concat!(
            "#PVF_File\n",
            "[grade]\n`[epic]`\n",
            "[npc index]\n7\n",
            "[for usa]\n",
            "\t[level]\n\t15\t20\n",
            "[/for usa]\n",
        );
        let src = Source::Classic(
            crate::core::archive::classic::ClassicPack::from_memory_files(
                b"Script/".to_vec(),
                1,
                crate::core::archive::crypto::CLASSIC_XOR_KEY,
                TextEncoding::KR,
                &[("quest/usa.qst", usa_only.as_bytes())],
            ),
        );
        let doc = Document::load(&src, "quest/usa.qst", super::super::View::Quest).unwrap();
        let Detail::Quest(q) = doc.detail else {
            unreachable!()
        };
        assert_eq!((q.min_level, q.max_level), (Some(15), Some(20)));
    }
}

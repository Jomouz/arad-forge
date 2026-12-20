// SPDX-License-Identifier: GPL-3.0-only
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use cpui::{IconName, Style, Ui};

use super::*;
use crate::core::game_data::{
    ClearGoal, ConditionKind, DropSourceKind, HuntEnemyGoal, HuntMonsterGoal, OTHER_GRADE, Quest,
    QuestConditionData, QuestDropRow, QuestEdit, RewardItem, RewardKind, SeekingGoal,
    clear_sub_type_label, clear_sub_type_params, difficulty_label, enemy_type_label, grade_label,
    job_id_label,
};

const QUEST_DIALOG: &str = "quest-structured-edit";
const ROW_PREVIEW_LIMIT: usize = 12;

const DIFFICULTY_OPTIONS: [(i32, &str); 6] = [
    (-1, "任意难度 (-1)"),
    (0, "普通 (0)"),
    (1, "冒险 (1)"),
    (2, "勇士 (2)"),
    (3, "王者 (3)"),
    (4, "英雄 (4)"),
];

const ENEMY_TYPE_OPTIONS: [(i32, &str); 3] = [(1, "怪物 (1)"), (2, "APC (2)"), (3, "被动对象 (3)")];

const CLEAR_SUBTYPE_OPTIONS: [(i32, &str); 17] = [
    (6, "6 · 普通通关副本"),
    (5, "5 · 指定人数 / 组队通关"),
    (0, "0 · 限时通关"),
    (1, "1 · 被击次数上限"),
    (4, "4 · 不使用复活币通关"),
    (2, "2 · 技巧评分要求"),
    (3, "3 · 操作 / 风格评分"),
    (7, "7 · 综合评分 / 连击率"),
    (8, "8 · 背击次数要求"),
    (9, "9 · 破招次数要求"),
    (10, "10 · 最大连击数要求"),
    (11, "11 · 通关房间数要求"),
    (12, "12 · 技能使用次数"),
    (13, "13 · 消耗品使用限制"),
    (14, "14 · 材料消耗限制"),
    (15, "15 · 同时命中怪物数"),
    (16, "16 · 破坏对象数量"),
];

const JOB_ID_OPTIONS: [(i32, &str); 17] = [
    (0, "0 · 鬼剑士（男）"),
    (1, "1 · 格斗家（女）"),
    (2, "2 · 神枪手（男）"),
    (3, "3 · 魔法师（女）"),
    (4, "4 · 圣职者（男）"),
    (5, "5 · 神枪手（女）"),
    (6, "6 · 暗夜使者"),
    (7, "7 · 格斗家（男）"),
    (8, "8 · 魔法师（男）"),
    (9, "9 · 黑暗武士"),
    (10, "10 · 缔造者"),
    (11, "11 · 鬼剑士（女）"),
    (12, "12 · 守护者"),
    (13, "13 · 魔枪士"),
    (14, "14 · 圣职者（女）"),
    (15, "15 · 枪剑士"),
    (16, "16 · 弓箭手"),
];

fn select_options_with_current(
    base: &[(i32, &'static str)],
    current: i32,
    unknown_prefix: &str,
) -> Vec<(i32, String)> {
    let mut opts: Vec<(i32, String)> = base
        .iter()
        .map(|&(k, label)| (k, label.to_owned()))
        .collect();
    if !base.iter().any(|&(k, _)| k == current) {
        opts.push((current, format!("{unknown_prefix} ({current})")));
    }
    opts
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

pub(super) fn accepts(
    index: &GameIndex,
    e: &Entry,
    grade: usize,
    cond_filter: Option<ConditionKind>,
) -> bool {
    let info = index.quest_info.get(&e.path);
    let grade_ok = grade == 0 || info.map_or(OTHER_GRADE, |q| q.grade) == grade;
    let cond_ok = cond_filter.is_none_or(|wanted| {
        let actual = info.map_or(ConditionKind::Other, |q| q.condition_kind);
        if wanted == ConditionKind::Other {
            !ConditionKind::EDITABLE.contains(&actual)
        } else {
            actual == wanted
        }
    });
    grade_ok && cond_ok
}

pub(super) fn label(index: &GameIndex, e: &Entry) -> String {
    let info = index.quest_info.get(&e.path);
    let name = info
        .map(|q| q.name.as_str())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| short(&e.path));
    format!(
        "{} · {}",
        grade_label(info.map_or(OTHER_GRADE, |q| q.grade)),
        entry_label(e, name)
    )
}

#[derive(Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct RewardRowDraft {
    item_id: String,
    count: String,
    job_specific: bool,
    job: i32,
    grow: String,
}

impl RewardRowDraft {
    fn from_item(item: &RewardItem) -> Self {
        match *item {
            RewardItem::Gold(amt) => Self {
                item_id: "0".into(),
                count: amt.to_string(),
                job_specific: false,
                job: 0,
                grow: "-1".into(),
            },
            RewardItem::Item { id, count } => Self {
                item_id: id.to_string(),
                count: count.to_string(),
                job_specific: false,
                job: 0,
                grow: "-1".into(),
            },
            RewardItem::JobItem {
                id,
                job,
                grow_type,
                count,
            } => Self {
                item_id: id.to_string(),
                count: count.to_string(),
                job_specific: true,
                job,
                grow: grow_type.to_string(),
            },
        }
    }

    fn to_item(&self) -> Result<RewardItem, String> {
        let id: i32 = self
            .item_id
            .trim()
            .parse()
            .map_err(|_| "奖励物品 ID 需要整数（0 表示金币）".to_owned())?;
        let count: i32 = self
            .count
            .trim()
            .parse()
            .map_err(|_| "奖励数量需要整数".to_owned())?;
        if !self.job_specific && id == 0 {
            if count < 0 {
                return Err("金币奖励不能为负数".into());
            }
            return Ok(RewardItem::Gold(count));
        }
        if id <= 0 || count <= 0 {
            return Err("奖励物品 ID 和数量必须大于 0".into());
        }
        if self.job_specific {
            let grow: i32 = self
                .grow
                .trim()
                .parse()
                .map_err(|_| "转职编号需要整数（-1 为全转职）".to_owned())?;
            Ok(RewardItem::JobItem {
                id,
                job: self.job,
                grow_type: grow,
                count,
            })
        } else {
            Ok(RewardItem::Item { id, count })
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct DropRowDraft {
    enemy_id: String,
    enemy_type: i32,
    dungeon_id: String,
    difficulty: i32,
    item_id: String,
    count: String,
    rate: String,
    max_owned: String,
}

impl DropRowDraft {
    fn from_row(r: &QuestDropRow) -> Self {
        Self {
            enemy_id: r.enemy_id.to_string(),
            enemy_type: r.enemy_type,
            dungeon_id: r.dungeon_id.to_string(),
            difficulty: r.difficulty,
            item_id: r.item_id.to_string(),
            count: r.count.to_string(),
            rate: r.rate.to_string(),
            max_owned: r.max_owned.to_string(),
        }
    }

    fn to_row(&self, source: DropSourceKind) -> Result<QuestDropRow, String> {
        let parse = |s: &str, label: &str| -> Result<i32, String> {
            s.trim()
                .parse::<i32>()
                .map_err(|_| format!("{label}需要整数"))
        };
        let enemy_id = if source == DropSourceKind::Clear {
            0
        } else {
            parse(&self.enemy_id, "敌人 ID")?
        };
        let enemy_type = match source {
            DropSourceKind::Monster => 1,
            DropSourceKind::Enemy => self.enemy_type,
            DropSourceKind::Clear => 0,
        };
        let dungeon_id = parse(&self.dungeon_id, "副本 ID")?;
        let item_id = parse(&self.item_id, "物品 ID")?;
        let count = parse(&self.count, "掉落数量")?;
        let rate = parse(&self.rate, "掉落概率 %")?;
        let max_owned = parse(&self.max_owned, "获得上限")?;
        if item_id <= 0 || count <= 0 || !(0..=100).contains(&rate) {
            return Err("掉落物品 ID 和数量须大于 0，概率须为 0 至 100".into());
        }
        Ok(QuestDropRow {
            source,
            enemy_id,
            enemy_type,
            dungeon_id,
            difficulty: self.difficulty,
            item_id,
            count,
            rate,
            max_owned,
        })
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
enum QuestDraftKind {
    Condition {
        kind: ConditionKind,
        seeking: Vec<(String, String)>,
        meet_npc: String,
        meet_extra: String,
        clear_sub_type: i32,
        clear_dungeon: String,
        clear_diff: i32,
        clear_p1: String,
        clear_p2: String,
        hunt_monsters: Vec<(String, i32, String, String)>,
        hunt_enemies: Vec<(String, i32, String, i32, String)>,
        clear_map: String,
        clear_apc: String,
        numeric: String,
    },
    Rewards {
        kind: RewardKind,
        gold: String,
        fixed: Vec<RewardRowDraft>,
        selection: Vec<RewardRowDraft>,
        special: String,
    },
    Drops {
        source: DropSourceKind,
        rows: Vec<DropRowDraft>,
    },
    Prerequisites {
        ids: Vec<i32>,
        manual_id: String,
        manual_error: Option<String>,
    },
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct QuestDraft {
    path: String,
    revision: HistoryPosition,
    baseline_hash: Option<u64>,
    original: QuestDraftKind,
    input: QuestDraftKind,
    picker_query: String,
    #[serde(skip)]
    picker_cache_key: Option<(u8, String)>,
    #[serde(skip)]
    picker_hits: Vec<(i32, String, String)>,
}

impl QuestDraft {
    fn dirty(&self) -> bool {
        self.original != self.input
    }

    fn build_edit(&self) -> Result<QuestEdit, String> {
        match &self.input {
            QuestDraftKind::Condition {
                kind,
                seeking,
                meet_npc,
                meet_extra,
                clear_sub_type,
                clear_dungeon,
                clear_diff,
                clear_p1,
                clear_p2,
                hunt_monsters,
                hunt_enemies,
                clear_map,
                clear_apc,
                numeric,
            } => match *kind {
                ConditionKind::Seeking => {
                    let mut goals = Vec::with_capacity(seeking.len());
                    for (id_s, cnt_s) in seeking {
                        let item_id: i32 = id_s
                            .trim()
                            .parse()
                            .map_err(|_| "收集物品 ID 需要整数（0 表示金币）".to_owned())?;
                        let count: i32 = cnt_s
                            .trim()
                            .parse()
                            .map_err(|_| "收集数量需要正整数".to_owned())?;
                        if item_id < 0 || count <= 0 {
                            return Err("物品 ID 须为非负整数，收集数量须大于 0".into());
                        }
                        goals.push(SeekingGoal { item_id, count });
                    }
                    if goals.is_empty() {
                        return Err("请至少保留一条收集目标".into());
                    }
                    Ok(QuestEdit::SetCondition {
                        kind: *kind,
                        sub_type: Some(-1),
                        data: QuestConditionData::Seeking(goals),
                    })
                }
                ConditionKind::MeetNpc => {
                    let npc_id: i32 = meet_npc
                        .trim()
                        .parse()
                        .map_err(|_| "对话 NPC 编号需要非负整数".to_owned())?;
                    if npc_id < 0 {
                        return Err("对话 NPC 编号不能为负数".into());
                    }
                    let extra = if meet_extra.trim().is_empty() {
                        None
                    } else {
                        Some(
                            meet_extra
                                .trim()
                                .parse::<i32>()
                                .map_err(|_| "附加参数需要整数".to_owned())?,
                        )
                    };
                    Ok(QuestEdit::SetCondition {
                        kind: *kind,
                        sub_type: Some(-1),
                        data: QuestConditionData::MeetNpc { npc_id, extra },
                    })
                }
                ConditionKind::ConditionUnderClear => {
                    let dungeon_id: i32 = clear_dungeon
                        .trim()
                        .parse()
                        .map_err(|_| "副本 ID 需要整数（-1 为任意副本）".to_owned())?;
                    let param1 = if clear_p1.trim().is_empty() {
                        None
                    } else {
                        Some(
                            clear_p1
                                .trim()
                                .parse::<i32>()
                                .map_err(|_| "条件参数 1 需要整数".to_owned())?,
                        )
                    };
                    let param2 = if clear_p2.trim().is_empty() {
                        None
                    } else {
                        Some(
                            clear_p2
                                .trim()
                                .parse::<i32>()
                                .map_err(|_| "条件参数 2 需要整数".to_owned())?,
                        )
                    };
                    if param2.is_some() && param1.is_none() {
                        return Err("填写参数 2 前请先填写参数 1".into());
                    }
                    Ok(QuestEdit::SetCondition {
                        kind: *kind,
                        sub_type: Some(*clear_sub_type),
                        data: QuestConditionData::ConditionUnderClear(ClearGoal {
                            sub_type: *clear_sub_type,
                            dungeon_id,
                            difficulty: *clear_diff,
                            param1,
                            param2,
                        }),
                    })
                }
                ConditionKind::HuntMonster => {
                    let mut goals = Vec::with_capacity(hunt_monsters.len());
                    for (dgn, diff, mob, cnt) in hunt_monsters {
                        let dungeon_id: i32 = dgn
                            .trim()
                            .parse()
                            .map_err(|_| "副本 ID 需要整数（-1 为任意副本）".to_owned())?;
                        let monster_id: i32 = mob
                            .trim()
                            .parse()
                            .map_err(|_| "怪物 ID 需要正整数".to_owned())?;
                        let count: i32 = cnt
                            .trim()
                            .parse()
                            .map_err(|_| "击杀数量需要正整数".to_owned())?;
                        if monster_id <= 0 || count <= 0 {
                            return Err("怪物 ID 和击杀数量必须大于 0".into());
                        }
                        goals.push(HuntMonsterGoal {
                            dungeon_id,
                            difficulty: *diff,
                            monster_id,
                            count,
                        });
                    }
                    if goals.is_empty() {
                        return Err("请至少保留一条击杀目标".into());
                    }
                    Ok(QuestEdit::SetCondition {
                        kind: *kind,
                        sub_type: Some(-1),
                        data: QuestConditionData::HuntMonster(goals),
                    })
                }
                ConditionKind::HuntEnemy => {
                    let mut goals = Vec::with_capacity(hunt_enemies.len());
                    for (dgn, diff, enemy, etype, cnt) in hunt_enemies {
                        let dungeon_id: i32 = dgn
                            .trim()
                            .parse()
                            .map_err(|_| "副本 ID 需要整数".to_owned())?;
                        let enemy_id: i32 = enemy
                            .trim()
                            .parse()
                            .map_err(|_| "敌人 ID 需要整数".to_owned())?;
                        let count: i32 = cnt
                            .trim()
                            .parse()
                            .map_err(|_| "击杀数量需要正整数".to_owned())?;
                        if count <= 0 {
                            return Err("击杀数量必须大于 0".into());
                        }
                        goals.push(HuntEnemyGoal {
                            dungeon_id,
                            difficulty: *diff,
                            enemy_id,
                            enemy_type: *etype,
                            count,
                        });
                    }
                    if goals.is_empty() {
                        return Err("请至少保留一条击杀敌人目标".into());
                    }
                    Ok(QuestEdit::SetCondition {
                        kind: *kind,
                        sub_type: Some(-1),
                        data: QuestConditionData::HuntEnemy(goals),
                    })
                }
                ConditionKind::ClearMap => {
                    let map_id: i32 = clear_map
                        .trim()
                        .parse()
                        .map_err(|_| "地图 ID 需要非负整数".to_owned())?;
                    if map_id < 0 {
                        return Err("地图 ID 不能为负数".into());
                    }
                    let apc_id = if clear_apc.trim().is_empty() {
                        None
                    } else {
                        let id: i32 = clear_apc
                            .trim()
                            .parse()
                            .map_err(|_| "同行 APC ID 需要非负整数".to_owned())?;
                        if id < 0 {
                            return Err("同行 APC ID 不能为负数".into());
                        }
                        Some(id)
                    };
                    Ok(QuestEdit::SetCondition {
                        kind: *kind,
                        sub_type: Some(if apc_id.is_some() { 0 } else { -1 }),
                        data: QuestConditionData::ClearMap { map_id, apc_id },
                    })
                }
                other => {
                    let values = parse_int_list(numeric)?;
                    Ok(QuestEdit::SetCondition {
                        kind: other,
                        sub_type: None,
                        data: QuestConditionData::Numeric {
                            kind: other,
                            values,
                        },
                    })
                }
            },
            QuestDraftKind::Rewards {
                kind,
                gold,
                fixed,
                selection,
                special,
            } => {
                let mut fixed_items = Vec::new();
                let mut special_values = Vec::new();
                if kind.uses_item_stream() {
                    if !gold.trim().is_empty() {
                        let amt: i32 = gold
                            .trim()
                            .parse()
                            .map_err(|_| "金币奖励需要非负整数".to_owned())?;
                        if amt < 0 {
                            return Err("金币奖励不能为负数".into());
                        }
                        fixed_items.push(RewardItem::Gold(amt));
                    }
                    for row in fixed {
                        fixed_items.push(row.to_item()?);
                    }
                } else {
                    special_values = parse_int_list(special)?;
                }
                let mut sel_items = Vec::with_capacity(selection.len());
                for row in selection {
                    sel_items.push(row.to_item()?);
                }
                Ok(QuestEdit::SetRewards {
                    kind: *kind,
                    fixed: fixed_items,
                    special_values,
                    selection: sel_items,
                })
            }
            QuestDraftKind::Drops { source, rows } => {
                let mut parsed = Vec::with_capacity(rows.len());
                for row in rows {
                    parsed.push(row.to_row(*source)?);
                }
                Ok(QuestEdit::SetDrops {
                    source: *source,
                    rows: parsed,
                })
            }
            QuestDraftKind::Prerequisites { ids, .. } => {
                Ok(QuestEdit::SetPrerequisites(ids.clone()))
            }
        }
    }
}

fn parse_int_list(raw: &str) -> Result<Vec<i32>, String> {
    let mut values = Vec::new();
    for part in raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；')) {
        if part.is_empty() {
            continue;
        }
        values.push(
            part.parse::<i32>()
                .map_err(|_| format!("无效整数：{part}"))?,
        );
    }
    Ok(values)
}

#[derive(Default)]
pub(super) struct QuestWorkspace {
    show_dialogue: bool,
    expand_fixed: bool,
    expand_selection: bool,
    expand_drops: bool,
    monster_names: HashMap<i32, Option<String>>,
    object_names: HashMap<i32, Option<String>>,
    draft: Option<QuestDraft>,
}

impl QuestWorkspace {
    pub(super) fn invalidate_source(&mut self) {
        self.monster_names.clear();
        self.object_names.clear();
        if self.draft.as_ref().is_some_and(|d| !d.dirty()) {
            self.draft = None;
        }
    }

    pub(super) fn reset_view(&mut self) {
        self.show_dialogue = false;
        self.expand_fixed = false;
        self.expand_selection = false;
        self.expand_drops = false;
        if self.draft.as_ref().is_some_and(|d| !d.dirty()) {
            self.draft = None;
        }
    }

    pub(super) fn has_draft(&self) -> bool {
        self.draft.as_ref().is_some_and(QuestDraft::dirty)
    }

    pub(super) fn dirty_path(&self) -> Option<&str> {
        self.draft
            .as_ref()
            .filter(|draft| draft.dirty())
            .map(|draft| draft.path.as_str())
    }

    pub(super) fn recovery_draft(&self) -> Option<&QuestDraft> {
        self.draft.as_ref().filter(|draft| draft.dirty())
    }

    pub(super) fn restore_draft(&mut self, draft: Option<QuestDraft>) {
        self.draft = draft.map(|mut draft| {
            // A persisted draft may only rebind by matching the original bytes.
            draft.revision.encoding_revision = u64::MAX;
            draft
        });
    }

    pub(super) fn pending_edit(
        &self,
        session: &WorkspaceSession,
    ) -> Result<Option<(Document, QuestEdit)>, String> {
        let Some(draft) = self.draft.as_ref().filter(|draft| draft.dirty()) else {
            return Ok(None);
        };
        let doc = super::load_form_document(session, &draft.path, View::Quest)?;
        let unchanged = draft.baseline_hash.map_or_else(
            || {
                draft.revision
                    == HistoryPosition::current(&session.history, session.encoding_revision)
            },
            |baseline| baseline == hash_bytes(doc.original()),
        );
        if !unchanged {
            return Err(format!("{} 的任务正文已变化，请核对草稿", draft.path));
        }
        Ok(Some((doc, draft.build_edit()?)))
    }

    pub(super) fn hash_draft(&self, state: &mut impl Hasher) {
        if let Some(draft) = &self.draft
            && draft.dirty()
        {
            draft.path.hash(state);
            draft.input.hash(state);
        }
    }

    pub(super) fn applied(&mut self, ui: &mut Ui<'_>) {
        self.draft = None;
        ui.close_dialog(QUEST_DIALOG);
    }

    fn monster_name<'a>(
        &'a mut self,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        id: i32,
    ) -> Option<&'a str> {
        if !self.monster_names.contains_key(&id) {
            let Some(path) = index.monsters.get(&id) else {
                self.monster_names.insert(id, None);
                return None;
            };
            let Ok(guard) = source.try_read() else {
                return None;
            };
            let name = guard.script_name(path);
            self.monster_names.insert(id, name);
        }
        self.monster_names.get(&id).and_then(|o| o.as_deref())
    }

    fn object_name<'a>(
        &'a mut self,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        id: i32,
    ) -> Option<&'a str> {
        if !self.object_names.contains_key(&id) {
            let Some(path) = index.passive_objects.get(&id) else {
                self.object_names.insert(id, None);
                return None;
            };
            let Ok(guard) = source.try_read() else {
                return None;
            };
            let name = guard.script_name(path);
            self.object_names.insert(id, name);
        }
        self.object_names.get(&id).and_then(|o| o.as_deref())
    }

    fn open_condition_editor(
        &mut self,
        ui: &mut Ui<'_>,
        path: &str,
        rev: HistoryPosition,
        baseline_hash: Option<u64>,
        q: &Quest,
    ) {
        let mut kind = q.condition.kind;
        let mut seeking = Vec::new();
        let mut meet_npc = q.npc.unwrap_or(0).to_string();
        let mut meet_extra = String::new();
        let mut clear_sub_type = q.condition.sub_type.unwrap_or(6);
        let mut clear_dungeon = "-1".to_owned();
        let mut clear_diff = -1;
        let mut clear_p1 = String::new();
        let mut clear_p2 = String::new();
        let mut hunt_monsters = Vec::new();
        let mut hunt_enemies = Vec::new();
        let mut clear_map = "0".to_owned();
        let mut clear_apc = String::new();
        let mut numeric = String::new();

        match &q.condition.data {
            QuestConditionData::Seeking(goals) => {
                seeking = goals
                    .iter()
                    .map(|g| (g.item_id.to_string(), g.count.to_string()))
                    .collect();
            }
            QuestConditionData::MeetNpc { npc_id, extra } => {
                meet_npc = npc_id.to_string();
                if let Some(ex) = extra {
                    meet_extra = ex.to_string();
                }
            }
            QuestConditionData::ConditionUnderClear(g) => {
                clear_sub_type = g.sub_type;
                clear_dungeon = g.dungeon_id.to_string();
                clear_diff = g.difficulty;
                clear_p1 = g.param1.map_or_else(String::new, |v| v.to_string());
                clear_p2 = g.param2.map_or_else(String::new, |v| v.to_string());
            }
            QuestConditionData::HuntMonster(goals) => {
                hunt_monsters = goals
                    .iter()
                    .map(|g| {
                        (
                            g.dungeon_id.to_string(),
                            g.difficulty,
                            g.monster_id.to_string(),
                            g.count.to_string(),
                        )
                    })
                    .collect();
            }
            QuestConditionData::HuntEnemy(goals) => {
                hunt_enemies = goals
                    .iter()
                    .map(|g| {
                        (
                            g.dungeon_id.to_string(),
                            g.difficulty,
                            g.enemy_id.to_string(),
                            g.enemy_type,
                            g.count.to_string(),
                        )
                    })
                    .collect();
            }
            QuestConditionData::ClearMap { map_id, apc_id } => {
                clear_map = map_id.to_string();
                clear_apc = apc_id.map_or_else(String::new, |v| v.to_string());
            }
            QuestConditionData::Numeric { values, .. } => {
                numeric = values
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" ");
            }
            QuestConditionData::Raw { .. } => {
                kind = ConditionKind::Seeking;
            }
        }
        if seeking.is_empty() {
            seeking.push(("0".into(), "1".into()));
        }
        if hunt_monsters.is_empty() {
            hunt_monsters.push(("-1".into(), -1, "1".into(), "1".into()));
        }
        if hunt_enemies.is_empty() {
            hunt_enemies.push(("-1".into(), -1, "1".into(), 1, "1".into()));
        }
        let initial = QuestDraftKind::Condition {
            kind,
            seeking,
            meet_npc,
            meet_extra,
            clear_sub_type,
            clear_dungeon,
            clear_diff,
            clear_p1,
            clear_p2,
            hunt_monsters,
            hunt_enemies,
            clear_map,
            clear_apc,
            numeric,
        };
        self.draft = Some(QuestDraft {
            path: path.to_owned(),
            revision: rev,
            baseline_hash,
            original: initial.clone(),
            input: initial,
            picker_query: String::new(),
            picker_cache_key: None,
            picker_hits: Vec::new(),
        });
        ui.open_dialog(QUEST_DIALOG);
    }

    fn open_reward_editor(
        &mut self,
        ui: &mut Ui<'_>,
        path: &str,
        rev: HistoryPosition,
        baseline_hash: Option<u64>,
        q: &Quest,
    ) {
        let mut gold = String::new();
        let mut gold_taken = false;
        let mut fixed = Vec::new();
        for item in &q.rewards.fixed {
            if !gold_taken && let RewardItem::Gold(amt) = *item {
                gold = amt.to_string();
                gold_taken = true;
            } else {
                fixed.push(RewardRowDraft::from_item(item));
            }
        }
        let selection = q
            .rewards
            .selection
            .iter()
            .map(RewardRowDraft::from_item)
            .collect();
        let special = q
            .rewards
            .special_values
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        let initial = QuestDraftKind::Rewards {
            kind: q.rewards.kind,
            gold,
            fixed,
            selection,
            special,
        };
        self.draft = Some(QuestDraft {
            path: path.to_owned(),
            revision: rev,
            baseline_hash,
            original: initial.clone(),
            input: initial,
            picker_query: String::new(),
            picker_cache_key: None,
            picker_hits: Vec::new(),
        });
        ui.open_dialog(QUEST_DIALOG);
    }

    fn open_drop_editor(
        &mut self,
        ui: &mut Ui<'_>,
        path: &str,
        rev: HistoryPosition,
        baseline_hash: Option<u64>,
        q: &Quest,
        source: DropSourceKind,
    ) {
        let rows: Vec<_> = q
            .drops
            .iter()
            .filter(|d| d.source == source)
            .map(DropRowDraft::from_row)
            .collect();
        let initial = QuestDraftKind::Drops { source, rows };
        self.draft = Some(QuestDraft {
            path: path.to_owned(),
            revision: rev,
            baseline_hash,
            original: initial.clone(),
            input: initial,
            picker_query: String::new(),
            picker_cache_key: None,
            picker_hits: Vec::new(),
        });
        ui.open_dialog(QUEST_DIALOG);
    }

    fn open_prereq_editor(
        &mut self,
        ui: &mut Ui<'_>,
        path: &str,
        rev: HistoryPosition,
        baseline_hash: Option<u64>,
        q: &Quest,
    ) {
        let initial = QuestDraftKind::Prerequisites {
            ids: q.prerequisites.clone(),
            manual_id: String::new(),
            manual_error: None,
        };
        self.draft = Some(QuestDraft {
            path: path.to_owned(),
            revision: rev,
            baseline_hash,
            original: initial.clone(),
            input: initial,
            picker_query: String::new(),
            picker_cache_key: None,
            picker_hits: Vec::new(),
        });
        ui.open_dialog(QUEST_DIALOG);
    }
}

impl GameDataUi {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn quest_detail(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        row_icons: &mut RowIcons,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        doc: &Document,
        writable: bool,
    ) -> Option<Action> {
        let Detail::Quest(q) = &doc.detail else {
            return None;
        };
        let path = self.location.path.clone();
        let node = index.quest_graph.get(&path)?;
        let current = &index.quests[node.entry];
        let mut action = None;
        let title = label(index, current);
        let theme = ui.theme();
        let mut visible_icons = Vec::new();
        let baseline_hash = || Some(hash_bytes(doc.original()));

        // 1. Header Card: NPC portrait + title + badges + quick actions
        let portrait = q
            .npc
            .and_then(|id| index.npc_info.get(&id))
            .and_then(|npc| {
                npc.portraits
                    .iter()
                    .find_map(|icon| self.bitmap(session, icon))
            });
        let card = Style::column()
            .w_fill()
            .p(12)
            .gap(8)
            .rounded(theme.radius)
            .border(1, theme.border)
            .bg(theme.surface);
        ui.container(card).children(|ui| {
            ui.row().w_fill().items_center().gap(12).children(|ui| {
                if let Some(bitmap) = portrait.as_ref() {
                    preview_bitmap(ui, bitmap, 64.0, "接取 NPC 头像");
                }
                ui.column().min_w(0).w_fill().gap(6).children(|ui| {
                    ui.heading(&title).truncate().tooltip(&title);
                    ui.flow().w_fill().gap(6).items_center().children(|ui| {
                        ui.badge(grade_label(q.grade));
                        let cond_badge = match &q.condition.data {
                            QuestConditionData::ConditionUnderClear(g) => {
                                format!("条件通关 · {}", clear_sub_type_label(g.sub_type))
                            }
                            _ => q.condition.kind.label().to_owned(),
                        };
                        ui.badge(&cond_badge);
                        if let (Some(lo), Some(hi)) = (q.min_level, q.max_level) {
                            ui.badge(format!("Lv.{lo}–{hi}"));
                        }
                        if let Some(diff) = &q.difficulty {
                            ui.badge(format!("难度 {diff}"));
                        }
                        if let Some(qp) = q.quest_point
                            && qp > 0
                        {
                            ui.badge(format!("QP +{qp}"));
                        }
                        if let Some(gm) = q.gold_multiple
                            && gm > 0
                        {
                            ui.badge(format!("金币倍率 {gm}%"));
                        }
                        if q.cant_giveup {
                            ui.badge("不可放弃");
                        }
                        if q.is_event {
                            ui.badge("活动");
                        }
                        if let Some(jc) = q.job_change
                            && jc > 0
                        {
                            let tag = match jc {
                                1 => "转职任务",
                                2 => "觉醒任务",
                                10 => "宠物进化",
                                20 => "副职业",
                                _ => "特殊转职",
                            };
                            ui.badge(tag);
                        }
                        if let Some(job) = &q.job
                            && !job.eq_ignore_ascii_case("[all]")
                        {
                            ui.badge(job_name(job.trim_matches(['[', ']'])));
                        } else if !q.target_characters.is_empty() {
                            ui.badge(format!("限定 {} 个职业分支", q.target_characters.len()));
                        }
                    });
                    // NPC links & quick convenience actions
                    ui.flow().w_fill().gap(6).items_center().children(|ui| {
                        if let Some(npc_id) = q.npc {
                            let label = npc_chip_label(index, "接取", npc_id);
                            if ui
                                .button(&label)
                                .small()
                                .ghost()
                                .tooltip("点击在 NPC 图鉴查看")
                                .disabled(!index.npcs.contains_key(&npc_id))
                                .clicked()
                            {
                                action = Some(Action::Npc(npc_id));
                            }
                        }
                        if let Some(c_npc) = q.complete_npc {
                            if c_npc < 0 || Some(c_npc) == q.npc {
                                ui.text("交付：同接取 NPC").text_sm().muted();
                            } else {
                                let label = npc_chip_label(index, "交付", c_npc);
                                if ui
                                    .button(&label)
                                    .small()
                                    .ghost()
                                    .tooltip("点击在 NPC 图鉴查看")
                                    .disabled(!index.npcs.contains_key(&c_npc))
                                    .clicked()
                                {
                                    action = Some(Action::Npc(c_npc));
                                }
                            }
                        }
                        if let Some(id) = current.id
                            && ui
                                .button(format!("复制 ID {id}"))
                                .small()
                                .ghost()
                                .icon(IconName::Copy)
                                .clicked()
                        {
                            ui.copy_text(id.to_string());
                            ui.toast(format!("已复制任务 ID：{id}"));
                        }
                        if writable
                            && q.condition.editable
                            && q.condition.kind != ConditionKind::MeetNpc
                            && ui
                                .button("设为对话完成")
                                .small()
                                .outline()
                                .tooltip("将完成条件一键改为与接取 NPC 对话即可完成")
                                .clicked()
                        {
                            let npc_id = q
                                .npc
                                .filter(|&id| id >= 0)
                                .or_else(|| q.complete_npc.filter(|&id| id >= 0))
                                .unwrap_or(0);
                            action = Some(Action::EditQuest(QuestEdit::SetCondition {
                                kind: ConditionKind::MeetNpc,
                                sub_type: Some(-1),
                                data: QuestConditionData::MeetNpc {
                                    npc_id,
                                    extra: None,
                                },
                            }));
                        }
                        if writable
                            && q.can_edit_all_drops()
                            && q.drops.iter().any(|d| d.rate < 100)
                            && ui
                                .button("掉落 100%")
                                .small()
                                .outline()
                                .tooltip("将此任务的所有任务掉落概率设为 100%")
                                .clicked()
                        {
                            action = Some(Action::EditQuest(QuestEdit::SetAllDropRates(100)));
                        }
                        if writable
                            && !q.prerequisites.is_empty()
                            && q.can_clear_prerequisites()
                            && ui
                                .button("清空前置")
                                .small()
                                .outline()
                                .tooltip("清除此任务的前置任务要求")
                                .clicked()
                        {
                            action =
                                Some(Action::EditQuest(QuestEdit::SetPrerequisites(Vec::new())));
                        }
                    });
                });
            });

            if !q.condition_message.is_empty() {
                ui.text(&q.condition_message)
                    .text_sm()
                    .muted()
                    .line_clamp(3)
                    .tooltip(&q.condition_message);
            }
            if !q.depend_message.is_empty() || !q.solve_message.is_empty() {
                if ui
                    .button(if self.quest.show_dialogue {
                        "收起任务对话"
                    } else {
                        "查看接取 / 完成对话"
                    })
                    .small()
                    .ghost()
                    .clicked()
                {
                    self.quest.show_dialogue = !self.quest.show_dialogue;
                }
                if self.quest.show_dialogue {
                    if !q.depend_message.is_empty() {
                        ui.text("接取对话").text_sm().font_medium();
                        ui.text(format_quest_dialogue(&q.depend_message, index))
                            .text_sm()
                            .muted();
                    }
                    if !q.solve_message.is_empty() {
                        ui.text("完成对话").text_sm().font_medium();
                        ui.text(format_quest_dialogue(&q.solve_message, index))
                            .text_sm()
                            .muted();
                    }
                }
            }
        });

        // 2. Quest Chain Graph (Prerequisites / Next / Relations / Collisions)
        let has_graph = !node.previous.is_empty()
            || !node.next.is_empty()
            || !node.relations.is_empty()
            || !node.collisions.is_empty()
            || (writable && q.prerequisites_editable);
        if has_graph {
            let section = Style::column()
                .w_fill()
                .p(12)
                .gap(8)
                .rounded(theme.radius)
                .border(1, theme.border)
                .bg(theme.surface);
            ui.container(section).children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("任务链与关系").font_medium();
                    ui.spacer();
                    if writable
                        && (q.prerequisites_editable
                            || (!q.prerequisites.is_empty() && q.can_clear_prerequisites()))
                        && ui.button("编辑前置任务").small().outline().clicked()
                    {
                        self.quest
                            .open_prereq_editor(ui, &path, self.revision, baseline_hash(), q);
                    }
                });
                if !node.previous.is_empty() || !node.next.is_empty() {
                    let wide = ui.available_width() >= 580. * theme.text_scale;
                    let graph = if wide {
                        ui.row().items_center()
                    } else {
                        ui.column()
                    };
                    graph.w_fill().gap(8).children(|ui| {
                        let arrow = if wide {
                            IconName::ArrowRight
                        } else {
                            IconName::ArrowDown
                        };
                        let mut link = |ui: &mut Ui<'_>, direction: &str, i: usize| {
                            let e = &index.quests[i];
                            let title = format!("{direction} {}", label(index, e));
                            let tip = format!("{title}\n{}", e.path);
                            if ui
                                .button(title)
                                .small()
                                .outline()
                                .w_fill()
                                .tooltip(tip)
                                .disabled(e.path == path)
                                .clicked()
                            {
                                action = Some(Action::Follow(6, e.path.clone()));
                            }
                        };
                        if !node.previous.is_empty() {
                            ui.column().min_w(0).w_fill().gap(4).children(|ui| {
                                for &(id, resolved) in &node.previous {
                                    if let Some(i) = resolved {
                                        link(ui, "前置 →", i);
                                    } else {
                                        ui.text(format!("前置 {id} · 未解析")).muted();
                                    }
                                }
                            });
                            ui.icon(arrow).size(16);
                        }
                        ui.text(entry_label(current, "当前任务"))
                            .font_medium()
                            .w_fill()
                            .truncate()
                            .tooltip(&title);
                        if !node.next.is_empty() {
                            ui.icon(arrow).size(16);
                            ui.column().min_w(0).w_fill().gap(4).children(|ui| {
                                for &i in &node.next {
                                    link(ui, "→ 后续", i);
                                }
                            });
                        }
                    });
                }
                if !node.relations.is_empty() {
                    ui.flow().w_fill().gap(6).items_center().children(|ui| {
                        ui.text("自动触发").text_sm().muted();
                        for &(id, resolved) in &node.relations {
                            if let Some(i) = resolved {
                                let e = &index.quests[i];
                                if ui
                                    .button(label(index, e))
                                    .small()
                                    .ghost()
                                    .tooltip(&e.path)
                                    .clicked()
                                {
                                    action = Some(Action::Follow(6, e.path.clone()));
                                }
                            } else {
                                ui.text(format!("任务 #{id} 未解析")).text_sm().muted();
                            }
                        }
                    });
                }
                if !node.collisions.is_empty() {
                    ui.flow().w_fill().gap(6).items_center().children(|ui| {
                        ui.text("互斥任务").text_sm().muted();
                        for &(id, resolved) in &node.collisions {
                            if let Some(i) = resolved {
                                let e = &index.quests[i];
                                if ui
                                    .button(label(index, e))
                                    .small()
                                    .ghost()
                                    .tooltip(&e.path)
                                    .clicked()
                                {
                                    action = Some(Action::Follow(6, e.path.clone()));
                                }
                            } else {
                                ui.text(format!("任务 #{id} 未解析")).text_sm().muted();
                            }
                        }
                    });
                }
                if node.previous.is_empty()
                    && node.next.is_empty()
                    && node.relations.is_empty()
                    && node.collisions.is_empty()
                {
                    ui.text("此任务暂无前置或后续任务链关联。")
                        .text_sm()
                        .muted();
                }
            });
        }

        // 3. Completion Conditions Card
        let cond_card = Style::column()
            .w_fill()
            .p(12)
            .gap(8)
            .rounded(theme.radius)
            .border(1, theme.border)
            .bg(theme.surface);
        ui.container(cond_card).children(|ui| {
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text("完成条件").font_medium();
                ui.badge(q.condition.kind.label());
                ui.spacer();
                if writable
                    && q.condition.editable
                    && ui
                        .button("编辑完成条件")
                        .icon(IconName::Edit)
                        .small()
                        .primary()
                        .clicked()
                {
                    self.quest
                        .open_condition_editor(ui, &path, self.revision, baseline_hash(), q);
                }
            });
            match &q.condition.data {
                QuestConditionData::Seeking(goals) => {
                    if goals.is_empty() {
                        ui.text("无收集目标（空）").text_sm().muted();
                    }
                    for g in goals {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            if g.item_id == 0 {
                                ui.badge("金币");
                                ui.text(format!("交付金币 × {}", g.count));
                            } else if let Some(next) = render_quest_item_button(
                                ui,
                                row_icons,
                                &mut visible_icons,
                                index,
                                g.item_id,
                                "任务需求",
                            ) {
                                action = Some(next);
                            }
                            if g.item_id > 0 {
                                ui.text(format!("× {}", g.count)).mono().font_medium();
                                ui.text(format!("#{}", g.item_id)).text_sm().muted().mono();
                            }
                        });
                    }
                }
                QuestConditionData::MeetNpc { npc_id, extra } => {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        let text = npc_chip_label(index, "对话 NPC", *npc_id);
                        if ui
                            .button(&text)
                            .small()
                            .outline()
                            .disabled(!index.npcs.contains_key(npc_id))
                            .clicked()
                        {
                            action = Some(Action::Npc(*npc_id));
                        }
                        if let Some(ex) = extra {
                            ui.text(format!("附加参数 {ex}")).text_sm().muted();
                        }
                    });
                }
                QuestConditionData::ConditionUnderClear(g) => {
                    let (p1_label, p2_label) = clear_sub_type_params(g.sub_type);
                    ui.flow().w_fill().gap(8).items_center().children(|ui| {
                        ui.badge(clear_sub_type_label(g.sub_type));
                        if let Some(next) = render_dungeon_link(ui, index, g.dungeon_id) {
                            action = Some(next);
                        }
                        ui.badge(difficulty_label(g.difficulty));
                        if let Some(p1) = g.param1 {
                            let label = p1_label.unwrap_or("参数 1");
                            if matches!(g.sub_type, 13 | 14) && p1 > 0 {
                                ui.text(format!("{label}：")).text_sm().muted();
                                if let Some(next) = render_quest_item_button(
                                    ui,
                                    row_icons,
                                    &mut visible_icons,
                                    index,
                                    p1,
                                    "目标道具",
                                ) {
                                    action = Some(next);
                                }
                            } else {
                                ui.text(format!("{label}：{p1}")).font_medium();
                            }
                        }
                        if let Some(p2) = g.param2 {
                            ui.text(format!("{}：{p2}", p2_label.unwrap_or("参数 2")))
                                .font_medium();
                        }
                    });
                }
                QuestConditionData::HuntMonster(goals) => {
                    if goals.is_empty() {
                        ui.text("无击杀目标（空）").text_sm().muted();
                    }
                    for g in goals {
                        let mob_name = self
                            .quest
                            .monster_name(source, index, g.monster_id)
                            .map(str::to_owned);
                        ui.flow().w_fill().gap(8).items_center().children(|ui| {
                            let mob_label = match &mob_name {
                                Some(name) => format!("怪物 · {name} ({})", g.monster_id),
                                None => format!("怪物 #{}", g.monster_id),
                            };
                            if let Some(mob_path) = index.monsters.get(&g.monster_id) {
                                if ui
                                    .button(&mob_label)
                                    .small()
                                    .outline()
                                    .tooltip(mob_path)
                                    .clicked()
                                {
                                    action = Some(Action::Source(mob_path.clone()));
                                }
                            } else {
                                ui.text(&mob_label).font_medium();
                            }
                            ui.text(format!("× {}", g.count)).mono().font_medium();
                            if let Some(next) = render_dungeon_link(ui, index, g.dungeon_id) {
                                action = Some(next);
                            }
                            ui.badge(difficulty_label(g.difficulty));
                        });
                    }
                }
                QuestConditionData::HuntEnemy(goals) => {
                    if goals.is_empty() {
                        ui.text("无击杀目标（空）").text_sm().muted();
                    }
                    for g in goals {
                        let (enemy_label, enemy_path) =
                            resolve_enemy(&mut self.quest, source, index, g.enemy_type, g.enemy_id);
                        ui.flow().w_fill().gap(8).items_center().children(|ui| {
                            ui.badge(enemy_type_label(g.enemy_type));
                            if let Some(p) = enemy_path {
                                if ui
                                    .button(&enemy_label)
                                    .small()
                                    .outline()
                                    .tooltip(&p)
                                    .clicked()
                                {
                                    action = Some(Action::Source(p));
                                }
                            } else {
                                ui.text(&enemy_label).font_medium();
                            }
                            ui.text(format!("× {}", g.count)).mono().font_medium();
                            if let Some(next) = render_dungeon_link(ui, index, g.dungeon_id) {
                                action = Some(next);
                            }
                            ui.badge(difficulty_label(g.difficulty));
                        });
                    }
                }
                QuestConditionData::ClearMap { map_id, apc_id } => {
                    ui.flow().w_fill().gap(8).items_center().children(|ui| {
                        ui.text(format!("通关房间地图 ID：{map_id}")).font_medium();
                        if let Some(apc) = apc_id {
                            let label = index.apc_name(*apc).map_or_else(
                                || format!("同行 APC #{apc}"),
                                |n| format!("同行 APC · {n} ({apc})"),
                            );
                            if let Some(p) = index.apcs.get(apc) {
                                if ui.button(&label).small().outline().tooltip(p).clicked() {
                                    action = Some(Action::Source(p.clone()));
                                }
                            } else {
                                ui.text(&label).muted();
                            }
                        }
                    });
                }
                QuestConditionData::Numeric { kind, values } => {
                    if values.is_empty() {
                        ui.text(format!("{}（无额外参数）", kind.label()))
                            .text_sm()
                            .muted();
                    } else {
                        let joined = values
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(" , ");
                        ui.text(format!("参数：{joined}")).mono().text_sm();
                    }
                }
                QuestConditionData::Raw { raw_type, values } => {
                    ui.text(format!("未识别的条件格式 {raw_type}：{}", values.join(" ")))
                        .text_sm()
                        .muted();
                }
            }
        });

        // 4. Completion Rewards Card
        let reward_card = Style::column()
            .w_fill()
            .p(12)
            .gap(8)
            .rounded(theme.radius)
            .border(1, theme.border)
            .bg(theme.surface);
        ui.container(reward_card).children(|ui| {
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text("完成奖励").font_medium();
                ui.badge(q.rewards.kind.label());
                if q.rewards.type_omitted {
                    ui.text("默认物品奖励").text_sm().muted();
                }
                ui.spacer();
                if writable
                    && q.rewards.editable
                    && ui
                        .button("编辑完成奖励")
                        .icon(IconName::Edit)
                        .small()
                        .primary()
                        .clicked()
                {
                    self.quest
                        .open_reward_editor(ui, &path, self.revision, baseline_hash(), q);
                }
            });

            if q.rewards.kind.uses_item_stream() {
                if q.rewards.fixed.is_empty() && q.rewards.selection.is_empty() {
                    ui.text("无固定或可选物品奖励").text_sm().muted();
                }
                if !q.rewards.fixed.is_empty() {
                    ui.text(format!("固定奖励（{} 项）", q.rewards.fixed.len()))
                        .text_sm()
                        .muted();
                    let role = if q.rewards.kind == RewardKind::Title {
                        "称号奖励"
                    } else {
                        "任务奖励"
                    };
                    let limit = if self.quest.expand_fixed {
                        q.rewards.fixed.len()
                    } else {
                        ROW_PREVIEW_LIMIT
                    };
                    for item in q.rewards.fixed.iter().take(limit) {
                        if let Some(next) =
                            render_reward_row(ui, row_icons, &mut visible_icons, index, item, role)
                        {
                            action = Some(next);
                        }
                    }
                    if q.rewards.fixed.len() > ROW_PREVIEW_LIMIT
                        && ui
                            .button(if self.quest.expand_fixed {
                                "收起固定奖励列表".into()
                            } else {
                                format!("展开全部 {} 项固定奖励", q.rewards.fixed.len())
                            })
                            .small()
                            .ghost()
                            .clicked()
                    {
                        self.quest.expand_fixed = !self.quest.expand_fixed;
                    }
                }
            } else {
                let vals = q
                    .rewards
                    .special_values
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" , ");
                ui.flow().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(format!("{}：", q.rewards.kind.label())).muted();
                    if q.rewards.kind == RewardKind::Hero
                        && let [dgn_id] = q.rewards.special_values.as_slice()
                    {
                        if let Some(next) = render_dungeon_link(ui, index, *dgn_id) {
                            action = Some(next);
                        }
                    } else {
                        ui.text(if vals.is_empty() {
                            "（无数值）"
                        } else {
                            &vals
                        })
                        .mono()
                        .font_medium();
                    }
                });
            }

            if !q.rewards.selection.is_empty() {
                ui.separator();
                ui.text(format!("可选奖励（{} 项）", q.rewards.selection.len()))
                    .text_sm()
                    .muted();
                let limit = if self.quest.expand_selection {
                    q.rewards.selection.len()
                } else {
                    ROW_PREVIEW_LIMIT
                };
                for item in q.rewards.selection.iter().take(limit) {
                    if let Some(next) = render_reward_row(
                        ui,
                        row_icons,
                        &mut visible_icons,
                        index,
                        item,
                        "可选奖励",
                    ) {
                        action = Some(next);
                    }
                }
                if q.rewards.selection.len() > ROW_PREVIEW_LIMIT
                    && ui
                        .button(if self.quest.expand_selection {
                            "收起可选奖励列表".into()
                        } else {
                            format!("展开全部 {} 项可选奖励", q.rewards.selection.len())
                        })
                        .small()
                        .ghost()
                        .clicked()
                {
                    self.quest.expand_selection = !self.quest.expand_selection;
                }
            }

            if !q.depend_give_items.is_empty() {
                ui.separator();
                ui.flow().w_fill().gap(6).items_center().children(|ui| {
                    ui.text("接取赠送").text_sm().muted();
                    for &(id, count) in &q.depend_give_items {
                        if let Some(next) = render_quest_item_button(
                            ui,
                            row_icons,
                            &mut visible_icons,
                            index,
                            id,
                            "接取赠送",
                        ) {
                            action = Some(next);
                        }
                        ui.text(format!("×{count}")).text_sm().mono().muted();
                    }
                });
            }
        });

        // 5. Quest Drops Card
        if !q.drops.is_empty() || (writable && q.can_edit_drops(DropSourceKind::Monster)) {
            let drop_card = Style::column()
                .w_fill()
                .p(12)
                .gap(8)
                .rounded(theme.radius)
                .border(1, theme.border)
                .bg(theme.surface);
            ui.container(drop_card).children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("任务掉落").font_medium();
                    if !q.drops.is_empty() {
                        ui.badge(format!("{} 条", q.drops.len()));
                    }
                    ui.spacer();
                    if writable && !q.drops.is_empty() {
                        if q.can_edit_all_drops()
                            && q.drops.iter().any(|d| d.rate < 100)
                            && ui.button("全部 100%").small().outline().clicked()
                        {
                            action = Some(Action::EditQuest(QuestEdit::SetAllDropRates(100)));
                        }
                        let mut present_sources: Vec<DropSourceKind> = Vec::new();
                        for d in &q.drops {
                            if !present_sources.contains(&d.source) && q.can_edit_drops(d.source) {
                                present_sources.push(d.source);
                            }
                        }
                        if present_sources.len() == 1 {
                            let src = present_sources[0];
                            if ui
                                .button("编辑任务掉落")
                                .icon(IconName::Edit)
                                .small()
                                .outline()
                                .clicked()
                            {
                                self.quest.open_drop_editor(
                                    ui,
                                    &path,
                                    self.revision,
                                    baseline_hash(),
                                    q,
                                    src,
                                );
                            }
                        } else {
                            for src in present_sources {
                                if ui
                                    .button(format!("编辑{}", src.label()))
                                    .icon(IconName::Edit)
                                    .small()
                                    .outline()
                                    .clicked()
                                {
                                    self.quest.open_drop_editor(
                                        ui,
                                        &path,
                                        self.revision,
                                        baseline_hash(),
                                        q,
                                        src,
                                    );
                                }
                            }
                        }
                    } else if writable {
                        for (src, btn_label) in [
                            (DropSourceKind::Monster, "添加怪物掉落"),
                            (DropSourceKind::Clear, "添加通关掉落"),
                        ] {
                            if q.can_edit_drops(src)
                                && ui
                                    .button(btn_label)
                                    .icon(IconName::Plus)
                                    .small()
                                    .ghost()
                                    .clicked()
                            {
                                self.quest.open_drop_editor(
                                    ui,
                                    &path,
                                    self.revision,
                                    baseline_hash(),
                                    q,
                                    src,
                                );
                            }
                        }
                    }
                });
                if q.drops.is_empty() {
                    ui.text("此任务暂无特定怪物/通关任务掉落配置。")
                        .text_sm()
                        .muted();
                } else {
                    let limit = if self.quest.expand_drops {
                        q.drops.len()
                    } else {
                        ROW_PREVIEW_LIMIT
                    };
                    for drop in q.drops.iter().take(limit) {
                        let (enemy_label, enemy_path) = if drop.source == DropSourceKind::Clear {
                            (String::new(), None)
                        } else {
                            resolve_enemy(
                                &mut self.quest,
                                source,
                                index,
                                drop.enemy_type,
                                drop.enemy_id,
                            )
                        };
                        let role = if drop.source == DropSourceKind::Clear {
                            "通关掉落"
                        } else {
                            "任务掉落"
                        };
                        ui.flow().w_fill().gap(6).items_center().children(|ui| {
                            ui.badge(drop.source.label());
                            if !enemy_label.is_empty() {
                                if let Some(p) = enemy_path {
                                    if ui
                                        .button(&enemy_label)
                                        .small()
                                        .ghost()
                                        .tooltip(&p)
                                        .clicked()
                                    {
                                        action = Some(Action::Source(p));
                                    }
                                } else {
                                    ui.text(&enemy_label).text_sm();
                                }
                            }
                            if drop.dungeon_id >= 0 {
                                if let Some(next) = render_dungeon_link(ui, index, drop.dungeon_id)
                                {
                                    action = Some(next);
                                }
                            } else {
                                ui.text("任意副本").text_sm().muted();
                            }
                            if drop.difficulty >= 0 {
                                ui.badge(difficulty_label(drop.difficulty));
                            }
                            if let Some(next) = render_quest_item_button(
                                ui,
                                row_icons,
                                &mut visible_icons,
                                index,
                                drop.item_id,
                                role,
                            ) {
                                action = Some(next);
                            }
                            ui.text(format!("×{}", drop.count)).text_sm().mono();
                            ui.text("掉落概率 %").text_sm().muted();
                            ui.text(format!("{}%", drop.rate))
                                .text_sm()
                                .mono()
                                .font_medium();
                            if drop.max_owned >= 0 {
                                ui.text(format!("上限 {}", drop.max_owned))
                                    .text_sm()
                                    .muted();
                            }
                        });
                    }
                    if q.drops.len() > ROW_PREVIEW_LIMIT
                        && ui
                            .button(if self.quest.expand_drops {
                                "收起掉落列表".into()
                            } else {
                                format!("展开全部 {} 条任务掉落", q.drops.len())
                            })
                            .small()
                            .ghost()
                            .clicked()
                    {
                        self.quest.expand_drops = !self.quest.expand_drops;
                    }
                }
            });
        }

        // 6. Basic Numeric Fields Form (NPC, Levels, Gold Multiple, QP)
        if q.partial || (q.basic_fields.is_empty() && q.fields.is_empty()) {
            ui.text("部分未识别或超出表单范围的字段仅在源脚本中显示。")
                .text_sm()
                .muted();
        }
        if !q.basic_fields.is_empty() {
            let basic_card = Style::column()
                .w_fill()
                .p(12)
                .gap(8)
                .rounded(theme.radius)
                .border(1, theme.border)
                .bg(theme.surface);
            ui.container(basic_card).children(|ui| {
                ui.text("基础属性").font_medium();
                if let Some(next) = form(
                    ui,
                    &mut self.form,
                    format!("quest:{path}"),
                    q.basic_fields.iter(),
                    writable,
                    doc,
                ) {
                    action = Some(next);
                }
            });
        }

        row_icons.collect_visible(visible_icons);

        // 7. Render Active Quest Modal Editor (Condition / Rewards / Drops / Prerequisites)
        if let Some(edit_action) = self.render_quest_dialog(ui, source, index, writable) {
            action = Some(edit_action);
        }

        action
    }

    fn render_quest_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        writable: bool,
    ) -> Option<Action> {
        let mut draft = self.quest.draft.take()?;
        if !ui.is_dialog_open(QUEST_DIALOG) {
            if !draft.dirty() {
                return None;
            }
            ui.open_dialog(QUEST_DIALOG);
        }
        let mut bound = draft.path == self.location.path && draft.revision == self.revision;
        if !bound
            && draft.path == self.location.path
            && let Some(h) = draft.baseline_hash
            && let Ok(g) = source.try_read()
            && hash_bytes(&g.read_file(&draft.path)) == h
        {
            draft.revision = self.revision;
            bound = true;
        }
        let title = match &draft.input {
            QuestDraftKind::Condition { .. } => "编辑任务完成条件",
            QuestDraftKind::Rewards { .. } => "编辑任务完成奖励",
            QuestDraftKind::Drops { .. } => "编辑任务掉落",
            QuestDraftKind::Prerequisites { .. } => "编辑前置任务",
        };
        let width = (ui.window_size().0 - 32.0).clamp(360.0, 640.0);
        let mut cancelled = false;
        let mut submit_action = None;

        ui.sheet(QUEST_DIALOG)
            .title(title)
            .size(width)
            .children(|ui| {
                ui.column().fill().min_h(0).gap(10).children(|ui| {
                    ui.scroll()
                        .fill()
                        .min_h(0)
                        .gap(10)
                        .children(|ui| match &mut draft.input {
                            QuestDraftKind::Condition {
                                kind,
                                seeking,
                                meet_npc,
                                meet_extra,
                                clear_sub_type,
                                clear_dungeon,
                                clear_diff,
                                clear_p1,
                                clear_p2,
                                hunt_monsters,
                                hunt_enemies,
                                clear_map,
                                clear_apc,
                                numeric,
                            } => {
                                let mut type_options: Vec<(ConditionKind, &'static str)> =
                                    ConditionKind::EDITABLE
                                        .into_iter()
                                        .map(|k| (k, k.label()))
                                        .collect();
                                if !ConditionKind::EDITABLE.contains(kind) {
                                    type_options.push((*kind, kind.label()));
                                }
                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    ui.text("条件类型").w(72).text_sm();
                                    ui.select(kind, &type_options)
                                        .w_fill()
                                        .aria_label("编辑完成条件类型");
                                });

                                match *kind {
                                    ConditionKind::Seeking => {
                                        ui.scroll().w_fill().max_h(190).gap(6).children(|ui| {
                                            let mut remove = None;
                                            let seeking_len = seeking.len();
                                            for (i, (id_s, cnt_s)) in seeking.iter_mut().enumerate()
                                            {
                                                let name_hint = id_s
                                                    .trim()
                                                    .parse::<i32>()
                                                    .ok()
                                                    .map(|id| {
                                                        if id == 0 {
                                                            "金币".to_owned()
                                                        } else {
                                                            item_label(index, id)
                                                        }
                                                    })
                                                    .unwrap_or_default();
                                                ui.key(("seek", i), |ui| {
                                                    ui.row()
                                                        .w_fill()
                                                        .gap(6)
                                                        .items_center()
                                                        .children(|ui| {
                                                            ui.text_input(id_s)
                                                                .w(110)
                                                                .placeholder("物品 ID (0=金币)")
                                                                .aria_label("收集物品 ID");
                                                            ui.text("×").text_sm();
                                                            ui.text_input(cnt_s)
                                                                .w(72)
                                                                .placeholder("数量")
                                                                .aria_label("收集数量");
                                                            ui.text(&name_hint)
                                                                .text_sm()
                                                                .muted()
                                                                .w_fill()
                                                                .truncate()
                                                                .tooltip(&name_hint);
                                                            if ui
                                                                .button("移除")
                                                                .icon(IconName::Trash)
                                                                .icon_only()
                                                                .small()
                                                                .ghost()
                                                                .tooltip("移除此收集目标")
                                                                .disabled(seeking_len <= 1)
                                                                .clicked()
                                                            {
                                                                remove = Some(i);
                                                            }
                                                        });
                                                });
                                            }
                                            if let Some(i) = remove {
                                                seeking.remove(i);
                                            }
                                        });
                                        ui.flow().w_fill().gap(6).children(|ui| {
                                            if ui.button("新增收集物品").small().outline().clicked()
                                            {
                                                seeking.push(("".into(), "1".into()));
                                            }
                                            if ui.button("添加金币需求").small().outline().clicked()
                                            {
                                                seeking.push(("0".into(), "1000".into()));
                                            }
                                            if ui.button("全部数量设为 1").small().ghost().clicked()
                                            {
                                                for (_, cnt) in seeking.iter_mut() {
                                                    *cnt = "1".into();
                                                }
                                            }
                                        });
                                        if let Some(picked_id) = inline_item_picker_cached(
                                            ui,
                                            index,
                                            &mut draft.picker_query,
                                            &mut draft.picker_cache_key,
                                            &mut draft.picker_hits,
                                            "添加收集",
                                        ) {
                                            if let Some(empty) = seeking
                                                .iter_mut()
                                                .find(|(id, _)| id.trim().is_empty())
                                            {
                                                empty.0 = picked_id.to_string();
                                            } else {
                                                seeking.push((picked_id.to_string(), "1".into()));
                                            }
                                        }
                                    }
                                    ConditionKind::MeetNpc => {
                                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                                            ui.text("目标 NPC").w(72).text_sm();
                                            ui.text_input(meet_npc)
                                                .w(110)
                                                .aria_label("目标 NPC 编号");
                                            if let Ok(id) = meet_npc.trim().parse::<i32>() {
                                                let hint = index
                                                    .npc_name(id)
                                                    .unwrap_or("未在 NPC 列表收录");
                                                ui.text(hint).text_sm().muted().truncate();
                                            }
                                        });
                                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                                            ui.text("附加参数").w(72).text_sm().muted();
                                            ui.text_input(meet_extra)
                                                .w(110)
                                                .placeholder("可选，默认留空")
                                                .aria_label("对话附加参数");
                                        });
                                        if let Some(picked_npc) = inline_npc_picker_cached(
                                            ui,
                                            index,
                                            &mut draft.picker_query,
                                            &mut draft.picker_cache_key,
                                            &mut draft.picker_hits,
                                        ) {
                                            *meet_npc = picked_npc.to_string();
                                        }
                                    }
                                    ConditionKind::ConditionUnderClear => {
                                        let sub_opts = select_options_with_current(
                                            &CLEAR_SUBTYPE_OPTIONS,
                                            *clear_sub_type,
                                            "自定义子条件",
                                        );
                                        let sub_refs: Vec<(i32, &str)> = sub_opts
                                            .iter()
                                            .map(|(k, v)| (*k, v.as_str()))
                                            .collect();
                                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                                            ui.text("通关子条件").w(72).text_sm();
                                            ui.select(clear_sub_type, &sub_refs)
                                                .w_fill()
                                                .aria_label("通关子条件");
                                        });
                                        let diff_opts = select_options_with_current(
                                            &DIFFICULTY_OPTIONS,
                                            *clear_diff,
                                            "指定难度",
                                        );
                                        let diff_refs: Vec<(i32, &str)> = diff_opts
                                            .iter()
                                            .map(|(k, v)| (*k, v.as_str()))
                                            .collect();
                                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                                            ui.text("目标副本").w(72).text_sm();
                                            ui.text_input(clear_dungeon)
                                                .w(96)
                                                .aria_label("目标副本 ID");
                                            ui.select(clear_diff, &diff_refs)
                                                .w(150)
                                                .aria_label("副本难度");
                                            if let Ok(id) = clear_dungeon.trim().parse::<i32>() {
                                                let hint = dungeon_display_name(index, id);
                                                ui.text(&hint)
                                                    .text_sm()
                                                    .muted()
                                                    .w_fill()
                                                    .truncate();
                                            }
                                        });
                                        let (p1_label, p2_label) =
                                            clear_sub_type_params(*clear_sub_type);
                                        if let Some(l1) = p1_label {
                                            ui.row().w_fill().gap(8).items_center().children(
                                                |ui| {
                                                    ui.text(l1).w(140).text_sm();
                                                    ui.text_input(clear_p1)
                                                        .w(120)
                                                        .placeholder(if *clear_sub_type == 6 {
                                                            "留空表示 1 次"
                                                        } else {
                                                            "数值"
                                                        })
                                                        .aria_label(l1);
                                                },
                                            );
                                        }
                                        if let Some(l2) = p2_label {
                                            ui.row().w_fill().gap(8).items_center().children(
                                                |ui| {
                                                    ui.text(l2).w(140).text_sm();
                                                    ui.text_input(clear_p2).w(120).aria_label(l2);
                                                },
                                            );
                                        }
                                        if let Some(dgn_id) = inline_dungeon_picker_cached(
                                            ui,
                                            index,
                                            &mut draft.picker_query,
                                            &mut draft.picker_cache_key,
                                            &mut draft.picker_hits,
                                        ) {
                                            *clear_dungeon = dgn_id.to_string();
                                        }
                                    }
                                    ConditionKind::HuntMonster => {
                                        ui.scroll().w_fill().max_h(190).gap(6).children(|ui| {
                                            let mut remove = None;
                                            let mob_len = hunt_monsters.len();
                                            for (i, (dgn, diff, mob, cnt)) in
                                                hunt_monsters.iter_mut().enumerate()
                                            {
                                                ui.key(("hmob", i), |ui| {
                                                    ui.row()
                                                        .w_fill()
                                                        .gap(6)
                                                        .items_center()
                                                        .children(|ui| {
                                                            ui.text_input(dgn)
                                                                .w(68)
                                                                .placeholder("副本")
                                                                .aria_label("副本 ID");
                                                            let diff_opts =
                                                                select_options_with_current(
                                                                    &DIFFICULTY_OPTIONS,
                                                                    *diff,
                                                                    "指定难度",
                                                                );
                                                            let diff_refs: Vec<(i32, &str)> =
                                                                diff_opts
                                                                    .iter()
                                                                    .map(|(k, v)| (*k, v.as_str()))
                                                                    .collect();
                                                            ui.select(diff, &diff_refs)
                                                                .w(140)
                                                                .aria_label("难度");
                                                            ui.text_input(mob)
                                                                .w(88)
                                                                .placeholder("怪物 ID")
                                                                .aria_label("怪物 ID");
                                                            ui.text("×").text_sm();
                                                            ui.text_input(cnt)
                                                                .w(64)
                                                                .placeholder("数量")
                                                                .aria_label("击杀数量");
                                                            if ui
                                                                .button("移除")
                                                                .icon(IconName::Trash)
                                                                .icon_only()
                                                                .small()
                                                                .ghost()
                                                                .tooltip("移除此击杀怪物目标")
                                                                .disabled(mob_len <= 1)
                                                                .clicked()
                                                            {
                                                                remove = Some(i);
                                                            }
                                                        });
                                                });
                                            }
                                            if let Some(i) = remove {
                                                hunt_monsters.remove(i);
                                            }
                                        });
                                        ui.flow().w_fill().gap(6).children(|ui| {
                                            if ui.button("新增击杀怪物").small().outline().clicked()
                                            {
                                                hunt_monsters.push((
                                                    "-1".into(),
                                                    -1,
                                                    "".into(),
                                                    "1".into(),
                                                ));
                                            }
                                            if ui.button("全部数量设为 1").small().ghost().clicked()
                                            {
                                                for (_, _, _, cnt) in hunt_monsters.iter_mut() {
                                                    *cnt = "1".into();
                                                }
                                            }
                                        });
                                    }
                                    ConditionKind::HuntEnemy => {
                                        ui.scroll().w_fill().max_h(190).gap(6).children(|ui| {
                                            let mut remove = None;
                                            let enemy_len = hunt_enemies.len();
                                            for (i, (dgn, diff, enemy, etype, cnt)) in
                                                hunt_enemies.iter_mut().enumerate()
                                            {
                                                ui.key(("henemy", i), |ui| {
                                                    ui.row()
                                                        .w_fill()
                                                        .gap(6)
                                                        .items_center()
                                                        .children(|ui| {
                                                            ui.text_input(dgn)
                                                                .w(62)
                                                                .placeholder("副本")
                                                                .aria_label("副本 ID");
                                                            let diff_opts =
                                                                select_options_with_current(
                                                                    &DIFFICULTY_OPTIONS,
                                                                    *diff,
                                                                    "指定难度",
                                                                );
                                                            let diff_refs: Vec<(i32, &str)> =
                                                                diff_opts
                                                                    .iter()
                                                                    .map(|(k, v)| (*k, v.as_str()))
                                                                    .collect();
                                                            ui.select(diff, &diff_refs)
                                                                .w(108)
                                                                .aria_label("难度");
                                                            let etype_opts =
                                                                select_options_with_current(
                                                                    &ENEMY_TYPE_OPTIONS,
                                                                    *etype,
                                                                    "未知类型",
                                                                );
                                                            let etype_refs: Vec<(i32, &str)> =
                                                                etype_opts
                                                                    .iter()
                                                                    .map(|(k, v)| (*k, v.as_str()))
                                                                    .collect();
                                                            ui.select(etype, &etype_refs)
                                                                .w(98)
                                                                .aria_label("敌人类型");
                                                            ui.text_input(enemy)
                                                                .w(78)
                                                                .placeholder("敌人 ID")
                                                                .aria_label("敌人 ID");
                                                            ui.text("×").text_sm();
                                                            ui.text_input(cnt)
                                                                .w(56)
                                                                .placeholder("数量")
                                                                .aria_label("击杀数量");
                                                            if ui
                                                                .button("移除")
                                                                .icon(IconName::Trash)
                                                                .icon_only()
                                                                .small()
                                                                .ghost()
                                                                .tooltip("移除此击杀敌人目标")
                                                                .disabled(enemy_len <= 1)
                                                                .clicked()
                                                            {
                                                                remove = Some(i);
                                                            }
                                                        });
                                                });
                                            }
                                            if let Some(i) = remove {
                                                hunt_enemies.remove(i);
                                            }
                                        });
                                        ui.flow().w_fill().gap(6).children(|ui| {
                                            if ui.button("新增击杀敌人").small().outline().clicked()
                                            {
                                                hunt_enemies.push((
                                                    "-1".into(),
                                                    -1,
                                                    "".into(),
                                                    1,
                                                    "1".into(),
                                                ));
                                            }
                                            if ui.button("全部数量设为 1").small().ghost().clicked()
                                            {
                                                for (_, _, _, _, cnt) in hunt_enemies.iter_mut() {
                                                    *cnt = "1".into();
                                                }
                                            }
                                        });
                                    }
                                    ConditionKind::ClearMap => {
                                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                                            ui.text("目标地图 ID").w(90).text_sm();
                                            ui.text_input(clear_map)
                                                .w(120)
                                                .aria_label("目标地图 ID");
                                        });
                                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                                            ui.text("同行 APC ID").w(90).text_sm();
                                            ui.text_input(clear_apc)
                                                .w(120)
                                                .placeholder("可选，留空为普通通关")
                                                .aria_label("同行 APC ID");
                                            if let Ok(id) = clear_apc.trim().parse::<i32>()
                                                && let Some(name) = index.apc_name(id)
                                            {
                                                ui.text(name).text_sm().muted().truncate();
                                            }
                                        });
                                    }
                                    _ => {
                                        ui.text("整数参数（空格或逗号分隔）").text_sm().muted();
                                        ui.text_input(numeric).w_fill().aria_label("条件整数参数");
                                    }
                                }
                            }
                            QuestDraftKind::Rewards {
                                kind,
                                gold,
                                fixed,
                                selection,
                                special,
                            } => {
                                let mut reward_options: Vec<(RewardKind, &'static str)> =
                                    RewardKind::EDITABLE
                                        .into_iter()
                                        .map(|k| (k, k.label()))
                                        .collect();
                                if !RewardKind::EDITABLE.contains(kind) {
                                    reward_options.push((*kind, kind.label()));
                                }
                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    ui.text("奖励类型").w(72).text_sm();
                                    ui.select(kind, &reward_options)
                                        .w_fill()
                                        .aria_label("奖励类型");
                                });

                                if kind.uses_item_stream() {
                                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                                        ui.text("金币奖励").w(72).text_sm();
                                        ui.text_input(gold)
                                            .w(148)
                                            .placeholder("留空=无，0=自动")
                                            .aria_label("金币奖励");
                                        ui.text("0 表示按难度与金币倍率自动计算").text_sm().muted();
                                    });

                                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                                        ui.text(format!("固定奖励物品（{}）", fixed.len()))
                                            .text_sm()
                                            .font_medium();
                                        ui.spacer();
                                        if ui.button("新增固定").small().outline().clicked() {
                                            fixed.push(RewardRowDraft {
                                                item_id: String::new(),
                                                count: "1".into(),
                                                job_specific: false,
                                                job: 0,
                                                grow: "-1".into(),
                                            });
                                        }
                                    });
                                    if !fixed.is_empty() {
                                        render_reward_draft_list(ui, index, "fixed", fixed);
                                    }

                                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                                        ui.text(format!("可选奖励物品（{}）", selection.len()))
                                            .text_sm()
                                            .font_medium();
                                        ui.spacer();
                                        if ui.button("新增可选").small().outline().clicked() {
                                            selection.push(RewardRowDraft {
                                                item_id: String::new(),
                                                count: "1".into(),
                                                job_specific: false,
                                                job: 0,
                                                grow: "-1".into(),
                                            });
                                        }
                                    });
                                    if !selection.is_empty() {
                                        render_reward_draft_list(ui, index, "sel", selection);
                                    }

                                    if let Some((picked_id, to_selection)) =
                                        inline_reward_item_picker_cached(
                                            ui,
                                            index,
                                            &mut draft.picker_query,
                                            &mut draft.picker_cache_key,
                                            &mut draft.picker_hits,
                                        )
                                    {
                                        let target = if to_selection { selection } else { fixed };
                                        if let Some(empty) =
                                            target.iter_mut().find(|r| r.item_id.trim().is_empty())
                                        {
                                            empty.item_id = picked_id.to_string();
                                        } else {
                                            target.push(RewardRowDraft {
                                                item_id: picked_id.to_string(),
                                                count: "1".into(),
                                                job_specific: false,
                                                job: 0,
                                                grow: "-1".into(),
                                            });
                                        }
                                    }
                                } else {
                                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                                        ui.text("奖励参数").w(72).text_sm();
                                        ui.text_input(special)
                                            .w_fill()
                                            .placeholder("整数参数，例如转职编号 / 副本 ID")
                                            .aria_label("特殊奖励参数");
                                    });
                                    if *kind == RewardKind::Hero
                                        && let Ok(id) = special.trim().parse::<i32>()
                                    {
                                        ui.text(dungeon_display_name(index, id)).text_sm().muted();
                                    }
                                }
                            }
                            QuestDraftKind::Drops { source, rows } => {
                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    ui.badge(source.label());
                                    ui.spacer();
                                    if ui.button("新增掉落行").small().outline().clicked() {
                                        rows.push(DropRowDraft {
                                            enemy_id: "0".into(),
                                            enemy_type: 1,
                                            dungeon_id: "-1".into(),
                                            difficulty: -1,
                                            item_id: String::new(),
                                            count: "1".into(),
                                            rate: "100".into(),
                                            max_owned: "-1".into(),
                                        });
                                    }
                                    if !rows.is_empty()
                                        && ui.button("全部概率 100%").small().ghost().clicked()
                                    {
                                        for r in rows.iter_mut() {
                                            r.rate = "100".into();
                                        }
                                    }
                                });
                                ui.scroll().w_fill().max_h(210).gap(6).children(|ui| {
                                    let mut remove = None;
                                    for (i, r) in rows.iter_mut().enumerate() {
                                        ui.key(("drop-edit", i), |ui| {
                                            ui.flow().w_fill().gap(4).items_center().children(
                                                |ui| {
                                                    if *source != DropSourceKind::Clear {
                                                        ui.text_input(&mut r.enemy_id)
                                                            .w(66)
                                                            .placeholder("敌人ID")
                                                            .aria_label("敌人 ID");
                                                    }
                                                    if *source == DropSourceKind::Enemy {
                                                        let etype_opts =
                                                            select_options_with_current(
                                                                &ENEMY_TYPE_OPTIONS,
                                                                r.enemy_type,
                                                                "未知类型",
                                                            );
                                                        let etype_refs: Vec<(i32, &str)> =
                                                            etype_opts
                                                                .iter()
                                                                .map(|(k, v)| (*k, v.as_str()))
                                                                .collect();
                                                        ui.select(&mut r.enemy_type, &etype_refs)
                                                            .w(88)
                                                            .aria_label("敌人类型");
                                                    }
                                                    ui.text_input(&mut r.dungeon_id)
                                                        .w(58)
                                                        .placeholder("副本")
                                                        .aria_label("副本 ID");
                                                    let diff_opts = select_options_with_current(
                                                        &DIFFICULTY_OPTIONS,
                                                        r.difficulty,
                                                        "指定难度",
                                                    );
                                                    let diff_refs: Vec<(i32, &str)> = diff_opts
                                                        .iter()
                                                        .map(|(k, v)| (*k, v.as_str()))
                                                        .collect();
                                                    ui.select(&mut r.difficulty, &diff_refs)
                                                        .w(96)
                                                        .aria_label("难度");
                                                    ui.text_input(&mut r.item_id)
                                                        .w(78)
                                                        .placeholder("物品ID")
                                                        .aria_label("掉落物品 ID");
                                                    ui.text_input(&mut r.count)
                                                        .w(46)
                                                        .placeholder("数")
                                                        .aria_label("数量");
                                                    ui.text_input(&mut r.rate)
                                                        .w(50)
                                                        .placeholder("%")
                                                        .aria_label("概率");
                                                    ui.text_input(&mut r.max_owned)
                                                        .w(52)
                                                        .placeholder("上限")
                                                        .aria_label("获得上限");
                                                    if ui
                                                        .button("删除")
                                                        .icon(IconName::Trash)
                                                        .icon_only()
                                                        .small()
                                                        .ghost()
                                                        .tooltip("删除此掉落行")
                                                        .clicked()
                                                    {
                                                        remove = Some(i);
                                                    }
                                                },
                                            );
                                        });
                                    }
                                    if let Some(i) = remove {
                                        rows.remove(i);
                                    }
                                });
                                if let Some(picked_id) = inline_item_picker_cached(
                                    ui,
                                    index,
                                    &mut draft.picker_query,
                                    &mut draft.picker_cache_key,
                                    &mut draft.picker_hits,
                                    "添加掉落物品",
                                ) {
                                    if let Some(empty) =
                                        rows.iter_mut().find(|r| r.item_id.trim().is_empty())
                                    {
                                        empty.item_id = picked_id.to_string();
                                    } else {
                                        rows.push(DropRowDraft {
                                            enemy_id: "0".into(),
                                            enemy_type: 1,
                                            dungeon_id: "-1".into(),
                                            difficulty: -1,
                                            item_id: picked_id.to_string(),
                                            count: "1".into(),
                                            rate: "100".into(),
                                            max_owned: "-1".into(),
                                        });
                                    }
                                }
                            }
                            QuestDraftKind::Prerequisites {
                                ids,
                                manual_id,
                                manual_error,
                            } => {
                                let quest_root = draft.path.split('/').next().unwrap_or("");
                                ui.row().w_fill().gap(6).items_center().children(|ui| {
                                    ui.text(format!("当前前置任务（{}）", ids.len()))
                                        .text_sm()
                                        .font_medium();
                                    ui.spacer();
                                    if !ids.is_empty()
                                        && ui.button("清空全部").small().ghost().clicked()
                                    {
                                        ids.clear();
                                    }
                                });
                                let mut remove = None;
                                ui.flow().w_fill().gap(6).children(|ui| {
                                    for (i, &qid) in ids.iter().enumerate() {
                                        let name = index
                                            .quest_entry_in_root(quest_root, qid)
                                            .map(|e| label(index, e))
                                            .unwrap_or_else(|| format!("任务 #{qid}"));
                                        if ui
                                            .button(format!("{name}  ×"))
                                            .small()
                                            .outline()
                                            .tooltip("点击移除此前置任务")
                                            .clicked()
                                        {
                                            remove = Some(i);
                                        }
                                    }
                                });
                                if let Some(i) = remove {
                                    ids.remove(i);
                                }
                                ui.row().w_fill().gap(6).items_center().children(|ui| {
                                    let enter = ui
                                        .text_input(manual_id)
                                        .w(130)
                                        .placeholder("输入任务 ID")
                                        .aria_label("前置任务 ID")
                                        .submitted();
                                    let add = ui.button("按 ID 添加").small().outline().clicked();
                                    if enter || add {
                                        match manual_id.trim().parse::<i32>() {
                                            Ok(qid) if qid >= 0 => {
                                                if !ids.contains(&qid) {
                                                    ids.push(qid);
                                                }
                                                manual_id.clear();
                                                *manual_error = None;
                                            }
                                            _ => {
                                                *manual_error =
                                                    Some("请输入非负整数任务 ID".into());
                                            }
                                        }
                                    }
                                });
                                if let Some(err) = manual_error.as_deref() {
                                    let danger = ui.theme().danger;
                                    ui.text(err).text_sm().text_color(danger);
                                }
                                if let Some(picked_qid) = inline_quest_picker_cached(
                                    ui,
                                    index,
                                    quest_root,
                                    &mut draft.picker_query,
                                    &mut draft.picker_cache_key,
                                    &mut draft.picker_hits,
                                ) && !ids.contains(&picked_qid)
                                {
                                    ids.push(picked_qid);
                                }
                            }
                        });

                    ui.separator();
                    let built = draft.build_edit();
                    let warning_color = ui.theme().warning;
                    let danger_color = ui.theme().danger;
                    if !bound {
                        ui.text("源任务已切换或变更，草稿仅供核对。")
                            .text_sm()
                            .text_color(warning_color);
                    }
                    if let Err(err) = &built {
                        ui.text(err).text_sm().text_color(danger_color);
                    }
                    ui.row().w_fill().justify_end().gap(8).children(|ui| {
                        if ui.button("取消").outline().clicked() {
                            cancelled = true;
                            ui.close_dialog(QUEST_DIALOG);
                        }
                        if ui
                            .button("确认修改")
                            .primary()
                            .disabled(!writable || !bound || !draft.dirty() || built.is_err())
                            .clicked()
                            && let Ok(edit) = built
                        {
                            submit_action = Some(Action::EditQuest(edit));
                        }
                    });
                });
            });

        if !cancelled && !ui.dialog_dismissed(QUEST_DIALOG) {
            self.quest.draft = Some(draft);
        }
        submit_action
    }
}

fn npc_chip_label(index: &GameIndex, prefix: &str, id: i32) -> String {
    match index.npc_name(id) {
        Some(name) => format!("{prefix}：{id} · {name}"),
        None => format!("{prefix}：NPC #{id}"),
    }
}

fn dungeon_display_name(index: &GameIndex, id: i32) -> String {
    match id {
        -1 => "任意副本 (-1)".into(),
        -2 => "紧急任务池 (-2)".into(),
        -3 => "适当等级副本 (-3)".into(),
        _ => match index.dungeon_name(id) {
            Some(name) => format!("{id} · {name}"),
            None => format!("副本 #{id}"),
        },
    }
}

fn render_dungeon_link(ui: &mut Ui<'_>, index: &GameIndex, id: i32) -> Option<Action> {
    let label = dungeon_display_name(index, id);
    if let Some(path) = index.dungeons.get(&id) {
        if ui.button(&label).small().outline().tooltip(path).clicked() {
            return Some(Action::Source(path.clone()));
        }
    } else {
        ui.text(&label).text_sm().muted();
    }
    None
}

fn render_quest_item_button(
    ui: &mut Ui<'_>,
    row_icons: &mut RowIcons,
    visible: &mut Vec<String>,
    index: &GameIndex,
    id: i32,
    role: &str,
) -> Option<Action> {
    if let Some(e) = index.item(id) {
        row_icons.queue_visible(visible, &e.path);
        let bitmap = row_icons.get(&e.path).and_then(|r| r.bitmap.as_ref());
        let label = format!("{role} · {}", index.item_name(e));
        let mut btn = ui.button(&label).small().tooltip(&e.path);
        if let Some(bmp) = bitmap {
            btn = btn.icon(bmp);
        }
        if btn.clicked() {
            return Some(Action::Item(e.path.clone()));
        }
    } else {
        ui.text(format!("{role} · {id} 未注册")).muted();
    }
    None
}

fn render_reward_row(
    ui: &mut Ui<'_>,
    row_icons: &mut RowIcons,
    visible: &mut Vec<String>,
    index: &GameIndex,
    item: &RewardItem,
    role: &str,
) -> Option<Action> {
    let mut action = None;
    ui.flow()
        .w_fill()
        .gap(8)
        .items_center()
        .children(|ui| match *item {
            RewardItem::Gold(amt) => {
                ui.badge("金币");
                if amt == 0 {
                    ui.text("按难度与金币倍率自动计算").text_sm().muted();
                } else {
                    ui.text(format!("{amt} 金币")).mono().font_medium();
                }
            }
            RewardItem::Item { id, count } => {
                if let Some(next) =
                    render_quest_item_button(ui, row_icons, visible, index, id, role)
                {
                    action = Some(next);
                }
                ui.text(format!("× {count}")).mono().font_medium();
                ui.text(format!("#{id}")).text_sm().muted().mono();
            }
            RewardItem::JobItem {
                id,
                job,
                grow_type,
                count,
            } => {
                let grow_label = if grow_type < 0 {
                    "全转职".to_owned()
                } else {
                    format!("转职 {grow_type}")
                };
                ui.badge(format!("{} · {grow_label}", job_id_label(job)));
                if let Some(next) =
                    render_quest_item_button(ui, row_icons, visible, index, id, role)
                {
                    action = Some(next);
                }
                ui.text(format!("× {count}")).mono().font_medium();
                ui.text(format!("#{id}")).text_sm().muted().mono();
            }
        });
    action
}

fn resolve_enemy(
    quest: &mut QuestWorkspace,
    source: &Arc<RwLock<Source>>,
    index: &GameIndex,
    enemy_type: i32,
    enemy_id: i32,
) -> (String, Option<String>) {
    match enemy_type {
        1 => {
            let path = index.monsters.get(&enemy_id).cloned();
            let label = match quest.monster_name(source, index, enemy_id) {
                Some(name) => format!("{name} ({enemy_id})"),
                None => format!("怪物 #{enemy_id}"),
            };
            (label, path)
        }
        2 => {
            let path = index.apcs.get(&enemy_id).cloned();
            let label = match index.apc_name(enemy_id) {
                Some(name) => format!("{name} ({enemy_id})"),
                None => format!("APC #{enemy_id}"),
            };
            (label, path)
        }
        3 => {
            let path = index.passive_objects.get(&enemy_id).cloned();
            let label = match quest.object_name(source, index, enemy_id) {
                Some(name) => format!("{name} ({enemy_id})"),
                None => format!("对象 #{enemy_id}"),
            };
            (label, path)
        }
        _ => (format!("敌人 #{enemy_id}"), None),
    }
}

fn render_reward_draft_list(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    prefix: &str,
    rows: &mut Vec<RewardRowDraft>,
) {
    ui.scroll().w_fill().max_h(130).gap(6).children(|ui| {
        let mut remove = None;
        for (i, r) in rows.iter_mut().enumerate() {
            let hint = r
                .item_id
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|&id| id > 0)
                .map(|id| item_label(index, id))
                .unwrap_or_default();
            ui.key((prefix, i), |ui| {
                ui.flow().w_fill().gap(4).items_center().children(|ui| {
                    ui.text_input(&mut r.item_id)
                        .w(86)
                        .placeholder("物品 ID")
                        .aria_label("奖励物品 ID");
                    ui.text("×").text_sm();
                    ui.text_input(&mut r.count)
                        .w(54)
                        .placeholder("数量")
                        .aria_label("奖励数量");
                    if ui
                        .button(if r.job_specific {
                            "职业限定"
                        } else {
                            "通用"
                        })
                        .small()
                        .ghost()
                        .tooltip("切换通用奖励与 [job] 职业专属奖励")
                        .clicked()
                    {
                        r.job_specific = !r.job_specific;
                    }
                    if r.job_specific {
                        let job_opts =
                            select_options_with_current(&JOB_ID_OPTIONS, r.job, "其他职业");
                        let job_refs: Vec<(i32, &str)> =
                            job_opts.iter().map(|(k, v)| (*k, v.as_str())).collect();
                        ui.select(&mut r.job, &job_refs)
                            .w(122)
                            .aria_label("限定职业");
                        ui.text_input(&mut r.grow)
                            .w(44)
                            .placeholder("-1")
                            .aria_label("转职编号");
                    }
                    ui.text(&hint).text_sm().muted().truncate().tooltip(&hint);
                    if ui
                        .button("移除")
                        .icon(IconName::Trash)
                        .icon_only()
                        .small()
                        .ghost()
                        .tooltip("移除此奖励项")
                        .clicked()
                    {
                        remove = Some(i);
                    }
                });
            });
        }
        if let Some(i) = remove {
            rows.remove(i);
        }
    });
}

fn refresh_item_picker_cache(
    index: &GameIndex,
    q: &str,
    cache_key: &mut Option<(u8, String)>,
    hits: &mut Vec<(i32, String, String)>,
) {
    if cache_key.as_ref().is_some_and(|(k, s)| *k == 1 && s == q) {
        return;
    }
    hits.clear();
    let id = q.parse::<i32>().ok().filter(|&n| n > 0);
    let indices: Vec<usize> = if let Some(id) = id {
        index.item_index(id).into_iter().collect()
    } else {
        index.matching_listing_items(q).take(12).collect()
    };
    for i in indices {
        let e = &index.items[i];
        if let Some(item_id) = e.id {
            hits.push((item_id, entry_label(e, index.item_name(e)), e.path.clone()));
        }
    }
    *cache_key = Some((1, q.to_owned()));
}

fn inline_item_picker_cached(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    query: &mut String,
    cache_key: &mut Option<(u8, String)>,
    hits: &mut Vec<(i32, String, String)>,
    action_label: &str,
) -> Option<i32> {
    ui.separator();
    ui.text_input(query)
        .w_fill()
        .placeholder("搜索物品名称或 ID 快速填入…")
        .aria_label("搜索物品快速填入");
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    refresh_item_picker_cache(index, &q, cache_key, hits);
    if hits.is_empty() {
        ui.text("没有匹配的已登记物品").text_sm().muted();
        return None;
    }
    let mut picked = None;
    ui.scroll().w_fill().max_h(110).gap(3).children(|ui| {
        for (item_id, text, path) in hits.iter() {
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text(text).text_sm().w_fill().truncate().tooltip(path);
                if ui.button(action_label).small().ghost().clicked() {
                    picked = Some(*item_id);
                }
            });
        }
    });
    picked
}

fn inline_reward_item_picker_cached(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    query: &mut String,
    cache_key: &mut Option<(u8, String)>,
    hits: &mut Vec<(i32, String, String)>,
) -> Option<(i32, bool)> {
    ui.separator();
    ui.text_input(query)
        .w_fill()
        .placeholder("搜索物品名称或 ID，快速加入固定或可选奖励…")
        .aria_label("搜索奖励物品");
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    refresh_item_picker_cache(index, &q, cache_key, hits);
    if hits.is_empty() {
        ui.text("没有匹配的已登记物品").text_sm().muted();
        return None;
    }
    let mut picked = None;
    ui.scroll().w_fill().max_h(110).gap(3).children(|ui| {
        for (item_id, text, path) in hits.iter() {
            ui.row().w_fill().gap(6).items_center().children(|ui| {
                ui.text(text).text_sm().w_fill().truncate().tooltip(path);
                if ui.button("加固定").small().ghost().clicked() {
                    picked = Some((*item_id, false));
                }
                if ui.button("加可选").small().ghost().clicked() {
                    picked = Some((*item_id, true));
                }
            });
        }
    });
    picked
}

fn inline_npc_picker_cached(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    query: &mut String,
    cache_key: &mut Option<(u8, String)>,
    hits: &mut Vec<(i32, String, String)>,
) -> Option<i32> {
    ui.separator();
    ui.text_input(query)
        .w_fill()
        .placeholder("搜索 NPC 名称或 ID 快速选择…")
        .aria_label("搜索 NPC");
    let q = query.trim().to_lowercase();
    if !cache_key.as_ref().is_some_and(|(k, s)| *k == 2 && s == &q) {
        hits.clear();
        for (&id, path) in &index.npcs {
            let name = index.npc_name(id).unwrap_or(short(path));
            let ok =
                q.is_empty() || id.to_string().contains(&q) || name.to_lowercase().contains(&q);
            if ok {
                hits.push((id, format!("{id} · {name}"), String::new()));
                if hits.len() >= 12 {
                    break;
                }
            }
        }
        *cache_key = Some((2, q));
    }
    if hits.is_empty() {
        ui.text("没有匹配的 NPC").text_sm().muted();
        return None;
    }
    let mut picked = None;
    ui.scroll().w_fill().max_h(110).gap(3).children(|ui| {
        for (id, text, _) in hits.iter() {
            if ui.button(text).small().ghost().w_fill().clicked() {
                picked = Some(*id);
            }
        }
    });
    picked
}

fn inline_dungeon_picker_cached(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    query: &mut String,
    cache_key: &mut Option<(u8, String)>,
    hits: &mut Vec<(i32, String, String)>,
) -> Option<i32> {
    ui.separator();
    ui.text_input(query)
        .w_fill()
        .placeholder("搜索副本名称或 ID 快速选择…")
        .aria_label("搜索副本");
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    if !cache_key.as_ref().is_some_and(|(k, s)| *k == 3 && s == &q) {
        hits.clear();
        for (&id, path) in &index.dungeons {
            let name = index.dungeon_name(id).unwrap_or(short(path));
            let ok = id.to_string().contains(&q)
                || name.to_lowercase().contains(&q)
                || path.contains(&q);
            if ok {
                hits.push((id, format!("{id} · {name}"), String::new()));
                if hits.len() >= 12 {
                    break;
                }
            }
        }
        *cache_key = Some((3, q));
    }
    if hits.is_empty() {
        ui.text("没有匹配的副本").text_sm().muted();
        return None;
    }
    let mut picked = None;
    ui.scroll().w_fill().max_h(110).gap(3).children(|ui| {
        for (id, text, _) in hits.iter() {
            if ui.button(text).small().ghost().w_fill().clicked() {
                picked = Some(*id);
            }
        }
    });
    picked
}

fn inline_quest_picker_cached(
    ui: &mut Ui<'_>,
    index: &GameIndex,
    quest_root: &str,
    query: &mut String,
    cache_key: &mut Option<(u8, String)>,
    hits: &mut Vec<(i32, String, String)>,
) -> Option<i32> {
    ui.separator();
    ui.text_input(query)
        .w_fill()
        .placeholder("搜索任务名称或 ID 添加为前置…")
        .aria_label("搜索前置任务");
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    if !cache_key.as_ref().is_some_and(|(k, s)| *k == 4 && s == &q) {
        hits.clear();
        for e in &index.quests {
            let Some(id) = e.id else { continue };
            let root = e.path.split('/').next().unwrap_or("");
            if !quest_root.is_empty() && root != quest_root {
                continue;
            }
            let title = label(index, e);
            let ok = id.to_string().contains(&q)
                || title.to_lowercase().contains(&q)
                || e.path.contains(&q);
            if ok {
                hits.push((id, format!("+ {title}"), e.path.clone()));
                if hits.len() >= 12 {
                    break;
                }
            }
        }
        *cache_key = Some((4, q));
    }
    if hits.is_empty() {
        ui.text("没有匹配的已登记任务").text_sm().muted();
        return None;
    }
    let mut picked = None;
    ui.scroll().w_fill().max_h(110).gap(3).children(|ui| {
        for (id, text, path) in hits.iter() {
            if ui
                .button(text)
                .small()
                .ghost()
                .w_fill()
                .tooltip(path)
                .clicked()
            {
                picked = Some(*id);
            }
        }
    });
    picked
}

fn format_quest_dialogue(text: &str, index: &GameIndex) -> String {
    if !text.contains("<npc::") {
        return text.to_owned();
    }
    let mut out_lines = Vec::new();
    for line in text.lines() {
        if !line.contains("<npc::") {
            out_lines.push(line.to_owned());
            continue;
        }
        let mut cursor = line;
        while let Some(pos) = cursor.find("<npc::") {
            let prefix = cursor[..pos].trim();
            if !prefix.is_empty() {
                out_lines.push(prefix.to_owned());
            }
            let after_open = &cursor[pos + "<npc::".len()..];
            let Some((tag_body, rest)) = after_open.split_once('>') else {
                out_lines.push(cursor[pos..].to_owned());
                cursor = "";
                break;
            };
            let id_str = tag_body.split(':').next().unwrap_or(tag_body).trim();
            let next_pos = rest.find("<npc::").unwrap_or(rest.len());
            let body = rest[..next_pos].trim();
            if let Ok(id) = id_str.parse::<i32>() {
                let speaker = if id == 0 {
                    "冒险家".to_owned()
                } else {
                    index
                        .npc_name(id)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("NPC #{id}"))
                };
                out_lines.push(format!("【{speaker}】：{body}"));
            } else {
                out_lines.push(
                    cursor[pos..pos + "<npc::".len() + tag_body.len() + 1 + next_pos].to_owned(),
                );
            }
            cursor = &rest[next_pos..];
        }
        let tail = cursor.trim();
        if !tail.is_empty() {
            out_lines.push(tail.to_owned());
        }
    }
    out_lines.join("\n")
}

#[cfg(test)]
mod dialogue_tests {
    use super::format_quest_dialogue;
    use crate::core::game_data::GameIndex;

    #[test]
    fn format_quest_dialogue_splits_inline_turns_and_strips_face_suffix() {
        let index = GameIndex::default();
        let out = format_quest_dialogue("<npc::0>你好<npc::12:2>欢迎", &index);
        assert_eq!(out, "【冒险家】：你好\n【NPC #12】：欢迎");
    }
}

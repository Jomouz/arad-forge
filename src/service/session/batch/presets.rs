// SPDX-License-Identifier: GPL-3.0-only
//! Built-in and user-persisted batch presets / macros (`batch_presets.json`).

use std::path::PathBuf;

use crate::core::text::{JsonValue, app_config_dir, parse_json, to_json_pretty};

use super::rule::{
    AddPolicy, ConditionKind, ExtFilterMode, InsertPos, MathOp, Operation, QuestBatchOp,
    RoundingMode, Rule, RuleCondition, SetMode,
};

const SCHEMA: &str = "arad-forge-batch-presets/v1";
const MAX_PRESETS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BatchPreset {
    pub name: String,
    pub builtin: bool,
    pub extensions: String,
    pub ext_mode: ExtFilterMode,
    pub steps: Vec<Rule>,
}

pub(crate) fn builtin_presets() -> Vec<BatchPreset> {
    vec![
        BatchPreset {
            name: "装备解除封装（可交易）".into(),
            builtin: true,
            extensions: "equ".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Set,
                find: "[attach type]".into(),
                value: "`[free]`".into(),
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "装备全职业可用".into(),
            builtin: true,
            extensions: "equ".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Set,
                set_mode: SetMode::SectionBody,
                allow_paired: true,
                find: "[usable job]".into(),
                value: "`[all]`".into(),
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "最低等级设为 1".into(),
            builtin: true,
            extensions: "equ".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Set,
                find: "[minimum level]".into(),
                value: "1".into(),
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "装备属性按倍率放大 (×1.5)".into(),
            builtin: true,
            extensions: "equ".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Math,
                find: "[HP MAX]".into(),
                math_op: MathOp::Mul,
                value: "1.5".into(),
                rounding: RoundingMode::Round,
                min_clamp: "1".into(),
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "宏：解封 + 无冷却 + 降级至 1".into(),
            builtin: true,
            extensions: "equ".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![
                Rule {
                    operation: Operation::Set,
                    find: "[attach type]".into(),
                    value: "`[free]`".into(),
                    ..Default::default()
                },
                Rule {
                    operation: Operation::Delete,
                    find: "[cool time]".into(),
                    allow_paired: true,
                    ..Default::default()
                },
                Rule {
                    operation: Operation::Set,
                    find: "[minimum level]".into(),
                    value: "1".into(),
                    ..Default::default()
                },
            ],
        },
        BatchPreset {
            name: "为缺失装备补充词条".into(),
            builtin: true,
            extensions: "equ".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Add,
                find: "[HP MAX]".into(),
                value: "500".into(),
                add_policy: AddPolicy::SkipExisting,
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "查找替换（多行 / 正则）".into(),
            builtin: true,
            extensions: String::new(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Replace,
                find: "[minimum level]\n\t30".into(),
                value: "[minimum level]\n\t45".into(),
                case_sensitive: true,
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "任务：掉落率全部设为 100%".into(),
            builtin: true,
            extensions: "qst".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::DropRate,
                value: "100".into(),
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "任务：收集与击杀数量设为 1".into(),
            builtin: true,
            extensions: "qst".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::GoalCount,
                value: "1".into(),
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "任务：清空前置任务要求".into(),
            builtin: true,
            extensions: "qst".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::ClearPrerequisites,
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "任务：批量转为对话完成".into(),
            builtin: true,
            extensions: "qst".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![Rule {
                operation: Operation::Quest,
                quest_op: QuestBatchOp::ConvertToMeetNpc,
                ..Default::default()
            }],
        },
        BatchPreset {
            name: "宏：任务一键减负（掉落100% + 数量1 + 降级至1）".into(),
            builtin: true,
            extensions: "qst".into(),
            ext_mode: ExtFilterMode::Keep,
            steps: vec![
                Rule {
                    operation: Operation::Quest,
                    quest_op: QuestBatchOp::DropRate,
                    value: "100".into(),
                    ..Default::default()
                },
                Rule {
                    operation: Operation::Quest,
                    quest_op: QuestBatchOp::GoalCount,
                    value: "1".into(),
                    ..Default::default()
                },
                Rule {
                    operation: Operation::Set,
                    set_mode: SetMode::Operand,
                    target_index: 1,
                    find: "[level]".into(),
                    value: "1".into(),
                    ..Default::default()
                },
            ],
        },
    ]
}

fn default_presets_path() -> Option<PathBuf> {
    app_config_dir().map(|d| d.join("batch_presets.json"))
}

pub(crate) fn load_user_presets() -> Vec<BatchPreset> {
    let Some(path) = default_presets_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_presets_json(&text).unwrap_or_default()
}

pub(crate) fn save_user_presets(presets: &[BatchPreset]) -> Result<(), String> {
    let Some(path) = default_presets_path() else {
        return Err("配置目录不可用".into());
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("无法创建配置目录：{e}"))?;
    }
    let json = serialize_presets_json(presets);
    std::fs::write(path, json).map_err(|e| format!("保存批处理预设失败：{e}"))
}

pub(crate) fn serialize_presets_json(presets: &[BatchPreset]) -> String {
    let items: Vec<_> = presets
        .iter()
        .filter(|p| !p.builtin && !p.name.trim().is_empty() && !p.steps.is_empty())
        .take(MAX_PRESETS)
        .map(preset_to_json)
        .collect();
    let root = JsonValue::obj(vec![
        ("schema", JsonValue::String(SCHEMA.into())),
        ("presets", JsonValue::Array(items)),
    ]);
    to_json_pretty(&root)
}

pub(crate) fn parse_presets_json(text: &str) -> Result<Vec<BatchPreset>, String> {
    let root = parse_json(text)?;
    let Some(arr) = root.get("presets").and_then(JsonValue::as_array) else {
        return Err("批处理预设 JSON 缺少 presets 数组".into());
    };
    let mut out = Vec::new();
    for item in arr.iter().take(MAX_PRESETS) {
        if let Some(preset) = preset_from_json(item) {
            out.push(preset);
        }
    }
    Ok(out)
}

fn preset_to_json(p: &BatchPreset) -> JsonValue {
    JsonValue::obj(vec![
        ("name", JsonValue::String(p.name.clone())),
        ("extensions", JsonValue::String(p.extensions.clone())),
        (
            "ext_mode",
            JsonValue::String(
                match p.ext_mode {
                    ExtFilterMode::Keep => "keep",
                    ExtFilterMode::Exclude => "exclude",
                }
                .into(),
            ),
        ),
        (
            "steps",
            JsonValue::Array(p.steps.iter().map(rule_to_json).collect()),
        ),
    ])
}

fn preset_from_json(val: &JsonValue) -> Option<BatchPreset> {
    let name = val.get_str("name")?.trim();
    if name.is_empty() {
        return None;
    }
    let steps: Vec<_> = val
        .get("steps")?
        .as_array()?
        .iter()
        .filter_map(rule_from_json)
        .take(32)
        .collect();
    if steps.is_empty() {
        return None;
    }
    let ext_mode = match val.get_str("ext_mode").unwrap_or("keep") {
        "exclude" => ExtFilterMode::Exclude,
        _ => ExtFilterMode::Keep,
    };
    Some(BatchPreset {
        name: name.to_owned(),
        builtin: false,
        extensions: val.get_str("extensions").unwrap_or_default().to_owned(),
        ext_mode,
        steps,
    })
}

fn rule_to_json(r: &Rule) -> JsonValue {
    JsonValue::obj(vec![
        ("enabled", JsonValue::Bool(r.enabled)),
        (
            "operation",
            JsonValue::String(
                match r.operation {
                    Operation::Set => "set",
                    Operation::Math => "math",
                    Operation::Add => "add",
                    Operation::Delete => "delete",
                    Operation::Replace => "replace",
                    Operation::Quest => "quest",
                }
                .into(),
            ),
        ),
        ("find", JsonValue::String(r.find.clone())),
        ("value", JsonValue::String(r.value.clone())),
        (
            "set_mode",
            JsonValue::String(
                match r.set_mode {
                    SetMode::Single => "single",
                    SetMode::Operand => "operand",
                    SetMode::SectionBody => "section_body",
                }
                .into(),
            ),
        ),
        ("target_index", JsonValue::Number(r.target_index as f64)),
        (
            "cond_kind",
            JsonValue::String(
                match r.condition.kind {
                    ConditionKind::Any => "any",
                    ConditionKind::Eq => "eq",
                    ConditionKind::Ne => "ne",
                    ConditionKind::Gt => "gt",
                    ConditionKind::Ge => "ge",
                    ConditionKind::Lt => "lt",
                    ConditionKind::Le => "le",
                    ConditionKind::Range => "range",
                    ConditionKind::Contains => "contains",
                }
                .into(),
            ),
        ),
        ("cond_value", JsonValue::String(r.condition.value.clone())),
        ("cond_max", JsonValue::String(r.condition.max_value.clone())),
        (
            "math_op",
            JsonValue::String(
                match r.math_op {
                    MathOp::Mul => "mul",
                    MathOp::Add => "add",
                    MathOp::Sub => "sub",
                    MathOp::Div => "div",
                    MathOp::Clamp => "clamp",
                }
                .into(),
            ),
        ),
        (
            "rounding",
            JsonValue::String(
                match r.rounding {
                    RoundingMode::Round => "round",
                    RoundingMode::Floor => "floor",
                    RoundingMode::Ceil => "ceil",
                }
                .into(),
            ),
        ),
        ("min_clamp", JsonValue::String(r.min_clamp.clone())),
        ("max_clamp", JsonValue::String(r.max_clamp.clone())),
        (
            "add_policy",
            JsonValue::String(
                match r.add_policy {
                    AddPolicy::SkipExisting => "skip",
                    AddPolicy::ReplaceExisting => "replace",
                    AddPolicy::AlwaysAppend => "append",
                }
                .into(),
            ),
        ),
        (
            "insert_pos",
            JsonValue::String(
                match r.insert_pos {
                    InsertPos::EndOfFile => "eof",
                    InsertPos::AfterTag => "after",
                    InsertPos::BeforeTag => "before",
                }
                .into(),
            ),
        ),
        ("anchor_tag", JsonValue::String(r.anchor_tag.clone())),
        (
            "anchor_fallback_eof",
            JsonValue::Bool(r.anchor_fallback_eof),
        ),
        ("paired_close", JsonValue::Bool(r.paired_close)),
        ("raw_snippet", JsonValue::Bool(r.raw_snippet)),
        ("allow_paired", JsonValue::Bool(r.allow_paired)),
        ("case_sensitive", JsonValue::Bool(r.case_sensitive)),
        ("whole_word", JsonValue::Bool(r.whole_word)),
        ("regex", JsonValue::Bool(r.regex)),
        (
            "quest_op",
            JsonValue::String(
                match r.quest_op {
                    QuestBatchOp::DropRate => "drop_rate",
                    QuestBatchOp::GoalCount => "goal_count",
                    QuestBatchOp::ClearPrerequisites => "clear_prereq",
                    QuestBatchOp::ConvertToMeetNpc => "meet_npc",
                    QuestBatchOp::AddFixedReward => "add_reward",
                }
                .into(),
            ),
        ),
    ])
}

fn rule_from_json(v: &JsonValue) -> Option<Rule> {
    let operation = match v.get_str("operation")? {
        "set" => Operation::Set,
        "math" => Operation::Math,
        "add" => Operation::Add,
        "delete" => Operation::Delete,
        "replace" => Operation::Replace,
        "quest" => Operation::Quest,
        _ => return None,
    };
    let set_mode = match v.get_str("set_mode").unwrap_or("single") {
        "operand" => SetMode::Operand,
        "section_body" => SetMode::SectionBody,
        _ => SetMode::Single,
    };
    let cond_kind = match v.get_str("cond_kind").unwrap_or("any") {
        "eq" => ConditionKind::Eq,
        "ne" => ConditionKind::Ne,
        "gt" => ConditionKind::Gt,
        "ge" => ConditionKind::Ge,
        "lt" => ConditionKind::Lt,
        "le" => ConditionKind::Le,
        "range" => ConditionKind::Range,
        "contains" => ConditionKind::Contains,
        _ => ConditionKind::Any,
    };
    let math_op = match v.get_str("math_op").unwrap_or("mul") {
        "add" => MathOp::Add,
        "sub" => MathOp::Sub,
        "div" => MathOp::Div,
        "clamp" => MathOp::Clamp,
        _ => MathOp::Mul,
    };
    let rounding = match v.get_str("rounding").unwrap_or("round") {
        "floor" => RoundingMode::Floor,
        "ceil" => RoundingMode::Ceil,
        _ => RoundingMode::Round,
    };
    let add_policy = match v.get_str("add_policy").unwrap_or("skip") {
        "replace" => AddPolicy::ReplaceExisting,
        "append" => AddPolicy::AlwaysAppend,
        _ => AddPolicy::SkipExisting,
    };
    let insert_pos = match v.get_str("insert_pos").unwrap_or("eof") {
        "after" => InsertPos::AfterTag,
        "before" => InsertPos::BeforeTag,
        _ => InsertPos::EndOfFile,
    };
    let quest_op = match v.get_str("quest_op").unwrap_or("drop_rate") {
        "goal_count" => QuestBatchOp::GoalCount,
        "clear_prereq" => QuestBatchOp::ClearPrerequisites,
        "meet_npc" => QuestBatchOp::ConvertToMeetNpc,
        "add_reward" => QuestBatchOp::AddFixedReward,
        _ => QuestBatchOp::DropRate,
    };
    Some(Rule {
        enabled: v.get_bool("enabled", true),
        operation,
        find: v.get_str("find").unwrap_or_default().to_owned(),
        value: v.get_str("value").unwrap_or_default().to_owned(),
        extensions: String::new(),
        ext_mode: ExtFilterMode::Keep,
        set_mode,
        target_index: v.get_usize_clamped("target_index", 0, 1024, 0),
        condition: RuleCondition {
            kind: cond_kind,
            value: v.get_str("cond_value").unwrap_or_default().to_owned(),
            max_value: v.get_str("cond_max").unwrap_or_default().to_owned(),
        },
        math_op,
        rounding,
        min_clamp: v.get_str("min_clamp").unwrap_or_default().to_owned(),
        max_clamp: v.get_str("max_clamp").unwrap_or_default().to_owned(),
        add_policy,
        insert_pos,
        anchor_tag: v.get_str("anchor_tag").unwrap_or_default().to_owned(),
        anchor_fallback_eof: v.get_bool("anchor_fallback_eof", true),
        paired_close: v.get_bool("paired_close", false),
        raw_snippet: v.get_bool("raw_snippet", false),
        allow_paired: v.get_bool("allow_paired", false),
        case_sensitive: v.get_bool("case_sensitive", true),
        whole_word: v.get_bool("whole_word", false),
        regex: v.get_bool("regex", false),
        quest_op,
    })
}

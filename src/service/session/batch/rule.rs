// SPDX-License-Identifier: GPL-3.0-only
//! Structured PVF batch transformation rules: single/multi-value tag edits, numeric math,
//! tag/block addition, multi-tag & paired-section deletion, and regex/newline-aware find/replace.

use std::ops::Range;

use regex_lite::RegexBuilder;

use super::MAX_EDITOR_BYTES;
use crate::core::{
    archive::classic::compiler::format_float,
    script::syntax::{TokenKind, parse_string_link, visit_line, whole_number},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Operation {
    #[default]
    Set,
    Math,
    Add,
    Delete,
    Replace,
    Quest,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum QuestBatchOp {
    /// Set all quest drop rates (`[monster/enemy/clear reward item]`) to `value` (0..=100).
    #[default]
    DropRate,
    /// Set all seeking item counts and hunt monster/enemy counts to `value` (>= 1).
    GoalCount,
    /// Clear `[pre required quest]` prerequisites.
    ClearPrerequisites,
    /// Convert eligible quests to `[meet npc]` (optional NPC override in `value`, else quest's `[npc index]`).
    ConvertToMeetNpc,
    /// Add/replace a fixed item reward (`find` = item ID, `value` = count) for item-reward quests.
    AddFixedReward,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SetMode {
    /// Strict single-scalar replacement (refuses multi-operand tags and paired sections).
    #[default]
    Single,
    /// Replace the Nth operand (1-based `target_index`) in-place.
    Operand,
    /// Replace the entire value/body of an open or paired section.
    SectionBody,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MathOp {
    #[default]
    Mul,
    Add,
    Sub,
    Div,
    Clamp,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RoundingMode {
    #[default]
    Round,
    Floor,
    Ceil,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AddPolicy {
    #[default]
    SkipExisting,
    ReplaceExisting,
    AlwaysAppend,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum InsertPos {
    #[default]
    EndOfFile,
    AfterTag,
    BeforeTag,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ConditionKind {
    #[default]
    Any,
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    Range,
    Contains,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RuleCondition {
    pub kind: ConditionKind,
    pub value: String,
    pub max_value: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ExtFilterMode {
    #[default]
    Keep,
    Exclude,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Rule {
    pub enabled: bool,
    pub operation: Operation,
    /// Tag name(s) for structured ops (Delete supports multiple tags separated by `;` or newline),
    /// or search pattern for `Replace`.
    pub find: String,
    /// Replacement value/body/snippet or math operand.
    pub value: String,
    /// Extension filter list (e.g. `equ;stk`), honored when preparing a standalone `Rule`.
    pub extensions: String,
    pub ext_mode: ExtFilterMode,

    // Set / Math options
    pub set_mode: SetMode,
    /// 0 = all (for Math) or whole section (for Set); 1+ = 1-based operand index.
    pub target_index: usize,
    pub condition: RuleCondition,
    pub math_op: MathOp,
    pub rounding: RoundingMode,
    pub min_clamp: String,
    pub max_clamp: String,

    // Add / Delete options
    pub add_policy: AddPolicy,
    pub insert_pos: InsertPos,
    pub anchor_tag: String,
    pub anchor_fallback_eof: bool,
    pub paired_close: bool,
    pub raw_snippet: bool,
    pub allow_paired: bool,

    // Replace options
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,

    // Quest structured batch options
    pub quest_op: QuestBatchOp,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            enabled: true,
            operation: Operation::Set,
            find: String::new(),
            value: String::new(),
            extensions: String::new(),
            ext_mode: ExtFilterMode::Keep,
            set_mode: SetMode::Single,
            target_index: 0,
            condition: RuleCondition::default(),
            math_op: MathOp::Mul,
            rounding: RoundingMode::Round,
            min_clamp: String::new(),
            max_clamp: String::new(),
            add_policy: AddPolicy::SkipExisting,
            insert_pos: InsertPos::EndOfFile,
            anchor_tag: String::new(),
            anchor_fallback_eof: true,
            paired_close: false,
            raw_snippet: false,
            allow_paired: false,
            case_sensitive: true,
            whole_word: false,
            regex: false,
            quest_op: QuestBatchOp::DropRate,
        }
    }
}

impl Rule {
    /// Human-readable one-line summary for pipeline lists and history notes.
    pub(crate) fn describe(&self) -> String {
        let tag = self.find.trim();
        match self.operation {
            Operation::Set => {
                let mode = match self.set_mode {
                    SetMode::Single => String::new(),
                    SetMode::Operand => format!(" 第{}项", self.target_index.max(1)),
                    SetMode::SectionBody => " 整段".into(),
                };
                format!("修改 {tag}{mode} → {}", short_preview(&self.value, 24))
            }
            Operation::Math => {
                let op = match self.math_op {
                    MathOp::Mul => format!("× {}", self.value.trim()),
                    MathOp::Add => format!("+ {}", self.value.trim()),
                    MathOp::Sub => format!("- {}", self.value.trim()),
                    MathOp::Div => format!("÷ {}", self.value.trim()),
                    MathOp::Clamp => {
                        format!(
                            "限制 [{}..{}]",
                            self.min_clamp.trim(),
                            self.max_clamp.trim()
                        )
                    }
                };
                format!("运算 {tag} {op}")
            }
            Operation::Add => {
                if self.raw_snippet {
                    format!("追加代码片段 {}", short_preview(&self.value, 24))
                } else if self.value.trim().is_empty() {
                    format!("添加标记词条 {tag}")
                } else {
                    format!("添加 {tag} = {}", short_preview(&self.value, 24))
                }
            }
            Operation::Delete => format!("删除词条 {}", short_preview(tag, 30)),
            Operation::Replace => {
                let mut flags = String::new();
                if self.case_sensitive {
                    flags.push_str("Aa");
                }
                if self.whole_word {
                    flags.push('W');
                }
                if self.regex {
                    flags.push_str(".*");
                }
                let flag_str = if flags.is_empty() {
                    String::new()
                } else {
                    format!(" [{flags}]")
                };
                format!(
                    "替换{flag_str} {} → {}",
                    short_preview(&self.find, 16),
                    short_preview(&self.value, 16)
                )
            }
            Operation::Quest => match self.quest_op {
                QuestBatchOp::DropRate => {
                    let rate = self.value.trim();
                    let rate = if rate.is_empty() { "100" } else { rate };
                    format!("任务掉落率 → {rate}%")
                }
                QuestBatchOp::GoalCount => {
                    let cnt = self.value.trim();
                    let cnt = if cnt.is_empty() { "1" } else { cnt };
                    format!("任务收集/击杀数量 → {cnt}")
                }
                QuestBatchOp::ClearPrerequisites => "任务清空前置要求".into(),
                QuestBatchOp::ConvertToMeetNpc => {
                    let npc = self.value.trim();
                    if npc.is_empty() {
                        "任务转为对话完成（接取 NPC）".into()
                    } else {
                        format!("任务转为与 NPC {npc} 对话完成")
                    }
                }
                QuestBatchOp::AddFixedReward => {
                    format!(
                        "任务追加固定奖励 #{} ×{}",
                        self.find.trim(),
                        self.value.trim()
                    )
                }
            },
        }
    }

    pub(crate) fn compile(&self) -> Result<CompiledRule, String> {
        match self.operation {
            Operation::Replace => {
                if self.find.is_empty() {
                    return Err("请输入查找内容".into());
                }
                let pattern = if self.regex {
                    self.find.clone()
                } else {
                    regex_lite::escape(&self.find)
                };
                let normalized_find = normalize_newlines(&self.find);
                let normalized_pattern = if self.regex {
                    normalized_find.clone()
                } else {
                    regex_lite::escape(&normalized_find)
                };
                let build = |pat: &str| {
                    RegexBuilder::new(pat)
                        .case_insensitive(!self.case_sensitive)
                        .multi_line(true)
                        .build()
                        .map_err(|e| format!("正则表达式无效：{e}"))
                };
                let direct_regex = if self.regex || !self.case_sensitive || self.whole_word {
                    Some(build(&pattern)?)
                } else {
                    None
                };
                let normalized_regex = if self.regex
                    || normalized_find.contains('\n')
                    || !self.case_sensitive
                    || self.whole_word
                {
                    Some(build(&normalized_pattern)?)
                } else {
                    None
                };
                Ok(CompiledRule::Replace(ReplaceRule {
                    find: self.find.clone(),
                    normalized_find,
                    value: self.value.clone(),
                    normalized_value: normalize_newlines(&self.value),
                    case_sensitive: self.case_sensitive,
                    whole_word: self.whole_word,
                    regex: self.regex,
                    direct_regex,
                    normalized_regex,
                }))
            }
            Operation::Set => {
                let (tag, close) = parse_tag_name(&self.find)?;
                let condition = compile_condition(&self.condition)?;
                let mode = self.set_mode;
                let value = self.value.trim();
                let formatted_body = match mode {
                    SetMode::Single | SetMode::Operand => {
                        validate_single_scalar(value)?;
                        value.to_owned()
                    }
                    SetMode::SectionBody => {
                        if value.is_empty() {
                            String::new()
                        } else {
                            validate_and_format_body(value, true)?
                        }
                    }
                };
                let target_index = if mode == SetMode::Operand {
                    self.target_index.max(1)
                } else {
                    0
                };
                Ok(CompiledRule::Set(SetRule {
                    tag,
                    close,
                    mode,
                    target_index,
                    value: formatted_body,
                    condition,
                    allow_paired: self.allow_paired || mode == SetMode::SectionBody,
                }))
            }
            Operation::Math => {
                let (tag, close) = parse_tag_name(&self.find)?;
                let condition = compile_condition(&self.condition)?;
                let operand = if self.math_op == MathOp::Clamp {
                    0.0
                } else {
                    let v = self
                        .value
                        .trim()
                        .parse::<f64>()
                        .map_err(|_| "请输入有效的运算数值".to_owned())?;
                    if !v.is_finite() {
                        return Err("运算数值必须为有限数字".into());
                    }
                    if self.math_op == MathOp::Div && v == 0.0 {
                        return Err("除数不能为 0".into());
                    }
                    v
                };
                let min_clamp = parse_optional_f64(&self.min_clamp, "最小值")?;
                let max_clamp = parse_optional_f64(&self.max_clamp, "最大值")?;
                if let (Some(lo), Some(hi)) = (min_clamp, max_clamp)
                    && lo > hi
                {
                    return Err("最小值不能大于最大值".into());
                }
                if self.math_op == MathOp::Clamp && min_clamp.is_none() && max_clamp.is_none() {
                    return Err("限制区间模式请至少输入最小值或最大值".into());
                }
                Ok(CompiledRule::Math(MathRule {
                    tag,
                    close,
                    op: self.math_op,
                    operand,
                    rounding: self.rounding,
                    min_clamp,
                    max_clamp,
                    target_index: self.target_index,
                    condition,
                    allow_paired: self.allow_paired,
                }))
            }
            Operation::Add => {
                let anchor = if self.insert_pos != InsertPos::EndOfFile {
                    let (atag, aclose) = parse_tag_name(&self.anchor_tag)
                        .map_err(|_| "请输入有效的锚点词条名（如 [minimum level]）".to_owned())?;
                    Some((atag, aclose))
                } else {
                    None
                };
                if self.raw_snippet {
                    let raw = self.value.trim();
                    if raw.is_empty() {
                        return Err("请输入要追加的脚本片段".into());
                    }
                    validate_raw_snippet(raw)?;
                    return Ok(CompiledRule::AddRaw(AddRawRule {
                        snippet: normalize_newlines(raw),
                        insert_pos: self.insert_pos,
                        anchor,
                        fallback_eof: self.anchor_fallback_eof,
                    }));
                }
                let (tag, close) = parse_tag_name(&self.find)?;
                let trimmed = self.value.trim();
                let formatted_body = if trimmed.is_empty() {
                    String::new()
                } else if !self.paired_close
                    && !trimmed.contains(['\r', '\n'])
                    && !trimmed.contains('\t')
                    && !trimmed.contains(' ')
                {
                    validate_single_scalar(trimmed)?;
                    trimmed.to_owned()
                } else {
                    validate_and_format_body(trimmed, self.paired_close)?
                };
                Ok(CompiledRule::Add(AddRule {
                    tag,
                    close,
                    value: formatted_body,
                    policy: self.add_policy,
                    insert_pos: self.insert_pos,
                    anchor,
                    fallback_eof: self.anchor_fallback_eof,
                    paired_close: self.paired_close,
                }))
            }
            Operation::Delete => {
                let tags = parse_multi_tag_names(&self.find)?;
                let condition = compile_condition(&self.condition)?;
                Ok(CompiledRule::Delete(DeleteRule {
                    tags,
                    condition,
                    allow_paired: self.allow_paired,
                }))
            }
            Operation::Quest => match self.quest_op {
                QuestBatchOp::DropRate => {
                    let raw = self.value.trim();
                    let rate: i32 = if raw.is_empty() {
                        100
                    } else {
                        raw.parse()
                            .map_err(|_| "任务掉落概率需要 0–100 的整数".to_owned())?
                    };
                    if !(0..=100).contains(&rate) {
                        return Err("任务掉落概率范围为 0 至 100".into());
                    }
                    Ok(CompiledRule::Quest(QuestBatchRule::DropRate(rate)))
                }
                QuestBatchOp::GoalCount => {
                    let raw = self.value.trim();
                    let count: i32 = if raw.is_empty() {
                        1
                    } else {
                        raw.parse().map_err(|_| "目标数量需要正整数".to_owned())?
                    };
                    if count <= 0 {
                        return Err("目标数量必须大于 0".into());
                    }
                    Ok(CompiledRule::Quest(QuestBatchRule::GoalCount(count)))
                }
                QuestBatchOp::ClearPrerequisites => {
                    Ok(CompiledRule::Quest(QuestBatchRule::ClearPrerequisites))
                }
                QuestBatchOp::ConvertToMeetNpc => {
                    let raw = self.value.trim();
                    let npc_override = if raw.is_empty() {
                        None
                    } else {
                        let id: i32 = raw
                            .parse()
                            .map_err(|_| "指定 NPC 编号需要非负整数".to_owned())?;
                        if id < 0 {
                            return Err("指定 NPC 编号不能为负数".into());
                        }
                        Some(id)
                    };
                    Ok(CompiledRule::Quest(QuestBatchRule::ConvertToMeetNpc {
                        npc_override,
                    }))
                }
                QuestBatchOp::AddFixedReward => {
                    let item_id: i32 = self
                        .find
                        .trim()
                        .parse()
                        .map_err(|_| "奖励物品 ID 需要正整数".to_owned())?;
                    let count: i32 = self
                        .value
                        .trim()
                        .parse()
                        .map_err(|_| "奖励数量需要正整数".to_owned())?;
                    if item_id <= 0 || count <= 0 {
                        return Err("奖励物品 ID 和数量必须大于 0".into());
                    }
                    Ok(CompiledRule::Quest(QuestBatchRule::AddFixedReward {
                        item_id,
                        count,
                        policy: self.add_policy,
                    }))
                }
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn transform(&self, text: &str) -> Result<Option<String>, String> {
        self.compile()?.apply(text)
    }
}

fn short_preview(s: &str, max_chars: usize) -> String {
    let single = s.trim().replace(['\r', '\n', '\t'], " ");
    crate::core::text::truncate_chars(&single, max_chars)
}

pub(crate) fn normalize_newlines(s: &str) -> String {
    if !s.contains('\r') {
        return s.to_owned();
    }
    s.replace("\r\n", "\n").replace('\r', "\n")
}

pub(crate) fn detect_newline(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else if text.contains('\r') && !text.contains('\n') {
        "\r"
    } else {
        "\n"
    }
}

fn parse_optional_f64(raw: &str, label: &str) -> Result<Option<f64>, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let v = s
        .parse::<f64>()
        .map_err(|_| format!("{label}不是有效数字"))?;
    if !v.is_finite() {
        return Err(format!("{label}必须为有限数字"));
    }
    Ok(Some(v))
}

pub(crate) fn parse_tag_name(raw: &str) -> Result<(String, String), String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("请输入词条或查找内容".into());
    }
    let name = name
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(name)
        .trim();
    if name.is_empty() || name.starts_with('/') || name.contains(['[', ']', '`', '\n', '\r', '\t'])
    {
        return Err("词条格式错误".into());
    }
    Ok((format!("[{name}]"), format!("[/{name}]")))
}

pub(crate) fn parse_multi_tag_names(raw: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for part in raw.split([';', '；', '\n', '\r']) {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let pair = parse_tag_name(trimmed)?;
        if !out
            .iter()
            .any(|(t, _): &(String, String)| t.eq_ignore_ascii_case(&pair.0))
        {
            out.push(pair);
        }
    }
    if out.is_empty() {
        return Err("请输入词条或查找内容".into());
    }
    Ok(out)
}

#[derive(Clone, Debug)]
pub(crate) enum CompiledCondition {
    Any,
    NumEq(f64),
    NumNe(f64),
    NumGt(f64),
    NumGe(f64),
    NumLt(f64),
    NumLe(f64),
    NumRange(f64, f64),
    TextEq(String),
    TextNe(String),
    TextContains(String),
}

impl CompiledCondition {
    pub(crate) fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }

    pub(crate) fn is_negated(&self) -> bool {
        matches!(self, Self::NumNe(_) | Self::TextNe(_))
    }

    pub(crate) fn matches_number(&self, val: f64) -> bool {
        use crate::core::archive::search::float_eps;
        match self {
            Self::Any => true,
            Self::NumEq(t) => (val - t).abs() <= float_eps(val, *t),
            Self::NumNe(t) => (val - t).abs() > float_eps(val, *t),
            Self::NumGt(t) => val > t + float_eps(val, *t),
            Self::NumGe(t) => val >= t - float_eps(val, *t),
            Self::NumLt(t) => val < t - float_eps(val, *t),
            Self::NumLe(t) => val <= t + float_eps(val, *t),
            Self::NumRange(lo, hi) => {
                val >= lo - float_eps(val, *lo) && val <= hi + float_eps(val, *hi)
            }
            Self::TextEq(_) | Self::TextNe(_) | Self::TextContains(_) => false,
        }
    }

    pub(crate) fn matches_text_or_number(&self, raw: &str, kind: ItemKind) -> bool {
        match self {
            Self::Any => true,
            Self::NumEq(_)
            | Self::NumNe(_)
            | Self::NumGt(_)
            | Self::NumGe(_)
            | Self::NumLt(_)
            | Self::NumLe(_)
            | Self::NumRange(_, _) => {
                kind == ItemKind::Number
                    && raw
                        .parse::<f64>()
                        .is_ok_and(|n| n.is_finite() && self.matches_number(n))
            }
            Self::TextEq(needle) => unwrap_operand_text(raw, kind).eq_ignore_ascii_case(needle),
            Self::TextNe(needle) => !unwrap_operand_text(raw, kind).eq_ignore_ascii_case(needle),
            Self::TextContains(needle) => unwrap_operand_text(raw, kind)
                .to_lowercase()
                .contains(needle),
        }
    }

    pub(crate) fn matches_plain_text(&self, text: &str) -> bool {
        let clean = text
            .strip_prefix(crate::core::text::mixed::GBK_MARKER_STR)
            .unwrap_or(text);
        match self {
            Self::Any => true,
            Self::TextEq(needle) => clean.eq_ignore_ascii_case(needle),
            Self::TextNe(needle) => !clean.eq_ignore_ascii_case(needle),
            Self::TextContains(needle) => clean.to_lowercase().contains(needle),
            _ => false,
        }
    }

    fn matches_section(&self, text: &str, items: &[Item], operand_indices: &[usize]) -> bool {
        if self.is_any() {
            return true;
        }
        let wants_num = matches!(
            self,
            Self::NumEq(_)
                | Self::NumNe(_)
                | Self::NumGt(_)
                | Self::NumGe(_)
                | Self::NumLt(_)
                | Self::NumLe(_)
                | Self::NumRange(_, _)
        );
        let mut saw_typed = false;
        let mut hit_positive = false;
        let mut hit_forbidden = false;
        for &idx in operand_indices {
            let op = &items[idx];
            let raw = &text[op.span.clone()];
            if wants_num {
                if op.kind == ItemKind::Number
                    && let Ok(n) = raw.parse::<f64>()
                    && n.is_finite()
                {
                    saw_typed = true;
                    if self.matches_number(n) {
                        hit_positive = true;
                    } else if self.is_negated() {
                        hit_forbidden = true;
                    }
                }
            } else if matches!(op.kind, ItemKind::Str | ItemKind::Link) {
                saw_typed = true;
                if self.matches_text_or_number(raw, op.kind) {
                    hit_positive = true;
                } else if self.is_negated() {
                    hit_forbidden = true;
                }
            }
        }
        if self.is_negated() {
            saw_typed && !hit_forbidden
        } else {
            hit_positive
        }
    }
}

fn unwrap_operand_text(raw: &str, kind: ItemKind) -> &str {
    let s = match kind {
        ItemKind::Str => raw
            .strip_prefix('`')
            .and_then(|s| s.strip_suffix('`'))
            .unwrap_or(raw),
        ItemKind::Link => raw
            .split_once('`')
            .and_then(|(_, rest)| rest.strip_suffix("`>"))
            .filter(|p| !p.is_empty())
            .unwrap_or(raw),
        _ => raw,
    };
    s.strip_prefix(crate::core::text::mixed::GBK_MARKER_STR)
        .unwrap_or(s)
}

fn compile_condition(cond: &RuleCondition) -> Result<CompiledCondition, String> {
    let val = cond.value.trim();
    match cond.kind {
        ConditionKind::Any => Ok(CompiledCondition::Any),
        ConditionKind::Gt | ConditionKind::Ge | ConditionKind::Lt | ConditionKind::Le => {
            let n = val
                .parse::<f64>()
                .map_err(|_| "条件数值无效，请输入数字".to_owned())?;
            if !n.is_finite() {
                return Err("条件数值必须为有限数字".into());
            }
            Ok(match cond.kind {
                ConditionKind::Gt => CompiledCondition::NumGt(n),
                ConditionKind::Ge => CompiledCondition::NumGe(n),
                ConditionKind::Lt => CompiledCondition::NumLt(n),
                ConditionKind::Le => CompiledCondition::NumLe(n),
                _ => unreachable!(),
            })
        }
        ConditionKind::Range => {
            let lo = val
                .parse::<f64>()
                .map_err(|_| "区间下限无效，请输入数字".to_owned())?;
            let hi = cond
                .max_value
                .trim()
                .parse::<f64>()
                .map_err(|_| "区间上限无效，请输入数字".to_owned())?;
            if !lo.is_finite() || !hi.is_finite() || lo > hi {
                return Err("条件区间无效（需满足 下限 ≤ 上限）".into());
            }
            Ok(CompiledCondition::NumRange(lo, hi))
        }
        ConditionKind::Eq | ConditionKind::Ne => {
            if val.is_empty() {
                return Err("请输入条件匹配值".into());
            }
            if !val.starts_with('`')
                && !val.starts_with('[')
                && let Ok(n) = val.parse::<f64>()
                && n.is_finite()
            {
                return Ok(if cond.kind == ConditionKind::Eq {
                    CompiledCondition::NumEq(n)
                } else {
                    CompiledCondition::NumNe(n)
                });
            }
            let clean = val
                .strip_prefix('`')
                .and_then(|s| s.strip_suffix('`'))
                .unwrap_or(val)
                .to_owned();
            Ok(if cond.kind == ConditionKind::Eq {
                CompiledCondition::TextEq(clean)
            } else {
                CompiledCondition::TextNe(clean)
            })
        }
        ConditionKind::Contains => {
            if val.is_empty() {
                return Err("请输入包含文本条件".into());
            }
            let clean = val
                .strip_prefix('`')
                .and_then(|s| s.strip_suffix('`'))
                .unwrap_or(val)
                .to_lowercase();
            Ok(CompiledCondition::TextContains(clean))
        }
    }
}

pub(crate) enum CompiledRule {
    Set(SetRule),
    Math(MathRule),
    Add(AddRule),
    AddRaw(AddRawRule),
    Delete(DeleteRule),
    Replace(ReplaceRule),
    Quest(QuestBatchRule),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum QuestBatchRule {
    DropRate(i32),
    GoalCount(i32),
    ClearPrerequisites,
    ConvertToMeetNpc {
        npc_override: Option<i32>,
    },
    AddFixedReward {
        item_id: i32,
        count: i32,
        policy: AddPolicy,
    },
}

pub(crate) struct SetRule {
    pub tag: String,
    pub close: String,
    pub mode: SetMode,
    pub target_index: usize,
    pub value: String,
    pub condition: CompiledCondition,
    pub allow_paired: bool,
}

pub(crate) struct MathRule {
    pub tag: String,
    pub close: String,
    pub op: MathOp,
    pub operand: f64,
    pub rounding: RoundingMode,
    pub min_clamp: Option<f64>,
    pub max_clamp: Option<f64>,
    pub target_index: usize,
    pub condition: CompiledCondition,
    pub allow_paired: bool,
}

pub(crate) struct AddRule {
    pub tag: String,
    pub close: String,
    pub value: String,
    pub policy: AddPolicy,
    pub insert_pos: InsertPos,
    pub anchor: Option<(String, String)>,
    pub fallback_eof: bool,
    pub paired_close: bool,
}

pub(crate) struct AddRawRule {
    pub snippet: String,
    pub insert_pos: InsertPos,
    pub anchor: Option<(String, String)>,
    pub fallback_eof: bool,
}

pub(crate) struct DeleteRule {
    pub tags: Vec<(String, String)>,
    pub condition: CompiledCondition,
    pub allow_paired: bool,
}

pub(crate) struct ReplaceRule {
    pub find: String,
    pub normalized_find: String,
    pub value: String,
    pub normalized_value: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub direct_regex: Option<regex_lite::Regex>,
    pub normalized_regex: Option<regex_lite::Regex>,
}

/// Validates a Classic PVF explicit typed token such as `{3=`123`}`, `{6=`cmd`}`, `{4=1065353216}`.
fn parse_explicit_token_at(line: &str, start: usize) -> Option<usize> {
    let rest = line.get(start..)?;
    if !rest.starts_with('{') {
        return None;
    }
    let eq = rest[1..].find('=')?;
    if eq == 0 || eq > 3 {
        return None;
    }
    let ty: u8 = rest[1..1 + eq].parse().ok()?;
    if !matches!(ty, 2..=8 | 11) {
        return None;
    }
    let after_eq = 2 + eq;
    let body = rest.get(after_eq..)?;
    if let Some(after_tick) = body.strip_prefix('`') {
        let close_tick = after_tick.find('`')?;
        let inner = &after_tick[..close_tick];
        if matches!(ty, 2..=4) && inner.parse::<i32>().is_err() {
            return None;
        }
        let end_rel = after_eq + 1 + close_tick + 1;
        if rest.as_bytes().get(end_rel) == Some(&b'}') {
            return Some(start + end_rel + 1);
        }
        None
    } else if matches!(ty, 2..=4) {
        let close = body.find('}')?;
        let num_str = &body[..close];
        if num_str.parse::<i32>().is_ok() {
            Some(start + after_eq + close + 1)
        } else {
            None
        }
    } else {
        None
    }
}

fn is_valid_scalar(kind: ItemKind, raw: &str) -> bool {
    match kind {
        ItemKind::Number if raw.contains(['.', 'e', 'E']) => {
            raw.parse::<f32>().is_ok_and(f32::is_finite)
        }
        ItemKind::Number => raw.parse::<i32>().is_ok(),
        ItemKind::Str => raw.len() >= 2 && raw.starts_with('`') && raw.ends_with('`'),
        ItemKind::Link => parse_string_link(raw).is_some_and(|(_, key)| !key.is_empty()),
        ItemKind::Explicit => parse_explicit_token_at(raw, 0) == Some(raw.len()),
        _ => false,
    }
}

fn validate_single_scalar(value: &str) -> Result<(), String> {
    let invalid = "请输入单个有效数值、反引号字符串或字符串引用";
    if value.is_empty() || value.contains(['\r', '\n']) {
        return Err(invalid.into());
    }
    let items = scan_items(value)?;
    if items.len() != 1
        || items[0].span != (0..value.len())
        || !is_valid_scalar(items[0].kind, value)
    {
        return Err(invalid.into());
    }
    Ok(())
}

/// Validates every PVF token inside a multi-value/multi-line section body and normalizes
/// same-line token separators to `\t` so Classic binary PVF scripts compile losslessly.
fn validate_and_format_body(raw: &str, allow_tags: bool) -> Result<String, String> {
    let normalized = normalize_newlines(raw);
    let items = scan_items(&normalized)?;
    if items.is_empty() {
        return Err("词条内容不能为空".into());
    }
    for item in &items {
        let tok = &normalized[item.span.clone()];
        let ok = match item.kind {
            ItemKind::Number | ItemKind::Str | ItemKind::Link | ItemKind::Explicit => {
                is_valid_scalar(item.kind, tok)
            }
            ItemKind::Tag | ItemKind::CloseTag => allow_tags,
            ItemKind::Comment | ItemKind::Header | ItemKind::Other => false,
        };
        if !ok {
            return Err(format!("词条内容含无效 token：{tok}"));
        }
    }
    // Rebuild lines joining tokens on the same line with `\t` (preserving multiline strings verbatim).
    let mut out = String::with_capacity(normalized.len());
    let mut prev_end = 0usize;
    let mut first = true;
    for item in &items {
        let tok = &normalized[item.span.clone()];
        if !first {
            let gap = &normalized[prev_end..item.span.start];
            if gap.contains('\n') {
                out.push('\n');
            } else {
                out.push('\t');
            }
        }
        out.push_str(tok);
        prev_end = item.span.end;
        first = false;
    }
    Ok(out)
}

fn validate_raw_snippet(raw: &str) -> Result<(), String> {
    let normalized = normalize_newlines(raw);
    let items = scan_items(&normalized)?;
    if items.is_empty() {
        return Err("片段内容不能为空".into());
    }
    let mut open_tags: Vec<String> = Vec::new();
    for item in &items {
        let tok = &normalized[item.span.clone()];
        match item.kind {
            ItemKind::Tag => open_tags.push(tok.to_ascii_lowercase()),
            ItemKind::CloseTag => {
                if let Some(inner) = tok.strip_prefix("[/") {
                    let expected = format!("[{}", inner.to_ascii_lowercase());
                    if let Some(pos) = open_tags.iter().rposition(|t| t == &expected) {
                        open_tags.truncate(pos);
                    } else {
                        return Err(format!("片段含未配对的闭合标签 {tok}"));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ItemKind {
    Tag,
    CloseTag,
    Number,
    Str,
    Link,
    Explicit,
    Comment,
    Header,
    Other,
}

#[derive(Clone, Debug)]
struct Item {
    kind: ItemKind,
    span: Range<usize>,
}

fn try_scan_sci_float(line: &str, start: usize) -> Option<usize> {
    let first = line.as_bytes().get(start).copied()?;
    if !(first.is_ascii_digit() || matches!(first, b'+' | b'-' | b'.')) {
        return None;
    }
    let before_ok = start == 0
        || line[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_whitespace() || matches!(c, ']' | '`' | '>' | '\u{feff}'));
    if !before_ok {
        return None;
    }
    let tail = &line[start..];
    let mut word_len = tail
        .find(|c: char| c.is_whitespace() || matches!(c, '[' | ']' | '`' | '<'))
        .unwrap_or(tail.len());
    if let Some(comment) = tail[..word_len].find("//") {
        word_len = comment;
    }
    let word = &tail[..word_len];
    if word.contains(['e', 'E']) && word.parse::<f32>().is_ok_and(f32::is_finite) {
        Some(start + word_len)
    } else {
        None
    }
}

/// Scans a PVF script into non-whitespace items with exact byte offsets in `text`,
/// coalescing multiline backtick strings and recognizing Classic explicit `{ty=...}` tokens.
fn scan_items(text: &str) -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    let mut offset = 0usize;
    let mut quoted = false;
    let mut str_start = 0usize;
    let mut explicit_abs_until = 0usize;

    for raw_line in text.split_inclusive(['\r', '\n']) {
        let mut line = raw_line.trim_end_matches(['\r', '\n']);
        let mut line_base = offset;
        if offset == 0
            && !quoted
            && let Some(stripped) = line.strip_prefix('\u{feff}')
        {
            line = stripped;
            line_base += '\u{feff}'.len_utf8();
        }
        if line_base + line.len() <= explicit_abs_until {
            offset += raw_line.len();
            continue;
        }
        let mut skip_until = explicit_abs_until.saturating_sub(line_base);
        let next_quoted = visit_line(line, quoted, |tok| {
            if tok.range.start < skip_until {
                return Ok::<_, String>(());
            }
            let abs = line_base + tok.range.start..line_base + tok.range.end;
            let raw = &line[tok.range.clone()];
            if tok.kind == TokenKind::Str {
                let starts = !quoted && raw.starts_with('`');
                let ends = if starts {
                    raw.len() >= 2 && raw.ends_with('`')
                } else {
                    raw.ends_with('`')
                };
                if starts && ends {
                    items.push(Item {
                        kind: ItemKind::Str,
                        span: abs,
                    });
                } else if starts {
                    str_start = abs.start;
                    quoted = true;
                } else if ends {
                    items.push(Item {
                        kind: ItemKind::Str,
                        span: str_start..abs.end,
                    });
                    quoted = false;
                }
                return Ok(());
            }
            if tok.kind == TokenKind::Text {
                if raw.trim().is_empty() {
                    return Ok(());
                }
                if raw == "{"
                    && let Some(end_abs) =
                        parse_explicit_token_at(text, line_base + tok.range.start)
                {
                    explicit_abs_until = end_abs;
                    skip_until = end_abs.saturating_sub(line_base);
                    items.push(Item {
                        kind: ItemKind::Explicit,
                        span: line_base + tok.range.start..end_abs,
                    });
                    return Ok(());
                }
                if let Some(end_in_line) = try_scan_sci_float(line, tok.range.start) {
                    skip_until = end_in_line;
                    items.push(Item {
                        kind: ItemKind::Number,
                        span: line_base + tok.range.start..line_base + end_in_line,
                    });
                    return Ok(());
                }
                items.push(Item {
                    kind: ItemKind::Other,
                    span: abs,
                });
                return Ok(());
            }
            let kind = match tok.kind {
                TokenKind::Tag => ItemKind::Tag,
                TokenKind::CloseTag => ItemKind::CloseTag,
                TokenKind::Link => ItemKind::Link,
                TokenKind::Comment => ItemKind::Comment,
                TokenKind::Header => ItemKind::Header,
                TokenKind::Number => {
                    if whole_number(line, &tok.range) {
                        ItemKind::Number
                    } else if let Some(end_in_line) = try_scan_sci_float(line, tok.range.start) {
                        skip_until = end_in_line;
                        items.push(Item {
                            kind: ItemKind::Number,
                            span: line_base + tok.range.start..line_base + end_in_line,
                        });
                        return Ok(());
                    } else {
                        ItemKind::Other
                    }
                }
                TokenKind::Str | TokenKind::Text => unreachable!(),
            };
            items.push(Item { kind, span: abs });
            Ok(())
        })?;
        quoted = if explicit_abs_until > line_base + line.len() {
            false
        } else {
            next_quoted
        };
        offset += raw_line.len();
    }
    if quoted {
        return Err("存在未闭合的字符串".into());
    }
    Ok(items)
}

/// One occurrence of a target `[tag]` in a scanned script.
struct SectionMatch {
    open_idx: usize,
    close_idx: Option<usize>,
    /// Indices into `items` for non-comment operands belonging to this section.
    /// For paired sections containing nested child tags, `has_child_tags` is true.
    operand_indices: Vec<usize>,
    /// Direct operands of this section that are not owned by nested child tags.
    direct_operand_indices: Vec<usize>,
    has_comments: bool,
    has_child_tags: bool,
}

fn find_sections(
    text: &str,
    items: &[Item],
    tag: &str,
    close: &str,
) -> Result<(Vec<SectionMatch>, bool), String> {
    let mut matches = Vec::new();
    let mut saw_orphan_close = false;
    let mut i = 0usize;
    while i < items.len() {
        let raw = &text[items[i].span.clone()];
        if items[i].kind == ItemKind::CloseTag && raw.eq_ignore_ascii_case(close) {
            saw_orphan_close = true;
            i += 1;
            continue;
        }
        if items[i].kind == ItemKind::Tag && raw.eq_ignore_ascii_case(tag) {
            // Check for a matching closing tag with nesting support.
            let mut depth = 1usize;
            let mut close_idx = None;
            for (j, item) in items.iter().enumerate().skip(i + 1) {
                let s = &text[item.span.clone()];
                if item.kind == ItemKind::Tag && s.eq_ignore_ascii_case(tag) {
                    depth += 1;
                } else if item.kind == ItemKind::CloseTag && s.eq_ignore_ascii_case(close) {
                    depth -= 1;
                    if depth == 0 {
                        close_idx = Some(j);
                        break;
                    }
                }
            }
            if let Some(c_idx) = close_idx {
                let mut operand_indices = Vec::new();
                let mut direct_operand_indices = Vec::new();
                let mut has_comments = false;
                let mut has_child_tags = false;
                for (j, item) in items.iter().enumerate().take(c_idx).skip(i + 1) {
                    match item.kind {
                        ItemKind::Comment => has_comments = true,
                        ItemKind::Tag | ItemKind::CloseTag => has_child_tags = true,
                        _ => {
                            operand_indices.push(j);
                            if !has_child_tags {
                                direct_operand_indices.push(j);
                            }
                        }
                    }
                }
                matches.push(SectionMatch {
                    open_idx: i,
                    close_idx: Some(c_idx),
                    operand_indices,
                    direct_operand_indices,
                    has_comments,
                    has_child_tags,
                });
                i = c_idx + 1;
                continue;
            }
            // Open (unpaired) section: collect operands until next Tag/CloseTag/Header.
            let mut operand_indices = Vec::new();
            let mut has_comments = false;
            let mut end = i + 1;
            while end < items.len() {
                match items[end].kind {
                    ItemKind::Tag | ItemKind::CloseTag | ItemKind::Header => break,
                    ItemKind::Comment => has_comments = true,
                    _ => operand_indices.push(end),
                }
                end += 1;
            }
            let direct_operand_indices = operand_indices.clone();
            matches.push(SectionMatch {
                open_idx: i,
                close_idx: None,
                operand_indices,
                direct_operand_indices,
                has_comments,
                has_child_tags: false,
            });
            i = end;
            continue;
        }
        i += 1;
    }
    Ok((matches, saw_orphan_close))
}

#[derive(Default)]
struct EditBuf {
    edits: Vec<(Range<usize>, String)>,
}

impl EditBuf {
    fn push(&mut self, span: Range<usize>, replacement: String) {
        self.edits.push((span, replacement));
    }

    fn apply(self, text: &str) -> Result<Option<String>, String> {
        self.apply_inner(text, false)
    }

    fn apply_merging(self, text: &str) -> Result<Option<String>, String> {
        self.apply_inner(text, true)
    }

    fn apply_inner(mut self, text: &str, merge_deletions: bool) -> Result<Option<String>, String> {
        if self.edits.is_empty() {
            return Ok(None);
        }
        self.edits.sort_by_key(|(r, _)| (r.start, r.end));
        if merge_deletions {
            let mut merged: Vec<(Range<usize>, String)> = Vec::with_capacity(self.edits.len());
            for (span, repl) in self.edits {
                if repl.is_empty()
                    && let Some((last_span, last_repl)) = merged.last_mut()
                    && last_repl.is_empty()
                    && span.start <= last_span.end
                {
                    last_span.end = last_span.end.max(span.end);
                    continue;
                }
                merged.push((span, repl));
            }
            self.edits = merged;
        }
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0usize;
        let mut changed = false;
        for (span, repl) in self.edits {
            if span.start < cursor {
                return Err("内部替换区段重叠，请拆分步骤执行".into());
            }
            let gap = &text[cursor..span.start];
            if out.len() + gap.len() + repl.len() > MAX_EDITOR_BYTES {
                return Err("替换结果过大".into());
            }
            if text[span.clone()] != repl {
                changed = true;
            }
            out.push_str(gap);
            out.push_str(&repl);
            cursor = span.end;
        }
        if !changed {
            return Ok(None);
        }
        let tail = &text[cursor..];
        if out.len() + tail.len() > MAX_EDITOR_BYTES {
            return Err("替换结果过大".into());
        }
        out.push_str(tail);
        Ok(Some(out))
    }
}

fn line_start_of(text: &str, pos: usize) -> usize {
    text[..pos].rfind(['\n', '\r']).map_or(0, |i| i + 1)
}

fn line_end_without_nl(text: &str, pos: usize) -> usize {
    text[pos..]
        .find(['\r', '\n'])
        .map_or(text.len(), |rel| pos + rel)
}

fn line_end_with_nl(text: &str, pos: usize) -> usize {
    let e = line_end_without_nl(text, pos);
    let bytes = text.as_bytes();
    if bytes.get(e) == Some(&b'\r') && bytes.get(e + 1) == Some(&b'\n') {
        e + 2
    } else if matches!(bytes.get(e), Some(b'\r' | b'\n')) {
        e + 1
    } else {
        e
    }
}

fn leading_indent(text: &str, pos: usize) -> &str {
    let ls = line_start_of(text, pos);
    let prefix = &text[ls..pos];
    let len = prefix
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .count();
    &prefix[..len]
}

fn indent_multiline(body: &str, indent: &str, nl: &str) -> String {
    let mut out = String::with_capacity(body.len() + 16);
    let mut in_quote = false;
    for (idx, line) in body.split('\n').enumerate() {
        if idx > 0 {
            out.push_str(nl);
        }
        if idx == 0 || !in_quote {
            out.push_str(indent);
        }
        out.push_str(line);
        // Track unescaped backtick quote parity so multiline string literals are not indented.
        let mut bytes = line.as_bytes();
        while let Some(pos) = bytes.iter().position(|&b| b == b'`') {
            in_quote = !in_quote;
            bytes = &bytes[pos + 1..];
        }
    }
    out
}

pub(crate) fn compute_math_value(raw: &str, rule: &MathRule) -> Result<Option<String>, String> {
    let is_float = raw.contains(['.', 'e', 'E']);
    let has_plus = raw.starts_with('+');
    let old_val = raw
        .parse::<f64>()
        .map_err(|_| format!("{} 不是有效数字", raw))?;
    if !old_val.is_finite() {
        return Err(format!("{} 不是有限数字", raw));
    }
    if !rule.condition.matches_number(old_val) {
        return Ok(None);
    }
    let mut result = match rule.op {
        MathOp::Add => old_val + rule.operand,
        MathOp::Sub => old_val - rule.operand,
        MathOp::Mul => old_val * rule.operand,
        MathOp::Div => old_val / rule.operand,
        MathOp::Clamp => old_val,
    };
    if !result.is_finite() {
        return Err("数值运算结果溢出".into());
    }
    if !is_float {
        result = match rule.rounding {
            RoundingMode::Round => result.round(),
            RoundingMode::Floor => result.floor(),
            RoundingMode::Ceil => result.ceil(),
        };
    }
    if let Some(lo) = rule.min_clamp {
        result = result.max(lo);
    }
    if let Some(hi) = rule.max_clamp {
        result = result.min(hi);
    }
    if is_float {
        let f = result as f32;
        if !f.is_finite() {
            return Err("浮点运算结果溢出".into());
        }
        let mut s = format_float(f);
        if has_plus && f > 0.0 && !s.starts_with('+') {
            s.insert(0, '+');
        }
        Ok((s != raw).then_some(s))
    } else {
        let rounded = result.round();
        if rounded < f64::from(i32::MIN) || rounded > f64::from(i32::MAX) {
            return Err("整数运算结果超出 32 位整数范围".into());
        }
        let iv = rounded as i32;
        let s = if has_plus && iv > 0 {
            format!("+{iv}")
        } else {
            iv.to_string()
        };
        Ok((s != raw).then_some(s))
    }
}

impl CompiledRule {
    pub(crate) fn apply(&self, text: &str) -> Result<Option<String>, String> {
        match self {
            Self::Replace(r) => r.apply(text),
            Self::Set(r) => r.apply(text),
            Self::Math(r) => r.apply(text),
            Self::Add(r) => r.apply(text),
            Self::AddRaw(r) => r.apply(text),
            Self::Delete(r) => r.apply(text),
            Self::Quest(_) => Ok(None),
        }
    }
}

impl SetRule {
    fn apply(&self, text: &str) -> Result<Option<String>, String> {
        let items = scan_items(text)?;
        let (sections, orphan_close) = find_sections(text, &items, &self.tag, &self.close)?;
        if orphan_close {
            return Err(format!("存在未配对的闭合标签 {}", self.close));
        }
        if sections.is_empty() {
            return Ok(None);
        }
        let nl = detect_newline(text);
        let mut edits = EditBuf::default();
        for sec in sections {
            if sec.close_idx.is_some() && !self.allow_paired {
                return Err("成对区段请使用“整段替换”或勾选允许成对区段".into());
            }
            match self.mode {
                SetMode::Single => {
                    if sec.has_child_tags {
                        return Err("成对区段含子词条，请改用整段替换".into());
                    }
                    if sec.operand_indices.is_empty() {
                        return Err(format!("{} 缺少操作数", self.tag));
                    }
                    if sec.operand_indices.len() > 1 {
                        return Err(format!(
                            "{} 不是单值词条（含 {} 个值），请改用“第 N 个值”或“整段替换”",
                            self.tag,
                            sec.operand_indices.len()
                        ));
                    }
                    let op = &items[sec.operand_indices[0]];
                    let raw = &text[op.span.clone()];
                    if !is_valid_scalar(op.kind, raw) || raw.contains(['\r', '\n']) {
                        return Err(format!(
                            "{} 含多行或无效操作数，请使用整段替换或查找替换",
                            self.tag
                        ));
                    }
                    if self.condition.matches_text_or_number(raw, op.kind) && raw != self.value {
                        edits.push(op.span.clone(), self.value.clone());
                    }
                }
                SetMode::Operand => {
                    if sec.has_child_tags {
                        return Err("成对区段含子词条，请改用整段替换".into());
                    }
                    let Some(&item_idx) = sec.operand_indices.get(self.target_index - 1) else {
                        continue;
                    };
                    let op = &items[item_idx];
                    let raw = &text[op.span.clone()];
                    if !is_valid_scalar(op.kind, raw) {
                        return Err(format!(
                            "{} 第 {} 项不是有效操作数",
                            self.tag, self.target_index
                        ));
                    }
                    if self.condition.matches_text_or_number(raw, op.kind) && raw != self.value {
                        edits.push(op.span.clone(), self.value.clone());
                    }
                }
                SetMode::SectionBody => {
                    if !self
                        .condition
                        .matches_section(text, &items, &sec.operand_indices)
                    {
                        continue;
                    }
                    let open_span = &items[sec.open_idx].span;
                    let indent = leading_indent(text, open_span.start);
                    let child_indent = format!("{indent}\t");
                    if let Some(close_idx) = sec.close_idx {
                        let close_span = &items[close_idx].span;
                        let close_ls = line_start_of(text, close_span.start);
                        let body_end = if text[close_ls..close_span.start]
                            .trim_matches([' ', '\t'])
                            .is_empty()
                        {
                            close_ls
                        } else {
                            close_span.start
                        };
                        // Preserve trailing inline comment on the opening tag line.
                        let open_line_end = line_end_without_nl(text, open_span.end);
                        let body_start = if items.get(sec.open_idx + 1).is_some_and(|next| {
                            next.kind == ItemKind::Comment && next.span.end <= open_line_end
                        }) && text
                            [open_span.end..items[sec.open_idx + 1].span.start]
                            .trim_matches([' ', '\t'])
                            .is_empty()
                        {
                            open_line_end
                        } else {
                            open_span.end
                        };
                        let replacement = if self.value.is_empty() {
                            format!("{nl}{indent}")
                        } else {
                            format!(
                                "{nl}{}{nl}{indent}",
                                indent_multiline(&self.value, &child_indent, nl)
                            )
                        };
                        edits.push(body_start..body_end, replacement);
                    } else if let (Some(&first_i), Some(&last_i)) =
                        (sec.operand_indices.first(), sec.operand_indices.last())
                    {
                        let first_span = &items[first_i].span;
                        let last_span = &items[last_i].span;
                        let same_line =
                            !text[open_span.end..first_span.start].contains(['\r', '\n']);
                        if same_line && !self.value.contains('\n') && !self.value.is_empty() {
                            edits.push(first_span.start..last_span.end, self.value.clone());
                        } else if self.value.is_empty() {
                            edits.push(open_span.end..last_span.end, String::new());
                        } else {
                            let body =
                                format!("{nl}{}", indent_multiline(&self.value, &child_indent, nl));
                            edits.push(open_span.end..last_span.end, body);
                        }
                    } else if !self.value.is_empty() {
                        let body =
                            format!("{nl}{}", indent_multiline(&self.value, &child_indent, nl));
                        edits.push(open_span.end..open_span.end, body);
                    }
                }
            }
        }
        edits.apply(text)
    }
}

impl MathRule {
    fn apply(&self, text: &str) -> Result<Option<String>, String> {
        let items = scan_items(text)?;
        let (sections, orphan_close) = find_sections(text, &items, &self.tag, &self.close)?;
        if orphan_close {
            return Err(format!("存在未配对的闭合标签 {}", self.close));
        }
        if sections.is_empty() {
            return Ok(None);
        }
        let mut edits = EditBuf::default();
        for sec in sections {
            if sec.close_idx.is_some() && !self.allow_paired && sec.has_child_tags {
                return Err("成对区段含子词条，跳过数值运算或请改用目标子词条".into());
            }
            let mut num_ordinal = 0usize;
            for &idx in &sec.direct_operand_indices {
                let op = &items[idx];
                if op.kind != ItemKind::Number {
                    continue;
                }
                num_ordinal += 1;
                if self.target_index > 0 && num_ordinal != self.target_index {
                    continue;
                }
                let raw = &text[op.span.clone()];
                if let Some(next) = compute_math_value(raw, self)? {
                    edits.push(op.span.clone(), next);
                }
            }
        }
        edits.apply(text)
    }
}

fn format_added_block(tag: &str, close: &str, value: &str, paired_close: bool, nl: &str) -> String {
    if value.is_empty() {
        if paired_close {
            format!("{tag}{nl}{close}{nl}")
        } else {
            format!("{tag}{nl}")
        }
    } else {
        let body = indent_multiline(value, "\t", nl);
        if paired_close {
            format!("{tag}{nl}{body}{nl}{close}{nl}")
        } else {
            format!("{tag}{nl}{body}{nl}")
        }
    }
}

fn find_insertion_point(
    text: &str,
    items: &[Item],
    insert_pos: InsertPos,
    anchor: Option<&(String, String)>,
    fallback_eof: bool,
) -> Result<Option<(usize, bool)>, String> {
    if insert_pos == InsertPos::EndOfFile {
        return Ok(Some((text.len(), true)));
    }
    let Some((atag, aclose)) = anchor else {
        return Ok(Some((text.len(), true)));
    };
    let (sections, _) = find_sections(text, items, atag, aclose)?;
    let Some(first) = sections.first() else {
        return Ok(fallback_eof.then_some((text.len(), true)));
    };
    match insert_pos {
        InsertPos::BeforeTag => {
            let start = items[first.open_idx].span.start;
            let ls = line_start_of(text, start);
            if text[ls..start].trim_matches([' ', '\t']).is_empty() {
                Ok(Some((ls, false)))
            } else {
                Ok(Some((start, false)))
            }
        }
        InsertPos::AfterTag => {
            let (end_pos, next_idx) = if let Some(c_idx) = first.close_idx {
                (items[c_idx].span.end, c_idx + 1)
            } else if let Some(&last_op) = first.operand_indices.last() {
                (items[last_op].span.end, last_op + 1)
            } else {
                (items[first.open_idx].span.end, first.open_idx + 1)
            };
            let has_inline_sibling = items.get(next_idx).is_some_and(|next| {
                next.kind != ItemKind::Comment
                    && next.span.start >= end_pos
                    && !text[end_pos..next.span.start].contains(['\r', '\n'])
            });
            if has_inline_sibling {
                Ok(Some((end_pos, false)))
            } else {
                let le = line_end_with_nl(text, end_pos);
                Ok(Some((le, le == text.len())))
            }
        }
        InsertPos::EndOfFile => Ok(Some((text.len(), true))),
    }
}

impl AddRule {
    fn apply(&self, text: &str) -> Result<Option<String>, String> {
        let items = scan_items(text)?;
        let (sections, orphan_close) = find_sections(text, &items, &self.tag, &self.close)?;
        if orphan_close {
            return Err(format!("存在未配对的闭合标签 {}", self.close));
        }
        if !sections.is_empty() {
            match self.policy {
                AddPolicy::SkipExisting => return Ok(None),
                AddPolicy::ReplaceExisting => {
                    let set = SetRule {
                        tag: self.tag.clone(),
                        close: self.close.clone(),
                        mode: SetMode::SectionBody,
                        target_index: 0,
                        value: self.value.clone(),
                        condition: CompiledCondition::Any,
                        allow_paired: true,
                    };
                    return set.apply(text);
                }
                AddPolicy::AlwaysAppend => {}
            }
        }
        let Some((pos, _at_eof)) = find_insertion_point(
            text,
            &items,
            self.insert_pos,
            self.anchor.as_ref(),
            self.fallback_eof,
        )?
        else {
            return Ok(None);
        };
        let nl = detect_newline(text);
        let prefix = if pos == 0 || text[..pos].ends_with(['\r', '\n']) {
            ""
        } else {
            nl
        };
        let block = format_added_block(&self.tag, &self.close, &self.value, self.paired_close, nl);
        let insertion = format!("{prefix}{block}");
        let mut edits = EditBuf::default();
        edits.push(pos..pos, insertion);
        edits.apply(text)
    }
}

impl AddRawRule {
    fn apply(&self, text: &str) -> Result<Option<String>, String> {
        let items = scan_items(text)?;
        let Some((pos, _)) = find_insertion_point(
            text,
            &items,
            self.insert_pos,
            self.anchor.as_ref(),
            self.fallback_eof,
        )?
        else {
            return Ok(None);
        };
        let nl = detect_newline(text);
        let prefix = if pos == 0 || text[..pos].ends_with(['\r', '\n']) {
            ""
        } else {
            nl
        };
        let body = if nl == "\n" {
            self.snippet.clone()
        } else {
            self.snippet.replace('\n', nl)
        };
        let insertion = format!("{prefix}{body}{nl}");
        let mut edits = EditBuf::default();
        edits.push(pos..pos, insertion);
        edits.apply(text)
    }
}

impl DeleteRule {
    fn apply(&self, text: &str) -> Result<Option<String>, String> {
        let items = scan_items(text)?;
        let mut edits = EditBuf::default();
        for (tag, close) in &self.tags {
            let (sections, orphan_close) = find_sections(text, &items, tag, close)?;
            if orphan_close {
                return Err(format!("存在未配对的闭合标签 {close}"));
            }
            for sec in sections {
                if sec.close_idx.is_some() && !self.allow_paired {
                    return Err("成对区段请勾选“包含成对区段”或使用查找替换".into());
                }
                if !self
                    .condition
                    .matches_section(text, &items, &sec.operand_indices)
                {
                    continue;
                }
                if sec.close_idx.is_none() {
                    // Validate operands are safe scalars on open sections (refuses broken/multiline strings).
                    for &idx in &sec.operand_indices {
                        let op = &items[idx];
                        let raw = &text[op.span.clone()];
                        if !is_valid_scalar(op.kind, raw) || raw.contains(['\r', '\n']) {
                            return Err(format!("{tag} 含多行或无效操作数，请使用查找替换"));
                        }
                    }
                }
                let start = items[sec.open_idx].span.start;
                let end = if let Some(c_idx) = sec.close_idx {
                    items[c_idx].span.end
                } else if let Some(&last_op) = sec.operand_indices.last() {
                    items[last_op].span.end
                } else {
                    items[sec.open_idx].span.end
                };
                let ls = line_start_of(text, start);
                let le_no_nl = line_end_without_nl(text, end);
                let le_nl = line_end_with_nl(text, end);
                let owns_start = text[ls..start].trim_matches([' ', '\t']).is_empty();
                let owns_end = text[end..le_no_nl].trim_matches([' ', '\t']).is_empty();
                let clean_block =
                    owns_start && owns_end && (sec.close_idx.is_some() || !sec.has_comments);
                if clean_block {
                    // Also consume one trailing blank line if preceded by a blank line or start of file.
                    let mut remove_end = le_nl;
                    let next_no_nl = line_end_without_nl(text, remove_end);
                    let next_nl = line_end_with_nl(text, remove_end);
                    if remove_end < text.len()
                        && next_nl > remove_end
                        && text[remove_end..next_no_nl]
                            .trim_matches([' ', '\t'])
                            .is_empty()
                    {
                        let prev_blank = if ls == 0 {
                            true
                        } else {
                            let prev_end = if ls >= 2 && &text.as_bytes()[ls - 2..ls] == b"\r\n" {
                                ls - 2
                            } else {
                                ls - 1
                            };
                            let prev_ls = line_start_of(text, prev_end);
                            text[prev_ls..prev_end].trim_matches([' ', '\t']).is_empty()
                        };
                        if prev_blank {
                            remove_end = next_nl;
                        }
                    }
                    edits.push(ls..remove_end, String::new());
                } else if let Some(c_idx) = sec.close_idx {
                    // Paired section sharing a line with siblings/comments: remove the contiguous
                    // `[open]..[/close]` range so nested child tags are never orphaned.
                    edits.push(
                        items[sec.open_idx].span.start..items[c_idx].span.end,
                        String::new(),
                    );
                } else {
                    // Preserve comments and unrelated tokens on shared lines.
                    let mut spans = Vec::with_capacity(sec.operand_indices.len() + 1);
                    spans.push(items[sec.open_idx].span.clone());
                    for &idx in &sec.operand_indices {
                        spans.push(items[idx].span.clone());
                    }
                    // Coalesce adjacent spans separated only by horizontal spaces/tabs.
                    let mut merged: Vec<Range<usize>> = Vec::new();
                    for sp in spans {
                        if let Some(last) = merged.last_mut()
                            && text[last.end..sp.start]
                                .trim_matches([' ', '\t'])
                                .is_empty()
                        {
                            last.end = sp.end;
                        } else {
                            merged.push(sp);
                        }
                    }
                    for sp in merged {
                        edits.push(sp, String::new());
                    }
                }
            }
        }
        edits.apply_merging(text)
    }
}

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[inline]
fn is_word_boundary(text: &str, start: usize, end: usize) -> bool {
    text[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !is_word_char(c))
        && text[end..].chars().next().is_none_or(|c| !is_word_char(c))
}

impl ReplaceRule {
    fn apply(&self, text: &str) -> Result<Option<String>, String> {
        let nl = detect_newline(text);
        let has_cr = text.contains('\r');
        let rule_has_multiline = self.regex
            || self.normalized_find.contains('\n')
            || self.normalized_value.contains('\n')
            || self.find.contains('\r')
            || self.value.contains('\r');
        if !has_cr {
            // LF-only target: always run normalized (LF) search/replace so CRLF input matches LF files.
            return self.apply_on(
                text,
                &self.normalized_find,
                &self.normalized_value,
                self.normalized_regex.as_ref(),
            );
        }
        if !rule_has_multiline {
            return self.apply_on(text, &self.find, &self.value, self.direct_regex.as_ref());
        }
        // Mixed or CRLF target with multiline/regex rule: match on LF-normalized view and splice
        // only matched spans back into `text` so untouched line endings stay intact.
        let mut norm_text = String::with_capacity(text.len());
        let mut norm_to_orig: Vec<usize> = Vec::with_capacity(text.len() + 1);
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'\r' {
                norm_to_orig.push(i);
                norm_text.push('\n');
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 2;
                } else {
                    i += 1;
                }
            } else {
                norm_to_orig.push(i);
                let ch_len = text[i..].chars().next().map_or(1, char::len_utf8);
                for b in 1..ch_len {
                    norm_to_orig.push(i + b);
                }
                norm_text.push_str(&text[i..i + ch_len]);
                i += ch_len;
            }
        }
        norm_to_orig.push(bytes.len());

        let mut edits = EditBuf::default();
        let repl_with_nl = |s: &str| {
            if nl == "\n" {
                s.to_owned()
            } else {
                s.replace('\n', nl)
            }
        };
        if !self.regex && !self.whole_word && self.case_sensitive {
            if self.normalized_find == self.normalized_value {
                return Ok(None);
            }
            let repl = repl_with_nl(&self.normalized_value);
            for (start, _) in norm_text.match_indices(&self.normalized_find) {
                let end = start + self.normalized_find.len();
                edits.push(norm_to_orig[start]..norm_to_orig[end], repl.clone());
            }
        } else if let Some(re) = self.normalized_regex.as_ref() {
            if self.regex {
                let mut expanded = String::new();
                for caps in re.captures_iter(&norm_text) {
                    let Some(m) = caps.get(0) else { continue };
                    if m.start() == m.end()
                        || (self.whole_word && !is_word_boundary(&norm_text, m.start(), m.end()))
                    {
                        continue;
                    }
                    expanded.clear();
                    caps.expand(&self.normalized_value, &mut expanded);
                    edits.push(
                        norm_to_orig[m.start()]..norm_to_orig[m.end()],
                        repl_with_nl(&expanded),
                    );
                }
            } else {
                let repl = repl_with_nl(&self.normalized_value);
                for m in re.find_iter(&norm_text) {
                    if m.start() == m.end()
                        || (self.whole_word && !is_word_boundary(&norm_text, m.start(), m.end()))
                    {
                        continue;
                    }
                    edits.push(norm_to_orig[m.start()]..norm_to_orig[m.end()], repl.clone());
                }
            }
        }
        edits.apply(text)
    }

    fn apply_on(
        &self,
        text: &str,
        find: &str,
        value: &str,
        re: Option<&regex_lite::Regex>,
    ) -> Result<Option<String>, String> {
        if !self.regex && !self.whole_word && self.case_sensitive {
            if find == value {
                return Ok(None);
            }
            let mut out = String::new();
            let mut last = 0usize;
            for (start, _) in text.match_indices(find) {
                let gap = &text[last..start];
                if out.len() + gap.len() + value.len() > MAX_EDITOR_BYTES {
                    return Err("替换结果过大".into());
                }
                out.push_str(gap);
                out.push_str(value);
                last = start + find.len();
            }
            if last == 0 {
                return Ok(None);
            }
            let tail = &text[last..];
            if out.len() + tail.len() > MAX_EDITOR_BYTES {
                return Err("替换结果过大".into());
            }
            out.push_str(tail);
            return Ok(Some(out));
        }

        let Some(re) = re else {
            return Ok(None);
        };
        let mut out = String::new();
        let mut last = 0usize;
        let mut matched = false;
        let mut expanded = String::new();

        if self.regex {
            for caps in re.captures_iter(text) {
                let Some(m) = caps.get(0) else { continue };
                if m.start() == m.end()
                    || (self.whole_word && !is_word_boundary(text, m.start(), m.end()))
                {
                    continue;
                }
                expanded.clear();
                caps.expand(value, &mut expanded);
                let gap = &text[last..m.start()];
                if out.len() + gap.len() + expanded.len() > MAX_EDITOR_BYTES {
                    return Err("替换结果过大".into());
                }
                out.push_str(gap);
                out.push_str(&expanded);
                last = m.end();
                matched = true;
            }
        } else {
            for m in re.find_iter(text) {
                if m.start() == m.end()
                    || (self.whole_word && !is_word_boundary(text, m.start(), m.end()))
                {
                    continue;
                }
                let gap = &text[last..m.start()];
                if out.len() + gap.len() + value.len() > MAX_EDITOR_BYTES {
                    return Err("替换结果过大".into());
                }
                out.push_str(gap);
                out.push_str(value);
                last = m.end();
                matched = true;
            }
        }

        if !matched {
            return Ok(None);
        }
        let tail = &text[last..];
        if out.len() + tail.len() > MAX_EDITOR_BYTES {
            return Err("替换结果过大".into());
        }
        out.push_str(tail);
        Ok((out != text).then_some(out))
    }
}

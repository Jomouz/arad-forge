// SPDX-License-Identifier: GPL-3.0-only
//! Batch processing workbench (`ui.sheet`) and explorer transfer confirmation surface.
//! Supports interactive file queue selection, multi-step rule pipelines, saved presets/macros,
//! live unified diff preview, and atomic undoable application.

use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::{Arc, RwLock, Weak, mpsc},
    time::Duration,
};

use cpui::{FileDialog, FileDialogOutcome, IconName, Style, Ui};

use super::{
    compare::{
        self,
        lines::{Diff, compare_texts},
    },
    dialogs::NativePicker,
    explorer::item_rarity_color,
    row_icons,
};
use crate::{
    core::archive::{SearchKind, Source},
    service::{
        HistoryActor, HistoryKind,
        jobs::CompletedSearch,
        session::batch::{
            AddPolicy, BatchPreset, BatchProgress, Cancellation, ConditionKind, DirImport,
            ExtFilterMode, InsertPos, MathOp, Operation, Pipeline, Plan, QuestBatchOp,
            RoundingMode, Rule, SetMode, Transfer, parse_extension_list, path_matches_extensions,
            presets,
        },
    },
    ui::{
        shell::{AradForgeApp, TreeReveal},
        widgets::{card_style, icon_btn},
    },
};

const MODAL: &str = "batch-edit";
const EXPORT_PICKER: &str = "batch-queue-export";

const EXT_MODES: [(ExtFilterMode, &str); 2] = [
    (ExtFilterMode::Keep, "保留"),
    (ExtFilterMode::Exclude, "排除"),
];

const SET_MODES: [(SetMode, &str); 3] = [
    (SetMode::Single, "单值（严格）"),
    (SetMode::Operand, "第 N 个值"),
    (SetMode::SectionBody, "整段替换"),
];

const MATH_OPS: [(MathOp, &str); 5] = [
    (MathOp::Mul, "× 乘"),
    (MathOp::Add, "+ 加"),
    (MathOp::Sub, "- 减"),
    (MathOp::Div, "÷ 除"),
    (MathOp::Clamp, "限制区间"),
];

const ROUNDING_MODES: [(RoundingMode, &str); 3] = [
    (RoundingMode::Round, "四舍五入"),
    (RoundingMode::Floor, "向下取整"),
    (RoundingMode::Ceil, "向上取整"),
];

const ADD_POLICIES: [(AddPolicy, &str); 3] = [
    (AddPolicy::SkipExisting, "已有则跳过"),
    (AddPolicy::ReplaceExisting, "已有则覆盖"),
    (AddPolicy::AlwaysAppend, "始终追加"),
];

const INSERT_POSITIONS: [(InsertPos, &str); 3] = [
    (InsertPos::EndOfFile, "文件末尾"),
    (InsertPos::AfterTag, "指定词条后"),
    (InsertPos::BeforeTag, "指定词条前"),
];

const CONDITIONS: [(ConditionKind, &str); 9] = [
    (ConditionKind::Any, "无条件"),
    (ConditionKind::Eq, "等于 (=)"),
    (ConditionKind::Ne, "不等于 (!=)"),
    (ConditionKind::Gt, "大于 (>)"),
    (ConditionKind::Ge, "大于等于 (>=)"),
    (ConditionKind::Lt, "小于 (<)"),
    (ConditionKind::Le, "小于等于 (<=)"),
    (ConditionKind::Range, "数值区间"),
    (ConditionKind::Contains, "包含文本"),
];

const QUEST_BATCH_OPS: [(QuestBatchOp, &str); 5] = [
    (QuestBatchOp::DropRate, "任务掉落率设为指定值"),
    (QuestBatchOp::GoalCount, "收集与击杀目标数量设为指定值"),
    (QuestBatchOp::ClearPrerequisites, "清空前置任务要求"),
    (QuestBatchOp::ConvertToMeetNpc, "批量转为对话即可完成"),
    (QuestBatchOp::AddFixedReward, "统一追加固定物品奖励"),
];

const QUEST_COMMON_TAGS: &[(&str, &str)] = &[
    ("[level]", "任务等级范围（最低 最高）"),
    ("[grade]", "任务品质（主线/普通/每日等）"),
    ("[npc index]", "接取 NPC 编号"),
    ("[complete npc index]", "交付 NPC 编号"),
    ("[pre required quest]", "前置任务编号列表"),
    ("[type]", "完成条件类型"),
    ("[sub type]", "条件通关子类型"),
    ("[int data]", "完成条件参数数据"),
    ("[reward type]", "完成奖励类型"),
    ("[reward int data]", "固定奖励（金币/物品/职业物品）"),
    ("[reward selection int data]", "自选奖励物品"),
    ("[reward exp]", "任务经验奖励"),
    ("[gold multiple]", "金币奖励倍率 %"),
    ("[quest point]", "QP 奖励点数"),
    ("[difficulty]", "推荐难度（S/A/B/C/E）"),
    ("[cant giveup]", "不可放弃标记"),
    ("[monster reward item]", "怪物任务掉落"),
    ("[enemy reward item]", "敌人任务掉落"),
    ("[clear reward item]", "通关任务掉落"),
];

const COMMON_TAGS: &[(&str, &str)] = &[
    ("[minimum level]", "最低穿戴等级"),
    ("[HP MAX]", "生命值上限"),
    ("[MP MAX]", "魔法值上限"),
    ("[physical attack]", "力量"),
    ("[magical attack]", "智力"),
    ("[physical defense]", "体力"),
    ("[magical defense]", "精神"),
    ("[equipment physical attack]", "装备物理攻击"),
    ("[equipment magical attack]", "装备魔法攻击"),
    ("[equipment physical defense]", "装备物理防御"),
    ("[equipment magical defense]", "装备魔法防御"),
    ("[attack speed]", "攻击速度"),
    ("[casting speed]", "施放速度"),
    ("[move speed]", "移动速度"),
    ("[attach type]", "交易 / 绑定类型"),
    ("[usable job]", "适用职业（成对）"),
    ("[rarity]", "稀有度 (0白~8太初)"),
    ("[grade]", "装备品级 / 掉落等级"),
    ("[price]", "购买价格"),
    ("[value]", "出售回收价"),
    ("[weight]", "重量 (×10g)"),
    ("[durability]", "耐久度"),
    ("[cool time]", "冷却时间"),
    ("[creation rate]", "掉落权重"),
    ("[anti evil]", "抗魔值"),
    ("[possible kiri protect]", "凯丽保护券标记"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferKind {
    ExportFile,
    ExportFolder,
    ReplaceFile,
    ImportFilesToDir,
    ImportFolder,
}

pub(crate) struct Target {
    source: Weak<RwLock<Source>>,
    revision: u64,
    path: String,
    kind: TransferKind,
}

enum Outcome {
    Preview(Plan),
    Exported(String),
}

enum BatchScope {
    Search(Arc<CompletedSearch>),
    Entries {
        label: String,
        source: Weak<RwLock<Source>>,
        revision: u64,
    },
    Transfer,
}

struct QueueItem {
    path: String,
    name: Option<String>,
    checked: bool,
}

#[derive(Default)]
struct QueueView {
    items: Vec<QueueItem>,
    ext_counts: Vec<(String, usize)>,
    filter_text: String,
    only_checked: bool,
    cached_query: String,
    cached_exts: String,
    cached_ext_mode: ExtFilterMode,
    cached_only_checked: bool,
    cached_eligible_count: usize,
    checked_hash: u64,
    visible: Vec<usize>,
    dirty: bool,
}

impl QueueView {
    fn from_items(items: Vec<QueueItem>) -> Self {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for item in &items {
            if let Some((_, ext)) = item.path.rsplit_once('.')
                && !ext.is_empty()
                && ext.len() <= 12
            {
                *counts.entry(ext.to_ascii_lowercase()).or_default() += 1;
            }
        }
        let mut ext_counts: Vec<_> = counts.into_iter().collect();
        ext_counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ext_counts.truncate(8);
        Self {
            items,
            ext_counts,
            dirty: true,
            ..Default::default()
        }
    }

    fn refresh(&mut self, extensions: &str, ext_mode: ExtFilterMode) {
        if !self.dirty
            && self.cached_query == self.filter_text
            && self.cached_exts == extensions
            && self.cached_ext_mode == ext_mode
            && self.cached_only_checked == self.only_checked
        {
            return;
        }
        self.cached_query.clone_from(&self.filter_text);
        self.cached_exts = extensions.to_owned();
        self.cached_ext_mode = ext_mode;
        self.cached_only_checked = self.only_checked;
        self.dirty = false;

        let exts = parse_extension_list(extensions);
        let q = self.filter_text.trim().to_lowercase();
        self.visible.clear();
        let mut eligible = 0usize;
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for (idx, item) in self.items.iter().enumerate() {
            let ext_ok = path_matches_extensions(&item.path, &exts, ext_mode);
            if item.checked && ext_ok {
                eligible += 1;
                hash ^= idx as u64;
                hash = hash.wrapping_mul(0x100_0000_01b3);
            }
            if self.only_checked && !item.checked {
                continue;
            }
            if !ext_ok {
                continue;
            }
            if !q.is_empty()
                && !item.path.contains(&q)
                && !item
                    .name
                    .as_deref()
                    .is_some_and(|n| n.to_lowercase().contains(&q))
            {
                continue;
            }
            self.visible.push(idx);
        }
        self.cached_eligible_count = eligible;
        self.checked_hash = hash;
    }

    fn eligible_paths(&self, extensions: &str, ext_mode: ExtFilterMode) -> Vec<String> {
        let exts = parse_extension_list(extensions);
        self.items
            .iter()
            .filter(|item| item.checked && path_matches_extensions(&item.path, &exts, ext_mode))
            .map(|item| item.path.clone())
            .collect()
    }

    fn eligible_count(&self, extensions: &str, ext_mode: ExtFilterMode) -> usize {
        if !self.dirty && self.cached_exts == extensions && self.cached_ext_mode == ext_mode {
            return self.cached_eligible_count;
        }
        let exts = parse_extension_list(extensions);
        self.items
            .iter()
            .filter(|item| item.checked && path_matches_extensions(&item.path, &exts, ext_mode))
            .count()
    }

    fn uncheck_paths(&mut self, paths: &[String]) {
        let remove: HashSet<&str> = paths.iter().map(String::as_str).collect();
        for item in &mut self.items {
            if remove.contains(item.path.as_str()) {
                item.checked = false;
            }
        }
        self.dirty = true;
    }
}

struct Worker {
    receiver: mpsc::Receiver<Result<Outcome, String>>,
    stop: Cancellation,
    progress: BatchProgress,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub(crate) struct BatchDialog {
    scope: BatchScope,
    queue: QueueView,
    steps: Vec<Rule>,
    active_step: usize,
    extensions: String,
    ext_mode: ExtFilterMode,
    target_index_buf: String,
    presets: Vec<BatchPreset>,
    persist_presets: bool,
    preset_name_input: String,
    preview: Option<Plan>,
    preview_snapshot: Option<(Vec<Rule>, String, ExtFilterMode, u64)>,
    preview_filter: usize, // 0=全部, 1=变更, 2=失败
    selected_preview: Option<String>,
    selected_diff: Option<Result<Diff, String>>,
    diff_hunk: usize,
    diff_jump: bool,
    show_preview_tab: bool,
    picking_export: bool,
    worker: Option<Worker>,
    error: Option<String>,
    exporting: bool,
    auto_repreview: bool,
    #[cfg(test)]
    open_modal_next_frame: bool,
}

impl BatchDialog {
    fn new_workbench(
        scope: BatchScope,
        items: Vec<QueueItem>,
        initial_rule: Rule,
        persist_presets: bool,
    ) -> Self {
        let mut all_presets = presets::builtin_presets();
        if persist_presets {
            all_presets.extend(presets::load_user_presets());
        }
        let target_index_buf = if initial_rule.target_index > 0 {
            initial_rule.target_index.to_string()
        } else {
            String::new()
        };
        Self {
            scope,
            queue: QueueView::from_items(items),
            steps: vec![initial_rule],
            active_step: 0,
            extensions: String::new(),
            ext_mode: ExtFilterMode::Keep,
            target_index_buf,
            presets: all_presets,
            persist_presets,
            preset_name_input: String::new(),
            preview: None,
            preview_snapshot: None,
            preview_filter: 0,
            selected_preview: None,
            selected_diff: None,
            diff_hunk: 0,
            diff_jump: false,
            show_preview_tab: false,
            picking_export: false,
            worker: None,
            error: None,
            exporting: false,
            auto_repreview: false,
            #[cfg(test)]
            open_modal_next_frame: false,
        }
    }

    fn new_transfer(exporting: bool) -> Self {
        Self {
            scope: BatchScope::Transfer,
            queue: QueueView::default(),
            steps: Vec::new(),
            active_step: 0,
            extensions: String::new(),
            ext_mode: ExtFilterMode::Keep,
            target_index_buf: String::new(),
            presets: Vec::new(),
            persist_presets: false,
            preset_name_input: String::new(),
            preview: None,
            preview_snapshot: None,
            preview_filter: 0,
            selected_preview: None,
            selected_diff: None,
            diff_hunk: 0,
            diff_jump: false,
            show_preview_tab: true,
            picking_export: false,
            worker: None,
            error: None,
            exporting,
            auto_repreview: false,
            #[cfg(test)]
            open_modal_next_frame: false,
        }
    }

    fn current_snapshot(&self) -> (Vec<Rule>, String, ExtFilterMode, u64) {
        (
            self.steps.clone(),
            self.extensions.clone(),
            self.ext_mode,
            self.queue.checked_hash,
        )
    }

    fn invalidate_preview(&mut self) {
        self.preview = None;
        self.preview_snapshot = None;
        self.selected_preview = None;
        self.selected_diff = None;
        self.show_preview_tab = false;
    }

    fn is_workbench(&self) -> bool {
        !matches!(self.scope, BatchScope::Transfer)
    }

    fn pipeline(&self) -> Pipeline {
        Pipeline {
            steps: self.steps.clone(),
            extensions: self.extensions.clone(),
            ext_mode: self.ext_mode,
        }
    }

    fn sync_index_buf(&mut self) {
        if let Some(step) = self.steps.get(self.active_step) {
            self.target_index_buf = if step.target_index > 0 {
                step.target_index.to_string()
            } else {
                String::new()
            };
        }
    }

    fn select_preview_row(&mut self, path: String) {
        if self.selected_preview.as_deref() == Some(path.as_str()) && self.selected_diff.is_some() {
            return;
        }
        self.selected_preview = Some(path.clone());
        self.diff_hunk = 0;
        self.diff_jump = true;
        self.selected_diff = self.preview.as_ref().and_then(|plan| {
            let pair = plan.diffs.get(&path)?;
            Some(compare_texts(pair.before.clone(), pair.after.clone()))
        });
    }

    fn run(
        &mut self,
        ui: &Ui<'_>,
        work: impl FnOnce(&Cancellation, &BatchProgress) -> Result<Outcome, String> + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let stop = Cancellation::default();
        let progress = BatchProgress::default();
        self.worker = Some(Worker {
            receiver: rx,
            stop: stop.clone(),
            progress: progress.clone(),
        });
        self.error = None;
        let wake = ui.waker();
        std::thread::spawn(move || {
            let _ = tx.send(work(&stop, &progress));
            wake.wake();
        });
    }

    fn apply_preset(&mut self, idx: usize) {
        let Some(preset) = self.presets.get(idx).cloned() else {
            return;
        };
        self.worker = None;
        self.steps = preset.steps;
        self.active_step = 0;
        self.extensions = preset.extensions;
        self.ext_mode = preset.ext_mode;
        self.queue.dirty = true;
        self.invalidate_preview();
        self.error = None;
        self.sync_index_buf();
    }

    fn save_current_preset(&mut self) -> Result<String, String> {
        let name = self.preset_name_input.trim().to_owned();
        if name.is_empty() {
            return Err("请输入预设名称".into());
        }
        if name.chars().count() > 64 {
            return Err("预设名称长度不能超过 64 个字符".into());
        }
        let user_count = self
            .presets
            .iter()
            .filter(|p| !p.builtin && !p.name.eq_ignore_ascii_case(&name))
            .count();
        if user_count >= 64 {
            return Err("自定义预设数量已达上限（64 个），请先删除旧预设".into());
        }
        let preset = BatchPreset {
            name: name.clone(),
            builtin: false,
            extensions: self.extensions.clone(),
            ext_mode: self.ext_mode,
            steps: self.steps.clone(),
        };
        self.presets
            .retain(|p| p.builtin || !p.name.eq_ignore_ascii_case(&name));
        self.presets.push(preset);
        if self.persist_presets {
            presets::save_user_presets(&self.presets)?;
        }
        self.preset_name_input.clear();
        Ok(format!("已保存预设：{name}"))
    }

    fn delete_user_preset(&mut self, name: &str) -> Result<String, String> {
        self.presets.retain(|p| p.builtin || p.name != name);
        if self.persist_presets {
            presets::save_user_presets(&self.presets)?;
        }
        Ok(format!("已删除预设：{name}"))
    }
}

impl AradForgeApp {
    pub(crate) fn pick_transfer(&mut self, ui: &mut Ui<'_>, path: String, kind: TransferKind) {
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        if self.jobs.is_busy() || self.has_drafts() {
            ui.toast("请先处理未应用的草稿并等待后台任务完成");
            return;
        }
        let picker = match kind {
            TransferKind::ImportFolder => {
                FileDialog::open_folder().title("选择对应的本地目录，按相对路径导入已有文件")
            }
            TransferKind::ImportFilesToDir => FileDialog::open_files().title(
                if self.session.source_can_edit_tree {
                    "选择要导入到当前目录的文件（按文件名新建或更新；脚本与文本需为 UTF-8）"
                } else {
                    "选择要按文件名更新当前目录已有条目的文件（当前格式不支持新增文件；脚本与文本需为 UTF-8）"
                },
            ),
            TransferKind::ExportFolder => FileDialog::open_folder()
                .title("导出到所选目录（脚本与文本为 UTF-8，不覆盖已有文件）"),
            TransferKind::ReplaceFile => {
                FileDialog::open_file().title("选择文件以替换当前条目（脚本与文本需为 UTF-8）")
            }
            TransferKind::ExportFile => FileDialog::save_file()
                .title("导出文件（脚本与文本为 UTF-8）")
                .file_name(path.rsplit('/').next().unwrap_or("export.bin")),
        };
        let target = Target {
            source: Arc::downgrade(source),
            revision: self.session.history.revision(),
            path,
            kind,
        };
        self.dialogs
            .window(ui.window())
            .pick(ui, picker, NativePicker::Explorer(target));
    }

    pub(crate) fn start_transfer(&mut self, ui: &mut Ui<'_>, target: Target, chosen: Vec<PathBuf>) {
        let Some(src) = self.session.source_clone() else {
            return;
        };
        if !target.source.ptr_eq(&Arc::downgrade(&src))
            || self.session.history.revision() != target.revision
            || self.jobs.is_busy()
            || self.has_drafts()
        {
            ui.toast("工作区状态已变化，请重新选择文件");
            return;
        }
        if target.kind == TransferKind::ImportFilesToDir {
            let import = DirImport {
                dir: target.path,
                files: chosen,
            };
            let mut dialog = Box::new(BatchDialog::new_transfer(false));
            dialog.run(ui, move |stop, _| {
                import
                    .import(&src, target.revision, stop)
                    .map(Outcome::Preview)
            });
            self.dialogs.batch = Some(dialog);
            ui.open_dialog(MODAL);
            return;
        }
        let Some(dest) = chosen.into_iter().next() else {
            return;
        };
        let is_import = matches!(
            target.kind,
            TransferKind::ReplaceFile | TransferKind::ImportFolder
        );
        let is_folder = matches!(
            target.kind,
            TransferKind::ExportFolder | TransferKind::ImportFolder
        );
        let mut transfer = Transfer {
            folder: None,
            paths: Vec::new(),
            dest,
        };
        if is_folder {
            if target.path.is_empty() {
                let Some(result) = &self.session.search_result else {
                    return;
                };
                if !self.session.explorer_result_current() || result.outcome.hits.is_empty() {
                    ui.toast("搜索结果已过期，请重新搜索");
                    return;
                }
                transfer
                    .paths
                    .extend(result.outcome.hits.iter().map(|h| h.path.clone()));
                transfer.folder = Some(String::new());
            } else {
                let Some(tree) = &self.session.tree else {
                    return;
                };
                tree.visit_paths_under(&format!("{}/", target.path), &mut |path| {
                    transfer.paths.push(path.to_owned());
                    true
                });
                transfer.folder = Some(target.path);
            }
        } else {
            transfer.paths.push(target.path);
        }
        let mut dialog = Box::new(BatchDialog::new_transfer(!is_import));
        dialog.run(ui, move |stop, _| {
            if is_import {
                transfer
                    .import(&src, target.revision, stop)
                    .map(Outcome::Preview)
            } else {
                transfer.export(&src, stop).map(Outcome::Exported)
            }
        });
        self.dialogs.batch = Some(dialog);
        ui.open_dialog(MODAL);
    }

    pub(crate) fn export_search_results(&mut self, ui: &mut Ui<'_>) {
        let Some(result) = &self.session.search_result else {
            return;
        };
        if !self.session.explorer_result_current()
            || result.outcome.hits.is_empty()
            || self.jobs.is_busy()
        {
            ui.toast("请先完成有效搜索后再导出");
            return;
        }
        self.pick_transfer(ui, String::new(), TransferKind::ExportFolder);
    }

    pub(crate) fn open_search_batch(&mut self, ui: &mut Ui<'_>) {
        let Some(result) = &self.session.search_result else {
            return;
        };
        if !self.session.explorer_result_current()
            || result.outcome.truncated
            || result.outcome.hits.is_empty()
            || self.jobs.is_busy()
            || !self.session.source_can_edit
        {
            ui.toast("请重新搜索后再批处理");
            return;
        }
        if self.has_drafts() {
            ui.toast("请先应用或放弃未应用的草稿");
            return;
        }
        let mut rule = Rule::default();
        // Auto-detect tag query from any submitted Script search clause.
        let script_tag = result
            .queries
            .iter()
            .chain(std::iter::once(&result.request))
            .filter(|q| q.kind == SearchKind::Script)
            .find_map(|q| crate::core::archive::search::extract_query_tag(&q.keyword));
        if let Some((tag, is_missing)) = script_tag {
            rule.find = tag.to_owned();
            if is_missing {
                rule.operation = Operation::Add;
            }
        }
        let items: Vec<QueueItem> = result
            .outcome
            .hits
            .iter()
            .map(|h| QueueItem {
                path: h.path.clone(),
                name: h.name.clone(),
                checked: true,
            })
            .collect();
        self.dialogs.batch = Some(Box::new(BatchDialog::new_workbench(
            BatchScope::Search(result.clone()),
            items,
            rule,
            self.enable_live_services,
        )));
        ui.open_dialog(MODAL);
    }

    pub(crate) fn open_folder_batch(&mut self, ui: &mut Ui<'_>, folder: String) {
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        if !self.session.source_can_edit || self.jobs.is_busy() {
            ui.toast("当前封包不可编辑或后台任务进行中");
            return;
        }
        if self.has_drafts() {
            ui.toast("请先应用或放弃未应用的草稿");
            return;
        }
        let Some(tree) = &self.session.tree else {
            return;
        };
        let mut items = Vec::new();
        let prefix = if folder.is_empty() {
            String::new()
        } else {
            format!("{folder}/")
        };
        if prefix.is_empty() {
            if let Ok(guard) = source.read() {
                for path in guard.paths() {
                    let name = self
                        .session
                        .file_name_cache
                        .get(&path)
                        .and_then(|o| o.clone());
                    items.push(QueueItem {
                        path,
                        name,
                        checked: true,
                    });
                }
            }
        } else {
            tree.visit_paths_under(&prefix, &mut |path| {
                let name = self
                    .session
                    .file_name_cache
                    .get(path)
                    .and_then(|o| o.clone());
                items.push(QueueItem {
                    path: path.to_owned(),
                    name,
                    checked: true,
                });
                true
            });
        }
        if items.is_empty() {
            ui.toast("目标目录没有可处理的条目");
            return;
        }
        items.sort_by(|a, b| a.path.cmp(&b.path));
        let label = if folder.is_empty() {
            "全部封包条目".into()
        } else {
            format!("目录：{folder}")
        };
        self.dialogs.batch = Some(Box::new(BatchDialog::new_workbench(
            BatchScope::Entries {
                label,
                source: Arc::downgrade(source),
                revision: self.session.history.revision(),
            },
            items,
            Rule::default(),
            self.enable_live_services,
        )));
        ui.open_dialog(MODAL);
    }

    pub(crate) fn open_entries_batch(
        &mut self,
        ui: &mut Ui<'_>,
        label: String,
        entries: Vec<(String, Option<String>)>,
        initial_rule: Rule,
        default_extensions: String,
    ) {
        let Some(source) = self.session.source.as_ref() else {
            return;
        };
        if !self.session.source_can_edit || self.jobs.is_busy() {
            ui.toast("当前封包不可编辑或后台任务进行中");
            return;
        }
        if self.has_drafts() {
            ui.toast("请先应用或放弃未应用的草稿");
            return;
        }
        if entries.is_empty() {
            ui.toast("没有可批处理的条目");
            return;
        }
        let items = entries
            .into_iter()
            .map(|(path, name)| QueueItem {
                path,
                name,
                checked: true,
            })
            .collect();
        let mut dialog = BatchDialog::new_workbench(
            BatchScope::Entries {
                label,
                source: Arc::downgrade(source),
                revision: self.session.history.revision(),
            },
            items,
            initial_rule,
            self.enable_live_services,
        );
        dialog.extensions = default_extensions;
        self.dialogs.batch = Some(Box::new(dialog));
        ui.open_dialog(MODAL);
    }

    pub(crate) fn open_batch_workbench(&mut self, ui: &mut Ui<'_>) {
        if !self.session.is_open() {
            ui.toast("请先打开 PVF 封包");
            return;
        }
        if !self.session.source_can_edit {
            ui.toast("当前封包为只读，无法执行批处理");
            return;
        }
        if let Some(res) = &self.session.search_result
            && self.session.explorer_result_current()
            && !res.outcome.truncated
            && !res.outcome.hits.is_empty()
        {
            self.open_search_batch(ui);
            return;
        }
        let default_folder = self
            .session
            .selected_path
            .as_deref()
            .and_then(|p| p.rsplit_once('/').map(|(dir, _)| dir.to_owned()))
            .unwrap_or_default();
        self.open_folder_batch(ui, default_folder);
    }

    #[cfg(test)]
    pub(crate) fn install_transfer_preview_for_test(&mut self, plan: Plan) {
        let first_path = plan.rows.first().map(|r| r.path.clone());
        let mut dialog = Box::new(BatchDialog::new_transfer(false));
        dialog.preview = Some(plan);
        dialog.open_modal_next_frame = true;
        if let Some(p) = first_path {
            dialog.select_preview_row(p);
        }
        self.dialogs.batch = Some(dialog);
    }

    pub(crate) fn render_batch_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(mut state) = self.dialogs.batch.take() else {
            return;
        };
        #[cfg(test)]
        if std::mem::take(&mut state.open_modal_next_frame) {
            ui.open_dialog(MODAL);
        }

        // Scope validity check: never allow a stale batch over changed history or archive.
        let scope_stale = match &state.scope {
            BatchScope::Search(snapshot) => {
                !self.session.explorer_result_current()
                    || !self
                        .session
                        .search_result
                        .as_ref()
                        .is_some_and(|result| Arc::ptr_eq(result, snapshot))
            }
            BatchScope::Entries {
                source, revision, ..
            } => {
                self.session.history.revision() != *revision
                    || !self
                        .session
                        .source
                        .as_ref()
                        .is_some_and(|src| source.ptr_eq(&Arc::downgrade(src)))
            }
            BatchScope::Transfer => false,
        };
        if scope_stale {
            ui.close_dialog(MODAL);
            ui.toast("工作区状态已变化，请重新打开批处理");
            return;
        }

        // Consume export folder picker if opened from batch queue.
        if state.picking_export
            && let Some(outcome) = self
                .dialogs
                .window(ui.window())
                .view_outcome(ui, EXPORT_PICKER)
        {
            state.picking_export = false;
            match outcome {
                FileDialogOutcome::Chosen([dest]) => {
                    if let Some(src) = self.session.source_clone() {
                        let paths = state
                            .queue
                            .eligible_paths(&state.extensions, state.ext_mode);
                        if paths.is_empty() {
                            ui.toast("没有已勾选的文件可导出");
                        } else {
                            let transfer = Transfer {
                                folder: Some(String::new()),
                                paths,
                                dest: dest.clone(),
                            };
                            state.exporting = true;
                            state.run(ui, move |stop, _| {
                                transfer.export(&src, stop).map(Outcome::Exported)
                            });
                        }
                    }
                }
                FileDialogOutcome::Unavailable => {
                    ui.toast("无法打开目录选择器");
                }
                _ => {}
            }
        }

        // Poll background worker.
        if let Some(worker) = &state.worker {
            match worker.receiver.try_recv() {
                Ok(Ok(Outcome::Preview(plan))) => {
                    let first_path = plan.rows.first().map(|r| r.path.clone());
                    state.queue.refresh(&state.extensions, state.ext_mode);
                    state.preview = Some(plan);
                    state.preview_snapshot = Some(state.current_snapshot());
                    state.preview_filter = 0;
                    state.selected_preview = None;
                    state.selected_diff = None;
                    state.show_preview_tab = true;
                    state.worker = None;
                    if let Some(p) = first_path {
                        state.select_preview_row(p);
                    }
                }
                Ok(Ok(Outcome::Exported(msg))) => {
                    let was_transfer = !state.is_workbench();
                    state.worker = None;
                    state.exporting = false;
                    ui.toast(msg);
                    if was_transfer {
                        ui.close_dialog(MODAL);
                        return;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    ui.request_repaint_after(Duration::from_millis(60));
                }
                other => {
                    state.worker = None;
                    state.exporting = false;
                    state.error = Some(if let Ok(Err(msg)) = other {
                        msg
                    } else {
                        "后台任务异常终止".into()
                    });
                }
            }
        }

        if !state.is_workbench() {
            self.render_transfer_dialog(ui, state);
            return;
        }

        self.render_batch_workbench(ui, state);
    }

    fn render_transfer_dialog(&mut self, ui: &mut Ui<'_>, mut state: Box<BatchDialog>) {
        let mut cancel = false;
        let mut apply = false;
        let title = if state.exporting {
            "导出文件"
        } else {
            "导入预览"
        };
        let mut picked_row: Option<String> = None;

        ui.dialog(MODAL).title(title).children(|ui| {
            ui.column().w_fill().gap(10).children(|ui| {
                let mut valid = false;
                if let Some(plan) = &state.preview {
                    let failed = plan.failed;
                    let changed = plan.rows.len().saturating_sub(failed);
                    let created = plan
                        .rows
                        .iter()
                        .filter(|r| r.passed && r.kind == HistoryKind::FileCreate)
                        .count();
                    let updated = changed.saturating_sub(created);
                    valid = failed == 0 && plan.batch.is_some();
                    let summary = if created > 0 && updated > 0 {
                        format!(
                            "新建 {created} · 替换 {updated} · 跳过 {} · 校验失败 {failed}",
                            plan.skipped
                        )
                    } else if created > 0 {
                        format!("新建 {created} · 跳过 {} · 校验失败 {failed}", plan.skipped)
                    } else {
                        format!("替换 {changed} · 跳过 {} · 校验失败 {failed}", plan.skipped)
                    };
                    ui.text(&summary).font_medium();
                    let theme = ui.theme();
                    ui.list(plan.rows.len())
                        .row_height(46)
                        .h(220)
                        .bordered()
                        .show(|ui, i| {
                            let r = &plan.rows[i];
                            let selected = state.selected_preview.as_deref() == Some(&r.path);
                            let bg = if selected {
                                theme.surface.mix(theme.accent, 0.16)
                            } else {
                                theme.surface
                            };
                            let (_, resp) = ui
                                .container(Style::column().fill().px(6).py(3).gap(2).bg(bg))
                                .children_with_response(|ui| {
                                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                                        ui.badge(if r.kind == HistoryKind::FileCreate {
                                            "新建"
                                        } else {
                                            "替换"
                                        });
                                        ui.text(&r.path).truncate().tooltip(&r.path);
                                    });
                                    if let Some((line, msg)) = r.diagnostics.first() {
                                        ui.text(format_args!("L{line} {msg}"))
                                            .text_sm()
                                            .text_color(theme.danger)
                                            .truncate()
                                            .tooltip(msg);
                                    } else {
                                        ui.text(&r.summary)
                                            .text_sm()
                                            .muted()
                                            .truncate()
                                            .tooltip(&r.summary);
                                    }
                                });
                            if resp.clicked() {
                                picked_row = Some(r.path.clone());
                            }
                        });
                    if let Some(Ok(diff)) = &state.selected_diff {
                        ui.container(Style::column().w_fill().h(180).gap(4))
                            .children(|ui| {
                                compare::show_diff(
                                    ui,
                                    diff,
                                    &mut state.diff_hunk,
                                    &mut state.diff_jump,
                                );
                            });
                    }
                } else if state.worker.is_some() {
                    ui.text(if state.exporting {
                        "正在导出…"
                    } else {
                        "正在生成预览并校验…"
                    })
                    .muted();
                }
                if let Some(msg) = &state.error {
                    let danger = ui.theme().danger;
                    ui.text(msg).w_fill().text_color(danger);
                }
                ui.row().w_fill().justify_end().gap(8).children(|ui| {
                    if !state.exporting || state.worker.is_none() {
                        cancel = ui.button("取消").outline().clicked();
                    }
                    if state.preview.is_some() {
                        apply = ui
                            .button("确认应用")
                            .primary()
                            .disabled(!valid || self.jobs.is_busy() || self.has_drafts())
                            .clicked();
                    }
                });
            });
        });

        if let Some(p) = picked_row {
            state.select_preview_row(p);
        }
        if cancel || ui.dialog_dismissed(MODAL) {
            ui.close_dialog(MODAL);
            return;
        }
        if apply
            && let Some(plan) = state.preview.take()
            && let Some(batch) = plan.batch
        {
            match self.session.commit_batch(batch, title, HistoryActor::User) {
                Ok((files, doc)) => {
                    let first_created = files
                        .iter()
                        .find(|f| f.kind == HistoryKind::FileCreate)
                        .map(|f| f.path.clone());
                    if doc.is_some() {
                        self.sync_editor_document(doc);
                    }
                    if let Some(created_path) = first_created {
                        self.tag_filter_cache = None;
                        self.dialogs.lst_code_cache.clear();
                        self.lst_audit.clear();
                        if files.len() == 1 {
                            self.navigate_to(&created_path, 0);
                            self.located_tree_dir = None;
                            self.tree_reveal = TreeReveal::Requested;
                        }
                        self.session.reveal_tree_file(&created_path);
                    }
                    self.session.search_result = None;
                    ui.toast(format!("已应用 {} 个文件，可在历史中整批撤销", files.len()));
                    ui.close_dialog(MODAL);
                    ui.request_repaint();
                    return;
                }
                Err(e) => state.error = Some(e),
            }
        }
        self.dialogs.batch = Some(state);
    }

    fn render_batch_workbench(&mut self, ui: &mut Ui<'_>, mut state: Box<BatchDialog>) {
        let mut cancel = false;
        let mut trigger_preview = std::mem::take(&mut state.auto_repreview);
        let mut apply = false;
        let mut back = false;
        let mut exclude_failed = false;
        let mut exclude_single: Option<String> = None;
        let mut copy_changed_paths = false;
        let mut start_export = false;
        let mut toast_msg: Option<String> = None;
        let mut visible_icons = Vec::new();
        let mut pick_preview_row: Option<String> = None;

        state.queue.refresh(&state.extensions, state.ext_mode);
        let eligible_count = state
            .queue
            .eligible_count(&state.extensions, state.ext_mode);
        let total_items = state.queue.items.len();
        let scope_desc = match &state.scope {
            BatchScope::Search(res) => {
                format!("搜索结果 · {} 个文件", res.outcome.hits.len())
            }
            BatchScope::Entries { label, .. } => format!("{label} · {total_items} 个文件"),
            BatchScope::Transfer => String::new(),
        };

        let scale = ui.theme().text_scale.max(1.0);
        let (win_w, _) = ui.window_size();
        let width = (win_w - 16.0).clamp(420.0, 1180.0 * scale);
        let wide = width >= 760.0 * scale;
        let dark = self.theme_id.is_dark();

        ui.sheet(MODAL)
            .title("批处理工作台")
            .size(width)
            .children(|ui| {
                let t = ui.theme();
                // --- Header toolbar: scope, preset/macro bar, mode switcher ---
                ui.flow()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        ui.row().items_center().gap(8).children(|ui| {
                            ui.badge(&scope_desc);
                            if state.preview.is_some() {
                                ui.segmented(&mut state.show_preview_tab)
                                    .small()
                                    .children(|g| {
                                        g.item(false, "1. 规则配置");
                                        g.item(true, "2. 预览与差异");
                                    });
                            }
                        });
                        ui.row().items_center().gap(6).children(|ui| {
                            let macro_btn = ui
                                .button("预设 / 宏")
                                .icon(IconName::Sparkle)
                                .outline()
                                .small()
                                .disabled(state.worker.is_some())
                                .response();
                            let mut load_preset: Option<usize> = None;
                            let mut del_preset: Option<String> = None;
                            let mut save_preset = false;
                            ui.popover(&macro_btn).w(320.0 * scale).children(|ui| {
                                ui.text("常用批处理模板与自定义宏")
                                    .font_medium()
                                    .text_sm();
                                ui.row().w_fill().gap(4).items_center().children(|ui| {
                                    let sub = ui
                                        .text_input(&mut state.preset_name_input)
                                        .placeholder("输入名称保存当前步骤为宏…")
                                        .aria_label("预设名称")
                                        .w_fill()
                                        .submitted();
                                    if ui
                                        .button("保存")
                                        .primary()
                                        .small()
                                        .disabled(state.preset_name_input.trim().is_empty())
                                        .clicked()
                                        || (sub && !state.preset_name_input.trim().is_empty())
                                    {
                                        save_preset = true;
                                    }
                                });
                                ui.separator();
                                ui.scroll().w_fill().h(220).gap(4).children(|ui| {
                                    for (i, p) in state.presets.iter().enumerate() {
                                        ui.row()
                                            .w_fill()
                                            .items_center()
                                            .justify_between()
                                            .gap(4)
                                            .children(|ui| {
                                                let lbl = if p.builtin {
                                                    format!("{} ({}步)", p.name, p.steps.len())
                                                } else {
                                                    format!("★ {} ({}步)", p.name, p.steps.len())
                                                };
                                                if ui.menu_item(&lbl).clicked() {
                                                    load_preset = Some(i);
                                                    ui.close_popover();
                                                }
                                                if !p.builtin
                                                    && icon_btn(
                                                        ui,
                                                        "删除预设",
                                                        IconName::Trash,
                                                        "删除此自定义预设",
                                                    )
                                                {
                                                    del_preset = Some(p.name.clone());
                                                }
                                            });
                                    }
                                });
                            });
                            if let Some(i) = load_preset {
                                state.apply_preset(i);
                                toast_msg = Some("已载入批处理预设".into());
                            }
                            if let Some(name) = del_preset {
                                match state.delete_user_preset(&name) {
                                    Ok(m) | Err(m) => toast_msg = Some(m),
                                }
                            }
                            if save_preset {
                                match state.save_current_preset() {
                                    Ok(m) | Err(m) => toast_msg = Some(m),
                                }
                            }
                            if ui
                                .button("关闭")
                                .icon(IconName::Close)
                                .ghost()
                                .small()
                                .clicked()
                            {
                                cancel = true;
                            }
                        });
                    });

                ui.separator();

                // --- Main workspace: left file queue + right rule editor / diff preview ---
                let left_w = (width * 0.36).clamp(240.0, 410.0);
                let body = |ui: &mut Ui<'_>| {
                    // LEFT PANE: Pending files or preview file list
                    let left_style = if wide {
                        Style::column().w(left_w).h_fill().min_h(0.).gap(6)
                    } else {
                        Style::column().w_fill().h(200.).gap(6)
                    };
                    ui.container(left_style).children(|ui| {
                        if state.show_preview_tab && state.preview.is_some() {
                            render_preview_file_list(
                                ui,
                                &mut state,
                                &mut pick_preview_row,
                                &mut copy_changed_paths,
                            );
                        } else {
                            render_pending_file_queue(
                                ui,
                                &mut state,
                                &self.media.row_icons,
                                &mut visible_icons,
                                dark,
                                eligible_count,
                                &mut start_export,
                            );
                        }
                    });

                    // RIGHT PANE: Rule editor + pipeline OR diff preview
                    ui.column().fill().min_w(0).min_h(0).gap(8).children(|ui| {
                        if state.worker.is_some() {
                            render_worker_progress(ui, &state);
                        } else if state.show_preview_tab && state.preview.is_some() {
                            render_diff_inspector(
                                ui,
                                &mut state,
                                &mut exclude_failed,
                                &mut exclude_single,
                            );
                        } else {
                            render_rule_editor(
                                ui,
                                &mut state,
                                &self.session.tag_index.present_tags,
                                &self.session.tag_store,
                                &self.session.tag_index.version_key,
                                &self.session.tag_index.native_comments,
                                self.session.annotations.right.prefer_native_comments,
                                self.session.source_is_nkpi,
                            );
                        }
                    });
                };

                if wide {
                    ui.row().fill().min_h(0).gap(12).children(body);
                } else {
                    ui.column().fill().min_h(0).gap(10).children(body);
                }

                if let Some(msg) = &state.error {
                    ui.text(msg).w_fill().text_sm().text_color(t.danger);
                }

                ui.separator();

                // --- Footer actions ---
                let valid_plan = state
                    .preview
                    .as_ref()
                    .is_some_and(|p| p.failed == 0 && p.batch.is_some());
                let changed_count = state
                    .preview
                    .as_ref()
                    .map_or(0, |p| p.rows.iter().filter(|r| r.passed).count());
                ui.row()
                    .w_fill()
                    .justify_between()
                    .items_center()
                    .gap(8)
                    .children(|ui| {
                        let status_hint = if let Some(plan) = &state.preview {
                            format!(
                                "预览：变更 {} · 跳过 {} · 失败 {}（确认后可整批撤销）",
                                changed_count, plan.skipped, plan.failed
                            )
                        } else {
                            format!(
                                "待处理 {eligible_count} / {total_items} 个文件 · {} 个步骤（另存前不修改磁盘原包）",
                                state.steps.iter().filter(|r| r.enabled).count()
                            )
                        };
                        ui.text(status_hint).text_sm().muted().truncate();
                        ui.row().items_center().gap(8).children(|ui| {
                            if state.worker.is_some() {
                                if ui.button("取消任务").outline().clicked() {
                                    state.worker = None;
                                    state.exporting = false;
                                    state.error = Some("操作已取消".into());
                                }
                            } else {
                                if ui.button("取消").outline().clicked() {
                                    cancel = true;
                                }
                                if state.preview.is_some() && state.show_preview_tab {
                                    if ui.button("返回修改").ghost().clicked() {
                                        back = true;
                                    }
                                    apply = ui
                                        .button("确认应用")
                                        .icon(IconName::Check)
                                        .primary()
                                        .disabled(
                                            !valid_plan || self.jobs.is_busy() || self.has_drafts(),
                                        )
                                        .clicked();
                                } else {
                                    trigger_preview |= ui
                                        .button("预览变更")
                                        .icon(IconName::Play)
                                        .primary()
                                        .disabled(
                                            eligible_count == 0
                                                || self.jobs.is_busy()
                                                || self.has_drafts(),
                                        )
                                        .clicked();
                                }
                            }
                        });
                    });
            });

        self.media.row_icons.collect_visible(visible_icons);
        if let Some(msg) = toast_msg {
            ui.toast(msg);
        }
        if let Some(path) = pick_preview_row {
            state.select_preview_row(path);
        }
        if cancel || ui.dialog_dismissed(MODAL) {
            ui.close_dialog(MODAL);
            return;
        }
        if start_export && state.worker.is_none() {
            let dlg = FileDialog::open_folder()
                .title("导出已勾选的待处理文件（保留相对路径，不覆盖已有文件）");
            if self
                .dialogs
                .window(ui.window())
                .pick(ui, dlg, NativePicker::View(EXPORT_PICKER))
            {
                state.picking_export = true;
            }
        }
        state.queue.refresh(&state.extensions, state.ext_mode);
        if state.preview.is_some()
            && state.preview_snapshot.as_ref() != Some(&state.current_snapshot())
        {
            state.invalidate_preview();
        }
        if copy_changed_paths && let Some(plan) = &state.preview {
            let paths: Vec<&str> = plan
                .rows
                .iter()
                .filter(|r| r.passed)
                .map(|r| r.path.as_str())
                .collect();
            if !paths.is_empty() {
                ui.copy_text(paths.join("\n"));
                ui.toast(format!("已复制 {} 条变更文件路径", paths.len()));
            }
        }
        if let Some(path) = exclude_single {
            state.queue.uncheck_paths(&[path]);
            state.invalidate_preview();
            if state
                .queue
                .eligible_count(&state.extensions, state.ext_mode)
                > 0
            {
                trigger_preview = true;
            }
        }
        if exclude_failed && let Some(plan) = &state.preview {
            let failed = plan.failed_paths();
            if !failed.is_empty() {
                state.queue.uncheck_paths(&failed);
                state.invalidate_preview();
                trigger_preview = true;
            }
        }
        if back {
            state.show_preview_tab = false;
            state.error = None;
        }
        if trigger_preview && let Some(src) = self.session.source_clone() {
            let pipeline = state.pipeline();
            let paths = state
                .queue
                .eligible_paths(&state.extensions, state.ext_mode);
            if paths.is_empty() {
                state.error = Some("没有符合扩展名且已勾选的待处理文件".into());
            } else {
                let revision = self.session.history.revision();
                state.preview = None;
                state.selected_preview = None;
                state.selected_diff = None;
                state.run(ui, move |stop, progress| {
                    pipeline
                        .prepare(
                            &src,
                            revision,
                            paths.iter().map(String::as_str),
                            stop,
                            Some(progress),
                        )
                        .map(Outcome::Preview)
                });
            }
        }
        if apply
            && let Some(plan) = state.preview.take()
            && let Some(batch) = plan.batch
        {
            let note = state.pipeline().describe();
            match self.session.commit_batch(batch, &note, HistoryActor::User) {
                Ok((files, doc)) => {
                    if doc.is_some() {
                        self.sync_editor_document(doc);
                    }
                    self.session.search_result = None;
                    ui.toast(format!("已应用 {} 个文件，可在历史中整批撤销", files.len()));
                    ui.close_dialog(MODAL);
                    return;
                }
                Err(e) => state.error = Some(e),
            }
        }
        self.dialogs.batch = Some(state);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_pending_file_queue(
    ui: &mut Ui<'_>,
    state: &mut BatchDialog,
    row_icons_cache: &row_icons::RowIcons,
    visible_icons: &mut Vec<String>,
    dark: bool,
    eligible_count: usize,
    start_export: &mut bool,
) {
    let t = ui.theme();
    ui.row()
        .w_fill()
        .justify_between()
        .items_center()
        .gap(4)
        .children(|ui| {
            ui.text(format_args!(
                "待处理文件（已选 {eligible_count} / {}）",
                state.queue.items.len()
            ))
            .font_medium()
            .text_sm()
            .truncate();
            if ui
                .button("导出已选")
                .icon(IconName::Download)
                .ghost()
                .small()
                .disabled(eligible_count == 0 || state.worker.is_some())
                .tooltip("将当前已勾选且符合过滤条件的文件导出到本地目录")
                .clicked()
            {
                *start_export = true;
            }
        });

    ui.text_input(&mut state.queue.filter_text)
        .placeholder("筛选路径或名称…")
        .aria_label("筛选待处理文件")
        .w_fill();

    ui.row().w_fill().gap(4).items_center().children(|ui| {
        ui.select(&mut state.ext_mode, &EXT_MODES)
            .aria_label("扩展名过滤模式")
            .w(86);
        ui.text_input(&mut state.extensions)
            .placeholder("扩展名过滤，如 equ;stk（留空不限）")
            .aria_label("扩展名过滤")
            .w_fill();
    });

    if state.queue.ext_counts.len() > 1 {
        let mut clicked_ext: Option<String> = None;
        ui.flow().w_fill().gap(4).children(|ui| {
            for (ext, count) in &state.queue.ext_counts {
                if ui
                    .button(format!(".{ext} ({count})"))
                    .ghost()
                    .small()
                    .clicked()
                {
                    clicked_ext = Some(ext.clone());
                }
            }
        });
        if let Some(ext) = clicked_ext {
            if state.extensions.trim().eq_ignore_ascii_case(&ext) {
                state.extensions.clear();
            } else {
                state.extensions = ext;
            }
            state.queue.dirty = true;
        }
    }

    state.queue.refresh(&state.extensions, state.ext_mode);

    ui.row()
        .w_fill()
        .justify_between()
        .items_center()
        .gap(4)
        .children(|ui| {
            ui.row().items_center().gap(2).children(|ui| {
                if ui.button("全选").ghost().small().clicked() {
                    for &idx in &state.queue.visible {
                        state.queue.items[idx].checked = true;
                    }
                    state.queue.dirty = true;
                }
                if ui.button("全不选").ghost().small().clicked() {
                    for &idx in &state.queue.visible {
                        state.queue.items[idx].checked = false;
                    }
                    state.queue.dirty = true;
                }
                if ui.button("反选").ghost().small().clicked() {
                    for &idx in &state.queue.visible {
                        let c = &mut state.queue.items[idx].checked;
                        *c = !*c;
                    }
                    state.queue.dirty = true;
                }
            });
            ui.checkbox(&mut state.queue.only_checked, "仅看已选");
        });

    let visible_len = state.queue.visible.len();
    let stripe = t.surface.mix(t.foreground, 0.03);
    let mut toggled: Option<usize> = None;
    ui.list(visible_len)
        .row_height(t.row_height.max(26.0))
        .fill()
        .bordered()
        .show(|ui, row_i| {
            let idx = state.queue.visible[row_i];
            let item = &state.queue.items[idx];
            let (_, filename) = item.path.rsplit_once('/').unwrap_or(("", &item.path));
            let preview = row_icons_cache.get(&item.path);
            if preview.is_none() {
                row_icons_cache.queue_tree_visible(visible_icons, &item.path);
            }
            let rarity = preview
                .and_then(|p| p.rarity)
                .and_then(|r| item_rarity_color(r, dark));
            let name = item
                .name
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| preview.and_then(|p| p.name.as_deref()));
            let bg = if row_i % 2 == 1 { stripe } else { t.surface };
            let mut checked = item.checked;
            ui.key(&item.path, |ui| {
                ui.container(
                    Style::row()
                        .fill()
                        .px(4)
                        .gap(5)
                        .items_center()
                        .overflow_hidden()
                        .bg(bg),
                )
                .children(|ui| {
                    ui.checkbox(&mut checked, "");
                    row_icons::render_icon(ui, preview.and_then(|p| p.bitmap.as_ref()), filename);
                    ui.text(filename)
                        .text_sm()
                        .text_color(rarity.unwrap_or(t.foreground))
                        .truncate()
                        .tooltip(&item.path);
                    if let Some(name) = name {
                        ui.text(name)
                            .text_sm()
                            .text_color(rarity.unwrap_or(t.muted_foreground))
                            .truncate()
                            .w_fill()
                            .tooltip(&item.path);
                    }
                    if let Some(code) = preview.and_then(|p| p.code) {
                        ui.text(format_args!("<{code}>")).text_sm().muted();
                    }
                });
            });
            if checked != item.checked {
                toggled = Some(idx);
            }
        });
    if let Some(idx) = toggled {
        state.queue.items[idx].checked = !state.queue.items[idx].checked;
        state.queue.dirty = true;
    }
}

fn render_preview_file_list(
    ui: &mut Ui<'_>,
    state: &mut BatchDialog,
    pick_preview_row: &mut Option<String>,
    copy_changed_paths: &mut bool,
) {
    let Some(plan) = &state.preview else {
        return;
    };
    let t = ui.theme();
    let passed = plan.rows.iter().filter(|r| r.passed).count();
    let failed = plan.failed;

    ui.flow()
        .w_fill()
        .justify_between()
        .items_center()
        .gap(4)
        .children(|ui| {
            ui.segmented(&mut state.preview_filter)
                .small()
                .children(|g| {
                    g.item(0, format!("全部 {}", plan.rows.len()));
                    g.item(1, format!("变更 {passed}"));
                    if failed > 0 {
                        g.item(2, format!("失败 {failed}"));
                    }
                });
            if passed > 0
                && ui
                    .button("复制路径")
                    .icon(IconName::Copy)
                    .ghost()
                    .small()
                    .tooltip("复制所有将变更的文件路径列表")
                    .clicked()
            {
                *copy_changed_paths = true;
            }
        });
    if failed == 0 && state.preview_filter == 2 {
        state.preview_filter = 0;
    }

    let indices: Vec<usize> = plan
        .rows
        .iter()
        .enumerate()
        .filter(|(_, r)| match state.preview_filter {
            1 => r.passed,
            2 => !r.passed,
            _ => true,
        })
        .map(|(i, _)| i)
        .collect();

    ui.list(indices.len())
        .row_height(46.0)
        .fill()
        .bordered()
        .show(|ui, i| {
            let r = &plan.rows[indices[i]];
            let selected = state.selected_preview.as_deref() == Some(r.path.as_str());
            let bg = if selected {
                t.surface.mix(t.accent, 0.18)
            } else {
                t.surface
            };
            let (_, resp) = ui.key(&r.path, |ui| {
                ui.container(
                    Style::column()
                        .fill()
                        .px(6)
                        .py(3)
                        .gap(2)
                        .overflow_hidden()
                        .bg(bg),
                )
                .children_with_response(|ui| {
                    ui.row().w_fill().items_center().gap(6).children(|ui| {
                        ui.text(if r.passed { "变更" } else { "失败" })
                            .text_sm()
                            .text_color(if r.passed { t.success } else { t.danger });
                        ui.text(&r.path).text_sm().truncate().tooltip(&r.path);
                    });
                    if let Some((line, msg)) = r.diagnostics.first() {
                        ui.text(format_args!("L{line} {msg}"))
                            .text_sm()
                            .text_color(t.danger)
                            .truncate()
                            .tooltip(msg);
                    } else {
                        ui.text(&r.summary)
                            .text_sm()
                            .muted()
                            .truncate()
                            .tooltip(&r.summary);
                    }
                })
            });
            if resp.clicked() {
                *pick_preview_row = Some(r.path.clone());
            }
        });
}

fn render_worker_progress(ui: &mut Ui<'_>, state: &BatchDialog) {
    ui.column().fill().gap(8).children(|ui| {
        if state.exporting {
            ui.text("正在导出文件…").font_medium();
        } else if let Some(worker) = &state.worker {
            let (done, total) = worker.progress.counts();
            if total > 0 {
                ui.text(format!("正在检查文件（{done}/{total}）"))
                    .font_medium();
                ui.progress((done as f64 / total as f64).clamp(0.0, 1.0))
                    .w_fill();
            } else {
                ui.text("正在生成预览…").font_medium();
            }
        }
    });
}

fn render_diff_inspector(
    ui: &mut Ui<'_>,
    state: &mut BatchDialog,
    exclude_failed: &mut bool,
    exclude_single: &mut Option<String>,
) {
    let t = ui.theme();
    let Some(plan) = &state.preview else {
        return;
    };
    let passed = plan.rows.iter().filter(|r| r.passed).count();
    ui.flow()
        .w_fill()
        .justify_between()
        .items_center()
        .gap(8)
        .children(|ui| {
            ui.text(format_args!(
                "变更 {passed} · 跳过 {} · 校验失败 {}",
                plan.skipped, plan.failed
            ))
            .font_medium();
            if plan.failed > 0
                && ui
                    .button("跳过失败的文件")
                    .danger()
                    .small()
                    .tooltip("重新预览通过检查的文件")
                    .clicked()
            {
                *exclude_failed = true;
            }
        });

    let Some(sel_path) = state.selected_preview.clone() else {
        ui.text("在左侧选择条目查看变更前后逐行差异。").muted();
        return;
    };
    let row = plan.rows.iter().find(|r| r.path == sel_path);
    ui.row()
        .w_fill()
        .items_center()
        .justify_between()
        .gap(8)
        .children(|ui| {
            ui.text(&sel_path)
                .mono()
                .text_sm()
                .w_fill()
                .truncate()
                .tooltip(&sel_path);
            if ui
                .button("排除此文件")
                .outline()
                .small()
                .tooltip("取消勾选当前预览文件并重新生成批处理预览")
                .clicked()
            {
                *exclude_single = Some(sel_path.clone());
            }
        });

    if let Some(r) = row {
        if !r.diagnostics.is_empty() {
            ui.container(card_style(&t, false)).children(|ui| {
                for (line, msg) in r.diagnostics.iter().take(6) {
                    ui.text(format_args!("L{line}：{msg}"))
                        .text_sm()
                        .text_color(t.danger)
                        .w_fill();
                }
            });
        } else {
            ui.text(&r.summary).text_sm().muted().w_fill().truncate();
        }
    }

    match &state.selected_diff {
        Some(Ok(diff)) => {
            compare::show_diff(ui, diff, &mut state.diff_hunk, &mut state.diff_jump);
        }
        Some(Err(msg)) => {
            ui.text(msg).text_sm().muted();
        }
        None => {
            if row.is_some_and(|r| r.passed) {
                ui.text("该条目文本较大或已超出差异缓存上限，仍会完整校验并应用。")
                    .text_sm()
                    .muted();
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_rule_editor(
    ui: &mut Ui<'_>,
    state: &mut BatchDialog,
    present_tags: &[String],
    tag_store: &crate::core::catalog::TagStore,
    version_key: &str,
    native_comments: &std::collections::HashMap<String, Vec<crate::core::catalog::NativeComment>>,
    prefer_native: bool,
    is_nkpi: bool,
) {
    let t = ui.theme();
    if state.steps.is_empty() {
        state.steps.push(Rule::default());
        state.active_step = 0;
    }
    state.active_step = state.active_step.min(state.steps.len() - 1);

    // --- Step pipeline bar ---
    let mut add_step = false;
    let mut remove_step: Option<usize> = None;
    let mut move_up: Option<usize> = None;
    let mut move_down: Option<usize> = None;
    let mut select_step: Option<usize> = None;

    ui.container(card_style(&t, false)).children(|ui| {
        ui.row()
            .w_fill()
            .justify_between()
            .items_center()
            .gap(6)
            .children(|ui| {
                ui.text(format_args!(
                    "执行步骤（共 {} 步，按顺序在同一事务内生效）",
                    state.steps.len()
                ))
                .text_sm()
                .font_medium();
                if ui
                    .button("添加步骤")
                    .icon(IconName::Plus)
                    .outline()
                    .small()
                    .disabled(state.steps.len() >= 16)
                    .tooltip("串联多条修改规则，合并预览并一次撤销")
                    .clicked()
                {
                    add_step = true;
                }
            });
        if state.steps.len() > 1 {
            let step_count = state.steps.len();
            ui.column().w_fill().gap(3).children(|ui| {
                for (i, step) in state.steps.iter_mut().enumerate() {
                    let is_cur = i == state.active_step;
                    let bg = if is_cur {
                        t.surface.mix(t.accent, 0.16)
                    } else {
                        t.surface
                    };
                    ui.container(
                        Style::row()
                            .w_fill()
                            .px(6)
                            .py(2)
                            .gap(6)
                            .items_center()
                            .rounded(4)
                            .bg(bg),
                    )
                    .children(|ui| {
                        ui.checkbox(&mut step.enabled, "");
                        let label = format!("{}. {}", i + 1, step.describe());
                        let (_, row_resp) = ui
                            .container(
                                Style::row()
                                    .w_fill()
                                    .min_w(0.)
                                    .py(2)
                                    .px(4)
                                    .items_center()
                                    .overflow_hidden(),
                            )
                            .children_with_response(|ui| {
                                ui.text(&label)
                                    .text_sm()
                                    .w_fill()
                                    .truncate()
                                    .tooltip(&label);
                            });
                        if row_resp.clicked() {
                            select_step = Some(i);
                        }
                        if i > 0 && icon_btn(ui, "上移步骤", IconName::ChevronUp, "上移此步骤")
                        {
                            move_up = Some(i);
                        }
                        if i + 1 < step_count
                            && icon_btn(ui, "下移步骤", IconName::ChevronDown, "下移此步骤")
                        {
                            move_down = Some(i);
                        }
                        if icon_btn(ui, "删除步骤", IconName::Trash, "移除此步骤") {
                            remove_step = Some(i);
                        }
                    });
                }
            });
        }
    });

    if add_step {
        state.steps.push(Rule::default());
        state.active_step = state.steps.len() - 1;
        state.sync_index_buf();
    } else if let Some(i) = select_step {
        state.active_step = i;
        state.sync_index_buf();
    } else if let Some(i) = move_up
        && i > 0
    {
        state.steps.swap(i, i - 1);
        if state.active_step == i {
            state.active_step = i - 1;
        } else if state.active_step == i - 1 {
            state.active_step = i;
        }
        state.sync_index_buf();
    } else if let Some(i) = move_down
        && i + 1 < state.steps.len()
    {
        state.steps.swap(i, i + 1);
        if state.active_step == i {
            state.active_step = i + 1;
        } else if state.active_step == i + 1 {
            state.active_step = i;
        }
        state.sync_index_buf();
    } else if let Some(i) = remove_step
        && state.steps.len() > 1
    {
        state.steps.remove(i);
        if i < state.active_step {
            state.active_step -= 1;
        } else {
            state.active_step = state.active_step.min(state.steps.len() - 1);
        }
        state.sync_index_buf();
    }

    // --- Active rule form ---
    let step = &mut state.steps[state.active_step];
    let prev_op = step.operation;

    ui.segmented(&mut step.operation).small().children(|g| {
        g.item(Operation::Set, "修改词条");
        g.item(Operation::Math, "数值运算");
        g.item(Operation::Add, "添加词条");
        g.item(Operation::Delete, "删除词条");
        g.item(Operation::Replace, "查找替换");
        g.item(Operation::Quest, "任务结构");
    });

    if step.operation != prev_op {
        if step.operation == Operation::Delete {
            // Default to allowing paired section deletion when the user switches to Delete in UI.
            step.allow_paired = true;
        } else if step.operation == Operation::Quest {
            step.value = match step.quest_op {
                QuestBatchOp::DropRate => "100".into(),
                QuestBatchOp::GoalCount => "1".into(),
                QuestBatchOp::ClearPrerequisites | QuestBatchOp::ConvertToMeetNpc => String::new(),
                QuestBatchOp::AddFixedReward => {
                    if step.value.trim().parse::<i32>().is_ok() {
                        step.value.clone()
                    } else {
                        "1".into()
                    }
                }
            };
        }
    }

    if is_nkpi {
        ui.text("NKPI 封包支持结构化修改数值、运算、删除词条及复用已有字符串池词条/值。")
            .text_sm()
            .muted();
    }

    ui.scroll().fill().gap(8).children(|ui| {
        match step.operation {
            Operation::Set => {
                render_tag_input_row(
                    ui,
                    &mut step.find,
                    false,
                    "词条名，例如 [minimum level] 或 [attach type]",
                    present_tags,
                    tag_store,
                    version_key,
                    native_comments,
                    prefer_native,
                );
                ui.flow().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("模式").text_sm().muted();
                    ui.select(&mut step.set_mode, &SET_MODES)
                        .aria_label("修改模式")
                        .w(150);
                    if step.set_mode == SetMode::Operand {
                        ui.text("序号").text_sm().muted();
                        ui.text_input(&mut state.target_index_buf)
                            .placeholder("1")
                            .aria_label("操作数序号")
                            .w(64);
                        step.target_index = state.target_index_buf.trim().parse().unwrap_or(1).max(1);
                    }
                    if step.set_mode != SetMode::SectionBody {
                        ui.checkbox(&mut step.allow_paired, "允许成对区段 [/tag]");
                    }
                });
                if step.set_mode == SetMode::SectionBody {
                    ui.text_input(&mut step.value)
                        .aria_label("词条值")
                        .placeholder("词条体内容，支持多值/多行（如 `[all]` 或 6480\t6080）")
                        .multiline(4)
                        .w_fill();
                } else {
                    ui.text_input(&mut step.value)
                        .aria_label("词条值")
                        .placeholder("词条值，例如 45、1.5 或 `[free]`")
                        .w_fill();
                }
                render_condition_row(ui, &mut step.condition);
            }
            Operation::Math => {
                render_tag_input_row(
                    ui,
                    &mut step.find,
                    false,
                    "词条名，例如 [HP MAX]、[equipment physical attack]",
                    present_tags,
                    tag_store,
                    version_key,
                    native_comments,
                    prefer_native,
                );
                ui.flow().w_fill().gap(8).items_center().children(|ui| {
                    ui.select(&mut step.math_op, &MATH_OPS)
                        .aria_label("运算类型")
                        .w(105);
                    if step.math_op != MathOp::Clamp {
                        ui.text_input(&mut step.value)
                            .aria_label("运算数值")
                            .placeholder("例如 1.5、100 或 -10")
                            .w(140);
                    }
                    ui.text("取整").text_sm().muted();
                    ui.select(&mut step.rounding, &ROUNDING_MODES)
                        .aria_label("整数取整方式")
                        .w(118);
                });
                ui.flow().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("目标项").text_sm().muted();
                    ui.text_input(&mut state.target_index_buf)
                        .placeholder("留空=全部")
                        .aria_label("目标数值序号")
                        .w(96);
                    step.target_index = state.target_index_buf.trim().parse().unwrap_or(0);
                    ui.text("下限").text_sm().muted();
                    ui.text_input(&mut step.min_clamp)
                        .placeholder("可选")
                        .aria_label("最小值限制")
                        .w(80);
                    ui.text("上限").text_sm().muted();
                    ui.text_input(&mut step.max_clamp)
                        .placeholder("可选")
                        .aria_label("最大值限制")
                        .w(80);
                });
                render_condition_row(ui, &mut step.condition);
            }
            Operation::Add => {
                ui.checkbox(&mut step.raw_snippet, "追加多词条原始代码片段");
                if step.raw_snippet {
                    ui.text_input(&mut step.value)
                        .aria_label("词条值")
                        .placeholder("[HP MAX]\n\t500\n[MP MAX]\n\t500")
                        .multiline(5)
                        .w_fill();
                } else {
                    render_tag_input_row(
                        ui,
                        &mut step.find,
                        false,
                        "要添加的词条名，例如 [HP MAX] 或 [possible kiri protect]",
                        present_tags,
                        tag_store,
                        version_key,
                        native_comments,
                        prefer_native,
                    );
                    ui.text_input(&mut step.value)
                        .aria_label("词条值")
                        .placeholder("词条值，例如 500 或 `[all]`（留空则添加无值标记词条）")
                        .multiline(3)
                        .w_fill();
                    ui.flow().w_fill().gap(8).items_center().children(|ui| {
                        ui.text("冲突处理").text_sm().muted();
                        ui.select(&mut step.add_policy, &ADD_POLICIES)
                            .aria_label("冲突处理")
                            .w(118);
                        ui.checkbox(&mut step.paired_close, "生成闭合标签 [/tag]");
                    });
                }
                ui.flow().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("插入位置").text_sm().muted();
                    ui.select(&mut step.insert_pos, &INSERT_POSITIONS)
                        .aria_label("插入位置")
                        .w(118);
                    if step.insert_pos != InsertPos::EndOfFile {
                        ui.text_input(&mut step.anchor_tag)
                            .placeholder("锚点词条，如 [minimum level]")
                            .aria_label("锚点词条")
                            .w(180);
                        ui.checkbox(&mut step.anchor_fallback_eof, "无锚点时追加到末尾");
                    }
                });
            }
            Operation::Delete => {
                render_tag_input_row(
                    ui,
                    &mut step.find,
                    true,
                    "词条名（多个用 ; 或换行分隔），例如 [cool time]; [usable job]",
                    present_tags,
                    tag_store,
                    version_key,
                    native_comments,
                    prefer_native,
                );
                ui.checkbox(
                    &mut step.allow_paired,
                    "包含成对区段（自动匹配并整段删除 [tag]...[/tag]）",
                );
                render_condition_row(ui, &mut step.condition);
            }
            Operation::Replace => {
                ui.text("查找内容（自动适配 CRLF / LF / CR 换行）")
                    .text_sm()
                    .muted();
                ui.text_input(&mut step.find)
                    .aria_label("查找内容")
                    .placeholder("[minimum level]\n\t30")
                    .multiline(4)
                    .w_fill();
                ui.text("替换内容（正则模式支持 $1、$2 捕获组）")
                    .text_sm()
                    .muted();
                ui.text_input(&mut step.value)
                    .aria_label("替换内容")
                    .placeholder("[minimum level]\n\t45")
                    .multiline(4)
                    .w_fill();
                ui.flow().w_fill().gap(12).items_center().children(|ui| {
                    ui.checkbox(&mut step.case_sensitive, "Aa 区分大小写");
                    ui.checkbox(&mut step.whole_word, "W 全字匹配");
                    ui.checkbox(&mut step.regex, ".* 正则表达式");
                });
            }
            Operation::Quest => {
                ui.text("按 .qst 任务语义安全改写（兼容 Classic 二进制、传统明文、韩文标签与 NKPI 封包，非 .qst 文件自动跳过）。")
                    .text_sm()
                    .muted();
                let prev_qop = step.quest_op;
                ui.flow().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("任务操作").text_sm().muted();
                    ui.select(&mut step.quest_op, &QUEST_BATCH_OPS)
                        .aria_label("任务批处理操作")
                        .w(240);
                });
                if step.quest_op != prev_qop {
                    match step.quest_op {
                        QuestBatchOp::DropRate => step.value = "100".into(),
                        QuestBatchOp::GoalCount => step.value = "1".into(),
                        QuestBatchOp::ClearPrerequisites | QuestBatchOp::ConvertToMeetNpc => {
                            step.value.clear();
                        }
                        QuestBatchOp::AddFixedReward => {
                            if step.value.trim().is_empty() {
                                step.value = "1".into();
                            }
                        }
                    }
                }
                match step.quest_op {
                    QuestBatchOp::DropRate => {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text("目标掉落率 (%)").text_sm().muted();
                            ui.text_input(&mut step.value)
                                .placeholder("100")
                                .aria_label("目标掉落率")
                                .w(100);
                        });
                        ui.text("将每个任务的怪物/敌人/通关任务掉落概率统一设为指定百分比（0–100）。")
                            .text_sm()
                            .muted();
                    }
                    QuestBatchOp::GoalCount => {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text("目标收集/击杀数量").text_sm().muted();
                            ui.text_input(&mut step.value)
                                .placeholder("1")
                                .aria_label("目标任务数量")
                                .w(100);
                        });
                        ui.text("将收集物品（不含金币）、击杀怪物、击杀敌人的要求数量统一改为指定正整数。")
                            .text_sm()
                            .muted();
                    }
                    QuestBatchOp::ClearPrerequisites => {
                        ui.text("清空 [pre required quest] 前置任务列表，无前置的任务自动跳过。")
                            .text_sm()
                            .muted();
                    }
                    QuestBatchOp::ConvertToMeetNpc => {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text("对话 NPC 编号").text_sm().muted();
                            ui.text_input(&mut step.value)
                                .placeholder("留空 = 自动使用任务接取 NPC")
                                .aria_label("对话 NPC 编号")
                                .w(220);
                        });
                        ui.text("将所有可编辑的非对话完成任务改为 [meet npc]，可与任务接取 NPC 对话直接完成。")
                            .text_sm()
                            .muted();
                    }
                    QuestBatchOp::AddFixedReward => {
                        ui.flow().w_fill().gap(8).items_center().children(|ui| {
                            ui.text("奖励物品 ID").text_sm().muted();
                            ui.text_input(&mut step.find)
                                .placeholder("如 1001")
                                .aria_label("批量奖励物品 ID")
                                .w(110);
                            ui.text("数量").text_sm().muted();
                            ui.text_input(&mut step.value)
                                .placeholder("1")
                                .aria_label("批量奖励物品数量")
                                .w(80);
                            ui.text("已有物品时").text_sm().muted();
                            ui.select(&mut step.add_policy, &ADD_POLICIES)
                                .aria_label("奖励冲突处理")
                                .w(116);
                        });
                        ui.text("向采用物品流奖励（[item]/[title] 等）的任务固定奖励中追加指定物品。")
                            .text_sm()
                            .muted();
                    }
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_tag_input_row(
    ui: &mut Ui<'_>,
    tag_input: &mut String,
    multi: bool,
    placeholder: &str,
    present_tags: &[String],
    tag_store: &crate::core::catalog::TagStore,
    version_key: &str,
    native_comments: &std::collections::HashMap<String, Vec<crate::core::catalog::NativeComment>>,
    prefer_native: bool,
) {
    let mut picked: Option<String> = None;
    ui.row().w_fill().gap(6).items_start().children(|ui| {
        if multi {
            ui.text_input(tag_input)
                .aria_label("词条名")
                .placeholder(placeholder)
                .multiline(2)
                .w_fill();
        } else {
            ui.text_input(tag_input)
                .aria_label("词条名")
                .placeholder(placeholder)
                .w_fill();
        }
        let trigger = ui
            .button("词条库")
            .icon(IconName::Bookmark)
            .outline()
            .small()
            .tooltip("从常用装备词条或当前封包标签中快速填入")
            .response();
        ui.popover(&trigger).w(320.0).children(|ui| {
            let filter = tag_input
                .trim()
                .trim_matches(['[', ']'])
                .to_ascii_lowercase();
            ui.text("常用装备 / 物品 / 任务词条")
                .text_sm()
                .font_medium();
            ui.scroll().w_fill().h(260).gap(2).children(|ui| {
                for &(tag, desc) in COMMON_TAGS {
                    if !filter.is_empty()
                        && !tag.to_ascii_lowercase().contains(&filter)
                        && !desc.contains(&filter)
                    {
                        continue;
                    }
                    if ui.menu_item(format!("{tag}  —  {desc}")).clicked() {
                        picked = Some(tag.to_owned());
                        ui.close_popover();
                    }
                }
                let matching_quest: Vec<_> = QUEST_COMMON_TAGS
                    .iter()
                    .copied()
                    .filter(|&(tag, desc)| {
                        filter.is_empty()
                            || tag.to_ascii_lowercase().contains(&filter)
                            || desc.contains(&filter)
                    })
                    .collect();
                if !matching_quest.is_empty() {
                    ui.separator();
                    ui.text("常用任务词条 (.qst)").text_sm().muted();
                    for (tag, desc) in matching_quest {
                        if ui.menu_item(format!("{tag}  —  {desc}")).clicked() {
                            picked = Some(tag.to_owned());
                            ui.close_popover();
                        }
                    }
                }
                if !present_tags.is_empty() && !filter.is_empty() {
                    ui.separator();
                    ui.text("当前封包匹配标签").text_sm().muted();
                    for norm in present_tags.iter().filter(|t| t.contains(&filter)).take(24) {
                        let resolved = tag_store.resolve_single(version_key, norm, native_comments);
                        let note = resolved
                            .primary_comment_with_pref(prefer_native)
                            .and_then(|c| crate::core::catalog::clean_bookmark_summary(c, 18))
                            .unwrap_or_default();
                        let tag = format!("[{norm}]");
                        let label = if note.is_empty() {
                            tag.clone()
                        } else {
                            format!("{tag}  —  {note}")
                        };
                        if ui.menu_item(&label).clicked() {
                            picked = Some(tag);
                            ui.close_popover();
                        }
                    }
                }
            });
        });
    });
    if let Some(tag) = picked {
        if multi && !tag_input.trim().is_empty() {
            if !tag_input.trim_end().ends_with(';') {
                tag_input.push_str("; ");
            }
            tag_input.push_str(&tag);
        } else {
            *tag_input = tag;
        }
    }
}

fn render_condition_row(ui: &mut Ui<'_>, cond: &mut crate::service::session::batch::RuleCondition) {
    ui.flow().w_fill().gap(6).items_center().children(|ui| {
        ui.text("生效条件").text_sm().muted();
        ui.select(&mut cond.kind, &CONDITIONS)
            .aria_label("选择生效条件")
            .w(122);
        if cond.kind != ConditionKind::Any {
            ui.text_input(&mut cond.value)
                .aria_label("条件值")
                .placeholder(if cond.kind == ConditionKind::Range {
                    "下限"
                } else {
                    "匹配值，如 30 或 `[sealing]`"
                })
                .w(140);
        }
        if cond.kind == ConditionKind::Range {
            ui.text("至").text_sm().muted();
            ui.text_input(&mut cond.max_value)
                .aria_label("条件上限")
                .placeholder("上限")
                .w(90);
        }
    });
}

// SPDX-License-Identifier: GPL-3.0-only
use std::{
    collections::{BTreeMap, HashMap},
    hash::{DefaultHasher, Hash, Hasher},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

use cpui::{Bitmap, IconName, Scrollbar, Style, Ui};

use super::row_icons::RowIcons;

mod appearance;
mod cash_shop;
mod item_catalog;
mod item_detail;
mod quests;
mod shelf;
mod skill_canvas;
mod skill_learning;
mod usages;
mod world_drop;

use crate::{
    core::{
        archive::Source,
        game_data::{
            Awakening, CashEdit, ConditionKind, Detail, Document, DropEdit, Entry, GameIndex, Icon,
            IndexProgress, NumberField, QuestEdit, ShopFormat, ShopSlotChange, SkillContext, View,
        },
    },
    service::{EditHistory, StepMutation, WorkspaceSession},
    ui::shell::AradForgeApp,
};

/// Bound intermediate row and icon work during programmatic scrolls.
const SMOOTH_LIST_LIMIT: usize = 48;

fn quest_grade_options(index: &GameIndex, current: usize) -> Vec<(usize, &'static str)> {
    use crate::core::game_data::GRADES;
    if index.quest_info.is_empty() {
        return GRADES.iter().copied().enumerate().collect();
    }
    let mut mask = index.quest_grade_mask | 1u64;
    if current < GRADES.len() && current < 64 {
        mask |= 1u64 << current;
    }
    GRADES
        .iter()
        .copied()
        .enumerate()
        .filter(|&(i, _)| i < 64 && (mask & (1u64 << i)) != 0)
        .collect()
}

#[derive(Clone, Default)]
struct Location {
    mode: usize,
    filter: String,
    item_category: usize,
    item_filter: item_catalog::ItemFilter,
    quest_condition: Option<ConditionKind>,
    npc_id: Option<i32>,
    job: usize,
    skill_view: usize,
    skill_slot: usize,
    awakening: Awakening,
    tree_branch: String,
    path: String,
    sub: usize,
    shelf_row: usize,
    selected: usize,
    shop_format: ShopFormat,
    cash_query: String,
    cash_page_input: String,
    cash_job: String,
    cash_layout: Option<cash_shop::CashLayout>,
}

#[derive(Default)]
struct BrowseQuery {
    view: usize,
    job: usize,
    category: usize,
    skill_view: usize,
    quest_condition: Option<ConditionKind>,
    item_filter: item_catalog::ItemFilter,
    item_meta_ready: bool,
    text: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct HistoryPosition {
    cursor: usize,
    step: Option<usize>,
    encoding_revision: u64,
}

impl HistoryPosition {
    fn current(history: &EditHistory, encoding_revision: u64) -> Self {
        Self {
            cursor: history.cursor,
            step: history.cursor.checked_sub(1).map(|i| history.steps[i].id),
            encoding_revision,
        }
    }

    fn changed_path(self, current: Self, history: &EditHistory) -> Option<&str> {
        if self.encoding_revision != current.encoding_revision {
            return None;
        }
        let step_at = |cursor: usize| {
            cursor
                .checked_sub(1)
                .and_then(|index| history.steps.get(index))
        };
        if self.cursor.abs_diff(current.cursor) != 1
            || self.step != step_at(self.cursor).map(|step| step.id)
        {
            return None;
        }
        let step = step_at(self.cursor.max(current.cursor))?;
        match step.mutation() {
            StepMutation::FileBytes {
                before: Some(before),
                after: Some(after),
            } if !before.is_empty() && !after.is_empty() => Some(&step.path),
            _ => None,
        }
    }
}

struct PendingIndex {
    receiver: mpsc::Receiver<Option<GameIndex>>,
    cancelled: Arc<AtomicBool>,
    progress: Arc<IndexProgress>,
    revision: u64,
}

impl Drop for PendingIndex {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(crate) struct GameDataUi {
    pub open: bool,
    index: Option<GameIndex>,
    pending: Option<PendingIndex>,
    index_failed: bool,
    location: Location,
    remembered: [Location; 7],
    visual: appearance::Cache,
    hover_visual: appearance::Cache,
    pending_reference: Option<(u64, crate::core::game_data::Reference)>,
    back: Vec<Location>,
    forward: Vec<Location>,
    document: Option<Result<Document, String>>,
    inline_skill: Option<Result<Document, String>>,
    inline_path: String,
    form: Form,
    combat: bool,
    skill_group: usize,
    skill_level: Option<usize>,
    tree_skill_slot: Option<usize>,
    canvas: skill_canvas::SkillCanvas,
    level_query: String,
    position: bool,
    field_preview: bool,
    revision: HistoryPosition,
    media_revision: Option<u64>,
    icons: HashMap<Icon, Option<Bitmap>>,
    shop_icons: HashMap<i32, Option<Icon>>,
    shelf_art: HashMap<&'static str, Option<Bitmap>>,
    shelf_tile: Option<Option<shelf::ShelfTile>>,
    shelf_profile: usize,
    shelf_restore: bool,
    stock_selection: shelf::Selection,
    dark: bool,
    shop_catalog: shelf::Catalog,
    item_catalog: item_catalog::ItemCatalogState,
    linked_item_cache: Option<(i32, Option<Box<crate::core::game_data::Item>>)>,
    expanded_package: bool,
    monster_names: HashMap<i32, String>,
    usages: usages::Lookup,
    detected_cash_layout: Option<Option<cash_shop::CashLayout>>,
    cash_filter: Option<cash_shop::CashFilter>,
    cash_drafts: cash_shop::CashDrafts,
    cash_adding: bool,
    cash_weapon_jobs: Option<cash_shop::CashWeaponJobs>,
    shelf_scroll: Option<(bool, std::time::Duration)>,
    browse_query: Option<BrowseQuery>,
    hits: Vec<usize>,
    drops: world_drop::DropWorkspace,
    quest: quests::QuestWorkspace,
    pending_open_path: Option<String>,
    shop_picker: Option<ShopPicker>,
    shop_format_notice: bool,
}

#[derive(Default)]
struct Form {
    key: String,
    pages: BTreeMap<String, FormPage>,
    show_footer: bool,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct FormPage {
    fields: Vec<NumberField>,
    values: Vec<String>,
    cash: Option<cash_shop::ProductDraft>,
    conflict: bool,
    owner: Option<(String, View)>,
    #[serde(default)]
    base: Option<(usize, u32)>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct RecoveredForms {
    pages: BTreeMap<String, FormPage>,
    cash: cash_shop::CashDrafts,
    quest: Option<quests::QuestDraft>,
    drops: Option<world_drop::RecoveredDrop>,
}

#[derive(Default)]
struct ShopPicker {
    replace: bool,
    query: String,
    previous_query: String,
    matches: Vec<usize>,
}

enum Action {
    Follow(usize, String),
    Npc(i32),
    Source(String),
    Item(String),
    PlayAni(String),
    Skill(String),
    SkillInJob(usize, String),
    Apply(Vec<(NumberField, String)>, Option<ShopSlotChange>),
    ApplySkill(Vec<(NumberField, String)>),
    ApplyCash(Vec<(NumberField, String)>, cash_shop::ProductDraft),
    EditCash(CashEdit),
    EditDrop(usize, DropEdit),
    EditQuest(QuestEdit),
    BatchEntries {
        label: String,
        items: Vec<(String, Option<String>)>,
        is_quest: bool,
    },
    SavePvf,
    ChooseImagePacks,
}

impl AradForgeApp {
    pub(crate) fn apply_form_drafts_for_save(&mut self, ui: &mut Ui<'_>) -> bool {
        let mut state = std::mem::take(&mut self.game_data);
        let text_drafts = self
            .document_groups
            .draft_paths()
            .chain(
                self.session
                    .selected_path
                    .as_deref()
                    .filter(|_| self.editor.is_dirty()),
            )
            .collect::<std::collections::HashSet<_>>();
        if let Some(path) = state
            .dirty_paths()
            .into_iter()
            .find(|path| text_drafts.contains(path))
        {
            self.navigate_to(path, 0);
            self.active_tab = 0;
            ui.toast(format!(
                "{path} 同时有正文和表单草稿，已打开正文。请先应用或放弃其中一份"
            ));
            state.close();
            self.game_data = state;
            return false;
        }
        let start = self.session.history.cursor;
        let result = state
            .apply_numeric_drafts(self)
            .and_then(|()| state.apply_structured_drafts(self, ui));
        if self.session.history.cursor > start + 1 {
            self.session
                .history
                .mark_actor_transaction(start, crate::service::history::HistoryActor::User);
        }
        if let Err(error) = &result {
            state.open = true;
            ui.toast(format!("表单草稿需要处理：{error}"));
        }
        self.game_data = state;
        result.is_ok()
    }

    pub(crate) fn render_game_data(&mut self, ui: &mut Ui<'_>) {
        let mut state = std::mem::take(&mut self.game_data);
        state.dark = self.theme_id.is_dark();
        let can_read = !self.jobs.is_busy();
        let can_edit = !self.has_unapplied_edits() && can_read;
        let previous_npc = state.location.npc_id;
        let was_pending = state.pending.is_some();
        let action = state.render(
            &mut self.session,
            &mut self.media.row_icons,
            ui,
            can_read,
            can_edit,
        );
        if was_pending && state.pending.is_none() {
            self.memory_readout = None;
        }
        if state.location.mode != 5 || previous_npc != state.location.npc_id {
            self.media.pinned.close_catalog();
        }
        match action {
            Some(Action::Follow(mode, path)) => state.follow(mode, path),
            Some(Action::Npc(id)) => state.follow_npc(id),
            Some(Action::PlayAni(path)) => self.play_catalog_ani(ui, path),
            Some(Action::Source(path)) => {
                if self.dirty {
                    ui.toast("请先应用当前脚本修改");
                } else {
                    state.close();
                    self.navigate_to(&path, 0);
                }
            }
            Some(Action::Item(path)) => state.follow(3, path),
            Some(Action::Skill(path)) => state.follow(2, path),
            Some(Action::SkillInJob(job, path)) => {
                state.follow(2, path);
                state.location.job = job;
            }
            Some(Action::ChooseImagePacks) => self.trigger_pick_image_packs_dialog(ui),
            Some(Action::SavePvf) => {
                // The shell must see the real draft state, not mem::take's placeholder.
                self.game_data = state;
                self.trigger_save_pvf_dialog(ui);
                return;
            }
            Some(Action::BatchEntries {
                label,
                items,
                is_quest,
            }) => {
                self.game_data = state;
                let mut rule = crate::service::session::batch::Rule::default();
                let default_ext = if is_quest {
                    rule.operation = crate::service::session::batch::Operation::Quest;
                    rule.value = "100".into();
                    "qst".to_owned()
                } else {
                    String::new()
                };
                self.open_entries_batch(ui, label, items, rule, default_ext);
                return;
            }
            Some(Action::EditDrop(file, edit)) => {
                if let Some(doc) = state.drops.document(file) {
                    let result = self.session.apply_drop_edit(doc, edit);
                    self.diagnostics
                        .outcome("visual.edit_world_drop", result.is_ok(), []);
                    match result {
                        Ok((toast, reloaded)) => {
                            if reloaded.is_some() {
                                self.sync_editor_document(reloaded);
                            }
                            state
                                .drops
                                .applied(ui, file, edit, self.session.history.revision());
                            ui.toast(toast);
                        }
                        Err(error) => {
                            ui.toast(error);
                        }
                    }
                }
            }
            Some(Action::EditQuest(edit)) => {
                if let Some(Ok(doc)) = &state.document {
                    let result = self.session.apply_quest_edit(doc, &edit);
                    self.diagnostics
                        .outcome("visual.edit_quest", result.is_ok(), []);
                    match result {
                        Ok((toast, reloaded)) => {
                            if reloaded.is_some() {
                                self.sync_editor_document(reloaded);
                            }
                            state.quest.applied(ui);
                            ui.toast(toast);
                        }
                        Err(error) => {
                            ui.toast(error);
                        }
                    }
                }
            }
            Some(Action::EditCash(edit)) => {
                if let Some(Ok(doc)) = &state.document {
                    let appended_section = match &edit {
                        CashEdit::Append { section, .. }
                        | CashEdit::Listing {
                            section,
                            append_id: Some(_),
                            ..
                        } => Some(*section),
                        _ => None,
                    };
                    let first_added = appended_section.and_then(|section| match &doc.detail {
                        Detail::CashShop(shop) => {
                            let row = shop.sections.get(section)?.products.as_ref()?.len();
                            Some((section, row, shop.format))
                        }
                        _ => None,
                    });
                    let result = self.session.apply_cash_edit(doc, &edit);
                    self.diagnostics
                        .outcome("visual.edit_cash_shop", result.is_ok(), []);
                    match result {
                        Ok((toast, reloaded)) => {
                            if reloaded.is_some() {
                                self.sync_editor_document(reloaded);
                            }
                            state.cash_drafts.applied(&doc.path, &edit);
                            if let Some((section, row, format)) = first_added {
                                state.focus_cash_listing(section, row, format);
                            }
                            ui.toast(toast);
                        }
                        Err(error) => {
                            ui.toast(error);
                        }
                    }
                }
            }
            Some(action @ (Action::Apply(..) | Action::ApplySkill(_) | Action::ApplyCash(..))) => {
                let (doc, fields, slot, cash) = match action {
                    Action::Apply(fields, slot) => (&state.document, fields, slot, None),
                    Action::ApplySkill(fields) => (&state.inline_skill, fields, None, None),
                    Action::ApplyCash(fields, cash) => (&state.document, fields, None, Some(cash)),
                    _ => unreachable!(),
                };
                if let Some(Ok(doc)) = doc {
                    let fields: Vec<_> = fields
                        .iter()
                        .map(|(field, value)| (field, value.as_str()))
                        .collect();
                    let result = if let Some(cash) = cash {
                        self.session.apply_cash_form(
                            doc,
                            cash.section,
                            cash.row,
                            &fields,
                            &cash.changes().collect::<Vec<_>>(),
                        )
                    } else {
                        self.session.apply_visual_fields(doc, &fields, slot)
                    };
                    self.diagnostics.outcome(
                        "visual.edit_fields",
                        result.is_ok(),
                        [("fields", crate::service::diagnostics::count(fields.len()))],
                    );
                    match result {
                        Ok((toast, reloaded)) => {
                            if reloaded.is_some() {
                                self.sync_editor_document(reloaded);
                            }
                            if !matches!(doc.detail, Detail::Shop(_)) {
                                state.form.discard_current();
                            }
                            state.shop_picker = None;
                            ui.toast(toast);
                        }
                        Err(err) => {
                            ui.toast(err);
                        }
                    }
                }
            }
            None => {}
        }
        self.game_data = state;
    }
}

fn load_form_document(
    session: &WorkspaceSession,
    path: &str,
    view: View,
) -> Result<Document, String> {
    let source = session.source_clone().ok_or("封包不可用")?;
    let source = source.read().map_err(|_| "封包不可用")?;
    Document::load(&source, path, view)
}

impl GameDataUi {
    fn apply_numeric_drafts(&mut self, app: &mut AradForgeApp) -> Result<(), String> {
        let mut documents = BTreeMap::new();
        for (key, page) in self.form.dirty_pages() {
            let (path, view) = page.owner.as_ref().ok_or("无法定位表单草稿")?;
            let (chosen_view, keys, conflict) = documents
                .entry(path.clone())
                .or_insert_with(|| (*view, Vec::new(), false));
            *conflict |= page.conflict || view != chosen_view;
            keys.push(key.clone());
        }

        if let Some((path, _)) = documents.iter().find(|(_, (_, _, conflict))| *conflict) {
            self.open_path_in_visual(path);
            return Err("源字段已变更，请回到表单核对".into());
        }
        for (path, (view, keys, _)) in documents {
            if let Err(error) = self.apply_numeric_document(app, &path, view, &keys) {
                self.open_path_in_visual(&path);
                return Err(error);
            }
        }
        Ok(())
    }

    fn apply_numeric_document(
        &mut self,
        app: &mut AradForgeApp,
        path: &str,
        view: View,
        keys: &[String],
    ) -> Result<(), String> {
        let mut doc = load_form_document(&app.session, path, view)?;
        if view == View::CashShop {
            for (index, key) in keys.iter().enumerate() {
                let page = &self.form.pages[key];
                let cash = page.cash.as_ref().ok_or("找不到商品草稿")?;
                let fields = cash.rebind_fields(&doc, page)?;
                let (_, reloaded) = app.session.apply_cash_form(
                    &doc,
                    cash.section,
                    cash.row,
                    &fields,
                    &cash.changes().collect::<Vec<_>>(),
                )?;
                self.form.pages.remove(key);
                if reloaded.is_some() {
                    app.sync_editor_document(reloaded);
                }
                if index + 1 < keys.len() {
                    doc = load_form_document(&app.session, path, View::CashShop)?;
                }
            }
        } else {
            // Multiple pages can use offsets into the same text. Validate and
            // write them together, before a longer number shifts the offsets.
            let base = doc.draft_base();
            if keys
                .iter()
                .any(|key| self.form.pages[key].base != Some(base))
            {
                return Err("条目已变更，请打开有草稿的表单核对".into());
            }
            let fields: Vec<_> = keys
                .iter()
                .flat_map(|key| self.form.pages[key].edits())
                .map(|(field, value)| (field, value.as_str()))
                .collect();
            let (_, reloaded) = app.session.apply_visual_fields(&doc, &fields, None)?;
            for key in keys {
                self.form.pages.remove(key);
            }
            if reloaded.is_some() {
                app.sync_editor_document(reloaded);
            }
        }
        Ok(())
    }

    pub(crate) fn recovery_forms(&self) -> RecoveredForms {
        RecoveredForms {
            pages: self
                .form
                .dirty_pages()
                .map(|(key, page)| (key.clone(), page.clone()))
                .collect(),
            cash: self.cash_drafts.clone(),
            quest: self.quest.recovery_draft().cloned(),
            drops: self.drops.recovery_draft(),
        }
    }

    pub(crate) fn restore_forms(
        &mut self,
        session: &WorkspaceSession,
        forms: RecoveredForms,
    ) -> Result<(), String> {
        self.form.pages = forms.pages;
        self.cash_drafts = forms.cash;
        self.quest.restore_draft(forms.quest);
        if let Some(drops) = forms.drops {
            self.drops.restore_draft(session, drops)?;
        }
        Ok(())
    }

    pub(crate) fn focus_recovered_form(&mut self) {
        if let Some(path) = self
            .quest
            .dirty_path()
            .or_else(|| self.drops.dirty_path())
            .or_else(|| self.dirty_paths().into_iter().next())
            .map(str::to_owned)
        {
            self.open_path_in_visual(&path);
        }
    }

    pub(crate) fn dirty_paths(&self) -> Vec<&str> {
        let mut paths: Vec<_> = self
            .form
            .dirty_pages()
            .filter_map(|(_, page)| page.owner.as_ref().map(|(path, _)| path.as_str()))
            .collect();
        paths.extend(self.cash_drafts.paths());
        paths.extend(self.drops.dirty_path());
        paths.extend(self.quest.dirty_path());
        paths
    }

    fn apply_structured_drafts(
        &mut self,
        app: &mut AradForgeApp,
        ui: &mut Ui<'_>,
    ) -> Result<(), String> {
        if let Some((doc, edit)) = self.drops.pending_edit()? {
            let (_, reloaded) = app.session.apply_drop_edit(doc, edit)?;
            self.drops.clear_draft(ui);
            if reloaded.is_some() {
                app.sync_editor_document(reloaded);
            }
        }
        if let Some((doc, edit)) = self.quest.pending_edit(&app.session)? {
            let (_, reloaded) = app.session.apply_quest_edit(&doc, &edit)?;
            self.quest.applied(ui);
            if reloaded.is_some() {
                app.sync_editor_document(reloaded);
            }
        }
        loop {
            let next = self.cash_drafts.paths().next().map(str::to_owned);
            let Some(path) = next else { break };
            let doc = load_form_document(&app.session, &path, View::CashShop)?;
            let edit = match self.cash_drafts.pending_edit(&doc, self.index.as_ref()) {
                Ok(edit) => edit,
                Err(error) => {
                    self.open_path_in_visual(&path);
                    return Err(error);
                }
            };
            let (_, reloaded) = app.session.apply_cash_edit(&doc, &edit)?;
            self.cash_drafts.applied(&path, &edit);
            if reloaded.is_some() {
                app.sync_editor_document(reloaded);
            }
        }
        Ok(())
    }

    pub(crate) fn has_drafts(&self) -> bool {
        self.form.dirty_pages().next().is_some()
            || !self.cash_drafts.is_empty()
            || self.drops.dirty_draft().is_some()
            || self.quest.has_draft()
    }

    /// Stable across navigation and index refreshes; never include derived search results.
    pub(crate) fn draft_stamp(&self) -> u64 {
        if !self.has_drafts() {
            return 0;
        }
        let mut stamp = DefaultHasher::new();
        for (key, page) in self.form.dirty_pages() {
            key.hash(&mut stamp);
            page.values.hash(&mut stamp);
            page.cash.hash(&mut stamp);
        }
        self.cash_drafts.hash_inputs(&mut stamp);
        self.drops.dirty_draft().hash(&mut stamp);
        self.quest.hash_draft(&mut stamp);
        stamp.finish().max(1)
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.shop_catalog.cancel();
        self.usages = Default::default();
        self.canvas.cancel_drag();
        self.pending = None;
    }

    pub(crate) fn close_and_trim(&mut self, session: &WorkspaceSession) {
        self.close();
        self.icons.clear();
        self.shelf_art.clear();
        self.shop_icons.clear();
        self.monster_names.clear();
        self.linked_item_cache = None;
        if let Some(src) = session.source.as_ref()
            && let Ok(guard) = src.try_read()
        {
            guard.trim_transient_caches();
        }
        // Reclaim allocator pages asynchronously after dropping the `RwLock<Source>` guard
        // so the UI thread never blocks waiting on background rayon workers.
        crate::core::archive::source::reclaim_allocator_memory_async();
    }

    pub(crate) fn invalidate_icon(&mut self) {
        self.visual = Default::default();
        self.hover_visual = Default::default();
        self.icons.clear();
        self.shelf_art.clear();
        self.shelf_tile = None;
        self.detected_cash_layout = None;
    }

    pub(crate) fn invalidate_source(&mut self) {
        self.usages = Default::default();
        self.invalidate_documents();
        self.shop_catalog.invalidate();
        self.item_catalog.invalidate();
        self.monster_names.clear();
        self.cash_drafts.invalidate_results();
        self.drops.invalidate();
        self.quest.invalidate_source();
        self.browse_query = None;
        self.visual = Default::default();
        self.hover_visual = Default::default();
        self.index = None;
        self.pending = None;
        self.index_failed = false;
        self.shop_icons.clear();
    }

    fn invalidate_documents(&mut self) {
        self.stock_selection = Default::default();
        self.canvas.cancel_drag();
        self.cash_adding = false;
        self.document = None;
        self.inline_skill = None;
        self.linked_item_cache = None;
        self.expanded_package = false;
        self.cash_filter = None;
        self.cash_weapon_jobs = None;
        self.shop_picker = None;
        self.shelf_scroll = None;
        self.shelf_restore = true;
    }

    // Only called for a single in-place edit accepted by the existing index.
    // A catalog rebuild still clears all derived results in invalidate_source.
    fn refresh_documents(&mut self, path: &str) {
        self.usages = Default::default();
        if path == self.location.path {
            self.invalidate_documents();
        } else if path == self.inline_path {
            self.inline_skill = None;
        }
        let item = path.ends_with(".equ") || path.ends_with(".stk");
        if item || path.ends_with(".skl") {
            self.icons.clear();
        }
        if item {
            self.linked_item_cache = None;
            self.shop_catalog.invalidate();
            self.shop_icons.clear();
            self.cash_weapon_jobs = None;
            self.cash_filter = None;
            if let Some(picker) = &mut self.shop_picker {
                picker.previous_query.clear();
                picker.matches.clear();
            }
        }
        if path.ends_with(".mob") {
            self.monster_names.clear();
        }
        if item || path.starts_with("cashshop/") || path.starts_with("etc/") {
            self.cash_drafts.invalidate_results();
        }
        // An unrelated skill or shop edit need not scan the entire item atlas.
        if item || self.current_view() != View::Item {
            self.browse_query = None;
        }
    }

    fn reset_detail(&mut self) {
        self.invalidate_documents();
        self.quest.reset_view();
        self.inline_path.clear();
        self.combat = false;
        self.skill_group = 0;
        self.skill_level = None;
        self.position = false;
        self.field_preview = false;
        self.shop_format_notice = self.location.mode == 0;
    }

    fn open_path(&mut self, path: String) {
        self.forward.clear();
        self.location.path = path;
        self.location.sub = 0;
        self.location.shelf_row = 0;
        self.location.selected = 0;
        self.location.cash_query.clear();
        self.location.cash_page_input.clear();
        self.location.cash_job.clear();
        self.reset_detail();
    }

    fn follow(&mut self, mode: usize, path: String) {
        if self.location.mode == mode && self.location.path == path {
            return;
        }
        if self.back.len() == 128 {
            self.back.remove(0);
        }
        self.back.push(self.location.clone());
        self.location.mode = mode;
        self.location.skill_view = 0;
        self.location.filter.clear();
        self.location.item_category = 0;
        if mode == 3
            && let Some(index) = &self.index
            && let Some(i) = index.item_index_by_path(&path)
            && !self.location.item_filter.prepare().matches(index, i)
        {
            self.location.item_filter.reset();
        }
        if mode == 6 {
            self.location.quest_condition = None;
        }
        self.browse_query = None;
        self.open_path(path);
    }

    fn follow_npc(&mut self, id: i32) {
        if self.location.mode == 5 && self.location.npc_id == Some(id) {
            return;
        }
        if self.back.len() == 128 {
            self.back.remove(0);
        }
        self.back.push(self.location.clone());
        self.location.mode = 5;
        self.location.npc_id = Some(id);
        self.location.filter.clear();
        self.forward.clear();
        self.browse_query = None;
        self.reset_detail();
    }

    pub(crate) fn supports_visual_path(&self, path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        if let Some(index) = &self.index {
            return index.contains_visual_path(&lower);
        }
        lower.ends_with(".qst")
            || lower.ends_with(".shp")
            || lower.ends_with(".skl")
            || lower.ends_with(".equ")
            || lower.ends_with(".stk")
            || lower.ends_with(".npc")
            || lower.ends_with("_sp.co")
            || lower.ends_with("_tp.co")
            || crate::core::game_data::is_cash_shop_path(&lower)
            || lower.contains("worlddrop")
    }

    pub(crate) fn open_path_in_visual(&mut self, path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        if !self.supports_visual_path(&lower) {
            return false;
        }
        if let Some(index) = self.index.take() {
            let applied = self.apply_visual_target(&index, &lower);
            self.index = Some(index);
            if applied {
                self.open = true;
                self.pending_open_path = None;
                return true;
            }
            return false;
        }
        // Index not ready yet: open workbench and pre-select likely mode while remembering old mode.
        self.open = true;
        let guessed_mode = if lower.ends_with(".qst") {
            Some(6)
        } else if crate::core::game_data::is_cash_shop_path(&lower) {
            Some(4)
        } else if lower.ends_with(".shp") {
            Some(0)
        } else if lower.contains("worlddrop") {
            Some(1)
        } else if lower.ends_with(".skl") || lower.ends_with("_sp.co") || lower.ends_with("_tp.co")
        {
            Some(2)
        } else if lower.ends_with(".equ") || lower.ends_with(".stk") {
            Some(3)
        } else if lower.ends_with(".npc") {
            Some(5)
        } else {
            None
        };
        if let Some(mode) = guessed_mode {
            if self.location.mode != mode {
                self.remembered[self.location.mode] = std::mem::take(&mut self.location);
                self.location = std::mem::take(&mut self.remembered[mode]);
                self.location.mode = mode;
            }
            self.location.filter.clear();
            self.location.item_category = 0;
            self.location.item_filter.reset();
            self.location.quest_condition = None;
        }
        self.pending_open_path = Some(lower);
        true
    }

    fn apply_visual_target(&mut self, index: &GameIndex, lower: &str) -> bool {
        let switch_to = |this: &mut Self, mode: usize| {
            if this.location.mode != mode {
                this.remembered[this.location.mode] = std::mem::take(&mut this.location);
                this.location = std::mem::take(&mut this.remembered[mode]);
                this.location.mode = mode;
            }
            this.location.filter.clear();
            this.location.item_category = 0;
            this.location.item_filter.reset();
            this.back.clear();
            this.forward.clear();
            this.browse_query = None;
        };
        if index.quests.iter().any(|e| e.path == lower) {
            switch_to(self, 6);
            self.location.quest_condition = None;
            self.open_path(lower.to_owned());
            return true;
        }
        if index.shops.iter().any(|e| e.path == lower) {
            switch_to(self, 0);
            self.open_path(lower.to_owned());
            return true;
        }
        if index.drops.iter().any(|p| p == lower) {
            switch_to(self, 1);
            self.drops.select_file(index, lower);
            self.reset_detail();
            return true;
        }
        for (job_idx, group) in index.skills.iter().enumerate() {
            if group.skills.iter().any(|e| e.path == lower) {
                switch_to(self, 2);
                self.location.job = job_idx;
                self.location.skill_view = 0;
                self.open_path(lower.to_owned());
                return true;
            }
            if group.trees.iter().any(|t| t == lower) {
                switch_to(self, 2);
                self.location.job = job_idx;
                self.location.skill_view = 1;
                self.open_path(lower.to_owned());
                return true;
            }
        }
        if index.item_index_by_path(lower).is_some() {
            switch_to(self, 3);
            self.open_path(lower.to_owned());
            return true;
        }
        if index.cash_shops.iter().any(|e| e.path == lower) {
            switch_to(self, 4);
            self.open_path(lower.to_owned());
            return true;
        }
        if let Some((&npc_id, _)) = index.npcs.iter().find(|(_, p)| p.as_str() == lower) {
            switch_to(self, 5);
            self.location.npc_id = Some(npc_id);
            self.reset_detail();
            return true;
        }
        false
    }

    pub(crate) fn index_failed(&self) -> bool {
        self.index_failed
    }

    pub(crate) fn ensure_index(
        &mut self,
        session: &WorkspaceSession,
        ui: &mut Ui<'_>,
        can_read: bool,
    ) -> Option<&GameIndex> {
        let revision = HistoryPosition::current(&session.history, session.encoding_revision);
        if revision != self.revision {
            let path = self.revision.changed_path(revision, &session.history);
            let hist_rev = session.history.revision();
            let refreshed = path
                .zip(self.index.as_mut())
                .zip(session.source.as_ref())
                .is_some_and(|((path, index), source)| {
                    if index.drops.iter().any(|drop| drop == path) {
                        self.item_catalog.note_unrelated_revision(hist_rev);
                        return true;
                    }
                    let Ok(guard) = source.try_read() else {
                        return false;
                    };
                    if !index.refresh_entry(&guard, path) {
                        return false;
                    }
                    if path.ends_with(".equ") || path.ends_with(".stk") {
                        self.item_catalog.refresh_item(index, path, hist_rev);
                    } else {
                        self.item_catalog.note_unrelated_revision(hist_rev);
                    }
                    true
                });
            self.revision = revision;
            if refreshed && let Some((index, path)) = self.index.as_ref().zip(path) {
                self.drops.refresh(index, path, hist_rev);
                self.refresh_documents(path);
            } else {
                self.invalidate_source();
            }
        }
        let media_rev = session.media.preview_revision();
        if self.media_revision != Some(media_rev) {
            self.media_revision = Some(media_rev);
            self.invalidate_icon();
            self.shelf_profile = 0;
        }
        self.poll_index(session.history.revision());
        if self.index.is_none()
            && self.pending.is_none()
            && !self.index_failed
            && can_read
            && let Some(source) = session.source_clone()
        {
            let (tx, rx) = mpsc::channel();
            let waker = ui.waker();
            let cancelled = Arc::new(AtomicBool::new(false));
            let worker_cancelled = cancelled.clone();
            let progress = Arc::new(IndexProgress::default());
            let worker_progress = progress.clone();
            match std::thread::Builder::new()
                .name("pvf-index".into())
                .spawn(move || {
                    let index = GameIndex::build_background_with_progress(
                        &source,
                        &worker_cancelled,
                        &worker_progress,
                    );
                    if tx.send(index).is_ok() {
                        waker.wake();
                    }
                }) {
                Ok(_) => {
                    self.pending = Some(PendingIndex {
                        receiver: rx,
                        cancelled,
                        progress,
                        revision: session.history.revision(),
                    });
                }
                Err(_) => self.index_failed = true,
            }
        }
        self.index.as_ref()
    }

    fn render(
        &mut self,
        session: &mut WorkspaceSession,
        row_icons: &mut RowIcons,
        ui: &mut Ui<'_>,
        can_read: bool,
        can_write: bool,
    ) -> Option<Action> {
        self.ensure_index(session, ui, can_read);
        let mut action = None;
        ui.column().fill().min_h(0).p(16).gap(12).children(|ui| {
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                let old_mode = self.location.mode;
                let mut mode = old_mode;
                ui.segmented(&mut mode).children(|g| {
                    g.item(0, "NPC 商店");
                    g.item(1, "世界掉落");
                    g.item(2, "技能");
                    g.item(3, "物品图鉴");
                    g.item(4, "商城");
                    g.item(5, "NPC 图鉴");
                    g.item(6, "任务");
                });
                if mode != old_mode {
                    self.remembered[old_mode] = std::mem::take(&mut self.location);
                    self.location = std::mem::take(&mut self.remembered[mode]);
                    self.location.mode = mode;
                    self.back.clear();
                    self.forward.clear();
                    self.reset_detail();
                }
                ui.spacer();
                if self.has_drafts() {
                    ui.text("草稿已保留")
                        .text_sm()
                        .tooltip("切换页面不会丢失输入。请回到对应表单应用或放弃修改。");
                }
                if session.media.packs().is_none()
                    && ui.button("挂载 NPK 图像").small().ghost().clicked()
                {
                    action = Some(Action::ChooseImagePacks);
                }
            });
            ui.separator();
            if let Some(index) = self.index.take() {
                if let Some(source) = session.source_clone() {
                    let primary = if self.location.mode == 5 {
                        self.npc_browser(ui, session, &index)
                    } else if self.current_view() == View::Drops {
                        self.drops
                            .render(ui, session, row_icons, &source, &index, can_write)
                    } else {
                        self.workbench(ui, session, row_icons, &source, &index, can_write)
                    };
                    action = primary.or_else(|| action.take());
                }
                self.index = Some(index);
            } else if let Some(pending) = &self.pending {
                let (stage, done, total) = pending.progress.snapshot();
                ui.column().gap(6).children(|ui| {
                    if let Some(pct) = done.saturating_mul(100).checked_div(total) {
                        ui.text(format!("{stage} {done} / {total} ({pct}%)"))
                            .muted();
                    } else {
                        ui.text(stage).muted();
                    }
                });
                ui.request_repaint_after(std::time::Duration::from_millis(80));
            } else if self.index_failed() {
                ui.text("读取可视化索引失败。");
                if ui.button("重试").small().clicked() {
                    self.index_failed = false;
                    ui.request_repaint();
                }
            } else {
                ui.text("等待当前封包操作完成，或先应用脚本修改。").muted();
            }
        });
        action
    }

    fn workbench(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        row_icons: &mut RowIcons,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        can_write: bool,
    ) -> Option<Action> {
        let mut action = None;
        ui.row().fill().min_h(0).gap(18).children(|ui| {
            let width = (ui.window_size().0 * 0.20)
                .clamp(190.0 * ui.theme().text_scale.clamp(1.0, 1.4), 284.0);
            ui.column()
                .w(width)
                .h_fill()
                .min_h(0)
                .gap(8)
                .p(12)
                .rounded_md()
                .bg_surface()
                .children(|ui| {
                    self.controls(session, index, ui);
                    self.choose_default(index);
                    self.load_document(source);
                    if let Some(next) = self.browser(ui, session, row_icons, index, can_write) {
                        action = Some(next);
                    }
                });
            self.load_document(source);
            ui.column().fill().min_w(0).min_h(0).gap(10).children(|ui| {
                if self.location.path.is_empty() {
                    ui.text("当前 PVF 未找到此类条目").muted();
                    return;
                }
                ui.row().items_center().gap(8).w_fill().children(|ui| {
                    if !self.back.is_empty()
                        && ui.button("返回上一个条目").small().ghost().clicked()
                        && let Some(previous) = self.back.pop()
                    {
                        self.forward
                            .push(std::mem::replace(&mut self.location, previous));
                        self.reset_detail();
                        self.browse_query = None;
                        return;
                    }
                    if !self.forward.is_empty()
                        && ui
                            .button("前进到下一个条目")
                            .icon(IconName::ArrowRight)
                            .icon_only()
                            .tooltip("前进到下一个条目")
                            .small()
                            .ghost()
                            .clicked()
                        && let Some(next) = self.forward.pop()
                    {
                        self.back.push(std::mem::replace(&mut self.location, next));
                        self.reset_detail();
                        self.browse_query = None;
                        return;
                    }
                    if self.location.mode == 0 {
                        let old = self.location.shop_format;
                        let mut selection = old;
                        ui.select(
                            &mut selection,
                            &[
                                (ShopFormat::Auto, "自动识别"),
                                (ShopFormat::Fixed, "固定格位"),
                                (ShopFormat::Tabbed, "分页 / 分类"),
                            ],
                        )
                        .w(146)
                        .aria_label("商店脚本格式");
                        if selection != old {
                            self.location.shop_format = selection;
                            self.location.sub = 0;
                            self.location.selected = 0;
                            self.location.shelf_row = 0;
                            self.reset_detail();
                            self.load_document(source);
                        }
                    }
                    ui.spacer();
                    if ui
                        .button("打开源脚本")
                        .icon(IconName::FileCode)
                        .small()
                        .ghost()
                        .tooltip(&self.location.path)
                        .clicked()
                    {
                        action = Some(Action::Source(self.location.path.clone()));
                    }
                });
                match self.document.take() {
                    Some(Ok(doc)) => {
                        self.shop_format_notice = false;
                        if doc.path == self.location.path {
                            let key = self.location.path.clone();
                            self.form.show_footer = false;
                            ui.key(key, |ui| {
                                let was_adding = std::mem::take(&mut self.cash_adding);
                                let (_, scroll) = ui
                                    .scroll()
                                    .fill()
                                    .min_h(0)
                                    .gap(12)
                                    .scrollbar_gutter()
                                    .scrollbar(Scrollbar::Scroll)
                                    .children_with_response(|ui| {
                                        if let Some(next) = self.detail(
                                            ui,
                                            session,
                                            row_icons,
                                            source,
                                            index,
                                            &doc,
                                            can_write && doc.editable,
                                        ) {
                                            action = Some(next);
                                        }
                                    });
                                if self.cash_adding
                                    && (!was_adding || ui.is_scrolled_to_end(&scroll))
                                {
                                    ui.scroll_to_end(&scroll);
                                } else if was_adding && !self.cash_adding {
                                    ui.set_scroll_offset(&scroll, 0.0);
                                }
                                if self.form.show_footer
                                    && let Some(edit) =
                                        self.form.actions(ui, can_write && doc.editable)
                                {
                                    action = Some(edit);
                                }
                            });
                            self.document = Some(Ok(doc));
                        }
                    }
                    Some(Err(err)) => {
                        if std::mem::take(&mut self.shop_format_notice) {
                            ui.toast(format!("商店解析失败　{err}"));
                        }
                        if self.location.mode == 0 {
                            ui.heading("商店解析失败");
                        }
                        ui.text(&err);
                        self.document = Some(Err(err));
                    }
                    None => {
                        ui.text("正在读取条目…").muted();
                        ui.request_repaint_after(std::time::Duration::from_millis(50));
                    }
                }
            });
        });
        action
    }

    fn load_document(&mut self, source: &Arc<RwLock<Source>>) {
        if !self.location.path.is_empty()
            && self.document.is_none()
            && let Ok(guard) = source.try_read()
        {
            self.document = Some(Document::load_with_shop_format(
                &guard,
                &self.location.path,
                self.current_view(),
                self.location.shop_format,
            ));
        }
    }

    fn poll_index(&mut self, revision: u64) {
        if let Some(job) = &self.pending {
            if job.revision != revision {
                self.pending = None;
                return;
            }
            match job.receiver.try_recv() {
                Ok(index) => {
                    self.index = index;
                    self.pending = None;
                    if let Some(target) = self.pending_open_path.take()
                        && let Some(built) = self.index.take()
                    {
                        let _ = self.apply_visual_target(&built, &target);
                        self.index = Some(built);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = None;
                    self.index_failed = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn controls(&mut self, session: &WorkspaceSession, index: &GameIndex, ui: &mut Ui<'_>) {
        match self.location.mode {
            2 if !index.skills.is_empty() => {
                self.location.job = self.location.job.min(index.skills.len() - 1);
                let mut job = self.location.job;
                let jobs: Vec<_> = index
                    .skills
                    .iter()
                    .map(|group| job_name(&group.job))
                    .enumerate()
                    .collect();
                ui.select(&mut job, &jobs).w_fill().aria_label("职业");
                if job != self.location.job {
                    self.location.job = job;
                    self.location.skill_slot = 0;
                    self.location.awakening = Awakening::None;
                    self.location.tree_branch.clear();
                    self.location.filter.clear();
                    self.open_path(String::new());
                }
                if index.skills[job].trees.is_empty() {
                    self.location.skill_view = 0;
                    ui.text("导师学习技能").text_sm().muted();
                } else {
                    let old = self.location.skill_view;
                    ui.segmented(&mut self.location.skill_view)
                        .small()
                        .children(|g| {
                            g.item(0, "技能列表");
                            g.item(1, "技能树");
                        });
                    if old != self.location.skill_view {
                        if old == 1
                            && let Some(slot) = self.tree_skill_slot
                        {
                            self.location.skill_slot = slot;
                        }
                        self.location.filter.clear();
                        self.open_path(String::new());
                    }
                }
                let group = &index.skills[job];
                if group.growtype(self.location.skill_slot).is_none()
                    && let Some(first) = group.growtypes.first()
                {
                    self.location.skill_slot = first.slot;
                    self.skill_level = None;
                    self.location.tree_branch.clear();
                }
                if self.location.skill_view == 0 && group.growtypes.len() > 1 {
                    let options: Vec<_> = group
                        .growtypes
                        .iter()
                        .map(|job| {
                            (
                                job.slot,
                                if job.slot == 0 {
                                    "基础职业"
                                } else {
                                    branch_name(&job.name)
                                },
                            )
                        })
                        .collect();
                    let previous = self.location.skill_slot;
                    ui.select(&mut self.location.skill_slot, &options)
                        .w_fill()
                        .aria_label("转职");
                    if previous != self.location.skill_slot {
                        self.skill_level = None;
                        self.location.tree_branch.clear();
                    }
                }
            }
            6 => {
                let old = self.location.item_category;
                let grade_options = quest_grade_options(index, self.location.item_category);
                ui.select(&mut self.location.item_category, &grade_options)
                    .w_fill()
                    .aria_label("任务类型");
                if old != self.location.item_category {
                    self.open_path(String::new());
                }
                let old_cond = self.location.quest_condition;
                ui.select(
                    &mut self.location.quest_condition,
                    &ConditionKind::FILTER_OPTIONS,
                )
                .w_fill()
                .aria_label("完成条件类型");
                if old_cond != self.location.quest_condition {
                    self.browse_query = None;
                    self.open_path(String::new());
                }
            }
            3 => {
                if self.item_catalog.ensure_loaded(session, index) {
                    self.browse_query = None;
                }
                if self
                    .item_catalog
                    .render_controls(ui, index, &mut self.location.item_filter)
                {
                    self.browse_query = None;
                    self.open_path(String::new());
                }
            }
            _ => {}
        }
    }

    fn current_view(&self) -> View {
        match (self.location.mode, self.location.skill_view) {
            (0, _) => View::Shop,
            (1, _) => View::Drops,
            (2, 0) => View::Skill,
            (2, _) => View::Tree,
            (4, _) => View::CashShop,
            (6, _) => View::Quest,
            _ => View::Item,
        }
    }

    fn records<'a>(&self, index: &'a GameIndex) -> &'a [Entry] {
        match self.current_view() {
            View::Shop => &index.shops,
            View::Quest => &index.quests,
            View::CashShop => &index.cash_shops,
            View::Skill => index
                .skills
                .get(self.location.job)
                .map_or(&[], |g| &g.skills),
            View::Item => &index.items,
            View::Drops | View::Tree => &[],
        }
    }

    fn choose_default(&mut self, index: &GameIndex) {
        if !self.location.path.is_empty() {
            return;
        }
        let choice = match self.current_view() {
            View::Shop => index
                .shops
                .iter()
                .find(|entry| {
                    index
                        .shop_info
                        .get(&entry.path)
                        .is_some_and(|shop| shop.goods > 0)
                })
                .or_else(|| index.shops.first())
                .map(|entry| &entry.path),
            View::Drops => index.drops.first(),
            View::Quest => index
                .quests
                .iter()
                .find(|e| {
                    quests::accepts(
                        index,
                        e,
                        self.location.item_category,
                        self.location.quest_condition,
                    )
                })
                .map(|e| &e.path),
            View::Tree => index
                .skills
                .get(self.location.job)
                .and_then(|job| job.trees.first()),
            View::Item => {
                let filter = self.location.item_filter.prepare();
                index
                    .items
                    .iter()
                    .enumerate()
                    .find(|&(i, _)| filter.matches(index, i))
                    .map(|(_, entry)| &entry.path)
            }
            _ => self
                .records(index)
                .iter()
                .find(|entry| self.matches_category(entry))
                .map(|entry| &entry.path),
        };
        if let Some(path) = choice {
            self.open_path(path.clone());
        }
    }

    fn browser(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        row_icons: &mut RowIcons,
        index: &GameIndex,
        can_write: bool,
    ) -> Option<Action> {
        if self.current_view() == View::Tree {
            self.tree_browser(ui, index);
            return None;
        }
        let records = self.records(index);
        let placeholder = match self.current_view() {
            View::Shop => "搜索 NPC 名称、编号或脚本",
            View::CashShop => "搜索商城文件或索引编号",
            View::Skill => "搜索技能名称或 ID",
            View::Quest => "搜索任务名称、编号或脚本",
            _ => "搜索物品名称、ID 或路径",
        };
        let submitted = browser_search(ui, &mut self.location.filter, placeholder);
        let text = self.location.filter.trim();
        let recalc = self.browse_query.as_ref().is_none_or(|last| {
            last.view != self.location.mode
                || last.job != self.location.job
                || last.category != self.location.item_category
                || last.skill_view != self.location.skill_view
                || last.quest_condition != self.location.quest_condition
                || last.item_filter != self.location.item_filter
                || last.item_meta_ready != self.item_catalog.is_ready()
                || last.text != text
        });
        if recalc {
            let query = text.to_lowercase();
            let id = query.parse().ok();
            let view = self.current_view();
            self.hits.clear();
            if view == View::Item {
                let filter = self.location.item_filter.prepare();
                self.hits.extend(
                    index
                        .matching_items(0, &query, id)
                        .filter(|&i| filter.matches(index, i)),
                );
            } else {
                self.hits
                    .extend(records.iter().enumerate().filter_map(|(i, entry)| {
                        ((view != View::Quest
                            || quests::accepts(
                                index,
                                entry,
                                self.location.item_category,
                                self.location.quest_condition,
                            ))
                            && matches_entry(index, view, entry, &query, id))
                        .then_some(i)
                    }));
            }
            self.browse_query = Some(BrowseQuery {
                view: self.location.mode,
                job: self.location.job,
                category: self.location.item_category,
                skill_view: self.location.skill_view,
                quest_condition: self.location.quest_condition,
                item_filter: self.location.item_filter.clone(),
                item_meta_ready: self.item_catalog.is_ready(),
                text: text.to_owned(),
            });
        }
        let mut batch_action = None;
        let view = self.current_view();
        ui.row()
            .w_fill()
            .items_center()
            .justify_between()
            .gap(4)
            .children(|ui| {
                ui.text(format!("{} 个结果", self.hits.len()))
                    .text_sm()
                    .muted();
                if can_write
                    && !self.hits.is_empty()
                    && matches!(view, View::Quest | View::Item | View::Skill | View::Shop)
                    && ui
                        .button("批量编辑")
                        .small()
                        .ghost()
                        .tooltip("将当前筛选结果送入批处理工作台")
                        .clicked()
                {
                    let items: Vec<(String, Option<String>)> = self
                        .hits
                        .iter()
                        .map(|&i| {
                            let entry = &records[i];
                            let name = match view {
                                View::Quest => index
                                    .quest_info
                                    .get(&entry.path)
                                    .map(|q| q.name.clone())
                                    .filter(|s| !s.is_empty()),
                                View::Item => Some(index.item_name(entry).to_owned()),
                                View::Skill => index
                                    .skill_info
                                    .get(&entry.path)
                                    .map(|s| s.name.clone())
                                    .filter(|s| !s.is_empty()),
                                View::Shop => index
                                    .shop_info
                                    .get(&entry.path)
                                    .and_then(|s| s.npc)
                                    .and_then(|id| index.npc_name(id))
                                    .map(ToOwned::to_owned),
                                _ => None,
                            };
                            (entry.path.clone(), name)
                        })
                        .collect();
                    let label = match view {
                        View::Quest => "筛选任务".into(),
                        View::Item => "筛选物品".into(),
                        View::Skill => "筛选技能".into(),
                        View::Shop => "筛选商店".into(),
                        _ => "筛选条目".into(),
                    };
                    batch_action = Some(Action::BatchEntries {
                        label,
                        items,
                        is_quest: view == View::Quest,
                    });
                }
            });
        if self.hits.is_empty() {
            ui.text("没有匹配的条目").text_sm().muted();
            return None;
        }
        let mut picked = submitted.then(|| records[self.hits[0]].path.clone());
        let visible = std::mem::take(&mut self.hits);
        let mode = self.location.mode;
        let item_browser = self.current_view() == View::Item;
        let mut visible_items = Vec::new();
        let list = ui.key(
            (
                mode,
                self.location.job,
                self.location.item_category,
                self.location.quest_condition,
            ),
            |ui| {
                let list = ui.list(visible.len());
                let list = if visible.len() <= SMOOTH_LIST_LIMIT && self.location.filter.is_empty()
                {
                    list.scroll_smooth()
                } else {
                    list
                };
                list.row_height(32)
                    .fill()
                    .scrollbar(Scrollbar::Scroll)
                    .show(|ui, i| {
                        let entry = &records[visible[i]];
                        let (label, icon) = match mode {
                            0 => {
                                let npc =
                                    index.shop_info.get(&entry.path).and_then(|shop| shop.npc);
                                let info = npc.and_then(|id| index.npc_info.get(&id));
                                (
                                    shop_label(index, entry),
                                    info.and_then(|info| info.portraits.last()),
                                )
                            }
                            2 => {
                                let skill = index.skill_info.get(&entry.path);
                                (
                                    entry_label(
                                        entry,
                                        skill.map_or_else(
                                            || short(&entry.path),
                                            |skill| &skill.name,
                                        ),
                                    ),
                                    skill.and_then(|skill| skill.icon.as_ref()),
                                )
                            }
                            4 => (entry_label(entry, short(&entry.path)), None),
                            6 => (quests::label(index, entry), None),
                            _ => (entry_label(entry, index.item_name(entry)), None),
                        };
                        let active = entry.path == self.location.path;
                        let clicked = if item_browser {
                            row_icons.queue_visible(&mut visible_items, &entry.path);
                            let preview = row_icons.get(&entry.path);
                            let bitmap = preview.and_then(|row| row.bitmap.as_ref());
                            let icon = bitmap.map_or_else(|| IconName::File.into(), Into::into);
                            let summary = index.item_summary(visible[i]);
                            let badge = if !entry.listed {
                                Some("停".into())
                            } else {
                                summary.level.map(|lv| format!("Lv.{lv}"))
                            };
                            let rarity = summary.rarity.or_else(|| preview.and_then(|p| p.rarity));
                            let color = rarity
                                .and_then(|r| super::explorer::item_rarity_color(r, self.dark));
                            let mut theme = ui.theme();
                            if let Some(c) = color {
                                theme.foreground = c;
                            }
                            ui.with_theme(theme, |ui| {
                                sidebar_row(ui, &label, &entry.path, Some(icon), badge, active)
                                    .changed()
                            })
                        } else {
                            let bitmap = icon.and_then(|icon| self.bitmap(session, icon));
                            list_button(ui, &label, &entry.path, bitmap.as_ref(), active)
                        };
                        if clicked {
                            picked = Some(entry.path.clone());
                        }
                    })
            },
        );
        row_icons.collect_visible(visible_items);
        if recalc {
            let row = if self.location.filter.trim().is_empty() {
                visible
                    .iter()
                    .position(|&i| records[i].path == self.location.path)
                    .unwrap_or_default()
            } else {
                0
            };
            ui.scroll_to_row(&list, row);
        }
        self.hits = visible;
        if let Some(path) = picked
            && path != self.location.path
        {
            self.open_path(path);
        }
        batch_action
    }

    fn tree_browser(&mut self, ui: &mut Ui<'_>, index: &GameIndex) {
        let Some(group) = index.skills.get(self.location.job) else {
            return;
        };
        if group.trees.len() > 1 {
            ui.row().gap(4).children(|ui| {
                for path in &group.trees {
                    let label = tree_name(path);
                    let active = self.location.path == *path;
                    let mut button = ui.button(label).small().tooltip(path);
                    if !active {
                        button = button.ghost();
                    }
                    if button.clicked() && !active {
                        self.open_path(path.clone());
                    }
                }
            });
        }
        let Some(Ok(doc)) = &self.document else {
            return;
        };
        let Detail::Tree(tree) = &doc.detail else {
            return;
        };
        let mut selected = tree
            .variants
            .iter()
            .position(|branch| {
                !self.location.tree_branch.is_empty() && branch.name == self.location.tree_branch
            })
            .or_else(|| {
                tree.variants
                    .iter()
                    .position(|branch| group.branch_slot(branch) == Some(self.location.skill_slot))
            })
            .unwrap_or_default();
        ui.list(tree.variants.len())
            .row_height(32)
            .fill()
            .show(|ui, i| {
                let branch = &tree.variants[i];
                let name = branch_name(&branch.name);
                if list_button(ui, name, &branch.name, None, selected == i) {
                    selected = i;
                    self.location.tree_branch.clone_from(&branch.name);
                    if let Some(slot) = group.branch_slot(branch) {
                        self.location.skill_slot = slot;
                    }
                    self.skill_level = None;
                }
            });
        if self.location.sub != selected {
            self.location.sub = selected;
            self.location.selected = 0;
            self.position = false;
        }
    }

    fn matches_category(&self, entry: &Entry) -> bool {
        self.location.mode != 3
            || self.location.item_category == 0
            || entry.item_category() == self.location.item_category
    }

    #[allow(clippy::too_many_arguments)]
    fn detail(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        row_icons: &mut RowIcons,
        source: &Arc<RwLock<Source>>,
        index: &GameIndex,
        doc: &Document,
        writable: bool,
    ) -> Option<Action> {
        match &doc.detail {
            Detail::Shop(shop) => self.shop_detail(ui, session, row_icons, index, shop, writable),
            Detail::CashShop(_) => self.cash_shop_detail(ui, session, source, index, doc, writable),
            Detail::Drops(_) => None,
            Detail::Skill(_) => self.skill_detail(ui, session, index, doc, writable),
            Detail::Tree(tree) => self.tree_detail(ui, session, source, index, tree, writable),
            Detail::Item(item) => self.item_detail(ui, session, index, item),
            Detail::Quest(_) => {
                self.quest_detail(ui, session, row_icons, source, index, doc, writable)
            }
        }
    }

    fn bitmap(&mut self, session: &mut WorkspaceSession, icon: &Icon) -> Option<Bitmap> {
        if self.icons.len() >= 512 && !self.icons.contains_key(icon) {
            self.icons.clear();
        }
        self.icons
            .entry(icon.clone())
            .or_insert_with(|| {
                let image = icon.decode(session.media.packs()?)?;
                Bitmap::from_rgba(image.width, image.height, image.rgba)
            })
            .clone()
    }

    fn shop_detail(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        row_icons: &mut RowIcons,
        index: &GameIndex,
        shop: &crate::core::game_data::Shop,
        writable: bool,
    ) -> Option<Action> {
        let npc = shop.npc.and_then(|id| index.npc_info.get(&id));
        let portrait = npc.and_then(|npc| {
            npc.portraits
                .iter()
                .find_map(|icon| self.bitmap(session, icon))
        });
        ui.row().w_fill().items_center().gap(12).children(|ui| {
            if let Some(portrait) = portrait.as_ref() {
                preview_bitmap(ui, portrait, 82.0, "NPC 头像");
            }
            ui.column().min_w(0).w_fill().gap(4).children(|ui| {
                ui.heading(npc.map_or_else(|| short(&self.location.path), |npc| npc.name.as_str()));
                if let Some(id) = shop.npc {
                    ui.text(format!("NPC {id}  ·  {}", short(&self.location.path)))
                        .muted()
                        .text_sm();
                }
                ui.text(match shop.format {
                    _ if shop.daily => "每日活动 · 只读",
                    ShopFormat::Fixed => "固定格位 · [sell item]",
                    ShopFormat::Tabbed => "分页 / 分类",
                    ShopFormat::Auto => unreachable!(),
                })
                .muted()
                .text_sm();
                if let Some(message) = &shop.message {
                    ui.text(message).muted().line_clamp(2).tooltip(message);
                }
            });
        });
        if shop.tabs.is_empty() {
            ui.text("这家商店没有可读取的普通货架。").muted();
            return None;
        }
        self.location.sub = self.location.sub.min(shop.tabs.len() - 1);
        let old = self.location.sub;
        let mut shelves: Vec<(usize, &str)> = Vec::new();
        for (i, tab) in shop.tabs.iter().enumerate() {
            if !shelves.iter().any(|&(j, _)| tab.shares_page(&shop.tabs[j])) {
                shelves.push((i, &tab.name));
            }
        }
        if shelves.len() > 1 {
            let mut shelf = shelves
                .iter()
                .find(|&&(i, _)| shop.tabs[i].shares_page(&shop.tabs[old]))
                .map_or(0, |(i, _)| *i);
            let before = shelf;
            let labels: Vec<_> = shelves
                .iter()
                .enumerate()
                .map(|(page, &(i, name))| {
                    let label = if shelves.iter().filter(|(_, other)| *other == name).count() > 1 {
                        format!("{name}（第 {} 页）", page + 1)
                    } else {
                        name.to_owned()
                    };
                    (i, label)
                })
                .collect();
            if shelves.len() <= 4 {
                ui.row().gap(4).children(|ui| {
                    for (i, name) in &labels {
                        let mut button = ui.button(name).small();
                        if *i != before {
                            button = button.outline();
                        }
                        if button.clicked() {
                            shelf = *i;
                        }
                    }
                });
            } else {
                ui.select(&mut shelf, &labels).w(210).aria_label("货架");
            }
            if shelf != before {
                self.location.sub = shelf;
            }
        }
        let options: Vec<_> = shop
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.shares_page(&shop.tabs[self.location.sub]))
            .map(|(i, tab)| {
                (
                    i,
                    tab.category
                        .map_or_else(|| "普通商品".into(), |id| format!("分类 {id}")),
                )
            })
            .collect();
        if options.len() > 1 {
            ui.select(&mut self.location.sub, &options)
                .w(150)
                .aria_label("商品分类");
        }
        if old != self.location.sub {
            self.location.selected = 0;
            self.location.shelf_row = 0;
            self.shop_picker = None;
            self.stock_selection = Default::default();
            self.shelf_restore = true;
            self.shelf_scroll = None;
        }
        self.shelf(ui, session, row_icons, index, shop, writable)
    }

    fn shop_search(
        &mut self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        tab: &crate::core::game_data::ShopTab,
        writable: bool,
    ) -> Option<Action> {
        let mut picker = self.shop_picker.take().filter(|_| writable)?;
        let mut keep = true;
        let mut choice = None;
        ui.column().w_fill().gap(7).children(|ui| {
            ui.row().items_center().w_fill().children(|ui| {
                ui.heading(if picker.replace {
                    "选择替换物品"
                } else {
                    "选择要添加的物品"
                });
                ui.spacer();
                if ui.button("取消").small().ghost().clicked() {
                    keep = false;
                }
            });
            let submit = ui
                .text_input(&mut picker.query)
                .w_fill()
                .placeholder("搜索物品名称或输入 ID")
                .aria_label("搜索物品名称或输入 ID")
                .autofocus()
                .submitted();
            let query = picker.query.trim().to_lowercase();
            let id = query.parse::<i32>().ok().filter(|id| *id > 0);
            if picker.previous_query != query {
                picker.matches = if let Some(id) = id {
                    index.item_index(id).into_iter().collect()
                } else if query.is_empty() {
                    Vec::new()
                } else {
                    index.matching_listing_items(&query).take(50).collect()
                };
                picker.previous_query = query;
            }
            if submit && let [only] = picker.matches.as_slice() {
                choice = index.items[*only].id;
            }
            if !picker.matches.is_empty() {
                ui.column()
                    .w_fill()
                    .h((picker.matches.len().min(4) * 31) as f32)
                    .children(|ui| {
                        ui.list(picker.matches.len())
                            .row_height(31)
                            .fill()
                            .show(|ui, i| {
                                let entry = &index.items[picker.matches[i]];
                                if list_button(
                                    ui,
                                    &entry_label(entry, index.item_name(entry)),
                                    &entry.path,
                                    None,
                                    false,
                                ) {
                                    choice = entry.id;
                                }
                            });
                    });
            } else if let Some(id) = id {
                ui.text("当前 PVF 未收录此物品 ID，写入后商品可能无法显示。请核对后手动确认。")
                    .text_sm();
                if ui
                    .button(format!("仍然使用物品 ID {id}"))
                    .small()
                    .danger()
                    .clicked()
                {
                    choice = Some(id);
                }
            } else if !picker.previous_query.is_empty() {
                ui.text("没有匹配的物品").muted().text_sm();
            }
        });
        let replace = picker.replace;
        if keep {
            self.shop_picker = Some(picker);
        }
        let id = choice?;
        let slot = if replace {
            self.location.selected
        } else {
            tab.slots.len()
        };
        self.place_stock(tab, slot, id)
    }

    fn shop_slot(
        &mut self,
        ui: &mut Ui<'_>,
        index: &GameIndex,
        tab: &crate::core::game_data::ShopTab,
        writable: bool,
    ) -> Option<Action> {
        let slot = self.location.selected;
        let id = tab.slots.get(slot).map_or(-1, |(id, _)| *id);
        let mut action = None;
        if id > 0 {
            let title = item_label(index, id);
            ui.heading(&title).truncate().tooltip(&title);
        } else {
            ui.heading("空格位");
        }
        ui.flow().w_fill().items_center().gap(6).children(|ui| {
            if writable
                && (slot < tab.slots.len() || tab.can_append())
                && ui
                    .button(if id > 0 {
                        "更换商品"
                    } else {
                        "放入商品"
                    })
                    .small()
                    .clicked()
            {
                self.shop_picker = Some(ShopPicker {
                    replace: true,
                    ..Default::default()
                });
            }
            if let Some(entry) = index.item(id)
                && ui.button("查看详情").small().ghost().clicked()
            {
                action = Some(Action::Item(entry.path.clone()));
            }
            if writable && id > 0 && ui.button("移除商品").small().ghost().clicked() {
                if tab.can_remove() {
                    action = Some(Action::Apply(
                        Vec::new(),
                        Some(ShopSlotChange::Remove {
                            tab: self.location.sub,
                            index: slot,
                        }),
                    ));
                } else {
                    action = Some(Action::Apply(
                        vec![(tab.slots[slot].1.clone(), "-1".into())],
                        None,
                    ));
                }
            }
        });
        action
    }

    fn skill_detail(
        &mut self,
        ui: &mut Ui<'_>,
        session: &mut WorkspaceSession,
        index: &GameIndex,
        doc: &Document,
        writable: bool,
    ) -> Option<Action> {
        let Detail::Skill(skill) = &doc.detail else {
            return None;
        };
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            if let Some(icon) = &skill.icon {
                if let Some(bitmap) = self.bitmap(session, icon) {
                    preview_bitmap(ui, &bitmap, 34.0, "技能图标");
                } else {
                    ui.icon(IconName::Image).tooltip(&icon.path);
                }
            }
            ui.heading(&skill.name);
        });
        if !skill.description.is_empty() {
            ui.text(&skill.description).w_fill();
        }
        let tree = self.current_view() == View::Tree;
        let path = if tree {
            self.inline_path.clone()
        } else {
            self.location.path.clone()
        };
        let mut action = None;
        if let Some(group) = index.skills.get(self.location.job) {
            if !tree {
                self.skill_stage(ui, group, Some(self.location.skill_slot));
                action = self.learning_at_level(ui, index, group.skills.iter(), |entry| {
                    Some(Action::Skill(entry.path.clone()))
                });
            }
            if !tree
                && group.trees.is_empty()
                && let Some(id) = group
                    .skills
                    .iter()
                    .find(|entry| entry.path == path)
                    .and_then(|entry| entry.id)
                && let Some(trainers) = index
                    .trainers
                    .get(&group.job)
                    .and_then(|skills| skills.get(&id))
            {
                ui.row().items_center().gap(4).children(|ui| {
                    ui.text("学习导师").text_sm().muted();
                    for path in trainers.iter().take(6) {
                        let name = index
                            .npcs
                            .iter()
                            .find(|(_, candidate)| *candidate == path)
                            .and_then(|(id, _)| index.npc_info.get(id))
                            .map_or_else(|| short(path), |npc| &npc.name);
                        if ui.button(name).small().ghost().clicked() {
                            action = Some(Action::Source(path.clone()));
                        }
                    }
                });
            }
        }
        let context = self.skill_context();
        let limits = skill.learning.limits(context);
        let rank = self
            .preview_level()
            .and_then(|level| limits.rank_at_level(level));
        let granted = index.skills.get(self.location.job).and_then(|group| {
            let id = group.skills.iter().find(|entry| entry.path == path)?.id?;
            group.granted_rank(context, id)
        });
        self.skill_status(ui, index, granted, &skill.learning, limits, rank);
        if let Some(group) = index.skills.get(self.location.job)
            && let Some(related) =
                Self::learning_details(ui, index, group, &path, &skill.learning, context)
        {
            action = Some(related);
        }
        if skill.groups.is_empty() {
            ui.text("此技能没有可编辑的数值字段").muted();
            return action;
        }
        let basic = [
            "学习等级",
            "SP 消耗",
            "技能等级上限",
            "技能系编号",
            "升级等级间隔",
            "TP 消耗",
            "转职等级上限",
            "觉醒等级上限",
            "前置技能",
        ];
        let mut groups: Vec<_> = skill
            .groups
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| !basic.contains(&name.as_str()))
            .collect();
        let has_basic = skill
            .groups
            .iter()
            .any(|(name, _)| basic.contains(&name.as_str()));
        if has_basic && !groups.is_empty() {
            ui.segmented(&mut self.combat).small().children(|g| {
                g.item(false, "学习条件");
                g.item(true, "战斗与进阶");
            });
        }
        if !self.combat && has_basic {
            let fields = basic
                .into_iter()
                .filter_map(|label| skill.groups.iter().find(|(name, _)| name == label))
                .flat_map(|(_, fields)| fields);
            self.form
                .activate_bound(format!("{path}/learning"), fields, doc, View::Skill);
        } else {
            if groups.is_empty() {
                groups = skill.groups.iter().enumerate().collect();
            }
            self.skill_group = self.skill_group.min(groups.len() - 1);
            let before = self.skill_group;
            if groups.len() > 1 {
                let labels: Vec<_> = groups
                    .iter()
                    .map(|(_, (name, _))| name.as_str())
                    .enumerate()
                    .collect();
                ui.select(&mut self.skill_group, &labels)
                    .w_fill()
                    .aria_label("技能参数");
            }
            if before != self.skill_group {
                self.skill_level = None;
            }
            let (index, (label, fields)) = groups[self.skill_group];
            if groups.len() == 1 {
                ui.heading(label);
            }
            // Other groups can be added or removed on undo. The same column
            // labels (e.g. 参数 1) occur in different game modes.
            let occurrence = skill.groups[..index]
                .iter()
                .filter(|(name, _)| name == label)
                .count();
            let mut row = 0;
            let fields = if let Some(&columns) = skill.level_columns.get(&index) {
                let levels = fields.len() / columns;
                let target = rank
                    .into_iter()
                    .chain(granted)
                    .max()
                    .filter(|&r| r > 0)
                    .map(|r| r as usize - 1)
                    .or_else(|| self.preview_level().is_none().then_some(0));
                let mut options = vec![(
                    None,
                    target.map_or_else(
                        || "按预览等级 · 未选定".into(),
                        |r| format!("按预览等级 · Lv.{}", r + 1),
                    ),
                )];
                options.extend((0..levels).map(|i| (Some(i), format!("技能 Lv.{}", i + 1))));
                ui.select(&mut self.skill_level, &options)
                    .w_fill()
                    .aria_label("逐级参数等级");
                let selected = self.skill_level.or(target);
                if let Some((selected, fields)) = selected
                    .and_then(|row| Some((row, skill.level_row(index, row.checked_add(1)?)?)))
                {
                    row = selected;
                    fields
                } else {
                    ui.text("此预览等级没有参数行。可手动选择一个已有等级进行编辑。")
                        .muted()
                        .text_sm();
                    return action;
                }
            } else {
                fields
            };
            if label.ends_with("逐级参数（原始字段）") {
                ui.text("源表的列数与数据未能对齐，按原始字段显示。")
                    .text_sm()
                    .muted();
            }
            self.form.activate_bound(
                format!("{path}/parameters/{label}/{occurrence}/{row}"),
                fields.iter(),
                doc,
                View::Skill,
            );
        }
        self.form.fields(ui, writable);
        if !tree {
            self.form.show_footer = true;
            return action;
        }
        match self.form.actions(ui, writable) {
            Some(Action::Apply(fields, None)) => Some(Action::ApplySkill(fields)),
            edit => edit.or(action),
        }
    }
}

fn matches_entry(
    index: &GameIndex,
    view: View,
    entry: &Entry,
    filter: &str,
    id: Option<i32>,
) -> bool {
    if filter.is_empty() || entry.path.contains(filter) || (id.is_some() && entry.id == id) {
        return true;
    }
    let name = match view {
        View::Quest => {
            if let Some(q) = index.quest_info.get(&entry.path) {
                if id.is_some() && (q.npc == id || q.complete_npc == id) {
                    return true;
                }
                for npc in [q.npc, q.complete_npc].into_iter().flatten() {
                    if let Some(npc_name) = index.npc_name(npc)
                        && (npc_name.contains(filter)
                            || (npc_name.chars().any(char::is_uppercase)
                                && npc_name.to_lowercase().contains(filter)))
                    {
                        return true;
                    }
                }
                Some(q.name.as_str())
            } else {
                None
            }
        }
        View::Shop => {
            let npc = index.shop_info.get(&entry.path).and_then(|shop| shop.npc);
            if id.is_some() && npc == id {
                return true;
            }
            npc.and_then(|id| index.npc_info.get(&id))
                .map(|npc| npc.name.as_str())
        }
        View::Skill => index
            .skill_info
            .get(&entry.path)
            .map(|skill| skill.name.as_str()),
        _ => None,
    };
    name.is_some_and(|name| {
        name.contains(filter)
            || (name.chars().any(char::is_uppercase) && name.to_lowercase().contains(filter))
    })
}

fn short(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn job_name(job: &str) -> &str {
    let key = job
        .trim()
        .trim_matches(['[', ']', '`'])
        .replace([' ', '_', '-'], "")
        .to_ascii_lowercase();
    match key.as_str() {
        "swordman" => "鬼剑士（男）",
        "atswordman" => "鬼剑士（女）",
        "fighter" => "格斗家（女）",
        "atfighter" | "atfigher" => "格斗家（男）",
        "gunner" => "神枪手（男）",
        "atgunner" => "神枪手（女）",
        "mage" => "魔法师（女）",
        "atmage" => "魔法师（男）",
        "priest" => "圣职者（男）",
        "atpriest" => "圣职者（女）",
        "thief" => "暗夜使者",
        "knight" => "守护者",
        "demonicswordman" | "dsswordman" => "黑暗武士",
        "creator" | "creatormage" => "缔造者",
        "demoniclancer" | "lancer" => "魔枪士",
        "gunblader" | "agent" => "枪剑士",
        "archer" => "弓箭手",
        "auto" => "自动加点",
        "newbieauto" => "新手自动加点",
        "common" | "all" => "通用技能",
        _ => job,
    }
}

fn branch_name(branch: &str) -> &str {
    let raw = branch
        .rsplit(" · ")
        .next()
        .unwrap_or(branch)
        .trim()
        .trim_matches(['[', ']', '`']);
    let key = raw.replace([' ', '_', '-'], "").to_ascii_lowercase();
    match key.as_str() {
        "none" | "common" | "" => "基础技能",
        // 鬼剑士（男）
        "weaponmaster" => "剑魂",
        "soulbringer" | "soulbender" => "鬼泣",
        "berserker" => "狂战士",
        "asura" => "阿修罗",
        "ghostblade" | "swordghost" => "剑影",
        // 鬼剑士（女）
        "swordmaster" => "驭剑士",
        "darktemplar" | "darktempler" => "暗殿骑士",
        "demonslayer" => "契魔者",
        "vagabond" | "vegabond" => "流浪武士",
        "spectre" | "blade" => "刃影",
        // 格斗家
        "nenmaster" => "气功师",
        "striker" => "散打",
        "streetfighter" | "brawler" => "街霸",
        "grappler" => "柔道家",
        // 神枪手
        "ranger" => "漫游枪手",
        "launcher" => "枪炮师",
        "mechanic" => "机械师",
        "spitfire" => "弹药专家",
        "assault" | "blitz" => "合金战士",
        "paramedic" => "协战师",
        // 魔法师（女）
        "elementalist" | "elementalmaster" => "元素师",
        "summoner" => "召唤师",
        "battlemage" => "战斗法师",
        "witch" => "魔道学者",
        "enchantress" => "小魔女",
        // 魔法师（男）
        "elementalbomber" => "元素爆破师",
        "glacialmaster" => "冰结师",
        "bloodmage" => "血法师",
        "swiftmaster" => "逐风者",
        "dimensionwalker" => "次元行者",
        // 圣职者
        "crusader" => "圣骑士",
        "monk" | "infighter" => "蓝拳圣使",
        "exorcist" => "驱魔师",
        "avenger" => "复仇者",
        "inquisitor" => "异端审判者",
        "shaman" | "miko" => "巫女",
        "mistress" | "temptress" => "诱魔者",
        // 暗夜使者
        "rogue" => "刺客",
        "necromancer" => "死灵术士",
        "kunoichi" | "ninja" => "忍者",
        "shadowdancer" => "影舞者",
        // 守护者
        "elvenknight" => "精灵骑士",
        "chaos" => "混沌魔灵",
        "lightbringer" | "paladin" => "帕拉丁",
        "dragonknight" => "龙骑士",
        // 魔枪士
        "vanguard" => "征战者",
        "skirmisher" | "duelist" => "决战者",
        "dragoon" | "dragonianlancer" => "狩猎者",
        "impaler" | "darklancer" => "暗枪士",
        // 枪剑士
        "hitman" => "暗刃",
        "secretagent" | "agent" => "特工",
        "troubleshooter" => "战线佣兵",
        "specialist" => "源能专家",
        // 弓箭手
        "muse" => "缪斯",
        "traveler" => "旅人",
        "hunter" => "猎人",
        "vigilante" => "妖护使",
        "chimera" => "奇美拉",
        // 外传
        "darkknight" => "黑暗武士",
        "creator" => "缔造者",
        _ => raw,
    }
}

fn tree_name(path: &str) -> &str {
    if path.ends_with("_sp.co") {
        "普通技能"
    } else if path.ends_with("_tp.co") {
        "特性技能"
    } else {
        short(path)
    }
}

fn shop_label(index: &GameIndex, entry: &Entry) -> String {
    let npc = index
        .shop_info
        .get(&entry.path)
        .and_then(|shop| shop.npc)
        .and_then(|id| index.npc_info.get(&id));
    npc.map_or_else(
        || entry_label(entry, short(&entry.path)),
        |npc| format!("{}  ·  {}", npc.name, short(&entry.path)),
    )
}

fn entry_label(entry: &Entry, title: &str) -> String {
    entry
        .id
        .map_or_else(|| title.into(), |id| format!("{title}  ·  {id}"))
}

fn item_label(index: &GameIndex, id: i32) -> String {
    index.item(id).map_or_else(
        || format!("物品 #{id}"),
        |entry| entry_label(entry, index.item_name(entry)),
    )
}

fn browser_search(ui: &mut Ui<'_>, filter: &mut String, label: &str) -> bool {
    let hint = if ui.available_width() < 200. * ui.theme().text_scale {
        "名称 / 编号 / 路径"
    } else {
        label
    };
    ui.text_input(filter)
        .w_fill()
        .aria_label(label)
        .placeholder(hint)
        .submitted()
}

fn list_button(
    ui: &mut Ui<'_>,
    label: &str,
    hint: &str,
    bitmap: Option<&Bitmap>,
    active: bool,
) -> bool {
    sidebar_row(ui, label, hint, bitmap.map(Into::into), None, active).changed()
}

fn sidebar_row(
    ui: &mut Ui<'_>,
    label: &str,
    hint: &str,
    icon: Option<cpui::IconSource>,
    badge: Option<String>,
    mut active: bool,
) -> cpui::Response {
    // Sidebar items paint `muted` at full opacity for selection and half for
    // hover. Scope the color to the row so other controls keep their theme.
    let mut theme = ui.theme();
    theme.muted = theme
        .surface
        .mix(theme.accent, super::SELECTED_ROW_ACCENT_MIX);
    ui.with_theme(theme, |ui| {
        let button = ui.sidebar_item(&mut active, true, label);
        let mut button = if hint.contains(label) {
            button.tooltip(hint)
        } else {
            button.tooltip(format_args!("{label}\n{hint}"))
        };
        if let Some(icon) = icon {
            button = button.icon(icon);
        }
        if let Some(badge) = badge {
            button = button.badge(badge);
        }
        button.response()
    })
}

fn preview_bitmap(ui: &mut Ui<'_>, bitmap: &Bitmap, edge: f32, alt: &str) {
    let (width, height) = bitmap.size();
    let scale = edge / width.max(height).max(1) as f32;
    ui.image(bitmap)
        .size(width as f32 * scale, height as f32 * scale)
        .alt(alt);
}

fn weight_share(weight: i64, base: i64) -> String {
    if weight == 0 || base == 0 {
        "0%".into()
    } else {
        let percent = 100.0 * weight as f64 / base as f64;
        if percent < 0.0001 {
            "<0.0001%".into()
        } else {
            format!("{percent:.4}%")
        }
    }
}

impl FormPage {
    fn changed(&self) -> bool {
        self.edits().next().is_some()
            || self
                .cash
                .as_ref()
                .is_some_and(|cash| cash.changes().next().is_some())
    }

    fn edits(&self) -> impl Iterator<Item = (&NumberField, &String)> {
        self.fields
            .iter()
            .zip(&self.values)
            .filter(|(field, value)| field.value != value.trim())
    }
}

impl Form {
    fn activate_bound<'a>(
        &mut self,
        key: String,
        fields: impl Iterator<Item = &'a NumberField> + Clone,
        doc: &Document,
        view: View,
    ) {
        self.activate(key, fields);
        let page = self.pages.get_mut(&self.key).unwrap();
        page.owner = Some((doc.path.clone(), view));
        if !page.conflict {
            page.base = Some(doc.draft_base());
        }
    }

    fn dirty_pages(&self) -> impl Iterator<Item = (&String, &FormPage)> {
        self.pages.iter().filter(|(_, page)| page.changed())
    }

    fn discard_current(&mut self) {
        self.pages.remove(&self.key);
    }

    fn activate<'a>(&mut self, key: String, fields: impl Iterator<Item = &'a NumberField> + Clone) {
        if self.key != key {
            // Keep only dirty pages plus the currently visible clean page.
            if self
                .pages
                .get(&self.key)
                .is_some_and(|page| !page.changed())
            {
                self.discard_current();
            }
            self.key = key;
        }
        if let Some(page) = self.pages.get_mut(&self.key) {
            if page.fields.iter().eq(fields.clone()) {
                page.conflict = false;
                return;
            }
            if page.changed() {
                // A rule or another group may have shifted the byte spans. Bind to
                // the freshly parsed fields only if their meaning is unchanged.
                page.conflict = page.fields.len() != fields.clone().count()
                    || !page
                        .fields
                        .iter()
                        .zip(fields.clone())
                        .all(|(before, after)| before.same_input(after));
                if !page.conflict {
                    page.fields = fields.cloned().collect();
                }
                return;
            }
        }
        self.pages.insert(
            self.key.clone(),
            FormPage {
                fields: fields.clone().cloned().collect(),
                values: fields.map(|field| field.value.clone()).collect(),
                cash: None,
                conflict: false,
                owner: None,
                base: None,
            },
        );
    }

    fn fields(&mut self, ui: &mut Ui<'_>, writable: bool) {
        let page = self.pages.get_mut(&self.key).unwrap();
        ui.key(&self.key, |ui| {
            ui.column().w_fill().max_w(380).gap(8).children(|ui| {
                if page.conflict {
                    ui.text("源字段已变更，原草稿仅供核对。请复制需要的内容后放弃修改。");
                }
                for (field, value) in page.fields.iter().zip(&mut page.values) {
                    ui.row().items_center().w_fill().gap(12).children(|ui| {
                        ui.text(&field.label).w_fill();
                        if writable && !page.conflict {
                            ui.text_input(value).w(95).aria_label(&field.label);
                        } else {
                            ui.text(value).mono().w(95);
                        }
                    });
                }
            });
        });
    }

    fn actions(&mut self, ui: &mut Ui<'_>, writable: bool) -> Option<Action> {
        let page = self.pages.get(&self.key)?;
        let dirty = page.changed();
        if !dirty && (!writable || (page.fields.is_empty() && page.cash.is_none())) {
            return None;
        }
        if dirty && let Some(cash) = &page.cash {
            cash.preview(ui, page);
        }
        let mut discard = false;
        let edit = ui.flow().w_fill().gap(8).items_center().children(|ui| {
            let apply = ui
                .button("应用修改")
                .small()
                .primary()
                .disabled(!dirty || !writable || page.conflict)
                .clicked();
            discard = ui
                .button("放弃修改")
                .small()
                .outline()
                .disabled(!dirty)
                .clicked();
            if dirty {
                ui.text("仅处理当前表单").text_sm().muted();
            }
            apply.then(|| {
                let fields = page
                    .edits()
                    .map(|(field, value)| (field.clone(), value.clone()))
                    .collect();
                match &page.cash {
                    Some(cash) => Action::ApplyCash(fields, cash.clone()),
                    None => Action::Apply(fields, None),
                }
            })
        });
        if discard {
            self.discard_current();
            ui.request_repaint();
        }
        edit
    }
}

fn form<'a>(
    ui: &mut Ui<'_>,
    state: &mut Form,
    key: String,
    fields: impl Iterator<Item = &'a NumberField> + Clone,
    writable: bool,
    doc: &Document,
) -> Option<Action> {
    state.activate_bound(key, fields, doc, View::Quest);
    state.fields(ui, writable);
    state.actions(ui, writable)
}

fn item_link(ui: &mut Ui<'_>, index: &GameIndex, id: i32) -> Option<Action> {
    if let Some(entry) = index.item(id) {
        let label = entry_label(entry, index.item_name(entry));
        if ui
            .button(&label)
            .w_fill()
            .small()
            .ghost()
            .tooltip(format_args!("{label} · {}", entry.path))
            .clicked()
        {
            return Some(Action::Item(entry.path.clone()));
        }
    } else {
        ui.text(format_args!("物品 #{id}"))
            .w_fill()
            .text_sm()
            .muted()
            .truncate();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        archive::{classic::ClassicPack, crypto::CLASSIC_XOR_KEY},
        text::TextEncoding,
    };
    use crate::service::HistoryKind;

    #[test]
    fn saving_two_skill_pages_preserves_both_edits_after_an_offset_shift() {
        let path = "skill/job/test.skl";
        let original = b"[required level]\n5\n[cool time]\n20\n";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"form".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(path, original)],
        ));
        let mut app = AradForgeApp::with_prefs(crate::service::UserPrefs::default());
        app.load_source_sync(source);
        let doc = load_form_document(&app.session, path, View::Skill).unwrap();
        let Detail::Skill(skill) = &doc.detail else {
            unreachable!()
        };
        let mut state = GameDataUi::default();
        for ((key, fields), value) in skill.groups.iter().zip(["17", "300"]) {
            state
                .form
                .activate_bound(key.clone(), fields.iter(), &doc, View::Skill);
            state.form.pages.get_mut(key).unwrap().values[0] = value.into();
        }
        assert_eq!(state.form.dirty_pages().count(), 2);
        let mut stale = GameDataUi::default();
        stale.form.pages = state.form.pages.clone();
        state.apply_numeric_drafts(&mut app).unwrap();
        assert!(!state.has_drafts());
        assert_eq!(app.session.history.cursor, 1);
        assert!(stale.apply_numeric_drafts(&mut app).is_err());
        assert_eq!(stale.form.dirty_pages().count(), 2);
        let rebound = load_form_document(&app.session, path, View::Skill).unwrap();
        assert_eq!(
            rebound.original(),
            b"[required level]\n17\n[cool time]\n300\n"
        );
        app.session.checkout_history(0).unwrap();
        assert_eq!(
            load_form_document(&app.session, path, View::Skill)
                .unwrap()
                .original(),
            original
        );
    }

    #[test]
    fn recovery_roundtrips_dirty_numeric_form_with_its_owner() {
        let path = "skill/job/test.skl";
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"form".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[(path, b"[required level]\n5\n")],
        ));
        let mut session = WorkspaceSession::new_ephemeral();
        session.install_recovery_source(source);
        let doc = load_form_document(&session, path, View::Skill).unwrap();
        let Detail::Skill(skill) = &doc.detail else {
            unreachable!()
        };
        let mut before = GameDataUi::default();
        let key = format!("{path}/learning");
        before
            .form
            .activate_bound(key.clone(), skill.groups[0].1.iter(), &doc, View::Skill);
        before.form.pages.get_mut(&key).unwrap().values[0] = "12".into();

        let data = serde_json::to_vec(&before.recovery_forms()).unwrap();
        let mut after = GameDataUi::default();
        after
            .restore_forms(&session, serde_json::from_slice(&data).unwrap())
            .unwrap();
        assert_eq!(after.dirty_paths(), [path]);
        assert_eq!(after.draft_stamp(), before.draft_stamp());
        after.focus_recovered_form();
        assert_eq!(after.pending_open_path.as_deref(), Some(path));
        let page = &after.form.pages[&key];
        let fields = page.edits().map(|(field, value)| (field, value.as_str()));
        let doc = load_form_document(&session, path, View::Skill).unwrap();
        session
            .apply_visual_fields(&doc, &fields.collect::<Vec<_>>(), None)
            .unwrap();
        assert_eq!(session.history.cursor, 1);
    }

    #[test]
    fn draft_stamp_tracks_inputs_and_owners_not_navigation_or_byte_offsets() {
        let path = "skill/job/test.skl";
        let fields = |script: &[u8]| {
            let source = Source::Classic(ClassicPack::from_memory_files(
                b"form".to_vec(),
                1,
                CLASSIC_XOR_KEY,
                TextEncoding::UTF8,
                &[(path, script)],
            ));
            let Detail::Skill(skill) = Document::load(&source, path, View::Skill).unwrap().detail
            else {
                unreachable!()
            };
            skill.groups.into_iter().next().unwrap().1
        };
        let old = fields(b"[required level]\n5\n");
        let shifted = fields(b"\n\n[required level]\n5\n");
        let changed = fields(b"[required level]\n7\n");
        let mut state = GameDataUi::default();
        let key = format!("{path}/learning");
        state.form.activate(key.clone(), old.iter());
        assert_eq!(state.draft_stamp(), 0);
        state.form.pages.get_mut(&key).unwrap().values[0] = "8".into();
        let first = state.draft_stamp();
        assert_ne!(first, 0);
        state.follow(3, "equipment/test.equ".into());
        state.invalidate_source();
        state.form.activate(key.clone(), shifted.iter());
        assert_eq!(state.draft_stamp(), first);
        assert_eq!(state.form.pages[&key].fields, shifted);
        assert!(!state.form.pages[&key].conflict);
        state.form.activate(key.clone(), changed.iter());
        assert!(state.form.pages[&key].conflict);
        state.form.pages.get_mut(&key).unwrap().values[0] = "9".into();
        assert_ne!(state.draft_stamp(), first);
        state.form.discard_current();
        let other = "skill/job/other.skl/learning";
        state.form.activate(other.into(), old.iter());
        state.form.pages.get_mut(other).unwrap().values[0] = "8".into();
        assert_ne!(state.draft_stamp(), first);
        state.form.discard_current();
        assert!(!state.has_drafts());
        assert_eq!(state.draft_stamp(), 0);
    }

    #[test]
    fn failed_index_is_distinct_from_pending_and_resets_on_invalidation() {
        let (sender, receiver) = mpsc::channel();
        let mut state = GameDataUi {
            pending: Some(PendingIndex {
                receiver,
                cancelled: Arc::new(AtomicBool::new(false)),
                progress: Arc::new(IndexProgress::default()),
                revision: 1,
            }),
            ..GameDataUi::default()
        };
        state.poll_index(1);
        assert!(!state.index_failed());
        drop(sender);
        state.poll_index(1);
        assert!(state.index_failed());
        state.invalidate_source();
        assert!(!state.index_failed());
    }

    #[test]
    fn pending_index_is_discarded_after_edit_and_undo_return_to_same_position() {
        let mut history = EditHistory::default();
        let before = HistoryPosition::current(&history, 0);
        let (sender, receiver) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut state = GameDataUi {
            pending: Some(PendingIndex {
                receiver,
                cancelled: cancelled.clone(),
                progress: Arc::new(IndexProgress::default()),
                revision: history.revision(),
            }),
            ..GameDataUi::default()
        };
        sender.send(Some(GameIndex::default())).ok().unwrap();

        history.push(
            "file".into(),
            HistoryKind::TextEdit,
            String::new(),
            0,
            vec![1],
            vec![2],
        );
        history.checkout(0).unwrap();
        assert!(HistoryPosition::current(&history, 0) == before);
        state.poll_index(history.revision());

        assert!(state.index.is_none());
        assert!(state.pending.is_none());
        assert!(cancelled.load(Ordering::Relaxed));
    }

    #[test]
    fn normalizes_job_and_branch_names_across_110_keys() {
        assert_eq!(job_name("[at swordman]"), "鬼剑士（女）");
        assert_eq!(job_name("Demonic_Lancer"), "魔枪士");
        assert_eq!(job_name("[GunBlader]"), "枪剑士");
        assert_eq!(branch_name("darktempler"), "暗殿骑士");
        assert_eq!(branch_name("vegabond"), "流浪武士");
        assert_eq!(branch_name("elementalmaster"), "元素师");
        assert_eq!(branch_name("temptress"), "诱魔者");
        assert_eq!(branch_name("dragonianlancer"), "狩猎者");
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Explorer file-management dialogs (create, clone, copy directory, rename/move with `.lst` sync,
//! delete with `.lst` cleanup), in-session tree clipboard, and cached `.lst` ID lookup.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use cpui::{IconName, Style, Ui};

use crate::core::archive::classic::tables::is_backup_lst_path;
use crate::core::archive::lst::{LstChangeKind, LstCodeHit, LstRegistrationHint};
use crate::core::catalog::normalize_rel_path;
use crate::service::WorkspaceSession;
use crate::service::session::{
    CopyDirPreview, DeletePreview, RenamePreview, RenameSourceCache, TreeOpOutcome,
    validate_archive_entry_path,
};
use crate::ui::shell::{AradForgeApp, TreeReveal};
use crate::ui::widgets::card_style;

pub(crate) const MODAL: &str = "tree-file-op";
const MAX_LST_CACHE: usize = 512;

/// In-session clipboard entry for copying or cutting a file or directory inside the opened archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ExplorerClipboard {
    pub path: String,
    pub is_dir: bool,
    pub cut: bool,
}

impl ExplorerClipboard {
    pub(crate) fn basename(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }
}

/// Action deferred from an explorer/search context menu until after the virtual list finishes.
#[derive(Clone, Debug)]
pub(crate) enum TreeContextAction {
    CopyLstId(i32, String),
    CopyLstAllIds(Vec<i32>, String),
    CreateFile { dir: String },
    CloneFile { path: String },
    RenameOrMove { path: String, is_dir: bool },
    Delete { path: String, is_dir: bool },
    CopyItem { path: String, is_dir: bool },
    CutItem { path: String, is_dir: bool },
    PasteInto { target_dir: String },
}

/// Bounded per-revision cache for right-click `.lst` ID lookups so menu rendering never stalls.
#[derive(Default)]
pub(crate) struct LstCodeCache {
    source_ptr: usize,
    revision: u64,
    entries: HashMap<String, Option<LstCodeHit>>,
}

impl LstCodeCache {
    pub(crate) fn clear(&mut self) {
        self.source_ptr = 0;
        self.revision = 0;
        self.entries.clear();
    }

    fn sync_epoch(&mut self, source_ptr: usize, revision: u64) {
        if self.source_ptr != source_ptr || self.revision != revision {
            self.source_ptr = source_ptr;
            self.revision = revision;
            self.entries.clear();
        }
    }

    /// Looks up a file's `.lst` numeric ID without borrowing the whole `AradForgeApp`.
    pub(crate) fn lookup(&mut self, session: &WorkspaceSession, path: &str) -> Option<LstCodeHit> {
        let src_arc = session.source_clone()?;
        if session.source_kind_label == "NPK封包" {
            return None;
        }
        let ptr = Arc::as_ptr(&src_arc) as usize;
        let rev = session.history.revision();
        self.sync_epoch(ptr, rev);
        if let Some(hit) = self.entries.get(path) {
            return hit.clone();
        }
        let Ok(guard) = src_arc.try_read() else {
            return None;
        };
        let hit = guard.lookup_lst_code(path);
        if self.entries.len() >= MAX_LST_CACHE {
            self.entries.clear();
        }
        self.entries.insert(path.to_owned(), hit.clone());
        hit
    }
}

/// Active explorer file-management modal state.
pub(crate) enum TreeOpDialog {
    CreateOrClone {
        clone_from: Option<String>,
        path_input: String,
        last_checked: String,
        validation_error: Option<String>,
        lst_hint: Option<LstRegistrationHint>,
        register_lst: bool,
        lst_code_input: String,
        clear_clipboard_on_ok: bool,
    },
    CopyDir {
        from_dir: String,
        file_count: usize,
        dest_input: String,
        last_checked: String,
        preview: Option<CopyDirPreview>,
        clear_clipboard_on_ok: bool,
    },
    RenameOrMove {
        is_dir: bool,
        old_path: String,
        new_input: String,
        last_checked: String,
        source_cache: Option<RenameSourceCache>,
        preview: Option<RenamePreview>,
        checked_lsts: HashSet<String>,
        remove_out_of_scope: bool,
        clear_clipboard_on_ok: bool,
    },
    Delete {
        is_dir: bool,
        target_path: String,
        preview: DeletePreview,
        checked_lsts: HashSet<String>,
    },
}

fn suggest_copy_path(
    exists: impl Fn(&str) -> bool,
    target_dir: &str,
    src_basename: &str,
    is_dir: bool,
) -> String {
    let join = |name: &str| {
        if target_dir.is_empty() {
            name.to_owned()
        } else {
            format!("{target_dir}/{name}")
        }
    };
    let direct = join(src_basename);
    if !exists(&direct) {
        return direct;
    }
    let (stem, ext) = if !is_dir
        && let Some((s, e)) = src_basename.rsplit_once('.')
        && !s.is_empty()
    {
        (s, Some(e))
    } else {
        (src_basename, None)
    };
    for n in 1..=999 {
        let suffix = if n == 1 {
            "_copy".to_owned()
        } else {
            format!("_copy{n}")
        };
        let name = match ext {
            Some(e) => format!("{stem}{suffix}.{e}"),
            None => format!("{stem}{suffix}"),
        };
        let cand = join(&name);
        if !exists(&cand) {
            return cand;
        }
    }
    join(&format!("{stem}_copy"))
}

fn default_checked_lsts(lst_files: &[crate::core::archive::lst::LstSyncFile]) -> HashSet<String> {
    let primary: HashSet<String> = lst_files
        .iter()
        .filter(|f| f.editable && !f.is_regional_or_backup)
        .map(|f| f.lst_path.clone())
        .collect();
    if !primary.is_empty() {
        return primary;
    }
    lst_files
        .iter()
        .filter(|f| f.editable && !is_backup_lst_path(&f.lst_path))
        .map(|f| f.lst_path.clone())
        .collect()
}

impl AradForgeApp {
    pub(crate) fn all_dirty_paths(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .document_groups
            .draft_paths()
            .chain(self.game_data.dirty_paths())
            .map(str::to_owned)
            .collect();
        if self.editor.is_dirty()
            && let Some(sel) = &self.session.selected_path
            && !out.iter().any(|p| p == sel)
        {
            out.push(sel.clone());
        }
        out
    }

    pub(crate) fn handle_tree_context_action(
        &mut self,
        ui: &mut Ui<'_>,
        action: TreeContextAction,
    ) {
        match action {
            TreeContextAction::CopyLstId(code, lst_path) => {
                ui.copy_text(code.to_string());
                ui.toast(format!("已复制 lst ID：{code}（{lst_path}）"));
            }
            TreeContextAction::CopyLstAllIds(codes, lst_path) => {
                let joined = codes
                    .iter()
                    .map(i32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                ui.copy_text(&joined);
                ui.toast(format!("已复制全部 lst ID：{joined}（{lst_path}）"));
            }
            TreeContextAction::CreateFile { dir } => {
                self.open_create_file_dialog(ui, dir);
            }
            TreeContextAction::CloneFile { path } => {
                self.open_clone_file_dialog(ui, path, None, false);
            }
            TreeContextAction::RenameOrMove { path, is_dir } => {
                self.open_rename_dialog(ui, is_dir, path, None, false);
            }
            TreeContextAction::Delete { path, is_dir } => {
                self.open_delete_dialog(ui, is_dir, path);
            }
            TreeContextAction::CopyItem { path, is_dir } => {
                let short = path.rsplit('/').next().unwrap_or(&path).to_owned();
                self.dialogs.tree_clipboard = Some(ExplorerClipboard {
                    path,
                    is_dir,
                    cut: false,
                });
                ui.toast(format!(
                    "已复制{}：{short}（右键目标目录可粘贴）",
                    if is_dir { "目录" } else { "条目" }
                ));
            }
            TreeContextAction::CutItem { path, is_dir } => {
                let short = path.rsplit('/').next().unwrap_or(&path).to_owned();
                self.dialogs.tree_clipboard = Some(ExplorerClipboard {
                    path,
                    is_dir,
                    cut: true,
                });
                ui.toast(format!(
                    "已剪切{}：{short}（右键目标目录可粘贴移动）",
                    if is_dir { "目录" } else { "条目" }
                ));
            }
            TreeContextAction::PasteInto { target_dir } => {
                self.trigger_paste_into_dir(ui, &target_dir);
            }
        }
    }

    fn ensure_tree_edit_ready(&self, ui: &mut Ui<'_>) -> bool {
        if self.jobs.is_saving() || self.jobs.is_opening() {
            ui.toast("封包正在打开或另存，请完成后再执行文件操作");
            return false;
        }
        if !self.session.source_can_edit_tree {
            ui.toast("当前封包格式不支持新建、重命名或删除条目");
            return false;
        }
        true
    }

    pub(crate) fn open_create_file_dialog(&mut self, ui: &mut Ui<'_>, dir: String) {
        if !self.ensure_tree_edit_ready(ui) {
            return;
        }
        let initial = if dir.is_empty() {
            String::new()
        } else {
            format!("{}/", dir.trim_matches('/'))
        };
        self.dialogs.tree_op = Some(TreeOpDialog::CreateOrClone {
            clone_from: None,
            path_input: initial,
            last_checked: String::from("\0"),
            validation_error: None,
            lst_hint: None,
            register_lst: false,
            lst_code_input: String::new(),
            clear_clipboard_on_ok: false,
        });
        ui.open_dialog(MODAL);
    }

    fn open_clone_file_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        from_path: String,
        target_override: Option<String>,
        clear_clipboard_on_ok: bool,
    ) {
        if !self.ensure_tree_edit_ready(ui) {
            return;
        }
        let default_target = target_override.unwrap_or_else(|| {
            let (dir, name) = from_path.rsplit_once('/').unwrap_or(("", &from_path));
            suggest_copy_path(|p| self.session.is_existing_entry(p), dir, name, false)
        });
        self.dialogs.tree_op = Some(TreeOpDialog::CreateOrClone {
            clone_from: Some(from_path),
            path_input: default_target,
            last_checked: String::from("\0"),
            validation_error: None,
            lst_hint: None,
            register_lst: false,
            lst_code_input: String::new(),
            clear_clipboard_on_ok,
        });
        ui.open_dialog(MODAL);
    }

    pub(crate) fn open_rename_dialog(
        &mut self,
        ui: &mut Ui<'_>,
        is_dir: bool,
        old_path: String,
        target_override: Option<String>,
        clear_clipboard_on_ok: bool,
    ) {
        if !self.ensure_tree_edit_ready(ui) {
            return;
        }
        let new_input = target_override.unwrap_or_else(|| old_path.clone());
        let source_cache = self
            .session
            .prepare_rename_source_cache(is_dir, &old_path)
            .ok();
        self.dialogs.tree_op = Some(TreeOpDialog::RenameOrMove {
            is_dir,
            old_path,
            new_input,
            last_checked: String::from("\0"),
            source_cache,
            preview: None,
            checked_lsts: HashSet::new(),
            remove_out_of_scope: true,
            clear_clipboard_on_ok,
        });
        ui.open_dialog(MODAL);
    }

    fn open_delete_dialog(&mut self, ui: &mut Ui<'_>, is_dir: bool, target_path: String) {
        if !self.ensure_tree_edit_ready(ui) {
            return;
        }
        match self.session.preview_delete(is_dir, &target_path) {
            Ok(preview) => {
                let checked_lsts = default_checked_lsts(&preview.lst_files);
                self.dialogs.tree_op = Some(TreeOpDialog::Delete {
                    is_dir,
                    target_path,
                    preview,
                    checked_lsts,
                });
                ui.open_dialog(MODAL);
            }
            Err(err) => {
                ui.toast(err);
            }
        }
    }

    fn trigger_paste_into_dir(&mut self, ui: &mut Ui<'_>, target_dir: &str) {
        if !self.ensure_tree_edit_ready(ui) {
            return;
        }
        let Some(clip) = self.dialogs.tree_clipboard.clone() else {
            ui.toast("剪贴板为空");
            return;
        };
        let target_dir = target_dir.trim_matches('/');
        let base = clip.basename();
        if clip.is_dir {
            let exists_dir = self
                .session
                .tree
                .as_ref()
                .is_some_and(|t| t.has_dir(&clip.path));
            if !exists_dir {
                self.dialogs.tree_clipboard = None;
                ui.toast("剪贴板中的源目录已不存在");
                return;
            }
            if clip.cut {
                let dest = if target_dir.is_empty() {
                    base.to_owned()
                } else {
                    format!("{target_dir}/{base}")
                };
                if dest == clip.path {
                    ui.toast("目标目录与原目录相同");
                    return;
                }
                self.open_rename_dialog(ui, true, clip.path, Some(dest), true);
            } else {
                let file_count = self
                    .session
                    .tree
                    .as_ref()
                    .and_then(|t| t.recursive_file_count(&clip.path))
                    .unwrap_or(0);
                let dest = suggest_copy_path(
                    |p| self.session.tree.as_ref().is_some_and(|t| t.has_dir(p)),
                    target_dir,
                    base,
                    true,
                );
                self.dialogs.tree_op = Some(TreeOpDialog::CopyDir {
                    from_dir: clip.path,
                    file_count,
                    dest_input: dest,
                    last_checked: String::from("\0"),
                    preview: None,
                    clear_clipboard_on_ok: false,
                });
                ui.open_dialog(MODAL);
            }
        } else {
            if !self.session.is_existing_entry(&clip.path) {
                self.dialogs.tree_clipboard = None;
                ui.toast("剪贴板中的源文件已不存在");
                return;
            }
            if clip.cut {
                let dest = if target_dir.is_empty() {
                    base.to_owned()
                } else {
                    format!("{target_dir}/{base}")
                };
                if dest == clip.path {
                    ui.toast("目标目录与原目录相同");
                    return;
                }
                self.open_rename_dialog(ui, false, clip.path, Some(dest), true);
            } else {
                let dest = suggest_copy_path(
                    |p| self.session.is_existing_entry(p),
                    target_dir,
                    base,
                    false,
                );
                self.open_clone_file_dialog(ui, clip.path, Some(dest), false);
            }
        }
    }

    fn apply_tree_op_outcome(&mut self, ui: &mut Ui<'_>, outcome: TreeOpOutcome) {
        if !outcome.renamed_pairs.is_empty() {
            self.document_groups.rename_paths(&outcome.renamed_pairs);
            if let Some(last) = &self.last_loaded_path
                && let Some((_, next)) = outcome.renamed_pairs.iter().find(|(old, _)| old == last)
            {
                self.last_loaded_path = Some(next.clone());
            }
            if let Some(clip) = &mut self.dialogs.tree_clipboard {
                if !clip.is_dir {
                    if let Some((_, next)) = outcome
                        .renamed_pairs
                        .iter()
                        .find(|(old, _)| old == &clip.path)
                    {
                        clip.path = next.clone();
                    }
                } else if !self
                    .session
                    .tree
                    .as_ref()
                    .is_some_and(|t| t.has_dir(&clip.path))
                {
                    self.dialogs.tree_clipboard = None;
                }
            }
        }
        for rm in &outcome.deleted_paths {
            self.document_groups.discard_draft(rm);
        }
        if !outcome.deleted_paths.is_empty()
            && let Some(clip) = &self.dialogs.tree_clipboard
        {
            let gone = if clip.is_dir {
                !self
                    .session
                    .tree
                    .as_ref()
                    .is_some_and(|t| t.has_dir(&clip.path))
            } else {
                outcome.deleted_paths.iter().any(|p| p == &clip.path)
            };
            if gone {
                self.dialogs.tree_clipboard = None;
            }
        }
        if let Some(open_path) = outcome.open_path {
            self.navigate_to(&open_path, 0);
            self.session.reveal_tree_file(&open_path);
            self.located_tree_dir = None;
            self.tree_reveal = TreeReveal::Requested;
        } else if outcome.reloaded.is_some()
            || !outcome.renamed_pairs.is_empty()
            || !outcome.deleted_paths.is_empty()
        {
            self.sync_editor_document(outcome.reloaded);
            self.prune_document_groups();
            if let Some(reveal) = outcome.reveal_path {
                self.session.reveal_tree_file(&reveal);
                if self.session.selected_path.as_deref() == Some(reveal.as_str()) {
                    self.located_tree_dir = None;
                    self.tree_reveal = TreeReveal::Requested;
                }
            }
        }
        self.tag_filter_cache = None;
        self.dialogs.lst_code_cache.clear();
        self.lst_audit.clear();
        ui.toast(outcome.toast);
        ui.request_repaint();
    }

    pub(crate) fn render_tree_op_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(mut dialog) = self.dialogs.tree_op.take() else {
            return;
        };

        // Refresh live previews whenever the user's path input changes.
        match &mut dialog {
            TreeOpDialog::CreateOrClone {
                path_input,
                last_checked,
                validation_error,
                lst_hint,
                lst_code_input,
                ..
            } => {
                if *path_input != *last_checked {
                    last_checked.clone_from(path_input);
                    let prev_lst = lst_hint.as_ref().map(|h| h.lst_path.clone());
                    let check = self.session.source_clone().and_then(|src| {
                        let guard = src.read().ok()?;
                        let res = validate_archive_entry_path(path_input, &guard, false).and_then(
                            |norm| {
                                if guard.entry_size(&norm).is_some() {
                                    Err(format!("文件 `{norm}` 已存在"))
                                } else {
                                    Ok(norm)
                                }
                            },
                        );
                        Some(res)
                    });
                    match check {
                        Some(Ok(norm)) => {
                            *validation_error = None;
                            let next_hint = self.session.suggest_lst_registration(&norm);
                            let lst_changed = next_hint.as_ref().map(|h| h.lst_path.as_str())
                                != prev_lst.as_deref();
                            if let Some(ref h) = next_hint
                                && (lst_changed || lst_code_input.trim().is_empty())
                            {
                                *lst_code_input = h.suggested_code.to_string();
                            }
                            *lst_hint = next_hint;
                        }
                        Some(Err(err)) => {
                            *validation_error = Some(err);
                            *lst_hint = None;
                        }
                        None => {
                            *validation_error = Some("当前未打开封包".into());
                            *lst_hint = None;
                        }
                    }
                }
            }
            TreeOpDialog::RenameOrMove {
                is_dir,
                old_path,
                new_input,
                last_checked,
                source_cache,
                preview,
                checked_lsts,
                ..
            } => {
                if *new_input != *last_checked {
                    last_checked.clone_from(new_input);
                    let had_prev = preview.is_some();
                    let next_res = match source_cache.as_ref() {
                        Some(cache) => self.session.preview_rename_with_cache(cache, new_input),
                        None => self
                            .session
                            .preview_rename_or_move(*is_dir, old_path, new_input),
                    };
                    match next_res {
                        Ok(next) => {
                            if !had_prev {
                                *checked_lsts = default_checked_lsts(&next.lst_files);
                            } else {
                                // Retain user's toggle choices for already-seen `.lst` files,
                                // and auto-check newly discovered primary editable `.lst` files.
                                let valid: HashSet<&str> = next
                                    .lst_files
                                    .iter()
                                    .filter(|f| f.editable)
                                    .map(|f| f.lst_path.as_str())
                                    .collect();
                                checked_lsts.retain(|p| valid.contains(p.as_str()));
                                if let Some(prev) = preview.as_ref() {
                                    let prev_set: HashSet<&str> = prev
                                        .lst_files
                                        .iter()
                                        .map(|f| f.lst_path.as_str())
                                        .collect();
                                    let defaults = default_checked_lsts(&next.lst_files);
                                    for f in &next.lst_files {
                                        if defaults.contains(&f.lst_path)
                                            && !prev_set.contains(f.lst_path.as_str())
                                        {
                                            checked_lsts.insert(f.lst_path.clone());
                                        }
                                    }
                                }
                            }
                            *preview = Some(next);
                        }
                        Err(err) => {
                            *preview = Some(RenamePreview {
                                is_dir: *is_dir,
                                old_path: old_path.clone(),
                                new_path: normalize_rel_path(new_input),
                                file_count: 0,
                                is_top_level_dir: *is_dir && !old_path.contains('/'),
                                lst_files: Vec::new(),
                                conflict_error: Some(err),
                            });
                        }
                    }
                }
            }
            TreeOpDialog::CopyDir {
                from_dir,
                dest_input,
                last_checked,
                preview,
                ..
            } => {
                if *dest_input != *last_checked {
                    last_checked.clone_from(dest_input);
                    *preview = Some(self.session.preview_copy_dir(from_dir, dest_input));
                }
            }
            TreeOpDialog::Delete { .. } => {}
        }

        let title = match &dialog {
            TreeOpDialog::CreateOrClone {
                clone_from: None, ..
            } => "新建封包文件",
            TreeOpDialog::CreateOrClone {
                clone_from: Some(_),
                ..
            } => "克隆为新文件",
            TreeOpDialog::CopyDir { .. } => "复制目录",
            TreeOpDialog::RenameOrMove { is_dir: true, .. } => "重命名 / 移动目录",
            TreeOpDialog::RenameOrMove { is_dir: false, .. } => "重命名 / 移动文件",
            TreeOpDialog::Delete { is_dir: true, .. } => "要删除这个目录吗？",
            TreeOpDialog::Delete { is_dir: false, .. } => "要删除这个文件吗？",
        };

        let mut do_confirm = false;
        let mut do_close = false;
        let t = ui.theme();

        ui.dialog(MODAL).title(title).children(|ui| {
            ui.column().w_fill().gap(12).children(|ui| match &mut dialog {
                TreeOpDialog::CreateOrClone {
                    clone_from,
                    path_input,
                    validation_error,
                    lst_hint,
                    register_lst,
                    lst_code_input,
                    ..
                } => {
                    if let Some(src) = clone_from {
                        ui.column().w_fill().gap(2).children(|ui| {
                            ui.text("源文件").text_sm().muted();
                            ui.text(src.as_str()).mono().text_sm().selectable().w_fill();
                        });
                    }
                    do_confirm = ui
                        .field("封包内路径")
                        .description("支持直接输入新子目录，如 stackable/custom/item.stk")
                        .when_some(validation_error.as_deref(), |field, error| field.error(error))
                        .children(|ui| {
                            let path = ui
                                .text_input(path_input)
                                .placeholder("例如：stackable/my_item.stk")
                                .w_fill()
                                .response();
                            ui.focus_on_open(&path);
                            path.submitted()
                        });
                    if let Some(hint) = lst_hint {
                        ui.container(card_style(&t, false)).children(|ui| {
                            ui.checkbox(
                                register_lst,
                                format!("同时登记到 {}", hint.lst_path),
                            );
                            if *register_lst {
                                ui.row().w_fill().items_center().gap(8).children(|ui| {
                                    ui.text("lst ID").text_sm().muted();
                                    ui.text_input(lst_code_input).w(120).placeholder("数值 ID");
                                    ui.text(format!("→ `{}`", hint.rel_path))
                                        .text_sm()
                                        .mono()
                                        .muted()
                                        .truncate()
                                        .w_fill();
                                });
                            } else {
                                ui.text(format!(
                                    "推荐空闲 ID：{}（相对路径 `{}`）",
                                    hint.suggested_code, hint.rel_path
                                ))
                                .text_sm()
                                .muted()
                                .w_fill();
                            }
                        });
                    }
                    let can_submit = validation_error.is_none()
                        && (!*register_lst
                            || lst_code_input
                                .trim()
                                .parse::<i32>()
                                .is_ok_and(|n| n >= 0));
                    ui.row()
                        .w_fill()
                        .justify_end()
                        .items_center()
                        .gap(8)
                        .children(|ui| {
                            if ui.button("取消").outline().clicked() {
                                do_close = true;
                            }
                            if ui
                                .button(if clone_from.is_some() {
                                    "克隆并打开"
                                } else {
                                    "创建并打开"
                                })
                                .primary()
                                .disabled(!can_submit)
                                .clicked()
                            {
                                do_confirm = true;
                            }
                        });
                }

                TreeOpDialog::CopyDir {
                    from_dir,
                    file_count,
                    dest_input,
                    preview,
                    ..
                } => {
                    let count = preview.as_ref().map_or(*file_count, |p| p.file_count);
                    ui.text(format!("将复制 `{from_dir}` 下的 {count} 个文件"))
                        .text_sm()
                        .muted()
                        .w_fill();
                    let conflict = preview.as_ref().and_then(|p| p.conflict_error.as_deref());
                    do_confirm = ui
                        .field("目标目录路径")
                        .when_some(conflict, |field, error| field.error(error))
                        .children(|ui| {
                            let path = ui
                                .text_input(dest_input)
                                .placeholder("输入新目录路径…")
                                .w_fill()
                                .response();
                            ui.focus_on_open(&path);
                            path.submitted()
                        });
                    let can_submit = !dest_input.trim().is_empty() && conflict.is_none();
                    ui.row()
                        .w_fill()
                        .justify_end()
                        .items_center()
                        .gap(8)
                        .children(|ui| {
                            if ui.button("取消").outline().clicked() {
                                do_close = true;
                            }
                            if ui
                                .button("复制目录")
                                .primary()
                                .disabled(!can_submit)
                                .clicked()
                            {
                                do_confirm = true;
                            }
                        });
                }

                TreeOpDialog::RenameOrMove {
                    is_dir,
                    old_path,
                    new_input,
                    preview,
                    checked_lsts,
                    remove_out_of_scope,
                    ..
                } => {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("原路径").text_sm().muted();
                        ui.text(old_path.as_str()).mono().text_sm().selectable().w_fill();
                    });
                    let conflict = preview.as_ref().and_then(|p| p.conflict_error.as_deref());
                    do_confirm = ui
                        .field(if *is_dir {
                            "新目录路径"
                        } else {
                            "新文件路径"
                        })
                        .description(if *is_dir {
                            "修改目录名或移动到其他路径"
                        } else {
                            "改名或修改上级目录以移动"
                        })
                        .when_some(conflict, |field, error| field.error(error))
                        .children(|ui| {
                            let path = ui.text_input(new_input).w_fill().response();
                            ui.focus_on_open(&path);
                            path.submitted()
                        });

                    if let Some(prev) = preview.as_ref() {
                        if prev.is_top_level_dir {
                            ui.container(
                                Style::column()
                                    .w_fill()
                                    .p(8)
                                    .gap(2)
                                    .rounded(t.radius_sm)
                                    .border(1, t.warning)
                                    .bg(t.surface),
                            )
                            .children(|ui| {
                                ui.text(format!(
                                    "⚠ 正在重命名顶层目录（共 {} 个文件）。客户端可能硬编码了顶层目录名，请谨慎操作。",
                                    prev.file_count
                                ))
                                .text_sm()
                                .text_color(t.warning)
                                .w_fill();
                            });
                        } else if *is_dir && prev.file_count > 0 {
                            ui.text(format!("将同步移动目录内共 {} 个文件", prev.file_count))
                                .text_sm()
                                .muted();
                        }

                        if conflict.is_none() && !prev.lst_files.is_empty() {
                            let has_out_of_scope = prev.lst_files.iter().any(|f| {
                                f.changes
                                    .iter()
                                    .any(|c| matches!(c, LstChangeKind::OutOfScope { .. }))
                            });
                            ui.container(card_style(&t, false)).children(|ui| {
                                ui.text("发现关联的 .lst 索引（可勾选同步更新）")
                                    .font_medium()
                                    .text_sm();
                                for file in &prev.lst_files {
                                    let mut checked = checked_lsts.contains(&file.lst_path);
                                    let tag = if file.is_regional_or_backup {
                                        " [区域/备份]"
                                    } else {
                                        ""
                                    };
                                    let label = format!(
                                        "{}{tag}（{} 处）",
                                        file.lst_path,
                                        file.changes.len()
                                    );
                                    if file.editable {
                                        ui.checkbox(&mut checked, label);
                                        if checked {
                                            checked_lsts.insert(file.lst_path.clone());
                                        } else {
                                            checked_lsts.remove(&file.lst_path);
                                        }
                                    } else {
                                        ui.text(format!(
                                            "• {label} — {}",
                                            file.edit_note.as_deref().unwrap_or("不可自动修改")
                                        ))
                                        .text_sm()
                                        .text_color(t.warning)
                                        .w_fill();
                                    }
                                    for change in file.changes.iter().take(3) {
                                        let line = match change {
                                            LstChangeKind::Rename {
                                                code,
                                                old_rel,
                                                new_rel,
                                                ..
                                            } => format!("  ID {code}: `{old_rel}` → `{new_rel}`"),
                                            LstChangeKind::OutOfScope {
                                                code,
                                                old_rel,
                                                ..
                                            } => format!(
                                                "  ⚠ ID {code}: `{old_rel}` 已移出此 .lst 所在目录"
                                            ),
                                            LstChangeKind::Remove { code, old_rel, .. } => {
                                                format!("  ID {code}: 移除 `{old_rel}`")
                                            }
                                        };
                                        ui.text(line)
                                            .text_sm()
                                            .mono()
                                            .muted()
                                            .truncate()
                                            .w_fill();
                                    }
                                    if file.changes.len() > 3 {
                                        ui.text(format!(
                                            "  … 其余 {} 处变更",
                                            file.changes.len() - 3
                                        ))
                                        .text_sm()
                                        .muted();
                                    }
                                }
                                if has_out_of_scope {
                                    ui.checkbox(
                                        remove_out_of_scope,
                                        "从原 .lst 中移除已移出目录范围的旧登记项",
                                    );
                                }
                                ui.text("提示：仅同步勾选的 .lst 索引；其他脚本内部的硬编码路径不会自动替换，整笔操作支持一键撤销。")
                                    .text_sm()
                                    .muted()
                                    .w_fill();
                            });
                        } else if conflict.is_none() {
                            ui.text("未在 .lst 索引中发现指向此路径的登记项。")
                                .text_sm()
                                .muted();
                        }
                    }

                    let can_submit = conflict.is_none() && preview.as_ref().is_some_and(|p| p.file_count > 0);
                    ui.row()
                        .w_fill()
                        .justify_end()
                        .items_center()
                        .gap(8)
                        .children(|ui| {
                            if ui.button("取消").outline().clicked() {
                                do_close = true;
                            }
                            if ui
                                .button("确认重命名")
                                .primary()
                                .disabled(!can_submit)
                                .clicked()
                            {
                                do_confirm = true;
                            }
                        });
                }

                TreeOpDialog::Delete {
                    is_dir,
                    target_path,
                    preview,
                    checked_lsts,
                } => {
                    ui.text(target_path.as_str()).w_fill();
                    if *is_dir {
                        ui.text(format!("目录里有 {} 个文件。", preview.file_count))
                            .w_fill();
                    }
                    ui.text("可以在「历史」里撤销删除。")
                        .text_sm()
                        .muted()
                        .w_fill();

                    if let Some(err) = &preview.blocked_error {
                        ui.text(err.as_str())
                            .text_sm()
                            .text_color(t.danger)
                            .w_fill();
                    } else if !preview.lst_files.is_empty() {
                        ui.container(card_style(&t, false)).children(|ui| {
                            ui.text("勾选要一起删除的 .lst 引用")
                                .font_medium()
                                .text_sm();
                            for file in &preview.lst_files {
                                let mut checked = checked_lsts.contains(&file.lst_path);
                                let label = format!(
                                    "{}（{} 处）",
                                    file.lst_path,
                                    file.changes.len()
                                );
                                if file.editable {
                                    ui.checkbox(&mut checked, label);
                                    if checked {
                                        checked_lsts.insert(file.lst_path.clone());
                                    } else {
                                        checked_lsts.remove(&file.lst_path);
                                    }
                                } else {
                                    ui.text(format!(
                                        "• {label} — {}",
                                        file.edit_note.as_deref().unwrap_or("不可自动修改")
                                    ))
                                    .text_sm()
                                    .text_color(t.warning)
                                    .w_fill();
                                }
                                for change in file.changes.iter().take(3) {
                                    if let LstChangeKind::Remove { code, old_rel, .. } = change {
                                        ui.text(format!("  ID {code}: `{old_rel}`"))
                                            .text_sm()
                                            .mono()
                                            .muted()
                                            .truncate()
                                            .w_fill();
                                    }
                                }
                            }
                        });
                    }

                    let can_submit =
                        preview.blocked_error.is_none() && preview.file_count > 0;
                    ui.row()
                        .w_fill()
                        .justify_end()
                        .items_center()
                        .gap(8)
                        .children(|ui| {
                            if ui.button("取消").outline().clicked() {
                                do_close = true;
                            }
                            if ui
                                .button("确认删除")
                                .icon(IconName::Trash)
                                .danger()
                                .disabled(!can_submit)
                                .clicked()
                            {
                                do_confirm = true;
                            }
                        });
                }
            });
        });

        if do_confirm {
            let dirty = self.all_dirty_paths();
            let result = match &dialog {
                TreeOpDialog::CreateOrClone {
                    clone_from,
                    path_input,
                    lst_hint,
                    register_lst,
                    lst_code_input,
                    clear_clipboard_on_ok,
                    ..
                } => {
                    let lst_reg = if *register_lst && let Some(h) = lst_hint {
                        match lst_code_input.trim().parse::<i32>() {
                            Ok(id) => Some((h.lst_path.as_str(), id)),
                            Err(_) => {
                                ui.toast("请输入有效的非负整数 lst ID");
                                self.dialogs.tree_op = Some(dialog);
                                return;
                            }
                        }
                    } else {
                        None
                    };
                    let res = match clone_from {
                        Some(from) => self
                            .session
                            .clone_tree_file(from, path_input, lst_reg, &dirty),
                        None => self
                            .session
                            .create_tree_file(path_input, None, lst_reg, &dirty),
                    };
                    if res.is_ok() && *clear_clipboard_on_ok {
                        self.dialogs.tree_clipboard = None;
                    }
                    res
                }
                TreeOpDialog::CopyDir {
                    from_dir,
                    dest_input,
                    clear_clipboard_on_ok,
                    ..
                } => {
                    let res = self.session.copy_tree_dir(from_dir, dest_input, &dirty);
                    if res.is_ok() && *clear_clipboard_on_ok {
                        self.dialogs.tree_clipboard = None;
                    }
                    res
                }
                TreeOpDialog::RenameOrMove {
                    is_dir,
                    old_path,
                    new_input,
                    checked_lsts,
                    remove_out_of_scope,
                    clear_clipboard_on_ok,
                    ..
                } => {
                    let sync: Vec<String> = checked_lsts.iter().cloned().collect();
                    let res = self.session.rename_or_move(
                        *is_dir,
                        old_path,
                        new_input,
                        &sync,
                        *remove_out_of_scope,
                        &dirty,
                    );
                    if res.is_ok() && *clear_clipboard_on_ok {
                        self.dialogs.tree_clipboard = None;
                    }
                    res
                }
                TreeOpDialog::Delete {
                    is_dir,
                    target_path,
                    checked_lsts,
                    ..
                } => {
                    let clean: Vec<String> = checked_lsts.iter().cloned().collect();
                    let res =
                        self.session
                            .delete_tree_entries(*is_dir, target_path, &clean, &dirty);
                    if res.is_ok()
                        && self
                            .dialogs
                            .tree_clipboard
                            .as_ref()
                            .is_some_and(|c| c.path == *target_path)
                    {
                        self.dialogs.tree_clipboard = None;
                    }
                    res
                }
            };
            match result {
                Ok(outcome) => {
                    ui.close_dialog(MODAL);
                    self.apply_tree_op_outcome(ui, outcome);
                }
                Err(err) => {
                    ui.toast(err);
                    self.dialogs.tree_op = Some(dialog);
                }
            }
        } else if do_close {
            ui.close_dialog(MODAL);
        } else if ui.is_dialog_open(MODAL) {
            self.dialogs.tree_op = Some(dialog);
        }
    }
}

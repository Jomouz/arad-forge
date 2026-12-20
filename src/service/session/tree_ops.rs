// SPDX-License-Identifier: GPL-3.0-only
//! Explorer tree mutations (create, clone, copy directory, rename/move with `.lst` sync,
//! delete with `.lst` cleanup) executed atomically with lossless single-step undo transactions.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::core::archive::Source;
use crate::core::archive::classic::pack::PayloadState;
use crate::core::archive::classic::tables::{StringDelta, is_lst_file_path};
use crate::core::archive::lst::{
    CachedLstRefFile, LstCodeHit, LstRegistrationHint, LstSyncFile, find_lst_references,
    prepare_lst_append, prepare_lst_patches, project_lst_sync_files, scan_lst_source_refs,
    suggest_lst_registration,
};
use crate::core::archive::render::is_text_like_ext;
use crate::core::archive::row_edit::NewEntrySpec;
use crate::core::catalog::dict::is_plain_script_ext;
use crate::core::catalog::normalize_rel_path;
use crate::core::text::encoding::encode_filename_lossless;

use super::super::history::{
    HistoryActor, HistoryKind, NewHistoryStep, RemovedRecord, StepMutation, WidePoolDelta,
};
use super::annotations::invalidate_file_names;
use super::nkpi_tree::{nkpi_affects_linked_names, nkpi_tree_mut};
use super::{LoadedDocument, WorkspaceHost, WorkspaceSession};

/// Result returned to the UI shell after a tree mutation commits.
pub struct TreeOpOutcome {
    pub toast: String,
    pub open_path: Option<String>,
    pub reveal_path: Option<String>,
    pub reloaded: Option<LoadedDocument>,
    pub renamed_pairs: Vec<(String, String)>,
    pub deleted_paths: Vec<String>,
}

/// Preview metadata computed before renaming or moving a file or directory.
#[derive(Clone, Debug)]
pub struct RenamePreview {
    pub is_dir: bool,
    pub old_path: String,
    pub new_path: String,
    pub file_count: usize,
    pub is_top_level_dir: bool,
    pub lst_files: Vec<LstSyncFile>,
    pub conflict_error: Option<String>,
}

/// Preview metadata computed before deleting a file or directory.
#[derive(Clone, Debug)]
pub struct DeletePreview {
    pub is_dir: bool,
    pub target_path: String,
    pub file_count: usize,
    pub lst_files: Vec<LstSyncFile>,
    pub blocked_error: Option<String>,
}

/// Preview metadata computed before copying a directory.
#[derive(Clone, Debug)]
pub struct CopyDirPreview {
    pub from_dir: String,
    pub to_dir: String,
    pub file_count: usize,
    pub conflict_error: Option<String>,
}

/// Source-side `.lst` reference snapshot cached once when opening the Rename/Move dialog,
/// allowing O(matched_entries) live preview updates per keystroke without re-parsing `.lst` files.
#[derive(Clone, Debug)]
pub struct RenameSourceCache {
    pub is_dir: bool,
    pub old_path: String,
    pub is_top_level_dir: bool,
    pub source_files: Vec<String>,
    pub(crate) lst_refs: Vec<CachedLstRefFile>,
    pub source_error: Option<String>,
}

/// Validates and normalizes an archive-internal file or directory path.
pub fn validate_archive_entry_path(
    raw: &str,
    source: &Source,
    is_dir: bool,
) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(if is_dir {
            "目录路径不能为空".into()
        } else {
            "文件路径不能为空".into()
        });
    }
    let replaced = trimmed.replace('\\', "/");
    if replaced.starts_with('/') || replaced.ends_with('/') {
        let stripped = replaced.trim_matches('/');
        if stripped.is_empty() {
            return Err("路径不能为空".into());
        }
    }
    let norm = normalize_rel_path(trimmed);
    if norm.is_empty() {
        return Err("路径不能为空".into());
    }
    for segment in norm.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("路径包含无效段：`{raw}`"));
        }
        if segment.trim() != segment {
            return Err(format!("路径段首尾不能有空白：`{segment}`"));
        }
        if segment.contains([':', '*', '?', '"', '<', '>', '|', '\0'])
            || segment.chars().any(char::is_control)
        {
            return Err(format!("路径包含非法字符：`{segment}`"));
        }
    }
    if !is_dir && norm == "stringtable.bin" && matches!(source, Source::Classic(_)) {
        return Err("stringtable.bin 由脚本编译器维护，不能直接创建或覆盖".into());
    }
    match source {
        Source::Classic(_) => {
            encode_filename_lossless(&norm)?;
        }
        Source::Legacy(pack) if pack.supports_tree_ops() => {
            pack.validate_new_path(&norm)?;
        }
        _ => {}
    }
    Ok(norm)
}

fn default_new_file_content(source: &Source, path: &str) -> (Vec<u8>, Option<u32>) {
    if let Source::Classic(pack) = source
        && pack.get_file_index("stringtable.bin").is_some()
        && !is_text_like_ext(path)
    {
        // Classic binary `#PVF_File` header: immediately opens as an editable compiled script.
        return (vec![0xB0, 0xD0], None);
    }
    if matches!(source, Source::Nkpi(_) | Source::Protected(_)) {
        if !is_text_like_ext(path) || is_plain_script_ext(path) {
            let bytes = if source.scripts_use_magic() {
                vec![0xB0, 0xD0]
            } else {
                Vec::new()
            };
            return (bytes, Some(1));
        }
        return (vec![0xFF, 0xFE, b'\r', 0, b'\n', 0], Some(3));
    }
    (b"\r\n".to_vec(), None)
}

/// Returns minimal valid initial bytes for a newly created archive entry so it opens editable.
pub fn default_new_file_bytes(source: &Source, path: &str) -> Vec<u8> {
    default_new_file_content(source, path).0
}

fn collect_dir_files(source: &Source, dir_norm: &str) -> Vec<String> {
    let prefix = format!("{dir_norm}/");
    let mut paths: Vec<String> = source.matching_paths(|p| p.starts_with(&prefix));
    paths.sort_unstable();
    paths.dedup();
    paths
}

fn check_dirty_conflicts(affected: &[&str], dirty_paths: &[String]) -> Result<(), String> {
    if dirty_paths.is_empty() {
        return Ok(());
    }
    let dirty: HashSet<&str> = dirty_paths.iter().map(String::as_str).collect();
    let hits: Vec<&str> = affected
        .iter()
        .copied()
        .filter(|p| dirty.contains(p))
        .take(3)
        .collect();
    if !hits.is_empty() {
        return Err(format!(
            "存在未应用的编辑器草稿（{}），请先按 Ctrl+S 应用或放弃后再操作",
            hits.join("、")
        ));
    }
    Ok(())
}

impl WorkspaceSession {
    /// Looks up the `.lst` numeric ID for `path_lower` across all archive formats.
    pub fn lookup_lst_code(&self, path_lower: &str) -> Option<LstCodeHit> {
        self.with_source(|g| g.lookup_lst_code(path_lower))
            .flatten()
    }

    /// Suggests the default `.lst` file, relative path, and next unused numeric ID for `new_path`.
    pub fn suggest_lst_registration(&self, new_path: &str) -> Option<LstRegistrationHint> {
        self.with_source(|g| suggest_lst_registration(g, new_path))
            .flatten()
    }

    /// Creates a brand-new file in any tree-editable archive format, optionally registering it
    /// in a `.lst` index within the same undoable transaction.
    pub fn create_tree_file(
        &mut self,
        raw_path: &str,
        initial_bytes: Option<Vec<u8>>,
        lst_reg: Option<(&str, i32)>,
        dirty_paths: &[String],
    ) -> Result<TreeOpOutcome, String> {
        self.create_tree_file_with_type(raw_path, initial_bytes, None, lst_reg, dirty_paths)
    }

    fn create_tree_file_with_type(
        &mut self,
        raw_path: &str,
        initial_bytes: Option<Vec<u8>>,
        explicit_nkpi_type: Option<u32>,
        lst_reg: Option<(&str, i32)>,
        dirty_paths: &[String],
    ) -> Result<TreeOpOutcome, String> {
        let src_arc = self.source.as_ref().ok_or("当前未打开封包")?.clone();
        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        if !guard.can_edit_tree() {
            return Err(format!(
                "当前封包格式（{}）不支持新建文件",
                guard.kind_label()
            ));
        }
        let path = validate_archive_entry_path(raw_path, &guard, false)?;
        if guard.entry_size(&path).is_some() {
            return Err(format!("文件 `{path}` 已存在"));
        }
        if let Some((lst_path, _)) = lst_reg {
            check_dirty_conflicts(&[lst_path], dirty_paths)?;
        }

        let (bytes, nkpi_type) = match initial_bytes {
            Some(b) => (b, explicit_nkpi_type),
            None => {
                let (default_bytes, default_dt) = default_new_file_content(&guard, &path);
                (default_bytes, explicit_nkpi_type.or(default_dt))
            }
        };
        let lst_prepared = if let Some((lst_path, code)) = lst_reg {
            let lst_norm = normalize_rel_path(lst_path);
            let before = guard.read_file(&lst_norm);
            let before_payload = classic_payload(&guard, &lst_norm);
            let is_script = guard.is_script_bytes(&before);
            let (after, delta, rel) = prepare_lst_append(&mut guard, &lst_norm, code, &path)?;
            Some((
                lst_norm,
                code,
                rel,
                before,
                before_payload,
                is_script,
                after,
                delta,
            ))
        } else {
            None
        };

        let lst_changed = is_lst_file_path(&path);
        let mut lst_step_delta: Option<StringDelta> = None;
        let mut recorded_nkpi_type: Option<u32> = None;
        let mut wide_delta: Option<WidePoolDelta> = None;

        match &mut *guard {
            Source::Classic(pack) => {
                if let Some((_, _, _, _, _, _, _, ref delta)) = lst_prepared
                    && let Some(d) = delta
                {
                    pack.strtable.apply_deltas(std::iter::once(d), false)?;
                }
                pack.try_upsert_file_by_path(&path, &bytes)?;
                invalidate_file_names(
                    &mut self.file_name_cache,
                    &path,
                    pack.affects_script_names(&path),
                );
                if let Some((ref lst_path, _, _, _, _, _, ref after, ref delta)) = lst_prepared {
                    pack.write_file_by_path(lst_path, after);
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        lst_path,
                        pack.affects_script_names(lst_path),
                    );
                    lst_step_delta = delta.clone();
                }
                if lst_changed {
                    pack.reload_lst_paths([path.as_str()]);
                }
            }
            Source::Legacy(pack) if pack.supports_tree_ops() => {
                pack.try_upsert_file_by_path(&path, &bytes)?;
                invalidate_file_names(
                    &mut self.file_name_cache,
                    &path,
                    pack.affects_script_names(&path),
                );
                if let Some((ref lst_path, _, _, _, _, _, ref after, _)) = lst_prepared {
                    pack.write_file_by_path(lst_path, after)?;
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        lst_path,
                        pack.affects_script_names(lst_path),
                    );
                }
            }
            _ => {
                if let Some(pack) = nkpi_tree_mut(&mut guard) {
                    if let Some((ref lst_path, _, _, _, _, _, ref after, _)) = lst_prepared {
                        pack.check_replacement(lst_path, after)?;
                    }
                    let base_w = pack.pool_w_len();
                    let inserted = pack.insert_new_files(&[NewEntrySpec {
                        path: &path,
                        bytes: &bytes,
                        data_type: nkpi_type,
                    }])?;
                    let ins = inserted[0];
                    recorded_nkpi_type = Some(ins.data_type);
                    if ins.pool_w_len_after > base_w {
                        wide_delta = Some(WidePoolDelta {
                            base_len: base_w,
                            added_bytes: pack.pool_w_tail(base_w),
                        });
                    }
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        &path,
                        nkpi_affects_linked_names(&path),
                    );
                    if let Some((ref lst_path, _, _, _, _, _, ref after, _)) = lst_prepared {
                        pack.write_file_by_path(lst_path, after)?;
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            lst_path,
                            nkpi_affects_linked_names(lst_path),
                        );
                    }
                } else {
                    return Err("当前封包格式不支持新建文件".into());
                }
            }
        }
        let new_tree = self.tree.is_some().then(|| guard.tree_index());
        drop(guard);

        if let Some(tree) = new_tree {
            self.tree = Some(tree);
            self.expand_ancestors(&path);
            self.rebuild_tree_rows();
        }

        let start = self.history.cursor;
        let create_summary = format!("新建文件（{} B）", bytes.len());
        self.history.push_entry(NewHistoryStep {
            path: path.clone(),
            kind: HistoryKind::FileCreate,
            actor: HistoryActor::User,
            summary: create_summary.clone(),
            note: None,
            line0: 0,
            mutation: StepMutation::FileBytes {
                before: None,
                after: Some(bytes),
            },
        });
        self.history.record_nkpi_data_type(recorded_nkpi_type);
        if let Some(delta) = wide_delta {
            self.history
                .record_wide_pool(self.history.cursor - 1, delta);
        }
        self.logs.push(format!("[新建] {path} · {create_summary}"));

        let mut toast = format!("已新建：{path}");
        let mut selected_touched = false;
        if let Some((lst_path, code, rel, before, before_payload, is_script, after, _)) =
            lst_prepared
        {
            let summary = format!("登记 lst：{code} → `{rel}`");
            self.history.push_entry(NewHistoryStep {
                path: lst_path.clone(),
                kind: if is_script {
                    HistoryKind::ScriptEdit
                } else {
                    HistoryKind::TextEdit
                },
                actor: HistoryActor::User,
                summary: summary.clone(),
                note: None,
                line0: 0,
                mutation: StepMutation::FileBytes {
                    before: Some(before),
                    after: Some(after),
                },
            });
            self.history.record_payload(before_payload);
            if !matches!(self.host, WorkspaceHost::Gui)
                && let Some(delta) = lst_step_delta
            {
                self.history.record_strings(self.history.cursor - 1, delta);
            }
            self.history
                .mark_actor_transaction(start, HistoryActor::User);
            self.logs.push(format!("[登记] {lst_path} · {summary}"));
            if self.selected_path.as_deref() == Some(lst_path.as_str()) {
                selected_touched = true;
            }
            toast = format!("已新建 {path} 并登记到 {lst_path}（ID {code}）");
        }

        let reloaded = if selected_touched {
            self.refresh_selected_file()
        } else {
            None
        };
        Ok(TreeOpOutcome {
            toast,
            open_path: Some(path.clone()),
            reveal_path: Some(path),
            reloaded,
            renamed_pairs: Vec::new(),
            deleted_paths: Vec::new(),
        })
    }

    /// Clones an existing file's exact raw bytes to a new path, optionally registering it in `.lst`.
    pub fn clone_tree_file(
        &mut self,
        from_path_raw: &str,
        to_path_raw: &str,
        lst_reg: Option<(&str, i32)>,
        dirty_paths: &[String],
    ) -> Result<TreeOpOutcome, String> {
        let from_path = normalize_rel_path(from_path_raw);
        let (raw, src_nkpi_type) = {
            let src_arc = self.source.as_ref().ok_or("当前未打开封包")?;
            let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
            if !guard.can_edit_tree() {
                return Err(format!(
                    "当前封包格式（{}）不支持克隆文件",
                    guard.kind_label()
                ));
            }
            if guard.entry_size(&from_path).is_none() {
                return Err(format!("源文件不存在：`{from_path}`"));
            }
            (
                guard.read_file(&from_path),
                guard.entry_nkpi_data_type(&from_path),
            )
        };
        let outcome = self.create_tree_file_with_type(
            to_path_raw,
            Some(raw),
            src_nkpi_type,
            lst_reg,
            dirty_paths,
        )?;
        if let Some(created) = outcome.open_path.as_deref() {
            // Refine the create step's summary so history clearly notes the clone source.
            let target_idx = if lst_reg.is_some() {
                self.history.cursor.saturating_sub(2)
            } else {
                self.history.cursor.saturating_sub(1)
            };
            if let Some(step) = self.history.steps.get_mut(target_idx)
                && step.path == created
            {
                step.summary = format!("从 {from_path} 克隆新建");
            }
        }
        Ok(outcome)
    }

    /// Previews copying a directory, validating destination path, self-containment, and collisions.
    pub fn preview_copy_dir(&self, from_dir_raw: &str, to_dir_raw: &str) -> CopyDirPreview {
        let from_dir = normalize_rel_path(from_dir_raw);
        let Some(src_arc) = self.source.as_ref() else {
            return CopyDirPreview {
                from_dir,
                to_dir: normalize_rel_path(to_dir_raw),
                file_count: 0,
                conflict_error: Some("当前未打开封包".into()),
            };
        };
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        if !guard.can_edit_tree() {
            return CopyDirPreview {
                from_dir,
                to_dir: normalize_rel_path(to_dir_raw),
                file_count: 0,
                conflict_error: Some(format!(
                    "当前封包格式（{}）不支持复制目录",
                    guard.kind_label()
                )),
            };
        }
        let to_dir = match validate_archive_entry_path(to_dir_raw, &guard, true) {
            Ok(p) => p,
            Err(err) => {
                return CopyDirPreview {
                    from_dir,
                    to_dir: normalize_rel_path(to_dir_raw),
                    file_count: 0,
                    conflict_error: Some(err),
                };
            }
        };
        if to_dir == from_dir || to_dir.starts_with(&format!("{from_dir}/")) {
            return CopyDirPreview {
                from_dir,
                to_dir,
                file_count: 0,
                conflict_error: Some("目标目录不能与源目录相同或位于源目录内部".into()),
            };
        }
        let files = collect_dir_files(&guard, &from_dir);
        if files.is_empty() {
            let err = format!("源目录 `{from_dir}` 下没有文件");
            return CopyDirPreview {
                from_dir,
                to_dir,
                file_count: 0,
                conflict_error: Some(err),
            };
        }
        let prefix = format!("{from_dir}/");
        for old in &files {
            let rel = &old[prefix.len()..];
            let target = format!("{to_dir}/{rel}");
            if let Err(err) = validate_archive_entry_path(&target, &guard, false) {
                return CopyDirPreview {
                    from_dir,
                    to_dir,
                    file_count: files.len(),
                    conflict_error: Some(err),
                };
            }
            if guard.entry_size(&target).is_some() {
                return CopyDirPreview {
                    from_dir,
                    to_dir,
                    file_count: files.len(),
                    conflict_error: Some(format!("目标文件已存在：`{target}`")),
                };
            }
        }
        CopyDirPreview {
            from_dir,
            to_dir,
            file_count: files.len(),
            conflict_error: None,
        }
    }

    /// Copies all files under `from_dir` into `to_dir` as one undoable transaction.
    pub fn copy_tree_dir(
        &mut self,
        from_dir_raw: &str,
        to_dir_raw: &str,
        dirty_paths: &[String],
    ) -> Result<TreeOpOutcome, String> {
        let src_arc = self.source.as_ref().ok_or("当前未打开封包")?.clone();
        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        if !guard.can_edit_tree() {
            return Err(format!(
                "当前封包格式（{}）不支持复制目录",
                guard.kind_label()
            ));
        }
        let from_dir = validate_archive_entry_path(from_dir_raw, &guard, true)?;
        let to_dir = validate_archive_entry_path(to_dir_raw, &guard, true)?;
        if to_dir == from_dir || to_dir.starts_with(&format!("{from_dir}/")) {
            return Err("目标目录不能与源目录相同或位于源目录内部".into());
        }
        let files = collect_dir_files(&guard, &from_dir);
        if files.is_empty() {
            return Err(format!("源目录 `{from_dir}` 下没有文件"));
        }
        let check_refs: Vec<&str> = files.iter().map(String::as_str).collect();
        check_dirty_conflicts(&check_refs, dirty_paths)?;
        let prefix = format!("{from_dir}/");
        let mut pairs: Vec<(String, String, Vec<u8>, Option<u32>)> =
            Vec::with_capacity(files.len());
        for old in files {
            let rel = &old[prefix.len()..];
            let new_path = validate_archive_entry_path(&format!("{to_dir}/{rel}"), &guard, false)?;
            if guard.entry_size(&new_path).is_some() {
                return Err(format!("目标文件已存在：`{new_path}`"));
            }
            let raw = guard.read_file(&old);
            let dt = guard.entry_nkpi_data_type(&old);
            pairs.push((old, new_path, raw, dt));
        }

        let mut wide_deltas: Vec<(usize, WidePoolDelta)> = Vec::new();
        match &mut *guard {
            Source::Classic(pack) => {
                let mut touched_lsts = Vec::new();
                for (_, new_path, raw, _) in &pairs {
                    pack.try_upsert_file_by_path(new_path, raw)?;
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        new_path,
                        pack.affects_script_names(new_path),
                    );
                    if is_lst_file_path(new_path) {
                        touched_lsts.push(new_path.as_str());
                    }
                }
                if !touched_lsts.is_empty() {
                    pack.reload_lst_paths(touched_lsts);
                }
            }
            Source::Legacy(pack) if pack.supports_tree_ops() => {
                for (_, new_path, raw, _) in &pairs {
                    pack.try_upsert_file_by_path(new_path, raw)?;
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        new_path,
                        pack.affects_script_names(new_path),
                    );
                }
            }
            _ => {
                if let Some(pack) = nkpi_tree_mut(&mut guard) {
                    let base_w = pack.pool_w_len();
                    let specs: Vec<NewEntrySpec<'_>> = pairs
                        .iter()
                        .map(|(_, new_path, raw, dt)| NewEntrySpec {
                            path: new_path,
                            bytes: raw,
                            data_type: *dt,
                        })
                        .collect();
                    let inserted = pack.insert_new_files(&specs)?;
                    let full_tail = if pack.pool_w_len() > base_w {
                        pack.pool_w_tail(base_w)
                    } else {
                        Vec::new()
                    };
                    let mut prev_w = base_w;
                    for (i, ((_, new_path, _, _), ins)) in pairs.iter().zip(&inserted).enumerate() {
                        if ins.pool_w_len_after > prev_w {
                            wide_deltas.push((
                                i,
                                WidePoolDelta {
                                    base_len: prev_w,
                                    added_bytes: full_tail
                                        [prev_w - base_w..ins.pool_w_len_after - base_w]
                                        .to_vec(),
                                },
                            ));
                            prev_w = ins.pool_w_len_after;
                        }
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            new_path,
                            nkpi_affects_linked_names(new_path),
                        );
                    }
                } else {
                    return Err("当前封包格式不支持复制目录".into());
                }
            }
        }
        let new_tree = self.tree.is_some().then(|| guard.tree_index());
        drop(guard);

        if let Some(tree) = new_tree {
            self.tree = Some(tree);
            self.expand_tree_dir(&to_dir);
            self.rebuild_tree_rows();
        }

        let start = self.history.cursor;
        let count = pairs.len();
        for (old, new_path, raw, dt) in pairs {
            self.history.push_entry(NewHistoryStep {
                path: new_path,
                kind: HistoryKind::FileCreate,
                actor: HistoryActor::User,
                summary: format!("复制自 {old}"),
                note: Some(format!("复制目录 {from_dir} → {to_dir}")),
                line0: 0,
                mutation: StepMutation::FileBytes {
                    before: None,
                    after: Some(raw),
                },
            });
            self.history.record_nkpi_data_type(dt);
        }
        for (offset, delta) in wide_deltas {
            self.history.record_wide_pool(start + offset, delta);
        }
        self.history
            .mark_actor_transaction(start, HistoryActor::User);
        self.logs.push(format!(
            "[复制目录] {from_dir} → {to_dir}（{count} 个文件）"
        ));
        Ok(TreeOpOutcome {
            toast: format!("已复制目录 {from_dir} → {to_dir}（{count} 个文件）"),
            open_path: None,
            reveal_path: None,
            reloaded: None,
            renamed_pairs: Vec::new(),
            deleted_paths: Vec::new(),
        })
    }

    /// Scans source files and `.lst` references ONCE for `old_raw` so subsequent keystrokes in
    /// the Rename/Move dialog run in O(matched_entries) via `preview_rename_with_cache`.
    pub fn prepare_rename_source_cache(
        &self,
        is_dir: bool,
        old_raw: &str,
    ) -> Result<RenameSourceCache, String> {
        let src_arc = self.source.as_ref().ok_or("当前未打开封包")?;
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        if !guard.can_edit_tree() {
            return Err(format!(
                "当前封包格式（{}）不支持重命名或移动",
                guard.kind_label()
            ));
        }
        let old_path = normalize_rel_path(old_raw);
        let is_top_level_dir = is_dir && !old_path.contains('/');
        let (source_files, source_error) = if is_dir {
            let files = collect_dir_files(&guard, &old_path);
            if files.is_empty() {
                (Vec::new(), Some("源目录下没有可移动的文件".into()))
            } else {
                (files, None)
            }
        } else if old_path == "stringtable.bin" && matches!(&*guard, Source::Classic(_)) {
            (
                Vec::new(),
                Some("stringtable.bin 由脚本编译器维护，禁止重命名".into()),
            )
        } else if guard.entry_size(&old_path).is_none() {
            (Vec::new(), Some("源文件不存在".into()))
        } else {
            (vec![old_path.clone()], None)
        };

        let mut lst_refs = if source_error.is_none() {
            scan_lst_source_refs(&guard, &source_files)
        } else {
            Vec::new()
        };
        if is_dir {
            let dir_prefix = format!("{old_path}/");
            lst_refs.retain(|f| !f.lst_path.starts_with(&dir_prefix));
        }

        Ok(RenameSourceCache {
            is_dir,
            old_path,
            is_top_level_dir,
            source_files,
            lst_refs,
            source_error,
        })
    }

    /// Computes a `RenamePreview` from a cached `RenameSourceCache` in O(matched `.lst` entries)
    /// without re-reading or re-parsing any `.lst` files.
    pub fn preview_rename_with_cache(
        &self,
        cache: &RenameSourceCache,
        new_raw: &str,
    ) -> Result<RenamePreview, String> {
        let src_arc = self.source.as_ref().ok_or("当前未打开封包")?;
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        let is_dir = cache.is_dir;
        let old_path = cache.old_path.clone();
        let is_top_level_dir = cache.is_top_level_dir;

        let new_path = match validate_archive_entry_path(new_raw, &guard, is_dir) {
            Ok(p) => p,
            Err(err) => {
                return Ok(RenamePreview {
                    is_dir,
                    old_path,
                    new_path: normalize_rel_path(new_raw),
                    file_count: 0,
                    is_top_level_dir,
                    lst_files: Vec::new(),
                    conflict_error: Some(err),
                });
            }
        };
        if let Some(ref err) = cache.source_error {
            return Ok(RenamePreview {
                is_dir,
                old_path,
                new_path,
                file_count: 0,
                is_top_level_dir,
                lst_files: Vec::new(),
                conflict_error: Some(err.clone()),
            });
        }
        if old_path == new_path {
            return Ok(RenamePreview {
                is_dir,
                old_path,
                new_path,
                file_count: 0,
                is_top_level_dir,
                lst_files: Vec::new(),
                conflict_error: Some("新路径与原路径相同".into()),
            });
        }

        let pairs: Vec<(String, Option<String>)> = if is_dir {
            if new_path.starts_with(&format!("{old_path}/")) {
                return Ok(RenamePreview {
                    is_dir,
                    old_path,
                    new_path,
                    file_count: 0,
                    is_top_level_dir,
                    lst_files: Vec::new(),
                    conflict_error: Some("目标目录不能位于源目录内部".into()),
                });
            }
            let prefix = format!("{old_path}/");
            let mut ops = Vec::with_capacity(cache.source_files.len());
            for f in &cache.source_files {
                let target = format!("{new_path}/{}", &f[prefix.len()..]);
                if let Err(err) = validate_archive_entry_path(&target, &guard, false) {
                    return Ok(RenamePreview {
                        is_dir,
                        old_path,
                        new_path,
                        file_count: 0,
                        is_top_level_dir,
                        lst_files: Vec::new(),
                        conflict_error: Some(err),
                    });
                }
                if guard.entry_size(&target).is_some() {
                    return Ok(RenamePreview {
                        is_dir,
                        old_path,
                        new_path,
                        file_count: 0,
                        is_top_level_dir,
                        lst_files: Vec::new(),
                        conflict_error: Some(format!("目标路径已存在：`{target}`")),
                    });
                }
                ops.push((f.clone(), Some(target)));
            }
            ops
        } else {
            if guard.entry_size(&new_path).is_some() {
                return Ok(RenamePreview {
                    is_dir,
                    old_path,
                    new_path: new_path.clone(),
                    file_count: 0,
                    is_top_level_dir: false,
                    lst_files: Vec::new(),
                    conflict_error: Some(format!("目标文件已存在：`{new_path}`")),
                });
            }
            vec![(old_path.clone(), Some(new_path.clone()))]
        };

        let file_count = pairs.len();
        let lst_files = project_lst_sync_files(&cache.lst_refs, &pairs);
        Ok(RenamePreview {
            is_dir,
            old_path,
            new_path,
            file_count,
            is_top_level_dir,
            lst_files,
            conflict_error: None,
        })
    }

    /// Previews a file or directory rename/move, including path conflicts and `.lst` references.
    pub fn preview_rename_or_move(
        &self,
        is_dir: bool,
        old_raw: &str,
        new_raw: &str,
    ) -> Result<RenamePreview, String> {
        let cache = self.prepare_rename_source_cache(is_dir, old_raw)?;
        self.preview_rename_with_cache(&cache, new_raw)
    }

    /// Executes a file or directory rename/move with optional atomic `.lst` path synchronization
    /// and lossless single-step undo history.
    pub fn rename_or_move(
        &mut self,
        is_dir: bool,
        old_raw: &str,
        new_raw: &str,
        sync_lst_paths: &[String],
        remove_out_of_scope_lst: bool,
        dirty_paths: &[String],
    ) -> Result<TreeOpOutcome, String> {
        let preview = self.preview_rename_or_move(is_dir, old_raw, new_raw)?;
        if let Some(err) = preview.conflict_error {
            return Err(err);
        }
        let old_path = preview.old_path;
        let new_path = preview.new_path;

        let src_arc = self.source.as_ref().ok_or("当前未打开封包")?.clone();
        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        let file_pairs: Vec<(String, String)> = if is_dir {
            let prefix = format!("{old_path}/");
            collect_dir_files(&guard, &old_path)
                .into_iter()
                .map(|old| {
                    let target = format!("{new_path}/{}", &old[prefix.len()..]);
                    (old, target)
                })
                .collect()
        } else {
            vec![(old_path.clone(), new_path.clone())]
        };
        if file_pairs.is_empty() {
            return Err("未找到要重命名的文件".into());
        }

        // Check draft conflicts on all affected source files and selected `.lst` files.
        let mut check_paths: Vec<&str> = file_pairs.iter().map(|(o, _)| o.as_str()).collect();
        for lst in sync_lst_paths {
            check_paths.push(lst.as_str());
        }
        check_dirty_conflicts(&check_paths, dirty_paths)?;

        // Prepare all `.lst` updates BEFORE modifying any entry (all-or-nothing, chained deltas!).
        let ops: Vec<(String, Option<String>)> = file_pairs
            .iter()
            .map(|(o, n)| (o.clone(), Some(n.clone())))
            .collect();
        let dir_prefix = is_dir.then(|| format!("{old_path}/"));
        let mut seen_lsts = HashSet::new();
        let mut target_lsts = Vec::new();
        for lst_raw in sync_lst_paths {
            let lst_path = normalize_rel_path(lst_raw);
            if !seen_lsts.insert(lst_path.clone()) {
                continue;
            }
            if dir_prefix
                .as_deref()
                .is_some_and(|p| lst_path.starts_with(p))
            {
                continue;
            }
            target_lsts.push(lst_path);
        }
        let patches = prepare_lst_patches(&mut guard, &target_lsts, &ops, remove_out_of_scope_lst)?;
        let prepared_lsts: Vec<PreparedLstWrite> = patches
            .into_iter()
            .map(|patch| {
                let before = guard.read_file(&patch.lst_path);
                let payload = classic_payload(&guard, &patch.lst_path);
                let is_script = guard.is_script_bytes(&before);
                PreparedLstWrite {
                    lst_path: patch.lst_path,
                    before,
                    payload,
                    is_script,
                    after: patch.after_bytes,
                    delta: patch.delta,
                    change_count: patch.change_count,
                }
            })
            .collect();

        // Read exact raw bytes (and NKPI data_type if applicable) for all moved files before mutating.
        let moved_entries: Vec<(String, String, Vec<u8>, Option<u32>)> = file_pairs
            .iter()
            .map(|(old, new)| {
                (
                    old.clone(),
                    new.clone(),
                    guard.read_file(old),
                    guard.entry_nkpi_data_type(old),
                )
            })
            .collect();

        let removed_records: Vec<RemovedRecord>;
        let mut wide_deltas: Vec<(usize, WidePoolDelta)> = Vec::new();
        match &mut *guard {
            Source::Classic(pack) => {
                // Apply chained string table deltas from binary `.lst` updates in one pass.
                pack.strtable
                    .apply_deltas(prepared_lsts.iter().filter_map(|p| p.delta.as_ref()), false)?;
                let mut touched_lsts = Vec::new();
                for (old, new, raw, _) in &moved_entries {
                    pack.try_upsert_file_by_path(new, raw)?;
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        new,
                        pack.affects_script_names(new),
                    );
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        old,
                        pack.affects_script_names(old),
                    );
                    if is_lst_file_path(old) {
                        touched_lsts.push(old.as_str());
                    }
                    if is_lst_file_path(new) {
                        touched_lsts.push(new.as_str());
                    }
                }
                removed_records = pack
                    .take_files(moved_entries.iter().map(|(old, _, _, _)| old.as_str()))
                    .into_iter()
                    .map(RemovedRecord::Classic)
                    .collect();
                for p in &prepared_lsts {
                    pack.write_file_by_path(&p.lst_path, &p.after);
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        &p.lst_path,
                        pack.affects_script_names(&p.lst_path),
                    );
                }
                if !touched_lsts.is_empty() {
                    pack.reload_lst_paths(touched_lsts);
                }
            }
            Source::Legacy(pack) if pack.supports_tree_ops() => {
                for (old, new, raw, _) in &moved_entries {
                    pack.try_upsert_file_by_path(new, raw)?;
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        new,
                        pack.affects_script_names(new),
                    );
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        old,
                        pack.affects_script_names(old),
                    );
                }
                removed_records = pack
                    .take_files(moved_entries.iter().map(|(old, _, _, _)| old.as_str()))
                    .into_iter()
                    .map(RemovedRecord::Legacy)
                    .collect();
                for p in &prepared_lsts {
                    pack.write_file_by_path(&p.lst_path, &p.after)?;
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        &p.lst_path,
                        pack.affects_script_names(&p.lst_path),
                    );
                }
            }
            _ => {
                if let Some(pack) = nkpi_tree_mut(&mut guard) {
                    for patch in &prepared_lsts {
                        pack.check_replacement(&patch.lst_path, &patch.after)?;
                    }
                    let base_w = pack.pool_w_len();
                    let specs: Vec<NewEntrySpec<'_>> = moved_entries
                        .iter()
                        .map(|(_, new, raw, dt)| NewEntrySpec {
                            path: new,
                            bytes: raw,
                            data_type: *dt,
                        })
                        .collect();
                    let inserted = pack.insert_new_files(&specs)?;
                    let full_tail = if pack.pool_w_len() > base_w {
                        pack.pool_w_tail(base_w)
                    } else {
                        Vec::new()
                    };
                    let mut prev_w = base_w;
                    for (i, ((old, new, _, _), ins)) in
                        moved_entries.iter().zip(&inserted).enumerate()
                    {
                        if ins.pool_w_len_after > prev_w {
                            wide_deltas.push((
                                i * 2,
                                WidePoolDelta {
                                    base_len: prev_w,
                                    added_bytes: full_tail
                                        [prev_w - base_w..ins.pool_w_len_after - base_w]
                                        .to_vec(),
                                },
                            ));
                            prev_w = ins.pool_w_len_after;
                        }
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            new,
                            nkpi_affects_linked_names(new),
                        );
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            old,
                            nkpi_affects_linked_names(old),
                        );
                    }
                    let old_refs: Vec<&str> = moved_entries
                        .iter()
                        .map(|(old, _, _, _)| old.as_str())
                        .collect();
                    removed_records = pack.take_records(&old_refs);
                    for p in &prepared_lsts {
                        pack.write_file_by_path(&p.lst_path, &p.after)?;
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            &p.lst_path,
                            nkpi_affects_linked_names(&p.lst_path),
                        );
                    }
                } else {
                    return Err("当前封包格式不支持重命名或移动".into());
                }
            }
        }
        let new_tree = self.tree.is_some().then(|| guard.tree_index());
        drop(guard);

        let start = self.history.cursor;
        let tx_note = format!("重命名 {old_path} → {new_path}");
        let mut removed_iter = removed_records.into_iter();
        for (old, new, raw, dt) in &moved_entries {
            self.history.push_entry(NewHistoryStep {
                path: new.clone(),
                kind: HistoryKind::FileCreate,
                actor: HistoryActor::User,
                summary: format!("重命名自 {old}"),
                note: Some(tx_note.clone()),
                line0: 0,
                mutation: StepMutation::FileBytes {
                    before: None,
                    after: Some(raw.clone()),
                },
            });
            self.history.record_nkpi_data_type(*dt);
            self.history.push_entry(NewHistoryStep {
                path: old.clone(),
                kind: HistoryKind::FileDelete,
                actor: HistoryActor::User,
                summary: format!("重命名为 {new}"),
                note: Some(tx_note.clone()),
                line0: 0,
                mutation: StepMutation::FileBytes {
                    before: Some(raw.clone()),
                    after: None,
                },
            });
            let del_idx = self.history.cursor - 1;
            if let Some(rec) = removed_iter.next() {
                self.history.record_removal(del_idx, rec);
            }
        }
        for (offset, delta) in wide_deltas {
            self.history.record_wide_pool(start + offset, delta);
        }
        let mut lst_touched_selected = false;
        let synced_lst_count = prepared_lsts.len();
        let mut synced_entry_total = 0usize;
        for p in prepared_lsts {
            synced_entry_total += p.change_count;
            self.history.push_entry(NewHistoryStep {
                path: p.lst_path.clone(),
                kind: if p.is_script {
                    HistoryKind::ScriptEdit
                } else {
                    HistoryKind::TextEdit
                },
                actor: HistoryActor::User,
                summary: format!("同步 .lst 路径（{} 处）", p.change_count),
                note: Some(tx_note.clone()),
                line0: 0,
                mutation: StepMutation::FileBytes {
                    before: Some(p.before),
                    after: Some(p.after),
                },
            });
            self.history.record_payload(p.payload);
            if !matches!(self.host, WorkspaceHost::Gui)
                && let Some(d) = p.delta
            {
                self.history.record_strings(self.history.cursor - 1, d);
            }
            if self.selected_path.as_deref() == Some(p.lst_path.as_str()) {
                lst_touched_selected = true;
            }
        }
        let before_ann = self.annotations.to_json_string();
        if self.migrate_annotations_for_rename(is_dir, &old_path, &new_path, &file_pairs) {
            let after_ann = self.annotations.to_json_string();
            self.history.push_entry(NewHistoryStep {
                path: new_path.clone(),
                kind: HistoryKind::BookmarkEdit,
                actor: HistoryActor::User,
                summary: "同步备注与置顶路径".to_owned(),
                note: Some(tx_note),
                line0: 0,
                mutation: StepMutation::Annotations {
                    before_json: before_ann,
                    after_json: after_ann,
                },
            });
        }
        self.history
            .mark_actor_transaction(start, HistoryActor::User);

        // Sync tabs, navigation history, expanded directories, and search results.
        let rename_map: HashMap<&str, &str> = file_pairs
            .iter()
            .map(|(o, n)| (o.as_str(), n.as_str()))
            .collect();
        for tab in &mut self.open_tabs {
            if let Some(&next) = rename_map.get(tab.as_str()) {
                *tab = next.to_owned();
            }
        }
        let mut selected_renamed = false;
        if let Some(sel) = &mut self.selected_path
            && let Some(&next) = rename_map.get(sel.as_str())
        {
            *sel = next.to_owned();
            selected_renamed = true;
        }
        for (p, _) in &mut self.nav_back {
            if let Some(&next) = rename_map.get(p.as_str()) {
                *p = next.to_owned();
            }
        }
        for (p, _) in &mut self.nav_fwd {
            if let Some(&next) = rename_map.get(p.as_str()) {
                *p = next.to_owned();
            }
        }
        self.sync_search_results_on_tree_op(&file_pairs, &[]);

        if is_dir {
            let old_pref = format!("{old_path}/");
            let updated_expanded: HashSet<String> = self
                .expanded
                .drain()
                .map(|d| {
                    if d == old_path {
                        new_path.clone()
                    } else if let Some(rest) = d.strip_prefix(&old_pref) {
                        format!("{new_path}/{rest}")
                    } else {
                        d
                    }
                })
                .collect();
            self.expanded = updated_expanded;
        }

        if let Some(tree) = new_tree {
            self.tree = Some(tree);
            self.expand_ancestors(&new_path);
            self.rebuild_tree_rows();
        }

        let reloaded = if selected_renamed || lst_touched_selected {
            self.refresh_selected_file()
        } else {
            None
        };

        let toast = if synced_lst_count > 0 {
            format!(
                "已重命名 {} → {}（同步更新 {} 个 .lst 共 {} 处）",
                old_path, new_path, synced_lst_count, synced_entry_total
            )
        } else if is_dir {
            format!(
                "已重命名目录 {} → {}（{} 个文件）",
                old_path,
                new_path,
                file_pairs.len()
            )
        } else {
            format!("已重命名 {old_path} → {new_path}")
        };
        self.logs.push(format!("[重命名] {toast}"));

        Ok(TreeOpOutcome {
            toast,
            open_path: None,
            reveal_path: (!is_dir).then_some(new_path),
            reloaded,
            renamed_pairs: file_pairs,
            deleted_paths: Vec::new(),
        })
    }

    fn migrate_annotations_for_rename(
        &mut self,
        is_dir: bool,
        old_path: &str,
        new_path: &str,
        file_pairs: &[(String, String)],
    ) -> bool {
        let mut changed = false;
        for (old, new) in file_pairs {
            if let Some(note) = self.annotations.file_notes.remove(old) {
                self.annotations.file_notes.insert(new.clone(), note);
                changed = true;
            }
        }
        if is_dir {
            let old_pref = format!("{old_path}/");
            let mut next_dirs = BTreeMap::new();
            for (k, v) in std::mem::take(&mut self.annotations.dir_notes) {
                if k == old_path {
                    next_dirs.insert(new_path.to_owned(), v);
                    changed = true;
                } else if let Some(rest) = k.strip_prefix(&old_pref) {
                    next_dirs.insert(format!("{new_path}/{rest}"), v);
                    changed = true;
                } else {
                    next_dirs.insert(k, v);
                }
            }
            self.annotations.dir_notes = next_dirs;
        }
        let rename_map: HashMap<&str, &str> = file_pairs
            .iter()
            .map(|(o, n)| (o.as_str(), n.as_str()))
            .collect();
        let old_pref = format!("{old_path}/");
        for pin in &mut self.annotations.left.pinned_paths {
            if let Some(&next) = rename_map.get(pin.as_str()) {
                *pin = next.to_owned();
                changed = true;
            } else if is_dir && pin == old_path {
                *pin = new_path.to_owned();
                changed = true;
            } else if is_dir && let Some(rest) = pin.strip_prefix(&old_pref) {
                *pin = format!("{new_path}/{rest}");
                changed = true;
            }
        }
        if changed {
            let _ = self.annotations.save_default();
        }
        changed
    }

    fn cleanup_annotations_for_delete(
        &mut self,
        is_dir: bool,
        target_path: &str,
        removed_files: &[String],
    ) -> bool {
        let mut changed = false;
        let removed_set: HashSet<&str> = removed_files.iter().map(String::as_str).collect();
        for p in removed_files {
            if self.annotations.file_notes.remove(p).is_some() {
                changed = true;
            }
        }
        if is_dir {
            let pref = format!("{target_path}/");
            let before_len = self.annotations.dir_notes.len();
            self.annotations
                .dir_notes
                .retain(|k, _| k != target_path && !k.starts_with(&pref));
            if self.annotations.dir_notes.len() != before_len {
                changed = true;
            }
        }
        let pref = format!("{target_path}/");
        let before_pins = self.annotations.left.pinned_paths.len();
        self.annotations.left.pinned_paths.retain(|pin| {
            !removed_set.contains(pin.as_str())
                && !(is_dir && (pin == target_path || pin.starts_with(&pref)))
        });
        if self.annotations.left.pinned_paths.len() != before_pins {
            changed = true;
        }
        if changed {
            let _ = self.annotations.save_default();
        }
        changed
    }

    /// Keeps cached search results consistent with renamed or deleted archive paths.
    pub(crate) fn sync_search_results_on_tree_op(
        &mut self,
        renamed: &[(String, String)],
        deleted: &[String],
    ) {
        if renamed.is_empty() && deleted.is_empty() {
            return;
        }
        let Some(res_arc) = self.search_result.as_mut() else {
            return;
        };
        let rename_map: HashMap<&str, &str> = renamed
            .iter()
            .map(|(o, n)| (o.as_str(), n.as_str()))
            .collect();
        let delete_set: HashSet<&str> = deleted.iter().map(String::as_str).collect();
        let needs_update = res_arc.outcome.hits.iter().any(|h| {
            rename_map.contains_key(h.path.as_str()) || delete_set.contains(h.path.as_str())
        });
        if !needs_update {
            return;
        }
        let res = std::sync::Arc::make_mut(res_arc);
        res.outcome.hits.retain_mut(|hit| {
            if let Some(&next) = rename_map.get(hit.path.as_str()) {
                hit.path = next.to_owned();
                true
            } else {
                !delete_set.contains(hit.path.as_str())
            }
        });
    }

    /// Previews deleting a file or directory, scanning any `.lst` registrations referencing it.
    pub fn preview_delete(&self, is_dir: bool, target_raw: &str) -> Result<DeletePreview, String> {
        let src_arc = self.source.as_ref().ok_or("当前未打开封包")?;
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        if !guard.can_edit_tree() {
            return Err(format!(
                "当前封包格式（{}）不支持删除条目",
                guard.kind_label()
            ));
        }
        let target_path = normalize_rel_path(target_raw);
        let paths = delete_targets(&guard, is_dir, &target_path);
        let file_count = paths.len();
        let blocked_error = delete_blocker(&guard, &paths).map(str::to_owned);
        let lst_files = if blocked_error.is_none() {
            let ops: Vec<_> = paths.into_iter().map(|p| (p, None)).collect();
            find_lst_references(&guard, &ops)
        } else {
            Vec::new()
        };
        Ok(DeletePreview {
            is_dir,
            target_path,
            file_count,
            lst_files,
            blocked_error,
        })
    }

    /// Deletes a file or directory (and optionally removes matching `.lst` entries) in a single
    /// undoable transaction.
    pub fn delete_tree_entries(
        &mut self,
        is_dir: bool,
        target_raw: &str,
        clean_lst_paths: &[String],
        dirty_paths: &[String],
    ) -> Result<TreeOpOutcome, String> {
        let src_arc = self.source.as_ref().ok_or("当前未打开封包")?.clone();
        let mut guard = src_arc.write().unwrap_or_else(|e| e.into_inner());
        if !guard.can_edit_tree() {
            return Err(format!(
                "当前封包格式（{}）不支持删除条目",
                guard.kind_label()
            ));
        }
        let target_path = normalize_rel_path(target_raw);
        let paths = delete_targets(&guard, is_dir, &target_path);
        if let Some(err) = delete_blocker(&guard, &paths) {
            return Err(err.into());
        }

        let mut check_paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        for lst in clean_lst_paths {
            check_paths.push(lst.as_str());
        }
        check_dirty_conflicts(&check_paths, dirty_paths)?;

        // Prepare `.lst` entry removals before mutating.
        let ops: Vec<(String, Option<String>)> = paths.iter().map(|p| (p.clone(), None)).collect();
        let deleted_set: HashSet<&str> = paths.iter().map(String::as_str).collect();
        let mut seen_lsts = HashSet::new();
        let mut target_lsts = Vec::new();
        for lst_raw in clean_lst_paths {
            let lst_path = normalize_rel_path(lst_raw);
            if deleted_set.contains(lst_path.as_str()) || !seen_lsts.insert(lst_path.clone()) {
                continue;
            }
            target_lsts.push(lst_path);
        }
        let prepared_lsts: Vec<PreparedLstWrite> =
            prepare_lst_patches(&mut guard, &target_lsts, &ops, true)?
                .into_iter()
                .map(|patch| {
                    let before = guard.read_file(&patch.lst_path);
                    let payload = classic_payload(&guard, &patch.lst_path);
                    let is_script = guard.is_script_bytes(&before);
                    PreparedLstWrite {
                        lst_path: patch.lst_path,
                        before,
                        payload,
                        is_script,
                        after: patch.after_bytes,
                        delta: patch.delta,
                        change_count: patch.change_count,
                    }
                })
                .collect();

        let before_bytes: Vec<(String, Vec<u8>)> = paths
            .iter()
            .map(|p| (p.clone(), guard.read_file(p)))
            .collect();

        let removed_records: Vec<RemovedRecord>;
        let mut surviving_removed: Vec<String> = paths.clone();
        match &mut *guard {
            Source::Classic(pack) => {
                let mut deleted_lsts = Vec::new();
                for p in &paths {
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        p,
                        pack.affects_script_names(p),
                    );
                    if is_lst_file_path(p) {
                        deleted_lsts.push(p.as_str());
                    }
                }
                removed_records = pack
                    .take_files(paths.iter().map(String::as_str))
                    .into_iter()
                    .map(RemovedRecord::Classic)
                    .collect();
                for p in &prepared_lsts {
                    pack.write_file_by_path(&p.lst_path, &p.after);
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        &p.lst_path,
                        pack.affects_script_names(&p.lst_path),
                    );
                }
                if !deleted_lsts.is_empty() {
                    pack.reload_lst_paths(deleted_lsts);
                }
                surviving_removed.retain(|p| pack.get_file_index(p).is_none());
            }
            Source::Legacy(pack) if pack.supports_tree_ops() => {
                for p in &paths {
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        p,
                        pack.affects_script_names(p),
                    );
                }
                removed_records = pack
                    .take_files(paths.iter().map(String::as_str))
                    .into_iter()
                    .map(RemovedRecord::Legacy)
                    .collect();
                for p in &prepared_lsts {
                    pack.write_file_by_path(&p.lst_path, &p.after)?;
                    invalidate_file_names(
                        &mut self.file_name_cache,
                        &p.lst_path,
                        pack.affects_script_names(&p.lst_path),
                    );
                }
                surviving_removed.retain(|p| pack.find(p).is_none());
            }
            _ => {
                if let Some(pack) = nkpi_tree_mut(&mut guard) {
                    for patch in &prepared_lsts {
                        pack.check_replacement(&patch.lst_path, &patch.after)?;
                    }
                    for p in &paths {
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            p,
                            nkpi_affects_linked_names(p),
                        );
                    }
                    let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
                    removed_records = pack.take_records(&path_refs);
                    for p in &prepared_lsts {
                        pack.write_file_by_path(&p.lst_path, &p.after)?;
                        invalidate_file_names(
                            &mut self.file_name_cache,
                            &p.lst_path,
                            nkpi_affects_linked_names(&p.lst_path),
                        );
                    }
                    surviving_removed.retain(|p| !pack.exists(p));
                } else {
                    return Err("当前封包格式不支持删除条目".into());
                }
            }
        }
        let new_tree = self.tree.is_some().then(|| guard.tree_index());
        drop(guard);

        let start = self.history.cursor;
        let tx_note = if is_dir {
            format!("删除目录 {target_path}（{} 个文件）", before_bytes.len())
        } else {
            format!("删除文件 {target_path}")
        };
        let mut rec_iter = removed_records.into_iter();
        for (p, raw) in &before_bytes {
            self.history.push_entry(NewHistoryStep {
                path: p.clone(),
                kind: HistoryKind::FileDelete,
                actor: HistoryActor::User,
                summary: format!("删除文件（原 {} B）", raw.len()),
                note: Some(tx_note.clone()),
                line0: 0,
                mutation: StepMutation::FileBytes {
                    before: Some(raw.clone()),
                    after: None,
                },
            });
            let idx = self.history.cursor - 1;
            if let Some(rec) = rec_iter.next() {
                self.history.record_removal(idx, rec);
            }
        }
        let mut lst_touched_selected = false;
        let cleaned_lst_files = prepared_lsts.len();
        let mut cleaned_entries = 0usize;
        for p in prepared_lsts {
            cleaned_entries += p.change_count;
            self.history.push_entry(NewHistoryStep {
                path: p.lst_path.clone(),
                kind: if p.is_script {
                    HistoryKind::ScriptEdit
                } else {
                    HistoryKind::TextEdit
                },
                actor: HistoryActor::User,
                summary: format!("清理 .lst 登记（{} 处）", p.change_count),
                note: Some(tx_note.clone()),
                line0: 0,
                mutation: StepMutation::FileBytes {
                    before: Some(p.before),
                    after: Some(p.after),
                },
            });
            self.history.record_payload(p.payload);
            if self.selected_path.as_deref() == Some(p.lst_path.as_str()) {
                lst_touched_selected = true;
            }
        }
        let before_ann = self.annotations.to_json_string();
        if self.cleanup_annotations_for_delete(is_dir, &target_path, &surviving_removed) {
            let after_ann = self.annotations.to_json_string();
            self.history.push_entry(NewHistoryStep {
                path: target_path.clone(),
                kind: HistoryKind::BookmarkEdit,
                actor: HistoryActor::User,
                summary: "清理已删除条目的备注与置顶".to_owned(),
                note: Some(tx_note),
                line0: 0,
                mutation: StepMutation::Annotations {
                    before_json: before_ann,
                    after_json: after_ann,
                },
            });
        }
        if self.history.cursor - start > 1 {
            self.history
                .mark_actor_transaction(start, HistoryActor::User);
        }
        self.sync_search_results_on_tree_op(&[], &surviving_removed);

        if let Some(tree) = new_tree {
            if is_dir {
                let pref = format!("{target_path}/");
                self.expanded
                    .retain(|d| d != &target_path && !d.starts_with(&pref));
            }
            self.tree = Some(tree);
            self.rebuild_tree_rows();
        }

        let mut reloaded = None;
        for rm in &surviving_removed {
            if let Some(next) = self.close_tab(rm) {
                reloaded = Some(next);
            }
        }
        if reloaded.is_none() && lst_touched_selected {
            reloaded = self.refresh_selected_file();
        }

        let toast = if cleaned_lst_files > 0 {
            format!(
                "已删除 {}（共 {} 个文件，并清理 {} 个 .lst 中 {} 处登记）",
                target_path,
                before_bytes.len(),
                cleaned_lst_files,
                cleaned_entries
            )
        } else if is_dir {
            format!(
                "已删除目录 {}（{} 个文件）",
                target_path,
                before_bytes.len()
            )
        } else {
            format!("已删除：{target_path}")
        };
        self.logs.push(format!("[删除] {toast}"));

        Ok(TreeOpOutcome {
            toast,
            open_path: None,
            reveal_path: None,
            reloaded,
            renamed_pairs: Vec::new(),
            deleted_paths: surviving_removed,
        })
    }
}

fn delete_targets(source: &Source, is_dir: bool, target_path: &str) -> Vec<String> {
    if is_dir {
        collect_dir_files(source, target_path)
    } else if source.entry_size(target_path).is_some() {
        vec![target_path.to_owned()]
    } else {
        Vec::new()
    }
}

fn delete_blocker(source: &Source, paths: &[String]) -> Option<&'static str> {
    if paths.is_empty() {
        Some("目标条目不存在")
    } else if matches!(source, Source::Classic(_)) && paths.iter().any(|p| p == "stringtable.bin") {
        Some("stringtable.bin 由脚本编译器维护，禁止删除")
    } else if matches!(source, Source::Legacy(pack) if pack.is_fixed_layout() && paths.len() >= pack.file_count)
    {
        Some("固定目录 PVF 至少需要保留 1 个文件条目")
    } else {
        None
    }
}

struct PreparedLstWrite {
    lst_path: String,
    before: Vec<u8>,
    payload: Option<PayloadState>,
    is_script: bool,
    after: Vec<u8>,
    delta: Option<StringDelta>,
    change_count: usize,
}

fn classic_payload(source: &Source, path: &str) -> Option<PayloadState> {
    let Source::Classic(pack) = source else {
        return None;
    };
    Some(pack.get_file(path)?.payload_state())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::archive::classic::ClassicPack;
    use crate::core::archive::classic::tables::StringTable;
    use crate::core::archive::jp2006::synthetic_script_pack_bytes;
    use crate::core::archive::lst::LstChangeKind;
    use crate::core::text::{EncodingChoice, TextEncoding};

    fn make_classic_strtable(strings: &[&str]) -> Vec<u8> {
        let mut st = StringTable::new(TextEncoding::UTF8);
        for s in strings {
            st.add(s);
        }
        st.create_string_table()
    }

    fn make_classic_binary_lst(pairs: &[(i32, i32)]) -> Vec<u8> {
        let mut out = vec![0xB0, 0xD0];
        for &(code, str_idx) in pairs {
            out.push(2);
            out.extend_from_slice(&code.to_le_bytes());
            out.push(7);
            out.extend_from_slice(&str_idx.to_le_bytes());
        }
        out
    }

    fn build_classic_binary_session() -> WorkspaceSession {
        let st_bytes = make_classic_strtable(&[
            "ade-mana.stk",
            "sub/potion.stk",
            "opt_a.opt",
            "[name]",
            "Mana",
        ]);
        let stack_lst = make_classic_binary_lst(&[(1001, 0), (1002, 1)]);
        let stack_lst_kor = make_classic_binary_lst(&[(1001, 0)]);
        let nested_lst = make_classic_binary_lst(&[(5001, 2)]);
        let mut stk_bytes = vec![0xB0, 0xD0];
        stk_bytes.push(5);
        stk_bytes.extend_from_slice(&3i32.to_le_bytes());
        stk_bytes.push(7);
        stk_bytes.extend_from_slice(&4i32.to_le_bytes());

        let raw_img = b"\x89PNG\r\n\x1a\nFAKE_BINARY_PAYLOAD".to_vec();
        let files: Vec<(&str, &[u8])> = vec![
            ("stringtable.bin", &st_bytes),
            ("stackable/stackable.lst", &stack_lst),
            ("stackable/stackable.lst.kor", &stack_lst_kor),
            ("stackable/ade-mana.stk", &stk_bytes),
            ("stackable/sub/potion.stk", &stk_bytes),
            ("etc/randomoption/randomoption.lst", &nested_lst),
            ("etc/randomoption/opt_a.opt", &stk_bytes),
            ("misc/icon.img", &raw_img),
        ];
        let pack =
            ClassicPack::from_memory_files(b"test-guid".to_vec(), 1, 0, TextEncoding::UTF8, &files);
        let mut sess = WorkspaceSession::new_ephemeral();
        sess.load_source_sync(Source::Classic(pack));
        sess
    }

    #[test]
    fn classic_binary_tree_ops_lst_sync_chained_deltas_and_undo() {
        let mut sess = build_classic_binary_session();
        assert!(sess.source_can_edit_tree);

        // 1. Canonical + nested `.lst` lookup
        let hit = sess.lookup_lst_code("stackable/ade-mana.stk").unwrap();
        assert_eq!(hit.code, 1001);
        assert_eq!(hit.lst_path, "stackable/stackable.lst");
        let nested_hit = sess.lookup_lst_code("etc/randomoption/opt_a.opt").unwrap();
        assert_eq!(nested_hit.code, 5001);
        assert_eq!(nested_hit.lst_path, "etc/randomoption/randomoption.lst");

        // Record original bytes for undo check
        let orig_lst = sess
            .source_clone()
            .unwrap()
            .read()
            .unwrap()
            .read_file("stackable/stackable.lst");
        let orig_lst_kor = sess
            .source_clone()
            .unwrap()
            .read()
            .unwrap()
            .read_file("stackable/stackable.lst.kor");

        // Select file, pin it, add note, and check dirty-draft protection
        let _ = sess.select_file("stackable/ade-mana.stk");
        let _ = sess.set_file_note("stackable/ade-mana.stk", "my note");
        let _ = sess.toggle_pin_path("stackable/ade-mana.stk");

        let dirty_err = sess
            .rename_or_move(
                false,
                "stackable/ade-mana.stk",
                "stackable/1.stk",
                &["stackable/stackable.lst".into()],
                true,
                &["stackable/ade-mana.stk".into()],
            )
            .err()
            .expect("dirty draft should fail");
        assert!(dirty_err.contains("未应用的编辑器草稿"));

        // 2. Rename `stackable/ade-mana.stk` -> `stackable/1.stk` syncing BOTH binary `.lst` files
        let preview = sess
            .preview_rename_or_move(false, "stackable/ade-mana.stk", "stackable/1.stk")
            .unwrap();
        assert!(preview.conflict_error.is_none());
        assert_eq!(preview.lst_files.len(), 2);
        let sync: Vec<String> = preview
            .lst_files
            .iter()
            .map(|f| f.lst_path.clone())
            .collect();
        let out = sess
            .rename_or_move(
                false,
                "stackable/ade-mana.stk",
                "stackable/1.stk",
                &sync,
                true,
                &[],
            )
            .unwrap();
        assert_eq!(
            out.renamed_pairs,
            vec![("stackable/ade-mana.stk".into(), "stackable/1.stk".into())]
        );
        assert!(!sess.is_existing_entry("stackable/ade-mana.stk"));
        assert!(sess.is_existing_entry("stackable/1.stk"));
        assert_eq!(sess.selected_path.as_deref(), Some("stackable/1.stk"));
        assert_eq!(
            sess.annotations.custom_file_note("stackable/1.stk"),
            Some("my note")
        );
        assert!(sess.annotations.is_pinned("stackable/1.stk"));
        let new_hit = sess.lookup_lst_code("stackable/1.stk").unwrap();
        assert_eq!(new_hit.code, 1001);
        assert!(sess.lookup_lst_code("stackable/ade-mana.stk").is_none());

        // Single-step undo must restore old file AND both `.lst` byte-for-byte!
        let undo_target = sess.history.manual_undo_target();
        assert_eq!(undo_target, 0);
        sess.checkout_history(undo_target).unwrap();
        assert!(sess.is_existing_entry("stackable/ade-mana.stk"));
        assert!(!sess.is_existing_entry("stackable/1.stk"));
        assert_eq!(
            sess.lookup_lst_code("stackable/ade-mana.stk")
                .map(|h| h.code),
            Some(1001)
        );
        {
            let src = sess.source_clone().unwrap();
            let guard = src.read().unwrap();
            assert_eq!(guard.read_file("stackable/stackable.lst"), orig_lst);
            assert_eq!(guard.read_file("stackable/stackable.lst.kor"), orig_lst_kor);
        }

        // 3. Create new file in a new virtual subdir + register in `.lst`
        let hint = sess
            .suggest_lst_registration("stackable/custom/elixir.stk")
            .unwrap();
        assert_eq!(hint.lst_path, "stackable/stackable.lst");
        assert_eq!(hint.rel_path, "custom/elixir.stk");
        assert_eq!(hint.suggested_code, 1003);
        sess.create_tree_file(
            "stackable/custom/elixir.stk",
            None,
            Some((&hint.lst_path, hint.suggested_code)),
            &[],
        )
        .unwrap();
        assert_eq!(
            sess.lookup_lst_code("stackable/custom/elixir.stk")
                .map(|h| h.code),
            Some(1003)
        );

        // 4. Clone binary `.img` file preserving exact raw bytes
        sess.clone_tree_file("misc/icon.img", "misc/icon_copy.img", None, &[])
            .unwrap();
        {
            let src = sess.source_clone().unwrap();
            let guard = src.read().unwrap();
            assert_eq!(
                guard.read_file("misc/icon_copy.img"),
                guard.read_file("misc/icon.img")
            );
        }

        // 5. Rename subdirectory `stackable/sub` -> `stackable/sub2` syncing `stackable/stackable.lst`
        let dir_prev = sess
            .preview_rename_or_move(true, "stackable/sub", "stackable/sub2")
            .unwrap();
        assert!(!dir_prev.is_top_level_dir);
        assert_eq!(dir_prev.file_count, 1);
        assert!(
            dir_prev
                .lst_files
                .iter()
                .any(|f| f.lst_path == "stackable/stackable.lst")
        );
        sess.rename_or_move(
            true,
            "stackable/sub",
            "stackable/sub2",
            &["stackable/stackable.lst".into()],
            true,
            &[],
        )
        .unwrap();
        assert_eq!(
            sess.lookup_lst_code("stackable/sub2/potion.stk")
                .map(|h| h.code),
            Some(1002)
        );

        // Top-level directory rename sets warning flag & preserves internal `.lst`
        let top_prev = sess
            .preview_rename_or_move(true, "etc", "etc_renamed")
            .unwrap();
        assert!(top_prev.is_top_level_dir);
        // Internal `etc/randomoption/randomoption.lst` must NOT be scheduled for relative rewrite.
        assert!(
            !top_prev
                .lst_files
                .iter()
                .any(|f| f.lst_path.starts_with("etc/"))
        );

        // 6. Copy directory + 1-step undo
        let before_copy = sess.history.cursor;
        sess.copy_tree_dir("misc", "misc_backup", &[]).unwrap();
        assert!(sess.is_existing_entry("misc_backup/icon.img"));
        assert!(sess.is_existing_entry("misc_backup/icon_copy.img"));
        assert_eq!(sess.history.manual_undo_target(), before_copy);
        sess.checkout_history(before_copy).unwrap();
        assert!(!sess.is_existing_entry("misc_backup/icon.img"));

        // 7. Delete file with `.lst` cleanup + 1-step undo
        let before_del = sess.history.cursor;
        let del_prev = sess
            .preview_delete(false, "stackable/custom/elixir.stk")
            .unwrap();
        assert!(
            del_prev
                .lst_files
                .iter()
                .any(|f| f.lst_path == "stackable/stackable.lst")
        );
        sess.delete_tree_entries(
            false,
            "stackable/custom/elixir.stk",
            &["stackable/stackable.lst".into()],
            &[],
        )
        .unwrap();
        assert!(!sess.is_existing_entry("stackable/custom/elixir.stk"));
        assert!(
            sess.lookup_lst_code("stackable/custom/elixir.stk")
                .is_none()
        );
        assert_eq!(sess.history.manual_undo_target(), before_del);
        sess.checkout_history(before_del).unwrap();
        assert!(sess.is_existing_entry("stackable/custom/elixir.stk"));
        assert_eq!(
            sess.lookup_lst_code("stackable/custom/elixir.stk")
                .map(|h| h.code),
            Some(1003)
        );

        // 8. System file & path validation guards
        let st_del = sess.preview_delete(false, "stringtable.bin").unwrap();
        assert!(st_del.blocked_error.is_some());
        assert!(
            sess.delete_tree_entries(false, "stringtable.bin", &[], &[])
                .is_err()
        );
        assert!(
            sess.create_tree_file("../escape.stk", None, None, &[])
                .is_err()
        );
    }

    #[test]
    fn script_pack_tree_ops_preserve_comments_crlf_and_verified_save() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("legacy.pvf");
        let output = dir.path().join("legacy_out.pvf");
        let orig_lst = concat!(
            "#PVF_File\r\n",
            "// keep this comment\r\n",
            "1001\t`ade-mana.stk`\t// inline comment\r\n",
            "1002\r\n",
            "`sub/hp.stk`\r\n",
        );
        let bytes = synthetic_script_pack_bytes(
            &[
                ("stackable/stackable.lst", orig_lst.as_bytes()),
                ("stackable/ade-mana.stk", b"[name]\r\n`Mana`\r\n"),
                ("stackable/sub/hp.stk", b"[name]\r\n`HP`\r\n"),
            ],
            0x45DF_35AE,
        );
        std::fs::write(&input, &bytes).unwrap();

        let mut sess = WorkspaceSession::new_ephemeral();
        sess.load_source_sync(Source::open(&input, EncodingChoice::Auto).unwrap());
        assert!(sess.source_can_edit_tree);
        assert_eq!(
            sess.lookup_lst_code("stackable/ade-mana.stk")
                .map(|h| h.code),
            Some(1001)
        );
        assert_eq!(
            sess.lookup_lst_code("stackable/sub/hp.stk").map(|h| h.code),
            Some(1002)
        );

        // Rename `ade-mana.stk` -> `1.stk` and verify comments + CRLF are preserved!
        sess.rename_or_move(
            false,
            "stackable/ade-mana.stk",
            "stackable/1.stk",
            &["stackable/stackable.lst".into()],
            true,
            &[],
        )
        .unwrap();
        let patched_lst = String::from_utf8(
            sess.source_clone()
                .unwrap()
                .read()
                .unwrap()
                .read_file("stackable/stackable.lst"),
        )
        .unwrap();
        assert!(patched_lst.contains("// keep this comment\r\n"));
        assert!(patched_lst.contains("1001\t`1.stk`\t// inline comment\r\n"));
        assert!(patched_lst.contains("1002\r\n`sub/hp.stk`\r\n"));

        // Move `stackable/sub/hp.stk` OUT of `stackable/` -> triggers `OutOfScope` removal!
        let oos_prev = sess
            .preview_rename_or_move(false, "stackable/sub/hp.stk", "misc/hp.stk")
            .unwrap();
        assert!(oos_prev.lst_files.iter().any(|f| {
            f.changes
                .iter()
                .any(|c| matches!(c, LstChangeKind::OutOfScope { code: 1002, .. }))
        }));
        sess.rename_or_move(
            false,
            "stackable/sub/hp.stk",
            "misc/hp.stk",
            &["stackable/stackable.lst".into()],
            true,
            &[],
        )
        .unwrap();
        assert!(sess.lookup_lst_code("stackable/sub/hp.stk").is_none());

        // Create new file with `.lst` registration + save_verified_copy + reopen check
        sess.create_tree_file(
            "stackable/new_item.stk",
            None,
            Some(("stackable/stackable.lst", 2000)),
            &[],
        )
        .unwrap();
        sess.save_verified_copy(&output).unwrap();

        let reopened = Source::open(&output, EncodingChoice::Auto).unwrap();
        assert!(reopened.entry_size("stackable/ade-mana.stk").is_none());
        assert_eq!(
            reopened.lookup_lst_code("stackable/1.stk").map(|h| h.code),
            Some(1001)
        );
        assert_eq!(
            reopened
                .lookup_lst_code("stackable/new_item.stk")
                .map(|h| h.code),
            Some(2000)
        );
        assert_eq!(reopened.read_file("misc/hp.stk"), b"[name]\r\n`HP`\r\n");

        // Full undo to 0 restores exact original `.lst` bytes!
        sess.checkout_history(0).unwrap();
        let restored = sess
            .source_clone()
            .unwrap()
            .read()
            .unwrap()
            .read_file("stackable/stackable.lst");
        assert_eq!(restored, orig_lst.as_bytes());
    }

    #[test]
    fn rename_and_delete_undo_redo_restore_annotations_tabs_and_copy_dir_guards() {
        use crate::core::archive::classic::compiler::compile;
        use crate::core::archive::crypto::CLASSIC_XOR_KEY;
        let mut st = StringTable::new(TextEncoding::UTF8);
        let lst = compile(&mut st, "#PVF_File\n100\t`potion.stk`\n200\t`potion.stk`\n").unwrap();
        let st_bytes = st.create_string_table();
        let pack = ClassicPack::from_memory_files(
            b"undo-ann".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("stringtable.bin", &st_bytes),
                ("stackable/stackable.lst", &lst),
                ("stackable/potion.stk", b"[name]\n\t`Potion`\n"),
                ("misc/a.txt", b"hello"),
            ],
        );
        let mut sess = WorkspaceSession::new_ephemeral();
        sess.load_source_sync(Source::Classic(pack));
        sess.select_file("stackable/potion.stk");
        sess.annotations
            .file_notes
            .insert("stackable/potion.stk".into(), "蓝药".into());
        sess.annotations
            .left
            .pinned_paths
            .push("stackable/potion.stk".into());

        // Multi-ID lookup returns all registered codes.
        let hit = sess.lookup_lst_code("stackable/potion.stk").unwrap();
        assert_eq!(hit.all_codes(), vec![100, 200]);

        // Copy dir preview & dirty guard.
        let bad_copy = sess.preview_copy_dir("misc", "misc/sub");
        assert!(bad_copy.conflict_error.is_some());
        let dirty_err = sess
            .copy_tree_dir("misc", "misc_2", &["misc/a.txt".into()])
            .err()
            .expect("dirty draft should block copy_tree_dir");
        assert!(dirty_err.contains("未应用的编辑器草稿"));

        // Rename migrates notes, pins, and open tab; Undo restores them; Redo re-applies them!
        let before = sess.history.cursor;
        sess.rename_or_move(
            false,
            "stackable/potion.stk",
            "stackable/elixir.stk",
            &["stackable/stackable.lst".into()],
            true,
            &[],
        )
        .unwrap();
        let after = sess.history.cursor;
        assert_eq!(sess.selected_path.as_deref(), Some("stackable/elixir.stk"));
        assert_eq!(
            sess.annotations.custom_file_note("stackable/elixir.stk"),
            Some("蓝药")
        );
        assert!(sess.annotations.is_pinned("stackable/elixir.stk"));

        sess.checkout_history(before).unwrap();
        assert_eq!(sess.selected_path.as_deref(), Some("stackable/potion.stk"));
        assert!(sess.open_tabs.contains(&"stackable/potion.stk".to_owned()));
        assert_eq!(
            sess.annotations.custom_file_note("stackable/potion.stk"),
            Some("蓝药")
        );
        assert!(sess.annotations.is_pinned("stackable/potion.stk"));

        sess.checkout_history(after).unwrap();
        assert_eq!(sess.selected_path.as_deref(), Some("stackable/elixir.stk"));
        assert_eq!(
            sess.annotations.custom_file_note("stackable/elixir.stk"),
            Some("蓝药")
        );
        assert!(sess.annotations.is_pinned("stackable/elixir.stk"));
    }

    #[cfg(feature = "gui")]
    #[test]
    #[ignore = "requires local writable PVF files via ARAD_FORGE_NKPI_CORPUS"]
    fn nkpi_corpus_tree_ops_round_trip() {
        use super::super::batch::{Cancellation, DirImport};
        use crate::core::archive::{DecompileMode, Rendered};
        use std::time::Instant;

        let raw = std::env::var_os("ARAD_FORGE_NKPI_CORPUS").expect("set ARAD_FORGE_NKPI_CORPUS");
        let out_parent = std::env::var_os("ARAD_FORGE_CORPUS_OUT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
        std::fs::create_dir_all(&out_parent).unwrap();

        let mut tested = 0usize;
        let mut open_failures = Vec::new();
        const MAX_PAYLOAD_SAMPLES: usize = 2048;
        for path in std::env::split_paths(&raw) {
            let t0 = Instant::now();
            let mut stage_start = t0;
            let label = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("archive");
            let mut stage = |name: &str| {
                let now = Instant::now();
                eprintln!(
                    "[{label}] {name}: {:.2}s",
                    (now - stage_start).as_secs_f64()
                );
                stage_start = now;
            };
            eprintln!("[{label}] opening archive");
            let source = match Source::open(&path, EncodingChoice::Auto) {
                Ok(source) => source,
                Err(error) => {
                    eprintln!("[FAIL] {label}: {error}");
                    open_failures.push(format!("{label}: {error}"));
                    continue;
                }
            };
            stage("open");
            let is_nkpi_like = matches!(&source, Source::Nkpi(_) | Source::Protected(_));
            assert!(
                source.can_edit_tree(),
                "{label}: unsupported tree-edit format {}",
                source.kind_label()
            );
            let kind_label = source.kind_label().to_owned();
            let protected_keys = match &source {
                Source::Protected(p) => {
                    Some((p.segment_keys.clone(), p.config_key, p.key_source.clone()))
                }
                _ => None,
            };
            let orig_count = source.file_count();
            // The save verifier checks every group and row. Bound the additional byte-for-byte
            // spot checks so large archives do not inflate the number of random group reads.
            let sample_stride = orig_count.div_ceil(MAX_PAYLOAD_SAMPLES).max(997);
            let mut delete_target = None;
            let mut clone_src = None;
            let mut replace_target = None;
            let mut sampled = Vec::new();
            let mut row = 0usize;
            source.for_each_path(|p| {
                if delete_target.is_none()
                    && !p.ends_with(".lst")
                    && !p.eq_ignore_ascii_case("stringtable.bin")
                    && source.entry_size(p).is_some_and(|sz| sz > 0 && sz <= 4096)
                {
                    delete_target = Some(p.to_owned());
                }
                if delete_target.as_deref() != Some(p) {
                    if is_nkpi_like
                        && delete_target.is_some()
                        && clone_src.is_none()
                        && source.entry_nkpi_data_type(p) == Some(1)
                        && source.entry_size(p).is_some_and(|sz| sz > 0 && sz <= 16384)
                    {
                        clone_src = Some(p.to_owned());
                    }
                    if replace_target.is_none()
                        && (!is_nkpi_like || source.entry_nkpi_data_type(p) == Some(1))
                        && !p.ends_with(".lst")
                        && p == normalize_rel_path(p)
                        && source
                            .entry_size(p)
                            .is_some_and(|sz| (1..=16384).contains(&sz))
                        && validate_archive_entry_path(p, &source, false).is_ok()
                    {
                        let orig = source.read_file(p);
                        let rendered =
                            source.render_bytes(p, &orig, DecompileMode::NkpiTokens, false);
                        let replacement = match rendered {
                            Rendered::Script { mut text, .. }
                                if source.entry_nkpi_data_type(p) == Some(1) =>
                            {
                                text.push_str("0\t57\n");
                                let mut expected = orig.clone();
                                expected.extend([0, 57, 0, 0, 0]);
                                Some((text.into_bytes(), expected, HistoryKind::ScriptEdit))
                            }
                            Rendered::Text {
                                mut text,
                                lossless: true,
                                note: None,
                            } => {
                                text.push_str("\r\n# corpus review\r\n");
                                source
                                    .encode_entry_text(p, &text, &orig)
                                    .ok()
                                    .map(|expected| {
                                        (text.into_bytes(), expected, HistoryKind::TextEdit)
                                    })
                            }
                            Rendered::Hex
                                if !orig.is_empty()
                                    && !matches!(source.entry_nkpi_data_type(p), Some(1 | 3)) =>
                            {
                                let mut changed = orig.clone();
                                *changed.last_mut().unwrap() ^= 1;
                                Some((changed.clone(), changed, HistoryKind::RawImport))
                            }
                            _ => None,
                        };
                        if let Some((input, expected, kind)) = replacement {
                            replace_target = Some((p.to_owned(), orig, input, expected, kind));
                        }
                    }
                    if row.is_multiple_of(sample_stride) {
                        sampled.push((p.to_owned(), source.read_file(p)));
                    }
                }
                row += 1;
            });
            let delete_target = delete_target.expect("small deletable entry");
            let (replace_target, replace_orig, import_replacement, replace_bytes, replace_kind) =
                replace_target.expect("small editable entry to replace");
            if is_nkpi_like {
                assert!(
                    clone_src.is_some(),
                    "{label}: no type-1 script entry to clone"
                );
            }
            let delete_orig_bytes = source.read_file(&delete_target);
            let clone_orig_bytes = clone_src.as_ref().map(|p| source.read_file(p));
            let clone_dst = clone_src.as_ref().map(|p| {
                let ext = p.rsplit('.').next().unwrap_or("equ");
                format!("arad_forge_test/clone.{ext}")
            });

            stage("sample original");

            let mut session = WorkspaceSession::new_ephemeral();
            session.load_source_sync(source);
            let src = session.source_clone().unwrap();
            stage("initialize workspace");

            let new_txt_path = "arad_forge_test/new.txt";
            let new_txt_bytes: Vec<u8> = if is_nkpi_like {
                [0xFFu8, 0xFE]
                    .into_iter()
                    .chain(
                        "arad-forge corpus test"
                            .encode_utf16()
                            .flat_map(u16::to_le_bytes),
                    )
                    .collect()
            } else {
                b"arad-forge corpus test\r\n".to_vec()
            };

            // 1. Create new text file
            session
                .create_tree_file(new_txt_path, Some(new_txt_bytes.clone()), None, &[])
                .unwrap();
            // 2. Clone type-1 script (NKPI/Protected only)
            if let (Some(c_src), Some(c_dst)) = (&clone_src, &clone_dst) {
                session.clone_tree_file(c_src, c_dst, None, &[]).unwrap();
            }
            // 3. Delete one small existing file
            session
                .delete_tree_entries(false, &delete_target, &[], &[])
                .unwrap();
            stage("create, clone, delete");

            let tmp = tempfile::tempdir_in(&out_parent).unwrap();
            let (import_dir, replace_name) = replace_target
                .rsplit_once('/')
                .unwrap_or(("", &replace_target));
            let replace_file = tmp.path().join(replace_name);
            let import_name = "arad_forge_corpus_import.bin";
            let import_file = tmp.path().join(import_name);
            let import_path = if import_dir.is_empty() {
                import_name.to_owned()
            } else {
                format!("{import_dir}/{import_name}")
            };
            let import_bytes = b"\0\xff\x03arad-forge";
            std::fs::write(&replace_file, &import_replacement).unwrap();
            std::fs::write(&import_file, import_bytes).unwrap();
            let plan = DirImport {
                dir: import_dir.into(),
                files: vec![replace_file, import_file],
            }
            .import(&src, session.history.revision(), &Cancellation::default())
            .unwrap();
            assert_eq!((plan.failed, plan.skipped, plan.rows.len()), (0, 0, 2));
            assert!(
                plan.rows
                    .iter()
                    .any(|row| row.kind == HistoryKind::FileCreate)
            );
            assert!(plan.rows.iter().any(|row| row.kind == replace_kind));
            assert!(src.read().unwrap().entry_size(&import_path).is_none());
            assert_eq!(src.read().unwrap().read_file(&replace_target), replace_orig);
            session
                .commit_batch(plan.batch.unwrap(), "corpus import", HistoryActor::User)
                .unwrap();
            stage("preview and apply mixed import");

            let final_cursor = session.history.cursor;
            // 4. Undo all -> verify restored original state
            session.checkout_history(0).unwrap();
            {
                let g = src.read().unwrap();
                assert!(g.entry_size(new_txt_path).is_none());
                if let Some(c_dst) = &clone_dst {
                    assert!(g.entry_size(c_dst).is_none());
                }
                assert_eq!(g.read_file(&delete_target), delete_orig_bytes);
                assert!(g.entry_size(&import_path).is_none());
                assert_eq!(g.read_file(&replace_target), replace_orig);
            }
            // 5. Redo all -> verify mutations re-applied
            session.checkout_history(final_cursor).unwrap();
            {
                let g = src.read().unwrap();
                assert_eq!(g.read_file(new_txt_path), new_txt_bytes);
                if let (Some(c_dst), Some(c_bytes)) = (&clone_dst, &clone_orig_bytes) {
                    assert_eq!(g.read_file(c_dst), *c_bytes);
                }
                assert!(g.entry_size(&delete_target).is_none());
                assert_eq!(g.read_file(&import_path), import_bytes);
                assert_eq!(g.read_file(&replace_target), replace_bytes);
            }
            let tree = session.tree.as_ref().unwrap();
            assert!(tree.contains_file_or_rooted(new_txt_path));
            assert!(!tree.contains_file_or_rooted(&delete_target));
            if let Some(c_dst) = &clone_dst {
                assert!(tree.contains_file_or_rooted(c_dst));
            }
            stage("undo and redo");

            // 6. Save verified new copy into tempdir and reopen
            let out_pvf = tmp.path().join("roundtrip_out.pvf");
            let t_save = Instant::now();
            let save_summary = session.save_verified_copy(&out_pvf).unwrap();
            drop(src);
            drop(session);
            let save_secs = t_save.elapsed().as_secs_f64();
            stage("save and verify");

            let reopened = if let Some((seg_keys, cfg_key, key_src)) = protected_keys {
                Source::Protected(
                    crate::core::archive::protected::ProtectedArchive::open_with_keys(
                        &out_pvf,
                        seg_keys,
                        cfg_key,
                        key_src,
                        EncodingChoice::Auto,
                    )
                    .unwrap(),
                )
            } else {
                Source::open(&out_pvf, EncodingChoice::Auto).unwrap()
            };
            stage("reopen");

            assert_eq!(reopened.read_file(new_txt_path), new_txt_bytes);
            if let (Some(c_dst), Some(c_bytes)) = (&clone_dst, &clone_orig_bytes) {
                assert_eq!(reopened.read_file(c_dst), *c_bytes);
            }
            assert!(reopened.entry_size(&delete_target).is_none());
            assert_eq!(reopened.read_file(&import_path), import_bytes);
            assert_eq!(reopened.read_file(&replace_target), replace_bytes);
            stage("check changed entries");
            // save_verified_copy already checks every group and row before publishing.
            assert_eq!(
                reopened.file_count(),
                orig_count + 1 + usize::from(is_nkpi_like)
            );
            match &reopened {
                Source::Nkpi(p) => p.check_hash_block_compatible().unwrap(),
                Source::Protected(p) => p.check_hash_block_compatible().unwrap(),
                _ => {}
            }
            stage("compare hash block");
            for (sp, expected) in &sampled {
                if sp == &replace_target {
                    continue;
                }
                assert_eq!(
                    reopened.read_file(sp),
                    *expected,
                    "{label}: untouched sampled entry mismatch: {sp}"
                );
            }
            stage("check untouched entries");
            drop(reopened);
            drop(tmp);
            tested += 1;
            eprintln!(
                "[PASS] {label} ({kind_label}): orig={orig_count} sampled={} save={save_secs:.1}s total={:.1}s | {save_summary}",
                sampled.len(),
                t0.elapsed().as_secs_f64()
            );
        }
        assert!(open_failures.is_empty(), "{}", open_failures.join("\n"));
        assert!(tested > 0, "no tree-editable archives tested in corpus");
    }
}

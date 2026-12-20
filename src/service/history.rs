// SPDX-License-Identifier: GPL-3.0-only
//! Session-level edit history with human-readable PVF value diffs, file/line jump targets,
//! and lossless multi-step rollback/redo (`checkout`).

use std::collections::HashSet;
use std::sync::Arc;

use crate::core::archive::Source;
use crate::core::archive::classic::pack::{PayloadState, RemovedFile};
use crate::core::archive::classic::tables::{StringDelta, StringTable};
use crate::core::archive::jp2006::RemovedLegacyFile;
use crate::core::archive::nkpi::archive::RemovedNkpiFile;
use crate::core::archive::protected::RemovedProtectedFile;
use crate::core::text::truncate_chars;

/// Format-specific directory entry record saved on deletion for lossless undo.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum RemovedRecord {
    Classic(RemovedFile),
    Legacy(RemovedLegacyFile),
    Nkpi(RemovedNkpiFile),
    Protected(RemovedProtectedFile),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum HistoryKind {
    ScriptEdit,
    TextEdit,
    RawImport,
    FileCreate,
    FileDelete,
    BookmarkEdit,
}

impl HistoryKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ScriptEdit => "脚本",
            Self::TextEdit => "文本",
            Self::RawImport => "字节",
            Self::FileCreate => "新建",
            Self::FileDelete => "删除",
            Self::BookmarkEdit => "书签",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum HistoryActor {
    #[default]
    User,
    Ai,
}

impl HistoryActor {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "手动",
            Self::Ai => "AI",
        }
    }

    pub fn is_ai(self) -> bool {
        matches!(self, Self::Ai)
    }
}

/// Exact reversible mutation payload stored per history step.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub enum StepMutation {
    FileBytes {
        before: Option<Vec<u8>>,
        after: Option<Vec<u8>>,
    },
    Annotations {
        before_json: String,
        after_json: String,
    },
}

/// Ordered action emitted by `EditHistory::checkout` to reach a target cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckoutAction {
    WriteFile(String, Vec<u8>),
    WriteFileTyped(String, Vec<u8>, u32),
    RestorePayload(String, Vec<u8>, PayloadState),
    RemoveFile(String),
    RestoreFile(Arc<RemovedRecord>),
    RestoreAnnotations(String),
}

/// Input payload for recording a history step with explicit actor attribution and optional note.
#[derive(Clone, Debug)]
pub struct NewHistoryStep {
    pub path: String,
    pub kind: HistoryKind,
    pub actor: HistoryActor,
    pub summary: String,
    pub note: Option<String>,
    pub line0: usize,
    pub mutation: StepMutation,
}

/// One recorded session mutation with exact before/after payloads for lossless rollback.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct HistoryStep {
    pub id: usize,
    pub path: String,
    pub file_name: String,
    pub kind: HistoryKind,
    pub actor: HistoryActor,
    pub summary: String,
    pub note: Option<String>,
    pub line0: usize,
    // Recovery snapshots share the immutable before/after bytes with history.
    mutation: Arc<StepMutation>,
}

impl HistoryStep {
    pub fn mutation(&self) -> &StepMutation {
        &self.mutation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct Transaction {
    id: u64,
    // A branch can replace the tail with different steps at the same cursors.
    end: usize,
}

/// Reversibly recorded bytes appended to an NKPI / Protected wide string pool (`str_w`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct WidePoolDelta {
    pub(crate) base_len: usize,
    pub(crate) added_bytes: Vec<u8>,
}

impl WidePoolDelta {
    pub(crate) fn crc32(&self) -> u32 {
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&(self.base_len as u64).to_le_bytes());
        hasher.update(&self.added_bytes);
        hasher.finalize()
    }
}

#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
struct StepMetadata {
    transaction: Option<Transaction>,
    strings: Option<Arc<StringDelta>>,
    wide_pool: Option<Arc<WidePoolDelta>>,
    // FileBytes stays available for diffs and plan checks. Only deletions
    // additionally need the original directory record on the undo branch.
    removed: Option<Arc<RemovedRecord>>,
    payload: Option<PayloadState>,
    nkpi_data_type: Option<u32>,
}

/// Linear undo/redo timeline for in-session archive modifications.
#[derive(Clone, Debug, Default)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct EditHistory {
    pub steps: Vec<HistoryStep>,
    /// Number of steps currently active (`0` = original archive state, `steps.len()` = latest).
    pub cursor: usize,
    next_id: usize,
    revision: u64,
    /// One entry per step, including the redo branch. Unmarked steps have no batch ID.
    metadata: Vec<StepMetadata>,
}

impl EditHistory {
    #[cfg(feature = "gui")]
    pub(crate) fn recovery_snapshot(&self) -> Self {
        let mut snapshot = self.clone();
        // Bookmarks are already persisted separately. Remove those actions
        // and retain the transaction boundaries of the surviving file actions.
        let mut positions = Vec::with_capacity(self.steps.len() + 1);
        let mut count = 0;
        positions.push(count);
        for step in &self.steps {
            count += usize::from(matches!(step.mutation(), StepMutation::FileBytes { .. }));
            positions.push(count);
        }
        snapshot.cursor = positions[self.cursor];
        let mut index = 0;
        snapshot.metadata.retain_mut(|m| {
            let retained = positions[index] != positions[index + 1];
            index += 1;
            if let Some(tx) = &mut m.transaction {
                // Editing after a partial rollback can discard the original
                // end of a batch. Keep the batch incomplete after recovery.
                tx.end = positions.get(tx.end).copied().unwrap_or(count + 1);
            }
            retained
        });
        snapshot
            .steps
            .retain(|s| matches!(s.mutation(), StepMutation::FileBytes { .. }));
        snapshot
    }

    #[cfg(feature = "gui")]
    pub(crate) fn prepare_recovery(&mut self, source: &Source) -> Result<usize, String> {
        use crate::core::archive::crypto::normalize_archive_path;

        if self.steps.len() != self.metadata.len()
            || self.cursor > self.steps.len()
            || self.steps.iter().any(|s| {
                s.id == 0
                    || s.id > self.next_id
                    || s.path.is_empty()
                    || s.path.contains('\0')
                    || s.path != normalize_archive_path(&s.path)
                    || !matches!(s.mutation(), StepMutation::FileBytes { .. })
            })
            || self
                .steps
                .windows(2)
                .any(|steps| steps[0].id >= steps[1].id)
            || self.metadata.iter().enumerate().any(|(i, m)| {
                m.transaction
                    .is_some_and(|tx| tx.end <= i || tx.end > self.steps.len() + 1)
            })
        {
            return Err("恢复记录中的编辑历史无效".into());
        }
        for m in &mut self.metadata {
            if let Some(strings) = &mut m.strings {
                let Source::Classic(pack) = source else {
                    return Err("恢复记录中的字符串表与封包格式不匹配".into());
                };
                Arc::make_mut(strings).bind_recovered_version(&pack.strtable)?;
            }
        }
        Ok(std::mem::take(&mut self.cursor))
    }

    pub fn clear(&mut self) {
        self.steps.clear();
        self.metadata.clear();
        self.move_cursor(0);
        self.next_id = 0;
    }

    /// Counts successful history transitions, including an edit followed by undo.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub(crate) fn move_cursor(&mut self, target: usize) {
        self.cursor = target;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor < self.steps.len()
    }

    /// Number of distinct archive files modified in the active prefix `0..cursor`.
    pub fn active_modified_files(&self) -> usize {
        self.steps[..self.cursor]
            .iter()
            .filter(|s| matches!(s.mutation(), StepMutation::FileBytes { .. }))
            .map(|s| s.path.as_str())
            .collect::<HashSet<_>>()
            .len()
    }

    /// Number of active (`0..cursor`) history steps performed by AI.
    pub fn active_ai_steps(&self) -> usize {
        self.steps[..self.cursor]
            .iter()
            .filter(|s| s.actor.is_ai())
            .count()
    }

    /// Whether the most recently applied active step was performed by AI.
    pub fn last_active_is_ai(&self) -> bool {
        self.cursor > 0 && self.steps[self.cursor - 1].actor.is_ai()
    }

    /// Returns the target cursor immediately preceding the latest contiguous block of active
    /// AI steps (`None` if the current latest step was not made by AI).
    pub fn trailing_ai_rollback_target(&self) -> Option<usize> {
        if !self.last_active_is_ai() {
            return None;
        }
        let mut target = self.cursor;
        while target > 0 && self.steps[target - 1].actor.is_ai() {
            target -= 1;
        }
        Some(target)
    }

    /// Groups newly applied AI steps in `start_cursor..self.cursor` after a successful batch.
    /// Empty, mixed-actor, and already marked ranges cannot create or merge transactions.
    pub fn mark_transaction(&mut self, start_cursor: usize) {
        self.mark_actor_transaction(start_cursor, HistoryActor::Ai);
    }

    pub(crate) fn mark_actor_transaction(&mut self, start_cursor: usize, actor: HistoryActor) {
        if start_cursor >= self.cursor {
            return;
        }
        let entries = &mut self.metadata[start_cursor..self.cursor];
        if entries.iter().any(|entry| entry.transaction.is_some())
            || self.steps[start_cursor..self.cursor]
                .iter()
                .any(|s| s.actor != actor)
        {
            return;
        }
        // The final edit's revision is unique even when a branch reuses the same cursors.
        for entry in entries {
            entry.transaction = Some(Transaction {
                id: self.revision,
                end: self.cursor,
            });
        }
    }

    #[cfg(feature = "gui")]
    pub(crate) fn step_transaction(&self, index: usize) -> Option<u64> {
        self.metadata
            .get(index)
            .and_then(|m| m.transaction)
            .map(|tx| tx.id)
    }

    #[cfg(any(feature = "gui", test))]
    pub(crate) fn manual_undo_target(&self) -> usize {
        let mut i = self.cursor.saturating_sub(1);
        if self.cursor > 0
            && self.steps[i].actor == HistoryActor::User
            && let Some(tx) = self.metadata[i].transaction
        {
            while i > 0 && self.metadata[i - 1].transaction == Some(tx) {
                i -= 1;
            }
        }
        i
    }

    #[cfg(feature = "gui")]
    pub(crate) fn manual_redo_target(&self) -> usize {
        let mut i = self.cursor;
        if self
            .steps
            .get(i)
            .is_some_and(|s| s.actor == HistoryActor::User)
            && let Some(tx) = self.metadata[i].transaction
        {
            while self
                .metadata
                .get(i)
                .is_some_and(|m| m.transaction == Some(tx))
            {
                i += 1;
            }
            return i;
        }
        (i + 1).min(self.steps.len())
    }

    /// A partial undo is useful for inspection but must not produce a file
    /// with e.g. a clone and no matching registry update. Also check older
    /// prefixes left behind by a later edit that discarded the redo branch.
    pub(crate) fn ensure_complete_transactions(&self) -> Result<(), String> {
        let active = &self.metadata[..self.cursor];
        for transaction in active.iter().filter_map(|entry| entry.transaction) {
            if active
                .get(transaction.end - 1)
                .and_then(|entry| entry.transaction)
                != Some(transaction)
            {
                return Err("历史中含部分撤销的事务，请完整撤回或重做该批次后再导出或另存".into());
            }
        }
        Ok(())
    }

    pub(crate) fn record_removal(&mut self, index: usize, record: RemovedRecord) {
        self.metadata[index].removed = Some(Arc::new(record));
    }

    pub(crate) fn record_payload(&mut self, payload: Option<PayloadState>) {
        self.metadata[self.cursor - 1].payload = payload;
    }

    pub(crate) fn record_nkpi_data_type(&mut self, data_type: Option<u32>) {
        self.metadata[self.cursor - 1].nkpi_data_type = data_type;
    }

    pub(crate) fn record_strings(&mut self, index: usize, delta: StringDelta) {
        self.metadata[index].strings = Some(Arc::new(delta));
    }

    pub(crate) fn record_wide_pool(&mut self, index: usize, delta: WidePoolDelta) {
        self.metadata[index].wide_pool = Some(Arc::new(delta));
    }

    pub(crate) fn string_delta_crc32(&self, index: usize) -> Option<u32> {
        self.metadata[index]
            .strings
            .as_deref()
            .map(StringDelta::crc32)
            .or_else(|| {
                self.metadata[index]
                    .wide_pool
                    .as_deref()
                    .map(WidePoolDelta::crc32)
            })
    }

    /// Re-appends NKPI / Protected wide-pool deltas when redoing (`target > self.cursor`).
    /// Returns the original `pool_w().len()` if any bytes were appended so the caller can
    /// roll back if the subsequent `restore_entries` fails.
    pub(crate) fn apply_wide_pool_redo(
        &self,
        source: &mut Source,
        target: usize,
    ) -> Result<Option<usize>, String> {
        if target <= self.cursor {
            return Ok(None);
        }
        let deltas: Vec<&WidePoolDelta> = self.metadata[self.cursor..target]
            .iter()
            .filter_map(|entry| entry.wide_pool.as_deref())
            .collect();
        if deltas.is_empty() {
            return Ok(None);
        }
        let orig_len = match source {
            Source::Nkpi(pack) => pack.pool_w().len(),
            Source::Protected(pack) => pack.pool_w().len(),
            _ => return Ok(None),
        };
        for delta in deltas {
            let cur_len = match source {
                Source::Nkpi(pack) => pack.pool_w().len(),
                Source::Protected(pack) => pack.pool_w().len(),
                _ => unreachable!(),
            };
            if cur_len != delta.base_len {
                match source {
                    Source::Nkpi(pack) => pack.rollback_wide_pool(orig_len),
                    Source::Protected(pack) => pack.rollback_wide_pool(orig_len),
                    _ => {}
                }
                return Err("NKPI 宽字符池长度与历史记录不匹配，无法重做".into());
            }
            match source {
                Source::Nkpi(pack) => pack.append_wide_pool_bytes(&delta.added_bytes),
                Source::Protected(pack) => pack.append_wide_pool_bytes(&delta.added_bytes),
                _ => unreachable!(),
            }
        }
        Ok(Some(orig_len))
    }

    /// Validates that NKPI / Protected wide-pool deltas on the undo path (`target < self.cursor`)
    /// match the current tail of `pool_w()`, returning the target length to truncate back to.
    pub(crate) fn validate_wide_pool_undo(
        &self,
        source: &Source,
        target: usize,
    ) -> Result<Option<usize>, String> {
        if target >= self.cursor {
            return Ok(None);
        }
        let pool = match source {
            Source::Nkpi(pack) => pack.pool_w(),
            Source::Protected(pack) => pack.pool_w(),
            _ => return Ok(None),
        };
        let mut expected_len = pool.len();
        let mut rollback_to = None;
        for delta in self.metadata[target..self.cursor]
            .iter()
            .rev()
            .filter_map(|entry| entry.wide_pool.as_deref())
        {
            let Some(delta_end) = delta.base_len.checked_add(delta.added_bytes.len()) else {
                return Err("NKPI 宽字符池历史记录损坏，无法回滚".into());
            };
            if expected_len != delta_end || !pool.range_matches(delta.base_len, &delta.added_bytes)
            {
                return Err("NKPI 宽字符池与历史记录不匹配，无法回滚".into());
            }
            expected_len = delta.base_len;
            rollback_to = Some(delta.base_len);
        }
        Ok(rollback_to)
    }

    pub(crate) fn checkout_strings(
        &self,
        table: &mut StringTable,
        target: usize,
    ) -> Result<(), String> {
        let range = target.min(self.cursor)..target.max(self.cursor);
        table.apply_deltas(
            self.metadata[range]
                .iter()
                .filter_map(|entry| entry.strings.as_deref()),
            target < self.cursor,
        )
    }

    /// While the source is locked, make IDs from the redo branch visible to
    /// historical diffs, without installing its file bytes or moving the cursor.
    pub(crate) fn preview_with_redo<T>(
        &self,
        source: &mut Source,
        render: impl FnOnce(&Source) -> T,
    ) -> Result<T, String> {
        match source {
            Source::Classic(pack) => {
                let deltas = self.metadata[self.cursor..]
                    .iter()
                    .filter_map(|entry| entry.strings.as_deref());
                pack.strtable.apply_deltas(deltas.clone(), false)?;
                let result = render(source);
                if let Source::Classic(pack) = source {
                    pack.strtable.apply_deltas(deltas, true)?;
                }
                Ok(result)
            }
            Source::Nkpi(_) | Source::Protected(_) => {
                let saved_len = self.apply_wide_pool_redo(source, self.steps.len())?;
                let result = render(source);
                if let Some(len) = saved_len {
                    match source {
                        Source::Nkpi(pack) => pack.rollback_wide_pool(len),
                        Source::Protected(pack) => pack.rollback_wide_pool(len),
                        _ => {}
                    }
                }
                Ok(result)
            }
            _ => Ok(render(source)),
        }
    }

    /// Cursor before the latest active AI batch, or before a single unmarked AI edit.
    /// A checkout partway through a batch leaves only its active prefix to roll back.
    pub fn last_transaction_target(&self) -> Option<usize> {
        if !self.last_active_is_ai() {
            return None;
        }
        let mut target = self.cursor - 1;
        if let Some(id) = self.metadata[target].transaction {
            while target > 0
                && self.steps[target - 1].actor.is_ai()
                && self.metadata[target - 1].transaction == Some(id)
            {
                target -= 1;
            }
        }
        Some(target)
    }

    /// Stable ID of the marked AI batch at the cursor, if any. Never skips manual edits.
    pub fn last_transaction_id(&self) -> Option<u64> {
        if !self.last_active_is_ai() {
            return None;
        }
        self.metadata[self.cursor - 1].transaction.map(|txn| txn.id)
    }

    /// Records a new user edit step, discarding any undone future branch beyond `cursor`.
    pub fn push(
        &mut self,
        path: String,
        kind: HistoryKind,
        summary: String,
        line0: usize,
        before_bytes: Vec<u8>,
        after_bytes: Vec<u8>,
    ) {
        self.push_entry(NewHistoryStep {
            path,
            kind,
            actor: HistoryActor::User,
            summary,
            note: None,
            line0,
            mutation: StepMutation::FileBytes {
                before: Some(before_bytes),
                after: Some(after_bytes),
            },
        });
    }

    /// Records a new edit step with explicit actor attribution and optional intent note.
    pub fn push_entry(&mut self, entry: NewHistoryStep) {
        if self.cursor < self.steps.len() {
            self.steps.truncate(self.cursor);
            self.metadata.truncate(self.cursor);
        }
        self.next_id += 1;
        let file_name = entry
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&entry.path)
            .to_owned();
        self.steps.push(HistoryStep {
            id: self.next_id,
            path: entry.path,
            file_name,
            kind: entry.kind,
            actor: entry.actor,
            summary: entry.summary,
            note: entry.note,
            line0: entry.line0,
            mutation: Arc::new(entry.mutation),
        });
        self.metadata.push(StepMetadata::default());
        self.move_cursor(self.steps.len());
    }

    /// Returns the JSON snapshot that current annotations must match before moving
    /// `self.cursor -> target` (the "current side" of the first `Annotations` step traversed),
    /// or `None` if `target` is out of bounds / equal to `cursor` / traverses no annotation step.
    pub fn annotation_baseline(&self, target: usize) -> Option<&str> {
        if target > self.steps.len() || target == self.cursor {
            return None;
        }
        if target < self.cursor {
            for step in self.steps[target..self.cursor].iter().rev() {
                if let StepMutation::Annotations { after_json, .. } = step.mutation() {
                    return Some(after_json.as_str());
                }
            }
        } else {
            for step in &self.steps[self.cursor..target] {
                if let StepMutation::Annotations { before_json, .. } = step.mutation() {
                    return Some(before_json.as_str());
                }
            }
        }
        None
    }

    /// Computes the ordered `CheckoutAction`s required to move from `self.cursor` to `target`,
    /// updating `self.cursor`. Returns `None` if `target` is out of bounds or equals `cursor`.
    pub fn checkout(&mut self, target: usize) -> Option<Vec<CheckoutAction>> {
        let actions = self.checkout_actions(target)?;
        self.move_cursor(target);
        Some(actions)
    }

    pub(crate) fn checkout_actions(&self, target: usize) -> Option<Vec<CheckoutAction>> {
        if target > self.steps.len() || target == self.cursor {
            return None;
        }
        let mut actions = Vec::new();
        if target < self.cursor {
            for index in (target..self.cursor).rev() {
                if let Some(record) = &self.metadata[index].removed {
                    actions.push(CheckoutAction::RestoreFile(Arc::clone(record)));
                    continue;
                }
                let step = &self.steps[index];
                match step.mutation() {
                    StepMutation::FileBytes {
                        before: Some(b), ..
                    } => {
                        actions.push(match self.metadata[index].payload {
                            Some(state) => {
                                CheckoutAction::RestorePayload(step.path.clone(), b.clone(), state)
                            }
                            None => CheckoutAction::WriteFile(step.path.clone(), b.clone()),
                        });
                    }
                    StepMutation::FileBytes { before: None, .. } => {
                        actions.push(CheckoutAction::RemoveFile(step.path.clone()));
                    }
                    StepMutation::Annotations { before_json, .. } => {
                        actions.push(CheckoutAction::RestoreAnnotations(before_json.clone()));
                    }
                }
            }
        } else {
            for index in self.cursor..target {
                let step = &self.steps[index];
                match step.mutation() {
                    StepMutation::FileBytes { after: Some(a), .. } => {
                        actions.push(match self.metadata[index].nkpi_data_type {
                            Some(dt) => {
                                CheckoutAction::WriteFileTyped(step.path.clone(), a.clone(), dt)
                            }
                            None => CheckoutAction::WriteFile(step.path.clone(), a.clone()),
                        });
                    }
                    StepMutation::FileBytes { after: None, .. } => {
                        actions.push(CheckoutAction::RemoveFile(step.path.clone()));
                    }
                    StepMutation::Annotations { after_json, .. } => {
                        actions.push(CheckoutAction::RestoreAnnotations(after_json.clone()));
                    }
                }
            }
        }
        Some(actions)
    }
}

/// Compares `before` and `after` script/text content and produces a concise, human-readable
/// change summary (e.g. `[price] 21700 → 50000` or `[HP MAX] 100 → 250 等 3 处`) plus the
/// 0-based line number of the first modification for jump-to-change navigation.
pub fn summarize_text_diff(before: &str, after: &str) -> (String, usize) {
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();

    if old_lines == new_lines {
        return ("重新保存（内容未变）".into(), 0);
    }

    // Find common prefix and common suffix lengths.
    let min_len = old_lines.len().min(new_lines.len());
    let mut prefix = 0usize;
    while prefix < min_len && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    let first_line = prefix.min(new_lines.len().saturating_sub(1));

    // Count line-level changes when line counts match, otherwise summarize span delta.
    if old_lines.len() == new_lines.len() {
        let mut changed_indices = Vec::new();
        for i in prefix..(old_lines.len() - suffix) {
            if old_lines[i] != new_lines[i] {
                changed_indices.push(i);
            }
        }
        if let Some(&idx) = changed_indices.first() {
            let single = describe_line_change(&old_lines, &new_lines, idx);
            let total = changed_indices.len();
            let summary = if total > 1 {
                format!("{single} 等 {total} 处")
            } else {
                single
            };
            return (summary, idx);
        }
    }

    let ctx_tag = nearest_tag_header(&new_lines, first_line)
        .or_else(|| nearest_tag_header(&old_lines, prefix.min(old_lines.len().saturating_sub(1))));

    if old_mid.is_empty() && !new_mid.is_empty() {
        let label = if let Some(tag) = ctx_tag {
            format!("{tag} 新增 {} 行", new_mid.len())
        } else {
            format!("新增 {} 行", new_mid.len())
        };
        return (label, first_line);
    }
    if new_mid.is_empty() && !old_mid.is_empty() {
        let label = if let Some(tag) = ctx_tag {
            format!("{tag} 删除 {} 行", old_mid.len())
        } else {
            format!("删除 {} 行", old_mid.len())
        };
        return (label, first_line);
    }

    let delta = format!("+{} / -{} 行", new_mid.len(), old_mid.len());
    let label = if let Some(tag) = ctx_tag {
        format!("{tag} {delta}")
    } else {
        format!("修改 {delta}")
    };
    (label, first_line)
}

fn describe_line_change(old_lines: &[&str], new_lines: &[&str], idx: usize) -> String {
    let old_t = old_lines[idx].trim();
    let new_t = new_lines[idx].trim();

    // Case 1: Same leading `[tag]` on the modified line: `[price] 21700` -> `[price] 50000`
    if let (Some((otag, oval)), Some((ntag, nval))) =
        (split_leading_tag(old_t), split_leading_tag(new_t))
        && otag.eq_ignore_ascii_case(ntag)
    {
        return format!(
            "{ntag} {} → {}",
            truncate_chars(oval, 18),
            truncate_chars(nval, 18)
        );
    }

    // Case 2: Value line underneath an enclosing `[tag]` header
    let old_val = truncate_chars(old_t, 18);
    let new_val = truncate_chars(new_t, 18);
    if let Some(tag) = nearest_tag_header(new_lines, idx) {
        return format!("{tag} {old_val} → {new_val}");
    }

    format!("L{} {old_val} → {new_val}", idx + 1)
}

fn split_leading_tag(trimmed: &str) -> Option<(&str, &str)> {
    if !trimmed.starts_with('[') {
        return None;
    }
    let close = trimmed.find(']')?;
    if !(2..=64).contains(&close) {
        return None;
    }
    let tag = &trimmed[..=close];
    let rest = trimmed[close + 1..].trim();
    if rest.is_empty() {
        None
    } else {
        Some((tag, rest))
    }
}

fn nearest_tag_header<'a>(lines: &[&'a str], from_line: usize) -> Option<&'a str> {
    if lines.is_empty() {
        return None;
    }
    let start = from_line.min(lines.len() - 1);
    let min_i = start.saturating_sub(12);
    for i in (min_i..=start).rev() {
        let t = lines[i].trim();
        if t.starts_with('[')
            && !t.starts_with("[/")
            && let Some(close) = t.find(']')
            && (2..=64).contains(&close)
        {
            return Some(&t[..=close]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(history: &mut EditHistory, actor: HistoryActor) {
        history.push_entry(NewHistoryStep {
            path: "a.txt".into(),
            kind: HistoryKind::TextEdit,
            actor,
            summary: "edit".into(),
            note: None,
            line0: 0,
            mutation: StepMutation::FileBytes {
                before: Some(vec![0]),
                after: Some(vec![1]),
            },
        });
    }

    #[test]
    fn consecutive_batches_stay_distinct_across_checkout_and_redo() {
        let mut h = EditHistory::default();
        push(&mut h, HistoryActor::Ai);
        push(&mut h, HistoryActor::Ai);
        h.mark_transaction(0);
        let first = h.last_transaction_id().unwrap();
        push(&mut h, HistoryActor::Ai);
        push(&mut h, HistoryActor::Ai);
        h.mark_transaction(2);
        let second = h.last_transaction_id().unwrap();
        assert_ne!(first, second);
        assert_eq!(h.trailing_ai_rollback_target(), Some(0));
        assert_eq!(h.last_transaction_target(), Some(2));

        assert_eq!(h.checkout(2).unwrap().len(), 2);
        assert_eq!(h.last_transaction_target(), Some(0));
        assert_eq!(h.last_transaction_id(), Some(first));
        h.checkout(0).unwrap();
        assert_eq!(h.last_transaction_target(), None);
        assert_eq!(h.last_transaction_id(), None);
        for cursor in [3, 4] {
            h.checkout(cursor).unwrap();
            assert_eq!(h.last_transaction_target(), Some(2));
            assert_eq!(h.last_transaction_id(), Some(second));
        }
    }

    #[test]
    fn invalid_marks_do_not_merge_edits_or_cross_manual_steps() {
        let mut h = EditHistory::default();
        push(&mut h, HistoryActor::Ai);
        push(&mut h, HistoryActor::User);
        push(&mut h, HistoryActor::Ai);
        push(&mut h, HistoryActor::Ai);
        h.mark_transaction(0);
        h.mark_transaction(h.cursor);
        h.mark_transaction(usize::MAX);
        assert_eq!(h.last_transaction_target(), Some(3));
        assert_eq!(h.last_transaction_id(), None);

        h.mark_transaction(2);
        let id = h.last_transaction_id().unwrap();
        push(&mut h, HistoryActor::Ai);
        h.mark_transaction(2);
        assert_eq!(h.last_transaction_target(), Some(4));
        assert_eq!(h.last_transaction_id(), None);
        h.checkout(4).unwrap();
        assert_eq!(h.last_transaction_id(), Some(id));
        assert_eq!(h.last_transaction_target(), Some(2));
        h.checkout(2).unwrap();
        assert_eq!(h.last_transaction_target(), None);
        assert_eq!(h.last_transaction_id(), None);
    }

    #[test]
    fn branching_keeps_only_the_surviving_batch_prefix_and_clear_drops_it() {
        let mut h = EditHistory::default();
        push(&mut h, HistoryActor::Ai);
        push(&mut h, HistoryActor::Ai);
        h.mark_transaction(0);
        let original = h.last_transaction_id().unwrap();
        h.ensure_complete_transactions().unwrap();
        h.checkout(1).unwrap();
        h.ensure_complete_transactions().unwrap_err();
        push(&mut h, HistoryActor::Ai);
        assert!(!h.can_redo());
        assert_eq!(h.last_transaction_id(), None);
        assert_eq!(h.last_transaction_target(), Some(1));
        h.mark_transaction(1);
        let replacement = h.last_transaction_id().unwrap();
        assert_ne!(original, replacement);
        h.ensure_complete_transactions().unwrap_err();
        assert_eq!(h.last_transaction_target(), Some(1));
        h.checkout(1).unwrap();
        assert_eq!(h.last_transaction_id(), Some(original));
        assert_eq!(h.last_transaction_target(), Some(0));

        h.clear();
        assert_eq!(h.last_transaction_target(), None);
        assert_eq!(h.last_transaction_id(), None);
        push(&mut h, HistoryActor::Ai);
        assert_eq!(h.last_transaction_id(), None);
        h.mark_transaction(0);
        assert_ne!(h.last_transaction_id().unwrap(), original);
    }
}

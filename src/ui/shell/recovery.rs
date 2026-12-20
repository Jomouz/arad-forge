// SPDX-License-Identifier: GPL-3.0-only
//! Local crash recovery for the open source. Replays history into an isolated
//! source and only installs the result after the input fingerprint matches.

use std::{
    fs::{self, File, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, BufReader, BufWriter, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, TryLockError, mpsc},
    time::{Duration, Instant},
};

use cpui::{Ui, Window};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};

use super::{AradForgeApp, ArchiveDropApproval, session_guard::Checkpoint};
use crate::{
    core::{archive::Source, text::app_config_dir},
    service::{EditHistory, OpenedArchive, WorkspaceSession, encoding_choice_from_idx},
    ui::views::{game_data::RecoveredForms, workspace::RecoveredDraft},
};

const VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 512 * 1024 * 1024;
const INTERVAL: Duration = Duration::from_millis(750);
const DIALOG: &str = "workspace-recovery";

#[derive(Serialize, Deserialize)]
struct Record {
    version: u32,
    source: PathBuf,
    encoding: usize,
    fingerprint: String,
    history: Arc<EditHistory>,
    saved: Checkpoint,
    drafts: Vec<RecoveredDraft>,
    forms: RecoveredForms,
}

struct Journal {
    source: PathBuf,
    path: PathBuf,
    generation: Mutex<u64>,
    fingerprint: Mutex<Option<(usize, String)>>,
}

impl Journal {
    fn open(root: &Path, source: &Path) -> io::Result<(Self, File)> {
        let source = source.canonicalize()?;
        let bytes = source.as_os_str().as_encoded_bytes();
        let mut path_hash = rustc_hash::FxHasher::default();
        bytes.hash(&mut path_hash);
        let key = format!("{:016x}-{:08x}", path_hash.finish(), crc32fast::hash(bytes));
        fs::create_dir_all(root)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(format!("{key}.lock")))?;
        lock.try_lock().map_err(io::Error::from)?;
        Ok((
            Self {
                source,
                path: root.join(format!("{key}.json.gz")),
                generation: Mutex::new(0),
                fingerprint: Mutex::new(None),
            },
            lock,
        ))
    }

    fn clear(&self) -> io::Result<()> {
        let mut generation = self.generation.lock().unwrap_or_else(|e| e.into_inner());
        *generation += 1;
        match fs::remove_file(&self.path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn generation(&self) -> u64 {
        *self.generation.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self, record: &Record, generation: u64) -> io::Result<()> {
        if self.generation() != generation {
            return Ok(());
        }
        let mut temporary = tempfile::NamedTempFile::new_in(
            self.path.parent().ok_or(io::ErrorKind::InvalidInput)?,
        )?;
        let output = BufWriter::new(temporary.as_file_mut());
        let mut output = GzEncoder::new(output, Compression::fast());
        let mut limited = LimitedWrite(&mut output, MAX_RECORD_BYTES);
        serde_json::to_writer(&mut limited, record).map_err(io::Error::other)?;
        output.finish()?.flush()?;
        temporary.as_file().sync_all()?;
        let live = self.generation.lock().unwrap_or_else(|e| e.into_inner());
        if *live == generation {
            temporary.persist(&self.path).map_err(|e| e.error)?;
        }
        Ok(())
    }

    fn read(&self) -> Result<Record, String> {
        let file = File::open(&self.path).map_err(|e| e.to_string())?;
        let mut limited = GzDecoder::new(file).take(MAX_RECORD_BYTES + 1);
        let record: Record =
            serde_json::from_reader(BufReader::new(&mut limited)).map_err(|e| e.to_string())?;
        if limited.limit() == 0 || record.version != VERSION || record.source != self.source {
            return Err("恢复记录的格式、大小或源路径无效".into());
        }
        Ok(record)
    }

    fn restore(&self) -> Result<Restored, String> {
        let record = self.read()?;
        let started = Instant::now();
        let source = Source::open(&self.source, encoding_choice_from_idx(record.encoding))?;
        if source.plan_fingerprint()? != record.fingerprint {
            return Err("源包或对照目录已改变。恢复记录已保留，请使用原始版本重试".into());
        }
        let (source, history) =
            WorkspaceSession::replay_recovery(source, Arc::unwrap_or_clone(record.history))?;
        let mut game_data = crate::ui::views::game_data::GameDataUi::default();
        let mut staged = WorkspaceSession::new_ephemeral();
        // Form reconstruction needs the recovered archive's codec and rows.
        staged.install_recovery_source(source);
        game_data.restore_forms(&staged, record.forms)?;
        let source = staged.take_recovery_source()?;
        Ok(Restored {
            opened: Box::new(OpenedArchive::index(source, started, Duration::ZERO, None)),
            history,
            saved: record.saved,
            drafts: record.drafts,
            game_data,
            encoding: record.encoding,
        })
    }
}

struct LimitedWrite<W>(W, u64);

impl<W: Write> Write for LimitedWrite<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.1 {
            return Err(io::Error::other("恢复记录超过大小上限"));
        }
        let written = self.0.write(bytes)?;
        self.1 -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

struct Restored {
    opened: Box<OpenedArchive>,
    history: EditHistory,
    saved: Checkpoint,
    drafts: Vec<RecoveredDraft>,
    game_data: crate::ui::views::game_data::GameDataUi,
    encoding: usize,
}

struct PendingWrite {
    generation: u64,
    reply: mpsc::Receiver<Result<(), String>>,
}

#[derive(Default)]
pub(super) struct Recovery {
    root: Option<PathBuf>,
    journal: Option<Arc<Journal>>,
    lock: Option<File>,
    pending: bool,
    last: Option<ArchiveDropApproval>,
    history: Option<(u64, Arc<EditHistory>)>,
    last_write: Option<Instant>,
    writer: Option<PendingWrite>,
    restoring: Option<(
        ArchiveDropApproval,
        mpsc::Receiver<Result<Restored, String>>,
    )>,
    error: Option<String>,
    writing_failed: bool,
}

impl Recovery {
    pub(super) fn finish(&mut self) -> io::Result<()> {
        let result = match self.journal.take() {
            Some(journal) if !self.pending => journal.clear(),
            _ => Ok(()),
        };
        let root = self.root.take();
        *self = Self {
            root,
            ..Self::default()
        };
        result
    }

    pub(super) fn has_pending_record(&self) -> bool {
        self.pending
    }

    pub(super) fn invalidate_checkpoint(&mut self) {
        self.last = None;
        self.last_write = None;
    }

    pub(super) fn production(enabled: bool) -> Self {
        Self {
            root: enabled
                .then(app_config_dir)
                .flatten()
                .map(|p| p.join("recovery")),
            ..Self::default()
        }
    }
}

fn spawn_recovery<T: Send + 'static>(
    ui: &Ui<'_>,
    name: &'static str,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<mpsc::Receiver<Result<T, String>>, String> {
    let (sender, reply) = mpsc::channel();
    let waker = ui.waker();
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(work))
                .unwrap_or_else(|_| Err("恢复任务已中断".into()));
            let _ = sender.send(result);
            waker.wake();
        })
        .map_err(|error| error.to_string())?;
    Ok(reply)
}

impl AradForgeApp {
    pub(crate) fn has_pending_recovery(&self) -> bool {
        self.recovery.has_pending_record()
    }

    pub(super) fn begin_recovery(&mut self, ui: &mut Ui<'_>) {
        let (Some(root), Some(path)) = (&self.recovery.root, self.session.source_path()) else {
            return;
        };
        if !self.session.source_can_edit {
            return;
        }
        match Journal::open(root, &path) {
            Ok((journal, lock)) => {
                self.recovery.pending = journal.path.exists();
                self.recovery.journal = Some(Arc::new(journal));
                self.recovery.lock = Some(lock);
                if self.recovery.pending {
                    ui.open_dialog(DIALOG);
                }
            }
            Err(error) => {
                ui.toast(format!("本地恢复暂不可用：{error}"));
            }
        }
    }

    pub(super) fn finish_recovery(&mut self, ui: &mut Ui<'_>) {
        if let Err(error) = self.recovery.finish() {
            ui.toast(format!("无法清除本地恢复记录：{error}"));
        }
        ui.close_dialog(DIALOG);
    }

    pub(super) fn tick_recovery(&mut self, ui: &mut Ui<'_>) {
        if self.recovery.pending {
            return;
        }
        let Some(journal) = self.recovery.journal.clone() else {
            return;
        };
        let dirty = self.has_unsaved_archive_changes() || self.has_drafts();
        // A save or discard can make the record obsolete while its writer
        // is still compressing. Cancel publication but keep polling the writer.
        if !dirty && (self.recovery.last.take().is_some() || self.recovery.history.is_some()) {
            self.recovery.history = None;
            self.recovery.last_write = None;
            self.recovery.writing_failed = false;
            if let Err(error) = journal.clear() {
                ui.toast(format!("无法清除本地恢复记录：{error}"));
            }
        }
        if let Some(writer) = &self.recovery.writer {
            match writer.reply.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return,
                result => {
                    let current = writer.generation == journal.generation();
                    self.recovery.writer = None;
                    if current
                        && let Err(error) =
                            result.unwrap_or_else(|_| Err("恢复记录写入已中断".into()))
                    {
                        if !self.recovery.writing_failed {
                            ui.toast(format!("本地恢复记录写入失败：{error}"));
                        }
                        self.recovery.writing_failed = true;
                        self.recovery.last = None;
                        ui.request_repaint_after(Duration::from_secs(5));
                        self.recovery.last_write = Some(Instant::now() + Duration::from_secs(4));
                        return;
                    }
                    self.recovery.writing_failed = false;
                }
            }
        }
        if !dirty {
            return;
        }
        let approval = self.archive_drop_approval();
        if self.recovery.last.as_ref() == Some(&approval) {
            return;
        }
        let now = Instant::now();
        if let Some(deadline) = self.recovery.last_write.map(|t| t + INTERVAL)
            && deadline > now
            && (self.recovery.writing_failed
                || self
                    .recovery
                    .history
                    .as_ref()
                    .is_some_and(|(r, _)| *r == self.session.history.revision()))
        {
            ui.request_repaint_after(deadline - now);
            return;
        }
        let Some(source) = self.session.source_clone() else {
            return;
        };
        let fingerprint_input = match source.try_read() {
            Ok(source) => source.fingerprint_input(),
            Err(TryLockError::WouldBlock) => {
                ui.request_repaint_after(INTERVAL);
                return;
            }
            Err(TryLockError::Poisoned(_)) => Err("封包不可用".into()),
        };
        let encoding = self.session.encoding_idx;
        let revision = self.session.history.revision();
        let snapshot = match self.recovery.history.take() {
            Some((r, history)) if r == revision => (r, history),
            _ => (revision, Arc::new(self.session.history.recovery_snapshot())),
        };
        let (_, history) = self.recovery.history.insert(snapshot);
        let mut record = Record {
            version: VERSION,
            source: journal.source.clone(),
            encoding,
            fingerprint: String::new(),
            history: Arc::clone(history),
            saved: self.guard.saved.clone(),
            drafts: self.recovery_drafts(),
            forms: self.game_data.recovery_forms(),
        };
        let generation = journal.generation();
        match spawn_recovery(ui, "arad-write-recovery", move || {
            if journal.generation() != generation {
                return Ok(());
            }
            let mut cache = journal
                .fingerprint
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            record.fingerprint = match cache.as_ref() {
                Some((idx, fingerprint)) if *idx == encoding => fingerprint.clone(),
                _ => {
                    let fingerprint = fingerprint_input?.compute();
                    *cache = Some((encoding, fingerprint.clone()));
                    fingerprint
                }
            };
            drop(cache);
            journal
                .write(&record, generation)
                .map_err(|e| e.to_string())
        }) {
            Ok(reply) => {
                self.recovery.writer = Some(PendingWrite { generation, reply });
                self.recovery.last = Some(approval);
                self.recovery.last_write = Some(now);
            }
            Err(error) => {
                if !self.recovery.writing_failed {
                    ui.toast(format!("无法启动恢复记录写入：{error}"));
                }
                self.recovery.writing_failed = true;
                self.recovery.last_write = Some(now + Duration::from_secs(4));
                ui.request_repaint_after(Duration::from_secs(5));
            }
        }
    }

    pub(super) fn render_recovery(&mut self, ui: &mut Ui<'_>) {
        if !self.recovery.pending {
            return;
        }
        if let Some((approval, receiver)) = &self.recovery.restoring {
            let result = match receiver.try_recv() {
                Err(mpsc::TryRecvError::Empty) => None,
                received => Some(received.unwrap_or_else(|_| Err("恢复任务已中断".into()))),
            };
            if let Some(result) = result {
                let unchanged = self.archive_drop_still_approved(approval);
                self.recovery.restoring = None;
                match result {
                    Ok(restored) if unchanged => {
                        self.session.encoding_idx = restored.encoding;
                        self.install_recovered_archive(ui, restored.opened);
                        self.session.history = restored.history;
                        self.guard.saved = restored.saved;
                        let show_form = restored.drafts.is_empty();
                        self.install_recovery_drafts(restored.drafts);
                        self.game_data = restored.game_data;
                        if show_form {
                            self.game_data.focus_recovered_form();
                        }
                        self.recovery.pending = false;
                        self.recovery.error = None;
                        ui.close_dialog(DIALOG);
                        ui.toast("已恢复上次的修改");
                        return;
                    }
                    Ok(_) => {
                        self.recovery.error =
                            Some("当前封包又有了改动。恢复记录还在，可以重新打开封包再试。".into())
                    }
                    Err(error) => self.recovery.error = Some(error),
                }
            }
        }
        let busy = self.recovery.restoring.is_some();
        let can_restore = !busy && !self.has_drafts() && !self.has_unsaved_archive_changes();
        let (recover, later, discard) = ui
            .dialog(DIALOG)
            .title("要恢复上次的修改吗？")
            .children(|ui| {
                if let Some(error) = &self.recovery.error {
                    ui.text(error).w_fill();
                }
                ui.flow().w_fill().gap(8).justify_end().children(|ui| {
                    let later = ui
                        .button("保留记录并关闭")
                        .outline()
                        .disabled(!can_restore)
                        .clicked();
                    let discard = ui.button("删除记录").danger().disabled(busy).clicked();
                    let recover = ui
                        .button(if busy { "正在恢复…" } else { "恢复" })
                        .primary()
                        .disabled(!can_restore)
                        .clicked();
                    (recover, later, discard)
                })
            })
            .unwrap_or_default();
        let Some(journal) = self.recovery.journal.clone() else {
            return;
        };
        if recover {
            match spawn_recovery(ui, "arad-restore-workspace", move || journal.restore()) {
                Ok(reply) => self.recovery.restoring = Some((self.archive_drop_approval(), reply)),
                Err(error) => self.recovery.error = Some(error),
            }
        } else if discard {
            match journal.clear() {
                Ok(()) => {
                    self.recovery.pending = false;
                    ui.close_dialog(DIALOG);
                }
                Err(error) => self.recovery.error = Some(error.to_string()),
            }
        } else if can_restore && (later || ui.dialog_dismissed(DIALOG)) {
            self.discard_session(ui);
            ui.toast("下次打开这个封包时仍可恢复");
        } else if !ui.is_dialog_open(DIALOG) && ui.window() == Window::MAIN {
            ui.open_dialog(DIALOG);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        archive::classic::{ClassicPack, compiler::compile, tables::StringTable},
        archive::crypto::CLASSIC_XOR_KEY,
        text::{EncodingChoice, TextEncoding},
    };
    use crate::service::{HistoryKind, UserPrefs};

    #[test]
    fn recovery_actions_fit_a_narrow_window_with_large_text() {
        use cpui::{Context, Offscreen, TextScale, Theme};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.pvf");
        ClassicPack::from_memory_files(
            b"recovery".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[("note.txt", b"before")],
        )
        .save(&source, &Default::default())
        .unwrap();
        let root = dir.path().join("records");
        let (journal, lock) = Journal::open(&root, &source).unwrap();
        File::create(journal.path).unwrap();
        drop(lock);

        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.recovery.root = Some(root);
        app.queue_initial_open(source);
        let mut ctx = Context::new(app.current_cpui_theme());
        let mut surface = Offscreen::new(360.0, 540.0, 1.5).unwrap();
        ctx.frame(&mut surface, &mut app);
        ctx.set_theme(Theme {
            motion: 0.0,
            ..app.current_cpui_theme()
        });
        ctx.set_text_scale(TextScale::Fixed(1.25));
        let started = Instant::now();
        let panel = loop {
            ctx.frame(&mut surface, &mut app);
            if let Some(panel) = ctx.accessibility().nodes.iter().find_map(|(_, node)| {
                (node.is_modal() && node.label() == Some("要恢复上次的修改吗？"))
                    .then(|| node.bounds())
                    .flatten()
            }) {
                break panel;
            }
            assert!(started.elapsed() < Duration::from_secs(8));
            std::thread::sleep(Duration::from_millis(5));
        };
        for label in ["恢复", "保留记录并关闭", "删除记录"] {
            let rect = ctx
                .accessibility()
                .nodes
                .iter()
                .find_map(|(_, node)| {
                    (node.label() == Some(label))
                        .then(|| node.bounds())
                        .flatten()
                })
                .unwrap_or_else(|| panic!("missing {label}"));
            assert!(
                rect.x0 >= panel.x0
                    && rect.y0 >= panel.y0
                    && rect.x1 <= panel.x1
                    && rect.y1 <= panel.y1,
                "{label}: {rect:?} outside {panel:?}"
            );
        }
    }

    #[test]
    fn recovery_keeps_an_incomplete_batch_blocked_after_the_redo_branch_is_lost() {
        let mut history = EditHistory::default();
        for value in 1..=4 {
            history.push(
                "note.txt".into(),
                HistoryKind::TextEdit,
                "test edit".into(),
                0,
                vec![b'0' + value - 1],
                vec![b'0' + value],
            );
        }
        history.mark_actor_transaction(0, crate::service::history::HistoryActor::User);
        history.move_cursor(1);
        history.push(
            "note.txt".into(),
            HistoryKind::TextEdit,
            "branch edit".into(),
            0,
            b"1".to_vec(),
            b"9".to_vec(),
        );
        assert!(history.ensure_complete_transactions().is_err());
        let source = Source::Classic(ClassicPack::from_memory_files(
            b"recovery".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[("note.txt", b"0")],
        ));
        let (source, restored) =
            WorkspaceSession::replay_recovery(source, history.recovery_snapshot()).unwrap();
        assert_eq!(source.read_file("note.txt"), b"9");
        assert!(restored.ensure_complete_transactions().is_err());
    }

    #[test]
    fn recovery_roundtrips_classic_history_strings_tree_and_dirty_text() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("source.pvf");
        let mut strings = StringTable::new(TextEncoding::UTF8);
        let script = "#PVF_File\n[name]\n`before`\n";
        let raw = compile(&mut strings, script).unwrap();
        let table = strings.create_string_table();
        ClassicPack::from_memory_files(
            b"recovery".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("stringtable.bin", &table),
                ("etc/a.etc", &raw),
                ("etc/b.txt", b"second"),
            ],
        )
        .save(&path, &Default::default())
        .unwrap();
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        let source = Source::open(&path, EncodingChoice::Auto).unwrap();
        let fingerprint = source.plan_fingerprint().unwrap();
        app.load_source_sync(source);
        app.select_file("etc/a.etc");
        let edit = app.editor.text().replace("before", "added");
        assert!(matches!(
            app.session.apply_edit(&edit),
            crate::service::EditOutcome::Applied { .. }
        ));
        app.refresh_selected_file();
        app.session
            .create_tree_file("etc/new.txt", None, None, &[])
            .unwrap();
        app.session
            .delete_tree_entries(false, "etc/b.txt", &[], &[])
            .unwrap();
        app.select_file("etc/a.etc");
        app.editor.replace_all_text("bad syntax `", 1);
        app.track_editor_edits();

        let root = temp.path().join("recovery");
        let (journal, lock) = Journal::open(&root, &path).unwrap();
        assert!(Journal::open(&root, &path).is_err());
        let record = Record {
            version: VERSION,
            source: journal.source.clone(),
            encoding: 0,
            fingerprint,
            history: Arc::new(app.session.history.recovery_snapshot()),
            saved: Checkpoint::default(),
            drafts: app.recovery_drafts(),
            forms: app.game_data.recovery_forms(),
        };
        journal.write(&record, 0).unwrap();
        drop(lock);
        drop(app);
        let (journal, _lock) = Journal::open(&root, &path).unwrap();
        let restored = journal.restore().unwrap();
        assert_eq!(restored.history.cursor, 3);
        assert_eq!(restored.history.steps[2].kind, HistoryKind::FileDelete);
        assert!(restored.opened.source.entry_size("etc/b.txt").is_none());
        assert!(restored.opened.source.entry_size("etc/new.txt").is_some());
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.load_source_sync(restored.opened.source);
        app.session.history = restored.history;
        app.session.checkout_history(0).unwrap();
        assert!(app.session.is_existing_entry("etc/b.txt"));
        assert!(!app.session.is_existing_entry("etc/new.txt"));
        app.session.checkout_history(3).unwrap();
        app.install_recovery_drafts(restored.drafts);
        assert_eq!(app.editor.text(), "bad syntax `");
        assert!(app.editor.is_dirty());
        journal.clear().unwrap();
        journal.write(&record, 0).unwrap();
        assert!(
            !journal.path.exists(),
            "a retired worker cannot recreate the record"
        );
    }
}

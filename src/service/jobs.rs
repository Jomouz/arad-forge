// SPDX-License-Identifier: GPL-3.0-only
//! Background job runner and `AppEvent` notification stream (decoupled from any GUI toolkit).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};
use std::time::{Duration, Instant};

use crate::core::archive::{SearchOutcome, SearchRequest, Source, TreeIndex, VerifyReport};
use crate::core::catalog::ArchiveTagIndex;
use crate::core::text::EncodingChoice;
use crate::service::diagnostics::{
    Diagnostics, ExportStatus, Field, Level, count, io_fields, millis,
};

/// Wall-clock intervals for a successful open. Tree and tag work may overlap;
/// `index_wall` covers both. `mount` is part of `install`, not additional work.
#[derive(Clone, Copy, Debug)]
pub struct OpenProfile {
    /// None for synchronous installation of an already-open source.
    pub job_id: Option<u64>,
    pub started: Instant,
    pub queue: Duration,
    pub read: Duration,
    pub index_wall: Duration,
    pub tree: Duration,
    pub tags: Duration,
    pub handoff: Duration,
    pub install: Duration,
    pub mount: Duration,
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, Duration) {
    let start = Instant::now();
    (f(), start.elapsed())
}

/// Payload emitted when an archive finishes opening and indexing in the background.
pub struct OpenedArchive {
    pub source: Source,
    pub tree: TreeIndex,
    pub tag_index: ArchiveTagIndex,
    pub elapsed_ms: u128,
    pub profile: OpenProfile,
}

impl OpenedArchive {
    pub(crate) fn index(
        source: Source,
        started: Instant,
        queue: Duration,
        job_id: Option<u64>,
    ) -> Self {
        let index_start = Instant::now();
        let read = index_start.duration_since(started).saturating_sub(queue);
        let tree = || timed(|| source.tree_index());
        let tags = || timed(|| ArchiveTagIndex::build(&source));
        let ((tree, tree_time), (tag_index, tag_time)) = if source.file_count() < 4096 {
            (tree(), tags())
        } else {
            rayon::join(tree, tags)
        };
        let index_wall = index_start.elapsed();
        Self {
            source,
            tree,
            tag_index,
            elapsed_ms: (queue + read + index_wall).as_millis(),
            profile: OpenProfile {
                job_id,
                started,
                queue,
                read,
                index_wall,
                tree: tree_time,
                tags: tag_time,
                handoff: Duration::ZERO,
                install: Duration::ZERO,
                mount: Duration::ZERO,
            },
        }
    }
}

#[derive(Clone)]
pub struct CompletedSearch {
    pub request: SearchRequest,
    pub outcome: SearchOutcome,
    /// Only unpaged explorer searches can be used as batch-edit snapshots.
    pub explorer_revision: Option<u64>,
    pub encoding_revision: Option<u64>,
    #[cfg(feature = "gui")]
    pub(crate) queries: Vec<SearchRequest>,
    #[cfg(feature = "gui")]
    pub(super) exclude: Vec<String>,
    pub(super) source: Weak<RwLock<Source>>,
}

/// A published archive and the count of existing payload issues it retains.
pub struct SavedArchive {
    pub path: PathBuf,
    pub preserved_payload_issues: usize,
}

/// Asynchronous events emitted by `JobRunner` back to the frontend shell or headless host.
pub enum AppEvent {
    ArchiveOpened(Result<Box<OpenedArchive>, String>),
    SearchFinished(CompletedSearch),
    SaveFinished(Result<SavedArchive, String>),
    VerifyFinished(VerifyReport),
    DiagnosticsExported(std::io::Result<ExportStatus>),
    BackgroundFailed {
        operation: &'static str,
        message: String,
    },
}

/// Manages background worker threads and exposes non-blocking `poll()` events.
pub struct JobRunner {
    diagnostics: Diagnostics,
    open_rx: Option<Job<Result<Box<OpenedArchive>, String>>>,
    search_rx: Option<Job<CompletedSearch>>,
    save_rx: Option<Job<Result<SavedArchive, String>>>,
    verify_rx: Option<Job<VerifyReport>>,
    diagnostics_rx: Option<Job<std::io::Result<ExportStatus>>>,
    save_progress: Option<Arc<AtomicU32>>,
    search_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for JobRunner {
    fn default() -> Self {
        Self::with_diagnostics(Diagnostics::in_memory())
    }
}

struct Job<T> {
    id: u64,
    name: &'static str,
    rx: Receiver<Result<T, String>>,
}

impl JobRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn with_diagnostics(diagnostics: Diagnostics) -> Self {
        Self {
            diagnostics,
            open_rx: None,
            search_rx: None,
            save_rx: None,
            verify_rx: None,
            diagnostics_rx: None,
            save_progress: None,
            search_cancel: None,
        }
    }

    pub fn is_opening(&self) -> bool {
        self.open_rx.is_some()
    }

    pub fn is_searching(&self) -> bool {
        self.search_rx.is_some()
    }

    #[cfg(feature = "gui")]
    pub(crate) fn discard_search_result(&mut self) {
        if let Some(cancel) = self.search_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.search_rx = None;
    }

    pub fn is_saving(&self) -> bool {
        self.save_rx.is_some()
    }

    pub fn is_verifying(&self) -> bool {
        self.verify_rx.is_some()
    }

    #[cfg(feature = "gui")]
    pub(crate) fn is_exporting_diagnostics(&self) -> bool {
        self.diagnostics_rx.is_some()
    }

    #[cfg(feature = "gui")]
    pub(crate) fn spawn_diagnostics_export(
        &mut self,
        path: PathBuf,
        wake: impl Fn() + Send + 'static,
    ) {
        if self.diagnostics_rx.is_some() {
            return;
        }
        self.diagnostics_rx = Some(self.start("diagnostics.export", [], wake, move |op| {
            let result = op.diagnostics.export(&path);
            op.finish(
                result.is_ok(),
                result.as_ref().map_or_else(
                    |error| io_fields(error).collect(),
                    |status| vec![("has_gaps", Field::Flag(status.has_gaps))],
                ),
            );
            Ok(result)
        }));
    }

    pub fn is_busy(&self) -> bool {
        self.is_opening() || self.is_searching() || self.is_saving() || self.is_verifying()
    }

    pub fn save_progress_pct(&self) -> Option<u32> {
        self.save_progress
            .as_ref()
            .map(|p| p.load(Ordering::Relaxed).min(100))
    }

    pub fn spawn_open<F>(&mut self, path: PathBuf, choice: EncodingChoice, wake: F) -> bool
    where
        F: Fn() + Send + 'static,
    {
        if self.open_rx.is_some() {
            return false;
        }
        let encoding = match choice {
            EncodingChoice::Auto => "auto",
            EncodingChoice::Fixed(enc) => enc.short_name(),
        };
        self.open_rx = Some(self.start(
            "archive.open",
            [("encoding", Field::Label(encoding))],
            wake,
            move |op| {
                let queue = op.started.elapsed();
                let source = match Source::open_diagnosed(&path, choice) {
                    Ok(source) => source,
                    Err(err) => {
                        let fields = [("stage", Field::Label(err.stage))];
                        op.finish(
                            false,
                            fields
                                .into_iter()
                                .chain(err.io.as_ref().into_iter().flat_map(io_fields)),
                        );
                        return Ok(Err(err.message));
                    }
                };
                let opened = OpenedArchive::index(source, op.started, queue, Some(op.id));
                crate::core::archive::source::reclaim_allocator_memory();
                let source = &opened.source;
                let p = opened.profile;
                let t = source.open_timings();
                let warnings = match source {
                    Source::Classic(pack) => pack.warnings.len(),
                    _ => 0,
                };
                let mut details = vec![
                    ("format", Field::Label(source.kind_label())),
                    ("dialect", Field::Label(source.dialect())),
                    ("files", count(source.file_count())),
                    (
                        "encoding",
                        Field::Label(source.effective_encoding().short_name()),
                    ),
                    ("warnings", count(warnings)),
                    ("read_ms", millis(p.read.as_millis())),
                    ("queue_ms", millis(p.queue.as_millis())),
                    ("index_wall_ms", millis(p.index_wall.as_millis())),
                    ("tree_ms", millis(p.tree.as_millis())),
                    ("tags_ms", millis(p.tags.as_millis())),
                    ("editable", Field::Flag(source.can_edit())),
                ];
                if let Some(enc) = source.secondary_encoding() {
                    details.push(("secondary_encoding", Field::Label(enc.short_name())));
                }
                match source {
                    Source::Classic(pack) => {
                        details.push(("version", Field::Signed(i64::from(pack.version))));
                    }
                    Source::Nkpi(arc) => {
                        details.push(("groups", count(arc.group_count)));
                        details.push(("layout_ok", Field::Flag(arc.layout_ok)));
                    }
                    Source::Protected(arc) => {
                        details.push(("groups", count(arc.group_count)));
                        details.push(("segments", count(arc.segment_count())));
                        details.push(("layout_ok", Field::Flag(arc.layout_ok)));
                    }
                    _ => {}
                }
                if matches!(
                    source,
                    Source::Classic(_) | Source::Nkpi(_) | Source::Protected(_) | Source::Legacy(_)
                ) {
                    op.record(
                        Level::Info,
                        "archive.parse",
                        [
                            ("header_ms", t.header_ms),
                            ("directory_ms", t.tree_ms),
                            ("names_ms", t.names_ms),
                            ("paths_ms", t.index_ms),
                            ("encoding_ms", t.encoding_ms),
                            ("strings_ms", t.strings_ms),
                            ("links_ms", t.links_ms),
                            ("lists_ms", t.lists_ms),
                            ("comments_ms", t.comments_ms),
                            ("parser_ms", t.total_ms),
                        ]
                        .map(|(key, ms)| (key, Field::Count(ms.round() as u64))),
                    );
                }
                op.finish(true, details);
                Ok(Ok(Box::new(opened)))
            },
        ));
        true
    }

    pub fn spawn_verify<F>(&mut self, source: Arc<RwLock<Source>>, wake: F) -> bool
    where
        F: Fn() + Send + 'static,
    {
        if self.verify_rx.is_some() {
            return false;
        }
        self.verify_rx = Some(self.start("archive.verify", [], wake, move |op| {
            let guard = op.read_source(&source)?;
            let format = guard.kind_label();
            let report = guard.verify();
            let ok_unit = match (&*guard, report.supported) {
                (_, false) => "none",
                (Source::Nkpi(_) | Source::Protected(_), true) => "groups",
                (_, true) => "entries",
            };
            drop(guard);
            let status = match (report.supported, report.bad_count) {
                (false, _) => "unsupported",
                (true, 0) => "passed",
                (true, _) => "failed",
            };
            op.record(
                if report.bad_count > 0 {
                    Level::Warn
                } else {
                    Level::Info
                },
                "job.finished",
                [
                    ("format", Field::Label(format)),
                    ("status", Field::Label(status)),
                    ("ok_unit", Field::Label(ok_unit)),
                    ("ok_count", count(report.ok_count)),
                    ("bad_count", count(report.bad_count)),
                ],
            );
            Ok(report)
        }));
        true
    }

    pub fn spawn_search<F>(
        &mut self,
        source: Arc<RwLock<Source>>,
        req: SearchRequest,
        wake: F,
    ) -> bool
    where
        F: Fn() + Send + 'static,
    {
        self.spawn_queries(source, vec![req], Vec::new(), None, None, wake)
    }

    pub(crate) fn spawn_queries(
        &mut self,
        source: Arc<RwLock<Source>>,
        queries: Vec<SearchRequest>,
        exclude: Vec<String>,
        explorer_revision: Option<u64>,
        encoding_revision: Option<u64>,
        wake: impl Fn() + Send + 'static,
    ) -> bool {
        let Some(req) = queries
            .iter()
            .rev()
            .find(|q| q.kind != crate::core::archive::SearchKind::Path)
            .or_else(|| queries.last())
            .cloned()
        else {
            return false;
        };
        if self.search_rx.is_some() {
            return false;
        }
        let unpaged = explorer_revision.is_some();
        let kind = match req.kind {
            crate::core::archive::SearchKind::String => "string",
            crate::core::archive::SearchKind::Number => "number",
            crate::core::archive::SearchKind::Name => "name",
            crate::core::archive::SearchKind::Path => "path",
            crate::core::archive::SearchKind::Script => "script",
        };
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        self.search_cancel = Some(cancel);
        self.search_rx = Some(self.start(
            "archive.search",
            [
                ("kind", Field::Label(kind)),
                ("limit", count(if unpaged { 0 } else { req.max })),
                ("prefix", Field::Flag(req.start_match)),
                ("wildcard", Field::Flag(req.use_like)),
            ],
            wake,
            move |op| {
                if worker_cancel.load(Ordering::Relaxed) {
                    return Err("搜索已取消".into());
                }
                let guard = op.read_source(&source)?;
                if worker_cancel.load(Ordering::Relaxed) {
                    return Err("搜索已取消".into());
                }
                let format = guard.kind_label();
                let outcome = if unpaged {
                    guard.search_layers_with_cancel(&queries, &exclude, &worker_cancel)
                } else {
                    guard.search_with_cancel(&req, &worker_cancel)
                };
                drop(guard);
                if worker_cancel.load(Ordering::Relaxed) {
                    return Err("搜索已取消".into());
                }
                op.record(
                    Level::Info,
                    "job.finished",
                    [
                        ("format", Field::Label(format)),
                        ("has_message", Field::Flag(!outcome.message.is_empty())),
                        ("hits", count(outcome.hits.len())),
                        ("truncated", Field::Flag(outcome.truncated)),
                        ("matched_strings", count(outcome.matched_strings)),
                    ],
                );
                Ok(CompletedSearch {
                    request: req,
                    outcome,
                    explorer_revision,
                    encoding_revision,
                    #[cfg(feature = "gui")]
                    queries,
                    #[cfg(feature = "gui")]
                    exclude,
                    source: Arc::downgrade(&source),
                })
            },
        ));
        true
    }

    pub fn spawn_save<F>(&mut self, source: Arc<RwLock<Source>>, out_path: PathBuf, wake: F) -> bool
    where
        F: Fn() + Send + 'static,
    {
        self.spawn_save_copy(
            source,
            out_path,
            crate::core::archive::Publish::Replace,
            Vec::new(),
            wake,
        )
    }

    pub(crate) fn spawn_save_copy<F>(
        &mut self,
        source: Arc<RwLock<Source>>,
        out_path: PathBuf,
        publish: crate::core::archive::Publish,
        deleted_paths: Vec<String>,
        wake: F,
    ) -> bool
    where
        F: Fn() + Send + 'static,
    {
        if self.save_rx.is_some() {
            return false;
        }
        let progress = Arc::new(AtomicU32::new(0));
        let prog_clone = Arc::clone(&progress);
        self.save_rx = Some(self.start("archive.save", [], wake, move |op| {
            let guard = op.read_source(&source)?;
            let (format, res) = if publish != crate::core::archive::Publish::Replace
                || matches!(&*guard, Source::Protected(_))
            {
                let format = guard.kind_label();
                // Verified copies only read workspace state. Keep the editor, explorer
                // and previews responsive during writing, readback and backup.
                let res = crate::core::archive::source::bg_pool().install(|| {
                    guard.save_copy_diagnosed(&out_path, &prog_clone, publish, &deleted_paths)
                });
                drop(guard);
                (format, res)
            } else {
                drop(guard);
                let mut guard = op.write_source(&source)?;
                let format = guard.kind_label();
                (format, guard.save_diagnosed(&out_path, &prog_clone))
            };
            let mut fields = vec![
                ("format", Field::Label(format)),
                (
                    "progress_pct",
                    Field::Count(prog_clone.load(Ordering::Relaxed).into()),
                ),
            ];
            if let Err(error) = &res {
                fields.push(("stage", Field::Label(error.stage)));
                fields.extend(error.io.as_ref().into_iter().flat_map(io_fields));
            }
            if let Ok(issues) = res.as_ref()
                && *issues > 0
            {
                fields.push(("preserved_payload_issues", count(*issues)));
            }
            op.finish(res.is_ok(), fields);
            Ok(res
                .map(|preserved_payload_issues| SavedArchive {
                    path: out_path,
                    preserved_payload_issues,
                })
                .map_err(|e| e.message))
        }));
        self.save_progress = Some(progress);
        true
    }

    fn start<T: Send + 'static>(
        &self,
        name: &'static str,
        fields: impl IntoIterator<Item = (&'static str, Field)>,
        wake: impl Fn() + Send + 'static,
        work: impl FnOnce(&Operation) -> Result<T, String> + Send + 'static,
    ) -> Job<T> {
        static NEXT_JOB: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
        let op = Operation {
            id,
            name,
            started: Instant::now(),
            diagnostics: self.diagnostics.clone(),
        };
        op.record(Level::Info, "job.started", fields);
        let (tx, rx) = mpsc::channel();
        let worker_tx = tx.clone();
        let wake = Arc::new(Mutex::new(Some(wake)));
        let worker_wake = wake.clone();
        let worker_op = op.clone();
        if let Err(err) = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let result = match catch_unwind(AssertUnwindSafe(|| work(&worker_op))) {
                    Ok(result) => result,
                    Err(_) => {
                        worker_op.record(Level::Error, "job.panicked", []);
                        Err("后台任务发生内部错误".to_owned())
                    }
                };
                let _ = worker_tx.send(result);
                wake_job(&worker_wake);
            })
        {
            op.record(Level::Error, "job.spawn_failed", io_fields(&err));
            let _ = tx.send(Err(format!("无法启动后台任务：{err}")));
            wake_job(&wake);
        }
        Job { id, name, rx }
    }

    /// Drains all completed background jobs into `AppEvent`s without blocking.
    pub fn poll(&mut self) -> Vec<AppEvent> {
        let mut events = Vec::new();
        poll_job(
            &mut self.open_rx,
            &self.diagnostics,
            &mut events,
            AppEvent::ArchiveOpened,
        );
        poll_job(
            &mut self.search_rx,
            &self.diagnostics,
            &mut events,
            AppEvent::SearchFinished,
        );
        poll_job(
            &mut self.save_rx,
            &self.diagnostics,
            &mut events,
            AppEvent::SaveFinished,
        );
        if self.save_rx.is_none() {
            self.save_progress = None;
        }
        poll_job(
            &mut self.verify_rx,
            &self.diagnostics,
            &mut events,
            AppEvent::VerifyFinished,
        );
        poll_job(
            &mut self.diagnostics_rx,
            &self.diagnostics,
            &mut events,
            AppEvent::DiagnosticsExported,
        );
        events
    }
}

fn wake_job(wake: &Mutex<Option<impl Fn()>>) {
    if let Some(wake) = wake.lock().unwrap_or_else(|e| e.into_inner()).take() {
        wake();
    }
}

#[derive(Clone)]
struct Operation {
    id: u64,
    name: &'static str,
    started: Instant,
    diagnostics: Diagnostics,
}

impl Operation {
    fn read_source<'a>(
        &self,
        source: &'a RwLock<Source>,
    ) -> Result<RwLockReadGuard<'a, Source>, String> {
        source.read().map_err(|_| {
            self.finish(false, [("stage", Field::Label("source_poisoned"))]);
            "封包状态因前一次内部错误无法确认，请重新打开封包".into()
        })
    }

    fn write_source<'a>(
        &self,
        source: &'a RwLock<Source>,
    ) -> Result<RwLockWriteGuard<'a, Source>, String> {
        source.write().map_err(|_| {
            self.finish(false, [("stage", Field::Label("source_poisoned"))]);
            "封包状态因前一次内部错误无法确认，请重新打开封包".into()
        })
    }

    fn record(
        &self,
        level: Level,
        event: &'static str,
        fields: impl IntoIterator<Item = (&'static str, Field)>,
    ) {
        self.diagnostics.record(
            level,
            event,
            [
                ("job", Field::Label(self.name)),
                ("job_id", Field::Count(self.id)),
                ("elapsed_ms", millis(self.started.elapsed().as_millis())),
            ]
            .into_iter()
            .chain(fields),
        );
    }

    fn finish(&self, ok: bool, fields: impl IntoIterator<Item = (&'static str, Field)>) {
        self.record(
            if ok { Level::Info } else { Level::Warn },
            "job.finished",
            [("ok", Field::Flag(ok))].into_iter().chain(fields),
        );
    }
}

fn poll_job<T>(
    slot: &mut Option<Job<T>>,
    diagnostics: &Diagnostics,
    events: &mut Vec<AppEvent>,
    completed: impl FnOnce(T) -> AppEvent,
) {
    let Some(job) = slot.as_ref() else { return };
    let result = match job.rx.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => {
            diagnostics.record(
                Level::Error,
                "job.disconnected",
                [
                    ("job", Field::Label(job.name)),
                    ("job_id", Field::Count(job.id)),
                ],
            );
            Err("后台任务意外结束".into())
        }
    };
    events.push(match result {
        Ok(value) => completed(value),
        Err(message) => AppEvent::BackgroundFailed {
            operation: job.name,
            message,
        },
    });
    *slot = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_profile_tracks_overlapping_indexes_without_leaking_paths() {
        use crate::core::archive::classic::ClassicPack;
        use crate::core::text::{TextEncoding, parse_json};
        use crate::service::WorkspaceSession;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("private-profile-fixture.pvf");
        let names: Vec<_> = (0..4096).map(|i| format!("folder/deep/{i}.txt")).collect();
        let entries: Vec<_> = names
            .iter()
            .map(|s| (s.as_str(), b"x".as_slice()))
            .collect();
        ClassicPack::from_memory_files(b"synthetic".to_vec(), 1, 0, TextEncoding::UTF8, &entries)
            .save(&path, &AtomicU32::new(0))
            .unwrap();
        let mut jobs = JobRunner::new();
        let (tx, rx) = mpsc::channel();
        assert!(jobs.spawn_open(path, EncodingChoice::Auto, move || tx.send(()).unwrap()));
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let mut session = WorkspaceSession::new_ephemeral();
        let job_id = jobs.open_rx.as_ref().unwrap().id;
        let event = jobs.poll().pop().unwrap();
        assert!(matches!(event, AppEvent::ArchiveOpened(Ok(_))));
        session.apply_event(event);
        let p = session.open_profile.unwrap();
        assert_eq!(p.job_id, Some(job_id));
        assert!(p.index_wall >= p.tree && p.index_wall >= p.tags);
        assert!(p.install >= p.mount);
        assert!(p.started.elapsed() >= p.queue + p.read + p.index_wall + p.handoff + p.install);
        assert_eq!(
            session
                .tree
                .as_ref()
                .unwrap()
                .recursive_file_count("folder"),
            Some(names.len())
        );
        session.close();
        assert!(session.open_profile.is_none());

        let report = tmp.path().join("profile.jsonl");
        jobs.diagnostics.export(&report).unwrap();
        let log = std::fs::read_to_string(report).unwrap();
        assert!(!log.contains("private-profile-fixture") && !log.contains("folder/deep"));
        let events: Vec<_> = log.lines().map(|line| parse_json(line).unwrap()).collect();
        let fields = |event: &str| {
            events
                .iter()
                .find(|e| e.get_str("event") == Some(event))
                .unwrap()
                .get("fields")
                .unwrap()
        };
        assert!(fields("archive.parse").get("links_ms").is_some());
        assert!(fields("job.finished").get("index_wall_ms").is_some());
        assert_eq!(
            fields("archive.parse").get("job_id"),
            fields("job.finished").get("job_id")
        );
    }

    #[test]
    fn panicking_or_disconnected_job_clears_busy_state() {
        let mut runner = JobRunner::new();
        let (woke, wake) = mpsc::channel();
        runner.save_progress = Some(Arc::new(AtomicU32::new(30)));
        runner.save_rx = Some(runner.start(
            "archive.save",
            [],
            move || {
                let _ = woke.send(());
            },
            |_| panic!("synthetic worker panic"),
        ));
        wake.recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(matches!(
            runner.poll().as_slice(),
            [AppEvent::BackgroundFailed {
                operation: "archive.save",
                ..
            }]
        ));
        assert!(!runner.is_busy());
        assert_eq!(runner.save_progress_pct(), None);

        let (_, rx) = mpsc::channel();
        runner.verify_rx = Some(Job {
            id: 1,
            name: "archive.verify",
            rx,
        });
        assert!(matches!(
            runner.poll().as_slice(),
            [AppEvent::BackgroundFailed {
                operation: "archive.verify",
                ..
            }]
        ));
        assert!(!runner.is_busy());
    }
}

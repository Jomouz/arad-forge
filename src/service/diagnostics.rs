// SPDX-License-Identifier: GPL-3.0-only
//! Bounded, shareable runtime diagnostics. The journal never accepts user-provided strings.

use std::collections::{HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::core::text::{JsonValue, app_config_dir, parse_json, to_json_compact};

const FILE_LIMIT: u64 = 2 * 1024 * 1024;
const RECENT_LIMIT: usize = 2048;
const IMPORTANT_LIMIT: usize = 128;
const CURRENT: &str = "current.jsonl";
const PREVIOUS: &str = "previous.jsonl";
const LOCK: &str = "journal.lock";
const RETRY_DELAY: Duration = Duration::from_secs(1);
const RECORD_LIMIT: usize = 1024;
const LEGACY_RECORD_LIMIT: usize = 4096;

#[derive(Clone, Copy)]
pub(crate) enum Level {
    Info,
    Warn,
    Error,
}

pub(crate) enum Field {
    Label(&'static str),
    Count(u64),
    Signed(i64),
    Flag(bool),
}

impl From<Field> for JsonValue {
    fn from(field: Field) -> Self {
        match field {
            Field::Label(value) => Self::String(value.to_owned()),
            Field::Count(value) => Self::Number(value as f64),
            Field::Signed(value) => Self::Number(value as f64),
            Field::Flag(value) => Self::Bool(value),
        }
    }
}

pub(crate) fn count(n: usize) -> Field {
    Field::Count(n as u64)
}

pub(crate) fn millis(n: u128) -> Field {
    Field::Count(n.min(u64::MAX as u128) as u64)
}

pub(crate) fn io_fields(error: &io::Error) -> impl Iterator<Item = (&'static str, Field)> + use<> {
    [(
        "io_kind",
        Field::Label(match error.kind() {
            io::ErrorKind::NotFound => "not_found",
            io::ErrorKind::PermissionDenied => "permission_denied",
            io::ErrorKind::AlreadyExists => "already_exists",
            io::ErrorKind::InvalidInput => "invalid_input",
            io::ErrorKind::InvalidData => "invalid_data",
            io::ErrorKind::WouldBlock => "would_block",
            io::ErrorKind::StorageFull => "storage_full",
            _ => "other",
        }),
    )]
    .into_iter()
    .chain(
        error
            .raw_os_error()
            .map(|code| ("os_code", Field::Signed(i64::from(code)))),
    )
}

#[derive(Clone)]
struct Record {
    seq: u64,
    bytes: Arc<str>,
    important: bool,
}

struct Journal {
    // Only evicted warnings and errors enter this queue. Its records are older
    // than the recent queue, so the combined sequence stays ordered.
    important: VecDeque<Record>,
    recent: VecDeque<Record>,
    seq: u64,
    next_pending: u64,
    dropped: u64,
    storage_failed: bool,
}

impl Journal {
    fn retained(&self) -> impl Iterator<Item = &Record> {
        self.important.iter().chain(&self.recent)
    }

    fn evicted_pending(&self) -> u64 {
        let pending_slots = (self.seq + 1).saturating_sub(self.next_pending);
        let (important, recent) = self.pending();
        let retained = (important.len() + recent.len()) as u64;
        pending_slots - retained
    }

    fn pending(
        &self,
    ) -> (
        impl ExactSizeIterator<Item = &Record>,
        impl ExactSizeIterator<Item = &Record>,
    ) {
        let start = |records: &VecDeque<Record>| {
            records.partition_point(|record| record.seq < self.next_pending)
        };
        (
            self.important.range(start(&self.important)..),
            self.recent.range(start(&self.recent)..),
        )
    }
}

struct Run {
    id: String,
    started: Instant,
    dir: Option<PathBuf>,
    journal: Mutex<Journal>,
    disk_gate: Mutex<()>,
    notify: Option<SyncSender<()>>,
}

impl Run {
    fn journal(&self) -> MutexGuard<'_, Journal> {
        self.journal.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn disk_gate(&self) -> MutexGuard<'_, ()> {
        self.disk_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn flush(&self, dir: &Path, _gate: MutexGuard<'_, ()>, retry_lock: bool) -> bool {
        let pending: Vec<_> = {
            let journal = self.journal();
            let (important, recent) = journal.pending();
            important.chain(recent).cloned().collect()
        };
        if pending.is_empty() {
            return true;
        }
        let mut written = 0;
        let result = write_lock(dir, retry_lock)
            .and_then(|_lock| write_records(dir, &pending, FILE_LIMIT, &mut written));
        let mut journal = self.journal();
        if let Some(last_written) = written.checked_sub(1).map(|index| &pending[index]) {
            // Count only holes passed by successful writes. Pending rows may have
            // left the ring while this batch was in flight.
            journal.dropped += last_written.seq + 1 - journal.next_pending - written as u64;
            journal.next_pending = last_written.seq + 1;
        }
        journal.storage_failed = result.is_err();
        result.is_ok()
    }
}

fn writer(run: Weak<Run>, receiver: Receiver<()>) {
    let mut retry = false;
    loop {
        if retry {
            std::thread::sleep(RETRY_DELAY);
            if receiver.try_recv() == Err(mpsc::TryRecvError::Disconnected) {
                return;
            }
        } else if receiver.recv().is_err() {
            return;
        }
        let Some(run) = run.upgrade() else { return };
        let Some(dir) = run.dir.as_deref() else {
            return;
        };
        retry = !run.flush(dir, run.disk_gate(), false);
    }
}

/// A process-local handle shared with the application's background workers.
#[derive(Clone)]
pub struct Diagnostics(Arc<Run>);

/// Whether export omitted records or read without the inter-process lock.
#[derive(Debug)]
pub struct ExportStatus {
    pub has_gaps: bool,
    pub records: usize,
}

struct Snapshot {
    header: String,
    records: Vec<u8>,
    status: ExportStatus,
}

impl Diagnostics {
    pub fn production() -> Self {
        Self::new(diagnostics_dir(), true)
    }

    pub fn in_memory() -> Self {
        Self::new(None, false)
    }

    /// Export from a separate CLI process without writing to the journal.
    pub fn export_saved(dest: &Path) -> io::Result<ExportStatus> {
        Self::new(diagnostics_dir(), false).export(dest)
    }

    fn new(dir: Option<PathBuf>, start_writer: bool) -> Self {
        static NEXT_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = format!(
            "{:x}-{:x}-{:x}",
            unix_time().as_nanos(),
            std::process::id(),
            NEXT_RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let channel = (start_writer && dir.is_some()).then(|| mpsc::sync_channel(1));
        let (notify, receiver) = channel.unzip();
        let run = Arc::new(Run {
            id,
            started: Instant::now(),
            dir,
            disk_gate: Mutex::new(()),
            notify,
            journal: Mutex::new(Journal {
                important: VecDeque::new(),
                recent: VecDeque::new(),
                seq: 0,
                next_pending: 1,
                dropped: 0,
                storage_failed: false,
            }),
        });
        if let Some(receiver) = receiver {
            let weak = Arc::downgrade(&run);
            if std::thread::Builder::new()
                .name("diagnostics-writer".into())
                .spawn(move || writer(weak, receiver))
                .is_err()
            {
                run.journal().storage_failed = true;
            }
        }
        Self(run)
    }

    pub fn started(&self, mode: &'static str) {
        let revision = option_env!("ARAD_FORGE_BUILD_ID")
            .or(option_env!("ARAD_FORGE_GIT_REVISION"))
            .filter(|id| (7..=40).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap_or("unknown");
        self.record(
            Level::Info,
            "app.started",
            [
                ("mode", Field::Label(mode)),
                ("version", Field::Label(env!("CARGO_PKG_VERSION"))),
                ("build_id", Field::Label(revision)),
                ("os", Field::Label(std::env::consts::OS)),
                ("arch", Field::Label(std::env::consts::ARCH)),
                ("debug", Field::Flag(cfg!(debug_assertions))),
            ],
        );
    }

    pub fn finished(&self, ok: bool) {
        self.outcome("app.finished", ok, []);
        if let Some(dir) = self.0.dir.as_deref() {
            self.0.flush(dir, self.0.disk_gate(), true);
        }
    }

    pub fn install_panic_hook(&self) {
        let diagnostics = self.clone();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // A panic can occur while a logger operation has the mutex. Avoid re-entering it.
            if let Ok(mut journal) = diagnostics.0.journal.try_lock() {
                let mut fields = Vec::new();
                if let Some(location) = info.location() {
                    let file = location
                        .file()
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or("unknown");
                    fields.extend([
                        ("file", JsonValue::String(file.to_owned())),
                        ("line", JsonValue::Number(f64::from(location.line()))),
                        ("column", JsonValue::Number(f64::from(location.column()))),
                    ]);
                }
                diagnostics.append(&mut journal, Level::Error, "app.panic", fields);
                drop(journal);
                if let Some(dir) = diagnostics.0.dir.as_deref()
                    && let Ok(gate) = diagnostics.0.disk_gate.try_lock()
                {
                    diagnostics.0.flush(dir, gate, false);
                }
                diagnostics.notify_writer();
            }
            previous(info);
        }));
    }

    pub(crate) fn outcome(
        &self,
        event: &'static str,
        ok: bool,
        fields: impl IntoIterator<Item = (&'static str, Field)>,
    ) {
        self.record(
            if ok { Level::Info } else { Level::Warn },
            event,
            [("ok", Field::Flag(ok))].into_iter().chain(fields),
        );
    }

    pub(crate) fn record(
        &self,
        level: Level,
        event: &'static str,
        fields: impl IntoIterator<Item = (&'static str, Field)>,
    ) {
        let fields = fields.into_iter().map(|(k, v)| (k, v.into())).collect();
        let mut journal = self.0.journal();
        self.append(&mut journal, level, event, fields);
        drop(journal);
        self.notify_writer();
    }

    fn notify_writer(&self) {
        if let Some(notify) = &self.0.notify {
            let _ = notify.try_send(());
        }
    }

    fn append(
        &self,
        journal: &mut Journal,
        level: Level,
        event: &'static str,
        fields: Vec<(&str, JsonValue)>,
    ) {
        journal.seq += 1;
        let serialize = |fields| {
            json_line(vec![
                ("run", JsonValue::String(self.0.id.clone())),
                ("seq", Field::Count(journal.seq).into()),
                ("unix_ms", millis(unix_time().as_millis()).into()),
                (
                    "uptime_ms",
                    millis(self.0.started.elapsed().as_millis()).into(),
                ),
                (
                    "level",
                    Field::Label(match level {
                        Level::Info => "info",
                        Level::Warn => "warn",
                        Level::Error => "error",
                    })
                    .into(),
                ),
                ("event", Field::Label(event).into()),
                ("fields", fields),
            ])
        };
        let mut line = serialize(JsonValue::obj(fields));
        if line.len() > RECORD_LIMIT {
            line = serialize(JsonValue::obj(vec![(
                "fields_omitted",
                Field::Flag(true).into(),
            )]));
        }
        if journal.recent.len() == RECENT_LIMIT
            && let Some(record) = journal.recent.pop_front().filter(|record| record.important)
        {
            if journal.important.len() == IMPORTANT_LIMIT {
                journal.important.pop_front();
            }
            journal.important.push_back(record);
        }
        journal.recent.push_back(Record {
            seq: journal.seq,
            bytes: line.into(),
            important: matches!(level, Level::Warn | Level::Error),
        });
    }

    pub fn is_memory_only(&self) -> bool {
        self.0.dir.is_none() || self.0.journal().storage_failed
    }

    /// Writes a UTF-8 JSONL report atomically, marking any incomplete parts in its header.
    pub fn export(&self, dest: &Path) -> io::Result<ExportStatus> {
        let snapshot = self.snapshot(dest)?;
        let parent = export_parent(dest);
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(snapshot.header.as_bytes())?;
        temp.write_all(&snapshot.records)?;
        temp.as_file().sync_all()?;
        temp.persist(dest).map_err(|e| e.error)?;
        Ok(snapshot.status)
    }

    fn snapshot(&self, dest: &Path) -> io::Result<Snapshot> {
        let gate = self.0.disk_gate();
        let (recent, dropped) = {
            let journal = self.0.journal();
            (
                journal.retained().cloned().collect::<Vec<_>>(),
                journal.dropped + journal.evicted_pending(),
            )
        };
        let mut previous = Generation::default();
        let mut current = Generation::default();
        let mut coordination = "disabled";
        if let Some(dir) = self.0.dir.as_deref() {
            if let Ok(root) = dir.canonicalize()
                && (export_parent(dest)
                    .canonicalize()
                    .is_ok_and(|p| p.starts_with(&root))
                    || dest.canonicalize().is_ok_and(|p| p.starts_with(&root)))
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "请选择诊断日志目录之外的位置",
                ));
            }
            let lock = read_lock(dir);
            previous = Generation::read(&dir.join(PREVIOUS));
            current = Generation::read(&dir.join(CURRENT));
            coordination = match lock {
                Ok(_) => "locked",
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && current.status == GenerationStatus::Missing
                        && previous.status == GenerationStatus::Missing
                        && fs::metadata(dir).map_or_else(
                            |error| error.kind() == io::ErrorKind::NotFound,
                            |metadata| metadata.is_dir(),
                        ) =>
                {
                    "empty"
                }
                Err(_) => "unlocked",
            };
        }
        drop(gate);
        let mut records = Vec::with_capacity(previous.bytes.len() + current.bytes.len());
        let mut seen = HashSet::new();
        previous.copy_records(&mut records, &mut seen);
        current.copy_records(&mut records, &mut seen);
        let disk_records = seen.len();
        let persisted: HashSet<_> = seen
            .into_iter()
            .filter_map(|(run, seq)| (run == self.0.id).then_some(seq))
            .collect();
        let mut memory_records = 0;
        for record in recent {
            if !persisted.contains(&record.seq) {
                records.extend_from_slice(record.bytes.as_bytes());
                memory_records += 1;
            }
        }
        let has_gaps =
            dropped != 0 || coordination == "unlocked" || previous.has_gaps() || current.has_gaps();
        let status = ExportStatus {
            has_gaps,
            records: disk_records + memory_records,
        };
        let header = json_line(vec![
            ("schema", Field::Count(1).into()),
            ("type", Field::Label("arad_forge_diagnostics").into()),
            ("exported_unix_ms", millis(unix_time().as_millis()).into()),
            ("exporting_run", JsonValue::String(self.0.id.clone())),
            (
                "disk_readable",
                Field::Flag(
                    matches!(coordination, "locked" | "empty")
                        && previous.status != GenerationStatus::ReadError
                        && current.status != GenerationStatus::ReadError,
                )
                .into(),
            ),
            ("disk_coordination", Field::Label(coordination).into()),
            ("previous", previous.details()),
            ("current", current.details()),
            ("memory_records", count(memory_records).into()),
            ("journal_file_limit_bytes", Field::Count(FILE_LIMIT).into()),
            ("memory_recent_limit", count(RECENT_LIMIT).into()),
            ("memory_important_limit", count(IMPORTANT_LIMIT).into()),
            ("records", count(status.records).into()),
            (
                "pending_dropped_in_exporting_run",
                Field::Count(dropped).into(),
            ),
            ("has_gaps", Field::Flag(has_gaps).into()),
        ]);
        Ok(Snapshot {
            header,
            records,
            status,
        })
    }
}

fn diagnostics_dir() -> Option<PathBuf> {
    app_config_dir()
        .filter(|path| path.is_absolute())
        .map(|path| path.join("diagnostics-v1"))
}

fn export_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn unix_time() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn json_line(fields: Vec<(&str, JsonValue)>) -> String {
    let mut line = to_json_compact(&JsonValue::obj(fields));
    line.push('\n');
    line
}

fn write_lock(dir: &Path, retry: bool) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(LOCK))?;
    if retry {
        wait_briefly_for_lock(|| lock.try_lock())?;
    } else {
        lock.try_lock()?;
    }
    Ok(lock)
}

fn read_lock(dir: &Path) -> io::Result<File> {
    let lock = File::open(dir.join(LOCK))?;
    wait_briefly_for_lock(|| lock.try_lock_shared())?;
    Ok(lock)
}

fn wait_briefly_for_lock(
    try_lock: impl Fn() -> Result<(), std::fs::TryLockError>,
) -> io::Result<()> {
    for _ in 0..4 {
        match try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(try_lock()?)
}

fn write_records(
    dir: &Path,
    pending: &[Record],
    limit: u64,
    written: &mut usize,
) -> io::Result<()> {
    let path = dir.join(CURRENT);
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    let mut len = file.metadata()?.len();
    if (1..=limit).contains(&len) {
        // Repair an interrupted append without rotating away intact records.
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            file.rewind()?;
            let mut old = Vec::new();
            (&mut file).take(limit).read_to_end(&mut old)?;
            len = old
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |i| i as u64 + 1);
            file.set_len(len)?;
        }
    }
    file.seek(SeekFrom::Start(len))?;
    for record in pending {
        let record_len = record.bytes.len() as u64;
        if record_len > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "日志记录超过文件容量",
            ));
        }
        if len > limit - record_len {
            drop(file);
            fs::rename(&path, dir.join(PREVIOUS))?;
            file = File::create_new(&path)?;
            len = 0;
        }
        if let Err(error) = file.write_all(record.bytes.as_bytes()) {
            let _ = file.set_len(len);
            return Err(error);
        }
        len += record_len;
        *written += 1;
    }
    Ok(())
}

#[derive(Default)]
struct Generation {
    bytes: Vec<u8>,
    status: GenerationStatus,
    truncated: bool,
    skipped: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum GenerationStatus {
    #[default]
    NotRead,
    Missing,
    Read,
    ReadError,
}

impl Generation {
    fn read(path: &Path) -> Self {
        let mut result = Self::default();
        match File::open(path) {
            Ok(file) => {
                result.status = match file.take(FILE_LIMIT + 1).read_to_end(&mut result.bytes) {
                    Ok(_) => GenerationStatus::Read,
                    Err(_) => GenerationStatus::ReadError,
                };
                result.truncated = result.bytes.len() as u64 > FILE_LIMIT;
                result.bytes.truncate(FILE_LIMIT as usize);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                result.status = GenerationStatus::Missing;
            }
            Err(_) => result.status = GenerationStatus::ReadError,
        }
        result
    }

    fn copy_records(&mut self, output: &mut Vec<u8>, seen: &mut HashSet<(String, u64)>) {
        for line in self.bytes.split_inclusive(|&b| b == b'\n') {
            if disk_record_key(line).is_some_and(|key| seen.insert(key)) {
                output.extend_from_slice(line);
            } else {
                self.skipped += 1;
            }
        }
    }

    fn has_gaps(&self) -> bool {
        self.status == GenerationStatus::ReadError || self.truncated || self.skipped != 0
    }

    fn details(&self) -> JsonValue {
        let status = match self.status {
            GenerationStatus::NotRead => "not_read",
            GenerationStatus::Missing => "missing",
            GenerationStatus::Read => "read",
            GenerationStatus::ReadError => "read_error",
        };
        JsonValue::obj(vec![
            ("status", Field::Label(status).into()),
            ("truncated", Field::Flag(self.truncated).into()),
            ("skipped_records", count(self.skipped).into()),
        ])
    }
}

fn disk_record_key(line: &[u8]) -> Option<(String, u64)> {
    if line.len() > LEGACY_RECORD_LIMIT || !line.ends_with(b"\n") {
        return None;
    }
    let raw = std::str::from_utf8(line.strip_suffix(b"\n")?).ok()?;
    let row = parse_json(raw).ok()?;
    let nonnegative = |key| u64::try_from(row.get(key)?.as_i64()?).ok();
    let run = row.get_str("run")?;
    let mut parts = run.split('-');
    for _ in 0..3 {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
    }
    if parts.next().is_some()
        || row.as_object()?.len() != 7
        || !matches!(row.get_str("level")?, "info" | "warn" | "error")
        || !is_label(row.get_str("event")?)
    {
        return None;
    }
    nonnegative("unix_ms")?;
    nonnegative("uptime_ms")?;
    for (key, value) in row.get("fields")?.as_object()? {
        if !is_label(key)
            || match value {
                JsonValue::String(label) => {
                    !is_label(label)
                        && !matches!(
                            (key.as_str(), label.as_str()),
                            ("format", "WAV / PCM" | "Ogg / Vorbis")
                                | (
                                    "method",
                                    "tools/list"
                                        | "tools/call"
                                        | "resources/read"
                                        | "resources/list"
                                        | "prompts/get"
                                        | "prompts/list"
                                )
                        )
                }
                JsonValue::Number(number) => !number.is_finite(),
                JsonValue::Bool(_) => false,
                _ => true,
            }
        {
            return None;
        }
    }
    let seq = nonnegative("seq")?;
    (seq != 0 && to_json_compact(&row) == raw).then(|| (run.to_owned(), seq))
}

fn is_label(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 96
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | ' ' | '(' | ')'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::parse_json;

    fn flush(diagnostics: &Diagnostics) -> bool {
        let run = &diagnostics.0;
        run.flush(run.dir.as_deref().unwrap(), run.disk_gate(), false)
    }

    #[test]
    fn export_merges_previous_runs_and_survives_torn_tail() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("journal");
        let first = Diagnostics::new(Some(dir.clone()), false);
        first.started("first");
        assert!(flush(&first));
        File::options()
            .append(true)
            .open(dir.join(CURRENT))
            .unwrap()
            .write_all(b"{\"torn_record\":")
            .unwrap();
        let second = Diagnostics::new(Some(dir.clone()), false);
        second.started("second");
        assert!(flush(&second));

        let report = temp.path().join("report.jsonl");
        fs::write(&report, "overwritten").unwrap();
        second.export(&report).unwrap();
        let text = fs::read_to_string(report).unwrap();
        let rows: Vec<_> = text.lines().map(|line| parse_json(line).unwrap()).collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].get_str("type"), Some("arad_forge_diagnostics"));
        assert_ne!(rows[1].get_str("run"), rows[2].get_str("run"));
        assert!(rows[0].get_bool("disk_readable", false));
        assert_eq!(
            second.export(&dir.join(CURRENT)).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn rotation_replaces_old_generations_and_lock_contention_retries_without_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("journal");
        fs::create_dir(&dir).unwrap();
        let lock = File::create(dir.join(LOCK)).unwrap();
        lock.try_lock().unwrap();
        let diagnostics = Diagnostics::new(Some(dir.clone()), false);
        diagnostics.started("contended");
        diagnostics.outcome("app.finished", true, []);
        assert!(!flush(&diagnostics));
        assert!(diagnostics.is_memory_only());
        drop(lock);
        diagnostics.outcome("test.recovered", true, []);
        assert!(flush(&diagnostics));
        assert!(!diagnostics.is_memory_only());
        let persisted = fs::read_to_string(dir.join(CURRENT)).unwrap();
        assert_eq!(persisted.lines().count(), 3);

        let lock = write_lock(&dir, false).unwrap();
        let report = temp.path().join("contended.jsonl");
        let status = diagnostics.export(&report).unwrap();
        assert!(status.has_gaps);
        assert_eq!(status.records, 3);
        let text = fs::read_to_string(report).unwrap();
        let header = parse_json(text.lines().next().unwrap()).unwrap();
        assert_eq!(header.get_str("disk_coordination"), Some("unlocked"));
        drop(lock);

        let records: Vec<_> = (1..=4)
            .map(|n| Record {
                bytes: format!("{{\"entry\":{n}}}\n").into(),
                seq: n,
                important: false,
            })
            .collect();
        write_records(&dir, &records, 15, &mut 0).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(PREVIOUS)).unwrap(),
            "{\"entry\":3}\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join(CURRENT)).unwrap(),
            "{\"entry\":4}\n"
        );
    }

    #[test]
    fn unwritable_storage_falls_back_to_bounded_memory() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("unwritable");
        fs::write(&dir, b"regular file").unwrap();
        let diagnostics = Diagnostics::new(Some(dir), false);
        for _ in 0..RECENT_LIMIT + 5 {
            diagnostics.outcome("test.activity", true, []);
        }
        assert!(!flush(&diagnostics));
        assert!(diagnostics.is_memory_only());
        let report = temp.path().join("report.jsonl");
        assert!(diagnostics.export(&report).unwrap().has_gaps);
        let text = fs::read_to_string(report).unwrap();
        assert_eq!(text.lines().count(), RECENT_LIMIT + 1);
        let header = parse_json(text.lines().next().unwrap()).unwrap();
        assert!(!header.get_bool("disk_readable", true));
        assert_eq!(
            header
                .get("pending_dropped_in_exporting_run")
                .and_then(|n| n.as_i64()),
            Some(5)
        );
    }

    #[test]
    fn important_records_survive_a_burst_and_are_flushed_once_after_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("journal");
        let lock = write_lock(&dir, false).unwrap();
        let diagnostics = Diagnostics::new(Some(dir.clone()), false);
        for _ in 0..IMPORTANT_LIMIT + 1 {
            diagnostics.outcome("test.failure", false, []);
        }
        for _ in 0..RECENT_LIMIT + 5 {
            diagnostics.outcome("test.activity", true, []);
        }
        assert!(!flush(&diagnostics));
        let report = temp.path().join("report.jsonl");
        assert_eq!(
            diagnostics.export(&report).unwrap().records,
            RECENT_LIMIT + IMPORTANT_LIMIT
        );
        drop(lock);
        assert!(flush(&diagnostics));
        assert!(flush(&diagnostics));
        assert_eq!(
            fs::read_to_string(dir.join(CURRENT))
                .unwrap()
                .lines()
                .count(),
            RECENT_LIMIT + IMPORTANT_LIMIT
        );
        assert!(diagnostics.export(&report).unwrap().has_gaps);
        let text = fs::read_to_string(report).unwrap();
        let header = parse_json(text.lines().next().unwrap()).unwrap();
        assert_eq!(
            header.get("memory_records").and_then(JsonValue::as_i64),
            Some(0)
        );
        assert_eq!(
            header
                .get("pending_dropped_in_exporting_run")
                .and_then(JsonValue::as_i64),
            Some(6)
        );
        assert_eq!(
            text.matches("\"event\":\"test.failure\"").count(),
            IMPORTANT_LIMIT
        );
    }

    #[test]
    fn rotation_keeps_only_two_files_at_the_configured_byte_limit() {
        let temp = tempfile::tempdir().unwrap();
        let bytes: Arc<str> = format!("{}\n", "x".repeat(RECORD_LIMIT - 1)).into();
        let records: Vec<_> = (0..FILE_LIMIT.div_ceil(RECORD_LIMIT as u64) * 3 + 1)
            .map(|seq| Record {
                seq,
                bytes: bytes.clone(),
                important: false,
            })
            .collect();
        let mut written = 0;
        write_records(temp.path(), &records, FILE_LIMIT, &mut written).unwrap();
        assert_eq!(written, records.len());
        assert_eq!(
            fs::metadata(temp.path().join(PREVIOUS)).unwrap().len(),
            FILE_LIMIT
        );
        assert_eq!(
            fs::metadata(temp.path().join(CURRENT)).unwrap().len(),
            RECORD_LIMIT as u64
        );
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
    }

    #[test]
    fn a_large_record_preserves_its_event_and_marks_omitted_fields() {
        let diagnostics = Diagnostics::in_memory();
        diagnostics.record(
            Level::Error,
            "test.large",
            (0..RECORD_LIMIT).map(|_| ("value", Field::Count(1))),
        );
        let journal = diagnostics.0.journal();
        let record = journal.recent.front().unwrap();
        assert!(record.bytes.len() <= RECORD_LIMIT);
        let row = parse_json(&record.bytes).unwrap();
        assert_eq!(row.get_str("event"), Some("test.large"));
        assert!(row.get("fields").unwrap().get_bool("fields_omitted", false));
    }

    #[test]
    fn a_stalled_writer_does_not_block_recording_or_status_reads() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("journal");
        let diagnostics = Diagnostics::new(Some(dir.clone()), true);
        let gate = diagnostics.0.disk_gate();
        let producer = diagnostics.clone();
        let (done, recorded) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            producer.started("test");
            done.send(producer.is_memory_only()).unwrap();
        });
        let result = recorded.recv_timeout(Duration::from_secs(2));
        assert!(!dir.exists());
        drop(gate);
        thread.join().unwrap();
        assert!(!result.unwrap());
        diagnostics.finished(true);
        assert_eq!(
            fs::read_to_string(dir.join(CURRENT))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    #[test]
    fn writer_retries_temporary_contention_without_new_events() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("journal");
        let lock = write_lock(&dir, false).unwrap();
        let diagnostics = Diagnostics::new(Some(dir.clone()), true);
        diagnostics.started("test");
        let wait_for = |ready: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !ready() {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for(&|| diagnostics.is_memory_only());
        drop(lock);
        wait_for(&|| !diagnostics.is_memory_only());
        assert_eq!(
            fs::read_to_string(dir.join(CURRENT))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    #[test]
    fn export_salvages_healthy_records_and_reports_read_errors_and_malformed_rows() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("journal");
        let diagnostics = Diagnostics::new(Some(dir.clone()), false);
        diagnostics.started("test");
        assert!(flush(&diagnostics));
        let current = dir.join(CURRENT);
        let previous = dir.join(PREVIOUS);
        fs::rename(&current, &previous).unwrap();
        fs::create_dir(&current).unwrap();
        File::options()
            .append(true)
            .open(&previous)
            .unwrap()
            .write_all(b"{\"private\":\"fixture payload\"}\n\xff\n{\"torn\":")
            .unwrap();
        diagnostics.outcome("app.finished", true, []);
        let report = temp.path().join("report.jsonl");
        assert!(diagnostics.export(&report).unwrap().has_gaps);
        let text = fs::read_to_string(report).unwrap();
        let rows: Vec<_> = text.lines().map(|line| parse_json(line).unwrap()).collect();
        assert_eq!(rows.len(), 3, "{text}");
        assert_eq!(rows[1].get_str("event"), Some("app.started"));
        assert_eq!(rows[2].get_str("event"), Some("app.finished"));
        assert_eq!(
            rows[0].get("current").unwrap().get_str("status"),
            Some("read_error")
        );
        assert_eq!(
            rows[0]
                .get("previous")
                .unwrap()
                .get("skipped_records")
                .and_then(JsonValue::as_i64),
            Some(3)
        );
        assert!(current.is_dir());
    }
}

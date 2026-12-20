// SPDX-License-Identifier: GPL-3.0-only
//! Disposable per-directory index snapshots. Probe for a free slot before
//! evicting and always validate the root, filename and table. The cache is
//! not authoritative for filesystem paths, offsets, or image data.

use std::collections::{HashMap, HashSet, hash_map::DefaultHasher};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::{self, BufReader, BufWriter, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::core::archive::npk::AssetTable;

// Bump for any change to row decoding, normalization, or the wire format.
const MAGIC: &[u8; 8] = b"AFNPK\0\0\x03";
const SLOTS: u64 = 16;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const IO_CHUNK: usize = 256 * 1024;
const MAX_PACKS: usize = 65_536;
const MAX_NAME: usize = 1024; // A decoded 256-byte slot plus the sprite prefix.
const HEADER: usize = 8 + 8 + 4; // magic, root id, CRC32

/// Per-mount counters. Fetching a snapshot never initiates I/O or a scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexCacheStats {
    /// A cache directory was configured (not a guarantee of writability).
    pub enabled: bool,
    /// Packs whose normalized rows were reused after checking the live table.
    pub hits: usize,
    /// Packs not served by the enabled cache, including invalid NPKs.
    pub misses: usize,
    /// Packs sent down the normal scan path, including failures and disabled runs.
    pub scanned: usize,
    /// Successfully published snapshots, not individual packs.
    pub writes: usize,
    /// Publications skipped because another writer held the lock too long.
    pub busy: usize,
    /// Cache I/O, format and capacity failures, not invalid NPKs.
    pub errors: usize,
}

pub(super) fn directory() -> Option<PathBuf> {
    use std::env::var_os;
    if var_os("ARAD_FORGE_NPK_CACHE_DISABLE").is_some_and(|v| v != "0" && !v.is_empty()) {
        return None;
    }
    let absolute = |key| var_os(key).map(PathBuf::from).filter(|p| p.is_absolute());
    if var_os("ARAD_FORGE_NPK_CACHE_DIR").is_some() {
        return absolute("ARAD_FORGE_NPK_CACHE_DIR");
    }
    #[cfg(windows)]
    let base = absolute("LOCALAPPDATA")?;
    #[cfg(target_os = "macos")]
    let base = absolute("HOME")?.join("Library/Caches");
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = absolute("XDG_CACHE_HOME").or_else(|| absolute("HOME").map(|p| p.join(".cache")))?;
    Some(base.join("AradForge").join("npk-index"))
}

// Check the nearest existing ancestor *before* creating any directory, also
// when the override is a link into ImagePacks2 or its enclosing client.
fn slot(dir: &Path, root: &Path) -> io::Result<(PathBuf, u64)> {
    let canonical = root.canonicalize()?;
    let mut hasher = DefaultHasher::new();
    canonical.hash(&mut hasher);
    let id = hasher.finish();
    if !dir.is_absolute() || dir.components().any(|c| c == Component::ParentDir) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut existing = dir;
    while !existing.try_exists()? {
        existing = existing.parent().ok_or(ErrorKind::InvalidInput)?;
    }
    let resolved = existing
        .canonicalize()?
        .join(dir.strip_prefix(existing).unwrap());
    let client = |path: &Path| {
        path.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("ImagePacks2"))
    };
    if resolved.starts_with(&canonical)
        || (client(&canonical) && canonical.parent().is_some_and(|p| resolved.starts_with(p)))
        || (client(root)
            && resolved.starts_with(
                std::path::absolute(root)?
                    .parent()
                    .ok_or(ErrorKind::InvalidInput)?
                    .canonicalize()?,
            ))
    {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok((snapshot_path(&resolved, id)?, id))
}

// Comparing the low bits alone makes two frequently switched libraries evict
// each other even when the other slots are empty. Inspect just the header on
// collisions; the full snapshot is validated separately by Snapshot::load.
fn snapshot_path(dir: &Path, id: u64) -> io::Result<PathBuf> {
    let home = id % SLOTS;
    let path_at = |index| dir.join(format!("npk-{index:02x}.idx"));
    // Deleting a cache file or interrupting an older writer can leave a
    // hole before a displaced entry. Prefer an existing match to any hole.
    let mut reusable = None;
    let mut eviction = None;
    for offset in 0..SLOTS {
        let path = path_at((home + offset) % SLOTS);
        match regular_file(&path) {
            // An unusable slot must not disable unrelated libraries or be overwritten.
            Err(_) => continue,
            Ok(false) => (),
            Ok(true) => {
                let mut header = [0; HEADER];
                match File::open(&path).and_then(|mut file| file.read_exact(&mut header)) {
                    Ok(()) if &header[..8] == MAGIC => {
                        if header[8..16] == id.to_le_bytes() {
                            return Ok(path);
                        }
                        eviction.get_or_insert(path);
                        continue;
                    }
                    Err(e) if e.kind() != ErrorKind::UnexpectedEof => continue,
                    _ => (),
                }
            }
        }
        reusable.get_or_insert(path);
    }
    reusable
        .or(eviction)
        .ok_or_else(|| ErrorKind::NotFound.into())
}

pub(super) struct Row {
    pub path: String,
    pub empty: bool,
}

struct Record {
    fingerprint: u64,
    rows: Vec<u8>,
}

impl Record {
    fn decode(&self, count: usize, active: &impl Fn() -> bool) -> Option<Vec<Row>> {
        let mut bytes = self.rows.as_slice();
        let mut rows = Vec::with_capacity(count.min(bytes.len() / 3));
        while !bytes.is_empty() {
            if rows.len().is_multiple_of(256) && !active() {
                return None;
            }
            let tag = u16::from_le_bytes(bytes.split_off(..2)?.try_into().ok()?);
            let len = (tag >> 1) as usize;
            if !(1..=MAX_NAME).contains(&len) || rows.len() == count {
                return None;
            }
            let path = std::str::from_utf8(bytes.split_off(..len)?).ok()?;
            rows.push(Row {
                path: path.to_owned(),
                empty: tag & 1 != 0,
            });
        }
        Some(rows)
    }

    fn encode(fingerprint: u64, rows: &[Row], active: &impl Fn() -> bool) -> Option<Self> {
        let mut len = 0;
        for chunk in rows.chunks(256) {
            if !active() {
                return None;
            }
            len += chunk.iter().map(|r| 2 + r.path.len()).sum::<usize>();
            if len > MAX_BYTES {
                return None;
            }
        }
        let mut bytes = Vec::with_capacity(len);
        for (i, row) in rows.iter().enumerate() {
            if i.is_multiple_of(256) && !active() {
                return None;
            }
            if row.path.len() > MAX_NAME || row.path.is_empty() {
                return None;
            }
            let tag = (row.path.len() as u16) << 1 | u16::from(row.empty);
            bytes.extend_from_slice(&tag.to_le_bytes());
            bytes.extend_from_slice(row.path.as_bytes());
        }
        Some(Self {
            fingerprint,
            rows: bytes,
        })
    }
}

#[derive(Default)]
struct Snapshot {
    records: HashMap<String, Record>,
    size: usize,
}

impl Snapshot {
    fn insert(&mut self, name: &str, record: Record) -> io::Result<()> {
        let size = self.size + 2 + name.len() + 8 + 4 + record.rows.len();
        if name.len() > MAX_NAME || size + HEADER > MAX_BYTES || self.records.len() >= MAX_PACKS {
            return Err(ErrorKind::FileTooLarge.into());
        }
        self.size = size;
        self.records.insert(name.to_owned(), record);
        Ok(())
    }

    fn load(
        path: &Path,
        id: u64,
        prefix: Option<&str>,
        active: &impl Fn() -> bool,
    ) -> io::Result<Self> {
        let mut snapshot = Self::default();
        visit_records(
            path,
            id,
            active,
            |name| prefix.is_none_or(|p| name.starts_with(p)),
            |name, record| snapshot.insert(name, record),
        )?;
        Ok(snapshot)
    }

    fn publish(
        &self,
        path: &Path,
        id: u64,
        merge: Option<&HashMap<String, Arc<Path>>>,
        active: &impl Fn() -> bool,
    ) -> io::Result<()> {
        check_active(active)?;
        // Append the previous generation one record at a time. The temporary file
        // cannot be published until the *entire* old payload has passed its CRC.
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        {
            let mut writer = BufWriter::with_capacity(64 * 1024, temp.as_file_mut());
            writer.write_all(MAGIC)?;
            writer.write_all(&id.to_le_bytes())?;
            writer.write_all(&[0; 4])?;
            let mut crc = crc32fast::Hasher::new();
            let mut size = HEADER;
            let mut count = 0;
            let mut append = |name: &str, record: &Record| -> io::Result<()> {
                if count % 256 == 0 {
                    check_active(active)?;
                }
                count += 1;
                size += 14 + name.len() + record.rows.len();
                if size > MAX_BYTES || count > MAX_PACKS {
                    return Err(ErrorKind::FileTooLarge.into());
                }
                for bytes in [
                    &(name.len() as u16).to_le_bytes()[..],
                    name.as_bytes(),
                    &record.fingerprint.to_le_bytes(),
                    &(record.rows.len() as u32).to_le_bytes(),
                ] {
                    writer.write_all(bytes)?;
                    crc.update(bytes);
                }
                for bytes in record.rows.chunks(IO_CHUNK) {
                    check_active(active)?;
                    writer.write_all(bytes)?;
                    crc.update(bytes);
                }
                Ok(())
            };
            for (name, record) in &self.records {
                append(name, record)?;
            }
            if let Some(live) = merge {
                visit_records(
                    path,
                    id,
                    active,
                    |name| live.contains_key(name) && !self.records.contains_key(name),
                    |name, record| append(name, &record),
                )?;
            }
            writer.seek(SeekFrom::Start((HEADER - 4) as u64))?;
            writer.write_all(&crc.finalize().to_le_bytes())?;
            writer.flush()?;
        }
        // Windows may refuse replacement while another reader briefly has
        // the destination open. Retry the *same* temp file, never unlink the
        // old snapshot, and bound the time spent holding the writer lock.
        let mut attempt = 0;
        loop {
            check_active(active)?;
            match temp.persist(path) {
                Ok(_) => return Ok(()),
                Err(e)
                    if cfg!(windows)
                        && attempt < 4
                        && matches!(e.error.raw_os_error(), Some(5 | 32)) =>
                {
                    temp = e.file;
                    std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
                    attempt += 1;
                }
                Err(e) => return Err(e.error),
            }
        }
    }
}

// Interrupted is retried automatically by read_exact/write_all. Use a
// distinct non-retryable result and let the temporary file drop on cancel.
fn check_active(active: &impl Fn() -> bool) -> io::Result<()> {
    if active() {
        Ok(())
    } else {
        Err(ErrorKind::ConnectionAborted.into())
    }
}

// Hash at the I/O boundary, not once per tiny field. Even skipped records
// contribute to the checksum. Never map a mutable, disposable cache file.
struct CheckedInput<'a, F> {
    file: File,
    crc: crc32fast::Hasher,
    active: &'a F,
}

impl<F: Fn() -> bool> Read for CheckedInput<'_, F> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        check_active(self.active)?;
        let limit = buffer.len().min(IO_CHUNK);
        let n = self.file.read(&mut buffer[..limit])?;
        self.crc.update(&buffer[..n]);
        Ok(n)
    }
}

/// The visitor may only populate disposable state: a late error invalidates
/// everything it has seen. Validate lengths before allocation, including when
/// a record is not needed by the current prefix.
fn visit_records(
    path: &Path,
    id: u64,
    active: &impl Fn() -> bool,
    keep: impl Fn(&str) -> bool,
    mut visit: impl FnMut(&str, Record) -> io::Result<()>,
) -> io::Result<()> {
    if !regular_file(path)? {
        return Ok(());
    }
    let mut file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || !(HEADER as u64..=MAX_BYTES as u64).contains(&meta.len()) {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut header = [0; HEADER];
    file.read_exact(&mut header)?;
    if &header[..8] != MAGIC {
        return Err(ErrorKind::InvalidData.into());
    }
    if header[8..16] != id.to_le_bytes() {
        return Ok(());
    }
    let mut reader = BufReader::with_capacity(
        64 * 1024,
        CheckedInput {
            file,
            crc: crc32fast::Hasher::new(),
            active,
        },
    );
    let mut remaining = meta.len() as usize - HEADER;
    let mut seen = HashSet::new();
    let mut fields = [0; MAX_NAME + 12];
    while remaining != 0 {
        if remaining < 14 || seen.len() >= MAX_PACKS {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut n = [0; 2];
        reader.read_exact(&mut n)?;
        let n = u16::from_le_bytes(n) as usize;
        if !(1..=MAX_NAME).contains(&n) || remaining < n + 14 {
            return Err(ErrorKind::InvalidData.into());
        }
        reader.read_exact(&mut fields[..n + 12])?;
        let name = std::str::from_utf8(&fields[..n]).map_err(|_| ErrorKind::InvalidData)?;
        let fingerprint = u64::from_le_bytes(fields[n..n + 8].try_into().unwrap());
        let len = u32::from_le_bytes(fields[n + 8..n + 12].try_into().unwrap()) as usize;
        remaining -= n + 14;
        if len > remaining || !seen.insert(name.to_owned()) {
            return Err(ErrorKind::InvalidData.into());
        }
        remaining -= len;
        if keep(name) {
            let mut rows = vec![0; len];
            reader.read_exact(&mut rows)?;
            visit(name, Record { fingerprint, rows })?;
        } else if io::copy(&mut reader.by_ref().take(len as u64), &mut io::sink())? != len as u64 {
            return Err(ErrorKind::InvalidData.into());
        }
    }
    if reader.read(&mut [0])? != 0
        || reader.into_inner().crc.finalize().to_le_bytes() != header[16..]
    {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(())
}

// Do not follow a cache file link (including a dangling lock link into a
// client). Avoid opening devices and pipes as well.
fn regular_file(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(ErrorKind::InvalidData.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn writer_lock(path: &Path, active: &impl Fn() -> bool) -> io::Result<Option<File>> {
    regular_file(path)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // A stalled writer must not hang a foreground lookup indefinitely.
    for _ in 0..50 {
        check_active(active)?;
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(2))
            }
            Err(std::fs::TryLockError::Error(err)) => return Err(err),
        }
    }
    Ok(None)
}

/// Shared only by the bounded worker group of one prefix/full scan.
pub(super) struct Scan {
    path: PathBuf,
    id: u64,
    snapshot: Mutex<Snapshot>,
    updates: Mutex<Snapshot>,
}

impl Scan {
    pub fn begin(
        dir: &Path,
        root: &Path,
        prefix: Option<&str>,
        active: &impl Fn() -> bool,
        stats: &mut IndexCacheStats,
    ) -> Option<Self> {
        let Ok((path, id)) = slot(dir, root) else {
            stats.errors += 1;
            return None;
        };
        let snapshot = Snapshot::load(&path, id, prefix, active).unwrap_or_else(|_| {
            stats.errors += usize::from(active());
            Snapshot::default()
        });
        Some(Self {
            path,
            id,
            snapshot: Mutex::new(snapshot),
            updates: Mutex::default(),
        })
    }

    // One lookup per pack per scan. Release its encoded bytes before the
    // ordered in-memory index has finished growing, not at the end of the scan.
    fn take(&self, name: &str) -> Option<Record> {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .records
            .remove(name)
    }

    pub fn finish(
        self,
        live: &HashMap<String, Arc<Path>>,
        active: &impl Fn() -> bool,
        stats: &mut IndexCacheStats,
    ) {
        let updates = self.updates.into_inner().unwrap_or_else(|e| e.into_inner());
        let snapshot = self
            .snapshot
            .into_inner()
            .unwrap_or_else(|e| e.into_inner());
        if updates.records.is_empty() && snapshot.records.keys().all(|k| live.contains_key(k)) {
            return;
        }
        // The merge reads the latest version under the lock, not this earlier copy.
        drop(snapshot);
        let publish = || -> io::Result<bool> {
            // Serialize only the read/merge/rename, never NPK I/O. Merge the
            // latest snapshot so concurrent prefix scans don't erase each other.
            let dir = self.path.parent().unwrap();
            fs::create_dir_all(dir)?;
            let Some(_lock) = writer_lock(&dir.join("npk-index.lock"), active)? else {
                check_active(active)?;
                return Ok(false);
            };
            // Another root may have claimed our first choice during the scan.
            let path = snapshot_path(dir, self.id)?;
            let merge = (updates.records.len() < live.len()).then_some(live);
            match updates.publish(&path, self.id, merge, active) {
                // Rebuild a known-bad snapshot, but preserve the old generation
                // on transient I/O errors or if the combined budget is exceeded.
                Err(e) if merge.is_some() && e.kind() == ErrorKind::InvalidData => {
                    updates.publish(&path, self.id, None, active)?;
                }
                result => result?,
            }
            Ok(true)
        };
        match publish() {
            Ok(true) => stats.writes += 1,
            Ok(false) => stats.busy += 1,
            Err(e) if e.kind() == ErrorKind::ConnectionAborted && !active() => (),
            Err(_) => stats.errors += 1,
        }
    }
}

#[derive(Default)]
pub(super) struct PackRows {
    pub rows: Option<Vec<Row>>,
    hit: bool,
    errors: usize,
}

impl PackRows {
    pub fn count(&self, stats: &mut IndexCacheStats) {
        stats.hits += usize::from(self.hit);
        stats.scanned += usize::from(!self.hit);
        stats.misses += usize::from(stats.enabled && !self.hit);
        stats.errors += self.errors;
    }

    fn read(
        cache: Option<&Scan>,
        name: &str,
        path: &Path,
        active: &impl Fn() -> bool,
    ) -> Option<Self> {
        let mut result = Self::default();
        let Ok(table) = AssetTable::read(path, active) else {
            return active().then_some(result);
        };
        let key = match cache {
            Some(cache) => Some((cache, table.fingerprint(active)?)),
            None => None,
        };
        if let Some((cache, fingerprint)) = key
            && let Some(record) = cache.take(name)
            && record.fingerprint == fingerprint
        {
            if let Some(rows) = record.decode(table.count(), active) {
                result.hit = true;
                result.rows = Some(rows);
                return active().then_some(result);
            }
            if !active() {
                return None;
            }
            result.errors += 1;
        }
        let rows: Vec<_> = table
            .rows(active)
            .map(|entry| Row {
                path: entry.path_lower,
                empty: entry.size == 0,
            })
            .collect();
        if !active() {
            return None;
        }
        if let Some((cache, fingerprint)) = key
            && Record::encode(fingerprint, &rows, active).is_none_or(|record| {
                cache
                    .updates
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(name, record)
                    .is_err()
            })
        {
            result.errors += 1;
        }
        result.rows = Some(rows);
        active().then_some(result)
    }
}

/// Pipeline header validation with ordered-map insertion. Bound outstanding
/// rows as well as handles; large packs bypass the queue. Don't use Rayon:
/// a worker in that pool may itself be waiting on the library scan lock.
pub(super) fn scan_packs(
    cache: Option<&Scan>,
    packs: &[(&String, &Arc<Path>)],
    active: &(impl Fn() -> bool + Sync),
    merge: impl Fn(&str, &Arc<Path>, PackRows) + Sync,
) {
    let serial = |batch: &[(&String, &Arc<Path>)]| {
        for &(name, path) in batch {
            if !active() {
                break;
            }
            let Some(result) = PackRows::read(cache, name, path, active) else {
                break;
            };
            merge(name, path, result);
        }
    };
    if packs.len() < 32 {
        return serial(packs);
    }
    // Warm scans are dominated by opening small files, not decoding rows.
    let workers = if cache.is_some_and(|c| {
        !c.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .records
            .is_empty()
    }) {
        10
    } else {
        4
    };
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::sync_channel(16);
        let merge = &merge;
        for batch in packs.chunks(packs.len().div_ceil(workers)) {
            let sender = tx.clone();
            let run = move || {
                for &(name, path) in batch {
                    if !active() {
                        break;
                    }
                    let Some(result) = PackRows::read(cache, name, path, active) else {
                        break;
                    };
                    if result.rows.as_ref().is_some_and(|r| r.len() > 1024) {
                        merge(name, path, result);
                    } else if sender.send((name, path, result)).is_err() {
                        return;
                    }
                }
            };
            if std::thread::Builder::new()
                .spawn_scoped(scope, run)
                .is_err()
            {
                serial(batch);
            }
        }
        drop(tx);
        for (name, path, result) in rx {
            merge(name, path, result);
        }
    });
}

#[cfg(test)]
mod tests;

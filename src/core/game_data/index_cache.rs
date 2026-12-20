// SPDX-License-Identifier: GPL-3.0-only
//! Disposable version-keyed binary disk snapshots for visual-workbench indexes
//! (`GameIndex` Phase 2 metadata + Phase 3 columnar item names/summaries, quest summaries,
//! dungeon/APC names).
//!
//! Snapshots are strictly read/written for unmodified disk-backed archives via safe `fs::read`
//! and atomic rename (never memory-mapped, avoiding Windows 16-slot file-lock conflicts) and
//! compressed with LZ4 for sub-20 ms warm startup.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::hash::Hasher;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, UNIX_EPOCH};

use rustc_hash::FxHasher;

use crate::core::archive::Source;

use super::index::{NpcSummary, ShopSummary, SkillGroup, SkillJob, SkillSummary};
use super::item::{ItemKind, PART_OPTIONS, PackedItemSummary, SUBTYPE_OPTIONS};
use super::{ConditionKind, Entry, Icon, QuestSummary, SkillLearning};

// Bump magic on any wire format change, and `INDEX_SCHEMA_VERSION` on extractor/table changes.
const MAGIC_INDEX_V3: &[u8; 8] = b"AFPVFI\0\x03";
const INDEX_SCHEMA_VERSION: u32 = 2;
const SLOTS: u64 = 16;
const HEADER_LEN: usize = 8 + 8 + 4 + 4; // magic + slot_id + payload_crc32 + uncompressed_len
const MAX_SNAPSHOT_BYTES: usize = 96 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArchiveCacheKey {
    slot_id: u64,
    archive_parent: PathBuf,
    canonical_path: String,
    file_len: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
    sample_crc32: u32,
    version_key: String,
    encoding: String,
    encoding_auto: bool,
    ref_digest: Option<(u64, u32)>,
}

fn hash_str(h: &mut FxHasher, s: &str) {
    h.write_u64(s.len() as u64);
    h.write(s.as_bytes());
}

impl ArchiveCacheKey {
    pub(crate) fn from_source(source: &Source) -> Option<Self> {
        if !source.is_clean_disk_snapshot_target() {
            return None;
        }
        let path = source.source_path()?;
        let canonical = path.canonicalize().ok()?;
        let archive_parent = canonical.parent()?.to_path_buf();
        let meta = fs::metadata(&canonical).ok()?;
        let (file_len, sample_crc32) = source.mapped_sample_digest()?;
        if meta.len() != file_len {
            return None;
        }
        let (mtime_secs, mtime_nanos) = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or((0, 0), |d| (d.as_secs(), d.subsec_nanos()));
        let canonical_path = canonical.to_string_lossy().into_owned();
        let version_key = source.version_key();
        let encoding = source.effective_encoding().short_name().to_owned();
        let encoding_auto = source.is_encoding_auto();
        let ref_digest = source
            .reference_directory_digest()
            .map(|(len, crc)| (len as u64, crc));

        let mut hasher = FxHasher::default();
        hash_str(&mut hasher, &canonical_path);
        hash_str(&mut hasher, &version_key);
        hash_str(&mut hasher, &encoding);
        hasher.write_u8(u8::from(encoding_auto));
        match ref_digest {
            Some((len, crc)) => {
                hasher.write_u8(1);
                hasher.write_u64(len);
                hasher.write_u32(crc);
            }
            None => hasher.write_u8(0),
        }
        let slot_id = hasher.finish();

        Some(Self {
            slot_id,
            archive_parent,
            canonical_path,
            file_len,
            mtime_secs,
            mtime_nanos,
            sample_crc32,
            version_key,
            encoding,
            encoding_auto,
            ref_digest,
        })
    }

    fn write_to(&self, out: &mut Vec<u8>) {
        write_str(out, &self.canonical_path);
        out.extend_from_slice(&self.file_len.to_le_bytes());
        out.extend_from_slice(&self.mtime_secs.to_le_bytes());
        out.extend_from_slice(&self.mtime_nanos.to_le_bytes());
        out.extend_from_slice(&self.sample_crc32.to_le_bytes());
        write_str(out, &self.version_key);
        write_str(out, &self.encoding);
        out.push(u8::from(self.encoding_auto));
        match self.ref_digest {
            Some((len, crc)) => {
                out.push(1);
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(&crc.to_le_bytes());
            }
            None => out.push(0),
        }
    }

    fn matches_reader(&self, cur: &mut Reader<'_>) -> Option<bool> {
        let canonical_path = cur.read_str()?;
        let file_len = cur.read_u64()?;
        let mtime_secs = cur.read_u64()?;
        let mtime_nanos = cur.read_u32()?;
        let sample_crc32 = cur.read_u32()?;
        let version_key = cur.read_str()?;
        let encoding = cur.read_str()?;
        let encoding_auto = cur.read_u8()? != 0;
        let ref_digest = match cur.read_u8()? {
            0 => None,
            1 => Some((cur.read_u64()?, cur.read_u32()?)),
            _ => return None,
        };
        Some(
            canonical_path == self.canonical_path
                && file_len == self.file_len
                && mtime_secs == self.mtime_secs
                && mtime_nanos == self.mtime_nanos
                && sample_crc32 == self.sample_crc32
                && version_key == self.version_key
                && encoding == self.encoding
                && encoding_auto == self.encoding_auto
                && ref_digest == self.ref_digest,
        )
    }
}

pub(crate) struct IndexSnapshot {
    pub shop_info: HashMap<String, ShopSummary>,
    pub npc_info: HashMap<i32, NpcSummary>,
    pub skill_info: HashMap<String, SkillSummary>,
    pub trainers: BTreeMap<String, BTreeMap<i32, Vec<String>>>,
    pub skill_growtypes: Vec<(bool, Vec<SkillJob>)>,
    pub dungeon_names: HashMap<i32, String>,
    pub apc_names: HashMap<i32, String>,
    pub quest_info: HashMap<String, QuestSummary>,
    pub item_name_offs: Box<[u32]>,
    pub item_name_blob: Box<str>,
    pub item_summaries: Box<[PackedItemSummary]>,
}

pub(crate) struct IndexSnapshotRef<'a> {
    pub shop_info: &'a HashMap<String, ShopSummary>,
    pub npc_info: &'a HashMap<i32, NpcSummary>,
    pub skill_info: &'a HashMap<String, SkillSummary>,
    pub trainers: &'a BTreeMap<String, BTreeMap<i32, Vec<String>>>,
    pub skills: &'a [SkillGroup],
    pub dungeon_names: &'a HashMap<i32, String>,
    pub apc_names: &'a HashMap<i32, String>,
    pub quest_info: &'a HashMap<String, QuestSummary>,
    pub item_name_offs: &'a [u32],
    pub item_name_blob: &'a str,
    pub item_summaries: &'a [PackedItemSummary],
}

/// User-configurable runtime policy for the visual-workbench disk index cache.
/// Environment variables (`ARAD_FORGE_PVF_CACHE_DISABLE`, `ARAD_FORGE_PVF_CACHE_DIR`)
/// always take precedence over runtime settings when set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexCacheConfig {
    pub enabled: bool,
    /// Custom absolute directory override; empty uses the OS default cache directory.
    pub custom_dir: String,
}

impl Default for IndexCacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            custom_dir: String::new(),
        }
    }
}

/// Resolved effective state of the disk index cache directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheDirSource {
    /// Disabled via `ARAD_FORGE_PVF_CACHE_DISABLE`.
    EnvDisabled,
    /// Disabled via application settings.
    SettingDisabled,
    /// Overridden via `ARAD_FORGE_PVF_CACHE_DIR`.
    EnvDir(PathBuf),
    /// Configured via a custom directory in application settings.
    CustomDir(PathBuf),
    /// Using the OS default cache directory.
    DefaultDir(PathBuf),
    /// No valid cache directory could be resolved.
    Unavailable,
}

impl CacheDirSource {
    pub fn active_dir(&self) -> Option<&Path> {
        match self {
            Self::EnvDir(p) | Self::CustomDir(p) | Self::DefaultDir(p) => Some(p.as_path()),
            Self::EnvDisabled | Self::SettingDisabled | Self::Unavailable => None,
        }
    }
}

/// Disk footprint of AradForge cache slot files in a cache directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheUsage {
    pub current_files: usize,
    pub current_bytes: u64,
    pub legacy_files: usize,
    pub legacy_bytes: u64,
}

impl CacheUsage {
    pub fn total_files(&self) -> usize {
        self.current_files + self.legacy_files
    }

    pub fn total_bytes(&self) -> u64 {
        self.current_bytes + self.legacy_bytes
    }
}

static RUNTIME_CACHE_CONFIG: OnceLock<RwLock<IndexCacheConfig>> = OnceLock::new();

fn runtime_config_lock() -> &'static RwLock<IndexCacheConfig> {
    RUNTIME_CACHE_CONFIG.get_or_init(|| RwLock::new(IndexCacheConfig::default()))
}

/// Applies runtime disk-cache preferences (called at startup and whenever settings change).
pub fn apply_cache_config(config: IndexCacheConfig) {
    let mut guard = runtime_config_lock()
        .write()
        .unwrap_or_else(|e| e.into_inner());
    *guard = config;
}

/// Returns the OS default directory for PVF visual-workbench index caches.
pub fn default_cache_directory() -> Option<PathBuf> {
    use std::env::var_os;
    let absolute = |key| var_os(key).map(PathBuf::from).filter(|p| p.is_absolute());
    #[cfg(windows)]
    let base = absolute("LOCALAPPDATA")?;
    #[cfg(target_os = "macos")]
    let base = absolute("HOME")?.join("Library/Caches");
    #[cfg(not(any(windows, target_os = "macos")))]
    let base = absolute("XDG_CACHE_HOME").or_else(|| absolute("HOME").map(|p| p.join(".cache")))?;
    Some(base.join("AradForge").join("pvf-index"))
}

/// Validates a user-entered custom cache directory string.
/// Returns `Ok(None)` when blank (revert to OS default).
pub fn validate_custom_cache_dir(
    raw: &str,
    archive_parent: Option<&Path>,
) -> Result<Option<PathBuf>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.contains('\0') {
        return Err("缓存目录路径包含无效字符".into());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("缓存目录必须是绝对路径".into());
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err("缓存目录路径不能包含上级目录跳转（..）".into());
    }
    if let Ok(meta) = fs::symlink_metadata(&path)
        && !meta.file_type().is_dir()
    {
        return Err("所选路径不是有效目录".into());
    }
    if let Some(parent) = archive_parent {
        let canonical_parent = parent
            .canonicalize()
            .unwrap_or_else(|_| parent.to_path_buf());
        if validated_dir(&path, &canonical_parent).is_err() {
            return Err("缓存目录不能位于当前封包所在目录内".into());
        }
    }
    Ok(Some(path))
}

/// Resolves the effective cache directory for an explicit [`IndexCacheConfig`], honoring
/// environment variable overrides before the provided settings.
pub fn resolve_cache_status_for(cfg: &IndexCacheConfig) -> CacheDirSource {
    use std::env::var_os;
    if var_os("ARAD_FORGE_PVF_CACHE_DISABLE").is_some_and(|v| v != "0" && !v.is_empty()) {
        return CacheDirSource::EnvDisabled;
    }
    if !cfg.enabled {
        return CacheDirSource::SettingDisabled;
    }
    if let Some(env_raw) = var_os("ARAD_FORGE_PVF_CACHE_DIR") {
        let path = PathBuf::from(env_raw);
        if path.is_absolute() && !path.components().any(|c| c == Component::ParentDir) {
            return CacheDirSource::EnvDir(path);
        }
        return CacheDirSource::Unavailable;
    }
    let custom = cfg.custom_dir.trim();
    if !custom.is_empty() {
        let path = PathBuf::from(custom);
        if path.is_absolute() && !path.components().any(|c| c == Component::ParentDir) {
            return CacheDirSource::CustomDir(path);
        }
        return CacheDirSource::Unavailable;
    }
    default_cache_directory().map_or(CacheDirSource::Unavailable, CacheDirSource::DefaultDir)
}

/// Resolves the effective cache directory and its controlling source, honoring environment
/// variable overrides before runtime UI settings.
pub fn resolve_cache_status() -> CacheDirSource {
    let cfg = runtime_config_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    resolve_cache_status_for(&cfg)
}

fn cache_directory() -> Option<PathBuf> {
    resolve_cache_status().active_dir().map(Path::to_path_buf)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotKind {
    Current,
    Legacy,
}

fn classify_cache_slot_file(name: &str) -> Option<SlotKind> {
    let (prefix, rest) = name.split_once('-')?;
    let hex = rest.strip_suffix(".idx")?;
    if hex.len() != 2 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match prefix {
        "index" => Some(SlotKind::Current),
        "codex" | "heavy" => Some(SlotKind::Legacy),
        _ => None,
    }
}

/// Inspects AradForge's own `*.idx` cache slot files in `dir` without traversing subdirectories.
pub fn inspect_cache_usage(dir: &Path) -> CacheUsage {
    let mut usage = CacheUsage::default();
    let Ok(entries) = fs::read_dir(dir) else {
        return usage;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(kind) = name.to_str().and_then(classify_cache_slot_file) else {
            continue;
        };
        let bytes = entry.metadata().map_or(0, |m| m.len());
        match kind {
            SlotKind::Current => {
                usage.current_files += 1;
                usage.current_bytes = usage.current_bytes.saturating_add(bytes);
            }
            SlotKind::Legacy => {
                usage.legacy_files += 1;
                usage.legacy_bytes = usage.legacy_bytes.saturating_add(bytes);
            }
        }
    }
    usage
}

/// Safely removes only AradForge's own `index-XX.idx` / legacy `codex-XX.idx` / `heavy-XX.idx`
/// files inside `dir`, leaving any unrelated user files untouched.
pub fn clear_cache_dir(dir: &Path) -> io::Result<(usize, u64)> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(e),
    };
    let mut removed = 0usize;
    let mut freed = 0u64;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        if name.to_str().and_then(classify_cache_slot_file).is_none() {
            continue;
        }
        let bytes = entry.metadata().map_or(0, |m| m.len());
        if fs::remove_file(entry.path()).is_ok() {
            removed += 1;
            freed = freed.saturating_add(bytes);
        }
    }
    Ok((removed, freed))
}

fn validated_dir(dir: &Path, archive_parent: &Path) -> io::Result<PathBuf> {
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
    if resolved.starts_with(archive_parent) {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(resolved)
}

fn regular_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(true),
        Ok(_) => Err(ErrorKind::InvalidData.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn find_matching_slot(dir: &Path, prefix: &str, magic: &[u8; 8], slot_id: u64) -> Option<PathBuf> {
    let home = slot_id % SLOTS;
    for offset in 0..SLOTS {
        let idx = (home + offset) % SLOTS;
        let path = dir.join(format!("{prefix}-{idx:02x}.idx"));
        if !matches!(regular_file(&path), Ok(true)) {
            continue;
        }
        let mut header = [0u8; HEADER_LEN];
        if File::open(&path)
            .and_then(|mut f| f.read_exact(&mut header))
            .is_ok()
            && &header[..8] == magic
            && header[8..16] == slot_id.to_le_bytes()
        {
            return Some(path);
        }
    }
    None
}

fn select_write_slot(
    dir: &Path,
    prefix: &str,
    magic: &[u8; 8],
    slot_id: u64,
) -> io::Result<PathBuf> {
    let home = slot_id % SLOTS;
    let path_at = |idx: u64| dir.join(format!("{prefix}-{idx:02x}.idx"));
    let mut reusable = None;
    let mut eviction = None;
    for offset in 0..SLOTS {
        let path = path_at((home + offset) % SLOTS);
        match regular_file(&path) {
            Err(_) => continue,
            Ok(false) => {
                reusable.get_or_insert(path);
            }
            Ok(true) => {
                let mut header = [0u8; HEADER_LEN];
                match File::open(&path).and_then(|mut f| f.read_exact(&mut header)) {
                    Ok(()) if &header[..8] == magic => {
                        if header[8..16] == slot_id.to_le_bytes() {
                            return Ok(path);
                        }
                        eviction.get_or_insert(path);
                    }
                    Err(e) if e.kind() != ErrorKind::UnexpectedEof => continue,
                    _ => {
                        reusable.get_or_insert(path);
                    }
                }
            }
        }
    }
    reusable
        .or(eviction)
        .ok_or_else(|| ErrorKind::NotFound.into())
}

fn read_lz4_payload(
    dir: &Path,
    prefix: &str,
    magic: &[u8; 8],
    key: &ArchiveCacheKey,
) -> Option<Vec<u8>> {
    let resolved = validated_dir(dir, &key.archive_parent).ok()?;
    let path = find_matching_slot(&resolved, prefix, magic, key.slot_id)?;
    let meta = fs::metadata(&path).ok()?;
    if meta.len() < HEADER_LEN as u64 || meta.len() > MAX_SNAPSHOT_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(&path).ok()?;
    if bytes.len() < HEADER_LEN || &bytes[..8] != magic {
        return None;
    }
    if bytes[8..16] != key.slot_id.to_le_bytes() {
        return None;
    }
    let expected_crc = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    let raw_len = u32::from_le_bytes(bytes[20..24].try_into().ok()?) as usize;
    if raw_len > MAX_DECOMPRESSED_BYTES {
        return None;
    }
    let compressed = &bytes[HEADER_LEN..];
    if crc32fast::hash(compressed) != expected_crc {
        return None;
    }
    let raw = lz4_flex::block::decompress(compressed, raw_len).ok()?;
    (raw.len() == raw_len).then_some(raw)
}

fn write_lz4_payload(
    dir: &Path,
    prefix: &str,
    magic: &[u8; 8],
    key: &ArchiveCacheKey,
    raw: &[u8],
) -> io::Result<()> {
    let Ok(raw_len_u32) = u32::try_from(raw.len()) else {
        return Ok(());
    };
    if raw.len() > MAX_DECOMPRESSED_BYTES {
        return Ok(());
    }
    let resolved = validated_dir(dir, &key.archive_parent)?;
    fs::create_dir_all(&resolved)?;
    let path = select_write_slot(&resolved, prefix, magic, key.slot_id)?;

    let compressed = lz4_flex::block::compress(raw);
    if HEADER_LEN + compressed.len() > MAX_SNAPSHOT_BYTES {
        return Ok(());
    }
    let crc = crc32fast::hash(&compressed);

    let mut temp = tempfile::NamedTempFile::new_in(&resolved)?;
    {
        let file = temp.as_file_mut();
        file.write_all(magic)?;
        file.write_all(&key.slot_id.to_le_bytes())?;
        file.write_all(&crc.to_le_bytes())?;
        file.write_all(&raw_len_u32.to_le_bytes())?;
        file.write_all(&compressed)?;
        file.flush()?;
    }
    let mut attempt = 0u32;
    loop {
        match temp.persist(&path) {
            Ok(_) => return Ok(()),
            Err(e)
                if cfg!(windows)
                    && attempt < 4
                    && matches!(e.error.raw_os_error(), Some(5 | 32)) =>
            {
                temp = e.file;
                std::thread::sleep(Duration::from_millis(1 << attempt));
                attempt += 1;
            }
            Err(e) => return Err(e.error),
        }
    }
}

// ---------------------------------------------------------------------------
// Unified v3 columnar snapshot (Phase 2 + Phase 3 + PackedItemSummary)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(crate) fn index_manifest_digest(
    shops: &[Entry],
    npcs: &BTreeMap<i32, String>,
    skills: &[SkillGroup],
    characters: &HashMap<String, String>,
    dungeons: &BTreeMap<i32, String>,
    apcs: &BTreeMap<i32, String>,
    items: &[Entry],
    quests: &[Entry],
) -> u64 {
    let mut h = FxHasher::default();
    // Mix schema fingerprint so edits to `PART_OPTIONS`, `SUBTYPE_OPTIONS`, `ItemKind::ALL`,
    // or extractor logic automatically invalidate cached packed indices.
    h.write_u32(INDEX_SCHEMA_VERSION);
    h.write_usize(ItemKind::ALL.len());
    h.write_usize(PART_OPTIONS.len());
    for &(key, _) in &PART_OPTIONS {
        hash_str(&mut h, key);
    }
    h.write_usize(SUBTYPE_OPTIONS.len());
    for &(key, _) in &SUBTYPE_OPTIONS {
        hash_str(&mut h, key);
    }
    h.write_u64(shops.len() as u64);
    for e in shops {
        hash_str(&mut h, &e.path);
    }
    h.write_u64(npcs.len() as u64);
    for (&id, path) in npcs {
        h.write_i32(id);
        hash_str(&mut h, path);
    }
    h.write_u64(skills.len() as u64);
    for g in skills {
        hash_str(&mut h, &g.job);
        h.write_u64(g.skills.len() as u64);
        for e in &g.skills {
            hash_str(&mut h, &e.path);
        }
    }
    let mut chars: Vec<(&str, &str)> = characters
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    chars.sort_unstable();
    h.write_u64(chars.len() as u64);
    for (k, v) in chars {
        hash_str(&mut h, k);
        hash_str(&mut h, v);
    }
    h.write_u64(dungeons.len() as u64);
    for (&id, path) in dungeons {
        h.write_i32(id);
        hash_str(&mut h, path);
    }
    h.write_u64(apcs.len() as u64);
    for (&id, path) in apcs {
        h.write_i32(id);
        hash_str(&mut h, path);
    }
    h.write_u64(items.len() as u64);
    for e in items {
        hash_str(&mut h, &e.path);
    }
    h.write_u64(quests.len() as u64);
    for e in quests {
        hash_str(&mut h, &e.path);
    }
    h.finish()
}

pub(crate) fn load_index(
    key: &ArchiveCacheKey,
    expected_digest: u64,
    expected_items: usize,
    expected_skill_groups: usize,
) -> Option<IndexSnapshot> {
    let dir = cache_directory()?;
    load_index_in(
        &dir,
        key,
        expected_digest,
        expected_items,
        expected_skill_groups,
    )
}

pub(crate) fn store_index(key: &ArchiveCacheKey, manifest_digest: u64, snap: IndexSnapshotRef<'_>) {
    let Some(dir) = cache_directory() else {
        return;
    };
    let _ = store_index_in(&dir, key, manifest_digest, snap);
}

fn load_index_in(
    dir: &Path,
    key: &ArchiveCacheKey,
    expected_digest: u64,
    expected_items: usize,
    expected_skill_groups: usize,
) -> Option<IndexSnapshot> {
    let raw = read_lz4_payload(dir, "index", MAGIC_INDEX_V3, key)?;
    let mut cur = Reader::new(&raw);
    if !key.matches_reader(&mut cur)? {
        return None;
    }
    if cur.read_u64()? != expected_digest {
        return None;
    }

    // 1. Shops
    let shop_len = cur.read_u32()? as usize;
    let mut shop_info = HashMap::with_capacity(shop_len.min(65_536));
    for _ in 0..shop_len {
        let path = cur.read_str()?.to_owned();
        let log_only = cur.read_u8()? != 0;
        let npc = cur.read_opt_i32()?;
        let goods = cur.read_u32()? as usize;
        shop_info.insert(
            path,
            ShopSummary {
                log_only,
                npc,
                goods,
            },
        );
    }

    // 2. NPCs
    let npc_len = cur.read_u32()? as usize;
    let mut npc_info = HashMap::with_capacity(npc_len.min(65_536));
    for _ in 0..npc_len {
        let id = cur.read_i32()?;
        let name = cur.read_str()?.to_owned();
        let p_len = cur.read_u32()? as usize;
        let mut portraits = Vec::with_capacity(p_len.min(32));
        for _ in 0..p_len {
            let p = cur.read_str()?.to_owned();
            let frame = cur.read_u32()? as usize;
            portraits.push(Icon { path: p, frame });
        }
        npc_info.insert(id, NpcSummary { name, portraits });
    }

    // 3. Skills
    let skill_len = cur.read_u32()? as usize;
    let mut skill_info = HashMap::with_capacity(skill_len.min(131_072));
    for _ in 0..skill_len {
        let path = cur.read_str()?.to_owned();
        let name = cur.read_str()?.to_owned();
        let icon = match cur.read_u8()? {
            0 => None,
            1 => Some(Icon {
                path: cur.read_str()?.to_owned(),
                frame: cur.read_u32()? as usize,
            }),
            _ => return None,
        };
        let learning = read_skill_learning(&mut cur)?;
        skill_info.insert(
            path,
            SkillSummary {
                name,
                icon,
                learning,
            },
        );
    }

    // 4. Trainers
    let trainer_jobs = cur.read_u32()? as usize;
    let mut trainers: BTreeMap<String, BTreeMap<i32, Vec<String>>> = BTreeMap::new();
    for _ in 0..trainer_jobs {
        let job = cur.read_str()?.to_owned();
        let skill_count = cur.read_u32()? as usize;
        let mut by_skill = BTreeMap::new();
        for _ in 0..skill_count {
            let sid = cur.read_i32()?;
            let npc_count = cur.read_u32()? as usize;
            let mut paths = Vec::with_capacity(npc_count.min(256));
            for _ in 0..npc_count {
                paths.push(cur.read_str()?.to_owned());
            }
            by_skill.insert(sid, paths);
        }
        trainers.insert(job, by_skill);
    }

    // 5. Skill growtypes (per SkillGroup)
    let group_count = cur.read_u32()? as usize;
    if group_count != expected_skill_groups {
        return None;
    }
    let mut skill_growtypes = Vec::with_capacity(group_count);
    for _ in 0..group_count {
        let inferred = cur.read_u8()? != 0;
        let gt_len = cur.read_u32()? as usize;
        let mut growtypes = Vec::with_capacity(gt_len.min(32));
        for _ in 0..gt_len {
            let slot = cur.read_u32()? as usize;
            let name = cur.read_str()?.to_owned();
            let awakenings = [
                read_opt_string(&mut cur)?,
                read_opt_string(&mut cur)?,
                read_opt_string(&mut cur)?,
            ];
            let grants = [
                read_pair_vec(&mut cur)?,
                read_pair_vec(&mut cur)?,
                read_pair_vec(&mut cur)?,
            ];
            let stage_bits = cur.read_u8()?;
            let stages = [
                stage_bits & 1 != 0,
                stage_bits & 2 != 0,
                stage_bits & 4 != 0,
            ];
            growtypes.push(SkillJob {
                slot,
                name,
                awakenings,
                grants,
                stages,
            });
        }
        skill_growtypes.push((inferred, growtypes));
    }

    // 6. Dungeons & APCs
    let dungeon_len = cur.read_u32()? as usize;
    let mut dungeon_names = HashMap::with_capacity(dungeon_len.min(65_536));
    for _ in 0..dungeon_len {
        let id = cur.read_i32()?;
        let name = cur.read_str()?.to_owned();
        dungeon_names.insert(id, name);
    }
    let apc_len = cur.read_u32()? as usize;
    let mut apc_names = HashMap::with_capacity(apc_len.min(65_536));
    for _ in 0..apc_len {
        let id = cur.read_i32()?;
        let name = cur.read_str()?.to_owned();
        apc_names.insert(id, name);
    }

    // 7. Quests
    let quest_len = cur.read_u32()? as usize;
    let mut quest_info = HashMap::with_capacity(quest_len.min(256_000));
    for _ in 0..quest_len {
        let path = cur.read_str()?.to_owned();
        let name = cur.read_str()?.to_owned();
        let grade = cur.read_u32()? as usize;
        let prerequisites = cur.read_i32_vec()?;
        let relations = cur.read_i32_vec()?;
        let collisions = cur.read_i32_vec()?;
        let npc = cur.read_opt_i32()?;
        let complete_npc = cur.read_opt_i32()?;
        let min_level = cur.read_opt_i32()?;
        let max_level = cur.read_opt_i32()?;
        let condition_kind = ConditionKind::from_u8(cur.read_u8()?)?;
        quest_info.insert(
            path,
            QuestSummary {
                name,
                grade,
                prerequisites,
                relations,
                collisions,
                npc,
                complete_npc,
                min_level,
                max_level,
                condition_kind,
            },
        );
    }

    // 8. Columnar item names + packed 20B item summaries (no repeated paths!)
    let item_count = cur.read_u32()? as usize;
    if item_count != expected_items {
        return None;
    }
    let offs_bytes = cur.take((item_count + 1).checked_mul(4)?)?;
    let mut item_name_offs = Vec::with_capacity(item_count + 1);
    for &chunk in offs_bytes.as_chunks::<4>().0 {
        item_name_offs.push(u32::from_le_bytes(chunk));
    }
    let blob_len = cur.read_u32()? as usize;
    let blob_slice = cur.take(blob_len)?;
    let blob_str = std::str::from_utf8(blob_slice).ok()?;
    // Validate monotonic offsets and UTF-8 char boundaries.
    if item_name_offs.first().copied() != Some(0)
        || item_name_offs.last().copied() != Some(blob_len as u32)
    {
        return None;
    }
    for pair in item_name_offs.windows(2) {
        let a = pair[0] as usize;
        let b = pair[1] as usize;
        if a > b || b > blob_len || !is_utf8_boundary(blob_slice, a) {
            return None;
        }
    }
    let item_name_blob = blob_str.to_owned().into_boxed_str();

    let sum_bytes = cur.take(item_count.checked_mul(PackedItemSummary::WIRE_LEN)?)?;
    let mut item_summaries = Vec::with_capacity(item_count);
    for chunk in sum_bytes.as_chunks::<{ PackedItemSummary::WIRE_LEN }>().0 {
        item_summaries.push(PackedItemSummary::from_wire_bytes(chunk)?);
    }

    cur.is_empty().then_some(IndexSnapshot {
        shop_info,
        npc_info,
        skill_info,
        trainers,
        skill_growtypes,
        dungeon_names,
        apc_names,
        quest_info,
        item_name_offs: item_name_offs.into_boxed_slice(),
        item_name_blob,
        item_summaries: item_summaries.into_boxed_slice(),
    })
}

#[inline]
fn is_utf8_boundary(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || idx == bytes.len() || (bytes[idx] as i8) >= -0x40
}

fn store_index_in(
    dir: &Path,
    key: &ArchiveCacheKey,
    manifest_digest: u64,
    snap: IndexSnapshotRef<'_>,
) -> io::Result<()> {
    let est = 512
        + snap.shop_info.len() * 48
        + snap.npc_info.len() * 64
        + snap.skill_info.len() * 96
        + snap.dungeon_names.len() * 24
        + snap.apc_names.len() * 24
        + snap.quest_info.len() * 80
        + snap.item_name_offs.len() * 4
        + snap.item_name_blob.len()
        + snap.item_summaries.len() * PackedItemSummary::WIRE_LEN;
    let mut raw = Vec::with_capacity(est.min(64 * 1024 * 1024));
    key.write_to(&mut raw);
    raw.extend_from_slice(&manifest_digest.to_le_bytes());

    // 1. Shops
    raw.extend_from_slice(&(snap.shop_info.len() as u32).to_le_bytes());
    for (path, s) in snap.shop_info {
        write_str(&mut raw, path);
        raw.push(u8::from(s.log_only));
        write_opt_i32(&mut raw, s.npc);
        raw.extend_from_slice(&(s.goods as u32).to_le_bytes());
    }

    // 2. NPCs
    raw.extend_from_slice(&(snap.npc_info.len() as u32).to_le_bytes());
    for (&id, npc) in snap.npc_info {
        raw.extend_from_slice(&id.to_le_bytes());
        write_str(&mut raw, &npc.name);
        raw.extend_from_slice(&(npc.portraits.len() as u32).to_le_bytes());
        for icon in &npc.portraits {
            write_str(&mut raw, &icon.path);
            raw.extend_from_slice(&(icon.frame as u32).to_le_bytes());
        }
    }

    // 3. Skills
    raw.extend_from_slice(&(snap.skill_info.len() as u32).to_le_bytes());
    for (path, sk) in snap.skill_info {
        write_str(&mut raw, path);
        write_str(&mut raw, &sk.name);
        match &sk.icon {
            Some(icon) => {
                raw.push(1);
                write_str(&mut raw, &icon.path);
                raw.extend_from_slice(&(icon.frame as u32).to_le_bytes());
            }
            None => raw.push(0),
        }
        write_skill_learning(&mut raw, &sk.learning);
    }

    // 4. Trainers
    raw.extend_from_slice(&(snap.trainers.len() as u32).to_le_bytes());
    for (job, by_skill) in snap.trainers {
        write_str(&mut raw, job);
        raw.extend_from_slice(&(by_skill.len() as u32).to_le_bytes());
        for (&sid, paths) in by_skill {
            raw.extend_from_slice(&sid.to_le_bytes());
            raw.extend_from_slice(&(paths.len() as u32).to_le_bytes());
            for p in paths {
                write_str(&mut raw, p);
            }
        }
    }

    // 5. Skill growtypes
    raw.extend_from_slice(&(snap.skills.len() as u32).to_le_bytes());
    for g in snap.skills {
        raw.push(u8::from(g.inferred_growtypes));
        raw.extend_from_slice(&(g.growtypes.len() as u32).to_le_bytes());
        for gt in &g.growtypes {
            raw.extend_from_slice(&(gt.slot as u32).to_le_bytes());
            write_str(&mut raw, &gt.name);
            for aw in &gt.awakenings {
                write_opt_str(&mut raw, aw.as_deref());
            }
            for gr in &gt.grants {
                write_pair_slice(&mut raw, gr);
            }
            let bits = u8::from(gt.stages[0])
                | (u8::from(gt.stages[1]) << 1)
                | (u8::from(gt.stages[2]) << 2);
            raw.push(bits);
        }
    }

    // 6. Dungeons & APCs
    raw.extend_from_slice(&(snap.dungeon_names.len() as u32).to_le_bytes());
    for (&id, name) in snap.dungeon_names {
        raw.extend_from_slice(&id.to_le_bytes());
        write_str(&mut raw, name);
    }
    raw.extend_from_slice(&(snap.apc_names.len() as u32).to_le_bytes());
    for (&id, name) in snap.apc_names {
        raw.extend_from_slice(&id.to_le_bytes());
        write_str(&mut raw, name);
    }

    // 7. Quests
    raw.extend_from_slice(&(snap.quest_info.len() as u32).to_le_bytes());
    for (path, q) in snap.quest_info {
        write_str(&mut raw, path);
        write_str(&mut raw, &q.name);
        raw.extend_from_slice(&(q.grade as u32).to_le_bytes());
        write_i32_slice(&mut raw, &q.prerequisites);
        write_i32_slice(&mut raw, &q.relations);
        write_i32_slice(&mut raw, &q.collisions);
        write_opt_i32(&mut raw, q.npc);
        write_opt_i32(&mut raw, q.complete_npc);
        write_opt_i32(&mut raw, q.min_level);
        write_opt_i32(&mut raw, q.max_level);
        raw.push(q.condition_kind.to_u8());
    }

    // 8. Columnar item names + packed 20B summaries
    let item_count = snap.item_summaries.len();
    let Ok(item_count_u32) = u32::try_from(item_count) else {
        return Ok(());
    };
    let Ok(blob_len_u32) = u32::try_from(snap.item_name_blob.len()) else {
        return Ok(());
    };
    if snap.item_name_offs.len() != item_count + 1
        || snap.item_name_offs.first().copied() != Some(0)
        || snap.item_name_offs.last().copied() != Some(blob_len_u32)
    {
        return Ok(());
    }
    raw.extend_from_slice(&item_count_u32.to_le_bytes());
    for &off in snap.item_name_offs {
        raw.extend_from_slice(&off.to_le_bytes());
    }
    raw.extend_from_slice(&blob_len_u32.to_le_bytes());
    raw.extend_from_slice(snap.item_name_blob.as_bytes());
    for &s in snap.item_summaries {
        s.write_bytes(&mut raw);
    }

    write_lz4_payload(dir, "index", MAGIC_INDEX_V3, key, &raw)
}

// ---------------------------------------------------------------------------
// Primitive binary codec helpers
// ---------------------------------------------------------------------------

fn write_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn write_opt_str(out: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(v) => {
            out.push(1);
            write_str(out, v);
        }
        None => out.push(0),
    }
}

fn write_i32_slice(out: &mut Vec<u8>, vals: &[i32]) {
    out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
    for &v in vals {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

fn write_opt_i32_slice(out: &mut Vec<u8>, vals: Option<&[i32]>) {
    match vals {
        Some(v) => {
            out.push(1);
            write_i32_slice(out, v);
        }
        None => out.push(0),
    }
}

fn write_pair_slice(out: &mut Vec<u8>, vals: &[(i32, i32)]) {
    out.extend_from_slice(&(vals.len() as u32).to_le_bytes());
    for &(a, b) in vals {
        out.extend_from_slice(&a.to_le_bytes());
        out.extend_from_slice(&b.to_le_bytes());
    }
}

fn write_opt_i32(out: &mut Vec<u8>, val: Option<i32>) {
    match val {
        Some(v) => {
            out.push(1);
            out.extend_from_slice(&v.to_le_bytes());
        }
        None => out.push(0),
    }
}

fn write_opt_usize(out: &mut Vec<u8>, val: Option<usize>) {
    match val {
        Some(v) => {
            out.push(1);
            out.extend_from_slice(&(v as u32).to_le_bytes());
        }
        None => out.push(0),
    }
}

fn write_skill_learning(out: &mut Vec<u8>, l: &SkillLearning) {
    write_opt_i32(out, l.first);
    write_opt_i32(out, l.interval);
    write_opt_i32(out, l.maximum);
    write_pair_slice(out, &l.prerequisite);
    write_opt_i32_slice(out, l.growtype_caps.as_deref());
    write_opt_i32_slice(out, l.awakening_caps.as_deref());
    write_opt_usize(out, l.awakening_slots);
    write_opt_i32_slice(out, l.growtype_fitness.as_deref());
    write_opt_i32_slice(out, l.awakening_fitness.as_deref());
    write_i32_slice(out, &l.sp);
    write_i32_slice(out, &l.tp);
}

fn read_opt_string(cur: &mut Reader<'_>) -> Option<Option<String>> {
    match cur.read_u8()? {
        0 => Some(None),
        1 => Some(Some(cur.read_str()?.to_owned())),
        _ => None,
    }
}

fn read_opt_i32_vec(cur: &mut Reader<'_>) -> Option<Option<Vec<i32>>> {
    match cur.read_u8()? {
        0 => Some(None),
        1 => Some(Some(cur.read_i32_vec()?)),
        _ => None,
    }
}

fn read_pair_vec(cur: &mut Reader<'_>) -> Option<Vec<(i32, i32)>> {
    let len = cur.read_u32()? as usize;
    if len > cur.buf.len() / 8 {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        out.push((cur.read_i32()?, cur.read_i32()?));
    }
    Some(out)
}

fn read_opt_usize(cur: &mut Reader<'_>) -> Option<Option<usize>> {
    match cur.read_u8()? {
        0 => Some(None),
        1 => Some(Some(cur.read_u32()? as usize)),
        _ => None,
    }
}

fn read_skill_learning(cur: &mut Reader<'_>) -> Option<SkillLearning> {
    Some(SkillLearning {
        first: cur.read_opt_i32()?,
        interval: cur.read_opt_i32()?,
        maximum: cur.read_opt_i32()?,
        prerequisite: read_pair_vec(cur)?,
        growtype_caps: read_opt_i32_vec(cur)?,
        awakening_caps: read_opt_i32_vec(cur)?,
        awakening_slots: read_opt_usize(cur)?,
        growtype_fitness: read_opt_i32_vec(cur)?,
        awakening_fitness: read_opt_i32_vec(cur)?,
        sp: cur.read_i32_vec()?,
        tp: cur.read_i32_vec()?,
    })
}

struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf }
    }

    fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.buf.len() < n {
            return None;
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Some(head)
    }

    fn read_u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn read_u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn read_i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn read_u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn read_str(&mut self) -> Option<&'a str> {
        let len = self.read_u32()? as usize;
        std::str::from_utf8(self.take(len)?).ok()
    }

    fn read_i32_vec(&mut self) -> Option<Vec<i32>> {
        let len = self.read_u32()? as usize;
        if len > self.buf.len() / 4 {
            return None;
        }
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push(self.read_i32()?);
        }
        Some(out)
    }

    fn read_opt_i32(&mut self) -> Option<Option<i32>> {
        match self.read_u8()? {
            0 => Some(None),
            1 => Some(Some(self.read_i32()?)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::archive::classic::pack::ClassicPack;
    use crate::core::archive::crypto::CLASSIC_XOR_KEY;
    use crate::core::game_data::GameIndex;
    use crate::core::text::{EncodingChoice, TextEncoding};

    fn write_sample_classic_pvf(path: &Path) {
        let mut pack = ClassicPack::from_memory_files(
            b"test".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            &[
                ("equipment/equipment.lst", b"#PVF_File\n100\t`sword.equ`\n"),
                (
                    "equipment/sword.equ",
                    b"#PVF_File\n[name]\n`Test Blade`\n[equipment type]\n`[weapon]`\n[rarity]\n3\n[minimum level]\n50\n",
                ),
                ("n_quest/quest.lst", b"#PVF_File\n10\t`intro.qst`\n"),
                (
                    "n_quest/intro.qst",
                    b"#PVF_File\n[name]\n`Intro Quest`\n[grade]\n`[epic]`\n[npc index]\n7\n[level]\n1\t10\n[type]\n`[seeking]`\n",
                ),
                ("dungeon/dungeon.lst", b"#PVF_File\n5\t`lorien.dgn`\n"),
                ("dungeon/lorien.dgn", b"#PVF_File\n[name]\n`Lorien`\n"),
            ],
        );
        pack.save(path, &std::sync::atomic::AtomicU32::new(0))
            .expect("save sample classic pvf");
    }

    #[test]
    fn unified_v3_snapshot_roundtrips_and_bypasses_after_edit() {
        let archive_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let pvf_path = archive_dir.path().join("sample.pvf");
        write_sample_classic_pvf(&pvf_path);

        let mut source = Source::open(&pvf_path, EncodingChoice::Auto).unwrap();
        let key = ArchiveCacheKey::from_source(&source).expect("clean disk archive key");
        let index = GameIndex::build(&source);
        let digest = index_manifest_digest(
            &index.shops,
            &index.npcs,
            &index.skills,
            &HashMap::new(),
            &index.dungeons,
            &index.apcs,
            &index.items,
            &index.quests,
        );
        assert!(
            load_index_in(
                cache_dir.path(),
                &key,
                digest,
                index.items.len(),
                index.skills.len()
            )
            .is_none()
        );

        store_index_in(cache_dir.path(), &key, digest, index.snapshot_ref()).unwrap();

        let restored = load_index_in(
            cache_dir.path(),
            &key,
            digest,
            index.items.len(),
            index.skills.len(),
        )
        .expect("warm v3 index hit");
        assert!(
            load_index_in(
                cache_dir.path(),
                &key,
                digest ^ 1,
                index.items.len(),
                index.skills.len(),
            )
            .is_none()
        );
        assert_eq!(restored.dungeon_names, index.dungeon_names);
        assert_eq!(restored.apc_names, index.apc_names);
        assert_eq!(restored.item_summaries.len(), index.items.len());
        assert_eq!(
            restored.item_summaries[0].to_summary(),
            index.item_summary(0)
        );
        assert_eq!(restored.quest_info.len(), index.quest_info.len());
        assert_eq!(
            restored.quest_info["n_quest/intro.qst"].name,
            index.quest_info["n_quest/intro.qst"].name
        );
        assert_eq!(
            restored.quest_info["n_quest/intro.qst"].condition_kind,
            ConditionKind::Seeking
        );

        // In-memory edit invalidates clean-archive cache identity.
        source
            .replace_entry(
                "equipment/sword.equ",
                b"#PVF_File\n[name]\n`Edited Blade`\n",
            )
            .unwrap();
        assert!(ArchiveCacheKey::from_source(&source).is_none());
    }

    #[test]
    fn corrupted_v3_snapshot_falls_back_gracefully() {
        let archive_dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let pvf_path = archive_dir.path().join("sample.pvf");
        write_sample_classic_pvf(&pvf_path);

        let source = Source::open(&pvf_path, EncodingChoice::Auto).unwrap();
        let key = ArchiveCacheKey::from_source(&source).unwrap();
        let index = GameIndex::build(&source);
        let digest = index_manifest_digest(
            &index.shops,
            &index.npcs,
            &index.skills,
            &HashMap::new(),
            &index.dungeons,
            &index.apcs,
            &index.items,
            &index.quests,
        );
        store_index_in(cache_dir.path(), &key, digest, index.snapshot_ref()).unwrap();

        let slot =
            find_matching_slot(cache_dir.path(), "index", MAGIC_INDEX_V3, key.slot_id).unwrap();
        let mut bytes = fs::read(&slot).unwrap();
        *bytes.last_mut().unwrap() ^= 0xFF;
        fs::write(&slot, bytes).unwrap();
        assert!(
            load_index_in(
                cache_dir.path(),
                &key,
                digest,
                index.items.len(),
                index.skills.len()
            )
            .is_none()
        );
    }

    #[test]
    fn cache_usage_and_clear_only_touch_arad_slot_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("index-0a.idx"), vec![1u8; 512]).unwrap();
        fs::write(dir.path().join("heavy-0f.idx"), vec![2u8; 1024]).unwrap();
        fs::write(dir.path().join("codex-05.idx"), vec![3u8; 256]).unwrap();
        fs::write(dir.path().join("keep-me.txt"), b"user data").unwrap();
        fs::write(dir.path().join("index-zzz.idx"), b"not a slot").unwrap();

        let usage = inspect_cache_usage(dir.path());
        assert_eq!(usage.current_files, 1);
        assert_eq!(usage.current_bytes, 512);
        assert_eq!(usage.legacy_files, 2);
        assert_eq!(usage.legacy_bytes, 1280);

        let (removed, freed) = clear_cache_dir(dir.path()).unwrap();
        assert_eq!(removed, 3);
        assert_eq!(freed, 1792);
        assert!(dir.path().join("keep-me.txt").is_file());
        assert!(dir.path().join("index-zzz.idx").is_file());
        assert_eq!(inspect_cache_usage(dir.path()).total_files(), 0);
    }

    #[test]
    fn custom_cache_dir_validation_rejects_relative_parent_and_archive_dir() {
        assert_eq!(validate_custom_cache_dir("   ", None).unwrap(), None);
        assert!(validate_custom_cache_dir("relative/cache", None).is_err());
        let archive_dir = tempfile::tempdir().unwrap();
        let inside = archive_dir.path().join("nested_cache");
        assert!(
            validate_custom_cache_dir(&inside.to_string_lossy(), Some(archive_dir.path())).is_err()
        );
        let outside = tempfile::tempdir().unwrap();
        assert_eq!(
            validate_custom_cache_dir(&outside.path().to_string_lossy(), Some(archive_dir.path()))
                .unwrap(),
            Some(outside.path().to_path_buf())
        );
    }
}

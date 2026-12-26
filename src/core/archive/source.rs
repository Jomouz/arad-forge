// SPDX-License-Identifier: GPL-3.0-only
//! Unified multi-format archive source (`Classic` / `Legacy` / `Nkpi` / `Protected` / `Npk`):
//! auto-detection, path lookup, lazy reading, search dispatch, integrity & text-roundtrip checks.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use memmap2::Mmap;
use rayon::prelude::*;

use crate::core::archive::classic::pack::{ClassicPack, OpenTimings};
use crate::core::archive::jp2006::LegacyArchive;
use crate::core::archive::nkpi::archive::NkpiArchive;
use crate::core::archive::nkpi::decompiler::is_nkpi_script;
use crate::core::archive::npk::NpkArchive;
use crate::core::archive::protected::{ProtectedArchive, find_sibling_client};
use crate::core::archive::render::{is_text_like_ext, looks_like_plain_text};
use crate::core::archive::search::{
    SearchCancel, SearchHit, SearchKind, SearchOutcome, SearchScope, search_classic_scoped,
    search_limit,
};
use crate::core::catalog::{
    extract_tags_from_classic_script, extract_tags_from_nkpi_script, extract_tags_from_plain_text,
    is_classic_script_magic,
};
use crate::core::text::encoding::{EncodingChoice, TextEncoding};
use crate::core::text::mixed::{TextCodec, decode_text_file};

#[derive(Clone, Debug)]
pub struct VerifyReport {
    pub supported: bool,
    pub ok_count: usize,
    pub bad_count: usize,
    pub elapsed_ms: f64,
    pub summary: String,
}

#[derive(Clone, Debug)]
pub struct TextCheckReport {
    pub total_files: usize,
    pub fail_count: usize,
    pub mixed_count: usize,
    pub escaped_files: usize,
    pub escaped_bytes: usize,
    pub sample_fails: Vec<(String, usize)>,
    pub elapsed_ms: f64,
}

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub kind: SearchKind,
    pub keyword: String,
    pub start_match: bool,
    pub use_like: bool,
    pub max: usize,
}

pub enum Source {
    Classic(ClassicPack),
    Legacy(LegacyArchive),
    Nkpi(NkpiArchive),
    Protected(ProtectedArchive),
    Npk(NpkArchive),
}

pub(crate) struct FingerprintInput {
    mapping: Arc<Mmap>,
    dialect: &'static str,
    encoding: TextEncoding,
    auto: bool,
    reference: Option<(usize, u32)>,
}

impl FingerprintInput {
    pub(crate) fn compute(&self) -> String {
        let mut fingerprint = format!(
            "v1:{}:len={}:crc32={:08x}:encoding={}:auto={}",
            self.dialect,
            self.mapping.len(),
            crc32fast::hash(&self.mapping),
            self.encoding.short_name(),
            self.auto,
        );
        if let Some((len, crc)) = self.reference {
            fingerprint.push_str(&format!(":reference={len}:{crc:08x}"));
        }
        fingerprint
    }
}

pub(crate) struct ArchiveOpenError {
    pub stage: &'static str,
    pub message: String,
    pub io: Option<std::io::Error>,
}

impl ArchiveOpenError {
    fn parser(stage: &'static str, message: String) -> Self {
        Self {
            stage,
            message,
            io: None,
        }
    }

    fn io(stage: &'static str, message: String, error: std::io::Error) -> Self {
        Self {
            stage,
            message,
            io: Some(error),
        }
    }
}

struct SolidScratch {
    lcg_buf: Vec<u8>,
    decomp: flate2::Decompress,
    body_buf: Vec<u8>,
}

/// Bounded worker scratch pool reused across 24-group solid micro-batches so multi-MiB
/// LCG/inflate buffers and zlib states are allocated once per worker thread instead of per batch.
struct SolidScratchPool {
    free: std::sync::Mutex<Vec<SolidScratch>>,
}

struct SolidScratchLease<'a> {
    pool: &'a SolidScratchPool,
    scratch: Option<SolidScratch>,
}

impl SolidScratchPool {
    fn new() -> Self {
        Self {
            free: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn checkout(&self) -> SolidScratchLease<'_> {
        let scratch = self
            .free
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .unwrap_or_else(|| SolidScratch {
                lcg_buf: Vec::new(),
                decomp: flate2::Decompress::new(true),
                body_buf: Vec::new(),
            });
        SolidScratchLease {
            pool: self,
            scratch: Some(scratch),
        }
    }
}

impl SolidScratchLease<'_> {
    #[inline]
    fn get_mut(&mut self) -> &mut SolidScratch {
        self.scratch.as_mut().expect("active scratch lease")
    }
}

impl Drop for SolidScratchLease<'_> {
    fn drop(&mut self) {
        if let Some(scratch) = self.scratch.take() {
            self.pool
                .free
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(scratch);
        }
    }
}

fn solid_group_ranges(solid: &[(usize, usize, usize)]) -> Vec<(usize, std::ops::Range<usize>)> {
    let mut groups = Vec::new();
    let mut start = 0usize;
    while start < solid.len() {
        let g = solid[start].0;
        let mut end = start + 1;
        while end < solid.len() && solid[end].0 == g {
            end += 1;
        }
        groups.push((g, start..end));
        start = end;
    }
    groups
}

impl Source {
    /// Auto-detects container format and opens the archive in exact priority order:
    /// 1. NPK (`NeoplePack_Bill`)
    /// 2. Classic PVF (`guid_len` in `1..=4096` with >90% printable non-control ASCII)
    /// 3. Legacy PVF (`DNF_SCRIPT_PACK`, fixed directory, or channel configuration)
    /// 4. NKPI (header and cipher variants)
    /// 5. Segmented Protected PVF (sibling client exe + `sk.dat`)
    /// 6. Recovery with a complete, byte-matched single-layer companion
    pub fn open(path: &Path, choice: EncodingChoice) -> Result<Self, String> {
        Self::open_diagnosed(path, choice).map_err(|e| e.message)
    }

    pub(crate) fn open_diagnosed(
        path: &Path,
        choice: EncodingChoice,
    ) -> Result<Self, ArchiveOpenError> {
        let mut probe_file = File::open(path).map_err(|e| {
            ArchiveOpenError::io(
                "open_file",
                format!("无法打开文件 {}: {e}", path.display()),
                e,
            )
        })?;
        let mut head = [0u8; 0x40];
        let n = probe_file
            .read(&mut head)
            .map_err(|e| ArchiveOpenError::io("read_header", format!("读取文件头失败: {e}"), e))?;
        let head = &head[..n];
        drop(probe_file);

        // 1) NPK
        if head.len() >= 15 && &head[..15] == b"NeoplePack_Bill" {
            return NpkArchive::open(path)
                .map(Self::Npk)
                .map_err(|e| ArchiveOpenError::parser("npk", e));
        }

        // Classic and protected probes are heuristic. Keep their errors for
        // diagnostics if no later probe or companion can open the archive.
        let mut probe_error = None;
        // 2) Classic PVF
        if head.len() >= 8 {
            let guid_len = i32::from_le_bytes(head[0..4].try_into().unwrap());
            if (1..=4096).contains(&guid_len) {
                let sample_len = (guid_len as usize).min(head.len() - 4);
                let sample = &head[4..4 + sample_len];
                let printable = sample
                    .iter()
                    .filter(|&&b| (0x20..=0x7E).contains(&b))
                    .count();
                if printable * 10 > sample_len.max(1) * 9 {
                    match ClassicPack::open(path, choice) {
                        Ok(pack) => return Ok(Self::Classic(pack)),
                        Err(error) => {
                            probe_error = Some(ArchiveOpenError::parser("classic", error))
                        }
                    }
                }
            }
        }

        // 3) Legacy PVF
        if LegacyArchive::probe_header(head) {
            return LegacyArchive::open(path, choice)
                .map(Self::Legacy)
                .map_err(|e| ArchiveOpenError::parser("legacy", e));
        }

        // 4) NKPI
        if NkpiArchive::probe_header(head).is_some() {
            return NkpiArchive::open_with_encoding(path, choice)
                .map(Self::Nkpi)
                .map_err(|e| ArchiveOpenError::parser("nkpi", e));
        }

        // 5) Segmented Protected PVF
        if let Some(dir) = path.parent() {
            let sk = dir.join("sk.dat");
            if sk.is_file()
                && let Some(client) = find_sibling_client(path)
            {
                match ProtectedArchive::open_with_encoding(path, &client, &sk, choice) {
                    Ok(pack) => return Ok(Self::Protected(pack)),
                    Err(error) => {
                        probe_error
                            .get_or_insert_with(|| ArchiveOpenError::parser("protected", error));
                    }
                }
            }
        }

        let mut companion_path = path.as_os_str().to_owned();
        companion_path.push(".reference");
        let companion = Path::new(&companion_path);
        if companion.try_exists().map_err(|e| {
            ArchiveOpenError::io("check_reference", format!("无法检查恢复对照包: {e}"), e)
        })? {
            return ClassicPack::open_with_reference(path, companion, choice)
                .map(Self::Classic)
                .map_err(|e| ArchiveOpenError::parser("reference", e));
        }

        if let Some(error) = probe_error {
            return Err(error);
        }
        Err(ArchiveOpenError::parser("unrecognized",
            "无法识别该封包格式。已支持：经典 PVF（GUID 头）、DNF_SCRIPT_PACK、固定目录 PVF、频道配置 PVF、\
             NKPI 容器、分段保护型（需同目录 DNF.exe 和 sk.dat）、NPK 封包。\
             可将正文完全匹配的单层 PVF 放在原包旁，文件名加 .reference，以恢复完整目录。"
                .into(),
        ))
    }

    pub fn source_path(&self) -> Option<&PathBuf> {
        match self {
            Self::Classic(p) => p.path.as_ref(),
            Self::Legacy(a) => Some(&a.path),
            Self::Nkpi(a) => Some(&a.path),
            Self::Protected(a) => Some(&a.path),
            Self::Npk(a) => Some(&a.path),
        }
    }

    /// True only when a validated companion supplied the Classic directory at open.
    pub fn uses_reference(&self) -> bool {
        matches!(self, Self::Classic(pack) if pack.reference_directory_digest().is_some())
    }

    pub(crate) fn reference_directory_digest(&self) -> Option<(usize, u32)> {
        match self {
            Self::Classic(pack) => pack.reference_directory_digest(),
            _ => None,
        }
    }

    /// True when this archive is backed by a file on disk and has no unsaved in-memory edits.
    pub(crate) fn is_unmodified_disk_archive(&self) -> bool {
        match self {
            Self::Classic(pack) => pack.is_unmodified_disk_archive(),
            Self::Legacy(pack) => !pack.has_edits(),
            Self::Nkpi(arc) => !arc.has_edits(),
            Self::Protected(arc) => !arc.has_edits(),
            Self::Npk(_) => false,
        }
    }

    /// True when this archive is clean for disposable disk-snapshot caching (includes unmodified
    /// Classic `.reference`-recovered archives whose directory digest is part of the cache key).
    pub(crate) fn is_clean_disk_snapshot_target(&self) -> bool {
        match self {
            Self::Classic(pack) => pack.is_clean_disk_snapshot_target(),
            _ => self.is_unmodified_disk_archive(),
        }
    }

    /// Monotonic counter incremented on any in-memory edit, undo/redo, tree change, or encoding switch.
    #[cfg(feature = "gui")]
    pub(crate) fn mutation_epoch(&self) -> u64 {
        match self {
            Self::Classic(pack) => pack.mutation_epoch(),
            Self::Legacy(pack) => pack.mutation_epoch(),
            Self::Nkpi(arc) => arc.mutation_epoch(),
            Self::Protected(arc) => arc.mutation_epoch(),
            Self::Npk(_) => 0,
        }
    }

    /// Fast `(byte_len, sample_crc32)` over the first and last 64 KiB of the mapped archive.
    pub(crate) fn mapped_sample_digest(&self) -> Option<(u64, u32)> {
        const SAMPLE_BYTES: usize = 64 * 1024;
        let bytes = match self {
            Self::Classic(pack) => pack.mapped_bytes()?,
            Self::Legacy(pack) => pack.mapped_bytes(),
            Self::Nkpi(pack) => pack.mapped_bytes(),
            Self::Protected(pack) => pack.mapped_bytes(),
            Self::Npk(_) => return None,
        };
        let mut hasher = crc32fast::Hasher::new();
        if bytes.len() <= SAMPLE_BYTES * 2 {
            hasher.update(bytes);
        } else {
            hasher.update(&bytes[..SAMPLE_BYTES]);
            hasher.update(&bytes[bytes.len() - SAMPLE_BYTES..]);
        }
        Some((bytes.len() as u64, hasher.finalize()))
    }

    /// Identifies the mapped input and decoding mode, not the current edit buffers.
    /// CRC32 detects accidental changes; it does not authenticate a plan or archive.
    pub fn plan_fingerprint(&self) -> Result<String, String> {
        Ok(self.fingerprint_input()?.compute())
    }

    /// Captures the mapping and decoding mode so a worker can hash without
    /// holding the workspace's archive lock.
    pub(crate) fn fingerprint_input(&self) -> Result<FingerprintInput, String> {
        let (mapping, reference) = match self {
            Self::Classic(pack) => (
                pack.mapped_file().ok_or("内存封包没有原始文件映射")?,
                pack.reference_directory_digest(),
            ),
            Self::Legacy(pack) => (pack.mapped_file(), None),
            Self::Nkpi(pack) => (pack.mapped_file(), None),
            Self::Protected(pack) => (pack.mapped_file(), None),
            Self::Npk(_) => return Err("当前格式不支持编辑计划指纹".into()),
        };
        Ok(FingerprintInput {
            mapping,
            dialect: self.dialect(),
            encoding: self.effective_encoding(),
            auto: self.is_encoding_auto(),
            reference,
        })
    }

    pub const fn kind_label(&self) -> &'static str {
        match self {
            Self::Classic(_) => "经典PVF",
            Self::Legacy(a) => a.format_name(),
            Self::Nkpi(_) => "NKPI容器",
            Self::Protected(_) => "分段保护PVF",
            Self::Npk(_) => "NPK封包",
        }
    }

    pub const fn dialect(&self) -> &'static str {
        match self {
            Self::Classic(_) => "classic",
            Self::Legacy(_) => "legacytext",
            Self::Nkpi(_) | Self::Protected(_) => "nkpi",
            Self::Npk(_) => "npk",
        }
    }

    pub fn version_key(&self) -> String {
        match self {
            Self::Classic(p) => {
                let guid_hex: String = p.guid.iter().map(|b| format!("{b:02X}")).collect();
                format!("classic:{guid_hex}:{}", p.version)
            }
            Self::Nkpi(a) => format!("nkpi:{}", a.timestamp),
            Self::Legacy(a) => format!("jp2006:{:08X}", a.tree_checksum),
            Self::Protected(a) => format!("protected:{}:{}", a.group_count, a.records.len()),
            Self::Npk(a) => format!("npk:{}", a.entries.len()),
        }
    }

    /// Extracts ordered, deduplicated `[tag]` names from already-read bytes `data`.
    pub fn tags_from_bytes(&self, path_lower: &str, data: &[u8]) -> Vec<String> {
        if data.is_empty() {
            return Vec::new();
        }
        match self {
            Self::Classic(pack) => {
                if is_classic_script_magic(data) {
                    extract_tags_from_classic_script(data, |idx| {
                        pack.strtable.get_str(idx).map(str::to_owned)
                    })
                } else if super::render::is_compiled_ani_candidate(path_lower, data) {
                    crate::core::media::ani::decode_binary_ani(data)
                        .map(|text| extract_tags_from_plain_text(&text))
                        .unwrap_or_default()
                } else if is_text_like_ext(path_lower) || looks_like_plain_text(data) {
                    let dec = decode_text_file(path_lower, data, self.text_codec());
                    extract_tags_from_plain_text(&dec.text)
                } else {
                    Vec::new()
                }
            }
            Self::Nkpi(arc) => {
                if arc
                    .find(path_lower)
                    .is_some_and(|e| matches!(e.data_type, 2..=4))
                {
                    Vec::new()
                } else {
                    extract_tags_from_nkpi_script(data, |idx| arc.resolve_string(idx))
                }
            }
            Self::Protected(arc) => {
                if arc
                    .find(path_lower)
                    .is_some_and(|r| matches!(r.data_type, 2..=4))
                {
                    Vec::new()
                } else {
                    extract_tags_from_nkpi_script(data, |idx| arc.resolve_string(idx))
                }
            }
            Self::Legacy(_) => {
                let dec = decode_text_file(path_lower, data, self.text_codec());
                extract_tags_from_plain_text(&dec.text)
            }
            Self::Npk(_) => Vec::new(),
        }
    }

    /// Extracts ordered, deduplicated `[tag]` names appearing in `path_lower`.
    pub fn tags_in_file(&self, path_lower: &str) -> Vec<String> {
        let data = self.read_file(path_lower);
        self.tags_from_bytes(path_lower, &data)
    }

    pub fn file_count(&self) -> usize {
        match self {
            Self::Classic(p) => p.files.len(),
            Self::Legacy(a) => a.file_count,
            Self::Nkpi(a) => a.file_count,
            Self::Protected(a) => a.records.len(),
            Self::Npk(a) => a.entries.len(),
        }
    }

    pub fn can_edit(&self) -> bool {
        match self {
            Self::Classic(_) | Self::Legacy(_) => true,
            Self::Nkpi(archive) => archive.can_edit(),
            Self::Protected(archive) => archive.can_edit(),
            _ => false,
        }
    }

    /// Whether the archive format supports adding, deleting, or renaming directory entries.
    pub fn can_edit_tree(&self) -> bool {
        match self {
            Self::Classic(_) => true,
            Self::Legacy(archive) => archive.supports_tree_ops(),
            Self::Nkpi(archive) => archive.supports_tree_ops(),
            Self::Protected(archive) => archive.supports_tree_ops(),
            _ => false,
        }
    }

    pub(crate) fn entry_nkpi_data_type(&self, path: &str) -> Option<u32> {
        match self {
            Self::Nkpi(archive) => archive.entry_data_type(path),
            Self::Protected(archive) => archive.entry_data_type(path),
            _ => None,
        }
    }

    pub(crate) fn scripts_use_magic(&self) -> bool {
        match self {
            Self::Nkpi(archive) => archive.scripts_use_magic(),
            Self::Protected(archive) => archive.scripts_use_magic(),
            _ => true,
        }
    }

    /// Resolves the `.lst` numeric ID and source `.lst` path for `path_lower` across all formats.
    pub fn lookup_lst_code(&self, path_lower: &str) -> Option<super::lst::LstCodeHit> {
        super::lst::lookup_lst_code(self, path_lower)
    }

    pub fn replace_entry(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        match self {
            Self::Classic(pack) => {
                if pack.write_file_by_path(path, data) {
                    Ok(())
                } else {
                    Err(format!("条目不存在: {path}"))
                }
            }
            Self::Legacy(pack) => pack.write_file_by_path(path, data),
            Self::Nkpi(pack) => pack.write_file_by_path(path, data),
            Self::Protected(pack) => pack.write_file_by_path(path, data),
            _ => Err("当前封包为只读".into()),
        }
    }

    pub(crate) fn restore_entries(&mut self, entries: &[(&str, &[u8])]) -> Result<(), String> {
        let prepared = entries
            .iter()
            .map(|&(path, data)| match self {
                Self::Legacy(pack) => pack.prepare_replacement(path, data),
                Self::Nkpi(pack) => pack.prepare_replacement(path, data),
                Self::Protected(pack) => pack.prepare_replacement(path, data),
                _ => Err("当前格式不支持恢复现有条目".into()),
            })
            .collect::<Result<Vec<_>, _>>()?;
        for (index, edit) in prepared {
            match self {
                Self::Legacy(pack) => pack.apply_replacement(index, edit),
                Self::Nkpi(pack) => pack.apply_replacement(index, edit),
                Self::Protected(pack) => pack.apply_replacement(index, edit),
                _ => unreachable!("all replacements were validated"),
            }
        }
        Ok(())
    }

    pub fn save(
        &mut self,
        path: &Path,
        progress: &std::sync::atomic::AtomicU32,
    ) -> Result<(), String> {
        self.save_diagnosed(path, progress)
            .map(|_| ())
            .map_err(|e| e.message)
    }

    /// Verify the staged archive before publishing it to an unused path.
    /// Formats that support tree edits also verify that the declared deleted paths are absent.
    pub fn save_verified_new(
        &mut self,
        output: &std::path::Path,
        deleted_paths: &[String],
    ) -> Result<String, String> {
        if !deleted_paths.is_empty() && !self.can_edit_tree() {
            return Err(format!("当前格式（{}）不支持删除条目", self.kind_label()));
        }
        // Fail fast even for dangling symlinks. Publish::New enforces this again atomically.
        match output.symlink_metadata() {
            Ok(_) => {
                return Err(format!(
                    "输出路径已存在，请另选一个文件名: {}",
                    output.display()
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("无法检查输出路径 {}: {err}", output.display())),
        }

        let progress = std::sync::atomic::AtomicU32::new(0);
        match self {
            Self::Classic(pack) => {
                let count = pack.save_verified_new(output, deleted_paths)?;
                Ok(format!(
                    "经典 PVF 校验: tree_crc=OK, files ok={count}, bad=0"
                ))
            }
            Self::Legacy(pack) => {
                pack.save_diagnosed_with_deleted(
                    output,
                    &progress,
                    super::Publish::New,
                    deleted_paths,
                )
                .map_err(|e| e.message)?;
                Ok(format!(
                    "{} 校验: files ok={}, bad=0",
                    pack.format_name(),
                    pack.file_count
                ))
            }
            Self::Nkpi(pack) => {
                let report = pack
                    .save_diagnosed_with_deleted(
                        output,
                        &progress,
                        super::Publish::New,
                        deleted_paths,
                    )
                    .map_err(|e| e.message)?;
                Ok(report.summary("NKPI", pack.entries.len()))
            }
            Self::Protected(pack) => {
                let report = pack
                    .save_diagnosed_with_deleted(
                        output,
                        &progress,
                        super::Publish::New,
                        deleted_paths,
                    )
                    .map_err(|e| e.message)?;
                Ok(report.summary("分段保护 PVF", pack.records.len()))
            }
            Self::Npk(_) => Err("当前格式不支持另存为".into()),
        }
    }

    pub(crate) fn save_diagnosed(
        &mut self,
        path: &Path,
        progress: &std::sync::atomic::AtomicU32,
    ) -> Result<usize, super::ArchiveSaveError> {
        if let Self::Classic(pack) = self {
            return pack.save_diagnosed(path, progress).map(|()| 0);
        }
        self.save_copy_diagnosed(path, progress, super::Publish::Replace, &[])
    }

    pub(crate) fn save_copy_diagnosed(
        &self,
        path: &Path,
        progress: &std::sync::atomic::AtomicU32,
        publish: super::Publish,
        deleted_paths: &[String],
    ) -> Result<usize, super::ArchiveSaveError> {
        match self {
            Self::Classic(pack) => pack
                .save_impl(path, progress, publish, deleted_paths)
                .map(|_| 0),
            Self::Legacy(pack) => pack
                .save_diagnosed_with_deleted(path, progress, publish, deleted_paths)
                .map(|()| 0),
            Self::Nkpi(pack) => pack
                .save_diagnosed_with_deleted(path, progress, publish, deleted_paths)
                .map(|report| report.preserved_payload_issues),
            Self::Protected(pack) => pack
                .save_diagnosed_with_deleted(path, progress, publish, deleted_paths)
                .map(|report| report.preserved_payload_issues),
            _ => Err(super::ArchiveSaveError::new(
                "unsupported",
                "当前格式不支持另存为",
            )),
        }
    }

    /// Returns the directory tree index. For `Nkpi` and `Protected` archives this shares the
    /// archive's already-built `CompactPathIndex` via O(1) `Arc::clone` (zero extra memory).
    pub fn tree_index(&self) -> super::TreeIndex {
        use super::TreeIndex;
        match self {
            Self::Classic(p) => TreeIndex::build(p.files.iter().map(|f| &f.name)),
            Self::Legacy(a) => {
                TreeIndex::build_normalized_slice(&a.entries, |e| e.path_lower.as_str())
            }
            Self::Nkpi(a) => TreeIndex::from_compact(a.path_index_arc()),
            Self::Protected(a) => TreeIndex::from_compact(a.path_index_arc()),
            Self::Npk(a) => {
                TreeIndex::build_normalized_slice(&a.entries, |e| e.path_lower.as_str())
            }
        }
    }

    pub fn paths(&self) -> Vec<String> {
        match self {
            Self::Classic(p) => p.files.iter().map(|f| f.normalized_key()).collect(),
            Self::Legacy(a) => a.entries.iter().map(|e| e.path_lower.clone()).collect(),
            Self::Nkpi(a) => a.path_index().all_paths(),
            Self::Protected(a) => a.path_index().all_paths(),
            Self::Npk(a) => a.entries.iter().map(|e| e.path_lower.clone()).collect(),
        }
    }

    /// Visits every normalized archive path with zero per-row heap allocations (reusing a single
    /// scratch buffer for `CompactPathIndex`-backed containers).
    pub(crate) fn for_each_path(&self, mut visit: impl FnMut(&str)) {
        match self {
            Self::Classic(pack) if pack.index.len() != pack.files.len() => {
                for f in &pack.files {
                    let key = f.normalized_key();
                    visit(&key);
                }
            }
            Self::Classic(pack) => {
                for key in pack.index.keys() {
                    visit(key);
                }
            }
            Self::Legacy(pack) => {
                for e in &pack.entries {
                    visit(&e.path_lower);
                }
            }
            Self::Nkpi(pack) => pack.path_index().for_each_path(|_, p| visit(p)),
            Self::Protected(pack) => pack.path_index().for_each_path(|_, p| visit(p)),
            Self::Npk(pack) => {
                for e in &pack.entries {
                    visit(&e.path_lower);
                }
            }
        }
    }

    /// Fallible indexed path traversal matching raw entry order for deduplication/shadow checks.
    /// Zero per-row allocation for `Nkpi`/`Protected` via a reusable scratch buffer.
    #[cfg(feature = "gui")]
    pub(crate) fn try_for_each_indexed_path<E>(
        &self,
        mut visit: impl FnMut(usize, &str) -> Result<(), E>,
    ) -> Result<(), E> {
        match self {
            Self::Classic(pack) if pack.index.len() != pack.files.len() => {
                for (i, f) in pack.files.iter().enumerate() {
                    let key = f.normalized_key();
                    visit(i, &key)?;
                }
            }
            Self::Classic(pack) => {
                for (i, key) in pack.index.keys().enumerate() {
                    visit(i, key)?;
                }
            }
            Self::Legacy(pack) => {
                for (i, e) in pack.entries.iter().enumerate() {
                    visit(i, &e.path_lower)?;
                }
            }
            Self::Nkpi(pack) => {
                let idx = pack.path_index();
                let mut scratch = String::with_capacity(96);
                for i in 0..idx.row_count() {
                    idx.write_path(i, &mut scratch);
                    visit(i, &scratch)?;
                }
            }
            Self::Protected(pack) => {
                let idx = pack.path_index();
                let mut scratch = String::with_capacity(96);
                for i in 0..idx.row_count() {
                    idx.write_path(i, &mut scratch);
                    visit(i, &scratch)?;
                }
            }
            Self::Npk(pack) => {
                for (i, e) in pack.entries.iter().enumerate() {
                    visit(i, &e.path_lower)?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn matching_paths(&self, matches: impl Fn(&str) -> bool) -> Vec<String> {
        let mut out = Vec::new();
        self.for_each_path(|path| {
            if matches(path) {
                out.push(path.to_owned());
            }
        });
        out
    }

    pub fn entry_size(&self, path_lower: &str) -> Option<usize> {
        match self {
            Self::Classic(p) => p.get_file(path_lower).map(|f| f.data_len),
            Self::Legacy(a) => a.entry_size(path_lower),
            Self::Nkpi(a) => a.entry_size(path_lower),
            Self::Protected(a) => a.entry_size(path_lower),
            Self::Npk(a) => a.entry_size(path_lower),
        }
    }

    /// Searches archive paths for the best match ending with `suffix_lower`.
    pub fn find_path_by_suffix(
        &self,
        suffix_lower: &str,
        job_hint: Option<&str>,
    ) -> Option<String> {
        let mut best: Option<(String, i32)> = None;
        let job_dir = job_hint.map(|j| format!("character/{j}/"));
        let job_seg = job_hint.map(|j| format!("/{j}/"));

        let mut consider = |p: &str| {
            if !p.ends_with(suffix_lower) {
                return;
            }
            let mut score = 0i32;
            if let Some(ref jd) = job_dir
                && p.starts_with(jd.as_str())
            {
                score += 200;
            } else if let Some(ref js) = job_seg
                && p.contains(js.as_str())
            {
                score += 100;
            }
            if p.starts_with("character/") {
                score += 80;
            }
            if p.contains("/animation/") || p.contains("/atanimation/") {
                score += 50;
            }
            score -= (p.len() as i32).min(400);
            if best.as_ref().is_none_or(|(_, bs)| score > *bs) {
                best = Some((p.to_owned(), score));
            }
        };

        let suffix_leaf = suffix_lower.rsplit('/').next().unwrap_or(suffix_lower);
        match self {
            Self::Classic(pack) => {
                for key in pack.index.keys() {
                    consider(key);
                }
            }
            Self::Legacy(a) => {
                for e in &a.entries {
                    consider(&e.path_lower);
                }
            }
            Self::Nkpi(a) => {
                let idx = a.path_index();
                let mut buf = String::with_capacity(128);
                for row in 0..idx.row_count() {
                    if idx.row_name_str(row).ends_with(suffix_leaf) {
                        idx.write_path(row, &mut buf);
                        consider(&buf);
                    }
                }
            }
            Self::Protected(a) => {
                let idx = a.path_index();
                let mut buf = String::with_capacity(128);
                for row in 0..idx.row_count() {
                    if idx.row_name_str(row).ends_with(suffix_leaf) {
                        idx.write_path(row, &mut buf);
                        consider(&buf);
                    }
                }
            }
            Self::Npk(a) => {
                for e in &a.entries {
                    consider(&e.path_lower);
                }
            }
        }
        best.map(|(p, _)| p)
    }

    pub fn read_file(&self, path_lower: &str) -> Vec<u8> {
        match self {
            Self::Classic(p) => p
                .file_data_by_path(path_lower)
                .map(|c| c.into_owned())
                .unwrap_or_default(),
            Self::Legacy(a) => a.read_by_path(path_lower),
            Self::Nkpi(a) => a.read_by_path(path_lower),
            Self::Protected(a) => a.read_by_path(path_lower),
            Self::Npk(a) => a.read_by_path(path_lower),
        }
    }

    /// Bounds the compressed input and expanded output of a solid group.
    /// Callers also need to bound the current entry size, including pending edits.
    #[cfg(feature = "gui")]
    pub(crate) fn read_file_with_group_limit(&self, path: &str) -> Result<Vec<u8>, &'static str> {
        const LIMIT: usize = 16 * 1024 * 1024;
        match self {
            Self::Nkpi(pack) => {
                let entry = pack.find(path).ok_or("条目不存在")?;
                let group = entry.chunk_index;
                if entry.data_size != 0
                    && let Some(&(end, expanded)) = pack.groups.get(group)
                {
                    let start = group.checked_sub(1).map_or(0, |i| pack.groups[i].0);
                    if (expanded > LIMIT || end.saturating_sub(start) > LIMIT)
                        && !pack.edits.contains_key(&entry.index)
                    {
                        return Err("NKPI 压缩分组超过 16 MiB，未读取条目");
                    }
                }
                Ok(pack.read_data(entry))
            }
            Self::Protected(pack) => {
                let row = pack.find_row(path).ok_or("条目不存在")?;
                let record = pack.records.get(row).ok_or("条目不存在")?;
                let group = record.group_index as usize;
                if record.data_size != 0
                    && let Some(&(end, expanded)) = pack.groups.get(group)
                {
                    let start = group.checked_sub(1).map_or(0, |i| pack.groups[i].0);
                    if (expanded as usize > LIMIT || end.saturating_sub(start) as usize > LIMIT)
                        && !pack.edits.contains_key(&row)
                    {
                        return Err("分段保护型 PVF 压缩分组超过 16 MiB，未读取条目");
                    }
                }
                Ok(pack.read_record(row))
            }
            _ => Ok(self.read_file(path)),
        }
    }

    pub(crate) fn compact_paths(&self) -> Option<&super::compact_paths::CompactPathIndex> {
        match self {
            Self::Nkpi(a) => Some(a.path_index()),
            Self::Protected(a) => Some(a.path_index()),
            _ => None,
        }
    }

    /// Clears transient per-archive caches (`.str` LRU, wide-pool block LRU, solid-group LRU,
    /// and local Korean-repair cache). Callers that want immediate OS page return should call
    /// [`reclaim_allocator_memory`] *after* releasing any `RwLock<Source>` guard to avoid
    /// holding archive locks across thread-pool broadcasts.
    pub(crate) fn trim_transient_caches(&self) {
        match self {
            Self::Nkpi(a) => a.trim_transient_caches(),
            Self::Protected(a) => a.trim_transient_caches(),
            _ => {}
        }
    }

    /// Suspends `.str` LRU eviction while the returned guard is alive so bulk indexing
    /// passes decode each referenced `.str` table at most once.
    pub(crate) fn pin_bulk_str_cache(
        &self,
    ) -> Option<crate::core::archive::classic::stringview::BulkStrCachePin> {
        match self {
            Self::Nkpi(a) => Some(a.pin_bulk_str_cache()),
            Self::Protected(a) => Some(a.pin_bulk_str_cache()),
            _ => None,
        }
    }

    pub(crate) fn script_name_from_bytes_typed(
        &self,
        path_lower: &str,
        raw: &[u8],
        nkpi_type: Option<i32>,
    ) -> Option<String> {
        if raw.is_empty() {
            return None;
        }
        match self {
            Self::Classic(p) => p.get_name_from_script(path_lower, raw),
            Self::Legacy(a) => a.name_from_bytes(path_lower, raw),
            Self::Nkpi(a) => {
                let dt = nkpi_type.or_else(|| a.find(path_lower).map(|e| e.data_type));
                a.entry_name(path_lower, raw, dt, false, Default::default())
            }
            Self::Protected(a) => {
                let dt = nkpi_type.or_else(|| a.find(path_lower).map(|r| r.data_type as i32));
                a.entry_name(path_lower, raw, dt, false, Default::default())
            }
            Self::Npk(_) => None,
        }
    }

    pub fn script_name(&self, path_lower: &str) -> Option<String> {
        match self {
            Self::Classic(p) => p
                .get_file_index(path_lower)
                .and_then(|i| p.get_name_by_idx(i)),
            Self::Legacy(a) => a.script_name(path_lower),
            Self::Nkpi(a) => {
                let e = a.find(path_lower)?;
                if !super::script_name::solid_has_title(path_lower, Some(e.data_type)) {
                    return None;
                }
                let data = a.read_data(e);
                a.entry_name(
                    path_lower,
                    &data,
                    Some(e.data_type),
                    false,
                    Default::default(),
                )
            }
            Self::Protected(a) => {
                let row = a.find_row(path_lower)?;
                let rec = a.records.get(row)?;
                if !super::script_name::solid_has_title(path_lower, Some(rec.data_type as i32)) {
                    return None;
                }
                let data = a.read_record(row);
                a.entry_name(
                    path_lower,
                    &data,
                    Some(rec.data_type as i32),
                    false,
                    Default::default(),
                )
            }
            Self::Npk(_) => None,
        }
    }

    /// Reads and maps a batch of archive entries in parallel, coalescing solid-archive entries
    /// (`Nkpi` / `Protected`) by solid group so each touched zlib group is decrypted and inflated
    /// at most once with zero `Mutex` cache contention and zero per-entry `Vec<u8>` copies.
    #[cfg(feature = "gui")]
    pub(crate) fn par_map_paths<T, R>(
        &self,
        items: &[T],
        path_of: impl Fn(&T) -> &str + Sync,
        map: impl Fn(usize, &T, &[u8], Option<i32>) -> Option<R> + Sync + Send,
    ) -> Vec<(usize, R)>
    where
        T: Sync,
        R: Send,
    {
        if items.is_empty() {
            return Vec::new();
        }
        match self {
            Self::Nkpi(arc) => {
                let mut edited: Vec<(usize, usize, i32)> = Vec::new();
                let mut solid: Vec<(usize, usize, usize)> = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let Some(e) = arc.find(path_of(item)) else {
                        continue;
                    };
                    if arc.edits.contains_key(&e.index) {
                        edited.push((idx, e.index, e.data_type));
                    } else if e.data_size > 0 {
                        solid.push((e.chunk_index, e.index, idx));
                    }
                }
                solid.par_sort_unstable_by_key(|&(g, row, _)| (g, row));
                let groups = solid_group_ranges(&solid);
                let mut out: Vec<(usize, R)> = groups
                    .par_iter()
                    .flat_map(|(group, range)| {
                        let Some(chunk) = arc.decompress_chunk_uncached(*group) else {
                            return Vec::new();
                        };
                        let mut local = Vec::new();
                        for &(_, row, idx) in &solid[range.clone()] {
                            let e = &arc.entries[row];
                            let end = e.data_offset.saturating_add(e.data_size);
                            if let Some(raw) = chunk.get(e.data_offset..end)
                                && let Some(res) = map(idx, &items[idx], raw, Some(e.data_type))
                            {
                                local.push((idx, res));
                            }
                        }
                        local
                    })
                    .collect();
                for (idx, row, dt) in edited {
                    if let Some(raw) = arc.edits.get(&row)
                        && let Some(res) = map(idx, &items[idx], raw, Some(dt))
                    {
                        out.push((idx, res));
                    }
                }
                out
            }
            Self::Protected(arc) => {
                let mut edited: Vec<(usize, usize, i32)> = Vec::new();
                let mut solid: Vec<(usize, usize, usize)> = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let Some(row) = arc.find_row(path_of(item)) else {
                        continue;
                    };
                    let rec = &arc.records[row];
                    if arc.edits.contains_key(&row) {
                        edited.push((idx, row, rec.data_type as i32));
                    } else if rec.data_size > 0 {
                        solid.push((rec.group_index as usize, row, idx));
                    }
                }
                solid.par_sort_unstable_by_key(|&(g, row, _)| (g, row));
                let groups = solid_group_ranges(&solid);
                let mut out: Vec<(usize, R)> = groups
                    .par_iter()
                    .flat_map(|(group, range)| {
                        let Ok(body) = arc.read_body_uncached(*group) else {
                            return Vec::new();
                        };
                        let mut local = Vec::new();
                        for &(_, row, idx) in &solid[range.clone()] {
                            let rec = &arc.records[row];
                            let off = rec.data_offset as usize;
                            let end = off.saturating_add(rec.data_size as usize);
                            if let Some(raw) = body.get(off..end)
                                && let Some(res) =
                                    map(idx, &items[idx], raw, Some(rec.data_type as i32))
                            {
                                local.push((idx, res));
                            }
                        }
                        local
                    })
                    .collect();
                for (idx, row, dt) in edited {
                    if let Some(raw) = arc.edits.get(&row)
                        && let Some(res) = map(idx, &items[idx], raw, Some(dt))
                    {
                        out.push((idx, res));
                    }
                }
                out
            }
            Self::Classic(pack) => items
                .par_iter()
                .enumerate()
                .map_init(Vec::new, |scratch, (idx, item)| {
                    let file_idx = pack.get_file_index(path_of(item))?;
                    let res =
                        pack.with_file_data(file_idx, scratch, |raw| map(idx, item, raw, None))?;
                    Some((idx, res))
                })
                .flatten()
                .collect(),
            Self::Legacy(arc) => items
                .par_iter()
                .enumerate()
                .filter_map(|(idx, item)| {
                    let raw = arc.read_by_path(path_of(item));
                    Some((idx, map(idx, item, &raw, None)?))
                })
                .collect(),
            Self::Npk(arc) => items
                .par_iter()
                .enumerate()
                .filter_map(|(idx, item)| {
                    let raw = arc.read_slice(path_of(item))?;
                    Some((idx, map(idx, item, raw, None)?))
                })
                .collect(),
        }
    }

    /// Synchronous micro-batched, throttled streaming variant of `par_map_paths`.
    /// Runs on [`bg_pool`] in batches of 24 solid groups with per-thread buffer reuse so
    /// cold synchronous indexing (`GameIndex::build`) keeps peak memory and CPU bounded.
    pub(crate) fn par_visit_paths_sync<T, R>(
        &self,
        items: &[T],
        path_of: impl Fn(&T) -> &str + Sync,
        map: impl Fn(usize, &T, &[u8], Option<i32>) -> Option<R> + Sync + Send,
        mut on_batch: impl FnMut(Vec<(usize, R)>),
    ) where
        T: Sync,
        R: Send,
    {
        const SOLID_GROUP_BATCH: usize = 24;
        const FLAT_ENTRY_BATCH: usize = 2048;

        if items.is_empty() {
            return;
        }
        let pool = bg_pool();
        match self {
            Self::Nkpi(arc) => {
                let mut edited = Vec::new();
                let mut solid = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let Some(e) = arc.find(path_of(item)) else {
                        continue;
                    };
                    if arc.edits.contains_key(&e.index) {
                        edited.push((idx, e.index, e.data_type));
                    } else if e.data_size > 0 {
                        solid.push((e.chunk_index, e.index, idx));
                    }
                }
                pool.install(|| solid.par_sort_unstable_by_key(|&(g, row, _)| (g, row)));
                let groups = solid_group_ranges(&solid);
                if !edited.is_empty() {
                    let mut edited_res = Vec::with_capacity(edited.len());
                    for &(idx, row, dt) in &edited {
                        if let Some(raw) = arc.edits.get(&row)
                            && let Some(res) = map(idx, &items[idx], raw, Some(dt))
                        {
                            edited_res.push((idx, res));
                        }
                    }
                    if !edited_res.is_empty() {
                        on_batch(edited_res);
                    }
                }
                let scratch_pool = SolidScratchPool::new();
                for chunk in groups.chunks(SOLID_GROUP_BATCH) {
                    let batch: Vec<(usize, R)> = pool.install(|| {
                        chunk
                            .par_iter()
                            .map_init(
                                || scratch_pool.checkout(),
                                |lease, (group, range)| {
                                    let s = lease.get_mut();
                                    if arc
                                        .decompress_chunk_into(
                                            *group,
                                            &mut s.lcg_buf,
                                            &mut s.decomp,
                                            &mut s.body_buf,
                                        )
                                        .is_none()
                                    {
                                        return Vec::new();
                                    }
                                    let mut local = Vec::with_capacity(range.len());
                                    for &(_, row, idx) in &solid[range.clone()] {
                                        let e = &arc.entries[row];
                                        let end = e.data_offset.saturating_add(e.data_size);
                                        if end <= s.body_buf.len()
                                            && let Some(res) = map(
                                                idx,
                                                &items[idx],
                                                &s.body_buf[e.data_offset..end],
                                                Some(e.data_type),
                                            )
                                        {
                                            local.push((idx, res));
                                        }
                                    }
                                    local
                                },
                            )
                            .flatten()
                            .collect()
                    });
                    if !batch.is_empty() {
                        on_batch(batch);
                    }
                }
            }
            Self::Protected(arc) => {
                let mut edited = Vec::new();
                let mut solid = Vec::with_capacity(items.len());
                for (idx, item) in items.iter().enumerate() {
                    let Some(row) = arc.find_row(path_of(item)) else {
                        continue;
                    };
                    let rec = &arc.records[row];
                    if arc.edits.contains_key(&row) {
                        edited.push((idx, row, rec.data_type as i32));
                    } else if rec.data_size > 0 {
                        solid.push((rec.group_index as usize, row, idx));
                    }
                }
                pool.install(|| solid.par_sort_unstable_by_key(|&(g, row, _)| (g, row)));
                let groups = solid_group_ranges(&solid);
                if !edited.is_empty() {
                    let mut edited_res = Vec::with_capacity(edited.len());
                    for &(idx, row, dt) in &edited {
                        if let Some(raw) = arc.edits.get(&row)
                            && let Some(res) = map(idx, &items[idx], raw, Some(dt))
                        {
                            edited_res.push((idx, res));
                        }
                    }
                    if !edited_res.is_empty() {
                        on_batch(edited_res);
                    }
                }
                let scratch_pool = SolidScratchPool::new();
                for chunk in groups.chunks(SOLID_GROUP_BATCH) {
                    let batch: Vec<(usize, R)> = pool.install(|| {
                        chunk
                            .par_iter()
                            .map_init(
                                || scratch_pool.checkout(),
                                |lease, (group, range)| {
                                    let s = lease.get_mut();
                                    if arc
                                        .read_body_into(
                                            *group,
                                            &mut s.lcg_buf,
                                            &mut s.decomp,
                                            &mut s.body_buf,
                                        )
                                        .is_err()
                                    {
                                        return Vec::new();
                                    }
                                    let mut local = Vec::with_capacity(range.len());
                                    for &(_, row, idx) in &solid[range.clone()] {
                                        let r = &arc.records[row];
                                        let off = r.data_offset as usize;
                                        let end = off.saturating_add(r.data_size as usize);
                                        if end <= s.body_buf.len()
                                            && let Some(res) = map(
                                                idx,
                                                &items[idx],
                                                &s.body_buf[off..end],
                                                Some(r.data_type as i32),
                                            )
                                        {
                                            local.push((idx, res));
                                        }
                                    }
                                    local
                                },
                            )
                            .flatten()
                            .collect()
                    });
                    if !batch.is_empty() {
                        on_batch(batch);
                    }
                }
            }
            Self::Classic(pack) => {
                for base in (0..items.len()).step_by(FLAT_ENTRY_BATCH) {
                    let slice = &items[base..(base + FLAT_ENTRY_BATCH).min(items.len())];
                    let batch: Vec<(usize, R)> = pool.install(|| {
                        slice
                            .par_iter()
                            .enumerate()
                            .map_init(Vec::new, |scratch, (rel, item)| {
                                let idx = base + rel;
                                let file_idx = pack.get_file_index(path_of(item))?;
                                let res = pack.with_file_data(file_idx, scratch, |raw| {
                                    map(idx, item, raw, None)
                                })?;
                                Some((idx, res))
                            })
                            .flatten()
                            .collect()
                    });
                    if !batch.is_empty() {
                        on_batch(batch);
                    }
                }
            }
            Self::Legacy(arc) => {
                for base in (0..items.len()).step_by(FLAT_ENTRY_BATCH) {
                    let slice = &items[base..(base + FLAT_ENTRY_BATCH).min(items.len())];
                    let batch: Vec<(usize, R)> = pool.install(|| {
                        slice
                            .par_iter()
                            .enumerate()
                            .filter_map(|(rel, item)| {
                                let idx = base + rel;
                                let raw = arc.read_by_path(path_of(item));
                                Some((idx, map(idx, item, &raw, None)?))
                            })
                            .collect()
                    });
                    if !batch.is_empty() {
                        on_batch(batch);
                    }
                }
            }
            Self::Npk(arc) => {
                for base in (0..items.len()).step_by(FLAT_ENTRY_BATCH) {
                    let slice = &items[base..(base + FLAT_ENTRY_BATCH).min(items.len())];
                    let batch: Vec<(usize, R)> = pool.install(|| {
                        slice
                            .par_iter()
                            .enumerate()
                            .filter_map(|(rel, item)| {
                                let idx = base + rel;
                                let raw = arc.read_slice(path_of(item))?;
                                Some((idx, map(idx, item, raw, None)?))
                            })
                            .collect()
                    });
                    if !batch.is_empty() {
                        on_batch(batch);
                    }
                }
            }
        }
    }

    /// Micro-batched, cancellable background variant of [`Self::par_map_paths`].
    /// Acquires a shared `RwLock<Source>` read lock and releases it every 24 solid groups
    /// (or 2,048 non-solid entries) on a throttled, below-normal-priority background thread pool
    /// so UI interaction stays responsive while keeping CPU and transient memory bounded.
    #[cfg(feature = "gui")]
    pub(crate) fn par_map_paths_background<T, R>(
        source: &std::sync::RwLock<Self>,
        items: &[T],
        cancelled: &std::sync::atomic::AtomicBool,
        on_progress: impl Fn(usize),
        path_of: impl Fn(&T) -> &str + Sync,
        map: impl Fn(&Self, usize, &T, &[u8], Option<i32>) -> Option<R> + Sync + Send,
    ) -> Option<Vec<(usize, R)>>
    where
        T: Sync,
        R: Send,
    {
        let mut out = Vec::with_capacity(items.len().min(65_536));
        let ok = Self::par_visit_paths_background(
            source,
            items,
            cancelled,
            on_progress,
            path_of,
            map,
            |batch| out.extend(batch),
        );
        ok.then_some(out)
    }

    /// Streaming variant of [`Self::par_map_paths_background`] that delivers each small batch
    /// to `on_batch` immediately rather than buffering all results in a single `Vec`.
    #[cfg(feature = "gui")]
    pub(crate) fn par_visit_paths_background<T, R>(
        source: &std::sync::RwLock<Self>,
        items: &[T],
        cancelled: &std::sync::atomic::AtomicBool,
        on_progress: impl Fn(usize),
        path_of: impl Fn(&T) -> &str + Sync,
        map: impl Fn(&Self, usize, &T, &[u8], Option<i32>) -> Option<R> + Sync + Send,
        mut on_batch: impl FnMut(Vec<(usize, R)>),
    ) -> bool
    where
        T: Sync,
        R: Send,
    {
        use std::sync::atomic::Ordering::Relaxed;

        const SOLID_GROUP_BATCH: usize = 24;
        const FLAT_ENTRY_BATCH: usize = 2048;

        if cancelled.load(Relaxed) {
            return false;
        }
        if items.is_empty() {
            return true;
        }

        enum Plan {
            Solid {
                solid: Vec<(usize, usize, usize)>,
                edited: Vec<(usize, usize, i32)>,
            },
            Flat,
        }

        let lock = || source.read().unwrap_or_else(|e| e.into_inner());
        let plan = {
            let guard = lock();
            if cancelled.load(Relaxed) {
                return false;
            }
            match &*guard {
                Self::Nkpi(arc) => {
                    let mut edited = Vec::new();
                    let mut solid = Vec::with_capacity(items.len());
                    for (idx, item) in items.iter().enumerate() {
                        let Some(e) = arc.find(path_of(item)) else {
                            continue;
                        };
                        if arc.edits.contains_key(&e.index) {
                            edited.push((idx, e.index, e.data_type));
                        } else if e.data_size > 0 {
                            solid.push((e.chunk_index, e.index, idx));
                        }
                    }
                    Plan::Solid { solid, edited }
                }
                Self::Protected(arc) => {
                    let mut edited = Vec::new();
                    let mut solid = Vec::with_capacity(items.len());
                    for (idx, item) in items.iter().enumerate() {
                        let Some(row) = arc.find_row(path_of(item)) else {
                            continue;
                        };
                        let rec = &arc.records[row];
                        if arc.edits.contains_key(&row) {
                            edited.push((idx, row, rec.data_type as i32));
                        } else if rec.data_size > 0 {
                            solid.push((rec.group_index as usize, row, idx));
                        }
                    }
                    Plan::Solid { solid, edited }
                }
                _ => Plan::Flat,
            }
        };

        let pool = bg_pool();
        match plan {
            Plan::Solid { mut solid, edited } => {
                // Sort and coalesce solid groups on the throttled background pool.
                pool.install(|| solid.par_sort_unstable_by_key(|&(g, row, _)| (g, row)));
                let groups = solid_group_ranges(&solid);

                if !edited.is_empty() {
                    if cancelled.load(Relaxed) {
                        return false;
                    }
                    let mut edited_res = Vec::with_capacity(edited.len());
                    {
                        let guard = lock();
                        if cancelled.load(Relaxed) {
                            return false;
                        }
                        for &(idx, row, dt) in &edited {
                            let owned;
                            let raw: Option<&[u8]> = match &*guard {
                                Self::Nkpi(arc) => match arc.edits.get(&row) {
                                    Some(buf) => Some(buf.as_slice()),
                                    None => {
                                        owned = arc
                                            .entries
                                            .get(row)
                                            .map(|e| arc.read_data(e))
                                            .unwrap_or_default();
                                        (!owned.is_empty()).then_some(owned.as_slice())
                                    }
                                },
                                Self::Protected(arc) => match arc.edits.get(&row) {
                                    Some(buf) => Some(buf.as_slice()),
                                    None => {
                                        owned = arc.read_by_path(path_of(&items[idx]));
                                        (!owned.is_empty()).then_some(owned.as_slice())
                                    }
                                },
                                _ => None,
                            };
                            if let Some(raw) = raw
                                && let Some(res) = map(&guard, idx, &items[idx], raw, Some(dt))
                            {
                                edited_res.push((idx, res));
                            }
                        }
                    }
                    if !edited_res.is_empty() {
                        on_batch(edited_res);
                    }
                    on_progress(edited.len());
                }

                let scratch_pool = SolidScratchPool::new();
                for chunk in groups.chunks(SOLID_GROUP_BATCH) {
                    if cancelled.load(Relaxed) {
                        return false;
                    }
                    let (batch_res, batch_items) = {
                        let guard = lock();
                        if cancelled.load(Relaxed) {
                            return false;
                        }
                        let count: usize = chunk.iter().map(|(_, r)| r.len()).sum();
                        let res: Vec<(usize, R)> = pool.install(|| {
                            chunk
                                .par_iter()
                                .map_init(
                                    || scratch_pool.checkout(),
                                    |lease, (group, range)| {
                                        if cancelled.load(Relaxed) {
                                            return Vec::new();
                                        }
                                        let s = lease.get_mut();
                                        let mut local = Vec::with_capacity(range.len());
                                        match &*guard {
                                            Self::Nkpi(arc) => {
                                                if arc
                                                    .decompress_chunk_into(
                                                        *group,
                                                        &mut s.lcg_buf,
                                                        &mut s.decomp,
                                                        &mut s.body_buf,
                                                    )
                                                    .is_none()
                                                {
                                                    return Vec::new();
                                                }
                                                for &(_, row, idx) in &solid[range.clone()] {
                                                    let e = &arc.entries[row];
                                                    let raw = if let Some(edited_raw) =
                                                        arc.edits.get(&row)
                                                    {
                                                        Some(edited_raw.as_slice())
                                                    } else {
                                                        let end = e
                                                            .data_offset
                                                            .saturating_add(e.data_size);
                                                        s.body_buf.get(e.data_offset..end)
                                                    };
                                                    if let Some(raw) = raw
                                                        && let Some(r) = map(
                                                            &guard,
                                                            idx,
                                                            &items[idx],
                                                            raw,
                                                            Some(e.data_type),
                                                        )
                                                    {
                                                        local.push((idx, r));
                                                    }
                                                }
                                            }
                                            Self::Protected(arc) => {
                                                if arc
                                                    .read_body_into(
                                                        *group,
                                                        &mut s.lcg_buf,
                                                        &mut s.decomp,
                                                        &mut s.body_buf,
                                                    )
                                                    .is_err()
                                                {
                                                    return Vec::new();
                                                }
                                                for &(_, row, idx) in &solid[range.clone()] {
                                                    let rec = &arc.records[row];
                                                    let raw = if let Some(edited_raw) =
                                                        arc.edits.get(&row)
                                                    {
                                                        Some(edited_raw.as_slice())
                                                    } else {
                                                        let off = rec.data_offset as usize;
                                                        let end = off
                                                            .saturating_add(rec.data_size as usize);
                                                        s.body_buf.get(off..end)
                                                    };
                                                    if let Some(raw) = raw
                                                        && let Some(r) = map(
                                                            &guard,
                                                            idx,
                                                            &items[idx],
                                                            raw,
                                                            Some(rec.data_type as i32),
                                                        )
                                                    {
                                                        local.push((idx, r));
                                                    }
                                                }
                                            }
                                            _ => {}
                                        }
                                        local
                                    },
                                )
                                .flatten()
                                .collect()
                        });
                        (res, count)
                    };
                    if cancelled.load(Relaxed) {
                        return false;
                    }
                    if !batch_res.is_empty() {
                        on_batch(batch_res);
                    }
                    on_progress(batch_items);
                    std::thread::yield_now();
                }
                !cancelled.load(Relaxed)
            }
            Plan::Flat => {
                for (base, chunk) in items.chunks(FLAT_ENTRY_BATCH).enumerate() {
                    if cancelled.load(Relaxed) {
                        return false;
                    }
                    let start = base * FLAT_ENTRY_BATCH;
                    let batch_res = {
                        let guard = lock();
                        if cancelled.load(Relaxed) {
                            return false;
                        }
                        pool.install(|| {
                            guard.par_map_paths(chunk, &path_of, |rel, item, raw, dt| {
                                map(&guard, start + rel, item, raw, dt)
                            })
                        })
                    };
                    if cancelled.load(Relaxed) {
                        return false;
                    }
                    if !batch_res.is_empty() {
                        on_batch(
                            batch_res
                                .into_iter()
                                .map(|(rel, r)| (start + rel, r))
                                .collect(),
                        );
                    }
                    on_progress(chunk.len());
                    std::thread::yield_now();
                }
                !cancelled.load(Relaxed)
            }
        }
    }

    pub(crate) fn lookup_string_link(&self, id: i32, key: &str) -> Option<String> {
        match self {
            Self::Classic(pack) => pack.strview.lookup_str_opt(id, key),
            Self::Legacy(pack) => pack.lookup_string_link(id, key),
            Self::Nkpi(pack) => pack.lookup_string_link(id, key),
            Self::Protected(pack) => pack.lookup_string_link(id, key),
            Self::Npk(_) => None,
        }
    }

    pub(crate) fn affects_script_names(&self, path: &str) -> bool {
        match self {
            Self::Classic(pack) => pack.affects_script_names(path),
            Self::Legacy(pack) => pack.affects_script_names(path),
            Self::Nkpi(_) | Self::Protected(_) => {
                let norm = crate::core::archive::crypto::normalize_archive_path(path);
                crate::core::archive::classic::stringview::is_string_link_table(&norm)
                    || norm.ends_with(".str")
            }
            _ => false,
        }
    }

    pub fn text_codec(&self) -> TextCodec {
        match self {
            Self::Classic(p) => TextCodec {
                base: p.encoding,
                comment: p.comment_encoding,
            },
            Self::Legacy(a) => a.text_codec(),
            _ => {
                let enc = self.effective_encoding();
                TextCodec {
                    base: enc,
                    comment: enc,
                }
            }
        }
    }

    pub fn effective_encoding(&self) -> TextEncoding {
        match self {
            Self::Classic(p) => p.encoding,
            Self::Legacy(a) => a.encoding,
            Self::Nkpi(a) => a.ansi_encoding,
            Self::Protected(a) => a.ansi_encoding,
            Self::Npk(_) => TextEncoding::UTF8,
        }
    }

    pub fn is_encoding_auto(&self) -> bool {
        match self {
            Self::Classic(p) => p.encoding_auto,
            Self::Legacy(a) => a.encoding_auto,
            Self::Nkpi(a) => a.encoding_auto,
            Self::Protected(a) => a.encoding_auto,
            Self::Npk(_) => false,
        }
    }

    pub fn secondary_encoding(&self) -> Option<TextEncoding> {
        match self {
            Self::Classic(p) => p.secondary_encoding,
            _ => None,
        }
    }

    pub fn set_encoding(&mut self, enc: TextEncoding) {
        match self {
            Self::Classic(p) => p.set_encoding(enc),
            Self::Legacy(a) => a.set_encoding(enc),
            Self::Nkpi(a) => a.set_encoding(enc),
            Self::Protected(a) => a.set_encoding(enc),
            Self::Npk(_) => {}
        }
    }

    pub fn is_script_bytes(&self, data: &[u8]) -> bool {
        match self {
            Self::Classic(_) => is_classic_script_magic(data),
            Self::Nkpi(_) | Self::Protected(_) => is_nkpi_script(data),
            Self::Legacy(_) | Self::Npk(_) => false,
        }
    }

    pub fn search(&self, req: &SearchRequest) -> SearchOutcome {
        self.search_scoped(req, SearchScope::default())
    }

    pub(crate) fn search_with_cancel(
        &self,
        req: &SearchRequest,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> SearchOutcome {
        self.search_scoped(
            req,
            SearchScope {
                cancel: Some(cancel),
                ..Default::default()
            },
        )
    }

    /// The virtual explorer needs complete sets, not a succession of capped pages.
    #[allow(dead_code)]
    pub(crate) fn search_layers(
        &self,
        requests: &[SearchRequest],
        exclude: &[String],
    ) -> SearchOutcome {
        self.search_layers_inner(requests, exclude, None)
    }

    pub(crate) fn search_layers_with_cancel(
        &self,
        requests: &[SearchRequest],
        exclude: &[String],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> SearchOutcome {
        self.search_layers_inner(requests, exclude, Some(cancel))
    }

    fn search_layers_inner(
        &self,
        requests: &[SearchRequest],
        exclude: &[String],
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> SearchOutcome {
        use crate::core::text::search::KeywordMatcher;
        let start = Instant::now();
        let token = SearchCancel(cancel);
        if token.is_cancelled() {
            return SearchOutcome::cancelled(start);
        }
        let Some(initial) = requests.first() else {
            return SearchScope::default().page(std::iter::empty(), 0, false, start, 0);
        };
        let filters: Vec<_> = exclude
            .iter()
            .map(|s| KeywordMatcher::new(s, false, false))
            .collect();
        let mut content = requests
            .iter()
            .filter(|q| q.kind != SearchKind::Path)
            .peekable();
        let first = content.next().unwrap_or(initial);
        let paths: Vec<_> = requests
            .iter()
            .skip(usize::from(first.kind == SearchKind::Path))
            .filter(|q| q.kind == SearchKind::Path)
            .map(|q| KeywordMatcher::new(&q.keyword, q.start_match, q.use_like))
            .collect();
        let path_matches = |path: &str| {
            paths.iter().all(|m| m.matches(path)) && !filters.iter().any(|m| m.matches(path))
        };
        let keep_name = |_: &str, name: Option<&str>| {
            !name.is_some_and(|n| filters.iter().any(|m| m.matches(n)))
        };
        let scope = |last: bool| SearchScope {
            unpaged: true,
            include_filename: true,
            started: Some(start),
            name_filter: (last && !filters.is_empty()).then_some(&keep_name),
            cancel,
            ..Default::default()
        };
        // A path addresses only the current index row. A shadowed record must
        // never contribute a hit that a subsequent batch edits on another row.
        let visible: Option<Vec<_>> = match self {
            Self::Classic(p) if p.index.len() != p.files.len() => {
                Some(p.index.values().copied().collect())
            }
            _ => None,
        };
        // Millions of titles can alternate between more .str tables than the
        // interactive LRU holds. Share the indexer's bounded budget for this pass.
        let str_pin = requests
            .iter()
            .any(|q| q.kind == SearchKind::Name)
            .then(|| self.pin_bulk_str_cache())
            .flatten();
        #[cfg(test)]
        super::search::timing::mark("dispatch_candidates");
        let mut out = self.search_scoped(
            first,
            SearchScope {
                classic_rows: visible.as_deref(),
                path_filter: (!paths.is_empty() || !filters.is_empty()).then_some(&path_matches),
                ..scope(content.peek().is_none())
            },
        );
        while let Some(req) = content.next() {
            if out.hits.is_empty()
                || out.truncated
                || token.is_cancelled()
                || start.elapsed() > super::search::DEFAULT_BUDGET
            {
                break;
            }
            let next = scope(content.peek().is_none());
            out = if let Self::Classic(pack) = self {
                let rows: Vec<_> = out
                    .hits
                    .iter()
                    .take_while(|_| !token.is_cancelled())
                    .filter_map(|h| pack.get_file_index(&h.path))
                    .collect();
                self.search_scoped(
                    req,
                    SearchScope {
                        classic_rows: Some(&rows),
                        ..next
                    },
                )
            } else {
                let candidates: std::collections::HashSet<_> = out
                    .hits
                    .iter()
                    .take_while(|_| !token.is_cancelled())
                    .map(|h| h.path.as_str())
                    .collect();
                self.search_scoped(
                    req,
                    SearchScope {
                        path_filter: Some(&|path| candidates.contains(path)),
                        ..next
                    },
                )
            };
        }
        #[cfg(test)]
        super::search::timing::mark("cleanup");
        if let Some(pin) = str_pin {
            drop(pin);
            match self {
                Self::Nkpi(a) => a.restore_string_budget(),
                Self::Protected(a) => a.restore_string_budget(),
                _ => {}
            }
        }
        // A cancellation between layers must not expose the previous layer's
        // unfiltered matches, including after restoring the interactive budget.
        if token.is_cancelled() {
            return SearchOutcome::cancelled(start);
        }
        if out.timed_out || start.elapsed() > super::search::DEFAULT_BUDGET {
            out.timed_out = true;
            out.truncated = true;
            out.hits.clear();
            out.message = "搜索超时，请缩小搜索范围".into();
        }
        out.elapsed_ms = start.elapsed().as_millis();
        out
    }

    pub(crate) fn search_scoped(
        &self,
        req: &SearchRequest,
        scope: SearchScope<'_>,
    ) -> SearchOutcome {
        match self {
            Self::Classic(p) => search_classic_scoped(
                p,
                req.kind,
                &req.keyword,
                req.start_match,
                req.use_like,
                req.max,
                scope,
            ),
            Self::Legacy(a) => a.search_request(req, scope),
            Self::Nkpi(a) => a.search_request(req, scope),
            Self::Protected(a) => a.search_request(req, scope),
            Self::Npk(a) => {
                let t0 = Instant::now();
                let matcher = crate::core::text::search::KeywordMatcher::new(
                    &req.keyword,
                    req.start_match,
                    req.use_like,
                );
                let hits = a
                    .entries
                    .iter()
                    .take_while(|_| !scope.is_cancelled())
                    .filter(|e| matcher.matches(&e.path_lower) && scope.accepts_path(&e.path_lower))
                    .map(|e| SearchHit {
                        path: e.path_lower.clone(),
                        name: None,
                        size: e.size,
                    });
                scope.page(hits, search_limit(req.max), false, t0, 0)
            }
        }
    }

    pub fn open_timings(&self) -> OpenTimings {
        match self {
            Self::Classic(p) => p.open_timings,
            Self::Nkpi(a) => a.open_timings,
            Self::Legacy(a) => a.open_timings,
            Self::Protected(a) => a.open_timings,
            Self::Npk(_) => OpenTimings::default(),
        }
    }

    pub fn verify(&self) -> VerifyReport {
        let t0 = Instant::now();
        match self {
            Self::Classic(pack) => {
                let (tree_ok, ok, bad) = pack.verify_all();
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                VerifyReport {
                    supported: true,
                    ok_count: ok,
                    bad_count: bad + usize::from(!tree_ok),
                    elapsed_ms: ms,
                    summary: format!(
                        "经典 PVF 校验: tree_crc={}, files ok={ok}, bad={bad} ({ms:.1} ms)",
                        if tree_ok { "OK" } else { "BAD" }
                    ),
                }
            }
            Self::Legacy(arc) => {
                let (ok_count, bad_count) = arc.verify_all();
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                let format = arc.format_name();
                let method = if arc.has_stored_crc() {
                    "目录和载荷 CRC 校验"
                } else {
                    "结构校验（格式无 CRC）"
                };
                VerifyReport {
                    supported: true,
                    ok_count,
                    bad_count,
                    elapsed_ms: ms,
                    summary: format!(
                        "{format} {method}: files ok={ok_count}, bad={bad_count} ({ms:.1} ms)"
                    ),
                }
            }
            Self::Nkpi(arc) => {
                let report = arc.verify_all();
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                let layout_bad = usize::from(!arc.can_edit());
                let bad = layout_bad
                    + report.inflate_errors
                    + report.size_errors
                    + report.invalid_entries
                    + report.bad_string_refs;
                VerifyReport {
                    supported: true,
                    ok_count: report.ok_groups,
                    bad_count: bad,
                    elapsed_ms: ms,
                    summary: format!(
                        "NKPI 校验: layout_bad={layout_bad}, groups ok={}/{}, inflate_err={}, size_err={}, invalid_entries={}, bad_str_refs={}, body={:.2} MiB ({ms:.1} ms)",
                        report.ok_groups,
                        arc.group_count,
                        report.inflate_errors,
                        report.size_errors,
                        report.invalid_entries,
                        report.bad_string_refs,
                        report.total_bytes as f64 / 1_048_576.0
                    ),
                }
            }
            Self::Protected(arc) => {
                let report = arc.verify_all();
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                let layout_bad = usize::from(!arc.can_edit());
                let bad = layout_bad
                    + report.inflate_errors
                    + report.size_errors
                    + report.invalid_entries
                    + report.bad_string_refs;
                VerifyReport {
                    supported: true,
                    ok_count: report.ok_groups,
                    bad_count: bad,
                    elapsed_ms: ms,
                    summary: format!(
                        "分段保护 PVF 校验: layout_bad={layout_bad}, groups ok={}/{}, inflate_err={}, size_err={}, invalid_entries={}, bad_str_refs={}, body={:.2} MiB ({ms:.1} ms)",
                        report.ok_groups,
                        arc.group_count,
                        report.inflate_errors,
                        report.size_errors,
                        report.invalid_entries,
                        report.bad_string_refs,
                        report.total_bytes as f64 / 1_048_576.0
                    ),
                }
            }
            Self::Npk(_) => {
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                VerifyReport {
                    supported: false,
                    ok_count: 0,
                    bad_count: 0,
                    elapsed_ms: ms,
                    summary: format!("{} 暂不支持全量校验 ({ms:.1} ms)", self.kind_label()),
                }
            }
        }
    }

    /// Parallel mixed-encoding roundtrip verification across all plain-text files in the archive.
    pub fn verify_text_roundtrip(&self) -> Result<TextCheckReport, String> {
        let t0 = Instant::now();
        let codec = self.text_codec();
        type Acc = (usize, usize, usize, usize, usize, Vec<(String, usize)>);
        let reduce_acc = |mut a: Acc, b: Acc| {
            a.0 += b.0;
            a.1 += b.1;
            a.2 += b.2;
            a.3 += b.3;
            a.4 += b.4;
            if a.5.len() < 10 {
                a.5.extend(b.5.into_iter().take(10 - a.5.len()));
            }
            a
        };
        let check_one = |path_lower: &str, raw: &[u8]| -> Acc {
            let dec = decode_text_file(path_lower, raw, codec);
            let fail = usize::from(!dec.roundtrip_ok);
            let mixed = usize::from(dec.encodings_used.len() > 1);
            let esc_f = usize::from(dec.escaped_bytes > 0);
            let fails = if fail > 0 {
                vec![(path_lower.to_owned(), raw.len())]
            } else {
                Vec::new()
            };
            (1, fail, mixed, esc_f, dec.escaped_bytes, fails)
        };

        let (total_files, fail_count, mixed_count, escaped_files, escaped_bytes, sample_fails) =
            match self {
                Self::Classic(pack) => (0..pack.files.len())
                    .into_par_iter()
                    .map(|idx| {
                        let f = &pack.files[idx];
                        if f.data_len == 0 || f.data_len > 4 * 1024 * 1024 {
                            return (0, 0, 0, 0, 0, Vec::new());
                        }
                        let raw = pack.file_data(idx);
                        if is_classic_script_magic(&raw) {
                            return (0, 0, 0, 0, 0, Vec::new());
                        }
                        let lower = f.normalized_key();
                        if !is_text_like_ext(&lower) && !looks_like_plain_text(&raw) {
                            return (0, 0, 0, 0, 0, Vec::new());
                        }
                        check_one(&lower, &raw)
                    })
                    .reduce(|| (0, 0, 0, 0, 0, Vec::new()), reduce_acc),
                Self::Legacy(arc) => arc
                    .entries
                    .par_iter()
                    .map(|e| {
                        if e.data_len == 0 || e.data_len > 4 * 1024 * 1024 {
                            return (0, 0, 0, 0, 0, Vec::new());
                        }
                        let raw = arc.read_data(e);
                        if !is_text_like_ext(&e.path_lower) && !looks_like_plain_text(&raw) {
                            return (0, 0, 0, 0, 0, Vec::new());
                        }
                        check_one(&e.path_lower, &raw)
                    })
                    .reduce(|| (0, 0, 0, 0, 0, Vec::new()), reduce_acc),
                _ => return Err("textcheck 仅适用于包含纯文本文件的 Classic / Legacy PVF".into()),
            };

        Ok(TextCheckReport {
            total_files,
            fail_count,
            mixed_count,
            escaped_files,
            escaped_bytes,
            sample_fails,
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
        })
    }
}

static BG_POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();

/// Forces `mimalloc` to collect cross-thread delayed frees and immediately decommit
/// empty OS pages across the Rayon global pool, the background indexing pool (if started),
/// and the calling thread. Safe (a fast no-op) even if another global allocator is active.
///
/// Must NEVER be called while holding an `RwLock<Source>` guard, because `rayon::broadcast`
/// waits for worker threads that may block on the same lock.
pub fn reclaim_allocator_memory() {
    let in_bg_pool = BG_POOL
        .get()
        .is_some_and(|pool| pool.current_thread_index().is_some());
    if in_bg_pool {
        // `rayon::broadcast` targets the current thread's pool; hop to a scoped thread so
        // the global rayon pool is collected even when called from a `BG_POOL` worker.
        std::thread::scope(|s| {
            s.spawn(|| {
                rayon::broadcast(|_| {
                    // SAFETY: `mi_collect` is thread-safe and reclaims the current thread's mimalloc heap.
                    unsafe { libmimalloc_sys::mi_collect(true) };
                });
            });
        });
    } else {
        rayon::broadcast(|_| {
            // SAFETY: `mi_collect` is thread-safe and reclaims the current thread's mimalloc heap.
            unsafe { libmimalloc_sys::mi_collect(true) };
        });
    }
    if let Some(pool) = BG_POOL.get() {
        pool.broadcast(|_| {
            // SAFETY: `mi_collect` is thread-safe and reclaims the current thread's mimalloc heap.
            unsafe { libmimalloc_sys::mi_collect(true) };
        });
    }
    // SAFETY: `mi_collect` is thread-safe and reclaims the current thread's mimalloc heap.
    unsafe { libmimalloc_sys::mi_collect(true) };
}

/// Non-blocking variant of [`reclaim_allocator_memory`] for interactive UI paths when
/// background thread-pool work may still be draining (e.g., right after cancelling a job).
#[cfg(feature = "gui")]
pub(crate) fn reclaim_allocator_memory_async() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

    // Reclaim the UI thread's own heap immediately (< 0.5 ms).
    // SAFETY: `mi_collect` is thread-safe.
    unsafe { libmimalloc_sys::mi_collect(true) };

    if IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
    {
        let spawned = std::thread::Builder::new()
            .name("arad-reclaim".into())
            .spawn(|| {
                reclaim_allocator_memory();
                IN_FLIGHT.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            IN_FLIGHT.store(false, Ordering::Release);
        }
    }
}

/// Throttled, below-normal-priority thread pool for background indexing so UI responsiveness
/// stays smooth and background CPU usage stays bounded on high-core-count machines.
pub(crate) fn bg_pool() -> &'static rayon::ThreadPool {
    BG_POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(4);
        let threads = if cores <= 2 {
            1
        } else {
            (cores / 2).clamp(2, 4)
        };
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("arad-bg-{i}"))
            .start_handler(|_| lower_current_thread_priority())
            .build()
            .expect("failed to build background rayon thread pool")
    })
}

#[cfg(windows)]
fn lower_current_thread_priority() {
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn SetThreadPriority(thread: *mut std::ffi::c_void, priority: i32) -> i32;
    }
    const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
    // SAFETY: Adjusting the current worker thread's scheduling priority has no memory safety hazards.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(not(windows))]
fn lower_current_thread_priority() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn plan_fingerprint_uses_the_mapping_and_current_encoding_not_edits_or_path() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let other = dir.path().join("other.pvf");
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"synthetic".to_vec(),
            1,
            0,
            TextEncoding::UTF8,
            &[("a.txt", b"first")],
        ));
        assert!(source.plan_fingerprint().is_err());
        assert!(!source.uses_reference());
        source.save_verified_new(&input, &[]).unwrap();
        source.replace_entry("a.txt", b"other").unwrap();
        source.save_verified_new(&other, &[]).unwrap();
        let bytes = fs::read(&input).unwrap();
        assert_eq!(bytes.len(), fs::read(&other).unwrap().len());

        let mut opened = Source::open(&input, EncodingChoice::Auto).unwrap();
        let enc = opened.effective_encoding();
        let Source::Classic(pack) = &mut opened else {
            unreachable!()
        };
        // Simulate a path now pointing at different bytes without altering a live mapping.
        pack.path = Some(other.clone());
        pack.warnings.push("已使用完整对照目录恢复原包。".into());
        opened.replace_entry("a.txt", b"unsaved").unwrap();
        assert!(!opened.uses_reference());
        let original = opened.plan_fingerprint().unwrap();
        let fingerprint_input = opened.fingerprint_input().unwrap();
        assert_eq!(
            original,
            format!(
                "v1:classic:len={}:crc32={:08x}:encoding={}:auto=true",
                bytes.len(),
                crc32fast::hash(&bytes),
                enc.short_name()
            )
        );
        opened.set_encoding(enc);
        let fixed = opened.plan_fingerprint().unwrap();
        assert_ne!(original, fixed);
        drop(opened);
        assert_eq!(fingerprint_input.compute(), original);
        let changed = Source::open(&other, EncodingChoice::Fixed(enc)).unwrap();
        assert_ne!(fixed, changed.plan_fingerprint().unwrap());
    }

    #[test]
    fn plan_fingerprint_retains_the_original_recovery_directory() {
        use crate::core::archive::classic::pack::ENDING_CONTENT;
        use std::sync::atomic::AtomicU32;

        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("opaque.pvf");
        let reference = input.with_extension("pvf.reference");
        let write_reference = |empty_name: &str| {
            let mut pack = ClassicPack::from_memory_files(
                b"synthetic".to_vec(),
                1,
                0,
                TextEncoding::UTF8,
                &[("a.txt", b"body"), (empty_name, b"")],
            );
            pack.save(&reference, &AtomicU32::new(0)).unwrap();
            let bytes = fs::read(&reference).unwrap();
            fs::write(&reference, bytes.strip_suffix(ENDING_CONTENT).unwrap()).unwrap();
        };
        write_reference("b.txt");
        let bytes = fs::read(&reference).unwrap();
        // The only non-empty record is exactly one four-byte block.
        let (directory, payload) = bytes.split_at(bytes.len() - 4);
        fs::write(&input, payload).unwrap();
        let choice = EncodingChoice::Fixed(TextEncoding::UTF8);
        assert!(!Source::open(&reference, choice).unwrap().uses_reference());
        let mut first = Source::open(&input, choice).unwrap();
        let Source::Classic(pack) = &mut first else {
            unreachable!()
        };
        pack.warnings.clear();
        first.replace_entry("a.txt", b"unsaved").unwrap();
        write_reference("c.txt");
        let second = Source::open(&input, choice).unwrap();
        assert!(first.uses_reference() && second.uses_reference());
        let fingerprint = first.plan_fingerprint().unwrap();
        assert_eq!(
            fingerprint,
            format!(
                "v1:classic:len=4:crc32={:08x}:encoding=UTF8:auto=false:reference={}:{:08x}",
                crc32fast::hash(payload),
                directory.len(),
                crc32fast::hash(directory)
            )
        );
        assert_ne!(fingerprint, second.plan_fingerprint().unwrap());
    }

    #[test]
    fn verified_new_classic_checks_deletions_and_keeps_the_cli_report() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("out.pvf");
        let mut source = Source::Classic(ClassicPack::from_memory_files(
            b"synthetic".to_vec(),
            1,
            0,
            TextEncoding::UTF8,
            &[("a.txt", b"first")],
        ));
        let deleted = [String::from("a.txt")];
        assert!(source.save_verified_new(&output, &deleted).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        assert_eq!(
            source.save_verified_new(&output, &[]).unwrap(),
            "经典 PVF 校验: tree_crc=OK, files ok=1, bad=0"
        );
        source.replace_entry("a.txt", b"second").unwrap();
        assert!(source.save_verified_new(&output, &[]).is_err());
        let reopened = Source::open(&output, EncodingChoice::Auto).unwrap();
        assert_eq!(reopened.read_file("a.txt"), b"first");
    }

    #[test]
    fn verified_new_rejects_read_only_archives() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.npk");
        fs::write(&input, b"NeoplePack_Bill\0\0\0\0\0").unwrap();
        let mut source = Source::open(&input, EncodingChoice::Auto).unwrap();
        assert!(source.plan_fingerprint().is_err());
        assert!(!source.uses_reference());
        let output = dir.path().join("out.npk");
        assert!(source.save_verified_new(&output, &[]).is_err());
        assert!(!output.exists());
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Classic GUID-header PVF reader, lazy-decryption editor, and ciphertext-reusing repacker.

use crate::core::catalog::dict::{is_comment_sample_ext, is_sample_text_ext};

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use memmap2::Mmap;
use rayon::prelude::*;

use crate::core::archive::classic::stringview::StringView;
use crate::core::archive::classic::tables::{
    ListFileTable, StringTable, collect_stringtable_samples,
};
use crate::core::archive::crypto::{
    CLASSIC_XOR_KEY, crc32_seeded, create_buff_key, decrypt_classic_block_with_key,
    decrypt_classic_with_key, encrypt_classic_with_key, filename_hash, normalize_archive_path,
};
use crate::core::archive::script_name::{
    extract_classic_binary_name_at, extract_plain_text_script_name_at,
};
use crate::core::catalog::{is_classic_script_magic, normalize_rel_path};
use crate::core::text::detect::{
    ArchiveEncodingProfile, collect_text_line_samples, detect_comment_encoding,
    detect_encoding_profile,
};
use crate::core::text::encoding::{
    EncodingChoice, TextEncoding, decode_filename, encode_filename, encode_filename_lossless,
};

/// 41-byte trailer appended by `pvfUtility` when saving a PVF archive.
pub const ENDING_CONTENT: &[u8; 41] = b"\0This pvf Pack was created by pvfUtility.";

#[derive(Clone, Copy, Debug, Default)]
pub struct OpenTimings {
    pub header_ms: f64,
    pub tree_ms: f64,
    pub names_ms: f64,
    pub index_ms: f64,
    pub encoding_ms: f64,
    pub strings_ms: f64,
    pub links_ms: f64,
    pub lists_ms: f64,
    pub comments_ms: f64,
    pub total_ms: f64,
}

/// The position is relative to the directory immediately before this step,
/// so even a checkout into the middle of a batch has a well-defined inverse.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct RemovedFile {
    pub index: usize,
    pub file: PvfFile,
}

/// Bytes already held by history exclude alignment padding. For mapped rows
/// the original offset survives writes, so undo can simply drop the override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct PayloadState {
    checksum: u32,
    modified: bool,
    padding: Option<[u8; 3]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct PvfFile {
    pub name: String,
    pub name_bytes: Vec<u8>,
    pub name_hash: u32,
    pub data_len: usize,
    pub checksum: u32,
    pub offset: u64,
    /// Present for modified files and in-memory packs.
    /// Stores the 4-byte-aligned decrypted plaintext block (`override_data.len() == block_len()`).
    pub override_data: Option<Vec<u8>>,
    pub modified: bool,
}

impl PvfFile {
    pub fn new_empty(name: &str) -> Self {
        let norm = name.replace('\\', "/").to_ascii_lowercase();
        let name_bytes = encode_filename(&norm);
        Self::empty_with_name(norm, name_bytes)
    }

    fn empty_with_name(norm: String, name_bytes: Vec<u8>) -> Self {
        let name_hash = filename_hash(&name_bytes);
        Self {
            name: norm,
            name_bytes,
            name_hash,
            data_len: 0,
            checksum: name_hash,
            offset: 0,
            override_data: Some(Vec::new()),
            modified: true,
        }
    }

    #[inline]
    pub fn block_len(&self) -> usize {
        (self.data_len + 3) & !3
    }

    pub(crate) fn payload_state(&self) -> PayloadState {
        PayloadState {
            checksum: self.checksum,
            modified: self.modified,
            padding: self.override_data.as_ref().map(|block| {
                let mut padding = [0; 3];
                let tail = block
                    .get(self.data_len..self.block_len())
                    .unwrap_or_default();
                padding[..tail.len()].copy_from_slice(tail);
                padding
            }),
        }
    }

    #[inline]
    pub fn normalized_key(&self) -> String {
        self.lookup_key().into_owned()
    }

    pub(crate) fn lookup_key(&self) -> Cow<'_, str> {
        archive_lookup_key(&self.name)
    }

    pub fn short_name(&self) -> &str {
        match self.name.rfind('/') {
            Some(pos) if pos > 0 => &self.name[pos + 1..],
            _ => &self.name,
        }
    }

    pub fn path_name(&self) -> &str {
        match self.name.rfind('/') {
            Some(pos) if pos > 0 => &self.name[..pos],
            _ => "",
        }
    }

    /// Replaces file data with `bytes`, zero-padding to 4-byte alignment and recomputing checksum.
    pub fn write_file_data(&mut self, bytes: &[u8]) {
        self.data_len = bytes.len();
        let blen = self.block_len();
        let mut buf = vec![0u8; blen];
        buf[..self.data_len].copy_from_slice(bytes);
        self.checksum = create_buff_key(&buf, blen, self.name_hash);
        self.override_data = Some(buf);
        self.modified = true;
    }

    /// Compatibility wrapper. Invalid renames leave the row untouched.
    pub fn rename(&mut self, new_name: &str) {
        let _ = self.try_rename(new_name);
    }

    /// Rename a detached row only if both the new name and its seeded CRC
    /// can be constructed. A nonempty mapped payload must be loaded first.
    pub fn try_rename(&mut self, new_name: &str) -> Result<(), String> {
        let norm = new_name.replace('\\', "/").to_ascii_lowercase();
        let name_bytes = encode_filename_lossless(&norm)?;
        let name_hash = filename_hash(&name_bytes);
        let block = self
            .override_data
            .as_deref()
            .unwrap_or_default()
            .get(..self.block_len())
            .ok_or("改名前需要加载完整的对齐条目数据")?;
        self.checksum = crc32_seeded(block, name_hash);
        self.name = norm;
        self.name_bytes = name_bytes;
        self.name_hash = name_hash;
        self.modified = true;
        Ok(())
    }
}

pub struct ClassicPack {
    pub path: Option<PathBuf>,
    mmap: Option<Arc<Mmap>>,
    original_layout: Option<(usize, usize)>,
    initial_file_count: usize,
    // Length and CRC32 of the validated companion header and encrypted directory.
    reference_directory_digest: Option<(usize, u32)>,
    mutation_epoch: u64,
    pub guid: Vec<u8>,
    pub version: i32,
    pub xor_key: u32,
    tree_checksum_mask: u32,
    append_utility_trailer: bool,
    version_is_file_count: bool,
    pub tree_crc_ok: bool,
    pub open_timings: OpenTimings,
    pub files: Vec<PvfFile>,
    pub index: HashMap<String, usize>,
    pub encoding: TextEncoding,
    pub secondary_encoding: Option<TextEncoding>,
    pub comment_encoding: TextEncoding,
    pub encoding_auto: bool,
    pub strtable: StringTable,
    pub strview: StringView,
    pub list_table: ListFileTable,
    pub warnings: Vec<String>,
}

struct RawTreeEntry {
    name_hash: u32,
    name_start: usize,
    name_end: usize,
    data_len: usize,
    checksum: u32,
    abs_offset: u64,
}

/// Fenwick tree of occupied directory slots. Each deletion needs the current
/// rank of an original row; undo needs the inverse, even for a partial batch.
struct DirectorySlots(Vec<usize>);

impl DirectorySlots {
    fn full(len: usize) -> Self {
        Self((0..=len).map(usize::isolate_lowest_one).collect())
    }

    fn remove(&mut self, slot: usize) -> usize {
        let mut rank = 0;
        let mut i = slot;
        while i != 0 {
            rank += self.0[i];
            i &= i - 1;
        }
        i = slot + 1;
        while i < self.0.len() {
            self.0[i] -= 1;
            i += i.isolate_lowest_one();
        }
        rank
    }

    fn take_rank(&mut self, mut rank: usize) -> usize {
        let mut slot = 0;
        let mut bit = self.0.len().next_power_of_two() / 2;
        while bit != 0 {
            let next = slot + bit;
            if next < self.0.len() && self.0[next] <= rank {
                rank -= self.0[next];
                slot = next;
            }
            bit >>= 1;
        }
        self.remove(slot);
        slot
    }
}

impl ClassicPack {
    pub(in crate::core::archive) fn mapped_bytes(&self) -> Option<&[u8]> {
        self.mmap.as_deref().map(|map| &map[..])
    }

    pub(in crate::core::archive) fn mapped_file(&self) -> Option<Arc<Mmap>> {
        self.mmap.clone()
    }

    pub(in crate::core::archive) fn reference_directory_digest(&self) -> Option<(usize, u32)> {
        self.reference_directory_digest
    }

    #[cfg(feature = "gui")]
    pub(in crate::core::archive) fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch
    }

    fn bump_epoch(&mut self) {
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
    }

    pub(in crate::core::archive) fn is_unmodified_disk_archive(&self) -> bool {
        self.path.is_some()
            && self.mmap.is_some()
            && self
                .original_layout
                .is_some_and(|(count, _)| self.files.len() == count)
            && !self.strtable.updated
            && self.files.iter().all(|f| !f.modified)
    }

    pub(in crate::core::archive) fn is_clean_disk_snapshot_target(&self) -> bool {
        self.is_unmodified_disk_archive()
            || (self.reference_directory_digest.is_some()
                && self.path.is_some()
                && self.mmap.is_some()
                && self.files.len() == self.initial_file_count
                && !self.strtable.updated
                && self.files.iter().all(|f| !f.modified))
    }

    /// Opens a classic GUID-header PVF using lazy `Arc<Mmap>` decryption,
    /// parallel ASCII fast-path name decoding, and on-demand table loading.
    pub fn open(path: &Path, choice: EncodingChoice) -> Result<Self, String> {
        Self::open_impl(path, choice, true)
    }

    fn open_impl(path: &Path, choice: EncodingChoice, load_tables: bool) -> Result<Self, String> {
        let t_total = Instant::now();
        let file =
            File::open(path).map_err(|e| format!("无法打开 PVF 文件 {}: {e}", path.display()))?;
        // SAFETY: read-only memory map retained for lazy on-demand decryption and ciphertext reuse.
        let mmap =
            Arc::new(unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap 映射失败: {e}"))?);
        let bytes = &mmap[..];

        if bytes.len() < 24 {
            return Err("PVF 文件头长度不足".into());
        }

        let edited_by_pu = bytes.len() >= ENDING_CONTENT.len()
            && &bytes[bytes.len() - ENDING_CONTENT.len()..] == ENDING_CONTENT;

        let guid_len = i32::from_le_bytes(bytes[0..4].try_into().unwrap());
        if guid_len <= 0 || guid_len > 4096 {
            return Err(format!("无效的 GUID 长度: {guid_len}"));
        }
        let guid_len = guid_len as usize;
        let meta_start = 4 + guid_len;
        if bytes.len() < meta_start + 16 {
            return Err("PVF 头部元数据越界".into());
        }

        let guid = bytes[4..meta_start].to_vec();
        let version = i32::from_le_bytes(bytes[meta_start..meta_start + 4].try_into().unwrap());
        let tree_len =
            i32::from_le_bytes(bytes[meta_start + 4..meta_start + 8].try_into().unwrap());
        let tree_crc =
            u32::from_le_bytes(bytes[meta_start + 8..meta_start + 12].try_into().unwrap());
        let file_count =
            i32::from_le_bytes(bytes[meta_start + 12..meta_start + 16].try_into().unwrap());

        if tree_len < 0 || file_count < 0 {
            return Err(format!(
                "PVF 目录树元数据异常: tree_len={tree_len}, file_count={file_count}"
            ));
        }
        let tree_len = tree_len as usize;
        let file_count = file_count as usize;
        if file_count > tree_len / 20 {
            return Err("PVF 目录树长度不足以容纳声明的条目数".into());
        }
        let tree_start = meta_start + 16;
        let base_offset = tree_start + tree_len;
        if base_offset > bytes.len() {
            return Err("PVF 目录树超出文件末尾".into());
        }
        let header_ms = t_total.elapsed().as_secs_f64() * 1000.0;

        // 1. Probe XOR key candidates and scan tree byte ranges sequentially.
        let t_tree = Instant::now();
        struct SelectedTree {
            xor_key: u32,
            checksum_mask: u32,
            crc_ok: bool,
            hash_hits: usize,
            hash_sample: usize,
            tree_buf: Vec<u8>,
            raw_entries: Vec<RawTreeEntry>,
        }

        let tree_raw = &bytes[tree_start..base_offset];
        let mut selected: Option<SelectedTree> = None;
        let mut last_err = String::new();

        for (cand_key, checksum_mask) in [
            (CLASSIC_XOR_KEY, 0),
            (0, 0),
            (CLASSIC_XOR_KEY, 0x5555_5555),
            (0, 0x5555_5555),
        ] {
            let checksum = tree_crc ^ checksum_mask;
            let tree_buf = decrypt_classic_block_with_key(tree_raw, checksum, cand_key);
            let crc_ok = create_buff_key(&tree_buf, tree_len, file_count as u32) == checksum;
            if checksum_mask != 0 && !crc_ok {
                continue;
            }
            match scan_raw_tree(&tree_buf, file_count, base_offset) {
                Ok(raw_entries) => {
                    let sample_n = raw_entries.len().min(64);
                    let hits = raw_entries[..sample_n]
                        .iter()
                        .filter(|e| {
                            filename_hash(&tree_buf[e.name_start..e.name_end]) == e.name_hash
                        })
                        .count();
                    let pass_90 = sample_n == 0 || hits * 10 >= sample_n * 9;
                    let candidate = SelectedTree {
                        xor_key: cand_key,
                        checksum_mask,
                        crc_ok,
                        hash_hits: hits,
                        hash_sample: sample_n,
                        tree_buf,
                        raw_entries,
                    };
                    if crc_ok && pass_90 {
                        selected = Some(candidate);
                        break;
                    }
                    if selected
                        .as_ref()
                        .is_none_or(|best| (crc_ok, hits) > (best.crc_ok, best.hash_hits))
                    {
                        selected = Some(candidate);
                    }
                }
                Err(e) => {
                    last_err = e;
                }
            }
        }

        let SelectedTree {
            xor_key,
            checksum_mask: tree_checksum_mask,
            crc_ok: tree_crc_ok,
            hash_hits,
            hash_sample,
            tree_buf,
            raw_entries,
        } = selected.ok_or_else(|| format!("经典 PVF 目录树解析失败: {last_err}"))?;
        let tree_ms = t_tree.elapsed().as_secs_f64() * 1000.0;

        // 2. Parallel filename decoding (ASCII fast path avoids encoding_rs completely).
        let t_names = Instant::now();
        let mut files: Vec<PvfFile> = raw_entries
            .par_iter()
            .map(|r| {
                let nb = &tree_buf[r.name_start..r.name_end];
                let name = decode_filename_fast(nb);
                PvfFile {
                    name,
                    name_bytes: nb.to_vec(),
                    name_hash: r.name_hash,
                    data_len: r.data_len,
                    checksum: r.checksum,
                    offset: r.abs_offset,
                    override_data: None,
                    modified: false,
                }
            })
            .collect();
        // The file records own their names now. Don't overlap both directory
        // buffers with the path index and decoded tables on large archives.
        drop(raw_entries);
        drop(tree_buf);
        let names_ms = t_names.elapsed().as_secs_f64() * 1000.0;

        // 3. Pre-allocated HashMap index + `(diff)` disambiguation.
        let t_index = Instant::now();
        let mut index: HashMap<String, usize> = HashMap::with_capacity(files.len());
        for (i, f) in files.iter_mut().enumerate() {
            let key = normalize_archive_path(&f.name);
            if edited_by_pu {
                index.insert(key, i);
                continue;
            }
            // Normal case: one hash-table probe. Preserve the first occurrence
            // and disambiguate later collisions, including existing suffixes.
            let mut slot = index.entry(key);
            while let std::collections::hash_map::Entry::Occupied(existing) = slot {
                let unique = format!("{}(diff)", existing.key());
                f.name.clone_from(&unique);
                slot = index.entry(unique);
            }
            slot.or_insert(i);
        }
        let trailer_start = files
            .iter()
            .filter(|file| file.data_len != 0)
            .map(|file| (file.offset as usize).saturating_add(file.block_len()))
            .max()
            .unwrap_or(base_offset);
        let index_ms = t_index.elapsed().as_secs_f64() * 1000.0;

        let warnings = vec![format!(
            "经典 PVF 加密常量: {} (文件名哈希校验 {}/{})",
            if xor_key == CLASSIC_XOR_KEY {
                "0x81A79011"
            } else {
                "0"
            },
            hash_hits,
            hash_sample
        )];

        let initial_enc = match choice {
            EncodingChoice::Fixed(e) => e,
            EncodingChoice::Auto => TextEncoding::CN,
        };
        let mut pack = Self {
            path: Some(path.to_path_buf()),
            mmap: Some(mmap),
            original_layout: Some((file_count, trailer_start)),
            initial_file_count: file_count,
            reference_directory_digest: None,
            mutation_epoch: 0,
            guid,
            version,
            xor_key,
            tree_checksum_mask,
            append_utility_trailer: edited_by_pu,
            version_is_file_count: !edited_by_pu && version as usize == file_count,
            tree_crc_ok,
            open_timings: OpenTimings {
                header_ms,
                tree_ms,
                names_ms,
                index_ms,
                ..Default::default()
            },
            files,
            index,
            encoding: initial_enc,
            secondary_encoding: None,
            comment_encoding: initial_enc,
            encoding_auto: matches!(choice, EncodingChoice::Auto),
            strtable: StringTable::new(initial_enc),
            strview: StringView::new(),
            list_table: ListFileTable::new(),
            warnings,
        };

        if matches!(choice, EncodingChoice::Auto) {
            let started = Instant::now();
            let prof = pack.detect_auto_encoding_profile();
            pack.open_timings.encoding_ms = started.elapsed().as_secs_f64() * 1000.0;
            pack.encoding = prof.primary;
            pack.secondary_encoding = prof.secondary;
            pack.strtable = StringTable::new(prof.primary);
        }

        if load_tables {
            let (strings, links, lists) = pack.load_tables_timed();
            pack.open_timings.strings_ms = strings;
            pack.open_timings.links_ms = links;
            pack.open_timings.lists_ms = lists;
            if pack.strtable.is_empty() {
                let started = Instant::now();
                pack.comment_encoding = pack.detect_archive_comment_encoding();
                pack.open_timings.comments_ms = started.elapsed().as_secs_f64() * 1000.0;
            } else {
                pack.comment_encoding = pack.encoding;
            }
        }
        pack.open_timings.total_ms = t_total.elapsed().as_secs_f64() * 1000.0;
        Ok(pack)
    }

    /// Opens an opaque input using a complete single-layer companion with identical record bytes.
    /// The editor keeps the original mapped; save writes a standalone single-layer pack.
    pub(crate) fn open_with_reference(
        path: &Path,
        reference: &Path,
        choice: EncodingChoice,
    ) -> Result<Self, String> {
        let mut pack =
            Self::open(reference, choice).map_err(|e| format!("恢复对照包无法打开: {e}"))?;
        let reference_bytes = &pack.mmap.as_ref().expect("opened reference has a map")[..];
        if !pack.tree_crc_ok || reference_bytes.ends_with(ENDING_CONTENT) {
            return Err("恢复对照包须为目录校验通过的无尾标记单层 PVF".into());
        }
        let tree_start = pack.guid.len() + 20;
        let tree_size = u32::from_le_bytes(
            reference_bytes[tree_start - 12..tree_start - 8]
                .try_into()
                .unwrap(),
        ) as usize;
        let reference_base = tree_start + tree_size;
        let payload = &reference_bytes[reference_base..];
        if payload.is_empty()
            || pack.index.len() != pack.files.len()
            || pack.files.iter().any(|f| f.modified || f.name.is_empty())
        {
            return Err("恢复对照包缺少正文或包含歧义路径".into());
        }

        let mut ranges: Vec<_> = pack
            .files
            .iter()
            .filter(|f| f.data_len > 0)
            .map(|f| (f.offset as usize, f.block_len()))
            .collect();
        ranges.sort_unstable();
        let mut end = reference_base;
        for (start, len) in ranges {
            if start != end || len > reference_bytes.len() - end {
                return Err("恢复对照包正文中的记录有缺口、重叠或越界".into());
            }
            end += len;
        }
        if end != reference_bytes.len() {
            return Err("恢复对照包目录没有覆盖全部正文".into());
        }

        let file = File::open(path).map_err(|e| format!("无法打开恢复源包: {e}"))?;
        // SAFETY: read-only map retained for the lifetime of the archive.
        let mmap =
            Arc::new(unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap 映射失败: {e}"))?);
        let source_base = mmap
            .len()
            .checked_sub(payload.len())
            .filter(|&base| &mmap[base..] == payload)
            .ok_or("恢复对照包与源包的正文不一致")?;
        for entry in pack.files.iter_mut().filter(|f| f.data_len > 0) {
            entry.offset = (entry.offset - reference_base as u64) + source_base as u64;
        }
        // Only the directory comes from the companion. Retain its identity before
        // releasing that mapping; the matching payload is covered by the source map.
        pack.reference_directory_digest = Some((
            reference_base,
            crc32fast::hash(&reference_bytes[..reference_base]),
        ));
        pack.path = Some(path.to_path_buf());
        pack.mmap = Some(mmap);
        pack.original_layout = None;
        pack.initial_file_count = pack.files.len();
        pack.append_utility_trailer = false;
        let (_, _, bad) = pack.verify_all();
        if bad != 0 {
            return Err(format!("恢复目录中有 {bad} 条正文 CRC 校验失败"));
        }
        pack.warnings
            .push("已使用完整对照目录恢复原包。保存格式为单层 PVF，请另存。".into());
        Ok(pack)
    }

    fn detect_archive_comment_encoding(&self) -> TextEncoding {
        let mut buffers: Vec<Vec<u8>> = Vec::new();
        let mut scanned = 0usize;
        for (i, f) in self.files.iter().enumerate() {
            if f.data_len == 0 || f.data_len > 256 * 1024 {
                continue;
            }
            let lower = f.name.to_ascii_lowercase();
            if !is_comment_sample_ext(&lower) {
                continue;
            }
            scanned += 1;
            let data = self.file_data(i);
            if data.len() >= 2 && data[0] == 0xB0 && data[1] == 0xD0 {
                continue;
            }
            if data.windows(2).any(|w| w == b"//") && data.iter().any(|&b| b >= 0x80) {
                buffers.push(data.into_owned());
                if buffers.len() >= 300 {
                    break;
                }
            }
            if scanned >= 3000 {
                break;
            }
        }
        let refs: Vec<&[u8]> = buffers.iter().map(Vec::as_slice).collect();
        detect_comment_encoding(&refs, self.encoding)
    }

    fn detect_auto_encoding_profile(&self) -> ArchiveEncodingProfile {
        if let Some(st_raw) = self.file_data_by_path("stringtable.bin") {
            let samples = collect_stringtable_samples(&st_raw, 6_000);
            if !samples.is_empty() {
                return detect_encoding_profile(&samples);
            }
        }
        // Plain-text Classic PVF:
        // Prefer localized `.str` files matching the archive's region if present:
        // - `*.chn.str` / `*.twn.str` -> sample those directly (CN/TW localized builds)
        // - `*.usa.str` -> US builds (comments & base text are CP949 Korean; `@GBK936@` handled per-line)
        // - core Japanese tables (`equipment`/`skill`/`quest`/`stackable` `.jpn.str`, or `.jap.str`)
        //   -> JP builds (leftover `creature.jpn.str` / `dungeon.jpn.str` / `npc.jpn.str` alone
        //   also appear in KR and TW archives, so they must not force JP detection)
        // - `*.kor.str` -> KR builds and early TW builds whose translated strings live in `.kor.str`
        let mut has_chn = false;
        let mut has_twn = false;
        let mut has_usa = false;
        let mut has_core_jpn = false;
        let mut has_kor = false;
        for f in &self.files {
            if f.name.ends_with(".str") || f.name.ends_with(".STR") {
                let lower = f.name.to_ascii_lowercase();
                if lower.ends_with(".chn.str") {
                    has_chn = true;
                } else if lower.ends_with(".twn.str") {
                    has_twn = true;
                } else if lower.ends_with(".usa.str") {
                    has_usa = true;
                } else if lower.ends_with(".jap.str")
                    || (lower.ends_with(".jpn.str")
                        && matches!(
                            lower.rsplit('/').next().unwrap_or(lower.as_str()),
                            "equipment.jpn.str"
                                | "skill.jpn.str"
                                | "quest.jpn.str"
                                | "stackable.jpn.str"
                        ))
                {
                    has_core_jpn = true;
                } else if lower.ends_with(".kor.str") {
                    has_kor = true;
                }
            }
        }

        let target_str_suffix: Option<&str> = if has_chn {
            Some(".chn.str")
        } else if has_twn {
            Some(".twn.str")
        } else if has_usa {
            Some(".kor.str")
        } else if has_core_jpn {
            Some(".jpn.str")
        } else if has_kor {
            Some(".kor.str")
        } else {
            None
        };

        let mut buffers: Vec<Vec<u8>> = Vec::new();
        if let Some(suffix) = target_str_suffix {
            // Prioritize large core string tables (`equipment`, `skill`, `quest`, `stackable`)
            // so early TW builds with Korean comments in `aicharacter.kor.str` still classify cleanly.
            let mut str_indices: Vec<usize> = self
                .files
                .iter()
                .enumerate()
                .filter(|(_, f)| {
                    if f.data_len == 0 {
                        return false;
                    }
                    let lower = f.name.to_ascii_lowercase();
                    lower.ends_with(suffix) || (suffix == ".jpn.str" && lower.ends_with(".jap.str"))
                })
                .map(|(i, _)| i)
                .collect();
            str_indices.sort_by_key(|&i| {
                let lower = self.files[i].name.to_ascii_lowercase();
                let base = lower.rsplit('/').next().unwrap_or(lower.as_str());
                let core = matches!(
                    base.split('.').next(),
                    Some("equipment" | "skill" | "quest" | "stackable")
                );
                (!core, std::cmp::Reverse(self.files[i].data_len))
            });
            for i in str_indices {
                let data = self.file_data(i);
                if data.iter().any(|&b| b >= 0x80) {
                    buffers.push(data.into_owned());
                    if buffers.len() >= 16 {
                        break;
                    }
                }
            }
        }

        if buffers.is_empty() {
            let mut scanned_non_empty = 0usize;
            for (i, f) in self.files.iter().enumerate() {
                if f.data_len == 0 || f.data_len > 256 * 1024 {
                    continue;
                }
                let lower = f.name.to_ascii_lowercase();
                if lower.contains(".jpn.") || !is_sample_text_ext(&lower) {
                    continue;
                }
                let data = self.file_data(i);
                if data.len() >= 2 && data[0] == 0xB0 && data[1] == 0xD0 {
                    continue;
                }
                scanned_non_empty += 1;
                if data.iter().any(|&b| b >= 0x80) {
                    buffers.push(data.into_owned());
                }
                if buffers.len() >= 200 || scanned_non_empty >= 2000 {
                    break;
                }
            }
        }

        let mut line_samples: Vec<&[u8]> = Vec::new();
        for buf in &buffers {
            collect_text_line_samples(buf, &mut line_samples, 20_000);
            if line_samples.len() >= 20_000 {
                break;
            }
        }
        detect_encoding_profile(&line_samples)
    }

    /// Returns exact `data_len` decrypted bytes for entry `idx`.
    /// Borrows `override_data` if present, otherwise decrypts on demand from `mmap`.
    pub fn file_data(&self, idx: usize) -> Cow<'_, [u8]> {
        let Some(f) = self.files.get(idx) else {
            return Cow::Borrowed(&[]);
        };
        if f.data_len == 0 {
            return Cow::Borrowed(&[]);
        }
        if let Some(ref ov) = f.override_data {
            return Cow::Borrowed(&ov[..f.data_len.min(ov.len())]);
        }
        let Some(ref mmap) = self.mmap else {
            return Cow::Borrowed(&[]);
        };
        let blen = f.block_len();
        let start = f.offset as usize;
        let end = start.saturating_add(blen);
        if end > mmap.len() {
            return Cow::Borrowed(&[]);
        }
        let mut buf = mmap[start..end].to_vec();
        decrypt_classic_with_key(&mut buf, f.checksum, self.xor_key);
        buf.truncate(f.data_len);
        Cow::Owned(buf)
    }

    /// Zero-allocation hot-loop file reader using caller-provided `scratch` buffer.
    pub fn with_file_data<R>(
        &self,
        idx: usize,
        scratch: &mut Vec<u8>,
        f_cb: impl FnOnce(&[u8]) -> R,
    ) -> R {
        let Some(f) = self.files.get(idx) else {
            return f_cb(&[]);
        };
        if f.data_len == 0 {
            return f_cb(&[]);
        }
        if let Some(ref ov) = f.override_data {
            return f_cb(&ov[..f.data_len.min(ov.len())]);
        }
        let Some(ref mmap) = self.mmap else {
            return f_cb(&[]);
        };
        let blen = f.block_len();
        let start = f.offset as usize;
        let end = start.saturating_add(blen);
        if end > mmap.len() {
            return f_cb(&[]);
        }
        scratch.clear();
        scratch.extend_from_slice(&mmap[start..end]);
        decrypt_classic_with_key(scratch, f.checksum, self.xor_key);
        f_cb(&scratch[..f.data_len])
    }

    pub fn file_data_by_path(&self, path: &str) -> Option<Cow<'_, [u8]>> {
        let idx = self.get_file_index(path)?;
        Some(self.file_data(idx))
    }

    /// Fast O(1) script magic (`0xB0 0xD0`) check: decrypts only the first 4 bytes when lazy.
    #[inline]
    pub fn is_file_script(&self, idx: usize) -> bool {
        let Some(f) = self.files.get(idx) else {
            return false;
        };
        if f.data_len < 2 {
            return false;
        }
        if let Some(ref ov) = f.override_data {
            return ov.len() >= 2 && ov[0] == 0xB0 && ov[1] == 0xD0;
        }
        let Some(ref mmap) = self.mmap else {
            return false;
        };
        let start = f.offset as usize;
        if start + 4 > mmap.len() {
            return false;
        }
        let w = u32::from_le_bytes(mmap[start..start + 4].try_into().unwrap());
        let dec = (w ^ self.xor_key ^ f.checksum).rotate_right(6);
        (dec & 0xFFFF) == 0xD0B0
    }

    /// Bounded prefilter for text harvesting. Binary ANI and other non-B0D0 entries
    /// can share script extensions; inspect at most 64 decrypted bytes before a full read.
    pub fn has_plain_text_prefix(&self, idx: usize) -> bool {
        let Some(f) = self.files.get(idx) else {
            return false;
        };
        let len = f.data_len.min(64);
        if len == 0 {
            return false;
        }
        let is_text = |bytes: &[u8]| {
            !bytes
                .iter()
                .any(|b| *b < 0x20 && !matches!(*b, b'\t' | b'\r' | b'\n' | 0x0C))
        };
        if let Some(raw) = &f.override_data {
            return raw.len() >= len && is_text(&raw[..len]);
        }
        let Some(mmap) = &self.mmap else {
            return false;
        };
        let start = f.offset as usize;
        let block_len = len.next_multiple_of(4);
        let Some(raw) = mmap.get(start..start.saturating_add(block_len)) else {
            return false;
        };
        let mut prefix = [0u8; 64];
        prefix[..block_len].copy_from_slice(raw);
        decrypt_classic_with_key(&mut prefix[..block_len], f.checksum, self.xor_key);
        is_text(&prefix[..len])
    }

    pub fn write_file(&mut self, idx: usize, bytes: &[u8]) {
        if let Some(f) = self.files.get_mut(idx) {
            f.write_file_data(bytes);
            self.refresh_written_file(idx, bytes);
            self.bump_epoch();
        }
    }

    pub(crate) fn restore_payload(
        &mut self,
        path: &str,
        bytes: &[u8],
        state: PayloadState,
    ) -> Result<(), String> {
        let idx = self
            .get_file_index(path)
            .ok_or_else(|| format!("条目不存在: {path}"))?;
        let file = &mut self.files[idx];
        file.data_len = bytes.len();
        file.checksum = state.checksum;
        file.modified = state.modified;
        file.override_data = state.padding.map(|padding| {
            let mut block = Vec::with_capacity(file.block_len());
            block.extend_from_slice(bytes);
            block.extend_from_slice(&padding[..file.block_len() - bytes.len()]);
            block
        });
        self.refresh_written_file(idx, bytes);
        self.bump_epoch();
        Ok(())
    }

    fn refresh_written_file(&mut self, idx: usize, bytes: &[u8]) {
        let path = archive_lookup_key(&self.files[idx].name);
        if super::stringview::STRING_LINK_LST_CANDIDATES.contains(&path.as_ref()) {
            self.load_string_view();
        } else if path.ends_with(".str") || self.strview.is_mapped_path(&path) {
            self.strview
                .reload_str_file(&path, bytes, self.text_codec());
        }
    }

    pub fn write_file_by_path(&mut self, path: &str, bytes: &[u8]) -> bool {
        let Some(idx) = self.get_file_index(path) else {
            return false;
        };
        self.write_file(idx, bytes);
        let norm_key = self.files[idx].normalized_key();
        if super::tables::is_lst_file_path(&norm_key) {
            self.reload_lst_paths([norm_key.as_str()]);
        }
        true
    }

    /// Incrementally updates `list_table` for only the specified `.lst` paths.
    pub(crate) fn reload_lst_paths<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) {
        let mut table = std::mem::take(&mut self.list_table);
        let mut seen = rustc_hash::FxHashSet::default();
        for path in paths {
            let norm = normalize_archive_path(path);
            if super::tables::is_lst_file_path(&norm) && seen.insert(norm.clone()) {
                table.reload_lst_file(self, &norm);
            }
        }
        self.list_table = table;
    }

    /// Returns a cloned list of all entry paths currently stored in the archive.
    pub fn paths(&self) -> Vec<String> {
        self.files.iter().map(|f| f.name.clone()).collect()
    }

    /// Updates an existing entry or inserts a brand-new `PvfFile` at `path`.
    /// Returns `true` only for an insertion. Invalid new names leave the pack unchanged.
    pub fn upsert_file_by_path(&mut self, path: &str, bytes: &[u8]) -> bool {
        self.try_upsert_file_by_path(path, bytes).unwrap_or(false)
    }

    /// Existing paths are looked up, not re-encoded: some have noncanonical raw names.
    pub fn try_upsert_file_by_path(&mut self, path: &str, bytes: &[u8]) -> Result<bool, String> {
        // A real directory key may itself contain boundary whitespace or a
        // slash. History replay must not redirect it to a different row.
        if self.write_file_by_path(path, bytes) {
            return Ok(false);
        }
        let norm = normalize_rel_path(path);
        if norm.trim() != norm {
            return Err(format!("封包路径规范化后首尾仍有空白: {path:?}"));
        }
        if norm != path && self.write_file_by_path(&norm, bytes) {
            return Ok(false);
        }
        let name_bytes = encode_filename_lossless(&norm)?;
        let mut f = PvfFile::empty_with_name(norm.clone(), name_bytes);
        f.write_file_data(bytes);
        let idx = self.files.len();
        self.files.push(f);
        let reload_strings = self.affects_script_names(&norm);
        self.index.insert(norm, idx);
        if reload_strings {
            self.load_string_view();
        }
        self.bump_epoch();
        Ok(true)
    }

    /// Removes `path` from the archive, returning its previous decrypted bytes if it existed.
    pub fn remove_file_by_path(&mut self, path: &str) -> Option<Vec<u8>> {
        let idx = self.get_file_index(path)?;
        let old = self.file_data(idx).into_owned();
        self.take_files([path]);
        Some(old)
    }

    /// Remove entries in request order, compacting the directory and
    /// refreshing its lookup and linked strings just once for the whole batch.
    pub(crate) fn take_files<'a>(
        &mut self,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Vec<RemovedFile> {
        let mut rows: Vec<_> = paths
            .into_iter()
            .filter_map(|p| self.get_file_index(p))
            .collect();
        if rows.is_empty() {
            return Vec::new();
        }
        if let &[index] = rows.as_slice() {
            let file = self.files.remove(index);
            self.refresh_directory(self.affects_script_names(&file.name));
            self.bump_epoch();
            return vec![RemovedFile { index, file }];
        }
        // A redo spanning multiple transactions can remove the same key more
        // than once. Resolve all such requests in one backwards directory pass.
        let mut sorted = rows.clone();
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
            let mut pending = HashMap::<_, Vec<usize>>::new();
            for (step, &row) in rows.iter().enumerate().rev() {
                pending
                    .entry(archive_lookup_key(&self.files[row].name))
                    .or_default()
                    .push(step);
            }
            rows.fill(usize::MAX);
            for (i, file) in self.files.iter().enumerate().rev() {
                if let Some(step) = pending
                    .get_mut(&archive_lookup_key(&file.name))
                    .and_then(Vec::pop)
                {
                    rows[step] = i;
                }
            }
            rows.retain(|&row| row != usize::MAX);
            sorted.clone_from(&rows);
            sorted.sort_unstable();
        }
        let mut slots = DirectorySlots::full(self.files.len());
        let mut next = sorted.iter().copied().peekable();
        let mut row = 0;
        let extracted = self.files.extract_if(.., |_| {
            let take = next.next_if_eq(&row).is_some();
            row += 1;
            take
        });
        let mut records: HashMap<_, _> = sorted.iter().copied().zip(extracted).collect();
        let reload = records
            .values()
            .any(|file| self.affects_script_names(&file.name));
        self.refresh_directory(reload);
        self.bump_epoch();
        rows.into_iter()
            .map(|original| RemovedFile {
                index: slots.remove(original),
                file: records.remove(&original).expect("indexed directory row"),
            })
            .collect()
    }

    /// Undo in reverse history order. Reuse the exact row, including any
    /// mapped offset or modified aligned block, not a re-encoded path/payload.
    pub(crate) fn restore_files<'a>(&mut self, records: impl IntoIterator<Item = &'a RemovedFile>) {
        let records: Vec<_> = records.into_iter().collect();
        if records.is_empty() {
            return;
        }
        self.bump_epoch();
        let reload = records
            .iter()
            .any(|r| self.affects_script_names(&r.file.name));
        if let &[record] = records.as_slice() {
            self.files.insert(record.index, record.file.clone());
        } else {
            // Replay the original removals on slots only. Fill the resulting
            // holes backwards, moving each surviving PvfFile at most once.
            let mut src = self.files.len();
            let mut end = src + records.len();
            let mut slots = DirectorySlots::full(end);
            let mut insertions: Vec<_> = records
                .into_iter()
                .rev()
                .map(|r| (slots.take_rank(r.index), &r.file))
                .collect();
            insertions.sort_unstable_by_key(|&(slot, _)| slot);
            self.files
                .resize_with(end, || PvfFile::empty_with_name(String::new(), Vec::new()));
            for (slot, file) in insertions.into_iter().rev() {
                for dst in (slot + 1..end).rev() {
                    src -= 1;
                    self.files.swap(src, dst);
                }
                self.files[slot] = file.clone();
                end = slot;
            }
        }
        self.refresh_directory(reload);
    }

    fn refresh_directory(&mut self, reload_strings: bool) {
        self.index.clear();
        for (i, f) in self.files.iter().enumerate() {
            self.index.insert(f.normalized_key(), i);
        }
        if reload_strings {
            self.load_string_view();
        }
    }

    /// Verifies tree CRC + every file's `crc32_seeded(aligned_plain, name_hash) == checksum`
    /// using parallel thread-local scratch buffers (preserving original padding bytes).
    pub fn verify_all(&self) -> (bool, usize, usize) {
        let mmap_ref = self.mmap.as_deref();
        let xor_key = self.xor_key;
        let (ok, bad) = self
            .files
            .par_iter()
            .map_init(Vec::<u8>::new, |scratch, f| {
                if f.data_len == 0 {
                    return (1usize, 0usize);
                }
                let blen = f.block_len();
                if let Some(ref ov) = f.override_data {
                    if ov.len() >= blen && crc32_seeded(&ov[..blen], f.name_hash) == f.checksum {
                        return (1, 0);
                    }
                    return (0, 1);
                }
                let Some(mmap) = mmap_ref else {
                    return (0, 1);
                };
                let start = f.offset as usize;
                let end = start.saturating_add(blen);
                if end > mmap.len() {
                    return (0, 1);
                }
                scratch.clear();
                scratch.extend_from_slice(&mmap[start..end]);
                decrypt_classic_with_key(scratch, f.checksum, xor_key);
                if crc32_seeded(&scratch[..blen], f.name_hash) == f.checksum {
                    (1, 0)
                } else {
                    (0, 1)
                }
            })
            .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        (self.tree_crc_ok, ok, bad)
    }

    pub fn load_tables(&mut self) {
        self.load_tables_timed();
    }

    fn load_tables_timed(&mut self) -> (f64, f64, f64) {
        let start = Instant::now();
        if let Some(st_idx) = self.get_file_index("stringtable.bin") {
            let st_bytes = self.file_data(st_idx).into_owned();
            if let Err(e) = self
                .strtable
                .load(&st_bytes, self.encoding, self.encoding_auto)
            {
                self.warnings
                    .push(format!("载入 stringtable.bin 失败: {e}"));
            }
        }
        let strings = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        self.load_string_view();
        let links = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        let mut lt = ListFileTable::new();
        lt.load(self);
        self.list_table = lt;
        (strings, links, start.elapsed().as_secs_f64() * 1000.0)
    }

    fn load_string_view(&mut self) {
        let codec = self.text_codec();
        self.strview = StringView::new();
        if let Some(lst_idx) = super::stringview::STRING_LINK_LST_CANDIDATES
            .iter()
            .find_map(|cand| self.get_file_index(cand))
        {
            let lst_data = self.file_data(lst_idx).into_owned();
            let lst_len = lst_data.len();
            let mut sv = StringView::new();
            sv.load(&lst_data, lst_len, &self.strtable, codec, true, |name| {
                self.file_data_by_path(name)
            });
            self.strview = sv;
        }
        // Auto-index canonical `.str` groups (0..=26) when `n_string.lst` is missing
        // (plain-text PVFs like JPS2, 70S2A3, 60US, US V23, KR S2A5) or incomplete.
        let all_str_paths: Vec<String> = self
            .files
            .iter()
            .filter(|f| {
                f.name
                    .as_bytes()
                    .last_chunk::<4>()
                    .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".str"))
            })
            .map(PvfFile::normalized_key)
            .collect();
        if !all_str_paths.is_empty() {
            let mut sv = std::mem::take(&mut self.strview);
            sv.auto_index_from_paths(&all_str_paths, codec, true, |p| {
                self.file_data_by_path(p).map(Cow::into_owned)
            });
            self.strview = sv;
        }
    }

    pub fn set_encoding(&mut self, enc: TextEncoding) {
        let was_auto = self.encoding_auto;
        self.encoding_auto = false;
        self.secondary_encoding = None;
        if !was_auto && self.encoding == enc {
            return;
        }
        if self.strtable.updated {
            let st_bytes = self.strtable.create_string_table();
            self.write_file_by_path("stringtable.bin", &st_bytes);
            self.strtable.updated = false;
        }
        self.encoding = enc;
        self.load_tables();
        self.bump_epoch();
    }

    pub const fn text_codec(&self) -> crate::core::text::mixed::TextCodec {
        crate::core::text::mixed::TextCodec {
            base: self.encoding,
            comment: self.comment_encoding,
        }
    }

    pub(crate) fn affects_script_names(&self, path: &str) -> bool {
        let key = archive_lookup_key(path);
        super::stringview::is_string_link_table(&key) || self.strview.is_mapped_path(&key)
    }

    pub fn get_file_index(&self, path: &str) -> Option<usize> {
        self.index.get(archive_lookup_key(path).as_ref()).copied()
    }

    pub fn get_file(&self, path: &str) -> Option<&PvfFile> {
        let idx = self.get_file_index(path)?;
        self.files.get(idx)
    }

    pub fn get_file_mut(&mut self, path: &str) -> Option<&mut PvfFile> {
        let idx = self.get_file_index(path)?;
        self.files.get_mut(idx)
    }

    /// Extracts `[name]` from either a classic `B0 D0` binary script OR a plain-text PVF script.
    pub fn get_name_from_bytes(&self, data: &[u8]) -> Option<String> {
        self.get_name_from_script("", data)
    }

    pub(crate) fn get_name_from_script(&self, path: &str, data: &[u8]) -> Option<String> {
        if is_classic_script_magic(data) {
            return extract_classic_binary_name_at(path, data, &self.strtable, &self.strview);
        }
        extract_plain_text_script_name_at(path, data, self.text_codec(), |id, key| {
            self.strview.lookup_str_opt(id, key)
        })
    }

    pub fn get_name_by_idx(&self, idx: usize) -> Option<String> {
        let f = self.files.get(idx)?;
        if f.data_len == 0 {
            return None;
        }
        let lower = f.normalized_key();
        if !crate::core::catalog::dict::is_named_script_ext(&lower) && !self.is_file_script(idx) {
            return None;
        }
        let data = self.file_data(idx);
        self.get_name_from_script(&lower, &data)
    }

    fn stored_block(&self, entry: &PvfFile) -> Option<&[u8]> {
        let start = usize::try_from(entry.offset).ok()?;
        self.mmap
            .as_deref()?
            .get(start..start.checked_add(entry.block_len())?)
    }

    /// Repacks the archive to `out_path`, reusing unmodified ciphertext slices directly from `mmap`.
    pub fn save(&mut self, out_path: &Path, progress: &AtomicU32) -> Result<(), String> {
        self.save_diagnosed(out_path, progress)
            .map_err(|e| e.message)
    }

    pub(crate) fn save_diagnosed(
        &mut self,
        out_path: &Path,
        progress: &AtomicU32,
    ) -> Result<(), crate::core::archive::ArchiveSaveError> {
        if let Some((index, file)) =
            self.save_impl(out_path, progress, super::super::Publish::Replace, &[])?
        {
            self.files[index] = file;
            self.strtable.updated = false;
        }
        Ok(())
    }

    /// Reopens and verifies the staged archive, then publishes it to an unused path.
    pub fn save_verified_new(
        &mut self,
        out_path: &Path,
        deleted_paths: &[String],
    ) -> Result<usize, String> {
        self.save_impl(
            out_path,
            &AtomicU32::new(0),
            super::super::Publish::New,
            deleted_paths,
        )
        .map_err(|err| err.message)?;
        Ok(self.files.len())
    }

    pub(in crate::core::archive) fn save_impl(
        &self,
        out_path: &Path,
        progress: &AtomicU32,
        publish: super::super::Publish,
        deleted_paths: &[String],
    ) -> Result<Option<(usize, PvfFile)>, crate::core::archive::ArchiveSaveError> {
        // Guard against overwriting the currently memory-mapped source file.
        if let Some(ref src_path) = self.path
            && paths_equal(src_path, out_path)
        {
            return Err(crate::core::archive::ArchiveSaveError::new(
                "source_equals_destination",
                "不能覆盖当前打开的源文件，请另存为",
            ));
        }

        progress.store(1, Ordering::Relaxed);
        let pending_table = if self.strtable.updated {
            let index = self
                .get_file_index("stringtable.bin")
                .ok_or("封包缺少 stringtable.bin")?;
            let mut file = self.files[index].clone();
            file.write_file_data(&self.strtable.create_string_table());
            Some((index, file))
        } else {
            None
        };
        let file_at = |index| {
            pending_table
                .as_ref()
                .filter(|(i, _)| *i == index)
                .map_or(&self.files[index], |(_, file)| file)
        };

        // A no-op copy retains the original directory order. Repacked entries
        // are stably sorted by hash, so compare the corresponding rows, not
        // just the last entry for a possibly duplicated lookup key.
        let verify = |output: &Path, order: Option<&[usize]>| -> Result<(), String> {
            let pack = Self::open_impl(output, EncodingChoice::Fixed(self.encoding), false)?;
            let (tree_ok, count, bad) = pack.verify_all();
            if !tree_ok
                || bad != 0
                || count != self.files.len()
                || (count != 0
                    && (pack.xor_key != self.xor_key
                        || pack.tree_checksum_mask != self.tree_checksum_mask))
            {
                return Err(format!(
                    "经典 PVF 目录、加密方言或正文 CRC 不一致（{bad} 条失败）"
                ));
            }
            // Compare the complete visible lookup, including shadowed keys.
            // A stale source index must not skip validation of the affected row.
            let original_row = |written: usize| order.map_or(written, |indices| indices[written]);
            if pack.index.len() != self.index.len() {
                return Err("经典 PVF 逻辑路径数量回读不一致".into());
            }
            for (key, &written) in &pack.index {
                if self.index.get(key).copied() != Some(original_row(written)) {
                    return Err(format!("经典 PVF 逻辑路径索引回读不一致: {key}"));
                }
            }
            for (written, actual) in pack.files.iter().enumerate() {
                let entry = file_at(original_row(written));
                if actual.name_bytes != entry.name_bytes
                    || actual.name_hash != entry.name_hash
                    || actual.data_len != entry.data_len
                    || actual.checksum != entry.checksum
                    || (actual.name != entry.name
                        && archive_lookup_key(&actual.name) != archive_lookup_key(&entry.name))
                {
                    return Err(format!("经典 PVF 目录或逻辑路径回读不一致: {}", entry.name));
                }
                let same = if let Some(raw) = &entry.override_data {
                    raw.get(..entry.data_len) == Some(pack.file_data(written).as_ref())
                } else {
                    // Same XOR key, checksum and length: comparing ciphertext
                    // also covers the original non-zero alignment padding.
                    self.stored_block(entry)
                        .is_some_and(|bytes| Some(bytes) == pack.stored_block(actual))
                };
                if !same {
                    return Err(format!("经典 PVF 条目回读不一致: {}", entry.name));
                }
            }
            if let Some(path) = deleted_paths
                .iter()
                .find(|path| pack.get_file_index(path).is_some())
            {
                return Err(format!("已删除的条目仍出现在输出封包中: {path}"));
            }
            Ok(())
        };
        if let (Some((count, _)), Some(mmap)) = (self.original_layout, &self.mmap)
            && self.files.len() == count
            && pending_table.is_none()
            && self.files.iter().all(|file| !file.modified)
        {
            super::super::write_verified_archive_copy(
                self.path.as_deref(),
                out_path,
                publish,
                |file| file.write_all(mmap),
                |output| verify(output, None),
            )?;
            progress.store(100, Ordering::Relaxed);
            return Ok(None);
        }

        // Stable sort indices by `name_hash`
        let mut order: Vec<usize> = (0..self.files.len()).collect();
        order.sort_by_key(|&i| self.files[i].name_hash);

        let file_count = order.len();
        let raw_tree_size: usize = order
            .iter()
            .map(|&i| self.files[i].name_bytes.len() + 20)
            .sum();
        let tree_len = raw_tree_size.next_multiple_of(4);
        let stored_tree_len = i32::try_from(tree_len).map_err(|_| "PVF 目录树超过大小上限")?;
        let stored_file_count = i32::try_from(file_count).map_err(|_| "PVF 条目数超过上限")?;

        let mut tree_buf = vec![0u8; tree_len];
        let mut cursor = 0usize;
        let mut data_offset = 0usize;

        for (step, &idx) in order.iter().enumerate() {
            let f = file_at(idx);
            let nlen = f.name_bytes.len();
            let blen = f.block_len();
            let stored_len = i32::try_from(f.data_len).map_err(|_| "PVF 条目超过大小上限")?;
            let stored_offset = i32::try_from(data_offset).map_err(|_| "PVF 载荷偏移超过上限")?;
            tree_buf[cursor..cursor + 4].copy_from_slice(&f.name_hash.to_le_bytes());
            tree_buf[cursor + 4..cursor + 8].copy_from_slice(&(nlen as u32).to_le_bytes());
            tree_buf[cursor + 8..cursor + 8 + nlen].copy_from_slice(&f.name_bytes);
            let tail = cursor + 8 + nlen;
            tree_buf[tail..tail + 4].copy_from_slice(&stored_len.to_le_bytes());
            tree_buf[tail + 4..tail + 8].copy_from_slice(&f.checksum.to_le_bytes());
            tree_buf[tail + 8..tail + 12].copy_from_slice(&stored_offset.to_le_bytes());
            cursor = tail + 12;
            data_offset += blen;

            if step % 4096 == 0 && file_count > 0 {
                progress.store(((step * 30) / file_count) as u32, Ordering::Relaxed);
            }
        }

        let xor_key = self.xor_key;
        let tree_crc = create_buff_key(&tree_buf, tree_len, file_count as u32);
        encrypt_classic_with_key(&mut tree_buf, tree_crc, xor_key);
        progress.store(35, Ordering::Relaxed);

        // Encrypt ONLY entries that have `override_data` in parallel.
        let encrypted_overrides: HashMap<usize, Vec<u8>> = order
            .par_iter()
            .filter_map(|&idx| {
                let f = file_at(idx);
                let ov = f.override_data.as_ref()?;
                let blen = f.block_len();
                if blen == 0 {
                    return None;
                }
                let mut buf = vec![0u8; blen];
                let copy_len = ov.len().min(blen);
                buf[..copy_len].copy_from_slice(&ov[..copy_len]);
                encrypt_classic_with_key(&mut buf, f.checksum, xor_key);
                Some((idx, buf))
            })
            .collect();
        progress.store(50, Ordering::Relaxed);

        super::super::write_verified_archive_copy(
            self.path.as_deref(),
            out_path,
            publish,
            |file| {
                let mut w = BufWriter::with_capacity(8 * 1024 * 1024, file);
                w.write_all(&(self.guid.len() as u32).to_le_bytes())?;
                w.write_all(&self.guid)?;
                let version = if self.version_is_file_count {
                    stored_file_count
                } else {
                    self.version
                };
                w.write_all(&version.to_le_bytes())?;
                w.write_all(&stored_tree_len.to_le_bytes())?;
                w.write_all(&(tree_crc ^ self.tree_checksum_mask).to_le_bytes())?;
                w.write_all(&stored_file_count.to_le_bytes())?;
                w.write_all(&tree_buf)?;

                for (i, &idx) in order.iter().enumerate() {
                    let f = file_at(idx);
                    let blen = f.block_len();
                    if blen > 0 {
                        let block = encrypted_overrides
                            .get(&idx)
                            .map(Vec::as_slice)
                            .or_else(|| self.stored_block(f))
                            .ok_or_else(|| {
                                std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    format!("条目载荷越界: {}", f.path_name()),
                                )
                            })?;
                        w.write_all(block)?;
                    }
                    if i % 4096 == 0 {
                        progress.store(50 + ((i * 49) / file_count) as u32, Ordering::Relaxed);
                    }
                }

                if let Some((_, start)) = self.original_layout {
                    if let Some(trailer) = self.mmap.as_deref().and_then(|mmap| mmap.get(start..)) {
                        w.write_all(trailer)?;
                    }
                } else if self.append_utility_trailer {
                    w.write_all(ENDING_CONTENT)?;
                }
                w.flush()
            },
            |output| verify(output, Some(&order)),
        )?;
        progress.store(100, Ordering::Relaxed);
        // Keep the live editing baseline for a verified workspace copy.
        Ok(pending_table.filter(|_| publish == super::super::Publish::Replace))
    }

    /// Builds an in-memory `ClassicPack` from `(path, raw_bytes)` entries and loads its tables.
    pub fn from_memory_files(
        guid: Vec<u8>,
        version: i32,
        xor_key: u32,
        encoding: TextEncoding,
        entries: &[(&str, &[u8])],
    ) -> Self {
        let mut files = Vec::with_capacity(entries.len());
        let mut index = HashMap::with_capacity(entries.len());
        for (i, &(name, data)) in entries.iter().enumerate() {
            let mut f = PvfFile::new_empty(name);
            f.write_file_data(data);
            f.modified = false;
            index.insert(f.normalized_key(), i);
            files.push(f);
        }

        let mut pack = Self {
            path: None,
            mmap: None,
            original_layout: None,
            initial_file_count: files.len(),
            reference_directory_digest: None,
            mutation_epoch: 0,
            guid,
            version,
            xor_key,
            tree_checksum_mask: 0,
            append_utility_trailer: true,
            version_is_file_count: false,
            tree_crc_ok: true,
            open_timings: OpenTimings::default(),
            files,
            index,
            encoding,
            secondary_encoding: None,
            comment_encoding: encoding,
            encoding_auto: false,
            strtable: StringTable::new(encoding),
            strview: StringView::new(),
            list_table: ListFileTable::new(),
            warnings: Vec::new(),
        };
        pack.load_tables();
        pack
    }
}

fn scan_raw_tree(
    tree_buf: &[u8],
    file_count: usize,
    base_offset: usize,
) -> Result<Vec<RawTreeEntry>, String> {
    let mut out = Vec::with_capacity(file_count);
    let mut pos = 0usize;
    for i in 0..file_count {
        if pos + 8 > tree_buf.len() {
            return Err(format!("目录树第 {i} 条记录越界"));
        }
        let name_hash = u32::from_le_bytes(tree_buf[pos..pos + 4].try_into().unwrap());
        let name_len = i32::from_le_bytes(tree_buf[pos + 4..pos + 8].try_into().unwrap());
        pos += 8;
        if name_len < 0 || pos + (name_len as usize) + 12 > tree_buf.len() {
            return Err(format!("目录树第 {i} 条文件名长度异常: {name_len}"));
        }
        let name_start = pos;
        let name_end = pos + name_len as usize;
        pos = name_end;

        let data_len = i32::from_le_bytes(tree_buf[pos..pos + 4].try_into().unwrap());
        let checksum = u32::from_le_bytes(tree_buf[pos + 4..pos + 8].try_into().unwrap());
        let rel_offset = i32::from_le_bytes(tree_buf[pos + 8..pos + 12].try_into().unwrap());
        pos += 12;

        if data_len < 0 || rel_offset < 0 {
            return Err(format!(
                "目录树第 {i} 条数据字段异常: data_len={data_len}, offset={rel_offset}"
            ));
        }
        let abs_offset = if data_len > 0 {
            (base_offset as u64).saturating_add(rel_offset as u64)
        } else {
            0
        };
        out.push(RawTreeEntry {
            name_hash,
            name_start,
            name_end,
            data_len: data_len as usize,
            checksum,
            abs_offset,
        });
    }
    Ok(out)
}

#[inline]
fn decode_filename_fast(bytes: &[u8]) -> String {
    let trimmed = match bytes.iter().rposition(|&b| b != 0) {
        Some(last) => &bytes[..=last],
        None => return String::new(),
    };
    if trimmed.is_ascii() {
        // SAFETY: verified ASCII bytes are valid UTF-8.
        return unsafe { std::str::from_utf8_unchecked(trimmed) }.to_owned();
    }
    decode_filename(trimmed)
}

#[inline]
fn archive_lookup_key(path: &str) -> Cow<'_, str> {
    if path
        .bytes()
        .any(|byte| byte == b'\\' || byte.is_ascii_uppercase())
    {
        let mut key = path.replace('\\', "/");
        key.make_ascii_lowercase();
        Cow::Owned(key)
    } else {
        Cow::Borrowed(path)
    }
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    #[cfg(windows)]
    {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_encoding_ignores_leftover_secondary_jpn_str_tables() {
        let jp_leftover = TextEncoding::JP
            .encode("cre_1>ミニゴブリン\r\ncre_2>冒険者の仲間です\r\ncre_3>小さな精霊\r\n");
        let tw_core = TextEncoding::TW.encode(
            "upperset_name_cap>高級裝備-帽子\r\n\
             upperset_name_hair>高級裝備-頭部\r\n\
             rareset_name_coat>稀有裝備-上衣\r\n\
             bsaber_name>(古老)騎兵軍刀\r\n",
        );
        let tw_pack = ClassicPack::from_memory_files(
            b"test".to_vec(),
            1,
            0,
            TextEncoding::KR,
            &[
                ("creature/creature.jpn.str", &jp_leftover),
                ("equipment/equipment.kor.str", &tw_core),
            ],
        );
        assert_eq!(
            tw_pack.detect_auto_encoding_profile().primary,
            TextEncoding::TW
        );

        let jp_core = TextEncoding::JP.encode(
            "bsaber_name>ビームサーベル\r\n\
             fluore_name>明るい蛍光剣\r\n\
             mag_name>未調整の磁力剣\r\n",
        );
        let jp_pack = ClassicPack::from_memory_files(
            b"test".to_vec(),
            1,
            0,
            TextEncoding::KR,
            &[
                ("equipment/equipment.jpn.str", &jp_core),
                ("equipment/equipment.kor.str", &tw_core),
            ],
        );
        assert_eq!(
            jp_pack.detect_auto_encoding_profile().primary,
            TextEncoding::JP
        );
    }
}

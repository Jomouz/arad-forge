// SPDX-License-Identifier: GPL-3.0-only
//! NKPI solid container reader and writer.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use flate2::{Compression, Decompress, write::ZlibEncoder};
use memmap2::Mmap;
use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use crate::core::archive::Publish;
use crate::core::archive::classic::pack::OpenTimings;
use crate::core::archive::classic::stringview::{
    BulkStrCachePin, LazyStrPlan, LazyStringLinks, STRING_LINK_LST_CANDIDATES, StrScanJob,
    is_string_link_table, parse_text_n_string_lst, scan_str_groups, scan_str_raw_key_hashes,
};
use crate::core::archive::compact_paths::{CompactPathIndex, EditedPath};
use crate::core::archive::crypto::{normalize_archive_path, read_u32_le};
use crate::core::archive::lcg;
use crate::core::archive::nkpi::decompiler::{
    NkpiHeaderLayout, SyncLinkResolver, extract_nkpi_name_matching, scan_ansi_pool, scan_wide_pool,
    split_token_stream,
};
use crate::core::archive::nkpi::text_repair::{
    RepairedWideCache, compute_repaired_ids, for_each_wide_pool_text, repair_korean_string_table,
    repair_table_checked,
};
use crate::core::archive::nkpi::wide_pool::{WideEntry, WideStringPool};
use crate::core::archive::row_edit::{
    DirectorySlots, InsertedEntry, NewEntrySpec, validate_rel_path_segments,
};
use crate::core::archive::search::{
    RetryCache, SearchCancel, SearchKind, SearchOutcome, SearchScope, SolidEntryRef,
    search_nkpi_groups,
};
use crate::core::archive::source::SearchRequest;
use crate::core::script::syntax::parse_string_link;
use crate::core::text::encoding::{EncodingChoice, TextEncoding};
use crate::core::text::mixed::{TextCodec, decode_text_fast};

pub(in crate::core::archive) const SOLID_CACHE_BYTES: usize = 16 * 1024 * 1024;

pub const SIG_NKPI: u32 = 0x6970_6B6E; // 'nkpi'
pub(in crate::core::archive) const NEW_ENTRY_GROUP: usize = usize::MAX;
pub(in crate::core::archive) const NEW_GROUP_MAX_BYTES: usize = 4 * 1024 * 1024;
const XOR_STR_A: u32 = 0xAA74_472E;
const XOR_STR_W: u32 = 0x9A82_F037;
pub(in crate::core::archive) const XOR_INFO_STR_A: u32 = 0xE7AD_F7EA;
pub(in crate::core::archive) const XOR_INFO_STR_W: u32 = 0xB8DE_A7AC;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cipher {
    Standard,
    Alternate,
    Info,
}

impl Cipher {
    fn transform(
        self,
        standard: &str,
        alternate: &str,
        info: &str,
        constant: u32,
        bytes: &mut [u8],
    ) {
        let seed = match self {
            Self::Standard => lcg::seed_from_key(standard),
            Self::Alternate => lcg::seed_from_key_alt(alternate),
            Self::Info => lcg::seed_from_key_alt(info),
        };
        lcg::core(bytes, constant, seed);
    }

    fn header(self, bytes: &mut [u8]) {
        self.transform("HeaD", "hEAd", "iNfO", lcg::MAGIC_MAIN, bytes);
    }

    fn groups(self, bytes: &mut [u8]) {
        self.transform("GRPI", "grpi", "Gidx", lcg::MAGIC_MAIN, bytes);
    }

    fn body(self, bytes: &mut [u8]) {
        self.transform("BodY", "bODy", "mAIn", lcg::MAGIC_MAIN, bytes);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct NkpiEntry {
    pub index: usize,
    pub name_id: i32,
    pub dir_id: i32,
    pub chunk_index: usize,
    pub data_offset: usize,
    pub data_size: usize,
    pub data_type: i32,
    pub original_index: Option<usize>,
}

#[derive(Debug)]
pub(in crate::core::archive) struct SolidArchiveSaveReport {
    pub groups: usize,
    pub preserved_payload_issues: usize,
}

impl SolidArchiveSaveReport {
    pub fn summary(&self, format: &str, files: usize) -> String {
        let Self {
            groups,
            preserved_payload_issues: bad,
        } = *self;
        if bad > 0 {
            format!(
                "{format} 校验: groups ok={groups}/{groups}, bad={bad}（保留源包已有的条目或字符串引用异常）"
            )
        } else {
            format!("{format} 校验: groups ok={groups}/{groups}, files ok={files}, bad=0")
        }
    }
}

/// Removed NKPI entry snapshot preserved for lossless undo/redo.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct RemovedNkpiFile {
    pub(crate) index: usize,
    path: String,
    pub(crate) entry: NkpiEntry,
    pub(crate) override_data: Option<Vec<u8>>,
}

/// Upper bound on cached `(text -> pool_id)` intern entries to cap memory usage.
pub(in crate::core::archive) const INTERN_CACHE_MAX: usize = 16_384;

/// Small bounded LRU cache for decompressed solid groups (max 8 groups / 16 MiB).
/// Always retains at least the most recently inserted group even if it exceeds `max_bytes`.
pub(in crate::core::archive) struct SolidGroupLru {
    entries: VecDeque<(usize, Arc<[u8]>)>,
    total_bytes: usize,
    max_groups: usize,
    max_bytes: usize,
}

impl SolidGroupLru {
    pub(in crate::core::archive) fn new(max_groups: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(max_groups),
            total_bytes: 0,
            max_groups,
            max_bytes,
        }
    }

    pub(in crate::core::archive) fn get(&mut self, group: usize) -> Option<Arc<[u8]>> {
        let pos = self.entries.iter().position(|(g, _)| *g == group)?;
        if pos + 1 != self.entries.len()
            && let Some(item) = self.entries.remove(pos)
        {
            self.entries.push_back(item);
        }
        self.entries.back().map(|(_, data)| Arc::clone(data))
    }

    pub(in crate::core::archive) fn insert(&mut self, group: usize, data: Arc<[u8]>) {
        if let Some(pos) = self.entries.iter().position(|(g, _)| *g == group)
            && let Some((_, old)) = self.entries.remove(pos)
        {
            self.total_bytes = self.total_bytes.saturating_sub(old.len());
        }
        while self.entries.len() >= self.max_groups
            || self.total_bytes.saturating_add(data.len()) > self.max_bytes
        {
            let Some((_, evicted)) = self.entries.pop_front() else {
                break;
            };
            self.total_bytes = self.total_bytes.saturating_sub(evicted.len());
        }
        self.total_bytes = self.total_bytes.saturating_add(data.len());
        self.entries.push_back((group, data));
    }

    pub(in crate::core::archive) fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_bytes = 0;
    }
}

pub struct NkpiArchive {
    pub path: PathBuf,
    mmap: Arc<Mmap>,
    pub timestamp: u32,
    pub codepage: u32,
    pub ansi_encoding: TextEncoding,
    pub encoding_auto: bool,
    pub file_count: usize,
    original_file_count: usize,
    pub group_count: usize,
    pub body_size: u64,
    pub body_offset: usize,
    hash_size: usize,
    hash_seed: Option<u32>,
    hash_verified: bool,
    hash_reproducible: OnceLock<Result<(), String>>,
    scripts_use_magic_cache: OnceLock<bool>,
    pub has_guard: bool,
    pub layout_ok: bool,
    pub open_timings: OpenTimings,
    cipher: Cipher,
    editable: bool,
    pub groups: Vec<(usize, usize)>,
    pub entries: Vec<NkpiEntry>,
    str_a: Vec<u8>,
    base_str_a_len: usize,
    str_w: WideStringPool,
    base_str_w_len: usize,
    intern_cache: FxHashMap<String, i32>,
    path_pool_cache: FxHashMap<String, i32>,
    repaired_wide_cache: RepairedWideCache,
    repaired_ids: OnceLock<Box<[u32]>>,
    string_links: RetryCache<LazyStringLinks>,
    bulk_str_pins: Arc<AtomicUsize>,
    name_tag_ids: RetryCache<NameTagIds>,
    lst_paths: OnceLock<BTreeSet<String>>,
    pub(crate) lst_cache: OnceLock<super::super::lst::LstLookupIndex>,
    path_index: Arc<CompactPathIndex>,
    chunk_cache: Mutex<SolidGroupLru>,
    pub(in crate::core::archive) edits: HashMap<usize, Vec<u8>>,
    mutation_epoch: u64,
}

impl NkpiArchive {
    pub(in crate::core::archive) fn mapped_bytes(&self) -> &[u8] {
        &self.mmap
    }

    pub(in crate::core::archive) fn mapped_file(&self) -> Arc<Mmap> {
        Arc::clone(&self.mmap)
    }

    pub(crate) fn probe_header(head: &[u8]) -> Option<([u8; 48], Cipher)> {
        let raw = <[u8; 48]>::try_from(head.get(..48)?).ok()?;
        for cipher in [Cipher::Standard, Cipher::Alternate, Cipher::Info] {
            let mut cand = raw;
            cipher.header(&mut cand);
            if read_u32_le(&cand, 0) == SIG_NKPI {
                return Some((cand, cipher));
            }
        }
        None
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_with_encoding(path, EncodingChoice::Auto)
    }

    pub(crate) fn open_with_encoding(path: &Path, choice: EncodingChoice) -> Result<Self, String> {
        let t_total = Instant::now();
        let file =
            File::open(path).map_err(|e| format!("无法打开 NKPI 容器 {}: {e}", path.display()))?;
        // SAFETY: read-only memory map.
        let mmap = unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap 映射失败: {e}"))?;
        let bytes = &mmap[..];
        if bytes.len() < 0x30 {
            return Err("文件太小，不是 NKPI 容器".into());
        }

        let (mut cand, cipher) =
            Self::probe_header(bytes).ok_or_else(|| "头部签名解密后不是 'nkpi'".to_owned())?;
        let directory_bytes = bytes.len().checked_sub(
            48usize
                .saturating_add(read_u32_le(&cand, 32) as usize)
                .saturating_add((read_u32_le(&cand, 36) as usize).saturating_mul(8))
                .saturating_add(read_u32_le(&cand, 40) as usize)
                .saturating_add(read_u32_le(&cand, 44) as usize),
        );
        let has_guard = directory_bytes.is_some_and(|len| {
            len.is_multiple_of(24) && (read_u32_le(&cand, 24) ^ 0x5555_5555) as usize == len / 24
        });
        if has_guard {
            lcg::decrypt_guard(&mut cand);
        }
        let layout = NkpiHeaderLayout::parse(&cand).ok_or("NKPI 容器头部存在负数长度或计数")?;
        let timestamp = layout.timestamp;
        let file_count = layout.file_count;
        let body_size = layout.body_size as u64;
        let group_count = layout.group_count;
        let hash_size = layout.hash_size;
        let name_size = layout.name_size;

        let table_offset = 0x30usize;
        let table_size = file_count.saturating_mul(0x18);
        let hash_offset = table_offset.saturating_add(table_size);
        let name_offset = hash_offset.saturating_add(hash_size);
        let grpi_offset = name_offset.saturating_add(name_size);
        let grpi_size = group_count.saturating_mul(8);
        let body_offset = grpi_offset.saturating_add(grpi_size);

        let mut layout_ok = (body_offset as u64).saturating_add(body_size) == bytes.len() as u64;
        if body_offset > bytes.len() {
            return Err("NKPI 容器头部布局超出文件末尾".into());
        }
        let read_hash = |off: usize, len: usize| {
            bytes
                .get(off..off.saturating_add(len))
                .map(|s| s.to_vec())
                .ok_or_else(|| "HSrm 越界".to_owned())
        };
        let (hash_seed, hash_verified) = if hash_size == 0 {
            (None, true)
        } else {
            match cipher {
                Cipher::Info => {
                    let seed = lcg::seed_from_key_alt("HSrm");
                    let ok =
                        verify_hash_block_layout_with_seed(hash_offset, hash_size, seed, read_hash);
                    layout_ok &= ok;
                    (ok.then_some(seed), ok)
                }
                Cipher::Standard => {
                    let seed = lcg::seed_from_key("HASH");
                    let ok =
                        verify_hash_block_layout_with_seed(hash_offset, hash_size, seed, read_hash);
                    (ok.then_some(seed), ok)
                }
                Cipher::Alternate => {
                    let candidates = [
                        lcg::seed_from_key_alt("hash"),
                        lcg::seed_from_key("HASH"),
                        lcg::seed_from_key_alt("HASH"),
                    ];
                    let found = candidates.into_iter().find(|&seed| {
                        verify_hash_block_layout_with_seed(hash_offset, hash_size, seed, read_hash)
                    });
                    (found, found.is_some())
                }
            }
        };
        let header_ms = t_total.elapsed().as_secs_f64() * 1000.0;

        let t_grpi = Instant::now();
        // Parse GRPI
        let mut grpi_raw = bytes[grpi_offset..grpi_offset + grpi_size].to_vec();
        cipher.groups(&mut grpi_raw);
        let mut groups = Vec::with_capacity(group_count);
        for i in 0..group_count {
            let cs = usize::try_from(i32::from_le_bytes(
                grpi_raw[i * 8..i * 8 + 4].try_into().unwrap(),
            ))
            .map_err(|_| format!("NKPI 第 {i} 组压缩边界为负数"))?;
            let os = usize::try_from(i32::from_le_bytes(
                grpi_raw[i * 8 + 4..i * 8 + 8].try_into().unwrap(),
            ))
            .map_err(|_| format!("NKPI 第 {i} 组解压长度为负数"))?;
            groups.push((cs, os));
        }

        // Parse Block B codepage + ANSI/Wide string pools
        let name_bytes = &bytes[name_offset..name_offset + name_size];
        let (codepage, str_a, str_w) = if cipher == Cipher::Info {
            let (cp, sa, sw, pools_ok) = parse_info_string_pools(name_bytes)?;
            layout_ok &= pools_ok;
            (cp, sa, sw)
        } else if name_bytes.is_empty() {
            (0, Vec::new(), WideStringPool::empty())
        } else {
            let cp = if name_bytes.len() >= 8 {
                let d0 = u32::from_le_bytes(name_bytes[0..4].try_into().unwrap());
                let d1 = u32::from_le_bytes(name_bytes[4..8].try_into().unwrap());
                (d0 ^ XOR_STR_W).wrapping_add(d1 ^ XOR_STR_A)
            } else {
                0
            };
            let mut idx = 8usize;
            let sa = match parse_dsb(name_bytes, &mut idx, "sTrA", "StRa", XOR_STR_A, cipher) {
                Some(v) => v,
                None => {
                    layout_ok = false;
                    Vec::new()
                }
            };
            let sw = match parse_dsb_wide(name_bytes, &mut idx, "sTrW", "StRw", XOR_STR_W, cipher) {
                Some(v) => v,
                None => {
                    layout_ok = false;
                    WideStringPool::empty()
                }
            };
            (cp, sa, sw)
        };
        let directory_encoding = encoding_from_codepage(codepage);
        let tree_ms = t_grpi.elapsed().as_secs_f64() * 1000.0;

        let t_names = Instant::now();

        // Parse 24-byte entries + parallel unique string ID resolution
        let table_raw = &bytes[table_offset..table_offset + table_size];
        let raw_rows: Vec<_> = (0..file_count)
            .into_par_iter()
            .map(|i| {
                let off = i * 0x18;
                let n_off = i32::from_le_bytes(table_raw[off..off + 4].try_into().unwrap());
                let p_off = i32::from_le_bytes(table_raw[off + 4..off + 8].try_into().unwrap());
                let field = |offset| {
                    usize::try_from(i32::from_le_bytes(
                        table_raw[offset..offset + 4].try_into().unwrap(),
                    ))
                    .map_err(|_| format!("NKPI 第 {i} 条记录存在负数分组、偏移或长度"))
                };
                let chunk = field(off + 8)?;
                let d_off = field(off + 12)?;
                let d_size = field(off + 16)?;
                let d_type = i32::from_le_bytes(table_raw[off + 20..off + 24].try_into().unwrap());
                Ok::<_, String>((n_off, p_off, chunk, d_off, d_size, d_type))
            })
            .collect::<Result<_, _>>()?;

        let (unique_dirs, unique_names) = raw_rows
            .par_chunks(32_768)
            .map(|chunk| {
                let mut dirs = FxHashSet::default();
                let mut names = FxHashSet::default();
                for &(n_off, p_off, ..) in chunk {
                    if p_off >= 0 {
                        dirs.insert(p_off);
                    }
                    names.insert(n_off);
                }
                (dirs, names)
            })
            .reduce(
                || (FxHashSet::default(), FxHashSet::default()),
                |(mut a_dirs, mut a_names), (b_dirs, b_names)| {
                    if a_dirs.len() < b_dirs.len() {
                        let mut b_dirs = b_dirs;
                        b_dirs.extend(a_dirs);
                        a_dirs = b_dirs;
                    } else {
                        a_dirs.extend(b_dirs);
                    }
                    if a_names.len() < b_names.len() {
                        let mut b_names = b_names;
                        b_names.extend(a_names);
                        a_names = b_names;
                    } else {
                        a_names.extend(b_names);
                    }
                    (a_dirs, a_names)
                },
            );

        let dir_map = resolve_unique_pool_strings(unique_dirs, &str_a, &str_w, directory_encoding);
        let name_map =
            resolve_unique_pool_strings(unique_names, &str_a, &str_w, directory_encoding);
        str_w.trim_cache();

        let entries: Vec<NkpiEntry> = raw_rows
            .iter()
            .enumerate()
            .map(
                |(i, &(n_off, p_off, chunk, d_off, d_size, d_type))| NkpiEntry {
                    index: i,
                    name_id: n_off,
                    dir_id: p_off,
                    chunk_index: chunk,
                    data_offset: d_off,
                    data_size: d_size,
                    data_type: d_type,
                    original_index: Some(i),
                },
            )
            .collect();
        let names_ms = t_names.elapsed().as_secs_f64() * 1000.0;

        let t_idx = Instant::now();
        let path_index = Arc::new(CompactPathIndex::from_resolved_pool_pairs(
            raw_rows.len(),
            &dir_map,
            &name_map,
            false,
            |row| {
                let (n_off, p_off, ..) = raw_rows[row];
                (p_off, n_off)
            },
        ));
        drop(dir_map);
        drop(name_map);
        drop(raw_rows);
        str_w.trim_cache();
        let editable = layout_ok
            && groups.last().map_or(0, |group| group.0) as u64 == body_size
            && groups.first().is_none_or(|group| group.0 > 0)
            && groups.windows(2).all(|pair| pair[0].0 < pair[1].0)
            && entries.par_iter().all(|e| {
                groups
                    .get(e.chunk_index)
                    .is_some_and(|group| e.data_offset.saturating_add(e.data_size) <= group.1)
            });
        let index_ms = t_idx.elapsed().as_secs_f64() * 1000.0;
        let total_ms = t_total.elapsed().as_secs_f64() * 1000.0;

        Ok(Self {
            path: path.to_path_buf(),
            mmap: Arc::new(mmap),
            timestamp,
            codepage,
            ansi_encoding: match choice {
                EncodingChoice::Auto => directory_encoding,
                EncodingChoice::Fixed(encoding) => encoding,
            },
            encoding_auto: choice == EncodingChoice::Auto,
            file_count,
            original_file_count: file_count,
            group_count,
            body_size,
            body_offset,
            hash_size,
            hash_seed,
            hash_verified,
            hash_reproducible: OnceLock::new(),
            scripts_use_magic_cache: OnceLock::new(),
            has_guard,
            layout_ok,
            cipher,
            editable,
            open_timings: OpenTimings {
                header_ms,
                tree_ms,
                names_ms,
                index_ms,
                total_ms,
                ..Default::default()
            },
            groups,
            entries,
            base_str_a_len: str_a.len(),
            base_str_w_len: str_w.len(),
            str_a,
            str_w,
            intern_cache: FxHashMap::default(),
            path_pool_cache: FxHashMap::default(),
            repaired_wide_cache: RepairedWideCache::default(),
            repaired_ids: OnceLock::new(),
            string_links: RetryCache::new(),
            bulk_str_pins: Arc::new(AtomicUsize::new(0)),
            name_tag_ids: RetryCache::new(),
            lst_paths: OnceLock::new(),
            lst_cache: OnceLock::new(),
            path_index,
            chunk_cache: Mutex::new(SolidGroupLru::new(8, SOLID_CACHE_BYTES)),
            edits: HashMap::new(),
            mutation_epoch: 0,
        })
    }

    pub fn can_edit(&self) -> bool {
        self.editable
    }

    pub fn supports_tree_ops(&self) -> bool {
        self.editable && self.hash_verified
    }

    /// Checks whether `build_nkpi_hash_block` produces a semantically compatible hash block
    /// relative to the archive's original on-disk block (same relative order on shared sorted IDs;
    /// pair order is irrelevant because the client loads pairs into an unordered hash set).
    /// Cached per archive instance.
    pub(crate) fn check_hash_block_compatible(&self) -> Result<(), String> {
        self.hash_reproducible
            .get_or_init(|| {
                let Some(seed) = self.hash_seed else {
                    return Ok(());
                };
                if self.hash_size == 0 {
                    return Ok(());
                }
                let table_end = 48usize
                    .checked_add(self.original_file_count.saturating_mul(24))
                    .ok_or_else(|| "NKPI 目录表偏移溢出".to_owned())?;
                let hash_end = table_end
                    .checked_add(self.hash_size)
                    .ok_or_else(|| "NKPI 哈希表偏移溢出".to_owned())?;
                let orig_table = self
                    .mmap
                    .get(48..table_end)
                    .ok_or_else(|| "NKPI 目录表越界".to_owned())?;
                let orig_hash = self
                    .mmap
                    .get(table_end..hash_end)
                    .ok_or_else(|| "NKPI 哈希表越界".to_owned())?;
                let mut pairs = Vec::with_capacity(self.original_file_count);
                for chunk in orig_table.as_chunks::<24>().0 {
                    let name_id = i32::from_le_bytes(chunk[0..4].try_into().unwrap());
                    let dir_id = i32::from_le_bytes(chunk[4..8].try_into().unwrap());
                    pairs.push((name_id, dir_id));
                }
                verify_hash_id_order(
                    orig_hash.to_vec(),
                    &pairs,
                    &self.str_a,
                    &self.str_w,
                    encoding_from_codepage(self.codepage),
                    seed,
                )
            })
            .clone()
    }

    #[cfg(all(test, feature = "gui"))]
    pub(crate) fn hash_block_diagnostics(&self) -> String {
        let Some(seed) = self.hash_seed else {
            return "no hash_seed".into();
        };
        if self.hash_size == 0 {
            return "hash_size == 0".into();
        }
        let table_end = 48 + self.original_file_count * 24;
        let hash_end = table_end + self.hash_size;
        let orig_table = &self.mmap[48..table_end];
        let orig_hash = &self.mmap[table_end..hash_end];
        let mut pairs = Vec::with_capacity(self.original_file_count);
        for chunk in orig_table.as_chunks::<24>().0 {
            let name_id = i32::from_le_bytes(chunk[0..4].try_into().unwrap());
            let dir_id = i32::from_le_bytes(chunk[4..8].try_into().unwrap());
            pairs.push((name_id, dir_id));
        }
        let cipher_name = match self.cipher {
            Cipher::Standard => "Standard",
            Cipher::Alternate => "Alternate",
            Cipher::Info => "Info",
        };
        let dir_encoding = encoding_from_codepage(self.codepage);
        let diag = diagnose_nkpi_hash_block(
            &format!("NKPI({cipher_name}, cp={})", self.codepage),
            &pairs,
            orig_hash,
            &self.str_a,
            &self.str_w,
            dir_encoding,
            seed,
        );
        self.str_w.trim_cache();
        diag
    }

    pub(crate) fn structure_modified(&self) -> bool {
        self.entries.len() != self.original_file_count
            || self
                .entries
                .iter()
                .enumerate()
                .any(|(i, e)| e.original_index != Some(i))
    }

    pub(crate) fn has_edits(&self) -> bool {
        self.structure_modified() || !self.edits.is_empty()
    }

    /// Returns whether existing type-1 scripts in this NKPI archive carry the 2-byte `0xB0 0xD0` header.
    pub(crate) fn scripts_use_magic(&self) -> bool {
        *self.scripts_use_magic_cache.get_or_init(|| {
            for entry in &self.entries {
                if entry.original_index.is_some()
                    && entry.data_type == 1
                    && self.current_size(entry) >= 2
                {
                    let raw = self.read_data(entry);
                    if let Some((has_magic, _)) = split_token_stream(&raw) {
                        return has_magic;
                    }
                }
            }
            self.cipher == Cipher::Info
        })
    }

    pub fn entry_size(&self, path: &str) -> Option<usize> {
        self.find(path).map(|entry| self.current_size(entry))
    }

    fn current_size(&self, entry: &NkpiEntry) -> usize {
        self.edits
            .get(&entry.index)
            .map_or(entry.data_size, Vec::len)
    }

    pub fn is_modified(&self, path: &str) -> bool {
        self.find(path).is_some_and(|entry| {
            self.edits.contains_key(&entry.index) || entry.original_index.is_none()
        })
    }

    pub fn write_file_by_path(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        let (index, edit) = self.prepare_replacement(path, data)?;
        self.apply_replacement(index, edit);
        Ok(())
    }

    fn validate_payload_for_type(&self, data_type: i32, data: &[u8]) -> Result<(), String> {
        if data.len() > i32::MAX as usize {
            return Err("NKPI 条目超过大小上限".into());
        }
        if data_type == 1 || (data_type == 0 && super::decompiler::is_nkpi_script(data)) {
            self.check_script(data)?;
        } else if data_type == 3 && encoding_rs::UTF_16LE.decode_with_bom_removal(data).1 {
            return Err("NKPI 条目包含无效的 UTF-16LE 文本".into());
        } else if data_type == 4 && data.len() <= 4 {
            return Err("二进制类型 4 条目长度必须大于 4 字节".into());
        }
        Ok(())
    }

    pub(crate) fn prepare_replacement<'a>(
        &self,
        path: &str,
        data: &'a [u8],
    ) -> Result<(usize, Option<&'a [u8]>), String> {
        if !self.can_edit() {
            return Err("NKPI 布局不完整，无法编辑".into());
        }
        let entry = self
            .find(path)
            .ok_or_else(|| format!("条目不存在: {path}"))?;
        if entry.chunk_index == NEW_ENTRY_GROUP {
            self.validate_payload_for_type(entry.data_type, data)?;
            return Ok((entry.index, Some(data)));
        }
        if data.len() > i32::MAX as usize {
            return Err("NKPI 条目超过大小上限".into());
        }
        let chunk = self
            .get_chunk(entry.chunk_index)
            .filter(|chunk| chunk.len() == self.groups[entry.chunk_index].1)
            .ok_or_else(|| format!("NKPI 第 {} 组无法解压或长度不符", entry.chunk_index))?;
        let original = &chunk[entry.data_offset..entry.data_offset + entry.data_size];
        if original == data {
            return Ok((entry.index, None));
        }
        self.validate_payload_for_type(entry.data_type, data)?;
        Ok((entry.index, Some(data)))
    }

    /// Resolves and validates the `data_type` and payload for a brand-new NKPI entry without mutating.
    pub(crate) fn validate_new_entry(
        &self,
        path: &str,
        bytes: &[u8],
        data_type: Option<u32>,
    ) -> Result<u32, String> {
        if !self.supports_tree_ops() {
            return Err("当前 NKPI 封包布局不支持新增或删除条目".into());
        }
        let norm = crate::core::catalog::normalize_rel_path(path);
        validate_rel_path_segments(&norm)?;
        let allow_type4 = self.cipher == Cipher::Info;
        let resolved_type = data_type.unwrap_or_else(|| {
            infer_nkpi_data_type(&norm, bytes, allow_type4, |b| self.check_script(b).is_ok())
        });
        let max_type = if allow_type4 { 4 } else { 3 };
        if resolved_type > max_type {
            return Err(format!("当前 NKPI 格式不支持条目类型 {resolved_type}"));
        }
        self.validate_payload_for_type(resolved_type as i32, bytes)?;
        Ok(resolved_type)
    }

    pub(crate) fn entry_data_type(&self, path: &str) -> Option<u32> {
        self.find(path)
            .and_then(|e| u32::try_from(e.data_type).ok())
    }

    /// Interns only non-ANSI path components into `str_w` without touching `str_a`.
    /// Used during dry-run batch preparation so wide-pool deltas can be captured before commit.
    pub(crate) fn intern_wide_path_components(&mut self, path: &str) -> Result<(), String> {
        let norm = crate::core::catalog::normalize_rel_path(path);
        validate_rel_path_segments(&norm)?;
        let dir_encoding = encoding_from_codepage(self.codepage);
        let (dir_part, name_part) = norm.rsplit_once('/').unwrap_or(("", norm.as_str()));
        for part in [dir_part, name_part] {
            if !part.is_empty() && !ansi_representable(dir_encoding, part) {
                intern_path_component(
                    &mut self.str_a,
                    &mut self.str_w,
                    dir_encoding,
                    &mut self.path_pool_cache,
                    part,
                )?;
            }
        }
        Ok(())
    }

    /// Atomically validates and appends one or more brand-new entries, rebuilding the path index
    /// once at the end. On any error, all state (`entries`, `edits`, `str_a`, `str_w`) is rolled back.
    pub(crate) fn insert_new_files(
        &mut self,
        items: &[NewEntrySpec<'_>],
    ) -> Result<Vec<InsertedEntry>, String> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if !self.supports_tree_ops() {
            return Err("当前 NKPI 封包布局不支持新增或删除条目".into());
        }
        let mut validated = Vec::with_capacity(items.len());
        let mut seen = FxHashSet::default();
        for item in items {
            let norm = crate::core::catalog::normalize_rel_path(item.path);
            validate_rel_path_segments(&norm)?;
            if self.find(&norm).is_some() {
                return Err(format!("文件 `{norm}` 已存在"));
            }
            if !seen.insert(norm.clone()) {
                return Err(format!("重复的新建路径: `{norm}`"));
            }
            let dt = self.validate_new_entry(&norm, item.bytes, item.data_type)?;
            validated.push((norm, item.bytes, dt));
        }

        let saved_a = self.str_a.len();
        let saved_w = self.str_w.len();
        let saved_entries = self.entries.len();
        let dir_encoding = encoding_from_codepage(self.codepage);
        let mut inserted = Vec::with_capacity(validated.len());

        let apply_res: Result<(), String> = (|| {
            for (norm, bytes, dt) in &validated {
                let (dir_part, name_part) = norm.rsplit_once('/').unwrap_or(("", norm.as_str()));
                let dir_id = if dir_part.is_empty() {
                    -1
                } else {
                    intern_path_component(
                        &mut self.str_a,
                        &mut self.str_w,
                        dir_encoding,
                        &mut self.path_pool_cache,
                        dir_part,
                    )?
                };
                let name_id = intern_path_component(
                    &mut self.str_a,
                    &mut self.str_w,
                    dir_encoding,
                    &mut self.path_pool_cache,
                    name_part,
                )?;
                let idx = self.entries.len();
                self.entries.push(NkpiEntry {
                    index: idx,
                    name_id,
                    dir_id,
                    chunk_index: NEW_ENTRY_GROUP,
                    data_offset: 0,
                    data_size: bytes.len(),
                    data_type: *dt as i32,
                    original_index: None,
                });
                self.edits.insert(idx, bytes.to_vec());
                inserted.push(InsertedEntry {
                    data_type: *dt,
                    pool_w_len_after: self.str_w.len(),
                });
            }
            Ok(())
        })();

        if let Err(err) = apply_res {
            for idx in saved_entries..self.entries.len() {
                self.edits.remove(&idx);
            }
            self.entries.truncate(saved_entries);
            self.str_a.truncate(saved_a);
            self.path_pool_cache.clear();
            self.rollback_wide_pool(saved_w);
            return Err(err);
        }

        self.file_count = self.entries.len();
        self.path_index = Arc::new(
            self.path_index.with_edited_rows(
                (0..saved_entries)
                    .map(EditedPath::Existing)
                    .chain(validated.iter().map(|(path, _, _)| EditedPath::New(path))),
            ),
        );
        self.lst_paths.take();
        for (norm, _, _) in &validated {
            self.invalidate_tree_caches(norm);
        }
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
        Ok(inserted)
    }

    /// Updates an existing entry or appends a brand-new entry into this NKPI archive.
    /// Returns `true` only when a brand-new directory row is inserted.
    pub fn try_upsert_file_with_type(
        &mut self,
        path: &str,
        bytes: &[u8],
        data_type: Option<u32>,
    ) -> Result<bool, String> {
        if self.find(path).is_some() {
            self.write_file_by_path(path, bytes)?;
            return Ok(false);
        }
        let norm = crate::core::catalog::normalize_rel_path(path);
        if self.find(&norm).is_some() {
            self.write_file_by_path(&norm, bytes)?;
            return Ok(false);
        }
        self.insert_new_files(&[NewEntrySpec {
            path: &norm,
            bytes,
            data_type,
        }])?;
        Ok(true)
    }

    pub(crate) fn take_files<'a>(
        &mut self,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Vec<RemovedNkpiFile> {
        if !self.supports_tree_ops() {
            return Vec::new();
        }
        let mut rows: Vec<usize> = paths
            .into_iter()
            .filter_map(|p| self.find(p).map(|e| e.index))
            .collect();
        if rows.is_empty() {
            return Vec::new();
        }
        let orig_len = self.entries.len();
        let mut removed_mask = vec![false; orig_len];
        rows.retain(|&r| {
            if removed_mask[r] {
                false
            } else {
                removed_mask[r] = true;
                true
            }
        });

        let mut removed_by_orig: HashMap<usize, (String, NkpiEntry, Option<Vec<u8>>)> =
            HashMap::with_capacity(rows.len());
        let mut old_edits = std::mem::take(&mut self.edits);
        let mut new_entries = Vec::with_capacity(orig_len.saturating_sub(rows.len()));
        let mut old_to_new: Vec<Option<usize>> = vec![None; orig_len];
        let mut touched_lst = false;
        let mut touched_str = false;
        for (old_idx, mut entry) in self.entries.drain(..).enumerate() {
            if removed_mask[old_idx] {
                let path = self.path_index.path_string(old_idx);
                touched_lst |= is_list_like_path(&path)
                    || super::super::classic::tables::is_lst_file_path(&path);
                touched_str |= is_string_link_table(&path) || path.ends_with(".str");
                removed_by_orig.insert(old_idx, (path, entry, old_edits.remove(&old_idx)));
            } else {
                let new_idx = new_entries.len();
                entry.index = new_idx;
                old_to_new[old_idx] = Some(new_idx);
                new_entries.push(entry);
            }
        }
        for (old_idx, bytes) in old_edits {
            if let Some(new_idx) = old_to_new.get(old_idx).copied().flatten() {
                self.edits.insert(new_idx, bytes);
            }
        }
        self.entries = new_entries;
        self.file_count = self.entries.len();
        self.path_index = Arc::new(
            self.path_index.with_edited_rows(
                (0..orig_len)
                    .filter(|&i| !removed_mask[i])
                    .map(EditedPath::Existing),
            ),
        );
        self.lst_paths.take();
        if touched_lst {
            self.lst_cache.take();
        }
        if touched_str {
            self.string_links.take();
        }
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);

        let mut slots = DirectorySlots::full(orig_len);
        rows.into_iter()
            .map(|orig| {
                let (path, entry, override_data) =
                    removed_by_orig.remove(&orig).expect("removed NKPI row");
                RemovedNkpiFile {
                    index: slots.remove(orig),
                    path,
                    entry,
                    override_data,
                }
            })
            .collect()
    }

    pub(crate) fn restore_files<'a>(
        &mut self,
        records: impl IntoIterator<Item = &'a RemovedNkpiFile>,
    ) {
        let records: Vec<&RemovedNkpiFile> = records.into_iter().collect();
        if records.is_empty() {
            return;
        }
        let end = self.entries.len() + records.len();
        let mut slots = DirectorySlots::full(end);
        let mut remaining = end;
        let mut insertions: Vec<(usize, &RemovedNkpiFile)> = records
            .into_iter()
            .rev()
            .map(|r| {
                debug_assert!(r.index < remaining);
                let pos = r.index.min(remaining.saturating_sub(1));
                remaining = remaining.saturating_sub(1);
                (slots.take_rank(pos), r)
            })
            .collect();
        insertions.sort_unstable_by_key(|&(slot, _)| slot);

        let mut restored = insertions.iter().peekable();
        let mut old_row = 0;
        self.path_index = Arc::new(self.path_index.with_edited_rows((0..end).map(|new| {
            if let Some((_, record)) = restored.next_if(|&&(slot, _)| slot == new) {
                EditedPath::New(&record.path)
            } else {
                let row = old_row;
                old_row += 1;
                EditedPath::Existing(row)
            }
        })));

        let old_entries = std::mem::take(&mut self.entries);
        let mut old_edits = std::mem::take(&mut self.edits);
        let mut new_entries = Vec::with_capacity(end);
        let mut ins_iter = insertions.into_iter().peekable();
        let mut old_iter = old_entries.into_iter().enumerate();
        for new_idx in 0..end {
            if let Some((_, r)) = ins_iter.next_if(|&(slot, _)| slot == new_idx) {
                let mut entry = r.entry;
                entry.index = new_idx;
                new_entries.push(entry);
                if let Some(bytes) = &r.override_data {
                    self.edits.insert(new_idx, bytes.clone());
                }
            } else if let Some((oi, mut entry)) = old_iter.next() {
                entry.index = new_idx;
                new_entries.push(entry);
                if let Some(bytes) = old_edits.remove(&oi) {
                    self.edits.insert(new_idx, bytes);
                }
            }
        }
        self.entries = new_entries;
        self.file_count = self.entries.len();
        self.lst_cache.take();
        self.lst_paths.take();
        self.string_links.take();
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
    }

    fn invalidate_tree_caches(&mut self, path: &str) {
        self.lst_paths.take();
        if is_list_like_path(path) || super::super::classic::tables::is_lst_file_path(path) {
            self.lst_cache.take();
        }
        if is_string_link_table(path) || path.ends_with(".str") {
            self.string_links.take();
        }
    }

    #[cfg(feature = "gui")]
    pub(in crate::core::archive) fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch
    }

    pub(crate) fn apply_replacement(&mut self, index: usize, edit: Option<&[u8]>) {
        if let Some(edit) = edit {
            self.edits.insert(index, edit.to_vec());
        } else if self
            .entries
            .get(index)
            .is_some_and(|e| e.chunk_index == NEW_ENTRY_GROUP)
        {
            // Never drop the sole backing payload of a newly inserted entry.
        } else {
            self.edits.remove(&index);
        }
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
        if index < self.path_index.row_count() {
            let path = self.path_index.path_string(index);
            if super::super::classic::tables::is_lst_file_path(&path) {
                self.lst_cache.take();
            }
            if is_string_link_table(&path) || path.ends_with(".str") {
                self.string_links.take();
            }
        }
    }

    pub(crate) fn check_script(&self, bytes: &[u8]) -> Result<(), String> {
        let Some((_, tokens)) = split_token_stream(bytes) else {
            return Err("NKPI 脚本的 token 对齐或字符串引用无效".into());
        };
        let (pairs_ok, bad_refs) =
            validate_nkpi_script_tokens(tokens, |id| self.is_valid_string_id(id));
        if !pairs_ok || bad_refs > 0 {
            return Err("NKPI 脚本的 token 对齐或字符串引用无效".into());
        }
        Ok(())
    }

    pub fn save(&self, out: &Path, progress: &AtomicU32) -> Result<(), String> {
        self.save_diagnosed(out, progress, Publish::Replace)
            .map_err(|e| e.message)
    }

    pub(in crate::core::archive) fn save_diagnosed(
        &self,
        out: &Path,
        progress: &AtomicU32,
        publish: Publish,
    ) -> Result<(), crate::core::archive::ArchiveSaveError> {
        self.save_diagnosed_with_deleted(out, progress, publish, &[])
            .map(|_| ())
    }

    pub(in crate::core::archive) fn save_diagnosed_with_deleted(
        &self,
        out: &Path,
        progress: &AtomicU32,
        publish: Publish,
        deleted_paths: &[String],
    ) -> Result<SolidArchiveSaveReport, crate::core::archive::ArchiveSaveError> {
        if !self.can_edit() {
            return Err("NKPI 布局不完整，无法另存".into());
        }
        if !self.has_edits() {
            let preserved_payload_issues = super::super::write_verified_archive_copy(
                Some(&self.path),
                out,
                publish,
                |file| file.write_all(&self.mmap),
                |path| match publish {
                    Publish::Replace => Ok(0),
                    Publish::New | Publish::BackUp(_) => {
                        self.verify_unedited_copy(path, deleted_paths)
                    }
                },
            )?;
            progress.store(100, Ordering::Relaxed);
            return Ok(SolidArchiveSaveReport {
                groups: self.groups.len(),
                preserved_payload_issues,
            });
        }
        if self.structure_modified() {
            return self.save_rebuilt_with_deleted(out, progress, publish, deleted_paths);
        }

        let (mut header, _) = Self::probe_header(&self.mmap).ok_or("无法重读 NKPI 头部")?;
        if self.has_guard {
            lcg::decrypt_guard(&mut header);
        }
        let grpi_size = self.groups.len() * 8;
        let grpi_offset = self.body_offset - grpi_size;
        let mut metadata = self.mmap[48..grpi_offset].to_vec();
        let needs_pool_rewrite =
            self.has_referenced_new_strings() || self.str_a.len() > self.base_str_a_len;
        if needs_pool_rewrite {
            let name_start_in_meta = self.original_file_count * 24 + self.hash_size;
            let orig_name_bytes = &metadata[name_start_in_meta..];
            let new_name_bytes = if self.cipher == Cipher::Info {
                encode_info_string_pools(orig_name_bytes, self.codepage, &self.str_a, &self.str_w)
            } else {
                encode_dsb_string_pools(
                    orig_name_bytes,
                    self.codepage,
                    &self.str_a,
                    &self.str_w,
                    self.cipher,
                )
            }
            .map_err(|e| {
                super::super::ArchiveSaveError::new(
                    "prepare",
                    format!("重编码 NKPI 字符串池失败: {e}"),
                )
            })?;
            header[44..48].copy_from_slice(&size_field(new_name_bytes.len()).map_err(|e| {
                super::super::ArchiveSaveError::new(
                    "prepare",
                    format!("重编码 NKPI 字符串池失败: {e}"),
                )
            })?);
            metadata.truncate(name_start_in_meta);
            metadata.extend_from_slice(&new_name_bytes);
        }
        let new_body_offset = 48 + metadata.len() + grpi_size;
        let mut edited_groups: HashMap<usize, Vec<&NkpiEntry>> = HashMap::new();
        for &index in self.edits.keys() {
            edited_groups
                .entry(self.entries[index].chunk_index)
                .or_default();
        }
        for entry in &self.entries {
            if let Some(entries) = edited_groups.get_mut(&entry.chunk_index) {
                entries.push(entry);
            }
        }

        let preserved_payload_issues = super::super::write_verified_archive_copy(
            Some(&self.path),
            out,
            publish,
            |file| {
                let mut writer = BufWriter::new(file);
                writer.seek(SeekFrom::Start(new_body_offset as u64))?;
                let mut boundaries = Vec::with_capacity(grpi_size);
                let mut total_size = 0usize;
                for (group, &(_, mut plain_size)) in self.groups.iter().enumerate() {
                    if let Some(entries) = edited_groups.get_mut(&group) {
                        let plain = self.rebuild_group(group, entries, &mut metadata, false)?;
                        plain_size = plain.len();
                        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
                        encoder.write_all(&plain)?;
                        let mut compressed = encoder.finish()?;
                        self.cipher.body(&mut compressed);
                        writer.write_all(&compressed)?;
                        total_size += compressed.len();
                    } else {
                        let range = self.compressed_range(group).expect("validated group range");
                        total_size += range.len();
                        writer.write_all(&self.mmap[range])?;
                    }
                    boundaries.extend_from_slice(&size_field(total_size)?);
                    boundaries.extend_from_slice(&size_field(plain_size)?);
                    progress.store(
                        (99 * (group + 1) / self.groups.len().max(1)) as u32,
                        Ordering::Relaxed,
                    );
                }
                header[32..36].copy_from_slice(&size_field(total_size)?);
                self.cipher.header(&mut header);
                if self.has_guard {
                    lcg::decrypt_guard(&mut header);
                }
                self.cipher.groups(&mut boundaries);
                writer.seek(SeekFrom::Start(0))?;
                writer.write_all(&header)?;
                writer.write_all(&metadata)?;
                writer.write_all(&boundaries)?;
                writer.flush()
            },
            |path| self.verify_saved(path, self.groups.len(), needs_pool_rewrite, deleted_paths),
        )?;
        progress.store(100, Ordering::Relaxed);
        Ok(SolidArchiveSaveReport {
            groups: self.groups.len(),
            preserved_payload_issues,
        })
    }

    fn save_rebuilt_with_deleted(
        &self,
        out: &Path,
        progress: &AtomicU32,
        publish: Publish,
        deleted_paths: &[String],
    ) -> Result<SolidArchiveSaveReport, crate::core::archive::ArchiveSaveError> {
        if !self.supports_tree_ops() {
            return Err("当前 NKPI 封包布局不支持重建目录表".into());
        }
        if self.entries.is_empty() {
            return Err("NKPI 封包至少需要保留 1 个文件".into());
        }
        self.check_hash_block_compatible()
            .map_err(|e| super::super::ArchiveSaveError::new("prepare", e))?;
        let (mut header, _) = Self::probe_header(&self.mmap).ok_or("无法重读 NKPI 头部")?;
        if self.has_guard {
            lcg::decrypt_guard(&mut header);
        }
        let orig_grpi_size = self.groups.len() * 8;
        let orig_grpi_offset = self.body_offset - orig_grpi_size;
        let orig_name_start = 48 + self.original_file_count * 24 + self.hash_size;
        let orig_name_bytes = &self.mmap[orig_name_start..orig_grpi_offset];
        let needs_pool_rewrite = self.has_referenced_new_strings()
            || self.str_a.len() > self.base_str_a_len
            || self.entries.iter().any(|e| {
                e.original_index.is_none()
                    && (((e.name_id >= 0 && (e.name_id & 1) == 1)
                        && ((e.name_id as usize) >> 1) * 2 >= self.base_str_w_len)
                        || ((e.dir_id >= 0 && (e.dir_id & 1) == 1)
                            && ((e.dir_id as usize) >> 1) * 2 >= self.base_str_w_len))
            });
        let new_name_bytes = if needs_pool_rewrite {
            if self.cipher == Cipher::Info {
                encode_info_string_pools(orig_name_bytes, self.codepage, &self.str_a, &self.str_w)
            } else {
                encode_dsb_string_pools(
                    orig_name_bytes,
                    self.codepage,
                    &self.str_a,
                    &self.str_w,
                    self.cipher,
                )
            }
            .map_err(|e| {
                super::super::ArchiveSaveError::new(
                    "prepare",
                    format!("重编码 NKPI 字符串池失败: {e}"),
                )
            })?
        } else {
            orig_name_bytes.to_vec()
        };

        let dir_encoding = encoding_from_codepage(self.codepage);
        let new_hash_bytes = if let Some(seed) = self.hash_seed {
            let pairs: Vec<(i32, i32)> =
                self.entries.iter().map(|e| (e.name_id, e.dir_id)).collect();
            let built =
                build_nkpi_hash_block(&pairs, &self.str_a, &self.str_w, dir_encoding, |buf| {
                    lcg::core(buf, lcg::MAGIC_MAIN, seed);
                })
                .map_err(|e| {
                    super::super::ArchiveSaveError::new(
                        "prepare",
                        format!("重建 NKPI 哈希表失败: {e}"),
                    )
                })?;
            self.str_w.trim_cache();
            built
        } else {
            Vec::new()
        };

        // Partition entries by original solid group + appended new entries.
        let mut orig_group_counts = vec![0usize; self.groups.len()];
        let orig_table = &self.mmap[48..48 + self.original_file_count * 24];
        for i in 0..self.original_file_count {
            let g = i32::from_le_bytes(orig_table[i * 24 + 8..i * 24 + 12].try_into().unwrap())
                as usize;
            if let Some(c) = orig_group_counts.get_mut(g) {
                *c += 1;
            }
        }
        let mut by_orig_group: Vec<Vec<&NkpiEntry>> = vec![Vec::new(); self.groups.len()];
        let mut new_entries_list: Vec<&NkpiEntry> = Vec::new();
        for entry in &self.entries {
            if entry.chunk_index == NEW_ENTRY_GROUP {
                new_entries_list.push(entry);
            } else if let Some(bucket) = by_orig_group.get_mut(entry.chunk_index) {
                bucket.push(entry);
            }
        }
        // Group newly added entries into <= 4 MiB chunks.
        let mut appended_groups: Vec<Vec<&NkpiEntry>> = Vec::new();
        let mut cur_sum = 0usize;
        for entry in new_entries_list {
            let size = self.current_size(entry).max(1);
            if appended_groups.is_empty()
                || (cur_sum > 0 && cur_sum.saturating_add(size) > NEW_GROUP_MAX_BYTES)
            {
                appended_groups.push(Vec::new());
                cur_sum = 0;
            }
            appended_groups.last_mut().unwrap().push(entry);
            cur_sum = cur_sum.saturating_add(size);
        }

        // Build surviving group plan (skipping emptied original groups).
        enum GroupPlan<'a> {
            CopyOriginal(usize, Vec<&'a NkpiEntry>),
            RebuildOriginal(usize, Vec<&'a NkpiEntry>, bool),
            BuildNew(Vec<&'a NkpiEntry>),
        }
        let mut group_plans = Vec::with_capacity(self.groups.len() + appended_groups.len());
        for (g, bucket) in by_orig_group.into_iter().enumerate() {
            if bucket.is_empty() {
                continue;
            }
            let any_edited = bucket.iter().any(|e| self.edits.contains_key(&e.index));
            let lost_entries = bucket.len() < orig_group_counts[g];
            if !any_edited && !lost_entries {
                group_plans.push(GroupPlan::CopyOriginal(g, bucket));
            } else {
                group_plans.push(GroupPlan::RebuildOriginal(g, bucket, lost_entries));
            }
        }
        for bucket in appended_groups {
            group_plans.push(GroupPlan::BuildNew(bucket));
        }

        let new_group_count = group_plans.len();
        let new_table_size = self.entries.len() * 24;
        let new_grpi_size = new_group_count * 8;
        let new_body_offset =
            48 + new_table_size + new_hash_bytes.len() + new_name_bytes.len() + new_grpi_size;

        let mut new_table = vec![0u8; new_table_size];
        for entry in &self.entries {
            let row = entry.index * 24;
            new_table[row..row + 4].copy_from_slice(&entry.name_id.to_le_bytes());
            new_table[row + 4..row + 8].copy_from_slice(&entry.dir_id.to_le_bytes());
            new_table[row + 20..row + 24].copy_from_slice(&entry.data_type.to_le_bytes());
        }

        let preserved_payload_issues = super::super::write_verified_archive_copy(
            Some(&self.path),
            out,
            publish,
            |file| {
                let mut writer = BufWriter::new(file);
                writer.seek(SeekFrom::Start(new_body_offset as u64))?;
                let mut boundaries = Vec::with_capacity(new_grpi_size);
                let mut total_size = 0usize;
                let total_groups = group_plans.len().max(1);
                for (new_gidx, plan) in group_plans.into_iter().enumerate() {
                    let g_u32 = size_field(new_gidx)?;
                    let plain_size = match plan {
                        GroupPlan::CopyOriginal(old_g, bucket) => {
                            for entry in bucket {
                                let row = entry.index * 24;
                                new_table[row + 8..row + 12].copy_from_slice(&g_u32);
                                new_table[row + 12..row + 16]
                                    .copy_from_slice(&size_field(entry.data_offset)?);
                                new_table[row + 16..row + 20]
                                    .copy_from_slice(&size_field(entry.data_size)?);
                            }
                            let range =
                                self.compressed_range(old_g).expect("validated group range");
                            total_size += range.len();
                            writer.write_all(&self.mmap[range])?;
                            self.groups[old_g].1
                        }
                        GroupPlan::RebuildOriginal(old_g, mut bucket, drop_gaps) => {
                            for entry in &bucket {
                                let row = entry.index * 24;
                                new_table[row + 8..row + 12].copy_from_slice(&g_u32);
                            }
                            let plain =
                                self.rebuild_group(old_g, &mut bucket, &mut new_table, drop_gaps)?;
                            let p_len = plain.len();
                            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
                            encoder.write_all(&plain)?;
                            let mut compressed = encoder.finish()?;
                            self.cipher.body(&mut compressed);
                            writer.write_all(&compressed)?;
                            total_size += compressed.len();
                            p_len
                        }
                        GroupPlan::BuildNew(bucket) => {
                            let mut plain = Vec::new();
                            let mut last_off = 0usize;
                            for entry in bucket {
                                let bytes = self
                                    .edits
                                    .get(&entry.index)
                                    .map(Vec::as_slice)
                                    .unwrap_or(&[]);
                                last_off = plain.len();
                                let row = entry.index * 24;
                                new_table[row + 8..row + 12].copy_from_slice(&g_u32);
                                new_table[row + 12..row + 16]
                                    .copy_from_slice(&size_field(last_off)?);
                                new_table[row + 16..row + 20]
                                    .copy_from_slice(&size_field(bytes.len())?);
                                size_field(last_off + bytes.len())?;
                                plain.extend_from_slice(bytes);
                            }
                            if last_off == plain.len() {
                                plain.push(0);
                            }
                            let p_len = plain.len();
                            size_field(p_len)?;
                            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
                            encoder.write_all(&plain)?;
                            let mut compressed = encoder.finish()?;
                            self.cipher.body(&mut compressed);
                            writer.write_all(&compressed)?;
                            total_size += compressed.len();
                            p_len
                        }
                    };
                    boundaries.extend_from_slice(&size_field(total_size)?);
                    boundaries.extend_from_slice(&size_field(plain_size)?);
                    progress.store(
                        (99 * (new_gidx + 1) / total_groups) as u32,
                        Ordering::Relaxed,
                    );
                }
                header[24..28].copy_from_slice(&size_field(self.entries.len())?);
                header[32..36].copy_from_slice(&size_field(total_size)?);
                header[36..40].copy_from_slice(&size_field(new_group_count)?);
                header[40..44].copy_from_slice(&size_field(new_hash_bytes.len())?);
                header[44..48].copy_from_slice(&size_field(new_name_bytes.len())?);
                self.cipher.header(&mut header);
                if self.has_guard {
                    lcg::decrypt_guard(&mut header);
                }
                self.cipher.groups(&mut boundaries);
                writer.seek(SeekFrom::Start(0))?;
                writer.write_all(&header)?;
                writer.write_all(&new_table)?;
                writer.write_all(&new_hash_bytes)?;
                writer.write_all(&new_name_bytes)?;
                writer.write_all(&boundaries)?;
                writer.flush()
            },
            |path| self.verify_saved(path, new_group_count, needs_pool_rewrite, deleted_paths),
        )?;
        progress.store(100, Ordering::Relaxed);
        Ok(SolidArchiveSaveReport {
            groups: new_group_count,
            preserved_payload_issues,
        })
    }

    fn verify_unedited_copy(&self, path: &Path, deleted_paths: &[String]) -> Result<usize, String> {
        let reopened = Self::open_with_encoding(path, EncodingChoice::Fixed(self.ansi_encoding))?;
        if self.mmap[..] != reopened.mmap[..] {
            return Err("NKPI 无改动副本与源包字节不一致".into());
        }
        reopened.check_deleted_paths(deleted_paths)?;
        let report = reopened.verify_all();
        if report.ok_groups != self.group_count {
            return Err(report.group_error(self.group_count));
        }
        // The bytes and declared group bounds are identical. Any remaining issues
        // are already present in the source entry data.
        Ok(report.invalid_entries + report.bad_string_refs)
    }

    fn verify_saved(
        &self,
        path: &Path,
        expected_groups: usize,
        pools_rewritten: bool,
        deleted_paths: &[String],
    ) -> Result<usize, String> {
        let reopened = Self::open_with_encoding(path, EncodingChoice::Fixed(self.ansi_encoding))?;
        if !reopened.can_edit()
            || (self.supports_tree_ops() && !reopened.supports_tree_ops())
            || reopened.file_count != self.entries.len()
            || reopened.group_count != expected_groups
            || reopened.has_guard != self.has_guard
            || reopened.cipher != self.cipher
            || reopened.codepage != self.codepage
        {
            return Err("NKPI 头或目录结构未通过回读校验".into());
        }
        let (ansi_len, wide_len) = if pools_rewritten {
            (self.str_a.len(), self.str_w.len())
        } else {
            (self.base_str_a_len, self.base_str_w_len)
        };
        if self.str_a.get(..ansi_len) != Some(reopened.str_a.as_slice())
            || reopened.str_w.len() != wide_len
            || !self.str_w.matches_prefix(&reopened.str_w, wide_len)
        {
            return Err("NKPI 字符串池未通过回读校验".into());
        }
        // Appending strings can change how an existing pool ID resolves. Compare
        // paths whenever the pool or the workspace directory has changed.
        if pools_rewritten || self.structure_modified() {
            let mut expected_path = String::new();
            let mut saved_path = String::new();
            for index in 0..self.entries.len() {
                self.path_index.write_path(index, &mut expected_path);
                reopened.path_index.write_path(index, &mut saved_path);
                if saved_path != expected_path {
                    return Err(format!("NKPI 条目路径回读不一致: {expected_path}"));
                }
            }
        }
        reopened.check_deleted_paths(deleted_paths)?;
        let (report, mismatch) = reopened.verify_contents(Some(self));
        if report.ok_groups != expected_groups {
            return Err(report.group_error(expected_groups));
        }
        if let Some(index) = mismatch {
            return Err(format!(
                "NKPI 条目回读不一致: {}",
                self.path_index.path_string(index)
            ));
        }
        if report.invalid_entries != 0 || report.bad_string_refs != 0 {
            return Err(format!(
                "NKPI 回读校验有新增异常（条目 {}，字符串引用 {}）",
                report.invalid_entries, report.bad_string_refs
            ));
        }
        Ok(report.preserved_payload_issues)
    }

    fn check_deleted_paths(&self, deleted_paths: &[String]) -> Result<(), String> {
        if let Some(rm) = deleted_paths.iter().find(|p| self.find(p).is_some()) {
            return Err(format!("已删除的条目仍出现在输出 NKPI 封包中: {rm}"));
        }
        Ok(())
    }

    fn rebuild_group(
        &self,
        group: usize,
        entries: &mut [&NkpiEntry],
        metadata: &mut [u8],
        drop_gaps: bool,
    ) -> io::Result<Vec<u8>> {
        let original = self
            .get_chunk(group)
            .filter(|chunk| chunk.len() == self.groups[group].1)
            .ok_or_else(|| io::Error::other(format!("NKPI 第 {group} 组无法解压或长度不符")))?;
        entries.sort_unstable_by_key(|entry| (entry.data_offset, entry.data_size));
        let mut update_row = |entry: &NkpiEntry, offset, size| -> io::Result<()> {
            let row = entry.index * 24;
            metadata[row + 12..row + 16].copy_from_slice(&size_field(offset)?);
            metadata[row + 16..row + 20].copy_from_slice(&size_field(size)?);
            Ok(())
        };
        if entries
            .windows(2)
            .any(|pair| pair[0].data_offset + pair[0].data_size > pair[1].data_offset)
        {
            // Shared/overlapping byte ranges are preserved verbatim for all unedited entries
            // even when `drop_gaps` is true.
            let mut plain = original.to_vec();
            for entry in entries.iter() {
                if let Some(edit) = self.edits.get(&entry.index) {
                    update_row(entry, plain.len(), edit.len())?;
                    size_field(plain.len() + edit.len().max(1))?;
                    plain.extend_from_slice(edit);
                    if edit.is_empty() {
                        plain.push(0);
                    }
                } else {
                    update_row(entry, entry.data_offset, entry.data_size)?;
                }
            }
            return Ok(plain);
        }

        let mut plain = Vec::with_capacity(original.len());
        let mut cursor = 0;
        let mut last_offset = 0;
        for entry in entries.iter() {
            if !drop_gaps {
                plain.extend_from_slice(&original[cursor..entry.data_offset]);
            }
            last_offset = plain.len();
            cursor = entry.data_offset + entry.data_size;
            let bytes = self
                .edits
                .get(&entry.index)
                .map_or(&original[entry.data_offset..cursor], Vec::as_slice);
            update_row(entry, last_offset, bytes.len())?;
            size_field(last_offset + bytes.len())?;
            plain.extend_from_slice(bytes);
        }
        if !drop_gaps {
            plain.extend_from_slice(&original[cursor..]);
        }
        // Empty records still need an offset inside the group.
        if last_offset == plain.len() {
            plain.push(0);
        }
        size_field(plain.len())?;
        Ok(plain)
    }

    /// Verifies every group, entry range, and type-1 token string reference in parallel.
    pub(crate) fn verify_all(&self) -> NkpiVerification {
        self.verify_contents(None).0
    }

    fn verify_contents(&self, source: Option<&Self>) -> (NkpiVerification, Option<usize>) {
        let expanded_pool_source = source.filter(|source| {
            self.str_a.len() > source.base_str_a_len || self.str_w.len() > source.base_str_w_len
        });
        let mut by_group: Vec<Vec<usize>> = vec![Vec::new(); self.groups.len()];
        let mut new_entries = Vec::new();
        let mut invalid_entries = 0;
        for (ei, e) in self.entries.iter().enumerate() {
            if e.chunk_index == NEW_ENTRY_GROUP {
                new_entries.push(ei);
            } else if let Some(entries) = by_group.get_mut(e.chunk_index) {
                entries.push(ei);
            } else {
                invalid_entries += 1;
            }
        }

        let (mut report, mismatch) = by_group
            .into_par_iter()
            .enumerate()
            .map_init(
                || (Vec::new(), Decompress::new(true), Vec::new()),
                |(compressed, inflater, chunk), (group, rows)| {
                    let mut report = NkpiVerification::default();
                    if self
                        .decompress_chunk_into(group, compressed, inflater, chunk)
                        .is_none()
                    {
                        report.inflate_errors += 1;
                        return (report, None);
                    }
                    report.total_bytes += chunk.len() as u64;
                    if chunk.len() == self.groups[group].1 {
                        report.ok_groups += 1;
                    } else {
                        report.size_errors += 1;
                    }
                    if let Some(source) = source
                        && let Err(index) = self.compare_saved_group(source, group, chunk, &rows)
                    {
                        return (report, Some(index));
                    }
                    for index in rows {
                        let entry = &self.entries[index];
                        let end = entry.data_offset.saturating_add(entry.data_size);
                        let Some(original) = chunk.get(entry.data_offset..end) else {
                            report.invalid_entries += 1;
                            continue;
                        };
                        let bytes = self.edits.get(&index).map_or(original, Vec::as_slice);
                        let (invalid, bad_refs) = if let Some(source) = expanded_pool_source
                            && !source.edits.contains_key(&index)
                        {
                            // An out-of-range ID must not acquire a target in an untouched script.
                            let mut rebound = false;
                            let issues =
                                NkpiVerification::payload_issues(entry.data_type, bytes, |id| {
                                    if string_id_in_bounds(
                                        id,
                                        source.base_str_a_len,
                                        source.base_str_w_len,
                                    ) {
                                        return true;
                                    }
                                    let newly_valid = self.is_valid_string_id(id);
                                    rebound |= newly_valid;
                                    newly_valid
                                });
                            if rebound {
                                return (report, Some(index));
                            }
                            issues
                        } else {
                            NkpiVerification::payload_issues(entry.data_type, bytes, |id| {
                                self.is_valid_string_id(id)
                            })
                        };
                        let issues = usize::from(invalid) + bad_refs;
                        if issues > 0
                            && source.is_some_and(|source| !source.edits.contains_key(&index))
                        {
                            report.preserved_payload_issues += issues;
                        } else {
                            report.invalid_entries += usize::from(invalid);
                            report.bad_string_refs += bad_refs;
                        }
                    }
                    (report, None)
                },
            )
            .reduce(
                || (NkpiVerification::default(), None),
                |(left, a), (right, b)| (left.merge(right), a.into_iter().chain(b).min()),
            );
        report.invalid_entries += invalid_entries;
        for index in new_entries {
            let entry = &self.entries[index];
            let Some(bytes) = self.edits.get(&index) else {
                report.invalid_entries += 1;
                continue;
            };
            report.total_bytes += bytes.len() as u64;
            let (invalid, bad_refs) =
                NkpiVerification::payload_issues(entry.data_type, bytes, |id| {
                    self.is_valid_string_id(id)
                });
            report.invalid_entries += usize::from(invalid);
            report.bad_string_refs += bad_refs;
        }
        (report, mismatch)
    }

    // Reuse the decoded output for byte-identical solid groups. A rebuilt group
    // can draw from only one source group, so it needs at most one extra inflate.
    fn compare_saved_group(
        &self,
        source: &Self,
        group: usize,
        chunk: &[u8],
        rows: &[usize],
    ) -> Result<(), usize> {
        let source_group = rows.iter().find_map(|&index| {
            let entry = &source.entries[index];
            entry.original_index.map(|_| entry.chunk_index)
        });
        let same_compressed = source_group.is_some_and(|old_group| {
            self.groups[group].1 == source.groups[old_group].1
                && self
                    .compressed_range(group)
                    .zip(source.compressed_range(old_group))
                    .is_some_and(|(saved, original)| self.mmap[saved] == source.mmap[original])
        });
        let mut original_chunk = None;
        for &index in rows {
            let saved = &self.entries[index];
            let expected = &source.entries[index];
            let edit = source.edits.get(&index);
            if (saved.name_id, saved.dir_id, saved.data_type)
                != (expected.name_id, expected.dir_id, expected.data_type)
                || saved.data_size != edit.map_or(expected.data_size, Vec::len)
            {
                return Err(index);
            }
            let saved_range = saved.data_offset..saved.data_offset + saved.data_size;
            let expected_bytes = if let Some(edit) = edit {
                edit.as_slice()
            } else {
                if expected.original_index.is_none() || source_group != Some(expected.chunk_index) {
                    return Err(index);
                }
                if same_compressed && saved.data_offset == expected.data_offset {
                    continue;
                }
                let old_chunk = if same_compressed {
                    chunk
                } else {
                    original_chunk
                        .get_or_insert_with(|| {
                            source.decompress_chunk_uncached(expected.chunk_index)
                        })
                        .as_deref()
                        .ok_or(index)?
                };
                let original_range =
                    expected.data_offset..expected.data_offset + expected.data_size;
                old_chunk.get(original_range).ok_or(index)?
            };
            if chunk.get(saved_range) != Some(expected_bytes) {
                return Err(index);
            }
        }
        Ok(())
    }

    pub fn is_valid_string_id(&self, magic_offset: i32) -> bool {
        is_valid_pool_string_id(&self.str_a, &self.str_w, magic_offset)
    }

    pub(in crate::core::archive) fn entry_name(
        &self,
        path: &str,
        data: &[u8],
        data_type: Option<i32>,
        bulk: bool,
        cancel: SearchCancel<'_>,
    ) -> Option<String> {
        nkpi_entry_name(
            path,
            data,
            data_type,
            NamePools {
                ansi: &self.str_a,
                wide: &self.str_w,
                encoding: self.ansi_encoding,
                original_wide_len: self.base_str_w_len,
                cache: &self.name_tag_ids,
                cancel,
            },
            bulk,
            |id| self.resolve_string(id),
            &|id, key| {
                self.string_links_checked(cancel).ok()?.lookup_title(
                    id,
                    key,
                    |path| self.decode_str_checked(path, cancel),
                    |paths| self.scan_str_key_hashes_batch(paths, cancel),
                    cancel,
                )
            },
        )
    }

    pub(crate) fn path_index(&self) -> &CompactPathIndex {
        &self.path_index
    }

    pub(crate) fn path_index_arc(&self) -> Arc<CompactPathIndex> {
        Arc::clone(&self.path_index)
    }

    #[cfg(feature = "gui")]
    pub(crate) fn path_at(&self, row: usize) -> Option<String> {
        (row < self.path_index.row_count()).then(|| self.path_index.path_string(row))
    }

    pub(crate) fn lst_paths(&self) -> &BTreeSet<String> {
        self.lst_paths.get_or_init(|| {
            self.path_index
                .filter_paths_by_parts(|_, name| is_list_like_path(name))
                .into_iter()
                .collect()
        })
    }

    fn decode_str_file(&self, path: &str) -> Option<String> {
        self.decode_str_checked(path, Default::default())
    }

    fn decode_str_checked(&self, path: &str, cancel: SearchCancel<'_>) -> Option<String> {
        let entry = self.find(path)?;
        let decode = |raw: &[u8]| {
            decode_solid_str(
                path,
                raw,
                entry.data_type == 3,
                self.ansi_encoding,
                self.repairs_korean_text(),
                cancel,
            )
        };
        if let Some(bytes) = self.edits.get(&entry.index) {
            return decode(bytes);
        }
        let size = entry.data_size;
        if size == 0 {
            return None;
        }
        let start = entry.data_offset;
        let range = start..start.checked_add(size)?;
        // Oversized tables cannot share the interactive group cache. Avoid
        // copying them into an Arc and evicting the current working set.
        if size > SOLID_CACHE_BYTES {
            decode(
                self.decompress_chunk_uncached(entry.chunk_index)?
                    .get(range)?,
            )
        } else {
            decode(self.get_chunk(entry.chunk_index)?.get(range)?)
        }
    }

    pub(crate) fn string_links(&self) -> &LazyStringLinks {
        self.string_links_checked(Default::default())
            .expect("uncancellable link plan")
    }

    fn string_links_checked(&self, cancel: SearchCancel<'_>) -> Result<&LazyStringLinks, ()> {
        self.string_links.get_or_try_init(cancel, || {
            let mut pairs = Vec::new();
            for cand in STRING_LINK_LST_CANDIDATES {
                if let Some(entry) = self.find(cand) {
                    let raw = lcg::serial_read(|| self.read_data(entry));
                    let parsed = parse_nkpi_n_string_pairs(
                        &raw,
                        entry.data_type,
                        |idx| self.resolve_string(idx),
                        self.ansi_encoding,
                    );
                    if !parsed.is_empty() {
                        pairs = parsed;
                        break;
                    }
                }
            }
            let str_owned = self.path_index.string_table_paths(cancel)?;
            let str_paths: FxHashSet<&str> = str_owned.iter().map(String::as_str).collect();
            let plan = LazyStrPlan::build(pairs, &str_paths, self.ansi_encoding);
            Ok(LazyStringLinks::new_with_pin(
                plan,
                Arc::clone(&self.bulk_str_pins),
            ))
        })
    }

    pub(crate) fn pin_bulk_str_cache(&self) -> BulkStrCachePin {
        BulkStrCachePin::acquire(&self.bulk_str_pins)
    }

    pub(crate) fn has_string_links(&self) -> bool {
        !self.string_links().is_empty()
    }

    fn scan_str_key_hashes_batch(&self, paths: &[&str], cancel: SearchCancel<'_>) -> Vec<Vec<u64>> {
        let mut results = vec![Vec::new(); paths.len()];
        let mut by_group: FxHashMap<usize, Vec<StrScanJob<'_>>> = FxHashMap::default();
        for (&path, hashes) in paths.iter().zip(&mut results) {
            let Some(entry) = self.find(path) else {
                continue;
            };
            let is_utf16_type3 = entry.data_type == 3;
            if let Some(edited) = self.edits.get(&entry.index) {
                scan_str_raw_key_hashes(
                    path,
                    edited,
                    is_utf16_type3,
                    self.ansi_encoding,
                    hashes,
                    cancel,
                );
            } else {
                by_group
                    .entry(entry.chunk_index)
                    .or_default()
                    .push(StrScanJob {
                        path,
                        offset: entry.data_offset,
                        size: entry.data_size,
                        utf16: is_utf16_type3,
                        hashes,
                    });
            }
        }
        scan_str_groups(by_group, self.ansi_encoding, cancel, |group| {
            self.decompress_chunk_uncached(group)
        });
        results
    }

    pub(crate) fn lookup_string_link(&self, id: i32, key: &str) -> Option<String> {
        self.string_links().lookup_str_opt(
            id,
            key,
            |path| self.decode_str_file(path),
            |paths| self.scan_str_key_hashes_batch(paths, Default::default()),
        )
    }

    #[cfg(feature = "gui")]
    pub(crate) fn get_string_link_text(&self, id: i32, key: &str) -> String {
        self.string_links().get_str_text(
            id,
            key,
            |path| self.decode_str_file(path),
            |paths| self.scan_str_key_hashes_batch(paths, Default::default()),
        )
    }

    pub(crate) fn restore_string_budget(&self) {
        if let Some(links) = self.string_links.get() {
            links.restore_interactive_budget();
        }
    }

    pub(crate) fn trim_transient_caches(&self) {
        if let Some(links) = self.string_links.get() {
            links.trim_lru();
        }
        self.str_w.trim_cache();
        self.repaired_wide_cache.clear();
        self.chunk_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn resolve_string(&self, magic_offset: i32) -> String {
        if magic_offset >= 0 && (magic_offset & 1) == 1 {
            let byte_off = ((magic_offset as usize) >> 1) * 2;
            let raw = self.str_w.read_cstr(byte_off, false);
            if self.repairs_korean_text()
                && byte_off < (self.base_str_w_len & !1)
                && !raw.is_ascii()
                && raw.chars().any(|ch| matches!(ch, '\u{4e00}'..='\u{9fff}'))
                && let Some(text) =
                    self.repaired_wide_cache
                        .get_or_repair(&self.str_w, magic_offset, &raw)
            {
                return text;
            }
            return raw;
        }
        resolve_from_pools(&self.str_a, &self.str_w, magic_offset, self.ansi_encoding)
    }

    fn repairs_korean_text(&self) -> bool {
        self.encoding_auto && self.codepage == 936
    }

    fn repaired_ids(&self) -> Option<&[u32]> {
        self.repairs_korean_text().then(|| {
            self.repaired_ids
                .get_or_init(|| compute_repaired_ids(&self.str_w))
                .as_ref()
        })
    }

    pub(crate) fn set_encoding(&mut self, enc: TextEncoding) {
        self.ansi_encoding = enc;
        self.encoding_auto = false;
        self.string_links.take();
        self.name_tag_ids.take();
        self.lst_cache.take();
        self.repaired_wide_cache.clear();
        self.repaired_ids.take();
        self.intern_cache.clear();
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
    }

    pub(crate) fn repair_text_entry(&self, path: &str, text: &str) -> Option<String> {
        if self.repairs_korean_text() {
            repair_korean_string_table(path, text)
        } else {
            None
        }
    }

    pub fn pool_a(&self) -> &[u8] {
        &self.str_a
    }

    pub(crate) fn pool_w(&self) -> &WideStringPool {
        &self.str_w
    }

    /// Finds existing string-pool IDs for `(text, ignore_ascii_case)` queries.
    pub(crate) fn lookup_existing_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Option<i32>> {
        lookup_pool_string_ids(
            &self.str_a,
            &self.str_w,
            self.ansi_encoding,
            self.repaired_ids(),
            queries,
        )
    }

    /// Finds *all* string-pool IDs matching each `(text, ignore_ascii_case)` query in a single pass.
    pub(crate) fn lookup_all_matching_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Vec<i32>> {
        lookup_all_pool_string_ids(
            &self.str_a,
            &self.str_w,
            self.ansi_encoding,
            self.repaired_ids(),
            queries,
            true,
        )
    }

    /// Pre-seeds the lightweight `intern_cache` with string IDs already referenced by `bytes`
    /// so editing a script reuses its existing IDs without scanning the full string pool.
    pub(crate) fn prewarm_intern_from_script(&mut self, bytes: &[u8]) {
        let Some((_, tokens)) = split_token_stream(bytes) else {
            return;
        };
        let str_tokens = tokens
            .iter()
            .filter(|&&[op, ..]| matches!(op, 3..=8 | 10))
            .count();
        if self.intern_cache.len().saturating_add(str_tokens) > INTERN_CACHE_MAX {
            self.intern_cache.clear();
        }
        for &[op, b0, b1, b2, b3] in tokens {
            if !matches!(op, 3..=8 | 10) {
                continue;
            }
            let id = i32::from_le_bytes([b0, b1, b2, b3]);
            if self.is_valid_string_id(id) {
                let text = self.resolve_string(id);
                self.intern_cache.entry(text).or_insert(id);
            }
        }
    }

    /// Resolves `text` to an existing string-pool ID or appends it to the UTF-16LE wide pool.
    pub(crate) fn intern_string(&mut self, text: &str) -> Result<i32, String> {
        let repaired_ids = self.repairs_korean_text().then(|| {
            self.repaired_ids
                .get_or_init(|| compute_repaired_ids(&self.str_w))
                .as_ref()
        });
        intern_string_batch(
            &self.str_a,
            &mut self.str_w,
            self.ansi_encoding,
            repaired_ids,
            &mut self.intern_cache,
            &[text],
        )
        .map(|ids| ids[0])
        .map_err(|(_, msg)| msg)
    }

    /// Resolves a batch of unique strings in at most a single pool scan.
    pub(crate) fn intern_batch(&mut self, texts: &[&str]) -> Result<Vec<i32>, (usize, String)> {
        let repaired_ids = self.repairs_korean_text().then(|| {
            self.repaired_ids
                .get_or_init(|| compute_repaired_ids(&self.str_w))
                .as_ref()
        });
        intern_string_batch(
            &self.str_a,
            &mut self.str_w,
            self.ansi_encoding,
            repaired_ids,
            &mut self.intern_cache,
            texts,
        )
    }

    /// Runs `f` and rolls back any newly appended wide-pool strings afterwards.
    pub(crate) fn without_pool_changes<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let saved_len = self.str_w.len();
        let result = f(self);
        self.rollback_wide_pool(saved_len);
        result
    }

    pub(crate) fn rollback_wide_pool(&mut self, len: usize) {
        if len < self.str_w.len() {
            self.str_w.truncate(len);
            self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
            self.intern_cache.retain(|_, &mut id| {
                if id < 0 || (id & 1) == 0 {
                    true
                } else {
                    ((id as usize) & !1) < len
                }
            });
            self.path_pool_cache.retain(|_, &mut id| {
                if id < 0 || (id & 1) == 0 {
                    true
                } else {
                    ((id as usize) & !1) < len
                }
            });
        }
    }

    pub(crate) fn append_wide_pool_bytes(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            let old_len = self.str_w.len();
            self.str_w.append_raw_bytes(bytes);
            self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
            if old_len.is_multiple_of(2) {
                index_appended_wide_pool(&mut self.intern_cache, bytes, old_len);
            } else {
                self.intern_cache.clear();
            }
        }
    }
}

impl super::decompiler::NkpiMutablePool for NkpiArchive {
    fn is_valid_string_id(&self, id: i32) -> bool {
        NkpiArchive::is_valid_string_id(self, id)
    }

    fn intern_string(&mut self, text: &str) -> Result<i32, String> {
        NkpiArchive::intern_string(self, text)
    }

    fn intern_batch(&mut self, texts: &[&str]) -> Result<Vec<i32>, (usize, String)> {
        NkpiArchive::intern_batch(self, texts)
    }
}

impl NkpiArchive {
    fn has_referenced_new_strings(&self) -> bool {
        if self.str_w.len() <= self.base_str_w_len {
            return false;
        }
        self.edits.iter().any(|(&idx, bytes)| {
            self.entries.get(idx).is_some_and(|e| {
                e.data_type == 1 || (e.data_type == 0 && super::decompiler::is_nkpi_script(bytes))
            }) && script_references_wide_after(bytes, self.base_str_w_len)
        })
    }

    pub fn find(&self, path_lower: &str) -> Option<&NkpiEntry> {
        let row = self.path_index.find_row(path_lower)?;
        self.entries.get(row)
    }

    fn compressed_range(&self, index: usize) -> Option<std::ops::Range<usize>> {
        let &(curr_cs, _) = self.groups.get(index)?;
        let prev_cs = if index > 0 {
            self.groups[index - 1].0
        } else {
            0
        };
        let start = self.body_offset.checked_add(prev_cs)?;
        let end = self.body_offset.checked_add(curr_cs)?;
        (start < end && end <= self.mmap.len()).then_some(start..end)
    }

    pub(in crate::core::archive) fn decompress_chunk_uncached(
        &self,
        index: usize,
    ) -> Option<Vec<u8>> {
        let mut enc = self.mmap[self.compressed_range(index)?].to_vec();
        self.cipher.body(&mut enc);
        lcg::zlib_decompress_checked(&enc, self.groups[index].1).ok()
    }

    pub(in crate::core::archive) fn decompress_chunk_into(
        &self,
        index: usize,
        enc_buf: &mut Vec<u8>,
        decomp: &mut Decompress,
        out_buf: &mut Vec<u8>,
    ) -> Option<()> {
        let range = self.compressed_range(index)?;
        enc_buf.clear();
        enc_buf.extend_from_slice(&self.mmap[range]);
        self.cipher.body(enc_buf);
        lcg::zlib_decompress_checked_into(enc_buf, self.groups[index].1, decomp, out_buf).ok()
    }

    pub fn get_chunk(&self, index: usize) -> Option<Arc<[u8]>> {
        {
            let mut guard = self.chunk_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.get(index) {
                return Some(cached);
            }
        }
        let out: Arc<[u8]> = Arc::from(self.decompress_chunk_uncached(index)?);
        let mut guard = self.chunk_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(index, Arc::clone(&out));
        Some(out)
    }

    pub fn read_data(&self, entry: &NkpiEntry) -> Vec<u8> {
        if let Some(data) = self.edits.get(&entry.index) {
            return data.clone();
        }
        if entry.data_size == 0 {
            return Vec::new();
        }
        let Some(chunk) = self.get_chunk(entry.chunk_index) else {
            return Vec::new();
        };
        let end = entry.data_offset.saturating_add(entry.data_size);
        if end > chunk.len() {
            return Vec::new();
        }
        chunk[entry.data_offset..end].to_vec()
    }

    pub fn read_by_path(&self, path_lower: &str) -> Vec<u8> {
        self.find(path_lower)
            .map(|e| self.read_data(e))
            .unwrap_or_default()
    }

    pub fn search(
        &self,
        kind: SearchKind,
        keyword: &str,
        start_match: bool,
        max: usize,
    ) -> SearchOutcome {
        self.search_request(
            &SearchRequest {
                kind,
                keyword: keyword.into(),
                start_match,
                use_like: false,
                max,
            },
            SearchScope::default(),
        )
    }

    pub(crate) fn search_request(
        &self,
        query: &SearchRequest,
        scope: SearchScope<'_>,
    ) -> SearchOutcome {
        let mut group_list = Vec::new();
        if query.kind != SearchKind::Path || scope.needs_solid_names() {
            group_list.extend((0..self.groups.len()).map(|i| (i, Vec::new())));
            let mut added = Vec::new();
            let mut malformed = Vec::new();
            scope.visit_solid_candidates(&self.path_index, |idx| {
                let e = &self.entries[idx];
                if e.chunk_index == NEW_ENTRY_GROUP {
                    added.push(idx);
                } else if let Some((_, indices)) = group_list.get_mut(e.chunk_index) {
                    indices.push(idx);
                } else {
                    // Preserve malformed records so a scoped search can report
                    // an unreadable payload instead of a false complete result.
                    malformed.push(idx);
                }
            });
            group_list.retain(|(_, rows)| !rows.is_empty());
            if !malformed.is_empty() {
                group_list.push((self.groups.len(), malformed));
            }
            if !added.is_empty() {
                group_list.push((NEW_ENTRY_GROUP, added));
            }
        }

        let bulk_names = group_list.iter().map(|(_, rows)| rows.len()).sum::<usize>() >= 4096;
        search_nkpi_groups(
            query,
            |pm, scope| {
                scope.search_solid_paths(&self.path_index, pm, |idx| {
                    self.current_size(&self.entries[idx])
                })
            },
            |matcher| {
                let mut set = scan_ansi_pool(&self.str_a, matcher, self.ansi_encoding);
                set.extend(scan_wide_pool(&self.str_w, matcher, self.repaired_ids()));
                if query.kind == SearchKind::String {
                    let links = self.string_links();
                    if !links.is_empty() {
                        let (_, keys) = links.matching_str_keys(
                            &query.keyword,
                            query.start_match,
                            query.use_like,
                            |path| self.decode_str_file(path),
                        );
                        if !keys.is_empty() {
                            scan_link_keys_in_pools(
                                &self.str_a,
                                &self.str_w,
                                self.ansi_encoding,
                                self.repaired_ids(),
                                &keys,
                                &mut set,
                            );
                        }
                    }
                }
                set
            },
            &group_list,
            |ei, path| {
                self.path_index.write_path(ei, path);
                let e = &self.entries[ei];
                SolidEntryRef {
                    offset: e.data_offset,
                    size: self.current_size(e),
                    edited: self.edits.get(&ei).map(Vec::as_slice),
                    data_type: Some(e.data_type),
                }
            },
            |g| {
                if g == NEW_ENTRY_GROUP {
                    Some(Vec::new())
                } else {
                    self.decompress_chunk_uncached(g)
                }
            },
            |idx| self.resolve_string(idx),
            Some(&|id, key| self.lookup_string_link(id, key)),
            |path, data, data_type| {
                self.entry_name(
                    path,
                    data,
                    data_type,
                    bulk_names,
                    SearchCancel(scope.cancel),
                )
            },
            scope,
        )
    }
}

#[derive(Default)]
pub(crate) struct NkpiVerification {
    pub ok_groups: usize,
    pub inflate_errors: usize,
    pub size_errors: usize,
    pub invalid_entries: usize,
    pub bad_string_refs: usize,
    pub preserved_payload_issues: usize,
    pub total_bytes: u64,
}

impl NkpiVerification {
    pub(in crate::core::archive) fn payload_issues(
        data_type: i32,
        bytes: &[u8],
        is_valid_id: impl FnMut(i32) -> bool,
    ) -> (bool, usize) {
        match data_type {
            1 => (),
            0 if super::decompiler::is_nkpi_script(bytes) => (),
            0 | 2 | 3 => return (false, 0),
            4 => return (bytes.len() <= 4, 0),
            _ => return (true, 0),
        }
        let Some((_, tokens)) = split_token_stream(bytes) else {
            return (true, 0);
        };
        let (pairs_ok, bad_refs) = validate_nkpi_script_tokens(tokens, is_valid_id);
        (!pairs_ok, bad_refs)
    }

    fn group_error(&self, expected_groups: usize) -> String {
        format!(
            "NKPI 分组回读校验异常（通过 {}/{expected_groups}，解压失败 {}，长度不符 {}）",
            self.ok_groups, self.inflate_errors, self.size_errors
        )
    }

    pub(in crate::core::archive) fn merge(mut self, other: Self) -> Self {
        self.ok_groups += other.ok_groups;
        self.inflate_errors += other.inflate_errors;
        self.size_errors += other.size_errors;
        self.invalid_entries += other.invalid_entries;
        self.bad_string_refs += other.bad_string_refs;
        self.preserved_payload_issues += other.preserved_payload_issues;
        self.total_bytes += other.total_bytes;
        self
    }
}

/// Validates a 5-byte NKPI token stream for `op == 9` (`i64`) pairing and string-pool bounds
/// (`op` in `3..=8 | 10`). Returns `(pairs_ok, bad_string_ref_count)`.
pub(in crate::core::archive) fn validate_nkpi_script_tokens(
    tokens: &[[u8; 5]],
    mut is_valid_id: impl FnMut(i32) -> bool,
) -> (bool, usize) {
    let mut pairs_ok = true;
    let mut bad_refs = 0usize;
    let mut i = 0usize;
    while i < tokens.len() {
        let [op, id @ ..] = tokens[i];
        match op {
            3..=8 | 10 => {
                if !is_valid_id(i32::from_le_bytes(id)) {
                    bad_refs += 1;
                }
                i += 1;
            }
            9 => {
                if i + 1 < tokens.len() && tokens[i + 1][0] == 9 {
                    i += 2;
                } else {
                    pairs_ok = false;
                    i += 1;
                }
            }
            _ => {
                i += 1;
            }
        }
    }
    (pairs_ok, bad_refs)
}

/// Parses 110-generation `iNfO` dual string pools (`stAs` ANSI + `stWs` UTF-16LE) and codepage.
pub(in crate::core::archive) fn parse_info_string_pools(
    name_bytes: &[u8],
) -> Result<(u32, Vec<u8>, WideStringPool, bool), String> {
    if name_bytes.is_empty() {
        return Ok((0, Vec::new(), WideStringPool::empty(), true));
    }
    if name_bytes.len() < 24 {
        return Err("字符串池头部长度不足 24 字节".into());
    }
    let d0 = read_u32_le(name_bytes, 0);
    let d1 = read_u32_le(name_bytes, 4);
    let codepage = (d1 ^ XOR_INFO_STR_A).wrapping_add(d0 ^ XOR_INFO_STR_W);

    let comp_a = (read_u32_le(name_bytes, 8) ^ XOR_INFO_STR_A) as usize;
    let uncomp_a = ((comp_a as u32) ^ read_u32_le(name_bytes, 12)) as usize;
    let off_w = 16usize
        .checked_add(comp_a)
        .ok_or_else(|| "ANSI 字符串池长度溢出".to_owned())?;
    if off_w.saturating_add(8) > name_bytes.len() {
        return Err("ANSI 字符串池超出名称块边界".into());
    }
    let str_a = if comp_a > 0 {
        let plain = lcg::transform(
            &name_bytes[16..off_w],
            lcg::MAGIC_ALT,
            lcg::seed_from_key_alt("stAs"),
        );
        lcg::zlib_decompress(&plain, uncomp_a)
            .map_err(|e| format!("ANSI 字符串池 (stAs) 解压失败: {e}"))?
    } else {
        Vec::new()
    };

    let comp_w = (read_u32_le(name_bytes, off_w) ^ XOR_INFO_STR_W) as usize;
    let uncomp_w = ((comp_w as u32) ^ read_u32_le(name_bytes, off_w + 4)) as usize;
    let end_w = off_w
        .saturating_add(8)
        .checked_add(comp_w)
        .ok_or_else(|| "宽字符字符串池长度溢出".to_owned())?;
    if end_w > name_bytes.len() {
        return Err("宽字符字符串池超出名称块边界".into());
    }
    let str_w = if comp_w > 0 {
        let plain = lcg::transform(
            &name_bytes[off_w + 8..end_w],
            lcg::MAGIC_ALT,
            lcg::seed_from_key_alt("stWs"),
        );
        WideStringPool::from_zlib_stream(&plain, uncomp_w)
            .map_err(|e| format!("宽字符字符串池 (stWs) 解压失败: {e}"))?
    } else {
        WideStringPool::empty()
    };

    let pools_ok = end_w == name_bytes.len()
        && (comp_a == 0 || str_a.len() == uncomp_a)
        && (comp_w == 0 || str_w.len() == uncomp_w);
    Ok((codepage, str_a, str_w, pools_ok))
}

/// Validates an NKPI `HASH`/`HSrm` hash-stream structural layout in O(1) using LCG jump-ahead:
/// `4 + pair_count * 8 + 4 + sorted_count * 4 == hash_size`.
pub(in crate::core::archive) fn verify_hash_block_layout_with_seed<F>(
    hash_offset: usize,
    hash_size: usize,
    seed: u32,
    read_at: F,
) -> bool
where
    F: Fn(usize, usize) -> Result<Vec<u8>, String>,
{
    if hash_size == 0 {
        return true;
    }
    if hash_size < 8 || !hash_size.is_multiple_of(4) {
        return false;
    }
    let Ok(mut b0) = read_at(hash_offset, 4) else {
        return false;
    };
    if b0.len() != 4 {
        return false;
    }
    lcg::core_sequential(&mut b0, lcg::MAGIC_MAIN, seed);
    let pair_count = read_u32_le(&b0, 0) as usize;
    let Some(pos2) = pair_count.checked_mul(8).and_then(|n| n.checked_add(4)) else {
        return false;
    };
    if pos2.saturating_add(4) > hash_size {
        return false;
    }
    let Ok(mut b1) = read_at(hash_offset.saturating_add(pos2), 4) else {
        return false;
    };
    if b1.len() != 4 {
        return false;
    }
    let (mul, add) = lcg::lcg_jump(lcg::MAGIC_MAIN, ((pos2 / 4) as u64).saturating_mul(2));
    let state2 = lcg::apply_jump(seed, mul, add);
    lcg::core_sequential(&mut b1, lcg::MAGIC_MAIN, state2);
    let sorted_count = read_u32_le(&b1, 0) as usize;
    sorted_count
        .checked_mul(4)
        .and_then(|n| pos2.checked_add(4)?.checked_add(n))
        == Some(hash_size)
}

/// Validates 110-generation `HSrm` hash-stream structural layout in O(1) using LCG jump-ahead:
/// `4 + pair_count * 8 + 4 + sorted_count * 4 == hash_size`.
pub(in crate::core::archive) fn verify_hsrm_layout<F>(
    hash_offset: usize,
    hash_size: usize,
    read_at: F,
) -> bool
where
    F: Fn(usize, usize) -> Result<Vec<u8>, String>,
{
    verify_hash_block_layout_with_seed(
        hash_offset,
        hash_size,
        lcg::seed_from_key_alt("HSrm"),
        read_at,
    )
}

/// Resolves a string-pool ID to exact UTF-16 code units matching client `wcscmp` ordering.
fn resolve_pool_utf16(
    str_a: &[u8],
    str_w: &WideStringPool,
    id: i32,
    ansi_enc: TextEncoding,
) -> Vec<u16> {
    if id < 0 {
        return Vec::new();
    }
    let off = (id as usize) >> 1;
    if (id & 1) == 0 {
        if off >= str_a.len() {
            return Vec::new();
        }
        let tail = &str_a[off..];
        let end = memchr::memchr(0, tail).unwrap_or(tail.len());
        let bytes = &tail[..end];
        if bytes.is_ascii() {
            bytes.iter().copied().map(u16::from).collect()
        } else {
            ansi_enc.decode(bytes).encode_utf16().collect()
        }
    } else {
        let byte_off = off.saturating_mul(2);
        str_w.read_cstr(byte_off, false).encode_utf16().collect()
    }
}

/// Builds and encrypts an NKPI `HASH`/`HSrm` block matching client runtime lookup:
/// `[pair_count: u32][(name_id: i32, dir_id: i32)...][sorted_count: u32][sorted_ids: i32...]`.
///
/// Verified against a client loader and real archives:
/// - The client inserts `(name_id, dir_id)` pairs into an unordered hash set, so pair order is
///   not significant (duplicates are deduplicated here).
/// - `sorted_ids` are loaded into a vector in file order and must be unique, non-negative path
///   string IDs sorted by UTF-16 code units (`wcscmp` order).
pub(crate) fn build_nkpi_hash_block(
    records: &[(i32, i32)],
    str_a: &[u8],
    str_w: &WideStringPool,
    ansi_enc: TextEncoding,
    encrypt: impl FnOnce(&mut [u8]),
) -> io::Result<Vec<u8>> {
    // Client lookup treats the pairs as a set. Use a randomized hash for the packed
    // offsets, which can contain long, highly correlated sequences in large archives.
    let mut seen_pairs = std::collections::HashSet::with_capacity(records.len());
    let pairs: Vec<_> = records
        .iter()
        .copied()
        .filter(|pair| seen_pairs.insert(*pair))
        .collect();
    drop(seen_pairs);
    let ids = sorted_hash_ids(records, str_a, str_w, ansi_enc);

    let pair_count =
        u32::try_from(pairs.len()).map_err(|_| io::Error::other("NKPI 哈希表条目数超出上限"))?;
    let sorted_count =
        u32::try_from(ids.len()).map_err(|_| io::Error::other("NKPI 哈希表字符串数超出上限"))?;
    let mut out = Vec::with_capacity(8 + pairs.len() * 8 + ids.len() * 4);
    out.extend_from_slice(&pair_count.to_le_bytes());
    for (name_id, dir_id) in pairs {
        out.extend_from_slice(&name_id.to_le_bytes());
        out.extend_from_slice(&dir_id.to_le_bytes());
    }
    out.extend_from_slice(&sorted_count.to_le_bytes());
    for id in ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    encrypt(&mut out);
    Ok(out)
}

fn sorted_hash_ids(
    records: &[(i32, i32)],
    str_a: &[u8],
    str_w: &WideStringPool,
    ansi_enc: TextEncoding,
) -> Vec<i32> {
    let mut unique_ids = FxHashSet::default();
    for &(name_id, dir_id) in records {
        if name_id >= 0 {
            unique_ids.insert(name_id);
        }
        if dir_id >= 0 {
            unique_ids.insert(dir_id);
        }
    }
    // Resolve nearby offsets together so the block-compressed wide pool can reuse decoded blocks.
    let mut ids: Vec<_> = unique_ids.into_iter().collect();
    ids.par_sort_unstable();
    let mut keys: Vec<_> = ids
        .into_par_iter()
        .map(|id| (resolve_pool_utf16(str_a, str_w, id, ansi_enc), id))
        .collect();
    keys.par_sort_unstable();
    keys.into_iter().map(|(_, id)| id).collect()
}

fn parse_hash_ids(dec: &[u8]) -> Result<Vec<i32>, String> {
    if dec.len() < 8 {
        return Err(format!("哈希表长度不足: {} 字节", dec.len()));
    }
    let pair_count = read_u32_le(dec, 0) as usize;
    let sorted_count_offset = pair_count
        .checked_mul(8)
        .and_then(|n| n.checked_add(4))
        .ok_or_else(|| "哈希表条目数溢出".to_owned())?;
    let ids_start = sorted_count_offset
        .checked_add(4)
        .filter(|&end| end <= dec.len())
        .ok_or_else(|| "哈希表条目区越界".to_owned())?;
    let sorted_count = read_u32_le(dec, sorted_count_offset) as usize;
    let (ids, remainder) = dec[ids_start..].as_chunks::<4>();
    if ids.len() != sorted_count || !remainder.is_empty() {
        return Err("哈希表尾部长度不符".into());
    }
    ids.iter()
        .map(|&bytes| {
            let id = i32::from_le_bytes(bytes);
            if id < 0 {
                return Err(format!("哈希表排序索引包含负 ID: {id}"));
            }
            Ok(id)
        })
        .collect()
}

/// The client uses the pair table as a set. Only the order of shared string IDs
/// must match when rebuilding a hash block from the live directory.
pub(in crate::core::archive) fn verify_hash_id_order(
    mut original_hash: Vec<u8>,
    records: &[(i32, i32)],
    str_a: &[u8],
    str_w: &WideStringPool,
    ansi_enc: TextEncoding,
    seed: u32,
) -> Result<(), String> {
    lcg::core(&mut original_hash, lcg::MAGIC_MAIN, seed);
    let original_ids = parse_hash_ids(&original_hash)?;
    drop(original_hash);

    let rebuilt_ids = sorted_hash_ids(records, str_a, str_w, ansi_enc);
    str_w.trim_cache();
    if original_ids == rebuilt_ids {
        return Ok(());
    }
    let original_set: FxHashSet<_> = original_ids.iter().copied().collect();
    let rebuilt_set: FxHashSet<_> = rebuilt_ids.iter().copied().collect();
    let shared_original = original_ids
        .into_iter()
        .filter(|id| rebuilt_set.contains(id));
    let shared_rebuilt = rebuilt_ids
        .into_iter()
        .filter(|id| original_set.contains(id));
    if !shared_original.eq(shared_rebuilt) {
        return Err(
            "该封包目录哈希表的字符串排序规则与本工具不一致，已拒绝结构性保存（新增/删除/重命名条目）；仅修改已有条目不受影响"
                .into(),
        );
    }
    Ok(())
}

#[cfg(all(test, feature = "gui"))]
struct ParsedHashBlock {
    pairs: Vec<(i32, i32)>,
    ids: Vec<i32>,
}

#[cfg(all(test, feature = "gui"))]
fn parse_nkpi_hash_block(dec: &[u8]) -> Result<ParsedHashBlock, String> {
    let ids = parse_hash_ids(dec)?;
    let pair_count = read_u32_le(dec, 0) as usize;
    let pairs = dec[4..4 + pair_count * 8]
        .as_chunks::<8>()
        .0
        .iter()
        .map(|chunk| (read_u32_le(chunk, 0) as i32, read_u32_le(chunk, 4) as i32))
        .collect();
    Ok(ParsedHashBlock { pairs, ids })
}

#[cfg(all(test, feature = "gui"))]
pub(crate) fn diagnose_nkpi_hash_block(
    label: &str,
    raw_records: &[(i32, i32)],
    orig_encrypted: &[u8],
    str_a: &[u8],
    str_w: &WideStringPool,
    ansi_enc: TextEncoding,
    seed: u32,
) -> String {
    use std::fmt::Write as _;

    let mut orig_dec = orig_encrypted.to_vec();
    lcg::core(&mut orig_dec, lcg::MAGIC_MAIN, seed);
    let rebuilt_enc = build_nkpi_hash_block(raw_records, str_a, str_w, ansi_enc, |buf| {
        lcg::core(buf, lcg::MAGIC_MAIN, seed);
    })
    .expect("build_nkpi_hash_block");
    let mut reb_dec = rebuilt_enc;
    lcg::core(&mut reb_dec, lcg::MAGIC_MAIN, seed);

    let mut out = String::new();
    let _ = writeln!(
        out,
        "=== Hash Block Diagnostics: {label} ===\norig_len={} reb_len={} raw_records={}",
        orig_dec.len(),
        reb_dec.len(),
        raw_records.len()
    );
    let ParsedHashBlock {
        pairs: orig_pairs,
        ids: orig_ids,
    } = match parse_nkpi_hash_block(&orig_dec) {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(out, "parse orig failed: {e}");
            return out;
        }
    };
    let ParsedHashBlock {
        pairs: reb_pairs,
        ids: reb_ids,
    } = match parse_nkpi_hash_block(&reb_dec) {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(out, "parse reb failed: {e}");
            return out;
        }
    };
    let _ = writeln!(
        out,
        "orig: pairs={} ids={}\nreb:  pairs={} ids={}",
        orig_pairs.len(),
        orig_ids.len(),
        reb_pairs.len(),
        reb_ids.len()
    );

    let orig_pair_set: FxHashSet<(i32, i32)> = orig_pairs.iter().copied().collect();
    let reb_pair_set: FxHashSet<(i32, i32)> = reb_pairs.iter().copied().collect();
    let pairs_eq_set = orig_pair_set == reb_pair_set;
    let _ = writeln!(
        out,
        "[Pairs] eq_set={pairs_eq_set} orig_only={} reb_only={}",
        orig_pair_set.difference(&reb_pair_set).count(),
        reb_pair_set.difference(&orig_pair_set).count()
    );

    let ids_eq_seq = orig_ids == reb_ids;
    let orig_id_set: FxHashSet<i32> = orig_ids.iter().copied().collect();
    let reb_id_set: FxHashSet<i32> = reb_ids.iter().copied().collect();
    let ids_eq_set = orig_id_set == reb_id_set;
    let first_id_diff = orig_ids
        .iter()
        .zip(reb_ids.iter())
        .position(|(a, b)| a != b);
    let _ = writeln!(
        out,
        "[Sorted IDs] eq_seq={ids_eq_seq} eq_set={ids_eq_set} orig_only={} reb_only={}",
        orig_id_set.difference(&reb_id_set).count(),
        reb_id_set.difference(&orig_id_set).count()
    );
    let fmt_id = |id: i32| -> String {
        let kind = if id < 0 {
            "NEG"
        } else if (id & 1) == 0 {
            "A"
        } else {
            "W"
        };
        let u16s = resolve_pool_utf16(str_a, str_w, id, ansi_enc);
        let s = String::from_utf16_lossy(&u16s);
        format!("{id}({kind})={s:?}")
    };
    if let Some(idx) = first_id_diff {
        let lo = idx.saturating_sub(4);
        let hi_o = (idx + 5).min(orig_ids.len());
        let hi_r = (idx + 5).min(reb_ids.len());
        let _ = writeln!(out, "  first_id_diff={idx}:");
        for i in lo..hi_o.max(hi_r) {
            let o = orig_ids
                .get(i)
                .map(|&id| fmt_id(id))
                .unwrap_or_else(|| "<eof>".into());
            let r = reb_ids
                .get(i)
                .map(|&id| fmt_id(id))
                .unwrap_or_else(|| "<eof>".into());
            let marker = if i == idx { ">>>" } else { "   " };
            let _ = writeln!(out, "  {marker} [{i}] orig={o} | reb={r}");
        }
    }
    if !pairs_eq_set {
        let _ = writeln!(out, "[orig_only_pairs (up to 10)]:");
        for &(n, d) in orig_pairs
            .iter()
            .filter(|p| !reb_pair_set.contains(p))
            .take(10)
        {
            let _ = writeln!(out, "  (name={}, dir={})", fmt_id(n), fmt_id(d));
        }
        let _ = writeln!(out, "[reb_only_pairs (up to 10)]:");
        for &(n, d) in reb_pairs
            .iter()
            .filter(|p| !orig_pair_set.contains(p))
            .take(10)
        {
            let _ = writeln!(out, "  (name={}, dir={})", fmt_id(n), fmt_id(d));
        }
    }
    if !ids_eq_set {
        let _ = writeln!(out, "[orig_only_ids (up to 10)]:");
        for &id in orig_ids
            .iter()
            .filter(|id| !reb_id_set.contains(id))
            .take(10)
        {
            let _ = writeln!(out, "  {}", fmt_id(id));
        }
        let _ = writeln!(out, "[reb_only_ids (up to 10)]:");
        for &id in reb_ids
            .iter()
            .filter(|id| !orig_id_set.contains(id))
            .take(10)
        {
            let _ = writeln!(out, "  {}", fmt_id(id));
        }
    }
    out
}

/// Returns whether `text` round-trips losslessly through `ansi_enc` without embedded NUL bytes.
pub(in crate::core::archive) fn ansi_representable(ansi_enc: TextEncoding, text: &str) -> bool {
    let encoded = ansi_enc.encode(text);
    !encoded.contains(&0) && ansi_enc.decode(&encoded) == text
}

/// Interns a directory or filename component into `str_a` (preferred, matching client convention)
/// or `str_w` (fallback for characters outside `ansi_enc`), reusing any existing matching ID.
pub(in crate::core::archive) fn intern_path_component(
    str_a: &mut Vec<u8>,
    str_w: &mut WideStringPool,
    ansi_enc: TextEncoding,
    cache: &mut FxHashMap<String, i32>,
    text: &str,
) -> Result<i32, String> {
    if cache.is_empty() && !str_a.is_empty() {
        let mut pos = 0usize;
        while pos < str_a.len() {
            let end = memchr::memchr(0, &str_a[pos..]).map_or(str_a.len(), |rel| pos + rel);
            if end > pos
                && let Ok(id) = i32::try_from(pos.saturating_mul(2))
            {
                let decoded = ansi_enc.decode(&str_a[pos..end]);
                cache.entry(decoded).or_insert(id);
            }
            pos = end.saturating_add(1);
        }
    }
    if let Some(&id) = cache.get(text) {
        return Ok(id);
    }
    if ansi_representable(ansi_enc, text) {
        let encoded = ansi_enc.encode(text);
        if !str_a.is_empty() && !str_a.ends_with(&[0]) {
            str_a.push(0);
        }
        let off = str_a.len();
        let id = off
            .checked_mul(2)
            .and_then(|v| i32::try_from(v).ok())
            .ok_or_else(|| "NKPI ANSI 字符串池偏移超出上限".to_owned())?;
        str_a.extend_from_slice(&encoded);
        str_a.push(0);
        cache.insert(text.to_owned(), id);
        return Ok(id);
    }
    // Fallback to wide pool for non-codepage Unicode path components.
    if let Some(existing) = lookup_pool_string_ids(&[], str_w, ansi_enc, None, &[(text, false)])[0]
    {
        cache.insert(text.to_owned(), existing);
        return Ok(existing);
    }
    let id = str_w.append_string(text)?;
    cache.insert(text.to_owned(), id);
    Ok(id)
}

/// Infers the NKPI `data_type` for raw bytes being inserted as a brand-new entry.
pub(in crate::core::archive) fn infer_nkpi_data_type(
    _path: &str,
    bytes: &[u8],
    allow_type4: bool,
    check_script: impl Fn(&[u8]) -> bool,
) -> u32 {
    if bytes.starts_with(&[0xFF, 0xFE]) && !encoding_rs::UTF_16LE.decode_with_bom_removal(bytes).1 {
        return 3;
    }
    if super::decompiler::is_nkpi_script(bytes) && check_script(bytes) {
        return 1;
    }
    if allow_type4 && bytes.len() > 4 {
        return 4;
    }
    0
}

pub(in crate::core::archive) fn parse_nkpi_n_string_pairs(
    raw: &[u8],
    data_type: i32,
    resolve: impl Fn(i32) -> String,
    ansi_enc: TextEncoding,
) -> Vec<(i32, String)> {
    if raw.is_empty() {
        return Vec::new();
    }
    if data_type == 3 {
        let (text, _) = encoding_rs::UTF_16LE.decode_with_bom_removal(raw);
        return parse_text_n_string_lst(text.trim_end_matches('\0'));
    }
    if let Some((_, tokens)) = split_token_stream(raw) {
        let mut out = Vec::new();
        let mut i = 0usize;
        while i + 1 < tokens.len() {
            let [op0, b0 @ ..] = tokens[i];
            let [op1, b1 @ ..] = tokens[i + 1];
            if matches!(op0, 0 | 1) && matches!(op1, 5..=8) {
                let id = i32::from_le_bytes(b0);
                let name = resolve(i32::from_le_bytes(b1));
                if !name.is_empty() {
                    out.push((id, name));
                }
                i += 2;
                continue;
            }
            i += 1;
        }
        if !out.is_empty() {
            return out;
        }
    }
    let codec = TextCodec {
        base: ansi_enc,
        comment: ansi_enc,
    };
    parse_text_n_string_lst(&decode_text_fast("n_string.lst", raw, codec))
}

pub(in crate::core::archive) fn scan_link_keys_in_pools(
    str_a: &[u8],
    str_w: &WideStringPool,
    ansi_enc: TextEncoding,
    repaired_ids: Option<&[u32]>,
    keys: &HashSet<String>,
    out: &mut HashSet<i32>,
) {
    let mut offset = 0usize;
    for entry in str_a.split_inclusive(|&byte| byte == 0) {
        let Some(id) = i32::try_from(offset.saturating_mul(2)).ok() else {
            break;
        };
        offset += entry.len();
        let raw = entry.strip_suffix(&[0]).unwrap_or(entry);
        if raw.len() < 5 || raw[0] != b'<' || *raw.last().unwrap() != b'>' {
            continue;
        }
        let text = if raw.is_ascii() {
            std::borrow::Cow::Borrowed(std::str::from_utf8(raw).unwrap())
        } else {
            std::borrow::Cow::Owned(ansi_enc.decode(raw))
        };
        if let Some((_, key)) = parse_string_link(&text)
            && keys.contains(key)
        {
            out.insert(id);
        }
    }
    for_each_wide_pool_text(str_w, repaired_ids, true, |id, text| {
        let b = text.as_bytes();
        if b.len() >= 5
            && b[0] == b'<'
            && *b.last().unwrap() == b'>'
            && let Some((_, key)) = parse_string_link(text)
            && keys.contains(key)
        {
            out.insert(id);
        }
        true
    });
}

pub(in crate::core::archive) fn is_valid_pool_string_id(
    str_a: &[u8],
    str_w: &WideStringPool,
    magic_offset: i32,
) -> bool {
    string_id_in_bounds(magic_offset, str_a.len(), str_w.len())
}

pub(in crate::core::archive) fn string_id_in_bounds(
    magic_offset: i32,
    ansi_len: usize,
    wide_len: usize,
) -> bool {
    if magic_offset < 0 {
        return false;
    }
    let mo = magic_offset as usize;
    if (mo & 1) != 0 {
        (mo & !1) + 2 <= wide_len
    } else {
        mo >> 1 < ansi_len
    }
}

pub(in crate::core::archive) fn index_appended_wide_pool(
    map: &mut FxHashMap<String, i32>,
    appended: &[u8],
    base_offset: usize,
) {
    let Ok(base_i32) = i32::try_from(base_offset) else {
        return;
    };
    let added = super::decompiler::wide_strings(appended).count();
    if map.len().saturating_add(added) > INTERN_CACHE_MAX {
        map.clear();
    }
    for (rel_id, units) in super::decompiler::wide_strings(appended) {
        let Some(abs_id) = base_i32.checked_add(rel_id) else {
            break;
        };
        let text = encoding_rs::UTF_16LE
            .decode_without_bom_handling(units.as_flattened())
            .0
            .into_owned();
        map.entry(text).or_insert(abs_id);
    }
}

/// Resolves a slice of candidate strings against `intern_cache`, `str_a`, and `str_w` in at most
/// a single scan of the string pools, appending missing strings to `str_w` in first-appearance order.
pub(in crate::core::archive) fn intern_string_batch(
    str_a: &[u8],
    str_w: &mut WideStringPool,
    ansi_encoding: TextEncoding,
    repaired_ids: Option<&[u32]>,
    intern_cache: &mut FxHashMap<String, i32>,
    texts: &[&str],
) -> Result<Vec<i32>, (usize, String)> {
    let mut results: Vec<Option<i32>> = vec![None; texts.len()];
    let mut misses: Vec<(usize, &str)> = Vec::new();
    let mut miss_queries: Vec<(&str, bool)> = Vec::new();
    let mut seen_miss: FxHashMap<&str, usize> = FxHashMap::default();
    let mut dup_misses: Vec<(usize, usize)> = Vec::new();

    for (idx, &text) in texts.iter().enumerate() {
        if let Some(&id) = intern_cache.get(text) {
            results[idx] = Some(id);
        } else if let Some(&first_miss_idx) = seen_miss.get(text) {
            dup_misses.push((idx, first_miss_idx));
        } else {
            let miss_pos = misses.len();
            seen_miss.insert(text, miss_pos);
            misses.push((idx, text));
            miss_queries.push((text, false));
        }
    }

    if !miss_queries.is_empty() {
        let found =
            lookup_pool_string_ids(str_a, str_w, ansi_encoding, repaired_ids, &miss_queries);
        if intern_cache.len().saturating_add(misses.len()) > INTERN_CACHE_MAX {
            intern_cache.clear();
        }
        let mut resolved_miss_ids = Vec::with_capacity(misses.len());
        for ((orig_idx, text), existing) in misses.into_iter().zip(found) {
            let id = match existing {
                Some(id) => id,
                None => str_w.append_string(text).map_err(|e| (orig_idx, e))?,
            };
            intern_cache.insert(text.to_owned(), id);
            results[orig_idx] = Some(id);
            resolved_miss_ids.push(id);
        }
        for (orig_idx, first_miss_idx) in dup_misses {
            results[orig_idx] = Some(resolved_miss_ids[first_miss_idx]);
        }
    }

    Ok(results.into_iter().map(Option::unwrap).collect())
}

pub(in crate::core::archive) fn lookup_pool_string_ids(
    str_a: &[u8],
    str_w: &WideStringPool,
    ansi_encoding: TextEncoding,
    repaired_ids: Option<&[u32]>,
    queries: &[(&str, bool)],
) -> Vec<Option<i32>> {
    use std::borrow::Cow;
    let mut found: Vec<Option<i32>> = vec![None; queries.len()];
    let mut remaining = queries.len();
    if remaining == 0 {
        return found;
    }
    let wants_empty = queries.iter().any(|(q, _)| q.is_empty());
    let check = |id: i32, text: &str, found: &mut [Option<i32>], remaining: &mut usize| {
        for (slot, &(needle, ignore_case)) in found.iter_mut().zip(queries) {
            if slot.is_some() {
                continue;
            }
            let matched = if ignore_case {
                text.eq_ignore_ascii_case(needle)
            } else {
                text == needle
            };
            if matched {
                *slot = Some(id);
                *remaining -= 1;
            }
        }
    };
    let mut offset = 0usize;
    for entry in str_a.split_inclusive(|&byte| byte == 0) {
        let Some(id) = i32::try_from(offset.saturating_mul(2)).ok() else {
            break;
        };
        offset += entry.len();
        let raw = entry.strip_suffix(&[0]).unwrap_or(entry);
        if raw.is_empty() && !wants_empty {
            continue;
        }
        let text = if raw.is_ascii() {
            Cow::Borrowed(std::str::from_utf8(raw).unwrap())
        } else {
            Cow::Owned(ansi_encoding.decode(raw))
        };
        check(id, &text, &mut found, &mut remaining);
        if remaining == 0 {
            return found;
        }
    }
    if queries.iter().all(|(q, _)| q.is_ascii()) {
        // Pure-ASCII queries can never match repaired Hangul; scan wide pool in parallel.
        let wide_hits = str_w.lookup_all_ascii_ids(queries, true);
        for (slot, hits) in found.iter_mut().zip(wide_hits) {
            if slot.is_none()
                && let Some(&first) = hits.first()
            {
                *slot = Some(first);
            }
        }
        return found;
    }
    for_each_wide_pool_text(str_w, repaired_ids, true, |id, text| {
        if !text.is_empty() || wants_empty {
            check(id, text, &mut found, &mut remaining);
        }
        remaining > 0
    });
    found
}

pub(in crate::core::archive) fn is_list_like_path(path: &str) -> bool {
    if path.ends_with(".lst") {
        return true;
    }
    let bytes = path.as_bytes();
    bytes.len() >= 8
        && &bytes[bytes.len() - 8..bytes.len() - 3] == b".lst."
        && bytes[bytes.len() - 3..].iter().all(u8::is_ascii_lowercase)
}

pub(in crate::core::archive) fn lookup_all_pool_string_ids(
    str_a: &[u8],
    str_w: &WideStringPool,
    ansi_encoding: TextEncoding,
    repaired_ids: Option<&[u32]>,
    queries: &[(&str, bool)],
    parallel: bool,
) -> Vec<Vec<i32>> {
    use std::borrow::Cow;
    let mut out: Vec<Vec<i32>> = vec![Vec::new(); queries.len()];
    if queries.is_empty() {
        return out;
    }
    let wants_empty = queries.iter().any(|(q, _)| q.is_empty());
    let ascii_only = queries.iter().all(|(q, _)| q.is_ascii());
    let check = |id: i32, text: &str, out: &mut [Vec<i32>]| {
        for (slot, &(needle, ignore_case)) in out.iter_mut().zip(queries) {
            let matched = if ignore_case {
                text.eq_ignore_ascii_case(needle)
            } else {
                text == needle
            };
            if matched {
                slot.push(id);
            }
        }
    };
    let mut offset = 0usize;
    for entry in str_a.split_inclusive(|&byte| byte == 0) {
        let Some(id) = i32::try_from(offset.saturating_mul(2)).ok() else {
            break;
        };
        offset += entry.len();
        let raw = entry.strip_suffix(&[0]).unwrap_or(entry);
        if raw.is_empty() && !wants_empty {
            continue;
        }
        let text = if raw.is_ascii() {
            Cow::Borrowed(std::str::from_utf8(raw).unwrap())
        } else if ascii_only {
            continue;
        } else {
            Cow::Owned(ansi_encoding.decode(raw))
        };
        check(id, &text, &mut out);
    }
    if ascii_only {
        // Pure-ASCII queries never trigger Korean text repair.
        let wide_hits = str_w.lookup_all_ascii_ids(queries, parallel);
        for (slot, hits) in out.iter_mut().zip(wide_hits) {
            slot.extend(hits);
        }
        return out;
    }
    for_each_wide_pool_text(str_w, repaired_ids, true, |id, text| {
        if !text.is_empty() || wants_empty {
            check(id, text, &mut out);
        }
        true
    });
    out
}

#[derive(Default)]
pub(in crate::core::archive) struct NameTagIds {
    name: Vec<i32>,
    alternate: Vec<i32>,
    map_name: Vec<i32>,
}

impl NameTagIds {
    // A token may point at a suffix of a longer pool string. Index that exact
    // offset once, without decoding the pool again for every non-title tag.
    fn record(&mut self, id: i32, entry: WideEntry<'_>) {
        let len = match entry {
            WideEntry::Ascii(bytes) if bytes.last() == Some(&b']') => bytes.len(),
            WideEntry::Wide(units) if units.last() == Some(&[b']', 0]) => units.len(),
            _ => return,
        };
        for (tag, ids) in [
            ("[name]", &mut self.name),
            ("[name2]", &mut self.alternate),
            ("[map name]", &mut self.map_name),
        ] {
            let Some(start) = len.checked_sub(tag.len()) else {
                continue;
            };
            let matches = match entry {
                WideEntry::Ascii(bytes) => bytes[start..].eq_ignore_ascii_case(tag.as_bytes()),
                WideEntry::Wide(units) => units[start..]
                    .iter()
                    .zip(tag.as_bytes())
                    .all(|(&[lo, hi], byte)| hi == 0 && lo.eq_ignore_ascii_case(byte)),
            };
            if matches {
                if let Ok(offset) = i32::try_from(id as usize + start * 2) {
                    ids.push(offset);
                }
                break;
            }
        }
    }

    fn read(ansi: &[u8], wide: &WideStringPool, cancel: SearchCancel<'_>) -> Result<Self, ()> {
        let mut tags = Self::default();
        // Only a closing bracket followed by NUL (or EOF) can finish a tag.
        // Keep the look-behind across chunk boundaries for suffix offsets.
        const CHUNK: usize = 64 * 1024;
        for (chunk, bytes) in ansi.chunks(CHUNK).enumerate() {
            cancel.check()?;
            for pos in memchr::memchr_iter(b']', bytes) {
                let end = chunk * CHUNK + pos + 1;
                if ansi.get(end).is_some_and(|&next| next != 0) {
                    continue;
                }
                let start = end.saturating_sub(b"[map name]".len());
                if let Ok(id) = i32::try_from(start * 2) {
                    tags.record(id, WideEntry::Ascii(&ansi[start..end]));
                }
            }
        }
        // Do not cache mutable tail IDs: undo can reuse them for different tags.
        wide.for_each_entry(false, |id, entry| {
            tags.record(id, entry);
            !cancel.is_cancelled()
        });
        cancel.check()?;
        Ok(tags)
    }

    fn appended(id: i32, original_wide_len: usize) -> bool {
        id > 0 && id & 1 == 1 && (id as usize & !1) >= original_wide_len
    }
}

pub(in crate::core::archive) struct NamePools<'a> {
    pub ansi: &'a [u8],
    pub wide: &'a WideStringPool,
    pub encoding: TextEncoding,
    pub original_wide_len: usize,
    pub cache: &'a RetryCache<NameTagIds>,
    pub cancel: SearchCancel<'a>,
}

impl NamePools<'_> {
    fn tag_at(
        &self,
        id: i32,
        map: bool,
        alternate: bool,
        tags: Option<&NameTagIds>,
    ) -> Option<bool> {
        if id < 0 {
            return None;
        }
        if let Some(tags) = tags
            && !NameTagIds::appended(id, self.original_wide_len & !1)
        {
            if map && tags.map_name.contains(&id) {
                return Some(true);
            }
            if tags.name.contains(&id) {
                return Some(!map);
            }
            return (alternate && tags.alternate.contains(&id)).then_some(false);
        }
        let tag = resolve_from_pools(self.ansi, self.wide, id, self.encoding);
        if map && tag.eq_ignore_ascii_case("[map name]") {
            return Some(true);
        }
        if tag.eq_ignore_ascii_case("[name]") {
            return Some(!map);
        }
        (alternate && tag.eq_ignore_ascii_case("[name2]")).then_some(false)
    }
}

/// Large UTF-16 tables can outlive a cancelled search. Decode into the final
/// string incrementally so no second full-size copy is needed for trimming.
pub(in crate::core::archive) fn decode_solid_str(
    path: &str,
    raw: &[u8],
    utf16: bool,
    encoding: TextEncoding,
    repair: bool,
    cancel: SearchCancel<'_>,
) -> Option<String> {
    cancel.check().ok()?;
    if raw.is_empty() {
        return None;
    }
    if !utf16 {
        return Some(decode_text_fast(
            path,
            raw,
            TextCodec {
                base: encoding,
                comment: encoding,
            },
        ));
    }
    let mut decoder = encoding_rs::UTF_16LE.new_decoder_with_bom_removal();
    let mut text = String::with_capacity(raw.len());
    let mut invalid = false;
    let mut chunks = raw.chunks(256 * 1024).peekable();
    while let Some(chunk) = chunks.next() {
        cancel.check().ok()?;
        text.reserve(decoder.max_utf8_buffer_length(chunk.len())?);
        let (result, _, malformed) =
            decoder.decode_to_string(chunk, &mut text, chunks.peek().is_none());
        debug_assert_eq!(result, encoding_rs::CoderResult::InputEmpty);
        invalid |= malformed;
    }
    text.truncate(text.trim_end_matches('\0').len());
    if !invalid
        && repair
        && let Some(repaired) = repair_table_checked(path, &text, cancel)
    {
        return Some(repaired);
    }
    cancel.check().ok()?;
    Some(text)
}

pub(in crate::core::archive) fn nkpi_entry_name(
    path: &str,
    data: &[u8],
    data_type: Option<i32>,
    pools: NamePools<'_>,
    bulk: bool,
    resolve: impl Fn(i32) -> String,
    resolve_link: SyncLinkResolver<'_>,
) -> Option<String> {
    let map = path.ends_with(".map");
    let alternate = crate::core::archive::script_name::supports_alternate_title(path);
    if matches!(data_type, Some(2..=4)) {
        if (map || alternate)
            && data_type == Some(3)
            && data.len() <= crate::core::catalog::dict::MAX_PLAIN_TEXT_BYTES
        {
            let (text, invalid) = encoding_rs::UTF_16LE.decode_with_bom_removal(data);
            if !invalid {
                return crate::core::archive::script_name::extract_text_script_name(
                    path,
                    text.trim_end_matches('\0'),
                    resolve_link,
                );
            }
        }
        return None;
    }
    let tokens = super::decompiler::name_tokens(data)?;
    let tags = if bulk {
        Some(
            pools
                .cache
                .get_or_try_init(pools.cancel, || {
                    NameTagIds::read(pools.ansi, pools.wide, pools.cancel)
                })
                .ok()?,
        )
    } else {
        pools.cache.get()
    };
    extract_nkpi_name_matching(tokens, &resolve, Some(resolve_link), !map, |id| {
        pools.tag_at(id, map, alternate, tags)
    })
}

pub(in crate::core::archive) fn script_references_wide_after(
    bytes: &[u8],
    base_str_w_len: usize,
) -> bool {
    let Some((_, tokens)) = split_token_stream(bytes) else {
        return false;
    };
    tokens.iter().any(|&[op, b0, b1, b2, b3]| {
        if !matches!(op, 3..=8 | 10) {
            return false;
        }
        let id = i32::from_le_bytes([b0, b1, b2, b3]);
        if id < 0 || (id & 1) == 0 {
            return false;
        }
        let start = ((id as usize) >> 1) * 2;
        start >= base_str_w_len
    })
}

pub(in crate::core::archive) fn encode_info_string_pools(
    orig_name_bytes: &[u8],
    codepage: u32,
    str_a: &[u8],
    str_w: &WideStringPool,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    // Reuse original [0..16 + comp_a] verbatim only when str_a length is unchanged.
    let reused_a = if orig_name_bytes.len() >= 16 {
        let comp_a = (read_u32_le(orig_name_bytes, 8) ^ XOR_INFO_STR_A) as usize;
        let uncomp_a = ((comp_a as u32) ^ read_u32_le(orig_name_bytes, 12)) as usize;
        let off_w = 16usize.saturating_add(comp_a);
        if uncomp_a == str_a.len()
            && (comp_a > 0 || str_a.is_empty())
            && off_w <= orig_name_bytes.len()
        {
            out.extend_from_slice(&orig_name_bytes[..off_w]);
            true
        } else {
            false
        }
    } else {
        false
    };
    if !reused_a {
        let (d0, d1) = if orig_name_bytes.len() >= 8 {
            (
                read_u32_le(orig_name_bytes, 0),
                read_u32_le(orig_name_bytes, 4),
            )
        } else {
            let d0 = XOR_INFO_STR_W;
            let d1 = codepage ^ XOR_INFO_STR_A;
            (d0, d1)
        };
        let comp_a = if str_a.is_empty() {
            Vec::new()
        } else {
            let mut enc_a = ZlibEncoder::new(Vec::new(), Compression::default());
            enc_a.write_all(str_a)?;
            let mut comp_a = enc_a.finish()?;
            lcg::core(&mut comp_a, lcg::MAGIC_ALT, lcg::seed_from_key_alt("stAs"));
            comp_a
        };
        let comp_a_u32 = u32::try_from(comp_a.len())
            .map_err(|_| io::Error::other("ANSI 字符串池压缩长度溢出"))?;
        let uncomp_a_u32 =
            u32::try_from(str_a.len()).map_err(|_| io::Error::other("ANSI 字符串池长度溢出"))?;
        out.extend_from_slice(&d0.to_le_bytes());
        out.extend_from_slice(&d1.to_le_bytes());
        out.extend_from_slice(&(comp_a_u32 ^ XOR_INFO_STR_A).to_le_bytes());
        out.extend_from_slice(&(comp_a_u32 ^ uncomp_a_u32).to_le_bytes());
        out.extend_from_slice(&comp_a);
    }

    if orig_name_bytes.len() >= 24 {
        let comp_a = (read_u32_le(orig_name_bytes, 8) ^ XOR_INFO_STR_A) as usize;
        let off_w = 16usize.saturating_add(comp_a);
        if let Some(wide) = orig_name_bytes.get(off_w..).filter(|wide| wide.len() >= 8) {
            let comp_w = read_u32_le(wide, 0) ^ XOR_INFO_STR_W;
            let uncomp_w = comp_w ^ read_u32_le(wide, 4);
            if wide.len() - 8 == comp_w as usize && str_w.len() == uncomp_w as usize {
                out.extend_from_slice(wide);
                return Ok(out);
            }
        }
    }
    let mut enc_w = ZlibEncoder::new(Vec::new(), Compression::default());
    str_w.write_all_to(&mut enc_w)?;
    let mut comp_w = enc_w.finish()?;
    lcg::core(&mut comp_w, lcg::MAGIC_ALT, lcg::seed_from_key_alt("stWs"));
    let comp_w_u32 =
        u32::try_from(comp_w.len()).map_err(|_| io::Error::other("宽字符字符串池压缩长度溢出"))?;
    let uncomp_w_u32 =
        u32::try_from(str_w.len()).map_err(|_| io::Error::other("宽字符字符串池长度溢出"))?;
    out.extend_from_slice(&(comp_w_u32 ^ XOR_INFO_STR_W).to_le_bytes());
    out.extend_from_slice(&(comp_w_u32 ^ uncomp_w_u32).to_le_bytes());
    out.extend_from_slice(&comp_w);
    Ok(out)
}

fn encode_dsb_string_pools(
    orig_name_bytes: &[u8],
    codepage: u32,
    str_a: &[u8],
    str_w: &WideStringPool,
    cipher: Cipher,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut orig_had_w = false;
    let reused_a = if orig_name_bytes.len() >= 16 {
        let cnt1 = read_u32_le(orig_name_bytes, 8);
        let enc_size = (cnt1 ^ XOR_STR_A) as usize;
        let uncomp_a = ((enc_size as u32) ^ read_u32_le(orig_name_bytes, 12)) as usize;
        let off_w = 16usize.saturating_add(enc_size);
        orig_had_w = off_w < orig_name_bytes.len();
        if uncomp_a == str_a.len()
            && (enc_size > 0 || str_a.is_empty())
            && off_w <= orig_name_bytes.len()
        {
            out.extend_from_slice(&orig_name_bytes[..off_w]);
            true
        } else {
            false
        }
    } else {
        false
    };
    if !reused_a {
        let (d0, d1) = if orig_name_bytes.len() >= 8 {
            (
                read_u32_le(orig_name_bytes, 0),
                read_u32_le(orig_name_bytes, 4),
            )
        } else {
            let d0 = XOR_STR_W;
            let d1 = codepage ^ XOR_STR_A;
            (d0, d1)
        };
        let comp_a = if str_a.is_empty() {
            Vec::new()
        } else {
            let mut enc_a = ZlibEncoder::new(Vec::new(), Compression::default());
            enc_a.write_all(str_a)?;
            let mut comp_a = enc_a.finish()?;
            cipher.transform("sTrA", "StRa", "sTrA", lcg::MAGIC_ALT, &mut comp_a);
            comp_a
        };
        let comp_a_u32 = u32::try_from(comp_a.len())
            .map_err(|_| io::Error::other("ANSI 字符串池压缩长度溢出"))?;
        let uncomp_a_u32 =
            u32::try_from(str_a.len()).map_err(|_| io::Error::other("ANSI 字符串池长度溢出"))?;
        out.extend_from_slice(&d0.to_le_bytes());
        out.extend_from_slice(&d1.to_le_bytes());
        out.extend_from_slice(&(comp_a_u32 ^ XOR_STR_A).to_le_bytes());
        out.extend_from_slice(&(comp_a_u32 ^ uncomp_a_u32).to_le_bytes());
        out.extend_from_slice(&comp_a);
    }

    if !str_w.is_empty() || orig_had_w {
        let mut enc_w = ZlibEncoder::new(Vec::new(), Compression::default());
        str_w.write_all_to(&mut enc_w)?;
        let mut comp_w = enc_w.finish()?;
        cipher.transform("sTrW", "StRw", "sTrW", lcg::MAGIC_ALT, &mut comp_w);
        let comp_w_u32 = u32::try_from(comp_w.len())
            .map_err(|_| io::Error::other("宽字符字符串池压缩长度溢出"))?;
        let uncomp_w_u32 =
            u32::try_from(str_w.len()).map_err(|_| io::Error::other("宽字符字符串池长度溢出"))?;
        out.extend_from_slice(&(comp_w_u32 ^ XOR_STR_W).to_le_bytes());
        out.extend_from_slice(&(comp_w_u32 ^ uncomp_w_u32).to_le_bytes());
        out.extend_from_slice(&comp_w);
    }
    Ok(out)
}

pub(in crate::core::archive) fn size_field(value: usize) -> io::Result<[u8; 4]> {
    i32::try_from(value)
        .map(i32::to_le_bytes)
        .map_err(|_| io::Error::other("NKPI 长度或偏移超出上限"))
}

fn parse_dsb(
    buf: &[u8],
    index: &mut usize,
    standard: &str,
    alternate: &str,
    xor_const: u32,
    cipher: Cipher,
) -> Option<Vec<u8>> {
    if *index >= buf.len() {
        return Some(Vec::new());
    }
    let hdr_end = index.checked_add(8)?;
    if hdr_end > buf.len() {
        return None;
    }
    let cnt1 = read_u32_le(buf, *index);
    *index = hdr_end;
    let enc_size = (cnt1 ^ xor_const) as usize;
    if enc_size == 0 {
        return Some(Vec::new());
    }
    let end = index.checked_add(enc_size)?;
    if end > buf.len() {
        return None;
    }
    let mut enc = buf[*index..end].to_vec();
    *index = end;
    cipher.transform(standard, alternate, standard, lcg::MAGIC_ALT, &mut enc);
    lcg::zlib_decompress(&enc, 0).ok()
}

fn parse_dsb_wide(
    buf: &[u8],
    index: &mut usize,
    standard: &str,
    alternate: &str,
    xor_const: u32,
    cipher: Cipher,
) -> Option<WideStringPool> {
    if *index >= buf.len() {
        return Some(WideStringPool::empty());
    }
    let hdr_end = index.checked_add(8)?;
    if hdr_end > buf.len() {
        return None;
    }
    let cnt1 = read_u32_le(buf, *index);
    let cnt2 = read_u32_le(buf, *index + 4);
    *index = hdr_end;
    let enc_size = (cnt1 ^ xor_const) as usize;
    if enc_size == 0 {
        return Some(WideStringPool::empty());
    }
    let end = index.checked_add(enc_size)?;
    if end > buf.len() {
        return None;
    }
    let uncomp_hint = (cnt1 ^ xor_const ^ cnt2) as usize;
    let mut enc = buf[*index..end].to_vec();
    *index = end;
    cipher.transform(standard, alternate, standard, lcg::MAGIC_ALT, &mut enc);
    WideStringPool::from_zlib_stream(&enc, uncomp_hint).ok()
}

pub(in crate::core::archive) fn encoding_from_codepage(cp: u32) -> TextEncoding {
    match cp {
        932 => TextEncoding::JP,
        949 => TextEncoding::KR,
        936 => TextEncoding::CN,
        950 => TextEncoding::TW,
        _ => TextEncoding::UTF8,
    }
}

/// Resolves unique string-pool IDs in sorted offset order so block-compressed wide-pool lookups
/// scan each 64 KiB block sequentially, then inserts into a pre-sized map with zero rehashes.
pub(in crate::core::archive) fn resolve_unique_pool_strings(
    ids: FxHashSet<i32>,
    str_a: &[u8],
    str_w: &WideStringPool,
    ansi_enc: TextEncoding,
) -> FxHashMap<i32, Box<str>> {
    let mut sorted: Vec<i32> = ids.into_iter().collect();
    sorted.par_sort_unstable();
    let pairs: Vec<(i32, Box<str>)> = sorted
        .into_par_iter()
        .map(|id| {
            (
                id,
                normalize_archive_path(&resolve_from_pools(str_a, str_w, id, ansi_enc))
                    .into_boxed_str(),
            )
        })
        .collect();
    let mut map = FxHashMap::with_capacity_and_hasher(pairs.len(), FxBuildHasher);
    map.extend(pairs);
    map
}

pub(in crate::core::archive) fn resolve_from_pools(
    str_a: &[u8],
    str_w: &WideStringPool,
    magic_offset: i32,
    ansi_enc: TextEncoding,
) -> String {
    if magic_offset < 0 {
        return String::new();
    }
    let mo = magic_offset as usize;
    if (mo & 1) != 0 {
        str_w.read_cstr((mo >> 1) * 2, false)
    } else {
        let start = mo >> 1;
        if str_a.is_empty() || start >= str_a.len() {
            return String::new();
        }
        let end = memchr::memchr(0, &str_a[start..])
            .map(|rel| start + rel)
            .unwrap_or(str_a.len());
        let slice = &str_a[start..end];
        if slice.is_ascii() {
            // SAFETY: ASCII bytes are always valid UTF-8.
            unsafe { std::str::from_utf8_unchecked(slice) }.to_owned()
        } else {
            ansi_enc.decode(slice)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::archive::Source;
    use std::fs;

    #[test]
    fn interrupted_title_id_scan_does_not_publish_partial_results() {
        let flag = std::sync::atomic::AtomicBool::new(true);
        let wide = WideStringPool::empty();
        let cache = RetryCache::new();
        let title = || {
            nkpi_entry_name(
                "example.equ",
                &[3, 0, 0, 0, 0, 5, 1, 0, 0, 0],
                Some(1),
                NamePools {
                    ansi: b"[name]\0",
                    wide: &wide,
                    encoding: TextEncoding::UTF8,
                    original_wide_len: 0,
                    cache: &cache,
                    cancel: SearchCancel(Some(&flag)),
                },
                true,
                |_| "Title".into(),
                &|_, _| None,
            )
        };
        assert!(title().is_none() && cache.get().is_none());
        flag.store(false, Ordering::Relaxed);
        assert_eq!(title().as_deref(), Some("Title"));
    }

    #[test]
    fn chunked_table_decoding_matches_whole_utf16_at_surrogate_boundaries() {
        let mut raw: Vec<_> = format!("\u{feff}{}😀装備\0\0", "x".repeat(128 * 1024 - 2))
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        for odd in [false, true] {
            if odd {
                raw.push(0xff);
            }
            let (whole, _) = encoding_rs::UTF_16LE.decode_with_bom_removal(&raw);
            let actual = decode_solid_str(
                "a.str",
                &raw,
                true,
                TextEncoding::CN,
                false,
                Default::default(),
            )
            .unwrap();
            assert_eq!(actual, whole.trim_end_matches('\0'));
        }
    }

    #[test]
    fn ansi_title_suffix_crosses_scan_boundary_and_accepts_eof() {
        let mut ansi = vec![b'x'; 65532];
        ansi.extend_from_slice(b"[MAP NAME]\0[name]suffix\0[name2]");
        let tags =
            NameTagIds::read(&ansi, &WideStringPool::empty(), SearchCancel::default()).unwrap();
        assert_eq!(tags.map_name, [65532 * 2]);
        assert!(tags.name.is_empty());
        assert_eq!(tags.alternate, [((ansi.len() - 7) * 2) as i32]);
    }

    #[test]
    fn explorer_title_cache_accepts_legacy_offsets_and_secondary_names() {
        let ansi = b"prefix[NAME]\0[name2]\0[name]suffix\0";
        let raw: Vec<_> = "旧[NaMe]\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let wide = WideStringPool::from_raw_bytes(&raw);
        for (tag, expected) in [
            (12, Some("Title")),
            (3, Some("Title")),
            (26, Some("Title")),
            (42, None),
        ] {
            let cache = RetryCache::new();
            for bulk in [false, true, false] {
                let title = nkpi_entry_name(
                    "hero.mob",
                    &[3, tag, 0, 0, 0, 5, 0, 0, 0, 0],
                    Some(1),
                    NamePools {
                        ansi,
                        wide: &wide,
                        encoding: TextEncoding::UTF8,
                        original_wide_len: raw.len(),
                        cache: &cache,
                        cancel: SearchCancel::default(),
                    },
                    bulk,
                    |_| "Title".into(),
                    &|_, _| None,
                );
                assert_eq!(title.as_deref(), expected, "tag={tag} bulk={bulk}");
            }
        }
    }

    #[test]
    fn solid_utf16_title_is_limited_to_supported_script_types() {
        let data: Vec<_> = "[name2] `雪山守卫`\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let wide = WideStringPool::empty();
        let cache = RetryCache::new();
        let title = |path| {
            nkpi_entry_name(
                path,
                &data,
                Some(3),
                NamePools {
                    ansi: &[],
                    wide: &wide,
                    encoding: TextEncoding::UTF8,
                    original_wide_len: 0,
                    cache: &cache,
                    cancel: SearchCancel::default(),
                },
                true,
                |_| unreachable!(),
                &|_, _| None,
            )
        };
        assert_eq!(title("guard.mob").as_deref(), Some("雪山守卫"));
        assert_eq!(title("guard.str"), None);
        assert_eq!(title("guard.map"), None);
        assert!(cache.get().is_none());
    }

    #[test]
    fn plan_fingerprint_nkpi_hashes_ciphertext_and_distinguishes_fixed_encodings() {
        let mut header = [0; 48];
        header[..4].copy_from_slice(b"nkpi");
        Cipher::Alternate.header(&mut header);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.pvf");
        fs::write(&input, header).unwrap();
        let mut source = Source::open(&input, EncodingChoice::Fixed(TextEncoding::UTF8)).unwrap();
        let original = source.plan_fingerprint().unwrap();
        assert_eq!(
            original,
            format!(
                "v1:nkpi:len=48:crc32={:08x}:encoding=UTF8:auto=false",
                crc32fast::hash(&header)
            )
        );
        assert!(!source.uses_reference());
        source.set_encoding(TextEncoding::Unicode);
        assert_ne!(source.plan_fingerprint().unwrap(), original);
    }

    #[test]
    fn verified_new_nkpi_rejects_an_unedited_corrupt_group() {
        // A valid group boundary is enough to open, but the single byte cannot inflate.
        let mut header = [0; 48];
        header[..4].copy_from_slice(b"nkpi");
        header[32] = 1;
        header[36] = 1;
        Cipher::Standard.header(&mut header);
        let mut group = [1, 0, 0, 0, 1, 0, 0, 0];
        Cipher::Standard.groups(&mut group);
        let bytes = [header.as_slice(), &group, &[0]].concat();
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.pvf");
        let output = dir.path().join("out.pvf");
        fs::write(&input, &bytes).unwrap();
        let mut source = Source::open(&input, EncodingChoice::Auto).unwrap();
        assert!(source.can_edit());
        assert!(source.save_verified_new(&output, &[]).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        source.save(&output, &AtomicU32::new(0)).unwrap();
        assert_eq!(fs::read(output).unwrap(), bytes);
    }

    const INFO_TEST_SCRIPT: [u8; 10] = [9, 1, 0, 0, 0, 9, 2, 0, 0, 0];

    fn info_fixture(script: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut str_a = Vec::new();
        // Even ID 0: "root.skel", even ID 20 (byte 10): "dir"
        str_a.extend_from_slice(b"root.skel\0");
        assert_eq!(str_a.len(), 10);
        str_a.extend_from_slice(b"dir\0");

        let mut str_w = Vec::new();
        for u in "a.equ\0".encode_utf16() {
            str_w.extend_from_slice(&u.to_le_bytes());
        }
        let compress = |plain: &[u8], key: &str| {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(plain).unwrap();
            let mut data = enc.finish().unwrap();
            lcg::core(&mut data, lcg::MAGIC_ALT, lcg::seed_from_key_alt(key));
            data
        };
        let comp_a = compress(&str_a, "stAs");
        let comp_w = compress(&str_w, "stWs");

        // Build 110 iNfO name_bytes block with codepage = 936.
        let d0: u32 = 0x1234_5678;
        let cp_w = d0 ^ XOR_INFO_STR_W;
        let d1 = 936u32.wrapping_sub(cp_w) ^ XOR_INFO_STR_A;
        let mut name_bytes = Vec::new();
        name_bytes.extend_from_slice(&d0.to_le_bytes());
        name_bytes.extend_from_slice(&d1.to_le_bytes());
        name_bytes.extend_from_slice(&(comp_a.len() as u32 ^ XOR_INFO_STR_A).to_le_bytes());
        name_bytes.extend_from_slice(&((comp_a.len() as u32) ^ (str_a.len() as u32)).to_le_bytes());
        name_bytes.extend_from_slice(&comp_a);
        name_bytes.extend_from_slice(&(comp_w.len() as u32 ^ XOR_INFO_STR_W).to_le_bytes());
        name_bytes.extend_from_slice(&((comp_w.len() as u32) ^ (str_w.len() as u32)).to_le_bytes());
        name_bytes.extend_from_slice(&comp_w);

        let (cp, sa, sw, ok) = parse_info_string_pools(&name_bytes).unwrap();
        assert_eq!(cp, 936);
        assert_eq!(sa, str_a);
        assert_eq!(sw.slice_tail_to_vec(0), str_w);
        assert!(ok);

        // Build a well-formed HSrm block matching the fixture's directory entries
        // (structural saves verify sorted-id ordering compatibility against the original block).
        let hsrm = build_nkpi_hash_block(
            &[(0, -1), (1, 20)],
            &str_a,
            &sw,
            encoding_from_codepage(936),
            |buf| {
                lcg::core(buf, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("HSrm"));
            },
        )
        .unwrap();
        assert!(verify_hsrm_layout(0, hsrm.len(), |off, len| Ok(hsrm
            [off..off + len]
            .to_vec())));

        // Group 0 payload: [8 bytes data_type=4 binary] + [data_type=1 script].
        let mut body_plain = vec![1, 0, 0, 0, 0xDE, 0xAD, 0xBE, 0xEF];
        body_plain.extend_from_slice(script);
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&body_plain).unwrap();
        let mut body_comp = enc.finish().unwrap();
        Cipher::Info.body(&mut body_comp);

        let mut grpi = Vec::new();
        grpi.extend_from_slice(&(body_comp.len() as u32).to_le_bytes());
        grpi.extend_from_slice(&(body_plain.len() as u32).to_le_bytes());
        Cipher::Info.groups(&mut grpi);

        // 2 directory entries: root.skel (dir=-1, type=4) and dir/a.equ (dir=20, name=1, type=1).
        let mut table = Vec::new();
        for (name_id, dir_id, off, size, ty) in [
            (0i32, -1i32, 0u32, 8u32, 4i32),
            (1i32, 20i32, 8u32, script.len() as u32, 1i32),
        ] {
            table.extend_from_slice(&name_id.to_le_bytes());
            table.extend_from_slice(&dir_id.to_le_bytes());
            table.extend_from_slice(&0u32.to_le_bytes());
            table.extend_from_slice(&off.to_le_bytes());
            table.extend_from_slice(&size.to_le_bytes());
            table.extend_from_slice(&ty.to_le_bytes());
        }

        let mut header = [0u8; 48];
        header[..4].copy_from_slice(b"nkpi");
        header[24..28].copy_from_slice(&2u32.to_le_bytes());
        header[32..36].copy_from_slice(&(body_comp.len() as u32).to_le_bytes());
        header[36..40].copy_from_slice(&1u32.to_le_bytes());
        header[40..44].copy_from_slice(&(hsrm.len() as u32).to_le_bytes());
        header[44..48].copy_from_slice(&(name_bytes.len() as u32).to_le_bytes());
        Cipher::Info.header(&mut header);

        let raw = [
            header.as_slice(),
            &table,
            &hsrm,
            &name_bytes,
            &grpi,
            &body_comp,
        ]
        .concat();
        (raw, body_plain)
    }

    #[test]
    #[cfg(feature = "gui")]
    fn bounded_group_reads_allow_empty_entries_and_edits() {
        let (raw, _) = info_fixture(&[]);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.pvf");
        fs::write(&input, raw).unwrap();
        let mut source = Source::open(&input, EncodingChoice::Auto).unwrap();
        let limit = 16 * 1024 * 1024;
        let size = source.entry_size("root.skel").unwrap();
        assert_eq!(size, 8);
        assert_eq!(
            source
                .read_file_with_group_limit("root.skel")
                .unwrap()
                .len(),
            size
        );

        let Source::Nkpi(pack) = &mut source else {
            panic!("NKPI fixture")
        };
        let group = pack.groups[0];
        pack.groups[0].1 = limit + 1;
        assert!(source.read_file_with_group_limit("root.skel").is_err());
        assert!(
            source
                .read_file_with_group_limit("dir/a.equ")
                .unwrap()
                .is_empty()
        );

        let Source::Nkpi(pack) = &mut source else {
            unreachable!()
        };
        pack.groups[0] = (limit + 1, group.1);
        assert!(source.read_file_with_group_limit("root.skel").is_err());
        let Source::Nkpi(pack) = &mut source else {
            unreachable!()
        };
        pack.apply_replacement(0, Some(b"edit"));
        assert_eq!(
            source.read_file_with_group_limit("root.skel").unwrap(),
            b"edit"
        );
    }

    #[test]
    fn verified_nkpi_rejects_changed_untouched_payload_in_edited_group() {
        let (raw, _) = info_fixture(&INFO_TEST_SCRIPT);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("info110.pvf");
        fs::write(&input, raw).unwrap();

        let altered = dir.path().join("altered.pvf");
        let script = [1, 7, 0, 0, 0];
        let mut unexpected = NkpiArchive::open_with_encoding(&input, EncodingChoice::Auto).unwrap();
        unexpected.write_file_by_path("dir/a.equ", &script).unwrap();
        unexpected
            .write_file_by_path("root.skel", b"changed!")
            .unwrap();
        unexpected.save(&altered, &AtomicU32::new(0)).unwrap();
        assert_eq!(
            Source::open(&altered, EncodingChoice::Auto)
                .unwrap()
                .verify()
                .bad_count,
            0
        );

        let mut expected = NkpiArchive::open_with_encoding(&input, EncodingChoice::Auto).unwrap();
        expected.write_file_by_path("dir/a.equ", &script).unwrap();
        let error = expected.verify_saved(&altered, 1, false, &[]).unwrap_err();
        assert!(error.contains("root.skel"), "{error}");
    }

    #[test]
    fn verified_nkpi_rejects_path_changes_from_appended_strings() {
        let (mut raw, _) = info_fixture(&INFO_TEST_SCRIPT);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let output = dir.path().join("output.pvf");
        // This wide directory ID is initially just beyond the string pool.
        raw[52..56].copy_from_slice(&13_i32.to_le_bytes());
        fs::write(&input, raw).unwrap();
        let mut pack = NkpiArchive::open_with_encoding(&input, EncodingChoice::Auto).unwrap();
        assert!(pack.find("root.skel").is_some());

        assert_eq!(pack.str_w.append_string("new_dir").unwrap(), 13);
        pack.write_file_by_path("dir/a.equ", &[3, 13, 0, 0, 0])
            .unwrap();
        let error = pack
            .save_diagnosed_with_deleted(&output, &AtomicU32::new(0), Publish::New, &[])
            .unwrap_err();
        assert_eq!(error.stage, "verify_output");
        assert!(error.message.contains("root.skel"), "{}", error.message);
        assert!(!output.exists());
    }

    #[test]
    fn verified_nkpi_rejects_rebinding_untouched_script_references() {
        for (id, added_path) in [(13, "wide-😀.equ"), (28, "ansi.equ")] {
            let (raw, _) = info_fixture(&[3, id, 0, 0, 0]);
            let dir = tempfile::tempdir().unwrap();
            let input = dir.path().join("input.pvf");
            let output = dir.path().join("output.pvf");
            fs::write(&input, &raw).unwrap();
            let mut pack = NkpiArchive::open_with_encoding(&input, EncodingChoice::Auto).unwrap();
            assert!(!pack.is_valid_string_id(i32::from(id)));

            pack.try_upsert_file_with_type(added_path, &[0, 57, 0, 0, 0], Some(1))
                .unwrap();
            assert!(pack.is_valid_string_id(i32::from(id)));
            let error = pack
                .save_diagnosed_with_deleted(&output, &AtomicU32::new(0), Publish::New, &[])
                .unwrap_err();
            assert_eq!(error.stage, "verify_output");
            assert!(error.message.contains("dir/a.equ"), "{}", error.message);
            assert!(!output.exists());
            assert_eq!(fs::read(input).unwrap(), raw);
        }
    }

    #[test]
    fn info_cipher_dual_pools_hsrm_root_dir_and_binary_type4_verify() {
        let (raw, body_plain) = info_fixture(&INFO_TEST_SCRIPT);
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("info110.pvf");
        fs::write(&input, &raw).unwrap();

        let source = Source::open(&input, EncodingChoice::Auto).unwrap();
        assert_eq!(source.file_count(), 2);
        // Verify TreeIndex built from NKPI CompactPathIndex contains ONLY real directories
        // (no phantom directories named after files like `root.skel` or `a.equ`).
        let tree = source.tree_index();
        assert_eq!(tree.dir_count(), 2);
        assert_eq!(tree.dir_subdirs(""), vec!["dir"]);
        assert_eq!(tree.recursive_file_count(""), Some(2));
        assert_eq!(tree.recursive_file_count("dir"), Some(1));
        assert_eq!(source.read_file("root.skel"), &body_plain[..8]);
        assert_eq!(source.read_file("dir/a.equ"), &body_plain[8..]);
        let report = source.verify();
        assert!(
            report.supported && report.bad_count == 0,
            "{}",
            report.summary
        );

        // Verify full tree mutations (create script + utf16 + type-4 binary, delete old entry,
        // rebuild HSrm + dual string pools, save_verified_new, reopen & verify).
        let output = dir.path().join("info110_rebuilt.pvf");
        let mut source = source;
        let Source::Nkpi(ref mut pack) = source else {
            unreachable!();
        };
        assert!(pack.supports_tree_ops());
        let new_script = crate::core::archive::nkpi::decompiler::compile_compatible_nkpi_with_pool(
            "#PVF_File\n[name]\n\t`新装备`\n",
            pack.scripts_use_magic(),
            pack,
        )
        .unwrap();
        assert!(
            pack.try_upsert_file_with_type("ui/pcbang/daily.ui", &new_script, Some(1))
                .unwrap()
        );
        let utf16_bytes: Vec<u8> = [0xFFu8, 0xFE]
            .into_iter()
            .chain("说明文本".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert!(
            pack.try_upsert_file_with_type("ui/pcbang/note.txt", &utf16_bytes, Some(3))
                .unwrap()
        );
        let bin4 = vec![2, 0, 0, 0, 0xCA, 0xFE, 0xBA, 0xBE];
        assert!(
            pack.try_upsert_file_with_type("bin/data.skel", &bin4, Some(4))
                .unwrap()
        );
        let removed = pack.take_files(["root.skel"]);
        assert_eq!(removed.len(), 1);
        assert_eq!(pack.file_count, 4);

        let save_msg = source
            .save_verified_new(&output, &["root.skel".into()])
            .unwrap();
        assert!(save_msg.contains("bad=0"), "{save_msg}");

        let reopened = Source::open(&output, EncodingChoice::Auto).unwrap();
        assert!(reopened.can_edit_tree());
        assert_eq!(reopened.file_count(), 4);
        assert_eq!(reopened.verify().bad_count, 0);
        assert!(reopened.entry_size("root.skel").is_none());
        assert_eq!(reopened.read_file("ui/pcbang/daily.ui"), new_script);
        assert_eq!(reopened.read_file("ui/pcbang/note.txt"), utf16_bytes);
        assert_eq!(reopened.read_file("bin/data.skel"), bin4);
        assert_eq!(reopened.entry_nkpi_data_type("ui/pcbang/daily.ui"), Some(1));
        assert_eq!(reopened.entry_nkpi_data_type("ui/pcbang/note.txt"), Some(3));
        assert_eq!(reopened.entry_nkpi_data_type("bin/data.skel"), Some(4));
    }

    #[test]
    fn solid_group_lru_evicts_least_recently_used_instead_of_clearing_all() {
        let mut lru = SolidGroupLru::new(3, 10);
        lru.insert(1, Arc::from([0u8; 4]));
        lru.insert(2, Arc::from([0u8; 4]));
        // Touch group 1 so group 2 becomes LRU.
        assert!(lru.get(1).is_some());
        // Inserting group 3 (4 bytes) exceeds 10-byte budget -> evicts group 2 ONLY, keeping 1 and 3.
        lru.insert(3, Arc::from([0u8; 4]));
        assert!(lru.get(2).is_none());
        assert!(lru.get(1).is_some());
        assert!(lru.get(3).is_some());
        assert_eq!(lru.total_bytes, 8);
    }

    #[test]
    fn solid_group_lru_retains_oversized_group_until_replaced() {
        let mut lru = SolidGroupLru::new(3, 10);
        lru.insert(1, Arc::from([0u8; 4]));
        // Oversized group (20 > 10) evicts existing entries and stays resident.
        lru.insert(99, Arc::from([1u8; 20]));
        assert!(lru.get(1).is_none());
        assert_eq!(lru.get(99).as_deref(), Some([1u8; 20].as_slice()));
        assert_eq!(lru.total_bytes, 20);
        // Inserting another group evicts the oversized one.
        lru.insert(2, Arc::from([2u8; 4]));
        assert!(lru.get(99).is_none());
        assert_eq!(lru.get(2).as_deref(), Some([2u8; 4].as_slice()));
        assert_eq!(lru.total_bytes, 4);
    }
}

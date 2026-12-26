// SPDX-License-Identifier: GPL-3.0-only
//! Segmented Protected PVF (`34.x` / Speed edition) reader and client executable key extractor.

pub mod crypto;

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use flate2::{Compression, Decompress, write::ZlibEncoder};
use memmap2::Mmap;
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::core::archive::Publish;
use crate::core::archive::classic::pack::OpenTimings;
use crate::core::archive::classic::stringview::{
    BulkStrCachePin, LazyStrPlan, LazyStringLinks, STRING_LINK_LST_CANDIDATES, StrScanJob,
    is_string_link_table, scan_str_groups, scan_str_raw_key_hashes,
};
use crate::core::archive::compact_paths::{CompactPathIndex, EditedPath};
use crate::core::archive::crypto::{normalize_archive_path, read_u32_le};
use crate::core::archive::lcg;
use crate::core::archive::nkpi::archive::{
    INTERN_CACHE_MAX, NEW_GROUP_MAX_BYTES, NamePools, NameTagIds, NkpiVerification, SIG_NKPI,
    SOLID_CACHE_BYTES, SolidArchiveSaveReport, SolidGroupLru, ansi_representable,
    build_nkpi_hash_block, decode_solid_str, encode_info_string_pools, encoding_from_codepage,
    infer_nkpi_data_type, intern_path_component, intern_string_batch, is_list_like_path,
    is_valid_pool_string_id, lookup_all_pool_string_ids, lookup_pool_string_ids, nkpi_entry_name,
    parse_info_string_pools, parse_nkpi_n_string_pairs, resolve_from_pools,
    resolve_unique_pool_strings, scan_link_keys_in_pools, script_references_wide_after, size_field,
    string_id_in_bounds, validate_nkpi_script_tokens, verify_hsrm_layout,
};
use crate::core::archive::nkpi::decompiler::{
    NkpiHeaderLayout, read_utf16le_cstr, scan_ansi_pool, scan_wide_pool, split_token_stream,
};
use crate::core::archive::nkpi::text_repair::{
    RepairedWideCache, compute_repaired_ids, repair_korean_string_table,
};
use crate::core::archive::nkpi::wide_pool::WideStringPool;
use crate::core::archive::row_edit::{
    DirectorySlots, InsertedEntry, NewEntrySpec, validate_rel_path_segments,
};
use crate::core::archive::search::{
    RetryCache, SearchCancel, SearchKind, SearchOutcome, SearchScope, SolidEntryRef,
    search_nkpi_groups,
};
use crate::core::archive::source::SearchRequest;
use crate::core::text::encoding::{EncodingChoice, TextEncoding};

pub(crate) use crypto::aes128_ecb;
pub use crypto::{aes256_cbc_decrypt_zero_iv, aes256_cbc_encrypt_zero_iv, aes256_encrypt_block};

pub const SEGMENT_SIZE: usize = 0x00A0_0000; // 10 MiB
pub const SEGMENT_HEADER_SIZE: usize = 0x2800;
pub const TABLE_START: usize = 0x30;
pub const RECORD_SIZE: usize = 24;
pub const GROUP_INDEX_STATE: u32 = 0x105D_0366;
const NEW_PROTECTED_GROUP: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct ProtectedRecord {
    pub name_index: u32,
    pub dir_index: u32,
    pub group_index: u32,
    pub data_offset: u32,
    pub data_size: u32,
    pub data_type: u32,
    pub original_index: Option<usize>,
}

/// Removed Segmented Protected PVF entry snapshot preserved for lossless undo/redo.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct RemovedProtectedFile {
    pub(crate) index: usize,
    path: String,
    pub(crate) record: ProtectedRecord,
    pub(crate) override_data: Option<Vec<u8>>,
}

fn build_protected_path_index(
    records: &[ProtectedRecord],
    str_a: &[u8],
    str_w: &WideStringPool,
    directory_encoding: TextEncoding,
) -> CompactPathIndex {
    let (unique_dirs, unique_names) = records
        .par_chunks(32_768)
        .map(|chunk| {
            let mut dirs = FxHashSet::default();
            let mut names = FxHashSet::default();
            for r in chunk {
                let d = r.dir_index as i32;
                if d >= 0 {
                    dirs.insert(d);
                }
                names.insert(r.name_index as i32);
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
    let dir_map = resolve_unique_pool_strings(unique_dirs, str_a, str_w, directory_encoding);
    let name_map = resolve_unique_pool_strings(unique_names, str_a, str_w, directory_encoding);
    let path_index = CompactPathIndex::from_resolved_pool_pairs(
        records.len(),
        &dir_map,
        &name_map,
        true,
        |row| {
            let r = records[row];
            (r.dir_index as i32, r.name_index as i32)
        },
    );
    str_w.trim_cache();
    path_index
}

fn protected_path_matches(expected: &str, dir: &str, name: &str) -> bool {
    if dir.is_empty() {
        expected == name
    } else {
        expected
            .strip_prefix(dir)
            .and_then(|rest| rest.strip_prefix('/'))
            == Some(name)
    }
}

pub struct ProtectedArchive {
    pub path: PathBuf,
    mmap: Arc<Mmap>,
    pub segment_keys: Vec<u8>,
    pub config_key: [u8; 32],
    pub key_source: String,
    pub timestamp: u32,
    pub codepage: u32,
    pub ansi_encoding: TextEncoding,
    pub encoding_auto: bool,
    pub file_count: usize,
    original_file_count: usize,
    pub body_size: usize,
    pub group_count: usize,
    pub hash_size: usize,
    pub name_size: usize,
    pub layout_ok: bool,
    editable: bool,
    hash_reproducible: OnceLock<Result<(), String>>,
    scripts_use_magic_cache: OnceLock<bool>,
    pub open_timings: OpenTimings,
    pub body_offset: usize,
    pub records: Vec<ProtectedRecord>,
    pub groups: Vec<(u32, u32)>,
    str_a: Vec<u8>,
    base_str_a_len: usize,
    str_w: WideStringPool,
    base_str_w_len: usize,
    intern_cache: FxHashMap<String, i32>,
    path_pool_cache: FxHashMap<String, i32>,
    path_index: Arc<CompactPathIndex>,
    segment_headers: Mutex<HashMap<usize, Arc<[u8]>>>,
    body_cache: Mutex<SolidGroupLru>,
    repaired_wide_cache: RepairedWideCache,
    repaired_ids: OnceLock<Box<[u32]>>,
    string_links: RetryCache<LazyStringLinks>,
    bulk_str_pins: Arc<AtomicUsize>,
    name_tag_ids: RetryCache<NameTagIds>,
    lst_paths: OnceLock<BTreeSet<String>>,
    pub(crate) lst_cache: OnceLock<super::lst::LstLookupIndex>,
    pub(super) edits: HashMap<usize, Vec<u8>>,
    mutation_epoch: u64,
}

/// Looks for `DNF.exe`, `DFO.exe`, or `Arad.exe` in the same directory as `pvf_path`.
pub fn find_sibling_client(pvf_path: &Path) -> Option<PathBuf> {
    let dir = pvf_path.parent()?;
    for name in ["DNF.exe", "DFO.exe", "Arad.exe"] {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Decodes a 64-character hex string into 32 raw bytes.
pub fn decode_hex_32(hex: &str) -> Result<[u8; 32], String> {
    let b = hex.as_bytes();
    if b.len() != 64 {
        return Err(format!("十六进制密钥长度必须为 64，实际为 {}", b.len()));
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(b[i * 2]).ok_or_else(|| "无效十六进制字符".to_owned())?;
        let lo = hex_nibble(b[i * 2 + 1]).ok_or_else(|| "无效十六进制字符".to_owned())?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

#[inline]
fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::find(haystack, needle)
}

/// Extracts `(pem, config_key)` from raw client executable bytes without allocating a UTF-8 copy.
pub fn extract_client_keys_from_bytes(bytes: &[u8]) -> Result<(String, [u8; 32]), String> {
    const MARKERS: &[(&[u8], &[u8])] = &[
        (b"-----BEGIN PRIVATE KEY-----", b"-----END PRIVATE KEY-----"),
        (
            b"-----BEGIN RSA PRIVATE KEY-----",
            b"-----END RSA PRIVATE KEY-----",
        ),
    ];

    let mut pos = 0usize;
    let mut regions = Vec::with_capacity(2);

    while pos < bytes.len() {
        let next = MARKERS
            .iter()
            .filter_map(|&(begin, end)| {
                find_subslice(&bytes[pos..], begin).map(|rel| (pos + rel, begin, end))
            })
            .min_by_key(|&(start, _, _)| start);
        let Some((b_start, begin, end)) = next else {
            break;
        };
        let search_end_from = b_start + begin.len();
        let Some(rel_e) = find_subslice(&bytes[search_end_from..], end) else {
            break;
        };
        let b_end = search_end_from + rel_e + end.len();
        regions.push((b_start, b_end));
        if regions.len() == 2 {
            break;
        }
        pos = b_end;
    }

    let &[(first_start, first_end), (second_start, second_end)] = regions.as_slice() else {
        return Err(if regions.is_empty() {
            "客户端里没有找到 RSA 私钥".into()
        } else {
            "客户端里没有找到第 2 个 RSA 私钥".into()
        });
    };
    // Both client layouts keep the configuration next to the corresponding PEM.
    for (start, end, limit) in [
        (second_start, second_end, bytes.len()),
        (first_start, first_end, second_start),
    ] {
        if let Some(key) = nearby_config_key(bytes, end, limit) {
            let pem = std::str::from_utf8(&bytes[start..end])
                .map_err(|_| "客户端 RSA 私钥区域包含非法 UTF-8".to_owned())?;
            return Ok((pem.to_owned(), key));
        }
    }
    Err("客户端 RSA 私钥后面没有找到 64 位 hex 的 CONFIG_KEY".into())
}

fn nearby_config_key(bytes: &[u8], pem_end: usize, limit: usize) -> Option<[u8; 32]> {
    let win_end = pem_end.saturating_add(2048).min(limit);
    let window = &bytes[pem_end..win_end];
    let mut i = 0usize;
    while i < window.len() {
        if window[i].is_ascii_hexdigit() {
            let start = i;
            while i < window.len() && window[i].is_ascii_hexdigit() {
                i += 1;
            }
            let continues =
                i == window.len() && bytes.get(pem_end + i).is_some_and(u8::is_ascii_hexdigit);
            if i - start == 64 && !continues {
                let hex_str = std::str::from_utf8(&window[start..i]).unwrap();
                return decode_hex_32(hex_str).ok();
            }
        } else {
            i += 1;
        }
    }

    None
}

/// Extracts `(pem, config_key)` from a client executable (`DNF.exe` / `DFO.exe` / `Arad.exe`).
pub fn extract_client_keys(client_path: &Path) -> Result<(String, [u8; 32]), String> {
    let file = File::open(client_path)
        .map_err(|e| format!("无法打开客户端文件 {}: {e}", client_path.display()))?;
    // SAFETY: read-only memory map.
    let mmap = unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap 客户端失败: {e}"))?;
    extract_client_keys_from_bytes(&mmap[..])
}

/// Derives `N * 32` segment keys by RSA-PKCS1v15 decrypting `sk.dat` blocks and AES-256-CBC decrypting `len & !0xFF`.
pub fn derive_segment_keys(
    pem: &str,
    sk_path: &Path,
    config_key: &[u8; 32],
) -> Result<Vec<u8>, String> {
    let encrypted = std::fs::read(sk_path)
        .map_err(|e| format!("无法读取 sk.dat ({}): {e}", sk_path.display()))?;
    derive_segment_keys_from_bytes(pem, &encrypted, config_key)
}

pub fn derive_segment_keys_from_bytes(
    pem: &str,
    encrypted: &[u8],
    config_key: &[u8; 32],
) -> Result<Vec<u8>, String> {
    let rsa_key =
        crypto::RsaKey::from_pem(pem).map_err(|e| format!("解析 RSA 私钥 PEM 失败: {e}"))?;
    let block_size = rsa_key.block_size();
    if block_size == 0 || !encrypted.len().is_multiple_of(block_size) {
        return Err("sk.dat 长度不是整数个 RSA 块".into());
    }

    let mut rsa_plain = Vec::with_capacity(encrypted.len());
    for chunk in encrypted.chunks_exact(block_size) {
        let dec = rsa_key
            .decrypt_pkcs1v15(chunk)
            .map_err(|e| format!("RSA 解密 sk.dat 块失败: {e}"))?;
        rsa_plain.extend_from_slice(&dec);
    }

    let prefix = rsa_plain.len() & !0xFF;
    let mut keys = rsa_plain.clone();
    if prefix > 0 {
        let head = aes256_cbc_decrypt_zero_iv(&rsa_plain[..prefix], config_key);
        keys[..prefix].copy_from_slice(&head);
    }
    Ok(keys)
}

/// Reads a NUL-terminated UTF-16LE string at odd tagged index.
pub fn string_at(pool: &[u8], tagged: i32) -> String {
    if tagged < 0 || (tagged & 1) == 0 {
        return String::new();
    }
    read_utf16le_cstr(pool, (tagged - 1) as usize, true)
}

impl ProtectedArchive {
    pub fn open(path: &Path, client_path: &Path, sk_path: &Path) -> Result<Self, String> {
        Self::open_with_encoding(path, client_path, sk_path, EncodingChoice::Auto)
    }

    pub(crate) fn open_with_encoding(
        path: &Path,
        client_path: &Path,
        sk_path: &Path,
        choice: EncodingChoice,
    ) -> Result<Self, String> {
        let (pem, config_key) = extract_client_keys(client_path)?;
        let segment_keys = derive_segment_keys(&pem, sk_path, &config_key)?;
        if segment_keys.len() < 32 {
            return Err("导出的段密钥表长度不足 32 字节".into());
        }
        let key_source = format!(
            "客户端 {}",
            client_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("client")
        );
        Self::open_with_keys(path, segment_keys, config_key, key_source, choice)
    }

    pub(crate) fn open_with_keys(
        path: &Path,
        segment_keys: Vec<u8>,
        config_key: [u8; 32],
        key_source: String,
        choice: EncodingChoice,
    ) -> Result<Self, String> {
        let mut arc = Self::read_archive(path, segment_keys, config_key, key_source, choice)?;
        let t_names = Instant::now();
        arc.path_index = Arc::new(build_protected_path_index(
            &arc.records,
            &arc.str_a,
            &arc.str_w,
            encoding_from_codepage(arc.codepage),
        ));
        let names_ms = t_names.elapsed().as_secs_f64() * 1000.0;
        arc.open_timings.names_ms = names_ms;
        arc.open_timings.total_ms += names_ms;
        Ok(arc)
    }

    fn read_archive(
        path: &Path,
        segment_keys: Vec<u8>,
        config_key: [u8; 32],
        key_source: String,
        choice: EncodingChoice,
    ) -> Result<Self, String> {
        let t_total = Instant::now();
        if segment_keys.len() < 32 {
            return Err("导出的段密钥表长度不足 32 字节".into());
        }

        let file = File::open(path)
            .map_err(|e| format!("无法打开分段保护 PVF {}: {e}", path.display()))?;
        // SAFETY: read-only memory map.
        let mmap = unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap 映射失败: {e}"))?;

        let mut arc = Self {
            path: path.to_path_buf(),
            mmap: Arc::new(mmap),
            segment_keys,
            config_key,
            key_source,
            timestamp: 0,
            codepage: 0,
            ansi_encoding: TextEncoding::CN,
            encoding_auto: true,
            file_count: 0,
            original_file_count: 0,
            body_size: 0,
            group_count: 0,
            hash_size: 0,
            name_size: 0,
            layout_ok: false,
            editable: false,
            hash_reproducible: OnceLock::new(),
            scripts_use_magic_cache: OnceLock::new(),
            open_timings: OpenTimings::default(),
            body_offset: 0,
            records: Vec::new(),
            groups: Vec::new(),
            str_a: Vec::new(),
            base_str_a_len: 0,
            str_w: WideStringPool::empty(),
            base_str_w_len: 0,
            intern_cache: FxHashMap::default(),
            path_pool_cache: FxHashMap::default(),
            path_index: Arc::new(CompactPathIndex::empty()),
            segment_headers: Mutex::new(HashMap::new()),
            body_cache: Mutex::new(SolidGroupLru::new(8, SOLID_CACHE_BYTES)),
            repaired_wide_cache: RepairedWideCache::default(),
            repaired_ids: OnceLock::new(),
            string_links: RetryCache::new(),
            bulk_str_pins: Arc::new(AtomicUsize::new(0)),
            name_tag_ids: RetryCache::new(),
            lst_paths: OnceLock::new(),
            lst_cache: OnceLock::new(),
            edits: HashMap::new(),
            mutation_epoch: 0,
        };

        let raw_head = arc.read_bytes(0, 0x30)?;
        let head = lcg::transform(&raw_head, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("iNfO"));
        if read_u32_le(&head, 0) != SIG_NKPI {
            return Err("头部解密后不是 nkpi，检查 CONFIG_KEY 或私钥".into());
        }
        let layout = NkpiHeaderLayout::parse(&head).ok_or("分段保护型 PVF 头部字段无效")?;
        arc.timestamp = layout.timestamp;
        arc.file_count = layout.file_count;
        arc.original_file_count = layout.file_count;
        arc.body_size = layout.body_size;
        arc.group_count = layout.group_count;
        arc.hash_size = layout.hash_size;
        arc.name_size = layout.name_size;

        let table_size = arc.file_count.saturating_mul(RECORD_SIZE);
        let hash_offset = TABLE_START.saturating_add(table_size);
        let name_offset = hash_offset.saturating_add(arc.hash_size);
        let grpi_offset = name_offset.saturating_add(arc.name_size);
        arc.body_offset = grpi_offset.saturating_add(arc.group_count.saturating_mul(8));
        arc.layout_ok = arc.body_offset.saturating_add(arc.body_size) <= arc.mmap.len()
            && verify_hsrm_layout(hash_offset, arc.hash_size, |off, len| {
                arc.read_bytes(off as u64, len)
            });
        let header_ms = t_total.elapsed().as_secs_f64() * 1000.0;

        let t_tree = Instant::now();
        let tbl = arc.read_bytes(TABLE_START as u64, table_size)?;
        let records: Vec<ProtectedRecord> = tbl
            .par_chunks_exact(RECORD_SIZE)
            .enumerate()
            .map(|(i, rec)| ProtectedRecord {
                name_index: read_u32_le(rec, 0),
                dir_index: read_u32_le(rec, 4),
                group_index: read_u32_le(rec, 8),
                data_offset: read_u32_le(rec, 12),
                data_size: read_u32_le(rec, 16),
                data_type: read_u32_le(rec, 20),
                original_index: Some(i),
            })
            .collect();
        drop(tbl);
        arc.records = records;

        let grpi_enc = arc.read_bytes(grpi_offset as u64, arc.group_count * 8)?;
        let grpi_dec = lcg::transform(&grpi_enc, lcg::MAGIC_MAIN, GROUP_INDEX_STATE);
        drop(grpi_enc);
        let mut groups = Vec::with_capacity(arc.group_count);
        let mut o = 0usize;
        while o + 8 <= grpi_dec.len() {
            groups.push((read_u32_le(&grpi_dec, o), read_u32_le(&grpi_dec, o + 4)));
            o += 8;
        }
        drop(grpi_dec);
        if let Some(&(last_end, _)) = groups.last()
            && last_end as usize != arc.body_size
        {
            return Err(format!(
                "分组表末项与数据体长度不符: {last_end} != {}",
                arc.body_size
            ));
        }
        arc.groups = groups;

        let name_bytes = arc.read_bytes(name_offset as u64, arc.name_size)?;
        let (codepage, str_a, str_w, pools_ok) = parse_info_string_pools(&name_bytes)?;
        drop(name_bytes);
        arc.codepage = codepage;
        let detected = encoding_from_codepage(codepage);
        let (ansi_encoding, encoding_auto) = match choice {
            EncodingChoice::Auto => (detected, true),
            EncodingChoice::Fixed(enc) => (enc, false),
        };
        arc.ansi_encoding = ansi_encoding;
        arc.encoding_auto = encoding_auto;
        arc.layout_ok &= pools_ok;
        arc.base_str_a_len = str_a.len();
        arc.base_str_w_len = str_w.len();
        arc.str_a = str_a;
        arc.str_w = str_w;
        let editable = arc.layout_ok
            && arc.groups.last().map_or(0, |g| g.0 as usize) == arc.body_size
            && arc.groups.first().is_none_or(|g| g.0 > 0)
            && arc.groups.windows(2).all(|p| p[0].0 < p[1].0)
            && arc.records.par_iter().all(|r| {
                arc.groups.get(r.group_index as usize).is_some_and(|g| {
                    (r.data_offset as usize).saturating_add(r.data_size as usize) <= g.1 as usize
                })
            });
        arc.editable = editable;
        let tree_ms = t_tree.elapsed().as_secs_f64() * 1000.0;

        arc.open_timings = OpenTimings {
            header_ms,
            tree_ms,
            total_ms: t_total.elapsed().as_secs_f64() * 1000.0,
            ..Default::default()
        };
        Ok(arc)
    }

    pub fn segment_count(&self) -> usize {
        self.segment_keys.len() / 32
    }

    fn segment_header(&self, seg: usize) -> Result<Arc<[u8]>, String> {
        {
            let guard = self
                .segment_headers
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.get(&seg) {
                return Ok(Arc::clone(cached));
            }
        }
        let key_start = seg.saturating_mul(32);
        if key_start + 32 > self.segment_keys.len() {
            return Err(format!("段密钥越界: seg={seg}"));
        }
        let key: [u8; 32] = self.segment_keys[key_start..key_start + 32]
            .try_into()
            .unwrap();
        let seg_start = seg.saturating_mul(SEGMENT_SIZE);
        let take = SEGMENT_HEADER_SIZE.min(self.mmap.len().saturating_sub(seg_start));
        let dec = aes256_cbc_decrypt_zero_iv(&self.mmap[seg_start..seg_start + take], &key);

        let mut full = vec![0u8; SEGMENT_HEADER_SIZE];
        let copy_len = dec.len().min(SEGMENT_HEADER_SIZE);
        full[..copy_len].copy_from_slice(&dec[..copy_len]);
        let arc_hdr: Arc<[u8]> = Arc::from(full);

        let mut guard = self
            .segment_headers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(seg, Arc::clone(&arc_hdr));
        Ok(arc_hdr)
    }

    pub fn read_bytes(&self, offset: u64, length: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(length);
        self.read_bytes_into(offset, length, &mut out)?;
        Ok(out)
    }

    pub(crate) fn read_bytes_into(
        &self,
        offset: u64,
        length: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), String> {
        let end = offset
            .checked_add(length as u64)
            .ok_or_else(|| "读取偏移溢出".to_owned())?;
        if end > self.mmap.len() as u64 {
            return Err(format!("读取越界: offset=0x{offset:X} length=0x{length:X}"));
        }
        out.resize(length, 0);
        let mut done = 0usize;
        while done < length {
            let cur = (offset as usize) + done;
            let seg = cur / SEGMENT_SIZE;
            let rel = cur % SEGMENT_SIZE;
            let take = (length - done).min(SEGMENT_SIZE - rel);
            out[done..done + take].copy_from_slice(&self.mmap[cur..cur + take]);
            if seg < self.segment_count() && rel < SEGMENT_HEADER_SIZE {
                let enc = take.min(SEGMENT_HEADER_SIZE - rel);
                let hdr = self.segment_header(seg)?;
                out[done..done + enc].copy_from_slice(&hdr[rel..rel + enc]);
            }
            done += take;
        }
        Ok(())
    }

    pub(super) fn read_body_uncached(&self, group: usize) -> Result<Vec<u8>, String> {
        self.read_body_checked(group, Default::default())
    }

    fn read_body_checked(&self, group: usize, cancel: SearchCancel<'_>) -> Result<Vec<u8>, String> {
        let mut lcg_buf = Vec::new();
        let mut decomp = Decompress::new(true);
        let mut body = Vec::new();
        self.read_body_into_checked(group, &mut lcg_buf, &mut decomp, &mut body, cancel)?;
        Ok(body)
    }

    pub(super) fn read_body_into(
        &self,
        group: usize,
        lcg_buf: &mut Vec<u8>,
        decomp: &mut Decompress,
        body: &mut Vec<u8>,
    ) -> Result<(), String> {
        self.read_body_into_checked(group, lcg_buf, decomp, body, Default::default())
    }

    fn read_body_into_checked(
        &self,
        group: usize,
        lcg_buf: &mut Vec<u8>,
        decomp: &mut Decompress,
        body: &mut Vec<u8>,
        cancel: SearchCancel<'_>,
    ) -> Result<(), String> {
        if cancel.is_cancelled() {
            return Err("已取消读取".into());
        }
        let expected = self.read_group_bytes(group, lcg_buf)?;
        Self::inflate_group(lcg_buf, expected, decomp, body, cancel)?;
        if body.len() != expected {
            return Err(format!(
                "分组 {group} 解压长度不符: got={} expected={expected}",
                body.len()
            ));
        }
        Ok(())
    }

    fn read_group_bytes(&self, group: usize, bytes: &mut Vec<u8>) -> Result<usize, String> {
        if group >= self.groups.len() {
            return Err(format!("分组索引越界: {group}"));
        }
        let prev = if group > 0 {
            self.groups[group - 1].0 as usize
        } else {
            0
        };
        let (end, expected) = self.groups[group];
        self.read_bytes_into(
            (self.body_offset + prev) as u64,
            (end as usize).saturating_sub(prev),
            bytes,
        )?;
        Ok(expected as usize)
    }

    fn inflate_group(
        compressed: &mut [u8],
        expected: usize,
        decoder: &mut Decompress,
        body: &mut Vec<u8>,
        cancel: SearchCancel<'_>,
    ) -> Result<(), String> {
        if cancel.is_cancelled() {
            return Err("已取消解压".into());
        }
        lcg::core(compressed, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("mAIn"));
        if cancel.0.is_some() {
            lcg::zlib_decompress_into_while(
                compressed,
                expected,
                decoder,
                body,
                Some(&|| !cancel.is_cancelled()),
            )
        } else {
            lcg::zlib_decompress_into(compressed, expected, decoder, body)
        }
    }

    pub fn read_body(&self, group: usize) -> Result<Arc<[u8]>, String> {
        self.read_cached_body_checked(group, Default::default())
    }

    fn read_cached_body_checked(
        &self,
        group: usize,
        cancel: SearchCancel<'_>,
    ) -> Result<Arc<[u8]>, String> {
        {
            let mut guard = self.body_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.get(group) {
                return Ok(cached);
            }
        }
        let body: Arc<[u8]> = Arc::from(self.read_body_checked(group, cancel)?);
        let mut guard = self.body_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(group, Arc::clone(&body));
        Ok(body)
    }

    pub fn pool_a(&self) -> &[u8] {
        &self.str_a
    }

    pub(crate) fn pool_w(&self) -> &WideStringPool {
        &self.str_w
    }

    pub fn is_valid_string_id(&self, magic_offset: i32) -> bool {
        is_valid_pool_string_id(&self.str_a, &self.str_w, magic_offset)
    }

    pub fn resolve_string(&self, index: i32) -> String {
        if index >= 0 && (index & 1) == 1 {
            let byte_off = ((index as usize) >> 1) * 2;
            let raw = self.str_w.read_cstr(byte_off, false);
            if self.repairs_korean_text()
                && byte_off < (self.base_str_w_len & !1)
                && !raw.is_ascii()
                && raw.chars().any(|ch| matches!(ch, '\u{4e00}'..='\u{9fff}'))
                && let Some(text) = self
                    .repaired_wide_cache
                    .get_or_repair(&self.str_w, index, &raw)
            {
                return text;
            }
            return raw;
        }
        resolve_from_pools(&self.str_a, &self.str_w, index, self.ansi_encoding)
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

    #[cfg(feature = "gui")]
    pub(in crate::core::archive) fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch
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

    pub(super) fn entry_name(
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
        let row = self.find_row(path)?;
        let rec = &self.records[row];
        let decode = |raw: &[u8]| {
            decode_solid_str(
                path,
                raw,
                rec.data_type == 3,
                self.ansi_encoding,
                self.repairs_korean_text(),
                cancel,
            )
        };
        if let Some(bytes) = self.edits.get(&row) {
            return decode(bytes);
        }
        let size = rec.data_size as usize;
        if size == 0 {
            return None;
        }
        let start = rec.data_offset as usize;
        let range = start..start.checked_add(size)?;
        // Oversized tables cannot share the interactive group cache. Avoid
        // copying them into an Arc and evicting the current working set.
        if size > SOLID_CACHE_BYTES {
            decode(
                self.read_body_checked(rec.group_index as usize, cancel)
                    .ok()?
                    .get(range)?,
            )
        } else {
            decode(
                self.read_cached_body_checked(rec.group_index as usize, cancel)
                    .ok()?
                    .get(range)?,
            )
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
                if let Some(rec) = self.find(cand) {
                    let raw = lcg::serial_read(|| self.read_by_path(cand));
                    let parsed = parse_nkpi_n_string_pairs(
                        &raw,
                        rec.data_type as i32,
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
            let Some(row) = self.find_row(path) else {
                continue;
            };
            let rec = self.records[row];
            let is_utf16_type3 = rec.data_type == 3;
            if let Some(edited) = self.edits.get(&row) {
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
                    .entry(rec.group_index as usize)
                    .or_default()
                    .push(StrScanJob {
                        path,
                        offset: rec.data_offset as usize,
                        size: rec.data_size as usize,
                        utf16: is_utf16_type3,
                        hashes,
                    });
            }
        }
        scan_str_groups(by_group, self.ansi_encoding, cancel, |group| {
            self.read_body_checked(group, cancel).ok()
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
        self.body_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub(crate) fn find_row(&self, path_lower: &str) -> Option<usize> {
        self.path_index.find_row(path_lower)
    }

    pub fn find(&self, path_lower: &str) -> Option<&ProtectedRecord> {
        let idx = self.find_row(path_lower)?;
        self.records.get(idx)
    }

    pub(in crate::core::archive) fn mapped_bytes(&self) -> &[u8] {
        &self.mmap
    }

    pub(in crate::core::archive) fn mapped_file(&self) -> Arc<Mmap> {
        Arc::clone(&self.mmap)
    }

    pub fn can_edit(&self) -> bool {
        self.editable
    }

    pub fn supports_tree_ops(&self) -> bool {
        self.editable
    }

    /// Checks whether `build_nkpi_hash_block` produces a semantically compatible HSrm block
    /// relative to the archive's original on-disk block (same relative order on shared sorted IDs;
    /// pair order is irrelevant because the client loads pairs into an unordered hash set).
    /// Cached per archive instance.
    pub(crate) fn check_hash_block_compatible(&self) -> Result<(), String> {
        self.hash_reproducible
            .get_or_init(|| {
                if self.hash_size == 0 {
                    return Ok(());
                }
                let table_size = self.original_file_count.saturating_mul(RECORD_SIZE);
                let hash_offset = TABLE_START.saturating_add(table_size);
                let orig_tbl = self.read_bytes(TABLE_START as u64, table_size)?;
                let orig_hash = self.read_bytes(hash_offset as u64, self.hash_size)?;
                let mut pairs = Vec::with_capacity(self.original_file_count);
                for chunk in orig_tbl.as_chunks::<RECORD_SIZE>().0 {
                    let name_id = read_u32_le(chunk, 0) as i32;
                    let dir_id = read_u32_le(chunk, 4) as i32;
                    pairs.push((name_id, dir_id));
                }
                super::nkpi::archive::verify_hash_id_order(
                    orig_hash,
                    &pairs,
                    &self.str_a,
                    &self.str_w,
                    encoding_from_codepage(self.codepage),
                    lcg::seed_from_key_alt("HSrm"),
                )
            })
            .clone()
    }

    #[cfg(all(test, feature = "gui"))]
    pub(crate) fn hash_block_diagnostics(&self) -> String {
        if self.hash_size == 0 {
            return "hash_size == 0".into();
        }
        let table_size = self.original_file_count.saturating_mul(RECORD_SIZE);
        let hash_offset = TABLE_START.saturating_add(table_size);
        let orig_tbl = match self.read_bytes(TABLE_START as u64, table_size) {
            Ok(b) => b,
            Err(e) => return format!("read orig_tbl failed: {e}"),
        };
        let orig_hash = match self.read_bytes(hash_offset as u64, self.hash_size) {
            Ok(b) => b,
            Err(e) => return format!("read orig_hash failed: {e}"),
        };
        let mut pairs = Vec::with_capacity(self.original_file_count);
        for chunk in orig_tbl.as_chunks::<RECORD_SIZE>().0 {
            let name_id = read_u32_le(chunk, 0) as i32;
            let dir_id = read_u32_le(chunk, 4) as i32;
            pairs.push((name_id, dir_id));
        }
        let dir_encoding = encoding_from_codepage(self.codepage);
        let diag = super::nkpi::archive::diagnose_nkpi_hash_block(
            &format!("Protected(cp={})", self.codepage),
            &pairs,
            &orig_hash,
            &self.str_a,
            &self.str_w,
            dir_encoding,
            lcg::seed_from_key_alt("HSrm"),
        );
        self.str_w.trim_cache();
        diag
    }

    pub(crate) fn structure_modified(&self) -> bool {
        self.records.len() != self.original_file_count
            || self
                .records
                .iter()
                .enumerate()
                .any(|(i, r)| r.original_index != Some(i))
    }

    pub(crate) fn has_edits(&self) -> bool {
        self.structure_modified() || !self.edits.is_empty()
    }

    /// Returns whether existing type-1 scripts in this archive carry the 2-byte `0xB0 0xD0` header.
    pub(crate) fn scripts_use_magic(&self) -> bool {
        *self.scripts_use_magic_cache.get_or_init(|| {
            for (idx, rec) in self.records.iter().enumerate() {
                if rec.original_index.is_some() && rec.data_type == 1 {
                    let raw = self.read_record(idx);
                    if raw.len() >= 2
                        && let Some((has_magic, _)) = split_token_stream(&raw)
                    {
                        return has_magic;
                    }
                }
            }
            true
        })
    }

    pub fn is_modified(&self, path: &str) -> bool {
        self.find_row(path).is_some_and(|idx| {
            self.edits.contains_key(&idx)
                || self
                    .records
                    .get(idx)
                    .is_some_and(|r| r.original_index.is_none())
        })
    }

    pub(crate) fn lookup_existing_string_ids(&self, queries: &[(&str, bool)]) -> Vec<Option<i32>> {
        lookup_pool_string_ids(
            &self.str_a,
            &self.str_w,
            self.ansi_encoding,
            self.repaired_ids(),
            queries,
        )
    }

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
                super::nkpi::archive::index_appended_wide_pool(
                    &mut self.intern_cache,
                    bytes,
                    old_len,
                );
            } else {
                self.intern_cache.clear();
            }
        }
    }
}

impl crate::core::archive::nkpi::decompiler::NkpiMutablePool for ProtectedArchive {
    fn is_valid_string_id(&self, id: i32) -> bool {
        ProtectedArchive::is_valid_string_id(self, id)
    }

    fn intern_string(&mut self, text: &str) -> Result<i32, String> {
        ProtectedArchive::intern_string(self, text)
    }

    fn intern_batch(&mut self, texts: &[&str]) -> Result<Vec<i32>, (usize, String)> {
        ProtectedArchive::intern_batch(self, texts)
    }
}

impl ProtectedArchive {
    fn has_referenced_new_strings(&self) -> bool {
        if self.str_w.len() <= self.base_str_w_len {
            return false;
        }
        self.edits.iter().any(|(&idx, bytes)| {
            self.records.get(idx).is_some_and(|r| {
                r.data_type == 1
                    || (r.data_type == 0 && super::nkpi::decompiler::is_nkpi_script(bytes))
            }) && script_references_wide_after(bytes, self.base_str_w_len)
        })
    }

    pub(crate) fn check_script(&self, bytes: &[u8]) -> Result<(), String> {
        let Some((_, tokens)) = split_token_stream(bytes) else {
            return Err("分段保护 PVF 脚本的 token 对齐或字符串引用无效".into());
        };
        let (pairs_ok, bad_refs) =
            validate_nkpi_script_tokens(tokens, |id| self.is_valid_string_id(id));
        if !pairs_ok || bad_refs > 0 {
            return Err("分段保护 PVF 脚本的 token 对齐或字符串引用无效".into());
        }
        Ok(())
    }

    pub fn write_file_by_path(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        let (index, edit) = self.prepare_replacement(path, data)?;
        self.apply_replacement(index, edit);
        Ok(())
    }

    fn validate_payload_for_type(&self, data_type: u32, data: &[u8]) -> Result<(), String> {
        if data.len() > i32::MAX as usize {
            return Err("分段保护 PVF 条目超过大小上限".into());
        }
        if data_type == 1 || (data_type == 0 && super::nkpi::decompiler::is_nkpi_script(data)) {
            self.check_script(data)?;
        } else if data_type == 3 && encoding_rs::UTF_16LE.decode_with_bom_removal(data).1 {
            return Err("分段保护 PVF 条目包含无效的 UTF-16LE 文本".into());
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
            return Err("分段保护 PVF 布局不完整，无法编辑".into());
        }
        let idx = self
            .find_row(path)
            .ok_or_else(|| format!("条目不存在: {path}"))?;
        let rec = self.records[idx];
        if rec.group_index == NEW_PROTECTED_GROUP {
            self.validate_payload_for_type(rec.data_type, data)?;
            return Ok((idx, Some(data)));
        }
        if data.len() > i32::MAX as usize {
            return Err("分段保护 PVF 条目超过大小上限".into());
        }
        let body = self.read_body(rec.group_index as usize)?;
        let start = rec.data_offset as usize;
        let end = start.saturating_add(rec.data_size as usize);
        if end > body.len() {
            return Err(format!("分段保护 PVF 条目越界: {path}"));
        }
        let original = &body[start..end];
        if original == data {
            return Ok((idx, None));
        }
        self.validate_payload_for_type(rec.data_type, data)?;
        Ok((idx, Some(data)))
    }

    /// Resolves and validates the `data_type` and payload for a brand-new Segmented Protected entry.
    pub(crate) fn validate_new_entry(
        &self,
        path: &str,
        bytes: &[u8],
        data_type: Option<u32>,
    ) -> Result<u32, String> {
        if !self.supports_tree_ops() {
            return Err("分段保护 PVF 布局不完整，不支持新增条目".into());
        }
        let norm = crate::core::catalog::normalize_rel_path(path);
        validate_rel_path_segments(&norm)?;
        let resolved_type = data_type.unwrap_or_else(|| {
            infer_nkpi_data_type(&norm, bytes, true, |b| self.check_script(b).is_ok())
        });
        if resolved_type > 4 {
            return Err(format!("分段保护 PVF 不支持条目类型 {resolved_type}"));
        }
        self.validate_payload_for_type(resolved_type, bytes)?;
        Ok(resolved_type)
    }

    pub(crate) fn entry_data_type(&self, path: &str) -> Option<u32> {
        self.find(path).map(|r| r.data_type)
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
    /// once at the end. On any error, all state (`records`, `edits`, `str_a`, `str_w`) is rolled back.
    pub(crate) fn insert_new_files(
        &mut self,
        items: &[NewEntrySpec<'_>],
    ) -> Result<Vec<InsertedEntry>, String> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if !self.supports_tree_ops() {
            return Err("分段保护 PVF 布局不完整，不支持新增条目".into());
        }
        let mut validated = Vec::with_capacity(items.len());
        let mut seen = FxHashSet::default();
        for item in items {
            let norm = crate::core::catalog::normalize_rel_path(item.path);
            validate_rel_path_segments(&norm)?;
            if self.find_row(&norm).is_some() {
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
        let saved_records = self.records.len();
        let dir_encoding = encoding_from_codepage(self.codepage);
        let mut inserted = Vec::with_capacity(validated.len());

        let apply_res: Result<(), String> = (|| {
            for (norm, bytes, dt) in &validated {
                let (dir_part, name_part) = norm.rsplit_once('/').unwrap_or(("", norm.as_str()));
                let dir_id = if dir_part.is_empty() {
                    -1i32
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
                let idx = self.records.len();
                self.records.push(ProtectedRecord {
                    name_index: name_id as u32,
                    dir_index: dir_id as u32,
                    group_index: NEW_PROTECTED_GROUP,
                    data_offset: 0,
                    data_size: bytes.len() as u32,
                    data_type: *dt,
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
            for idx in saved_records..self.records.len() {
                self.edits.remove(&idx);
            }
            self.records.truncate(saved_records);
            self.str_a.truncate(saved_a);
            self.path_pool_cache.clear();
            self.rollback_wide_pool(saved_w);
            return Err(err);
        }

        self.file_count = self.records.len();
        self.path_index = Arc::new(
            self.path_index.with_edited_rows(
                (0..saved_records)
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

    /// Updates an existing entry or appends a brand-new entry into this Segmented Protected PVF.
    /// Returns `true` only when a brand-new directory row is inserted.
    pub fn try_upsert_file_with_type(
        &mut self,
        path: &str,
        bytes: &[u8],
        data_type: Option<u32>,
    ) -> Result<bool, String> {
        if self.find_row(path).is_some() {
            self.write_file_by_path(path, bytes)?;
            return Ok(false);
        }
        let norm = crate::core::catalog::normalize_rel_path(path);
        if self.find_row(&norm).is_some() {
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
    ) -> Vec<RemovedProtectedFile> {
        if !self.supports_tree_ops() {
            return Vec::new();
        }
        let mut rows: Vec<usize> = paths.into_iter().filter_map(|p| self.find_row(p)).collect();
        if rows.is_empty() {
            return Vec::new();
        }
        let orig_len = self.records.len();
        let mut removed_mask = vec![false; orig_len];
        rows.retain(|&r| {
            if removed_mask[r] {
                false
            } else {
                removed_mask[r] = true;
                true
            }
        });

        let mut removed_by_orig: HashMap<usize, (String, ProtectedRecord, Option<Vec<u8>>)> =
            HashMap::with_capacity(rows.len());
        let mut old_edits = std::mem::take(&mut self.edits);
        let mut new_records = Vec::with_capacity(orig_len.saturating_sub(rows.len()));
        let mut old_to_new: Vec<Option<usize>> = vec![None; orig_len];
        let mut touched_lst = false;
        let mut touched_str = false;
        for (old_idx, rec) in self.records.drain(..).enumerate() {
            if removed_mask[old_idx] {
                let path = self.path_index.path_string(old_idx);
                touched_lst |=
                    is_list_like_path(&path) || super::classic::tables::is_lst_file_path(&path);
                touched_str |= is_string_link_table(&path) || path.ends_with(".str");
                removed_by_orig.insert(old_idx, (path, rec, old_edits.remove(&old_idx)));
            } else {
                let new_idx = new_records.len();
                old_to_new[old_idx] = Some(new_idx);
                new_records.push(rec);
            }
        }
        for (old_idx, bytes) in old_edits {
            if let Some(new_idx) = old_to_new.get(old_idx).copied().flatten() {
                self.edits.insert(new_idx, bytes);
            }
        }
        self.records = new_records;
        self.file_count = self.records.len();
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
                let (path, record, override_data) = removed_by_orig
                    .remove(&orig)
                    .expect("removed protected row");
                RemovedProtectedFile {
                    index: slots.remove(orig),
                    path,
                    record,
                    override_data,
                }
            })
            .collect()
    }

    pub(crate) fn restore_files<'a>(
        &mut self,
        records: impl IntoIterator<Item = &'a RemovedProtectedFile>,
    ) {
        let records: Vec<&RemovedProtectedFile> = records.into_iter().collect();
        if records.is_empty() {
            return;
        }
        let end = self.records.len() + records.len();
        let mut slots = DirectorySlots::full(end);
        let mut remaining = end;
        let mut insertions: Vec<(usize, &RemovedProtectedFile)> = records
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

        let old_records = std::mem::take(&mut self.records);
        let mut old_edits = std::mem::take(&mut self.edits);
        let mut new_records = Vec::with_capacity(end);
        let mut ins_iter = insertions.into_iter().peekable();
        let mut old_iter = old_records.into_iter().enumerate();
        for new_idx in 0..end {
            if let Some((_, r)) = ins_iter.next_if(|&(slot, _)| slot == new_idx) {
                new_records.push(r.record);
                if let Some(bytes) = &r.override_data {
                    self.edits.insert(new_idx, bytes.clone());
                }
            } else if let Some((oi, rec)) = old_iter.next() {
                new_records.push(rec);
                if let Some(bytes) = old_edits.remove(&oi) {
                    self.edits.insert(new_idx, bytes);
                }
            }
        }
        self.records = new_records;
        self.file_count = self.records.len();
        self.lst_cache.take();
        self.lst_paths.take();
        self.string_links.take();
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
    }

    fn invalidate_tree_caches(&mut self, path: &str) {
        self.lst_paths.take();
        if is_list_like_path(path) || super::classic::tables::is_lst_file_path(path) {
            self.lst_cache.take();
        }
        if is_string_link_table(path) || path.ends_with(".str") {
            self.string_links.take();
        }
    }

    pub(crate) fn apply_replacement(&mut self, index: usize, edit: Option<&[u8]>) {
        if let Some(edit) = edit {
            self.edits.insert(index, edit.to_vec());
        } else if self
            .records
            .get(index)
            .is_some_and(|r| r.group_index == NEW_PROTECTED_GROUP)
        {
            // Never drop the sole backing payload of a newly inserted entry.
        } else {
            self.edits.remove(&index);
        }
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
        if index < self.path_index.row_count() {
            let path = self.path_index.path_string(index);
            if super::classic::tables::is_lst_file_path(&path) {
                self.lst_cache.take();
            }
            if is_string_link_table(&path) || path.ends_with(".str") {
                self.string_links.take();
            }
        }
    }

    pub fn save(&self, out: &Path, progress: &AtomicU32) -> Result<(), String> {
        self.save_replacing_diagnosed(out, progress)
            .map_err(|e| e.message)
    }

    pub(crate) fn save_replacing_diagnosed(
        &self,
        out: &Path,
        progress: &AtomicU32,
    ) -> Result<(), super::ArchiveSaveError> {
        self.save_diagnosed_with_deleted(out, progress, Publish::Replace, &[])
            .map(|_| ())
    }

    pub(in crate::core::archive) fn save_diagnosed_with_deleted(
        &self,
        out: &Path,
        progress: &AtomicU32,
        publish: Publish,
        deleted_paths: &[String],
    ) -> Result<SolidArchiveSaveReport, super::ArchiveSaveError> {
        if !self.can_edit() {
            return Err("分段保护 PVF 布局不完整，无法另存".into());
        }
        // Output rows and their resolved paths are checked against this workspace
        // before publication. The metadata-only reopen has no searchable path index.
        if let Some(path) = deleted_paths
            .iter()
            .find(|path| self.find_row(path).is_some())
        {
            return Err(super::ArchiveSaveError::new(
                "prepare",
                format!("已删除的条目仍出现在分段保护 PVF 工作区中: {path}"),
            ));
        }
        if !self.has_edits() {
            let preserved_payload_issues = super::write_verified_archive_copy(
                Some(&self.path),
                out,
                publish,
                |file| file.write_all(&self.mmap),
                |path| match publish {
                    Publish::Replace => Ok(0),
                    Publish::New | Publish::BackUp(_) => {
                        self.verify_saved(path, self.groups.len(), false)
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
            return self.save_rebuilt(out, progress, publish);
        }

        let raw_head = self
            .read_bytes(0, 0x30)
            .map_err(|e| super::ArchiveSaveError::new("prepare", e))?;
        let mut header = lcg::transform(&raw_head, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("iNfO"));
        let grpi_size = self.groups.len() * 8;
        let grpi_offset = self.body_offset - grpi_size;
        let mut metadata = self
            .read_bytes(48, grpi_offset - 48)
            .map_err(|e| super::ArchiveSaveError::new("prepare", e))?;

        let needs_pool_rewrite =
            self.has_referenced_new_strings() || self.str_a.len() > self.base_str_a_len;
        if needs_pool_rewrite {
            let name_start_in_meta = self.original_file_count * RECORD_SIZE + self.hash_size;
            let orig_name_bytes = &metadata[name_start_in_meta..];
            let new_name_bytes =
                encode_info_string_pools(orig_name_bytes, self.codepage, &self.str_a, &self.str_w)
                    .map_err(|e| {
                        super::ArchiveSaveError::new("prepare", format!("重编码字符串池失败: {e}"))
                    })?;
            let new_name_len = size_field(new_name_bytes.len()).map_err(|e| {
                super::ArchiveSaveError::new("prepare", format!("重编码字符串池失败: {e}"))
            })?;
            header[44..48].copy_from_slice(&new_name_len);
            metadata.truncate(name_start_in_meta);
            metadata.extend_from_slice(&new_name_bytes);
        }
        let new_body_offset = 48 + metadata.len() + grpi_size;

        let mut edited_groups: HashMap<usize, Vec<usize>> = HashMap::new();
        for &index in self.edits.keys() {
            edited_groups
                .entry(self.records[index].group_index as usize)
                .or_default();
        }
        for (idx, rec) in self.records.iter().enumerate() {
            if let Some(entries) = edited_groups.get_mut(&(rec.group_index as usize)) {
                entries.push(idx);
            }
        }

        let seg_count = self.segment_count();
        let min_client_len = if seg_count > 0 {
            (seg_count - 1) * SEGMENT_SIZE + SEGMENT_HEADER_SIZE
        } else {
            0
        };
        let needs_client_pad = seg_count > 0 && self.mmap.len() >= min_client_len;

        let preserved_payload_issues = super::write_verified_archive_copy(
            Some(&self.path),
            out,
            publish,
            move |file| {
                {
                    let mut writer = BufWriter::new(&mut *file);
                    writer.seek(SeekFrom::Start(new_body_offset as u64))?;
                    let mut boundaries = Vec::with_capacity(grpi_size);
                    let mut total_size = 0usize;
                    let mut raw_comp = Vec::new();
                    let group_total = self.groups.len().max(1);
                    for (group, &(end_off, plain_u32)) in self.groups.iter().enumerate() {
                        let mut plain_size = plain_u32 as usize;
                        if let Some(indices) = edited_groups.get_mut(&group) {
                            let plain = self.rebuild_group(group, indices, &mut metadata, false)?;
                            plain_size = plain.len();
                            let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
                            encoder.write_all(&plain)?;
                            let mut compressed = encoder.finish()?;
                            lcg::core(
                                &mut compressed,
                                lcg::MAGIC_MAIN,
                                lcg::seed_from_key_alt("mAIn"),
                            );
                            writer.write_all(&compressed)?;
                            total_size += compressed.len();
                        } else {
                            let prev = if group > 0 {
                                self.groups[group - 1].0 as usize
                            } else {
                                0
                            };
                            let comp_len = (end_off as usize).saturating_sub(prev);
                            self.read_bytes_into(
                                (self.body_offset + prev) as u64,
                                comp_len,
                                &mut raw_comp,
                            )
                            .map_err(io::Error::other)?;
                            writer.write_all(&raw_comp)?;
                            total_size += raw_comp.len();
                        }
                        boundaries.extend_from_slice(&size_field(total_size)?);
                        boundaries.extend_from_slice(&size_field(plain_size)?);
                        progress.store((90 * (group + 1) / group_total) as u32, Ordering::Relaxed);
                    }
                    let logical_len = new_body_offset + total_size;
                    if needs_client_pad && logical_len < min_client_len {
                        let mut pad_rem = min_client_len - logical_len;
                        let zeros = [0u8; 8192];
                        while pad_rem > 0 {
                            let chunk = pad_rem.min(zeros.len());
                            writer.write_all(&zeros[..chunk])?;
                            pad_rem -= chunk;
                        }
                    }
                    header[32..36].copy_from_slice(&size_field(total_size)?);
                    lcg::core(&mut header, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("iNfO"));
                    lcg::core(&mut boundaries, lcg::MAGIC_MAIN, GROUP_INDEX_STATE);
                    writer.seek(SeekFrom::Start(0))?;
                    writer.write_all(&header)?;
                    writer.write_all(&metadata)?;
                    writer.write_all(&boundaries)?;
                    writer.flush()?;
                }

                self.encrypt_segments_in_place(file, progress)
            },
            |path| self.verify_saved(path, self.groups.len(), needs_pool_rewrite),
        )?;
        progress.store(100, Ordering::Relaxed);
        Ok(SolidArchiveSaveReport {
            groups: self.groups.len(),
            preserved_payload_issues,
        })
    }

    fn encrypt_segments_in_place(&self, file: &mut File, progress: &AtomicU32) -> io::Result<()> {
        let seg_count = self.segment_count();
        let final_len = file.seek(SeekFrom::End(0))? as usize;
        let max_keyed_len = seg_count.saturating_mul(SEGMENT_SIZE);
        if self.mmap.len() <= max_keyed_len && final_len > max_keyed_len {
            return Err(io::Error::other(format!(
                "保存后的分段保护 PVF 大小（{final_len} B）超出了 sk.dat 的 {seg_count} 段密钥容量（上限 {max_keyed_len} B）"
            )));
        }
        let mut seg_buf = vec![0u8; SEGMENT_HEADER_SIZE];
        for seg in 0..seg_count {
            let seg_start = seg.saturating_mul(SEGMENT_SIZE);
            if seg_start >= final_len {
                break;
            }
            let take = SEGMENT_HEADER_SIZE.min(final_len - seg_start);
            file.seek(SeekFrom::Start(seg_start as u64))?;
            file.read_exact(&mut seg_buf[..take])?;
            let key: [u8; 32] = self.segment_keys[seg * 32..(seg + 1) * 32]
                .try_into()
                .unwrap();
            let enc = aes256_cbc_encrypt_zero_iv(&seg_buf[..take], &key);
            file.seek(SeekFrom::Start(seg_start as u64))?;
            file.write_all(&enc)?;
            progress.store(
                90 + (9 * (seg + 1) / seg_count.max(1)) as u32,
                Ordering::Relaxed,
            );
        }
        Ok(())
    }

    fn save_rebuilt(
        &self,
        out: &Path,
        progress: &AtomicU32,
        publish: Publish,
    ) -> Result<SolidArchiveSaveReport, super::ArchiveSaveError> {
        #[cfg(test)]
        let trace = |stage, start: Instant| {
            if std::env::var_os("ARAD_FORGE_TRACE_PROTECTED_SAVE").is_some() {
                eprintln!(
                    "[protected save] {stage}: {:.2}s",
                    start.elapsed().as_secs_f64()
                );
            }
            Instant::now()
        };
        #[cfg(test)]
        let start = Instant::now();
        if self.records.is_empty() {
            return Err("分段保护 PVF 至少需要保留 1 个文件".into());
        }
        self.check_hash_block_compatible()
            .map_err(|e| super::ArchiveSaveError::new("prepare", e))?;
        #[cfg(test)]
        let start = trace("original hash", start);
        let raw_head = self
            .read_bytes(0, 0x30)
            .map_err(|e| super::ArchiveSaveError::new("prepare", e))?;
        let mut header = lcg::transform(&raw_head, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("iNfO"));
        let orig_grpi_size = self.groups.len() * 8;
        let orig_grpi_offset = self.body_offset - orig_grpi_size;
        let orig_name_start = 48 + self.original_file_count * RECORD_SIZE + self.hash_size;
        let orig_name_bytes = self
            .read_bytes(orig_name_start as u64, orig_grpi_offset - orig_name_start)
            .map_err(|e| super::ArchiveSaveError::new("prepare", e))?;

        let needs_pool_rewrite = self.has_referenced_new_strings()
            || self.str_a.len() > self.base_str_a_len
            || self.records.iter().any(|r| {
                r.original_index.is_none()
                    && ((((r.name_index as i32) >= 0 && (r.name_index & 1) == 1)
                        && ((r.name_index as usize) >> 1) * 2 >= self.base_str_w_len)
                        || (((r.dir_index as i32) >= 0 && (r.dir_index & 1) == 1)
                            && ((r.dir_index as usize) >> 1) * 2 >= self.base_str_w_len))
            });
        let new_name_bytes = if needs_pool_rewrite {
            encode_info_string_pools(&orig_name_bytes, self.codepage, &self.str_a, &self.str_w)
                .map_err(|e| {
                    super::ArchiveSaveError::new("prepare", format!("重编码字符串池失败: {e}"))
                })?
        } else {
            orig_name_bytes
        };
        #[cfg(test)]
        let start = trace("string pools", start);

        let dir_encoding = encoding_from_codepage(self.codepage);
        let new_hash_bytes = if self.hash_size > 0 {
            let pairs: Vec<(i32, i32)> = self
                .records
                .iter()
                .map(|r| (r.name_index as i32, r.dir_index as i32))
                .collect();
            let built =
                build_nkpi_hash_block(&pairs, &self.str_a, &self.str_w, dir_encoding, |buf| {
                    lcg::core(buf, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("HSrm"));
                })
                .map_err(|e| {
                    super::ArchiveSaveError::new("prepare", format!("重建 HSrm 哈希表失败: {e}"))
                })?;
            self.str_w.trim_cache();
            built
        } else {
            Vec::new()
        };
        #[cfg(test)]
        let start = trace("new hash block", start);

        let orig_tbl = self
            .read_bytes(TABLE_START as u64, self.original_file_count * RECORD_SIZE)
            .map_err(|e| super::ArchiveSaveError::new("prepare", e))?;
        let mut orig_group_counts = vec![0usize; self.groups.len()];
        for chunk in orig_tbl.as_chunks::<RECORD_SIZE>().0 {
            let g = read_u32_le(chunk, 8) as usize;
            if let Some(c) = orig_group_counts.get_mut(g) {
                *c += 1;
            }
        }
        drop(orig_tbl);

        let mut by_orig_group: Vec<Vec<usize>> = vec![Vec::new(); self.groups.len()];
        let mut new_indices: Vec<usize> = Vec::new();
        for (idx, rec) in self.records.iter().enumerate() {
            if rec.group_index == NEW_PROTECTED_GROUP {
                new_indices.push(idx);
            } else if let Some(bucket) = by_orig_group.get_mut(rec.group_index as usize) {
                bucket.push(idx);
            }
        }
        let mut appended_groups: Vec<Vec<usize>> = Vec::new();
        let mut cur_sum = 0usize;
        for idx in new_indices {
            let size = self
                .edits
                .get(&idx)
                .map_or(self.records[idx].data_size as usize, Vec::len)
                .max(1);
            if appended_groups.is_empty()
                || (cur_sum > 0 && cur_sum.saturating_add(size) > NEW_GROUP_MAX_BYTES)
            {
                appended_groups.push(Vec::new());
                cur_sum = 0;
            }
            appended_groups.last_mut().unwrap().push(idx);
            cur_sum = cur_sum.saturating_add(size);
        }

        enum GroupPlan {
            CopyOriginal(usize, Vec<usize>),
            RebuildOriginal(usize, Vec<usize>, bool),
            BuildNew(Vec<usize>),
        }
        let mut group_plans = Vec::with_capacity(self.groups.len() + appended_groups.len());
        for (g, bucket) in by_orig_group.into_iter().enumerate() {
            if bucket.is_empty() {
                continue;
            }
            let any_edited = bucket.iter().any(|idx| self.edits.contains_key(idx));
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
        let new_table_size = self.records.len() * RECORD_SIZE;
        let new_grpi_size = new_group_count * 8;
        let new_body_offset =
            48 + new_table_size + new_hash_bytes.len() + new_name_bytes.len() + new_grpi_size;

        let mut new_table = vec![0u8; new_table_size];
        for (idx, rec) in self.records.iter().enumerate() {
            let row = idx * RECORD_SIZE;
            new_table[row..row + 4].copy_from_slice(&rec.name_index.to_le_bytes());
            new_table[row + 4..row + 8].copy_from_slice(&rec.dir_index.to_le_bytes());
            new_table[row + 20..row + 24].copy_from_slice(&rec.data_type.to_le_bytes());
        }

        let seg_count = self.segment_count();
        let min_client_len = if seg_count > 0 {
            (seg_count - 1) * SEGMENT_SIZE + SEGMENT_HEADER_SIZE
        } else {
            0
        };
        let needs_client_pad = seg_count > 0 && self.mmap.len() >= min_client_len;
        #[cfg(test)]
        let start = trace("group plan", start);

        let preserved_payload_issues = super::write_verified_archive_copy(
            Some(&self.path),
            out,
            publish,
            move |file| {
                {
                    let mut writer = BufWriter::new(&mut *file);
                    writer.seek(SeekFrom::Start(new_body_offset as u64))?;
                    let mut boundaries = Vec::with_capacity(new_grpi_size);
                    let mut total_size = 0usize;
                    let mut raw_comp = Vec::new();
                    let group_total = group_plans.len().max(1);
                    for (new_gidx, plan) in group_plans.into_iter().enumerate() {
                        let g_u32 = size_field(new_gidx)?;
                        let plain_size = match plan {
                            GroupPlan::CopyOriginal(old_g, bucket) => {
                                for idx in bucket {
                                    let rec = self.records[idx];
                                    let row = idx * RECORD_SIZE;
                                    new_table[row + 8..row + 12].copy_from_slice(&g_u32);
                                    new_table[row + 12..row + 16]
                                        .copy_from_slice(&rec.data_offset.to_le_bytes());
                                    new_table[row + 16..row + 20]
                                        .copy_from_slice(&rec.data_size.to_le_bytes());
                                }
                                let prev = if old_g > 0 {
                                    self.groups[old_g - 1].0 as usize
                                } else {
                                    0
                                };
                                let comp_len = (self.groups[old_g].0 as usize).saturating_sub(prev);
                                self.read_bytes_into(
                                    (self.body_offset + prev) as u64,
                                    comp_len,
                                    &mut raw_comp,
                                )
                                .map_err(io::Error::other)?;
                                writer.write_all(&raw_comp)?;
                                total_size += raw_comp.len();
                                self.groups[old_g].1 as usize
                            }
                            GroupPlan::RebuildOriginal(old_g, mut bucket, drop_gaps) => {
                                for &idx in &bucket {
                                    let row = idx * RECORD_SIZE;
                                    new_table[row + 8..row + 12].copy_from_slice(&g_u32);
                                }
                                let plain = self.rebuild_group(
                                    old_g,
                                    &mut bucket,
                                    &mut new_table,
                                    drop_gaps,
                                )?;
                                let p_len = plain.len();
                                let mut encoder =
                                    ZlibEncoder::new(Vec::new(), Compression::default());
                                encoder.write_all(&plain)?;
                                let mut compressed = encoder.finish()?;
                                lcg::core(
                                    &mut compressed,
                                    lcg::MAGIC_MAIN,
                                    lcg::seed_from_key_alt("mAIn"),
                                );
                                writer.write_all(&compressed)?;
                                total_size += compressed.len();
                                p_len
                            }
                            GroupPlan::BuildNew(bucket) => {
                                let mut plain = Vec::new();
                                let mut last_off = 0usize;
                                for idx in bucket {
                                    let bytes =
                                        self.edits.get(&idx).map(Vec::as_slice).unwrap_or(&[]);
                                    last_off = plain.len();
                                    let row = idx * RECORD_SIZE;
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
                                let mut encoder =
                                    ZlibEncoder::new(Vec::new(), Compression::default());
                                encoder.write_all(&plain)?;
                                let mut compressed = encoder.finish()?;
                                lcg::core(
                                    &mut compressed,
                                    lcg::MAGIC_MAIN,
                                    lcg::seed_from_key_alt("mAIn"),
                                );
                                writer.write_all(&compressed)?;
                                total_size += compressed.len();
                                p_len
                            }
                        };
                        boundaries.extend_from_slice(&size_field(total_size)?);
                        boundaries.extend_from_slice(&size_field(plain_size)?);
                        progress.store(
                            (90 * (new_gidx + 1) / group_total) as u32,
                            Ordering::Relaxed,
                        );
                    }
                    let logical_len = new_body_offset + total_size;
                    if needs_client_pad && logical_len < min_client_len {
                        let mut pad_rem = min_client_len - logical_len;
                        let zeros = [0u8; 8192];
                        while pad_rem > 0 {
                            let chunk = pad_rem.min(zeros.len());
                            writer.write_all(&zeros[..chunk])?;
                            pad_rem -= chunk;
                        }
                    }
                    header[24..28].copy_from_slice(&size_field(self.records.len())?);
                    header[32..36].copy_from_slice(&size_field(total_size)?);
                    header[36..40].copy_from_slice(&size_field(new_group_count)?);
                    header[40..44].copy_from_slice(&size_field(new_hash_bytes.len())?);
                    header[44..48].copy_from_slice(&size_field(new_name_bytes.len())?);
                    lcg::core(&mut header, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("iNfO"));
                    lcg::core(&mut boundaries, lcg::MAGIC_MAIN, GROUP_INDEX_STATE);
                    writer.seek(SeekFrom::Start(0))?;
                    writer.write_all(&header)?;
                    writer.write_all(&new_table)?;
                    writer.write_all(&new_hash_bytes)?;
                    writer.write_all(&new_name_bytes)?;
                    writer.write_all(&boundaries)?;
                    writer.flush()?;
                }

                let result = self.encrypt_segments_in_place(file, progress);
                #[cfg(test)]
                trace("write", start);
                result
            },
            |path| self.verify_saved(path, new_group_count, needs_pool_rewrite),
        )?;
        progress.store(100, Ordering::Relaxed);
        Ok(SolidArchiveSaveReport {
            groups: new_group_count,
            preserved_payload_issues,
        })
    }

    fn rebuild_group(
        &self,
        group: usize,
        indices: &mut [usize],
        metadata: &mut [u8],
        drop_gaps: bool,
    ) -> io::Result<Vec<u8>> {
        let original = self.read_body(group).map_err(io::Error::other)?;
        if original.len() != self.groups[group].1 as usize {
            return Err(io::Error::other(format!(
                "分段保护 PVF 第 {group} 组解压长度不符"
            )));
        }
        indices.sort_unstable_by_key(|&idx| {
            let r = self.records[idx];
            (r.data_offset, r.data_size)
        });
        let mut update_row = |idx: usize, offset: usize, size: usize| -> io::Result<()> {
            let row = idx * RECORD_SIZE;
            metadata[row + 12..row + 16].copy_from_slice(&size_field(offset)?);
            metadata[row + 16..row + 20].copy_from_slice(&size_field(size)?);
            Ok(())
        };
        if indices.windows(2).any(|pair| {
            let a = self.records[pair[0]];
            let b = self.records[pair[1]];
            (a.data_offset as usize) + (a.data_size as usize) > b.data_offset as usize
        }) {
            // Shared/overlapping byte ranges are preserved verbatim for all unedited entries
            // even when `drop_gaps` is true.
            let mut plain = original.to_vec();
            for &idx in indices.iter() {
                if let Some(edit) = self.edits.get(&idx) {
                    update_row(idx, plain.len(), edit.len())?;
                    size_field(plain.len() + edit.len().max(1))?;
                    plain.extend_from_slice(edit);
                    if edit.is_empty() {
                        plain.push(0);
                    }
                } else {
                    let r = self.records[idx];
                    update_row(idx, r.data_offset as usize, r.data_size as usize)?;
                }
            }
            return Ok(plain);
        }

        let mut plain = Vec::with_capacity(original.len());
        let mut cursor = 0usize;
        let mut last_offset = 0usize;
        for &idx in indices.iter() {
            let r = self.records[idx];
            let start = r.data_offset as usize;
            let end = start + r.data_size as usize;
            if !drop_gaps {
                plain.extend_from_slice(&original[cursor..start]);
            }
            last_offset = plain.len();
            cursor = end;
            let bytes = self
                .edits
                .get(&idx)
                .map_or(&original[start..end], Vec::as_slice);
            update_row(idx, last_offset, bytes.len())?;
            size_field(last_offset + bytes.len())?;
            plain.extend_from_slice(bytes);
        }
        if !drop_gaps {
            plain.extend_from_slice(&original[cursor..]);
        }
        if last_offset == plain.len() {
            plain.push(0);
        }
        size_field(plain.len())?;
        Ok(plain)
    }

    fn verify_saved(
        &self,
        path: &Path,
        expected_groups: usize,
        pools_rewritten: bool,
    ) -> Result<usize, String> {
        #[cfg(test)]
        let trace = |stage, start: Instant| {
            if std::env::var_os("ARAD_FORGE_TRACE_PROTECTED_SAVE").is_some() {
                eprintln!(
                    "[protected verify] {stage}: {:.2}s",
                    start.elapsed().as_secs_f64()
                );
            }
            Instant::now()
        };
        #[cfg(test)]
        let start = Instant::now();
        let reopened = Self::read_archive(
            path,
            self.segment_keys.clone(),
            self.config_key,
            self.key_source.clone(),
            EncodingChoice::Fixed(self.ansi_encoding),
        )?;
        #[cfg(test)]
        let start = trace("open output", start);
        if !reopened.can_edit()
            || reopened.codepage != self.codepage
            || reopened.file_count != self.records.len()
            || reopened.group_count != expected_groups
        {
            return Err("分段保护 PVF 头或分组结构未通过回读校验".into());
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
            return Err("分段保护 PVF 字符串池未通过回读校验".into());
        }
        let (report, mismatch) = reopened.verify_contents(Some(self));
        #[cfg(test)]
        let start = trace("pools and all groups", start);
        if report.ok_groups != expected_groups {
            return Err(format!(
                "分段保护 PVF 分组回读校验异常（通过 {}/{expected_groups}，解压失败 {}，长度不符 {}）",
                report.ok_groups, report.inflate_errors, report.size_errors
            ));
        }
        if let Some(index) = mismatch {
            return Err(format!(
                "分段保护 PVF 条目回读不一致（第 {} 条）: {}",
                index + 1,
                self.path_index.path_string(index)
            ));
        }
        if report.invalid_entries != 0 || report.bad_string_refs != 0 {
            return Err(format!(
                "分段保护 PVF 回读校验有新增异常（条目 {}，字符串引用 {}）",
                report.invalid_entries, report.bad_string_refs
            ));
        }
        let directory_encoding = encoding_from_codepage(reopened.codepage);
        let resolve = |id: u32| {
            normalize_archive_path(&resolve_from_pools(
                &reopened.str_a,
                &reopened.str_w,
                id as i32,
                directory_encoding,
            ))
        };
        let path_matches = |index, record: &ProtectedRecord| {
            protected_path_matches(
                &self.path_index.path_string(index),
                &resolve(record.dir_index),
                &resolve(record.name_index),
            )
        };
        // A growing pool can make a formerly out-of-range path ID resolve, or extend
        // a previously unterminated string. Recheck those paths against the live index.
        let ansi_risk_from = if ansi_len > self.base_str_a_len {
            if self.str_a[..self.base_str_a_len].ends_with(&[0]) {
                self.base_str_a_len
            } else {
                0
            }
        } else {
            usize::MAX
        };
        let wide_risk_from = if wide_len > self.base_str_w_len {
            let mut end = Vec::new();
            self.str_w.read_utf16_range(
                self.base_str_w_len.saturating_sub(2),
                self.base_str_w_len,
                &mut end,
            );
            if self.base_str_w_len.is_multiple_of(2) && end == [0, 0] {
                self.base_str_w_len
            } else {
                0
            }
        } else {
            usize::MAX
        };
        let id_needs_path_check = |id: u32| {
            id as i32 >= 0
                && if id & 1 == 0 {
                    (id as usize >> 1) >= ansi_risk_from
                } else {
                    (id as usize & !1) >= wide_risk_from
                }
        };
        let mut path_mismatch = self
            .edits
            .keys()
            .copied()
            .find(|&index| !path_matches(index, &reopened.records[index]));
        if path_mismatch.is_none()
            && (ansi_len > self.base_str_a_len || wide_len > self.base_str_w_len)
        {
            // Row IDs already match. Resolve only paths whose pool entries could have changed.
            path_mismatch =
                reopened
                    .records
                    .par_iter()
                    .enumerate()
                    .find_map_first(|(index, record)| {
                        ((id_needs_path_check(record.dir_index)
                            || id_needs_path_check(record.name_index))
                            && !path_matches(index, record))
                        .then_some(index)
                    });
        }
        if let Some(index) = path_mismatch {
            return Err(format!(
                "分段保护 PVF 路径回读不一致（第 {} 条）: {}",
                index + 1,
                self.path_index.path_string(index)
            ));
        }
        #[cfg(test)]
        trace("path checks", start);
        Ok(report.preserved_payload_issues)
    }

    pub fn entry_size(&self, path_lower: &str) -> Option<usize> {
        let idx = self.find_row(path_lower)?;
        Some(
            self.edits
                .get(&idx)
                .map_or(self.records[idx].data_size as usize, Vec::len),
        )
    }

    pub(super) fn read_record(&self, idx: usize) -> Vec<u8> {
        if let Some(data) = self.edits.get(&idx) {
            return data.clone();
        }
        let r = self.records[idx];
        if r.data_size == 0 {
            return Vec::new();
        }
        let Ok(body) = self.read_body(r.group_index as usize) else {
            return Vec::new();
        };
        let start = r.data_offset as usize;
        let end = start.saturating_add(r.data_size as usize);
        if end > body.len() {
            return Vec::new();
        }
        body[start..end].to_vec()
    }

    pub fn read_by_path(&self, path_lower: &str) -> Vec<u8> {
        let Some(idx) = self.find_row(path_lower) else {
            return Vec::new();
        };
        self.read_record(idx)
    }

    pub(crate) fn verify_all(&self) -> NkpiVerification {
        self.verify_contents(None).0
    }

    fn verify_contents(&self, source: Option<&Self>) -> (NkpiVerification, Option<usize>) {
        let base_pool_lengths = source
            .filter(|source| {
                self.str_a.len() > source.base_str_a_len || self.str_w.len() > source.base_str_w_len
            })
            .map(|source| (source.base_str_a_len, source.base_str_w_len));
        let mut by_group: Vec<Vec<usize>> = vec![Vec::new(); self.groups.len()];
        let mut new_entries = Vec::new();
        let mut invalid_entries = 0usize;
        for (idx, r) in self.records.iter().enumerate() {
            if r.group_index == NEW_PROTECTED_GROUP {
                new_entries.push(idx);
            } else if let Some(bucket) = by_group.get_mut(r.group_index as usize) {
                bucket.push(idx);
            } else {
                invalid_entries += 1;
            }
        }
        let (mut report, mismatch) = by_group
            .into_par_iter()
            .enumerate()
            .map_init(
                || {
                    (
                        Vec::new(),
                        Vec::new(),
                        Decompress::new(true),
                        Vec::new(),
                        Vec::new(),
                    )
                },
                |(compressed, old_compressed, decoder, body, old_body), (g, rows)| {
                    let mut part = NkpiVerification::default();
                    let Ok(expected) = self.read_group_bytes(g, compressed) else {
                        part.inflate_errors += 1;
                        return (part, None);
                    };
                    // A rebuilt group can move to a new index. Its unedited rows
                    // still refer to the same source group in the workspace.
                    let original = source.and_then(|source| {
                        let index = rows.iter().copied().find(|index| {
                            source.records[*index].original_index.is_some()
                                && !source.edits.contains_key(index)
                        })?;
                        let group = source.records[index].group_index as usize;
                        let matched =
                            source
                                .read_group_bytes(group, old_compressed)
                                .and_then(|old_len| {
                                    if old_len == expected && *old_compressed == *compressed {
                                        return Ok(true);
                                    }
                                    Self::inflate_group(
                                        old_compressed,
                                        old_len,
                                        decoder,
                                        old_body,
                                        Default::default(),
                                    )?;
                                    if old_body.len() != old_len {
                                        return Err("源分组解压长度不符".into());
                                    }
                                    Ok(false)
                                });
                        Some((index, group, matched))
                    });
                    if Self::inflate_group(compressed, expected, decoder, body, Default::default())
                        .is_err()
                    {
                        part.inflate_errors += 1;
                        return (part, None);
                    }
                    if body.len() != expected {
                        part.size_errors += 1;
                        return (part, None);
                    }
                    part.ok_groups = 1;
                    part.total_bytes = body.len() as u64;
                    let original = match original {
                        Some((_, group, Ok(true))) => Some((group, body.as_slice())),
                        Some((_, group, Ok(false))) => Some((group, old_body.as_slice())),
                        Some((index, _, Err(_))) => return (part, Some(index)),
                        None => None,
                    };
                    if let Some(source) = source
                        && let Err(index) = self.compare_saved_group(source, &rows, body, original)
                    {
                        return (part, Some(index));
                    }
                    for idx in rows {
                        let r = self.records[idx];
                        let start = r.data_offset as usize;
                        let end = start.saturating_add(r.data_size as usize);
                        if end > body.len() {
                            part.invalid_entries += 1;
                            continue;
                        }
                        let slice = self
                            .edits
                            .get(&idx)
                            .map_or(&body[start..end], Vec::as_slice);
                        let old_pool = base_pool_lengths.filter(|_| {
                            source.is_some_and(|source| !source.edits.contains_key(&idx))
                        });
                        let mut rebound = false;
                        let (invalid, bad_refs) =
                            NkpiVerification::payload_issues(r.data_type as i32, slice, |id| {
                                if old_pool
                                    .is_some_and(|(ansi, wide)| string_id_in_bounds(id, ansi, wide))
                                {
                                    return true;
                                }
                                let valid = self.is_valid_string_id(id);
                                rebound |= valid && old_pool.is_some();
                                valid
                            });
                        let issues = usize::from(invalid) + bad_refs;
                        if rebound {
                            // Growing a pool must not give an untouched invalid ID a target.
                            part.bad_string_refs += 1;
                        } else if issues > 0
                            && source.is_some_and(|source| !source.edits.contains_key(&idx))
                        {
                            // The payload bytes already matched the original above.
                            part.preserved_payload_issues += issues;
                        } else {
                            part.invalid_entries += usize::from(invalid);
                            part.bad_string_refs += bad_refs;
                        }
                    }
                    (part, None)
                },
            )
            .reduce(
                || (NkpiVerification::default(), None),
                |(left, a), (right, b)| (left.merge(right), a.into_iter().chain(b).min()),
            );
        report.invalid_entries += invalid_entries;
        for idx in new_entries {
            let r = self.records[idx];
            let Some(slice) = self.edits.get(&idx) else {
                report.invalid_entries += 1;
                continue;
            };
            report.total_bytes += slice.len() as u64;
            // Also inspect script-shaped binary imports while they are pending.
            let data_type = if r.data_type == 2 {
                0
            } else {
                r.data_type as i32
            };
            let (invalid, bad_refs) = NkpiVerification::payload_issues(data_type, slice, |id| {
                self.is_valid_string_id(id)
            });
            report.invalid_entries += usize::from(invalid);
            report.bad_string_refs += bad_refs;
        }
        (report, mismatch)
    }

    fn compare_saved_group(
        &self,
        source: &Self,
        rows: &[usize],
        body: &[u8],
        original: Option<(usize, &[u8])>,
    ) -> Result<(), usize> {
        for &index in rows {
            let saved = self.records[index];
            let expected = source.records[index];
            let edit = source.edits.get(&index);
            if (saved.dir_index, saved.name_index, saved.data_type)
                != (expected.dir_index, expected.name_index, expected.data_type)
                || saved.data_size as usize != edit.map_or(expected.data_size as usize, Vec::len)
            {
                return Err(index);
            }
            let offset = saved.data_offset as usize;
            let size = saved.data_size as usize;
            let bytes = if let Some(edit) = edit {
                edit.as_slice()
            } else {
                let (group, original_body) = original.ok_or(index)?;
                if expected.original_index.is_none() || expected.group_index as usize != group {
                    return Err(index);
                }
                let start = expected.data_offset as usize;
                if start == offset && std::ptr::eq(body, original_body) {
                    continue;
                }
                original_body
                    .get(start..start.saturating_add(size))
                    .ok_or(index)?
            };
            if body.get(offset..offset.saturating_add(size)) != Some(bytes) {
                return Err(index);
            }
        }
        Ok(())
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

    pub(super) fn search_request(
        &self,
        query: &SearchRequest,
        scope: SearchScope<'_>,
    ) -> SearchOutcome {
        let mut by_group = Vec::new();
        let mut new_bucket: Vec<usize> = Vec::new();
        if query.kind != SearchKind::Path || scope.needs_solid_names() {
            by_group.extend((0..self.groups.len()).map(|i| (i, Vec::new())));
            scope.visit_solid_candidates(&self.path_index, |i| {
                let rec = &self.records[i];
                if rec.group_index == NEW_PROTECTED_GROUP {
                    new_bucket.push(i);
                } else if let Some((_, bucket)) = by_group.get_mut(rec.group_index as usize) {
                    bucket.push(i);
                }
            });
        }
        by_group.retain(|(_, rows)| !rows.is_empty());
        if !new_bucket.is_empty() {
            by_group.push((NEW_PROTECTED_GROUP as usize, new_bucket));
        }
        let bulk_names = by_group.iter().map(|(_, rows)| rows.len()).sum::<usize>() >= 4096;
        search_nkpi_groups(
            query,
            |pm, scope| {
                scope.search_solid_paths(&self.path_index, pm, |i| {
                    self.edits
                        .get(&i)
                        .map_or(self.records[i].data_size as usize, Vec::len)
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
            &by_group,
            |k, path| {
                self.path_index.write_path(k, path);
                let rec = &self.records[k];
                let edited = self.edits.get(&k).map(Vec::as_slice);
                SolidEntryRef {
                    offset: rec.data_offset as usize,
                    size: edited.map_or(rec.data_size as usize, <[u8]>::len),
                    edited,
                    data_type: Some(rec.data_type as i32),
                }
            },
            |g| {
                if g == NEW_PROTECTED_GROUP as usize {
                    Some(Vec::new())
                } else {
                    self.read_body_checked(g, SearchCancel(scope.cancel)).ok()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::archive::{DecompileMode, Source};
    use crate::service::EditOutcome;
    use crate::service::session::WorkspaceSession;

    fn build_synthetic_protected_pvf(seg_key: &[u8; 32]) -> Vec<u8> {
        build_protected_pvf_with_extra_script(seg_key, None)
    }

    fn build_protected_pvf_with_extra_script(
        seg_key: &[u8; 32],
        extra: Option<(i32, i32)>,
    ) -> Vec<u8> {
        let mut str_a = Vec::new();
        str_a.extend_from_slice(b"equipment\0");
        str_a.extend_from_slice(b"test.equ\0");
        str_a.extend_from_slice(b"n_string.str\0");
        if extra.is_some() {
            str_a.extend_from_slice(b"neighbor.skl\0");
        }

        let mut str_w = Vec::new();
        for s in ["[name]", "旧装备", "[fame value]"] {
            for u in s.encode_utf16() {
                str_w.extend_from_slice(&u.to_le_bytes());
            }
            str_w.extend_from_slice(&[0, 0]);
        }
        let name_bytes =
            encode_info_string_pools(&[], 936, &str_a, &WideStringPool::from_raw_bytes(&str_w))
                .unwrap();

        let mut hsrm = Vec::new();
        hsrm.extend_from_slice(&0u32.to_le_bytes());
        hsrm.extend_from_slice(&0u32.to_le_bytes());
        lcg::core(&mut hsrm, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("HSrm"));

        // Entry 0: equipment/test.equ (data_type=1)
        let mut equ = vec![0xB0, 0xD0];
        let push = |buf: &mut Vec<u8>, op: u8, v: i32| {
            buf.push(op);
            buf.extend_from_slice(&v.to_le_bytes());
        };
        push(&mut equ, 3, 1); // [name]
        push(&mut equ, 5, 15); // "旧装备" (byte offset 14 -> id 15)
        push(&mut equ, 3, 23); // [fame value] (byte offset 22 -> id 23)
        push(&mut equ, 0, 1200);

        // Entry 1: n_string.str (data_type=3, UTF-16LE with BOM)
        let mut str_entry = vec![0xFF, 0xFE];
        for u in "k1>旧文本\r\n".encode_utf16() {
            str_entry.extend_from_slice(&u.to_le_bytes());
        }

        let mut body_plain = Vec::new();
        let equ_off = 0u32;
        let equ_len = equ.len() as u32;
        body_plain.extend_from_slice(&equ);
        let str_off = body_plain.len() as u32;
        let str_len = str_entry.len() as u32;
        body_plain.extend_from_slice(&str_entry);
        let extra_row = extra.map(|(name_id, id)| {
            let offset = body_plain.len() as u32;
            push(&mut body_plain, 3, id);
            (name_id, -1, offset, 5, 1)
        });

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&body_plain).unwrap();
        let mut body_comp = enc.finish().unwrap();
        lcg::core(
            &mut body_comp,
            lcg::MAGIC_MAIN,
            lcg::seed_from_key_alt("mAIn"),
        );

        let mut grpi = Vec::new();
        grpi.extend_from_slice(&(body_comp.len() as u32).to_le_bytes());
        grpi.extend_from_slice(&(body_plain.len() as u32).to_le_bytes());
        lcg::core(&mut grpi, lcg::MAGIC_MAIN, GROUP_INDEX_STATE);

        let mut table = Vec::new();
        for (name_id, dir_id, off, size, ty) in [
            (20i32, 0i32, equ_off, equ_len, 1i32), // "test.equ" (off 10 -> 20), "equipment" (off 0 -> 0)
            (38i32, -1i32, str_off, str_len, 3i32), // "n_string.str" (off 19 -> 38), root (-1)
        ]
        .into_iter()
        .chain(extra_row)
        {
            table.extend_from_slice(&name_id.to_le_bytes());
            table.extend_from_slice(&dir_id.to_le_bytes());
            table.extend_from_slice(&0u32.to_le_bytes());
            table.extend_from_slice(&off.to_le_bytes());
            table.extend_from_slice(&size.to_le_bytes());
            table.extend_from_slice(&ty.to_le_bytes());
        }

        let mut header = [0u8; 48];
        header[..4].copy_from_slice(b"nkpi");
        let records = (table.len() / RECORD_SIZE) as u32;
        header[24..28].copy_from_slice(&records.to_le_bytes());
        header[32..36].copy_from_slice(&(body_comp.len() as u32).to_le_bytes());
        header[36..40].copy_from_slice(&1u32.to_le_bytes());
        header[40..44].copy_from_slice(&(hsrm.len() as u32).to_le_bytes());
        header[44..48].copy_from_slice(&(name_bytes.len() as u32).to_le_bytes());
        lcg::core(&mut header, lcg::MAGIC_MAIN, lcg::seed_from_key_alt("iNfO"));

        let mut raw = [
            header.as_slice(),
            &table,
            &hsrm,
            &name_bytes,
            &grpi,
            &body_comp,
        ]
        .concat();
        let take = SEGMENT_HEADER_SIZE.min(raw.len());
        let encrypted_head = aes256_cbc_encrypt_zero_iv(&raw[..take], seg_key);
        raw[..take].copy_from_slice(&encrypted_head);
        raw
    }

    #[test]
    fn protected_tag_edits_preserve_unrelated_invalid_references() {
        let key = [0x5a; 32];
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let open = |path: &Path| {
            Source::Protected(
                ProtectedArchive::open_with_keys(
                    path,
                    key.to_vec(),
                    [0x11; 32],
                    "synthetic".into(),
                    EncodingChoice::Auto,
                )
                .unwrap(),
            )
        };
        let original = build_protected_pvf_with_extra_script(&key, Some((64, i32::MAX)));
        std::fs::write(&input, &original).unwrap();
        let source = open(&input);
        let untouched = source.read_file("neighbor.skl");
        assert_eq!(untouched.len(), 5);
        assert_eq!(source.verify().bad_count, 1);

        let path = "equipment/test.equ";
        let mut session = WorkspaceSession::for_cli(source, false);
        session.decompile_mode = DecompileMode::Compatible;
        let script = session.select_file(path).unwrap().text;
        let added = format!("{}\n\n[added tag]\n", script.trim_end());
        assert!(matches!(
            session.apply_edit(&added),
            EditOutcome::Applied { .. }
        ));

        let output = dir.path().join("added.pvf");
        let summary = session.save_verified_copy(&output).unwrap();
        assert!(summary.contains("bad=1"), "{summary}");
        let source = open(&output);
        assert_eq!(source.verify().bad_count, 1);
        assert_eq!(source.read_file("neighbor.skl"), untouched);

        let mut session = WorkspaceSession::for_cli(source, false);
        session.decompile_mode = DecompileMode::Compatible;
        let script = session.select_file(path).unwrap().text;
        assert!(script.contains("[added tag]"));
        let deleted = script.replace("[added tag]", "");
        assert!(matches!(
            session.apply_edit(&deleted),
            EditOutcome::Applied { .. }
        ));

        let output = dir.path().join("deleted.pvf");
        session.save_verified_copy(&output).unwrap();
        let source = open(&output);
        assert_eq!(source.verify().bad_count, 1);
        assert_eq!(source.read_file("neighbor.skl"), untouched);
        let mut session = WorkspaceSession::for_cli(source, false);
        session.decompile_mode = DecompileMode::Compatible;
        assert!(
            !session
                .select_file(path)
                .unwrap()
                .text
                .contains("[added tag]")
        );
        assert_eq!(std::fs::read(&input).unwrap(), original);
    }

    #[test]
    fn protected_tag_edit_rejects_rebinding_an_untouched_reference() {
        let key = [0x5a; 32];
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let output = dir.path().join("output.pvf");
        // The first wide string appended by this edit would start at offset 48.
        let id = 49;
        let original = build_protected_pvf_with_extra_script(&key, Some((64, id)));
        std::fs::write(&input, &original).unwrap();
        let archive = ProtectedArchive::open_with_keys(
            &input,
            key.to_vec(),
            [0x11; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();
        assert!(!archive.is_valid_string_id(id));
        let source = Source::Protected(archive);
        assert_eq!(source.verify().bad_count, 1);
        let mut session = WorkspaceSession::for_cli(source, false);
        session.decompile_mode = DecompileMode::Compatible;
        let script = session.select_file("equipment/test.equ").unwrap().text;
        let added = format!("{}\n\n[added tag]\n", script.trim_end());
        assert!(matches!(
            session.apply_edit(&added),
            EditOutcome::Applied { .. }
        ));
        let message = session.save_verified_copy(&output).unwrap_err();
        assert!(message.contains("字符串引用 1"), "{message}");
        assert!(!output.exists());
        assert_eq!(std::fs::read(&input).unwrap(), original);
    }

    fn open_protected_fixture(path: &Path) -> ProtectedArchive {
        ProtectedArchive::open_with_keys(
            path,
            vec![0x5a; 32],
            [0x11; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap()
    }

    #[test]
    fn protected_tag_edit_rejects_rebinding_an_untouched_path() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let output = dir.path().join("output.pvf");
        // The third row starts with a valid payload and a missing filename.
        let original = build_protected_pvf_with_extra_script(&[0x5a; 32], Some((49, 1)));
        std::fs::write(&input, &original).unwrap();
        let archive = open_protected_fixture(&input);
        assert!(archive.path_index.path_string(2).is_empty());
        assert_eq!(archive.verify_all().bad_string_refs, 0);
        let mut session = WorkspaceSession::for_cli(Source::Protected(archive), false);
        session.decompile_mode = DecompileMode::Compatible;
        let script = session.select_file("equipment/test.equ").unwrap().text;
        let added = format!("{}\n\n[added tag]\n", script.trim_end());
        assert!(matches!(
            session.apply_edit(&added),
            EditOutcome::Applied { .. }
        ));

        let message = session.save_verified_copy(&output).unwrap_err();
        assert!(message.contains("路径"), "{message}");
        assert!(!output.exists());
        assert_eq!(std::fs::read(&input).unwrap(), original);
    }

    #[test]
    fn protected_verify_rejects_a_changed_but_valid_untouched_payload() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let output = dir.path().join("output.pvf");
        std::fs::write(&input, build_synthetic_protected_pvf(&[0x5a; 32])).unwrap();
        let archive = open_protected_fixture(&input);
        let mut altered = open_protected_fixture(&input);
        let mut bytes = altered.read_by_path("n_string.str");
        bytes[2] = b'x';
        altered.write_file_by_path("n_string.str", &bytes).unwrap();
        altered.save(&output, &AtomicU32::new(0)).unwrap();
        let message = archive.verify_saved(&output, 1, false).unwrap_err();
        assert!(message.contains("n_string.str"), "{message}");
    }

    #[test]
    fn protected_verified_save_rejects_a_path_still_present_after_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let output = dir.path().join("output.pvf");
        std::fs::write(&input, build_synthetic_protected_pvf(&[0x5a; 32])).unwrap();
        let archive = open_protected_fixture(&input);
        let error = archive
            .save_diagnosed_with_deleted(
                &output,
                &AtomicU32::new(0),
                Publish::New,
                &["equipment/test.equ".to_owned()],
            )
            .unwrap_err();
        assert!(error.message.contains("已删除"), "{}", error.message);
        assert!(!output.exists());
    }

    #[test]
    fn protected_verified_save_checks_an_unchanged_group_after_renumbering() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let intermediate = dir.path().join("intermediate.pvf");
        let output = dir.path().join("output.pvf");
        std::fs::write(&input, build_synthetic_protected_pvf(&[0x5a; 32])).unwrap();
        let mut archive = open_protected_fixture(&input);
        let bytes = b"payload";
        assert!(
            archive
                .try_upsert_file_with_type("added.bin", bytes, Some(2))
                .unwrap()
        );
        let progress = AtomicU32::new(0);
        archive.save(&intermediate, &progress).unwrap();

        let mut archive = open_protected_fixture(&intermediate);
        let deleted = ["equipment/test.equ".to_owned(), "n_string.str".to_owned()];
        assert_eq!(archive.find("added.bin").unwrap().group_index, 1);
        assert_eq!(
            archive.take_files(deleted.iter().map(String::as_str)).len(),
            2
        );
        archive
            .save_diagnosed_with_deleted(&output, &progress, Publish::New, &deleted)
            .unwrap_or_else(|error| panic!("{}", error.message));
        let reopened = open_protected_fixture(&output);
        assert_eq!(reopened.find("added.bin").unwrap().group_index, 0);
        assert_eq!(reopened.read_by_path("added.bin"), bytes);
        assert!(deleted.iter().all(|path| reopened.find(path).is_none()));
    }

    #[test]
    #[cfg(feature = "gui")]
    fn bounded_protected_group_reads_reject_oversized_metadata_and_output() {
        let key = [0x5Au8; 32];
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("test.pvf");
        std::fs::write(&input, build_synthetic_protected_pvf(&key)).unwrap();
        let pack = ProtectedArchive::open_with_keys(
            &input,
            key.to_vec(),
            [0x11u8; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();
        let group = pack.groups[0];
        let mut source = Source::Protected(pack);
        let path = "equipment/test.equ";
        let limit = 16 * 1024 * 1024;
        let Source::Protected(pack) = &mut source else {
            unreachable!()
        };
        pack.groups[0].1 = 1;
        assert!(
            pack.read_body(0)
                .unwrap_err()
                .contains("解压长度超过声明的分组大小")
        );
        pack.groups[0].1 = limit as u32 + 1;
        assert!(source.read_file_with_group_limit(path).is_err());
        let Source::Protected(pack) = &mut source else {
            unreachable!()
        };
        pack.groups[0] = (limit as u32 + 1, group.1);
        assert!(source.read_file_with_group_limit(path).is_err());
        let Source::Protected(pack) = &mut source else {
            unreachable!()
        };
        pack.apply_replacement(0, Some(b"edit"));
        assert_eq!(source.read_file_with_group_limit(path).unwrap(), b"edit");
        let Source::Protected(pack) = &mut source else {
            unreachable!()
        };
        pack.records[1].data_size = 0;
        assert!(
            source
                .read_file_with_group_limit("n_string.str")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn protected_archive_edit_intern_undo_redo_save_and_verify() {
        let seg_key = [0x5Au8; 32];
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("synth110.pvf");
        let output = dir.path().join("synth110_out.pvf");
        std::fs::write(&input, build_synthetic_protected_pvf(&seg_key)).unwrap();

        let arc = ProtectedArchive::open_with_keys(
            &input,
            seg_key.to_vec(),
            [0x11u8; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();
        assert!(arc.can_edit());

        let mut session = WorkspaceSession::new();
        session.install_source_for_test(Source::Protected(arc));
        assert!(session.source_can_edit);
        assert!(session.source_is_nkpi);

        // 1. Edit script in DecompileMode::Compatible with a brand-new Chinese string literal.
        session.decompile_mode = DecompileMode::Compatible;
        let doc = session.select_file("equipment/test.equ").unwrap();
        assert!(!doc.read_only);
        assert!(doc.text.contains("`旧装备`"));
        let edited_script = doc
            .text
            .replace("`旧装备`", "`测试太初武器`")
            .replace("1200", "2500");
        assert!(matches!(
            session.apply_edit(&edited_script),
            EditOutcome::Applied { .. }
        ));

        // 2. Edit data_type == 3 UTF-16LE text entry.
        let str_doc = session.select_file("n_string.str").unwrap();
        assert!(!str_doc.read_only);
        let edited_str = str_doc.text.replace("旧文本", "新文本");
        assert!(matches!(
            session.apply_edit(&edited_str),
            EditOutcome::Applied { .. }
        ));

        // 3. Undo and Redo roundtrip.
        session.checkout_history(0).unwrap();
        let reverted = session.select_file("equipment/test.equ").unwrap();
        assert!(reverted.text.contains("`旧装备`"));
        session.checkout_history(2).unwrap();
        let redone = session.select_file("equipment/test.equ").unwrap();
        assert!(redone.text.contains("`测试太初武器`"));
        assert!(redone.text.contains("2500"));

        // 4. Verified save to a new file and reopen from disk.
        let src_arc = session.source_clone().unwrap();
        let summary = src_arc
            .write()
            .unwrap()
            .save_verified_new(&output, &[])
            .unwrap();
        assert!(summary.contains("bad=0"), "{summary}");

        let reopened = ProtectedArchive::open_with_keys(
            &output,
            seg_key.to_vec(),
            [0x11u8; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();
        let src = Source::Protected(reopened);
        let verify = src.verify();
        assert_eq!(verify.bad_count, 0, "{}", verify.summary);
        let rendered = src.render("equipment/test.equ", DecompileMode::Compatible, false);
        match rendered {
            crate::core::archive::Rendered::Script { text, .. } => {
                assert!(text.contains("`测试太初武器`"), "{text}");
                assert!(text.contains("2500"), "{text}");
            }
            _ => panic!("expected script"),
        }
        let rendered_str = src.render("n_string.str", DecompileMode::Structured, false);
        match rendered_str {
            crate::core::archive::Rendered::Text { text, .. } => {
                assert!(text.contains("新文本"), "{text}");
            }
            _ => panic!("expected text"),
        }
    }

    #[test]
    fn protected_background_save_can_finish_with_a_concurrent_reader() {
        use crate::service::jobs::{AppEvent, JobRunner};
        use std::sync::RwLock;
        use std::time::Duration;

        let seg_key = [0x5Au8; 32];
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.pvf");
        let output = dir.path().join("output.pvf");
        std::fs::write(&input, build_synthetic_protected_pvf(&seg_key)).unwrap();
        let mut archive = ProtectedArchive::open_with_keys(
            &input,
            seg_key.to_vec(),
            [0x11; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();
        archive
            .try_upsert_file_with_type("new.bin", &[1, 2, 3], Some(2))
            .unwrap();
        let source = Arc::new(RwLock::new(Source::Protected(archive)));
        let reader = source.read().unwrap();
        let mut jobs = JobRunner::new();
        let (wake, done) = std::sync::mpsc::channel();
        assert!(
            jobs.spawn_save(Arc::clone(&source), output.clone(), move || {
                let _ = wake.send(());
            })
        );
        done.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(jobs.poll().as_slice(), [AppEvent::SaveFinished(Ok(saved))] if saved.path == output)
        );
        assert_eq!(reader.read_file("new.bin"), [1, 2, 3]);
    }

    #[cfg(feature = "gui")]
    #[test]
    fn protected_archive_dir_import_creates_and_updates_with_save_undo_redo() {
        use crate::service::HistoryActor;
        use crate::service::session::batch::{Cancellation, DirImport};

        let seg_key = [0x5Au8; 32];
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("synth110_dir_import.pvf");
        let output = dir.path().join("synth110_dir_import_out.pvf");
        std::fs::write(&input, build_synthetic_protected_pvf(&seg_key)).unwrap();

        let arc = ProtectedArchive::open_with_keys(
            &input,
            seg_key.to_vec(),
            [0x11u8; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();
        let mut session = WorkspaceSession::new();
        session.install_source_for_test(Source::Protected(arc));
        assert!(session.source_can_edit);
        assert!(session.source_can_edit_tree);
        let src = session.source_clone().unwrap();

        // Prepare: 1 updated existing #NKPI_Tokens script (with BOM) + 3 brand-new files
        // (#PVF_File .ui script with BOM & new Chinese string, #NKPI_Tokens .equ, and UTF-8 .txt).
        let original = src.read().unwrap().read_file("equipment/test.equ");
        let crate::core::archive::Rendered::Script { text: exported, .. } = src
            .read()
            .unwrap()
            .render("equipment/test.equ", DecompileMode::NkpiTokens, false)
        else {
            panic!("expected token script");
        };
        let modified = format!("\u{feff}{}", exported.replace("1200", "2500"));
        let disk_equ = dir.path().join("test.equ");
        let disk_ui = dir.path().join("daily_reward.ui");
        let disk_tok = dir.path().join("added.equ");
        let disk_txt = dir.path().join("readme.txt");
        std::fs::write(&disk_equ, modified).unwrap();
        std::fs::write(
            &disk_ui,
            "\u{feff}#PVF_File\r\n\r\n[name]\r\n\t`每日签到奖励`\r\n\r\n[value]\r\n\t88\r\n",
        )
        .unwrap();
        std::fs::write(&disk_tok, "#NKPI_Tokens B0D0\n2\t777\n").unwrap();
        std::fs::write(&disk_txt, "保护包新增说明").unwrap();

        let plan = DirImport {
            dir: "equipment".into(),
            files: vec![disk_equ, disk_ui, disk_tok, disk_txt],
        }
        .import(&src, session.history.revision(), &Cancellation::default())
        .unwrap();
        assert_eq!((plan.failed, plan.rows.len()), (0, 4));
        session
            .commit_batch(plan.batch.unwrap(), "导入预览", HistoryActor::User)
            .unwrap();
        assert_ne!(
            src.read().unwrap().read_file("equipment/test.equ"),
            original
        );
        assert_eq!(
            src.read()
                .unwrap()
                .entry_nkpi_data_type("equipment/daily_reward.ui"),
            Some(1)
        );
        assert_eq!(
            src.read()
                .unwrap()
                .entry_nkpi_data_type("equipment/added.equ"),
            Some(1)
        );
        assert_eq!(
            src.read()
                .unwrap()
                .entry_nkpi_data_type("equipment/readme.txt"),
            Some(3)
        );

        // Save verified new archive with all newly created files + updated existing file.
        let summary = src
            .write()
            .unwrap()
            .save_verified_new(&output, &[])
            .unwrap();
        assert!(summary.contains("bad=0"), "{summary}");

        let reopened = ProtectedArchive::open_with_keys(
            &output,
            seg_key.to_vec(),
            [0x11u8; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();
        assert!(reopened.supports_tree_ops());
        let reopened_src = Source::Protected(reopened);
        assert_eq!(reopened_src.verify().bad_count, 0);
        match reopened_src.render(
            "equipment/daily_reward.ui",
            DecompileMode::Compatible,
            false,
        ) {
            crate::core::archive::Rendered::Script { text, .. } => {
                assert!(text.contains("`每日签到奖励`"), "{text}");
                assert!(text.contains("88"), "{text}");
            }
            _ => panic!("expected compiled ui script"),
        }
        match reopened_src.render("equipment/readme.txt", DecompileMode::Structured, false) {
            crate::core::archive::Rendered::Text { text, .. } => {
                assert_eq!(text, "保护包新增说明");
            }
            _ => panic!("expected utf16 text"),
        }

        // Test rename + delete + full Undo/Redo roundtrip in session.
        session
            .rename_or_move(
                false,
                "equipment/added.equ",
                "equipment/renamed.equ",
                &[],
                false,
                &[],
            )
            .unwrap();
        assert!(
            src.read()
                .unwrap()
                .entry_size("equipment/added.equ")
                .is_none()
        );
        assert!(
            src.read()
                .unwrap()
                .entry_size("equipment/renamed.equ")
                .is_some()
        );

        session
            .delete_tree_entries(false, "equipment/renamed.equ", &[], &[])
            .unwrap();
        assert!(
            src.read()
                .unwrap()
                .entry_size("equipment/renamed.equ")
                .is_none()
        );

        // Roll back everything to initial archive state (step 0).
        let final_cursor = session.history.cursor;
        session.checkout_history(0).unwrap();
        assert_eq!(
            src.read().unwrap().read_file("equipment/test.equ"),
            original
        );
        assert!(
            src.read()
                .unwrap()
                .entry_size("equipment/daily_reward.ui")
                .is_none()
        );
        assert!(
            src.read()
                .unwrap()
                .entry_size("equipment/readme.txt")
                .is_none()
        );

        // Redo back to final cursor.
        session.checkout_history(final_cursor).unwrap();
        assert!(
            src.read()
                .unwrap()
                .entry_size("equipment/daily_reward.ui")
                .is_some()
        );
        assert!(
            src.read()
                .unwrap()
                .entry_size("equipment/renamed.equ")
                .is_none()
        );
    }

    #[test]
    fn protected_path_index_parity_and_mixed_order_restore() {
        let seg_key = [0x5Au8; 32];
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("synth110_parity.pvf");
        let output = dir.path().join("synth110_parity_out.pvf");
        std::fs::write(&input, build_synthetic_protected_pvf(&seg_key)).unwrap();

        let mut arc = ProtectedArchive::open_with_keys(
            &input,
            seg_key.to_vec(),
            [0x11u8; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();

        // Bulk-insert 4 entries, then delete 3 non-adjacent entries in mixed order [c, a, b]
        // and restore in reverse history order (the exact order `checkout_history` supplies).
        let specs = [
            NewEntrySpec {
                path: "batch/a.txt",
                bytes: b"\xFF\xFEa\x00",
                data_type: Some(3),
            },
            NewEntrySpec {
                path: "batch/b.txt",
                bytes: b"\xFF\xFEb\x00",
                data_type: Some(3),
            },
            NewEntrySpec {
                path: "batch/c.txt",
                bytes: b"\xFF\xFEc\x00",
                data_type: Some(3),
            },
            NewEntrySpec {
                path: "batch/d.txt",
                bytes: b"\xFF\xFEd\x00",
                data_type: Some(3),
            },
        ];
        arc.insert_new_files(&specs).unwrap();
        let expected_paths = arc.path_index.all_paths();

        // Direct core test: take [c, a, d] (mixed non-adjacent order) -> restore in reverse order.
        let removed = arc.take_files(["batch/c.txt", "batch/a.txt", "batch/d.txt"]);
        assert_eq!(removed.len(), 3);
        arc.restore_files(removed.iter().rev());
        assert_eq!(arc.path_index.all_paths(), expected_paths);
        assert_eq!(arc.read_by_path("batch/a.txt"), b"\xFF\xFEa\x00");
        assert_eq!(arc.read_by_path("batch/c.txt"), b"\xFF\xFEc\x00");
        assert_eq!(arc.read_by_path("batch/d.txt"), b"\xFF\xFEd\x00");

        // Delete one entry, save, reopen, and verify `path_index.all_paths()` parity.
        let _ = arc.take_files(["batch/b.txt"]);
        let in_mem_paths = arc.path_index.all_paths();
        let progress = AtomicU32::new(0);
        arc.save_diagnosed_with_deleted(&output, &progress, Publish::New, &["batch/b.txt".into()])
            .map_err(|e| e.message)
            .unwrap();
        let reopened = ProtectedArchive::open_with_keys(
            &output,
            seg_key.to_vec(),
            [0x11u8; 32],
            "synthetic".into(),
            EncodingChoice::Auto,
        )
        .unwrap();
        assert_eq!(in_mem_paths, reopened.path_index.all_paths());

        // Session-level directory delete (3 files in one transaction) + undo restores exact order.
        let mut session = WorkspaceSession::new_ephemeral();
        session.load_source_sync(Source::Protected(reopened));
        let src = session.source_clone().unwrap();
        let before_paths = src.read().unwrap().paths();
        session
            .delete_tree_entries(true, "batch", &[], &[])
            .unwrap();
        assert!(src.read().unwrap().entry_size("batch/a.txt").is_none());
        assert!(src.read().unwrap().entry_size("batch/c.txt").is_none());
        assert!(src.read().unwrap().entry_size("batch/d.txt").is_none());
        session
            .checkout_history(session.history.manual_undo_target())
            .unwrap();
        assert_eq!(src.read().unwrap().paths(), before_paths);
        assert_eq!(
            src.read().unwrap().read_file("batch/c.txt"),
            b"\xFF\xFEc\x00"
        );
    }
}

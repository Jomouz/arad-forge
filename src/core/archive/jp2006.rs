// SPDX-License-Identifier: GPL-3.0-only
//! Readers and writers for the early plain-text PVF containers.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use memmap2::Mmap;
use rayon::prelude::*;

use crate::core::archive::classic::{
    pack::OpenTimings, stringview::StringView, tables::StringTable,
};
use crate::core::archive::crypto::{
    crc32_seeded, create_buff_key, decrypt_classic_with_key, encrypt_classic_with_key,
    filename_hash, normalize_archive_path, read_u32_le,
};
use crate::core::archive::protected::aes128_ecb;
use crate::core::archive::render::{is_text_like_ext, looks_like_plain_text};
use crate::core::archive::script_name::extract_plain_text_script_name_at;
use crate::core::archive::search::{
    SearchHit, SearchKind, SearchOutcome, SearchScope, plain_text_matches_keyword, search_limit,
};
use crate::core::archive::source::SearchRequest;
use crate::core::catalog::dict::{MAX_PLAIN_TEXT_BYTES, is_named_script_ext, normalize_rel_path};
use crate::core::text::detect::{
    collect_text_line_samples, detect_comment_encoding, detect_encoding,
};
use crate::core::text::encoding::{EncodingChoice, TextEncoding};
use crate::core::text::mixed::{TextCodec, decode_text_fast};
use crate::core::text::search::KeywordMatcher;

const DEFAULT_BUDGET: Duration = Duration::from_secs(60);
const HEADER_SIZE: usize = 27;
const RECORD_SIZE: usize = 20;
const LEGACY_XOR_KEYS: [u32; 2] = [0, 0x45DF_35AE];
const FIXED_MAGIC: [u8; 8] = [1, 0, 0, 0, 4, 4, 0, 0];
const FIXED_HEADER: usize = 16;
const FIXED_ROW: usize = 1028;
const FIXED_BODY_PREFIX: usize = 32;
const FIXED_BLOCK: usize = 24;
const CHANNEL_HEADER: usize = 52;
const CHANNEL_MAX_BODY: usize = 1024 * 1024;
const CHANNEL_HEADER_XOR: u32 = 0x02A8_86AE;

fn valid_channel_script(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return false;
    }
    let mut dungeon = false;
    let mut server = false;
    let mut end_server = false;
    for line in bytes.split(|&b| b == b'\n') {
        let mut in_str = false;
        let mut i = 0;
        while i < line.len() {
            if !in_str && line[i] == b'/' && line.get(i + 1) == Some(&b'/') {
                break;
            }
            if line[i] == b'`' {
                in_str = !in_str;
                i += 1;
                continue;
            }
            if in_str || line[i].is_ascii_whitespace() {
                i += 1;
                continue;
            }
            let start = i;
            while i < line.len() && !line[i].is_ascii_whitespace() && line[i] != b'`' {
                if line[i] == b'/' && line.get(i + 1) == Some(&b'/') {
                    break;
                }
                i += 1;
            }
            let token = &line[start..i];
            dungeon |= token.eq_ignore_ascii_case(b"[dungeon]");
            server |= dungeon && token.eq_ignore_ascii_case(b"[server]");
            end_server |= server && token.eq_ignore_ascii_case(b"[/server]");
        }
    }
    end_server
}

fn collect_non_comment_samples<'a>(bytes: &'a [u8], out: &mut Vec<&'a [u8]>, limit: usize) {
    if out.len() >= limit {
        return;
    }
    for line in bytes.split(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let trimmed = line.trim_ascii_start();
        if trimmed.is_empty() || trimmed.starts_with(b"//") {
            continue;
        }
        let mut in_str = false;
        let mut end = line.len();
        for i in 0..line.len() {
            if line[i] == b'`' {
                in_str = !in_str;
            } else if !in_str && line[i] == b'/' && line.get(i + 1) == Some(&b'/') {
                end = i;
                break;
            }
        }
        let code = &line[..end];
        if code.is_empty() || !code.iter().any(|&b| b >= 0x80) {
            continue;
        }
        if code.windows(8).any(|w| w == b"@GBK936@") {
            continue;
        }
        out.push(code);
        if out.len() >= limit {
            break;
        }
    }
}

enum Layout {
    ScriptPack { xor_key: u32 },
    Fixed { physical_order: Vec<usize> },
    Channel { text: Vec<u8>, key: [u8; 16] },
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct LegacyEntry {
    pub name_checksum: u32,
    pub rel_offset: usize,
    pub data_len: usize,
    pub data_checksum: u32,
    pub name: String,
    pub path_lower: String,
    pub(crate) name_bytes: Vec<u8>,
    pub(crate) override_data: Option<Vec<u8>>,
    original_index: Option<usize>,
    tree_offset: usize,
}

/// Removed `DNF_SCRIPT_PACK` directory row retained for lossless undo/redo.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "gui", derive(serde::Serialize, serde::Deserialize))]
pub struct RemovedLegacyFile {
    pub index: usize,
    pub entry: LegacyEntry,
}

use super::row_edit::{DirectorySlots, validate_rel_path_segments};

pub struct LegacyArchive {
    pub path: PathBuf,
    mmap: Arc<Mmap>,
    pub tree_length: usize,
    pub tree_checksum: u32,
    pub file_count: usize,
    original_file_count: usize,
    pub body_offset: usize,
    pub encoding: TextEncoding,
    pub comment_encoding: TextEncoding,
    pub encoding_auto: bool,
    pub entries: Vec<LegacyEntry>,
    pub open_timings: OpenTimings,
    by_path: HashMap<String, usize>,
    layout: Layout,
    strings: OnceLock<LegacyStrings>,
    pub(crate) lst_cache: OnceLock<super::lst::LstLookupIndex>,
    mutation_epoch: u64,
}

struct LegacyStrings {
    view: StringView,
    paths: HashSet<String>,
}

impl LegacyArchive {
    pub(super) fn mapped_bytes(&self) -> &[u8] {
        &self.mmap
    }

    pub(super) fn mapped_file(&self) -> Arc<Mmap> {
        Arc::clone(&self.mmap)
    }

    pub(crate) fn probe_header(head: &[u8]) -> bool {
        head.starts_with(b"DNF_SCRIPT_PACK")
            || head.starts_with(&FIXED_MAGIC)
            || Self::channel_key(head).is_some()
    }

    pub const fn format_name(&self) -> &'static str {
        match self.layout {
            Layout::ScriptPack { .. } => "DNF_SCRIPT_PACK",
            Layout::Fixed { .. } => "固定目录 PVF",
            Layout::Channel { .. } => "频道配置 PVF",
        }
    }

    pub fn open(path: &Path, choice: EncodingChoice) -> Result<Self, String> {
        let started = Instant::now();
        let file = File::open(path)
            .map_err(|e| format!("无法打开日服旧版 PVF {}: {e}", path.display()))?;
        // SAFETY: read-only memory map of archive file.
        let mmap = unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap 映射失败: {e}"))?;
        let header_ms = started.elapsed().as_secs_f64() * 1000.0;
        let directory = Instant::now();
        let mut archive = Self::open_layout(path, choice, mmap)?;
        // Legacy layouts decode names and build their path index in the same pass.
        archive.open_timings.header_ms = header_ms;
        archive.open_timings.tree_ms = directory.elapsed().as_secs_f64() * 1000.0;
        archive.detect_text_encodings();
        archive.open_timings.total_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(archive)
    }

    fn open_layout(path: &Path, choice: EncodingChoice, mmap: Mmap) -> Result<Self, String> {
        let bytes = &mmap[..];
        if bytes.starts_with(&FIXED_MAGIC) {
            return Self::open_fixed(path, choice, mmap);
        }
        if let Some(key) = Self::channel_key(bytes) {
            return Self::open_channel(path, choice, mmap, key);
        }

        if bytes.len() < HEADER_SIZE || &bytes[..15] != b"DNF_SCRIPT_PACK" {
            return Err("不是 DNF_SCRIPT_PACK 格式".into());
        }

        let tree_length = i32::from_le_bytes(bytes[15..19].try_into().unwrap());
        let tree_checksum = u32::from_le_bytes(bytes[19..23].try_into().unwrap());
        let file_count = i32::from_le_bytes(bytes[23..27].try_into().unwrap());
        if tree_length < 0 || file_count < 0 {
            return Err(format!(
                "DNF_SCRIPT_PACK 头部异常: tree_length={tree_length}, file_count={file_count}"
            ));
        }
        let tree_length = tree_length as usize;
        let file_count = file_count as usize;
        if file_count > tree_length / RECORD_SIZE {
            return Err(format!(
                "DNF_SCRIPT_PACK 目录树长度 {tree_length} 不足以容纳声明的 {file_count} 条记录"
            ));
        }
        let body_offset = HEADER_SIZE + tree_length;
        if body_offset > bytes.len() {
            return Err("DNF_SCRIPT_PACK 目录树超出文件末尾".into());
        }

        let (xor_key, tree) = LEGACY_XOR_KEYS
            .into_iter()
            .find_map(|key| {
                let mut tree = bytes[HEADER_SIZE..body_offset].to_vec();
                decrypt_classic_with_key(&mut tree, tree_checksum, key);
                (create_buff_key(&tree, tree_length, file_count as u32) == tree_checksum)
                    .then_some((key, tree))
            })
            .ok_or("DNF_SCRIPT_PACK 目录树 CRC 不匹配")?;

        let mut entries = Vec::with_capacity(file_count);
        let mut by_path = HashMap::with_capacity(file_count);
        let mut off = 0usize;

        for i in 0..file_count {
            if off + RECORD_SIZE > tree.len() {
                return Err(format!("DNF_SCRIPT_PACK 目录缺少第 {i} 条记录"));
            }
            let name_checksum = u32::from_le_bytes(tree[off..off + 4].try_into().unwrap());
            let rel_offset = i32::from_le_bytes(tree[off + 4..off + 8].try_into().unwrap());
            let data_len = i32::from_le_bytes(tree[off + 8..off + 12].try_into().unwrap());
            let data_checksum = u32::from_le_bytes(tree[off + 12..off + 16].try_into().unwrap());
            let name_len = i32::from_le_bytes(tree[off + 16..off + 20].try_into().unwrap());
            if name_len <= 0
                || rel_offset < 0
                || data_len < 0
                || off + RECORD_SIZE + (name_len as usize) > tree.len()
            {
                return Err(format!("文件树记录 {i} 异常（名字长度 {name_len}）"));
            }
            let name_len = name_len as usize;
            if data_len != 0
                && body_offset + rel_offset as usize + (data_len as usize).next_multiple_of(4)
                    > bytes.len()
            {
                return Err(format!("DNF_SCRIPT_PACK 第 {i} 条记录的载荷越界"));
            }
            let name_bytes = tree[off + RECORD_SIZE..off + RECORD_SIZE + name_len].to_vec();
            let name = String::from_utf8_lossy(&name_bytes).into_owned();
            let path_lower = name.replace('\\', "/").to_ascii_lowercase();
            let idx = entries.len();
            by_path.entry(path_lower.clone()).or_insert(idx);
            entries.push(LegacyEntry {
                name_checksum,
                rel_offset: rel_offset as usize,
                data_len: data_len as usize,
                data_checksum,
                name,
                path_lower,
                name_bytes,
                override_data: None,
                original_index: Some(idx),
                tree_offset: off,
            });
            off += RECORD_SIZE + name_len;
        }

        let initial_enc = match choice {
            EncodingChoice::Fixed(e) => e,
            EncodingChoice::Auto => TextEncoding::JP,
        };
        Ok(Self {
            open_timings: OpenTimings::default(),
            path: path.to_path_buf(),
            mmap: Arc::new(mmap),
            tree_length,
            tree_checksum,
            file_count,
            original_file_count: file_count,
            body_offset,
            encoding: initial_enc,
            comment_encoding: initial_enc,
            encoding_auto: matches!(choice, EncodingChoice::Auto),
            entries,
            by_path,
            layout: Layout::ScriptPack { xor_key },
            strings: OnceLock::new(),
            lst_cache: OnceLock::new(),
            mutation_epoch: 0,
        })
    }

    fn channel_key(head: &[u8]) -> Option<[u8; 16]> {
        let header = head.get(..32)?;
        let mut decoded = [0; 32];
        for (src, dst) in header
            .as_chunks::<4>()
            .0
            .iter()
            .zip(decoded.as_chunks_mut::<4>().0)
        {
            *dst = (u32::from_le_bytes(*src) ^ CHANNEL_HEADER_XOR)
                .rotate_left(19)
                .to_le_bytes();
        }
        (decoded[..14].iter().all(u8::is_ascii_digit) && decoded[14..].iter().all(|&b| b == 0))
            .then(|| decoded[..16].try_into().expect("fixed key size"))
    }

    fn open_channel(
        path: &Path,
        choice: EncodingChoice,
        mmap: Mmap,
        key: [u8; 16],
    ) -> Result<Self, String> {
        if mmap.len() < CHANNEL_HEADER {
            return Err("频道配置 PVF 文件头不完整".into());
        }
        let body = &mmap[CHANNEL_HEADER..];
        if body.is_empty()
            || body.len() > CHANNEL_MAX_BODY
            || !body.len().is_multiple_of(16)
            || read_u32_le(&mmap, 48) as usize != body.len()
        {
            return Err("频道配置 PVF 载荷长度或对齐不符".into());
        }
        let mut text = body.to_vec();
        aes128_ecb(text.as_chunks_mut::<16>().0, &key, false);
        text.truncate(text.iter().position(|&b| b == 0).unwrap_or(text.len()));
        if !valid_channel_script(&text) {
            return Err("频道配置 PVF 解码后缺少有效的频道配置".into());
        }
        let path_lower = "channel.txt".to_owned();
        let hash = crc32_seeded(&mmap[..48], 0);
        let initial_enc = match choice {
            EncodingChoice::Fixed(enc) => enc,
            EncodingChoice::Auto => TextEncoding::KR,
        };
        Ok(Self {
            open_timings: OpenTimings::default(),
            path: path.to_path_buf(),
            mmap: Arc::new(mmap),
            tree_length: 0,
            tree_checksum: hash,
            file_count: 1,
            original_file_count: 1,
            body_offset: CHANNEL_HEADER,
            encoding: initial_enc,
            comment_encoding: initial_enc,
            encoding_auto: matches!(choice, EncodingChoice::Auto),
            entries: vec![LegacyEntry {
                name_checksum: 0,
                rel_offset: 0,
                data_len: text.len(),
                data_checksum: 0,
                name: path_lower.clone(),
                path_lower: path_lower.clone(),
                name_bytes: Vec::new(),
                override_data: None,
                original_index: Some(0),
                tree_offset: 0,
            }],
            by_path: HashMap::from([(path_lower, 0)]),
            layout: Layout::Channel { text, key },
            strings: OnceLock::new(),
            lst_cache: OnceLock::new(),
            mutation_epoch: 0,
        })
    }

    fn open_fixed(path: &Path, choice: EncodingChoice, mmap: Mmap) -> Result<Self, String> {
        if mmap.len() < FIXED_HEADER {
            return Err("固定目录 PVF 文件头不完整".into());
        }
        let body_offset = read_u32_le(&mmap, 8) as usize;
        let file_count = read_u32_le(&mmap, 12) as usize;
        let tree_length = file_count.saturating_mul(FIXED_ROW);
        let end = FIXED_HEADER.saturating_add(tree_length);
        let first_block = body_offset.saturating_add(FIXED_BODY_PREFIX);
        if file_count == 0 || end > body_offset || first_block > mmap.len() {
            return Err("固定目录 PVF 目录或载荷区超出文件范围".into());
        }
        let tree = &mmap[FIXED_HEADER..end];
        if read_u32_le(tree, 0) as usize != file_count || read_u32_le(tree, 12) != 0 {
            return Err("固定目录 PVF 首条目录记录异常".into());
        }

        // Each row stores the previous row's block address. Walking the physical
        // chain identifies the final logical entry even if it is not last on disk.
        let mut blocks = HashMap::with_capacity(file_count);
        let mut offset = first_block;
        let mut previous = first_block;
        for ordinal in 0..file_count {
            let header = mmap
                .get(offset..offset + FIXED_BLOCK)
                .ok_or_else(|| format!("固定目录 PVF 缺少第 {ordinal} 个载荷头"))?;
            let len = read_u32_le(header, 12) as usize;
            if read_u32_le(header, 0) != 1
                || read_u32_le(header, 4) != 1
                || read_u32_le(header, 8) as usize != offset
                || read_u32_le(header, 16) as usize != len
                || read_u32_le(header, 20) as usize != previous
                || offset + FIXED_BLOCK + len > mmap.len()
            {
                return Err(format!("固定目录 PVF 第 {ordinal} 个载荷头异常"));
            }
            blocks.insert(offset, (ordinal, len));
            previous = offset;
            offset += FIXED_BLOCK + len;
        }
        if offset != mmap.len() {
            return Err("固定目录 PVF 载荷数量与文件长度不符".into());
        }
        let mut entries = Vec::with_capacity(file_count);
        let mut by_path = HashMap::with_capacity(file_count);
        let mut physical_order = vec![0; file_count];
        for (i, row) in tree.as_chunks::<FIXED_ROW>().0.iter().enumerate() {
            let path_bytes = &row[16..];
            let stop = path_bytes
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| format!("固定目录 PVF 第 {i} 条路径缺少终止符"))?;
            let path_bytes = &path_bytes[..stop];
            if !path_bytes.starts_with(b"/") || path_bytes.len() == 1 {
                return Err(format!("固定目录 PVF 第 {i} 条路径异常"));
            }
            let name = TextEncoding::KR.decode(path_bytes);
            let path_lower = normalize_archive_path(&name[1..]);
            let next_row = (i + 1) * FIXED_ROW;
            let offset = if next_row < tree.len() {
                read_u32_le(tree, next_row + 12) as usize
            } else {
                *blocks.keys().next().ok_or("固定目录 PVF 缺少末条载荷")?
            };
            let (ordinal, data_len) = blocks
                .remove(&offset)
                .ok_or_else(|| format!("固定目录 PVF 第 {i} 条路径的载荷地址无效"))?;
            physical_order[ordinal] = i;
            by_path.entry(path_lower.clone()).or_insert(i);
            entries.push(LegacyEntry {
                name_checksum: 0,
                rel_offset: offset + FIXED_BLOCK - body_offset,
                data_len,
                data_checksum: 0,
                name,
                path_lower,
                name_bytes: Vec::new(),
                override_data: None,
                original_index: Some(i),
                tree_offset: i * FIXED_ROW,
            });
        }
        let tree_checksum = crc32_seeded(tree, 0);
        let initial_enc = match choice {
            EncodingChoice::Fixed(enc) => enc,
            EncodingChoice::Auto => TextEncoding::KR,
        };
        Ok(Self {
            open_timings: OpenTimings::default(),
            path: path.to_path_buf(),
            mmap: Arc::new(mmap),
            tree_length,
            tree_checksum,
            file_count,
            original_file_count: file_count,
            body_offset,
            encoding: initial_enc,
            comment_encoding: initial_enc,
            encoding_auto: matches!(choice, EncodingChoice::Auto),
            entries,
            by_path,
            layout: Layout::Fixed { physical_order },
            strings: OnceLock::new(),
            lst_cache: OnceLock::new(),
            mutation_epoch: 0,
        })
    }

    fn detect_text_encodings(&mut self) {
        let arc = self;
        if arc.encoding_auto {
            let started = Instant::now();
            let mut buffers: Vec<Vec<u8>> = Vec::new();
            // Sample named game scripts spread across the archive first so leftover
            // `.jpn.str`/`.kor.str` tables cannot override the archive's actual script language.
            let named: Vec<usize> = arc
                .entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    entry.data_len > 0
                        && entry.data_len <= 256 * 1024
                        && is_named_script_ext(&entry.path_lower)
                })
                .map(|(i, _)| i)
                .collect();
            let step = (named.len() / 400).max(1);
            for &i in named.iter().step_by(step) {
                let data = arc.read_data(&arc.entries[i]);
                if data.iter().any(|&b| b >= 0x80) {
                    buffers.push(data);
                    if buffers.len() >= 200 {
                        break;
                    }
                }
            }
            let detect_from = |buffers: &[Vec<u8>], allow_comments: bool| {
                let mut samples: Vec<&[u8]> = Vec::new();
                for buf in buffers {
                    collect_non_comment_samples(buf, &mut samples, 20_000);
                    if samples.len() >= 20_000 {
                        break;
                    }
                }
                if samples.is_empty() && allow_comments {
                    for buf in buffers {
                        collect_text_line_samples(buf, &mut samples, 20_000);
                        if samples.len() >= 20_000 {
                            break;
                        }
                    }
                }
                (!samples.is_empty()).then(|| detect_encoding(&samples))
            };
            let detected = detect_from(&buffers, false).or_else(|| {
                buffers.clear();
                for entry in &arc.entries {
                    if entry.data_len == 0 || entry.data_len > 512 * 1024 {
                        continue;
                    }
                    if entry.path_lower.ends_with(".str") {
                        let data = arc.read_data(entry);
                        if data.iter().any(|&b| b >= 0x80) {
                            buffers.push(data);
                            if buffers.len() >= 24 {
                                break;
                            }
                        }
                    }
                }
                if buffers.is_empty() {
                    for entry in arc.entries.iter().take(2000) {
                        if entry.data_len == 0 || entry.data_len > 256 * 1024 {
                            continue;
                        }
                        let data = arc.read_data(entry);
                        if data.iter().any(|&b| b >= 0x80) {
                            buffers.push(data);
                            if buffers.len() >= 400 {
                                break;
                            }
                        }
                    }
                }
                detect_from(&buffers, true)
            });
            if let Some(encoding) = detected {
                arc.encoding = encoding;
            }
            arc.open_timings.encoding_ms = started.elapsed().as_secs_f64() * 1000.0;
        }
        let started = Instant::now();
        let mut comment_bufs: Vec<Vec<u8>> = Vec::new();
        for entry in arc.entries.iter().take(3000) {
            if entry.data_len == 0 || entry.data_len > 256 * 1024 {
                continue;
            }
            let data = arc.read_data(entry);
            if data.windows(2).any(|w| w == b"//") && data.iter().any(|&b| b >= 0x80) {
                comment_bufs.push(data);
                if comment_bufs.len() >= 300 {
                    break;
                }
            }
        }
        let refs: Vec<&[u8]> = comment_bufs.iter().map(Vec::as_slice).collect();
        arc.comment_encoding = detect_comment_encoding(&refs, arc.encoding);
        arc.open_timings.comments_ms = started.elapsed().as_secs_f64() * 1000.0;
    }

    pub fn find(&self, path_lower: &str) -> Option<&LegacyEntry> {
        self.entries.get(self.path_index(path_lower)?)
    }

    fn path_index(&self, path_lower: &str) -> Option<usize> {
        let key = path_lower.replace('\\', "/").to_ascii_lowercase();
        self.by_path.get(&key).copied()
    }

    pub fn read_data(&self, entry: &LegacyEntry) -> Vec<u8> {
        if let Some(edit) = &entry.override_data {
            return edit.clone();
        }
        if let Layout::Channel { text, .. } = &self.layout {
            return text.clone();
        }
        let mut blob = self.read_aligned(entry);
        blob.truncate(entry.data_len);
        blob
    }

    fn read_aligned(&self, entry: &LegacyEntry) -> Vec<u8> {
        if entry.data_len == 0 {
            return Vec::new();
        }
        let take = match self.layout {
            Layout::ScriptPack { .. } => entry.data_len.next_multiple_of(4),
            Layout::Fixed { .. } => entry.data_len,
            Layout::Channel { .. } => unreachable!("channel is decoded during open"),
        };
        let start = self.body_offset.saturating_add(entry.rel_offset);
        let end = start.saturating_add(take);
        if end > self.mmap.len() {
            return Vec::new();
        }
        let mut blob = self.mmap[start..end].to_vec();
        match self.layout {
            Layout::ScriptPack { xor_key } => {
                decrypt_classic_with_key(&mut blob, entry.data_checksum, xor_key);
            }
            Layout::Fixed { .. } => {
                for pair in blob.as_chunks_mut::<2>().0 {
                    *pair = u16::from_be_bytes(*pair).wrapping_sub(0x0c74).to_le_bytes();
                }
            }
            Layout::Channel { .. } => unreachable!("channel is decoded during open"),
        }
        blob
    }

    pub fn read_by_path(&self, path_lower: &str) -> Vec<u8> {
        self.find(path_lower)
            .map(|e| self.read_data(e))
            .unwrap_or_default()
    }

    pub(super) fn script_name(&self, path: &str) -> Option<String> {
        let entry = self.find(path)?;
        if !is_named_script_ext(&entry.path_lower) {
            return None;
        }
        self.name_from_bytes(&entry.path_lower, &self.read_data(entry))
    }

    pub(super) const fn text_codec(&self) -> TextCodec {
        TextCodec {
            base: self.encoding,
            comment: self.comment_encoding,
        }
    }

    pub(super) fn name_from_bytes(&self, path: &str, data: &[u8]) -> Option<String> {
        if !is_named_script_ext(path) {
            return None;
        }
        extract_plain_text_script_name_at(path, data, self.text_codec(), |id, key| {
            self.string_view().lookup_title(id, key)
        })
    }

    #[cfg(feature = "gui")]
    pub(in crate::core::archive) fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch
    }

    pub(super) fn set_encoding(&mut self, encoding: TextEncoding) {
        self.encoding = encoding;
        self.encoding_auto = false;
        self.strings.take();
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
    }

    pub(crate) fn lookup_string_link(&self, id: i32, key: &str) -> Option<String> {
        self.string_view().lookup_str_opt(id, key)
    }

    fn string_view(&self) -> &StringView {
        let strings = self.strings.get_or_init(|| {
            // Search and index workers can wait on this cache, so its initializer
            // cannot dispatch work to the same pool.
            let mut view = StringView::new();
            let mut paths = HashSet::new();
            let list = self
                .find("n_string.lst")
                .or_else(|| self.find("string.lst"));
            if let Some(list) = list {
                paths.insert(list.path_lower.clone());
                let raw = self.read_data(list);
                view.load(
                    &raw,
                    raw.len(),
                    &StringTable::new(self.encoding),
                    self.text_codec(),
                    false,
                    |path| {
                        let entry = self.find(path)?;
                        paths.insert(entry.path_lower.clone());
                        Some(Cow::Owned(self.read_data(entry)))
                    },
                );
            }
            let str_paths: Vec<_> = self
                .entries
                .iter()
                .filter(|entry| entry.path_lower.ends_with(".str"))
                .map(|entry| entry.path_lower.clone())
                .collect();
            view.auto_index_from_paths(&str_paths, self.text_codec(), false, |path| {
                let entry = self.find(path)?;
                paths.insert(entry.path_lower.clone());
                Some(self.read_data(entry))
            });
            LegacyStrings { view, paths }
        });
        &strings.view
    }

    pub const fn supports_tree_ops(&self) -> bool {
        matches!(
            self.layout,
            Layout::ScriptPack { .. } | Layout::Fixed { .. }
        )
    }

    pub(crate) const fn is_fixed_layout(&self) -> bool {
        matches!(self.layout, Layout::Fixed { .. })
    }

    fn structure_modified(&self) -> bool {
        self.entries.len() != self.original_file_count
            || self
                .entries
                .iter()
                .enumerate()
                .any(|(i, e)| e.original_index != Some(i))
    }

    pub(crate) fn has_edits(&self) -> bool {
        self.structure_modified() || self.entries.iter().any(|e| e.override_data.is_some())
    }

    pub fn entry_size(&self, path: &str) -> Option<usize> {
        self.find(path).map(|entry| self.current_entry_size(entry))
    }

    fn current_entry_size(&self, entry: &LegacyEntry) -> usize {
        entry
            .override_data
            .as_ref()
            .map_or(entry.data_len, Vec::len)
    }

    pub fn is_modified(&self, path: &str) -> bool {
        self.find(path)
            .is_some_and(|entry| entry.override_data.is_some() || entry.original_index.is_none())
    }

    pub fn write_file_by_path(&mut self, path: &str, data: &[u8]) -> Result<(), String> {
        let (index, edit) = self.prepare_replacement(path, data)?;
        self.apply_replacement(index, edit);
        Ok(())
    }

    pub(crate) fn prepare_replacement<'a>(
        &self,
        path: &str,
        data: &'a [u8],
    ) -> Result<(usize, Option<&'a [u8]>), String> {
        let idx = self
            .path_index(path)
            .ok_or_else(|| format!("条目不存在: {path}"))?;
        let entry = &self.entries[idx];
        if entry.original_index.is_some() && data.len() == entry.data_len {
            let original_matches = match &self.layout {
                Layout::Channel { text, .. } => text == data,
                _ => self.read_aligned(entry).get(..entry.data_len) == Some(data),
            };
            if original_matches {
                return Ok((idx, None));
            }
        }
        if data.len() > i32::MAX as usize {
            return Err(format!("{} 条目超过大小上限", self.format_name()));
        }
        if matches!(self.layout, Layout::Channel { .. })
            && (data.len() >= CHANNEL_MAX_BODY || !valid_channel_script(data))
        {
            return Err(
                "频道配置需要完整的 [dungeon] 和 [server] 段、无 NUL 字节且小于 1 MiB".into(),
            );
        }
        Ok((idx, Some(data)))
    }

    pub(crate) fn apply_replacement(&mut self, index: usize, edit: Option<&[u8]>) {
        if let Some(entry) = self.entries.get_mut(index) {
            if self
                .strings
                .get()
                .is_some_and(|strings| strings.paths.contains(&entry.path_lower))
            {
                self.strings.take();
            }
            let is_lst = super::classic::tables::is_lst_file_path(&entry.path_lower);
            entry.override_data = edit.map(ToOwned::to_owned);
            if is_lst {
                self.lst_cache.take();
            }
            self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
        }
    }

    pub(crate) fn validate_new_path(&self, norm: &str) -> Result<(), String> {
        if !self.supports_tree_ops() {
            return Err(format!("{} 不支持新增条目", self.format_name()));
        }
        validate_rel_path_segments(norm)?;
        if matches!(self.layout, Layout::Fixed { .. }) {
            let fixed_name = format!("/{norm}");
            let encoded = TextEncoding::KR.encode(&fixed_name);
            if encoded.len() >= FIXED_ROW - 16 || encoded.contains(&0) {
                return Err(format!("固定目录 PVF 路径过长或包含非法字节: {norm}"));
            }
            if normalize_archive_path(&TextEncoding::KR.decode(&encoded)[1..]) != norm {
                return Err(format!("固定目录 PVF 文件名无法按 CP949 无损编码: {norm}"));
            }
        }
        Ok(())
    }

    /// Updates an existing entry or appends a new entry to a `DNF_SCRIPT_PACK` or `Fixed` archive.
    /// Returns `true` only when a brand-new directory row is inserted.
    pub fn try_upsert_file_by_path(&mut self, path: &str, bytes: &[u8]) -> Result<bool, String> {
        if self.path_index(path).is_some() {
            self.write_file_by_path(path, bytes)?;
            return Ok(false);
        }
        let norm = normalize_rel_path(path);
        if self.path_index(&norm).is_some() {
            self.write_file_by_path(&norm, bytes)?;
            return Ok(false);
        }
        self.validate_new_path(&norm)?;
        if bytes.len() > i32::MAX as usize {
            return Err(format!("{} 条目超过大小上限", self.format_name()));
        }
        let is_fixed = matches!(self.layout, Layout::Fixed { .. });
        let (name, name_bytes, name_checksum) = if is_fixed {
            let fixed_name = format!("/{norm}");
            let encoded = TextEncoding::KR.encode(&fixed_name);
            (fixed_name, encoded, 0)
        } else {
            let name_bytes = norm.as_bytes().to_vec();
            let name_checksum = filename_hash(&name_bytes);
            (norm.clone(), name_bytes, name_checksum)
        };
        let idx = self.entries.len();
        let entry = LegacyEntry {
            name_checksum,
            rel_offset: 0,
            data_len: bytes.len(),
            data_checksum: 0,
            name,
            path_lower: norm.clone(),
            name_bytes,
            override_data: Some(bytes.to_vec()),
            original_index: None,
            tree_offset: usize::MAX,
        };
        let reload_strings = self.affects_script_names(&norm);
        let reload_lst = super::classic::tables::is_lst_file_path(&norm);
        self.entries.push(entry);
        self.by_path.insert(norm, idx);
        self.file_count = self.entries.len();
        if reload_strings {
            self.strings.take();
        }
        if reload_lst {
            self.lst_cache.take();
        }
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
        Ok(true)
    }

    /// Removes entries in request order from a `DNF_SCRIPT_PACK` archive, preserving exact
    /// directory records for lossless undo/redo.
    pub(crate) fn take_files<'a>(
        &mut self,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> Vec<RemovedLegacyFile> {
        if !self.supports_tree_ops() {
            return Vec::new();
        }
        let mut rows: Vec<_> = paths
            .into_iter()
            .filter_map(|p| self.path_index(p))
            .collect();
        if rows.is_empty() {
            return Vec::new();
        }
        if let &[index] = rows.as_slice() {
            let entry = self.entries.remove(index);
            let reload = self.affects_script_names(&entry.path_lower);
            self.refresh_directory(reload);
            self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
            return vec![RemovedLegacyFile { index, entry }];
        }
        let mut sorted = rows.clone();
        sorted.sort_unstable();
        sorted.dedup();
        // Keep only first occurrence of duplicate requests in request order.
        let mut seen = HashSet::with_capacity(sorted.len());
        rows.retain(|r| seen.insert(*r));

        let mut slots = DirectorySlots::full(self.entries.len());
        let mut next = sorted.iter().copied().peekable();
        let mut row = 0;
        let extracted = self.entries.extract_if(.., |_| {
            let take = next.next_if_eq(&row).is_some();
            row += 1;
            take
        });
        let mut records: HashMap<_, _> = sorted.iter().copied().zip(extracted).collect();
        let reload = records
            .values()
            .any(|entry| self.affects_script_names(&entry.path_lower));
        self.refresh_directory(reload);
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
        rows.into_iter()
            .map(|original| RemovedLegacyFile {
                index: slots.remove(original),
                entry: records.remove(&original).expect("indexed directory row"),
            })
            .collect()
    }

    /// Restores previously removed `DNF_SCRIPT_PACK` rows in reverse history order.
    pub(crate) fn restore_files<'a>(
        &mut self,
        records: impl IntoIterator<Item = &'a RemovedLegacyFile>,
    ) {
        let records: Vec<_> = records.into_iter().collect();
        if records.is_empty() {
            return;
        }
        self.mutation_epoch = self.mutation_epoch.wrapping_add(1);
        let reload = records
            .iter()
            .any(|r| self.affects_script_names(&r.entry.path_lower));
        if let &[record] = records.as_slice() {
            self.entries.insert(record.index, record.entry.clone());
        } else {
            let mut src = self.entries.len();
            let mut end = src + records.len();
            let mut slots = DirectorySlots::full(end);
            let mut insertions: Vec<_> = records
                .into_iter()
                .rev()
                .map(|r| (slots.take_rank(r.index), &r.entry))
                .collect();
            insertions.sort_unstable_by_key(|&(slot, _)| slot);
            self.entries.resize_with(end, || LegacyEntry {
                name_checksum: 0,
                rel_offset: 0,
                data_len: 0,
                data_checksum: 0,
                name: String::new(),
                path_lower: String::new(),
                name_bytes: Vec::new(),
                override_data: None,
                original_index: None,
                tree_offset: usize::MAX,
            });
            for (slot, entry) in insertions.into_iter().rev() {
                for dst in (slot + 1..end).rev() {
                    src -= 1;
                    self.entries.swap(src, dst);
                }
                self.entries[slot] = entry.clone();
                end = slot;
            }
        }
        self.refresh_directory(reload);
    }

    fn refresh_directory(&mut self, reload_strings: bool) {
        self.by_path.clear();
        for (i, entry) in self.entries.iter().enumerate() {
            self.by_path.entry(entry.path_lower.clone()).or_insert(i);
        }
        self.file_count = self.entries.len();
        if reload_strings {
            self.strings.take();
        }
        self.lst_cache.take();
    }

    pub(crate) fn affects_script_names(&self, path: &str) -> bool {
        super::classic::stringview::is_string_link_table(path)
            || self
                .strings
                .get()
                .is_some_and(|strings| strings.paths.contains(&normalize_archive_path(path)))
    }

    pub(super) const fn has_stored_crc(&self) -> bool {
        matches!(self.layout, Layout::ScriptPack { .. })
    }

    pub fn verify_all(&self) -> (usize, usize) {
        if !self.has_stored_crc() {
            // Structural verification is performed on open for layouts without stored CRCs.
            return (self.entries.len(), 0);
        }
        let bad = self
            .entries
            .par_iter()
            .filter(|entry| {
                entry.override_data.is_none()
                    && entry.original_index.is_some()
                    && entry.data_len > 0
                    && crc32_seeded(&self.read_aligned(entry), entry.rel_offset as u32)
                        != entry.data_checksum
            })
            .count();
        (self.entries.len() - bad, bad)
    }

    pub fn save(&self, out_path: &Path, progress: &AtomicU32) -> Result<(), String> {
        self.save_diagnosed(out_path, progress, super::Publish::Replace)
            .map_err(|e| e.message)
    }

    pub(super) fn save_diagnosed(
        &self,
        out_path: &Path,
        progress: &AtomicU32,
        publish: super::Publish,
    ) -> Result<(), super::ArchiveSaveError> {
        self.save_diagnosed_with_deleted(out_path, progress, publish, &[])
    }

    pub(super) fn save_diagnosed_with_deleted(
        &self,
        out_path: &Path,
        progress: &AtomicU32,
        publish: super::Publish,
        deleted_paths: &[String],
    ) -> Result<(), super::ArchiveSaveError> {
        if !self.has_edits() {
            self.write_verified_copy(out_path, publish, None, deleted_paths, |file| {
                file.write_all(&self.mmap)
            })?;
            progress.store(100, Ordering::Relaxed);
            return Ok(());
        }
        let xor_key = match &self.layout {
            Layout::ScriptPack { xor_key } => *xor_key,
            Layout::Fixed { physical_order } => {
                return self.save_fixed(out_path, progress, publish, physical_order, deleted_paths);
            }
            Layout::Channel { key, .. } => {
                return self.save_channel(out_path, progress, publish, key);
            }
        };
        if self.structure_modified() {
            return self.save_script_pack_rebuilt(
                out_path,
                progress,
                publish,
                xor_key,
                deleted_paths,
            );
        }
        let mut tree = self.mmap[HEADER_SIZE..self.body_offset].to_vec();
        decrypt_classic_with_key(&mut tree, self.tree_checksum, xor_key);
        let body = &self.mmap[self.body_offset..];
        let mut header = self.mmap[..HEADER_SIZE].to_vec();
        self.write_verified_copy(out_path, publish, None, deleted_paths, |file| {
            let mut w = BufWriter::new(file);
            progress.store(30, Ordering::Relaxed);
            w.seek(SeekFrom::Start(self.body_offset as u64))?;
            w.write_all(body)?;
            let mut offset = body.len().next_multiple_of(4);
            w.write_all(&[0; 3][..offset - body.len()])?;
            let mut block = Vec::new();
            for entry in &self.entries {
                let Some(edit) = &entry.override_data else {
                    continue;
                };
                let rel = i32::try_from(offset)
                    .map_err(|_| io::Error::other("DNF_SCRIPT_PACK 载荷偏移超出上限"))?;
                block.clear();
                block.extend_from_slice(edit);
                block.resize(edit.len().next_multiple_of(4), 0);
                let sum = crc32_seeded(&block, rel as u32);
                encrypt_classic_with_key(&mut block, sum, xor_key);
                let start = entry.tree_offset + 4;
                tree[start..start + 4].copy_from_slice(&rel.to_le_bytes());
                tree[start + 4..start + 8].copy_from_slice(&(edit.len() as i32).to_le_bytes());
                tree[start + 8..start + 12].copy_from_slice(&sum.to_le_bytes());
                w.write_all(&block)?;
                offset += block.len();
            }
            let tree_checksum = create_buff_key(&tree, self.tree_length, self.entries.len() as u32);
            encrypt_classic_with_key(&mut tree, tree_checksum, xor_key);
            header[19..23].copy_from_slice(&tree_checksum.to_le_bytes());
            w.seek(SeekFrom::Start(0))?;
            w.write_all(&header)?;
            w.write_all(&tree)?;
            w.flush()
        })?;
        progress.store(100, Ordering::Relaxed);
        Ok(())
    }

    fn save_script_pack_rebuilt(
        &self,
        out_path: &Path,
        progress: &AtomicU32,
        publish: super::Publish,
        xor_key: u32,
        deleted_paths: &[String],
    ) -> Result<(), super::ArchiveSaveError> {
        progress.store(5, Ordering::Relaxed);
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by_key(|&i| self.entries[i].name_checksum);

        let file_count = order.len();
        let raw_tree_size: usize = order
            .iter()
            .map(|&i| RECORD_SIZE + self.entries[i].name_bytes.len())
            .sum();
        let tree_len = raw_tree_size.next_multiple_of(4);
        let stored_tree_len =
            i32::try_from(tree_len).map_err(|_| "DNF_SCRIPT_PACK 目录树超过大小上限")?;
        let stored_file_count =
            i32::try_from(file_count).map_err(|_| "DNF_SCRIPT_PACK 条目数超过上限")?;

        let mut plan: Vec<(usize, i32, i32)> = Vec::with_capacity(file_count);
        let mut data_offset = 0usize;
        for &idx in &order {
            let len = self.current_entry_size(&self.entries[idx]);
            let stored_len = i32::try_from(len).map_err(|_| "DNF_SCRIPT_PACK 条目超过大小上限")?;
            let rel = i32::try_from(data_offset).map_err(|_| "DNF_SCRIPT_PACK 载荷偏移超出上限")?;
            plan.push((idx, rel, stored_len));
            data_offset = data_offset
                .checked_add(len.next_multiple_of(4))
                .ok_or("DNF_SCRIPT_PACK 载荷总大小溢出")?;
        }
        progress.store(15, Ordering::Relaxed);

        let encrypted_blocks: Vec<(u32, Vec<u8>)> = plan
            .par_iter()
            .map(|&(idx, rel, stored_len)| {
                let entry = &self.entries[idx];
                let data_len = stored_len as usize;
                if data_len == 0 {
                    return (crc32_seeded(&[], rel as u32), Vec::new());
                }
                let mut block = if let Some(edit) = &entry.override_data {
                    let mut b = Vec::with_capacity(data_len.next_multiple_of(4));
                    b.extend_from_slice(edit);
                    b.resize(data_len.next_multiple_of(4), 0);
                    b
                } else {
                    let mut b = self.read_aligned(entry);
                    b.resize(data_len.next_multiple_of(4), 0);
                    b
                };
                let sum = crc32_seeded(&block, rel as u32);
                encrypt_classic_with_key(&mut block, sum, xor_key);
                (sum, block)
            })
            .collect();
        progress.store(55, Ordering::Relaxed);

        let mut tree_buf = vec![0u8; tree_len];
        let mut cursor = 0usize;
        for (&(idx, rel, stored_len), &(sum, _)) in plan.iter().zip(&encrypted_blocks) {
            let entry = &self.entries[idx];
            let nlen = entry.name_bytes.len();
            tree_buf[cursor..cursor + 4].copy_from_slice(&entry.name_checksum.to_le_bytes());
            tree_buf[cursor + 4..cursor + 8].copy_from_slice(&rel.to_le_bytes());
            tree_buf[cursor + 8..cursor + 12].copy_from_slice(&stored_len.to_le_bytes());
            tree_buf[cursor + 12..cursor + 16].copy_from_slice(&sum.to_le_bytes());
            tree_buf[cursor + 16..cursor + 20].copy_from_slice(&(nlen as i32).to_le_bytes());
            tree_buf[cursor + 20..cursor + 20 + nlen].copy_from_slice(&entry.name_bytes);
            cursor += RECORD_SIZE + nlen;
        }
        let tree_checksum = create_buff_key(&tree_buf, tree_len, file_count as u32);
        encrypt_classic_with_key(&mut tree_buf, tree_checksum, xor_key);
        progress.store(65, Ordering::Relaxed);

        self.write_verified_copy(out_path, publish, Some(&order), deleted_paths, |file| {
            let mut w = BufWriter::with_capacity(8 * 1024 * 1024, file);
            w.write_all(b"DNF_SCRIPT_PACK")?;
            w.write_all(&stored_tree_len.to_le_bytes())?;
            w.write_all(&tree_checksum.to_le_bytes())?;
            w.write_all(&stored_file_count.to_le_bytes())?;
            w.write_all(&tree_buf)?;
            for (i, (_, block)) in encrypted_blocks.iter().enumerate() {
                if !block.is_empty() {
                    w.write_all(block)?;
                }
                if i % 4096 == 0 && file_count > 0 {
                    progress.store(65 + ((i * 34) / file_count) as u32, Ordering::Relaxed);
                }
            }
            w.flush()
        })?;
        progress.store(100, Ordering::Relaxed);
        Ok(())
    }

    fn save_channel(
        &self,
        out: &Path,
        progress: &AtomicU32,
        publish: super::Publish,
        key: &[u8; 16],
    ) -> Result<(), super::ArchiveSaveError> {
        self.write_verified_copy(out, publish, None, &[], |file| {
            let mut data = self.entries[0]
                .override_data
                .clone()
                .expect("channel edit exists");
            data.resize((data.len() + 1).next_multiple_of(16), 0);
            aes128_ecb(data.as_chunks_mut::<16>().0, key, true);
            file.write_all(&self.mmap[..48])?;
            file.write_all(&(data.len() as u32).to_le_bytes())?;
            file.write_all(&data)
        })?;
        progress.store(100, Ordering::Relaxed);
        Ok(())
    }

    fn save_fixed(
        &self,
        out_path: &Path,
        progress: &AtomicU32,
        publish: super::Publish,
        original_physical_order: &[usize],
        deleted_paths: &[String],
    ) -> Result<(), super::ArchiveSaveError> {
        if self.entries.is_empty() {
            return Err("固定目录 PVF 至少需要保留 1 个文件".into());
        }
        let structure_changed = self.structure_modified();
        let (body_start, mut prefix, physical_order) = if !structure_changed {
            let body_start = self.body_offset + FIXED_BODY_PREFIX;
            (
                body_start,
                self.mmap[..body_start].to_vec(),
                original_physical_order.to_vec(),
            )
        } else {
            let old_tree_end = FIXED_HEADER + self.original_file_count * FIXED_ROW;
            let gap = self.body_offset.saturating_sub(old_tree_end);
            let new_body_offset = FIXED_HEADER
                .checked_add(self.entries.len().saturating_mul(FIXED_ROW))
                .and_then(|n| n.checked_add(gap))
                .ok_or("固定目录 PVF 目录区长度溢出")?;
            let body_start = new_body_offset
                .checked_add(FIXED_BODY_PREFIX)
                .ok_or("固定目录 PVF 载荷起始偏移溢出")?;
            let body_offset_u32 =
                u32::try_from(new_body_offset).map_err(|_| "固定目录 PVF 目录区偏移超出上限")?;
            let count_u32 =
                u32::try_from(self.entries.len()).map_err(|_| "固定目录 PVF 文件数量超出上限")?;
            let mut prefix = vec![0u8; body_start];
            prefix[..8].copy_from_slice(&FIXED_MAGIC);
            prefix[8..12].copy_from_slice(&body_offset_u32.to_le_bytes());
            prefix[12..16].copy_from_slice(&count_u32.to_le_bytes());
            for (i, entry) in self.entries.iter().enumerate() {
                let row_start = FIXED_HEADER + i * FIXED_ROW;
                if let Some(orig_idx) = entry.original_index {
                    let orig_start = FIXED_HEADER + orig_idx * FIXED_ROW;
                    // Copy bytes [0..12] verbatim from the original row; note that the exact
                    // meaning of row bytes [4..12] is unknown (row 0's [0..4] is overwritten below).
                    prefix[row_start..row_start + 12]
                        .copy_from_slice(&self.mmap[orig_start..orig_start + 12]);
                    prefix[row_start + 16..row_start + FIXED_ROW]
                        .copy_from_slice(&self.mmap[orig_start + 16..orig_start + FIXED_ROW]);
                } else {
                    let encoded = if !entry.name_bytes.is_empty() {
                        entry.name_bytes.clone()
                    } else {
                        TextEncoding::KR.encode(&format!("/{}", entry.path_lower))
                    };
                    if encoded.len() >= FIXED_ROW - 16 {
                        return Err(super::ArchiveSaveError::new(
                            "prepare",
                            format!("固定目录 PVF 路径过长: {}", entry.path_lower),
                        ));
                    }
                    prefix[row_start + 16..row_start + 16 + encoded.len()]
                        .copy_from_slice(&encoded);
                }
            }
            // Row 0 stores total file_count at [0..4] and 0 at [12..16].
            prefix[FIXED_HEADER..FIXED_HEADER + 4].copy_from_slice(&count_u32.to_le_bytes());
            prefix[FIXED_HEADER + 12..FIXED_HEADER + 16].copy_from_slice(&0u32.to_le_bytes());
            if gap > 0 {
                let new_tree_end = FIXED_HEADER + self.entries.len() * FIXED_ROW;
                prefix[new_tree_end..new_tree_end + gap]
                    .copy_from_slice(&self.mmap[old_tree_end..self.body_offset]);
            }
            prefix[new_body_offset..body_start].copy_from_slice(
                &self.mmap[self.body_offset..self.body_offset + FIXED_BODY_PREFIX],
            );

            // Preserve original physical order for surviving entries, then append newly created entries.
            let mut orig_to_cur: HashMap<usize, usize> = HashMap::with_capacity(self.entries.len());
            for (cur_idx, entry) in self.entries.iter().enumerate() {
                if let Some(orig_idx) = entry.original_index {
                    orig_to_cur.insert(orig_idx, cur_idx);
                }
            }
            let mut order = Vec::with_capacity(self.entries.len());
            for &orig_idx in original_physical_order {
                if let Some(&cur_idx) = orig_to_cur.get(&orig_idx) {
                    order.push(cur_idx);
                }
            }
            for (cur_idx, entry) in self.entries.iter().enumerate() {
                if entry.original_index.is_none() {
                    order.push(cur_idx);
                }
            }
            (body_start, prefix, order)
        };

        let mut offset = body_start;
        let mut rows = Vec::with_capacity(self.entries.len());
        for &i in &physical_order {
            let entry = &self.entries[i];
            let len = self.current_entry_size(entry);
            let address = u32::try_from(offset).map_err(|_| "固定目录 PVF 载荷地址超出上限")?;
            if i + 1 < self.entries.len() {
                let field = FIXED_HEADER + (i + 1) * FIXED_ROW + 12;
                prefix[field..field + 4].copy_from_slice(&address.to_le_bytes());
            }
            rows.push((entry, address, len as u32));
            offset += FIXED_BLOCK + len;
        }
        self.write_verified_copy(out_path, publish, None, deleted_paths, |file| {
            let mut writer = BufWriter::new(file);
            writer.write_all(&prefix)?;
            let mut previous = body_start as u32;
            for (i, (entry, address, len)) in rows.into_iter().enumerate() {
                for field in [1, 1, address, len, len, previous] {
                    writer.write_all(&field.to_le_bytes())?;
                }
                previous = address;
                if let Some(edit) = &entry.override_data {
                    let mut encoded = edit.clone();
                    for pair in encoded.as_chunks_mut::<2>().0 {
                        *pair = u16::from_le_bytes(*pair).wrapping_add(0x0c74).to_be_bytes();
                    }
                    writer.write_all(&encoded)?;
                } else {
                    let start = self.body_offset + entry.rel_offset;
                    writer.write_all(&self.mmap[start..start + entry.data_len])?;
                }
                progress.store(
                    (99 * (i + 1) / self.entries.len().max(1)) as u32,
                    Ordering::Relaxed,
                );
            }
            writer.flush()
        })?;
        progress.store(100, Ordering::Relaxed);
        Ok(())
    }

    fn write_verified_copy(
        &self,
        out: &Path,
        publish: super::Publish,
        order: Option<&[usize]>,
        deleted_paths: &[String],
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> Result<(), super::ArchiveSaveError> {
        if publish == super::Publish::Replace && !self.has_edits() {
            return super::write_archive_copy(Some(&self.path), out, write);
        }
        super::write_verified_archive_copy(Some(&self.path), out, publish, write, |path| {
            let reopened = Self::open(path, EncodingChoice::Fixed(self.encoding))?;
            let (ok, bad) = reopened.verify_all();
            if reopened.format_name() != self.format_name() || bad != 0 || ok != self.entries.len()
            {
                return Err(format!(
                    "{} 结构或载荷校验失败（{bad} 条失败）",
                    self.format_name()
                ));
            }
            // Match the actual directory row, not a path lookup that can alias a
            // duplicate or return empty bytes for a missing zero-length edit.
            for (written, saved) in reopened.entries.iter().enumerate() {
                let original_idx = order.map_or(written, |ord| ord[written]);
                let entry = &self.entries[original_idx];
                if saved.path_lower != entry.path_lower
                    || (order.is_some()
                        && (saved.name_bytes != entry.name_bytes
                            || saved.name_checksum != entry.name_checksum
                            || saved.data_len != self.current_entry_size(entry)))
                {
                    return Err(format!("旧版 PVF 目录回读不一致: {}", entry.path_lower));
                }
                if let Some(edit) = &entry.override_data
                    && reopened.read_data(saved) != *edit
                {
                    return Err(format!("旧版 PVF 条目回读不一致: {}", entry.path_lower));
                }
            }
            if let Some(path) = deleted_paths
                .iter()
                .find(|path| reopened.find(path).is_some())
            {
                return Err(format!("已删除的条目仍出现在输出封包中: {path}"));
            }
            Ok(())
        })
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
                keyword: keyword.to_owned(),
                start_match,
                use_like: false,
                max,
            },
            SearchScope::default(),
        )
    }

    pub(super) fn search_request(
        &self,
        req: &SearchRequest,
        scope: SearchScope<'_>,
    ) -> SearchOutcome {
        let t0 = scope.started.unwrap_or_else(Instant::now);
        let limit = search_limit(req.max);

        let visible = |e: &LegacyEntry| {
            !scope.unpaged
                || self.by_path.len() == self.entries.len()
                || self
                    .find(&e.path_lower)
                    .is_some_and(|active| std::ptr::eq(e, active))
        };
        match req.kind {
            SearchKind::String | SearchKind::Name | SearchKind::Script | SearchKind::Number => {
                let number = if req.kind == SearchKind::Number {
                    let Ok(n) = req.keyword.trim().parse::<i32>() else {
                        let mut out = scope.page(std::iter::empty(), limit, false, t0, 0);
                        out.message = "数值搜索需要整数关键字".into();
                        return out;
                    };
                    Some(n)
                } else {
                    None
                };
                let matcher = KeywordMatcher::new(&req.keyword, req.start_match, req.use_like);
                let hits: Vec<SearchHit> = self
                    .entries
                    .par_iter()
                    .take_any_while(|_| !scope.is_cancelled())
                    .filter_map(|e| {
                        if !visible(e)
                            || !scope.accepts_path(&e.path_lower)
                            || t0.elapsed() > DEFAULT_BUDGET
                        {
                            return None;
                        }
                        let path = &e.path_lower;
                        let size = self.current_entry_size(e);
                        let named = is_named_script_ext(path);
                        if req.kind == SearchKind::Name {
                            let name = if named && (1..=MAX_PLAIN_TEXT_BYTES).contains(&size) {
                                self.name_from_bytes(path, &self.read_data(e))
                            } else {
                                None
                            };
                            return scope.matches_name(&matcher, path, name.as_deref()).then(
                                || SearchHit {
                                    path: path.clone(),
                                    name,
                                    size,
                                },
                            );
                        }
                        if size == 0
                            || number.is_some()
                                && (size > MAX_PLAIN_TEXT_BYTES || path.ends_with(".str"))
                            || req.kind == SearchKind::Script
                                && !(super::super::catalog::dict::is_plain_script_ext(path)
                                    || path == "channel.txt"
                                    || (super::search::ScriptQuery::parse(&req.keyword)
                                        .tag()
                                        .is_none()
                                        && path.ends_with(".nut")))
                        {
                            return None;
                        }
                        let data = self.read_data(e);
                        let name = if let Some(n) = number {
                            if !(is_text_like_ext(path) || looks_like_plain_text(&data))
                                || !super::search::plain_bytes_match_number(
                                    path,
                                    &data,
                                    n,
                                    self.text_codec(),
                                )
                            {
                                return None;
                            }
                            named.then(|| self.name_from_bytes(path, &data)).flatten()
                        } else {
                            if !is_text_like_ext(path) && !looks_like_plain_text(&data) {
                                return None;
                            }
                            let decoded = decode_text_fast(path, &data, self.text_codec());
                            let resolve_link = |id, key: &str| self.lookup_string_link(id, key);
                            let matched = if req.kind == SearchKind::Script {
                                super::search::script_matches_with_links(
                                    &decoded,
                                    &req.keyword,
                                    &matcher,
                                    Some(&resolve_link),
                                )
                            } else {
                                plain_text_matches_keyword(
                                    &decoded,
                                    &matcher,
                                    req.start_match || req.use_like,
                                    Some(resolve_link),
                                )
                            };
                            if !matched {
                                return None;
                            }
                            named.then(|| self.name_from_bytes(path, &data)).flatten()
                        };
                        Some(SearchHit {
                            path: path.clone(),
                            name,
                            size,
                        })
                    })
                    .collect();
                super::search::finalize_hits(
                    hits,
                    limit,
                    t0.elapsed() > DEFAULT_BUDGET,
                    t0,
                    0,
                    scope,
                )
            }
            SearchKind::Path => {
                let kw_lower = req.keyword.to_lowercase();
                let hits = self
                    .entries
                    .iter()
                    .take_while(|_| !scope.is_cancelled())
                    .filter(|e| {
                        visible(e)
                            && e.path_lower.contains(&kw_lower)
                            && scope.accepts_path(&e.path_lower)
                    })
                    .map(|e| SearchHit {
                        path: e.path_lower.clone(),
                        name: is_named_script_ext(&e.path_lower)
                            .then(|| self.name_from_bytes(&e.path_lower, &self.read_data(e)))
                            .flatten(),
                        size: self.current_entry_size(e),
                    });
                scope.page(hits, limit, false, t0, 0)
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn synthetic_script_pack_bytes(files: &[(&str, &[u8])], xor_key: u32) -> Vec<u8> {
    let mut rows: Vec<(u32, Vec<u8>, Vec<u8>)> = files
        .iter()
        .map(|&(path, data)| {
            let name_bytes = path.as_bytes().to_vec();
            (filename_hash(&name_bytes), name_bytes, data.to_vec())
        })
        .collect();
    rows.sort_by_key(|(hash, _, _)| *hash);

    let mut body = Vec::new();
    let mut tree = Vec::new();
    for (name_checksum, name_bytes, raw) in &rows {
        let rel_offset = body.len() as u32;
        let data_len = raw.len() as u32;
        let aligned = (raw.len() + 3) & !3;
        let mut buf = vec![0u8; aligned];
        buf[..raw.len()].copy_from_slice(raw);
        let data_checksum = crc32_seeded(&buf, *name_checksum);
        encrypt_classic_with_key(&mut buf, data_checksum, xor_key);
        body.extend_from_slice(&buf);

        tree.extend_from_slice(&name_checksum.to_le_bytes());
        tree.extend_from_slice(&rel_offset.to_le_bytes());
        tree.extend_from_slice(&data_len.to_le_bytes());
        tree.extend_from_slice(&data_checksum.to_le_bytes());
        tree.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
        tree.extend_from_slice(name_bytes);
    }
    let aligned_tree = (tree.len() + 3) & !3;
    tree.resize(aligned_tree, 0);
    let file_count = rows.len() as u32;
    let tree_crc = crc32_seeded(&tree, file_count);
    encrypt_classic_with_key(&mut tree, tree_crc, xor_key);

    let mut out = b"DNF_SCRIPT_PACK".to_vec();
    out.extend_from_slice(&(tree.len() as u32).to_le_bytes());
    out.extend_from_slice(&tree_crc.to_le_bytes());
    out.extend_from_slice(&file_count.to_le_bytes());
    out.extend_from_slice(&tree);
    out.extend_from_slice(&body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::archive::Source;
    use std::fs;

    fn script_pack_bytes() -> Vec<u8> {
        let mut data = *b"text";
        let sum = crc32_seeded(&data, 0);
        encrypt_classic_with_key(&mut data, sum, 0);
        let mut tree: Vec<_> = [0, 0, 4, sum, 4]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
        tree.extend(b"file");
        let crc = crc32_seeded(&tree, 1);
        encrypt_classic_with_key(&mut tree, crc, 0);
        let mut bytes = b"DNF_SCRIPT_PACK".to_vec();
        bytes.extend(
            [tree.len() as u32, crc, 1]
                .into_iter()
                .flat_map(u32::to_le_bytes),
        );
        bytes.extend(tree);
        bytes.extend(data);
        bytes
    }

    #[test]
    fn plan_fingerprint_legacy_ignores_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.pvf");
        let bytes = script_pack_bytes();
        fs::write(&input, &bytes).unwrap();
        let mut source = Source::open(&input, EncodingChoice::Fixed(TextEncoding::JP)).unwrap();
        let original = source.plan_fingerprint().unwrap();
        assert_eq!(
            original,
            format!(
                "v1:legacytext:len={}:crc32={:08x}:encoding=JP:auto=false",
                bytes.len(),
                crc32fast::hash(&bytes)
            )
        );
        assert!(!source.uses_reference());
        source.replace_entry("file", b"edited").unwrap();
        assert_eq!(source.plan_fingerprint().unwrap(), original);
    }

    #[test]
    fn verified_new_legacy_checks_even_unedited_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.pvf");
        let output = dir.path().join("out.pvf");
        let mut bytes = script_pack_bytes();
        fs::write(&input, &bytes).unwrap();
        let mut source = Source::open(&input, EncodingChoice::Auto).unwrap();
        assert!(source.save_verified_new(&output, &["file".into()]).is_err());
        source.replace_entry("file", b"").unwrap();
        source.save_verified_new(&output, &[]).unwrap();
        let reopened = Source::open(&output, EncodingChoice::Auto).unwrap();
        assert_eq!(reopened.entry_size("file"), Some(0));

        *bytes.last_mut().unwrap() ^= 1;
        let corrupt = dir.path().join("corrupt.pvf");
        fs::write(&corrupt, &bytes).unwrap();
        let mut source = Source::open(&corrupt, EncodingChoice::Auto).unwrap();
        let copy = dir.path().join("copy.pvf");
        assert!(source.save_verified_new(&copy, &[]).is_err());
        assert!(!copy.exists());
        source.save(&copy, &AtomicU32::new(0)).unwrap();
        assert_eq!(fs::read(copy).unwrap(), bytes);
    }

    #[test]
    fn fixed_cipher_handles_shift_jis_lead_bytes_and_single_line_channel_config() {
        // Shift-JIS "ビームサーベル" has lead bytes 0x81..=0x83 (no carry when +0x74).
        let plain = [
            0x83u8, 0x72, 0x81, 0x5b, 0x83, 0x80, 0x83, 0x54, 0x81, 0x5b, 0x83, 0x78, 0x83, 0x8b,
        ];
        let expected_cipher = [
            0x7eu8, 0xf7, 0x67, 0xf5, 0x8c, 0xf7, 0x60, 0xf7, 0x67, 0xf5, 0x84, 0xf7, 0x97, 0xf7,
        ];
        let mut buf = plain;
        for pair in buf.as_chunks_mut::<2>().0 {
            *pair = u16::from_le_bytes(*pair).wrapping_add(0x0c74).to_be_bytes();
        }
        assert_eq!(buf, expected_cipher);
        for pair in buf.as_chunks_mut::<2>().0 {
            *pair = u16::from_be_bytes(*pair).wrapping_sub(0x0c74).to_le_bytes();
        }
        assert_eq!(buf, plain);

        assert!(valid_channel_script(
            b"[dungeon] `[granfloris]` 1 [/dungeon] [server] 1 [/server]"
        ));
        assert!(!valid_channel_script(
            b"// [dungeon] [server] [/server]\n[server] [/server]"
        ));
        assert!(!valid_channel_script(b"[server] [dungeon] [/server]"));
    }

    #[test]
    fn script_pack_tree_ops_create_delete_restore_and_verified_save() {
        for xor_key in [0u32, 0x45DF_35AE] {
            let dir = tempfile::tempdir().unwrap();
            let input = dir.path().join(format!("in_{xor_key:08x}.pvf"));
            let output = dir.path().join(format!("out_{xor_key:08x}.pvf"));
            let bytes = synthetic_script_pack_bytes(
                &[
                    ("stackable/stackable.lst", b"1001\t`ade-mana.stk`\r\n"),
                    ("stackable/ade-mana.stk", b"[name]\r\n`Mana`\r\n"),
                    ("misc/keep.txt", b"untouched payload"),
                ],
                xor_key,
            );
            fs::write(&input, &bytes).unwrap();

            let mut arc = LegacyArchive::open(&input, EncodingChoice::Auto).unwrap();
            assert!(arc.supports_tree_ops());
            assert_eq!(arc.file_count, 3);

            // Create new entry + remove old entry
            assert!(
                arc.try_upsert_file_by_path("stackable/1.stk", b"[name]\r\n`Mana`\r\n")
                    .unwrap()
            );
            let removed = arc.take_files(["stackable/ade-mana.stk"]);
            assert_eq!(removed.len(), 1);
            assert!(arc.find("stackable/ade-mana.stk").is_none());
            assert_eq!(arc.file_count, 3);

            // Verified save must reject missing deleted check or pass with matching deleted list
            let mut src = Source::Legacy(arc);
            src.save_verified_new(&output, &["stackable/ade-mana.stk".into()])
                .unwrap();

            let reopened = LegacyArchive::open(&output, EncodingChoice::Auto).unwrap();
            assert_eq!(reopened.verify_all(), (3, 0));
            assert!(reopened.find("stackable/ade-mana.stk").is_none());
            assert_eq!(
                reopened.read_by_path("stackable/1.stk"),
                b"[name]\r\n`Mana`\r\n"
            );
            assert_eq!(reopened.read_by_path("misc/keep.txt"), b"untouched payload");

            // Restore removed entry and delete created entry -> original state matches!
            let Source::Legacy(mut arc) = src else {
                unreachable!()
            };
            let rm_new = arc.take_files(["stackable/1.stk"]);
            assert_eq!(rm_new.len(), 1);
            arc.restore_files(&removed);
            assert_eq!(arc.file_count, 3);
            assert_eq!(
                arc.read_by_path("stackable/ade-mana.stk"),
                b"[name]\r\n`Mana`\r\n"
            );
            assert!(arc.find("stackable/1.stk").is_none());
        }
    }

    #[test]
    fn script_pack_encoding_ignores_leftover_jpn_str_and_korean_comments() {
        let dir = tempfile::tempdir().unwrap();

        let kr_equ =
            TextEncoding::KR.encode("[name]\r\n`성검 발드릭스`\r\n[explain]\r\n`빔세이버`\r\n");
        let jp_str = TextEncoding::JP
            .encode("npc_name>セリア\r\nnpc_desc>森の案内人です\r\nnpc_talk>冒険者さん\r\n");
        let kr_path = dir.path().join("kr_with_leftover_jpn.pvf");
        fs::write(
            &kr_path,
            synthetic_script_pack_bytes(
                &[
                    ("npc/npc.jpn.str", &jp_str),
                    ("equipment/sword.equ", &kr_equ),
                ],
                0,
            ),
        )
        .unwrap();
        let kr_arc = LegacyArchive::open(&kr_path, EncodingChoice::Auto).unwrap();
        assert_eq!(kr_arc.encoding, TextEncoding::KR);

        let mut cn_equ = TextEncoding::KR.encode("// 한국어 개발자 주석 설명입니다\r\n");
        cn_equ.extend(
            TextEncoding::CN.encode("[name]\r\n`古老的朱诺星剑`\r\n[explain]\r\n`圣愈光剑`\r\n"),
        );
        let cn_path = dir.path().join("cn_with_kr_comments.pvf");
        fs::write(
            &cn_path,
            synthetic_script_pack_bytes(&[("equipment/sword.equ", &cn_equ)], 0),
        )
        .unwrap();
        let cn_arc = LegacyArchive::open(&cn_path, EncodingChoice::Auto).unwrap();
        assert_eq!(cn_arc.encoding, TextEncoding::CN);
    }

    fn synthetic_fixed_pvf_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
        let body_offset = FIXED_HEADER + files.len() * FIXED_ROW;
        let body_start = body_offset + FIXED_BODY_PREFIX;
        let mut prefix = vec![0u8; body_start];
        prefix[0..8].copy_from_slice(&FIXED_MAGIC);
        prefix[8..12].copy_from_slice(&(body_offset as u32).to_le_bytes());
        prefix[12..16].copy_from_slice(&(files.len() as u32).to_le_bytes());
        prefix[FIXED_HEADER..FIXED_HEADER + 4].copy_from_slice(&(files.len() as u32).to_le_bytes());
        for (i, &(path, _)) in files.iter().enumerate() {
            let row_start = FIXED_HEADER + i * FIXED_ROW;
            let fixed_name = format!("/{path}");
            let enc = TextEncoding::KR.encode(&fixed_name);
            prefix[row_start + 16..row_start + 16 + enc.len()].copy_from_slice(&enc);
        }
        let mut offset = body_start;
        for (i, &(_, data)) in files.iter().enumerate() {
            if i + 1 < files.len() {
                let field = FIXED_HEADER + (i + 1) * FIXED_ROW + 12;
                prefix[field..field + 4].copy_from_slice(&(offset as u32).to_le_bytes());
            }
            offset += FIXED_BLOCK + data.len();
        }
        let mut out = prefix;
        let mut cur_offset = body_start;
        let mut previous = body_start;
        for &(_, data) in files {
            for field in [
                1u32,
                1,
                cur_offset as u32,
                data.len() as u32,
                data.len() as u32,
                previous as u32,
            ] {
                out.extend_from_slice(&field.to_le_bytes());
            }
            let mut block = data.to_vec();
            for pair in block.as_chunks_mut::<2>().0 {
                *pair = u16::from_le_bytes(*pair).wrapping_add(0x0c74).to_be_bytes();
            }
            out.extend_from_slice(&block);
            previous = cur_offset;
            cur_offset += FIXED_BLOCK + data.len();
        }
        out
    }

    #[test]
    fn fixed_directory_tree_ops_create_delete_restore_and_verified_save() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("fixed_in.pvf");
        let output = dir.path().join("fixed_out.pvf");
        let raw = synthetic_fixed_pvf_bytes(&[
            ("ui/pcbang/play.ui", b"[name]\r\n`Play`\r\n"),
            ("misc/old.txt", b"old text"),
        ]);
        fs::write(&input, &raw).unwrap();

        let mut arc = LegacyArchive::open(&input, EncodingChoice::Auto).unwrap();
        assert_eq!(arc.format_name(), "固定目录 PVF");
        assert!(arc.supports_tree_ops());
        assert_eq!(arc.file_count, 2);

        // Add new file, update existing file, delete old file.
        assert!(
            arc.try_upsert_file_by_path("ui/pcbang/daily.ui", b"[name]\r\n`Daily`\r\n")
                .unwrap()
        );
        arc.write_file_by_path("ui/pcbang/play.ui", b"[name]\r\n`PlayV2`\r\n")
            .unwrap();
        let removed = arc.take_files(["misc/old.txt"]);
        assert_eq!(removed.len(), 1);
        assert_eq!(arc.file_count, 2);

        let mut src = Source::Legacy(arc);
        src.save_verified_new(&output, &["misc/old.txt".into()])
            .unwrap();

        let reopened = LegacyArchive::open(&output, EncodingChoice::Auto).unwrap();
        assert_eq!(reopened.verify_all(), (2, 0));
        assert!(reopened.supports_tree_ops());
        assert!(reopened.find("misc/old.txt").is_none());
        assert_eq!(
            reopened.read_by_path("ui/pcbang/daily.ui"),
            b"[name]\r\n`Daily`\r\n"
        );
        assert_eq!(
            reopened.read_by_path("ui/pcbang/play.ui"),
            b"[name]\r\n`PlayV2`\r\n"
        );

        // Undo (take new + restore removed) restores exact original files.
        let Source::Legacy(mut arc) = src else {
            unreachable!()
        };
        assert_eq!(arc.take_files(["ui/pcbang/daily.ui"]).len(), 1);
        arc.restore_files(&removed);
        assert_eq!(arc.file_count, 2);
        assert_eq!(arc.read_by_path("misc/old.txt"), b"old text");
        assert!(arc.find("ui/pcbang/daily.ui").is_none());
    }
}

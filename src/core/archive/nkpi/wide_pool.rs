// SPDX-License-Identifier: GPL-3.0-only
//! Compact chunked UTF-16LE wide string pool (`stWs` / `sTrW`) with ASCII high-byte stripping,
//! LZ4 block compression, bounded block LRU cache, and append-only mutable edit tail.

use std::io::{self, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use rayon::prelude::*;

use crate::core::archive::lcg;

const BLOCK_BYTES: usize = 65_536; // 64 KiB = 32,768 UTF-16LE code units
const BLOCK_SHIFT: usize = 16;
const COMPRESS_THRESHOLD: usize = 256 * 1024;
const CACHE_SHARDS: usize = 16;
const SLOTS_PER_SHARD: usize = 16; // 16 * 16 = 256 blocks <= 16 MiB decoded LRU
const STREAM_COMPRESS_BATCH: usize = 64; // 4 MiB streaming batch

#[derive(Clone, PartialEq, Eq)]
enum StoredBlock {
    RawAscii(Box<[u8]>),
    RawWide(Box<[u8]>),
    AsciiLz4 { data: Box<[u8]>, ascii_len: usize },
    WideLz4 { data: Box<[u8]>, byte_len: usize },
}

impl StoredBlock {
    fn encode(chunk: &[u8], compress: bool) -> Self {
        debug_assert!(chunk.len().is_multiple_of(2));
        let is_ascii = chunk
            .as_chunks::<2>()
            .0
            .iter()
            .all(|&[lo, hi]| hi == 0 && lo <= 0x7F);
        if is_ascii {
            let mut stripped = Vec::with_capacity(chunk.len() / 2);
            for &[lo, _] in chunk.as_chunks::<2>().0 {
                stripped.push(lo);
            }
            if compress {
                let comp = lz4_flex::block::compress(&stripped);
                if comp.len() + 16 < stripped.len() {
                    return Self::AsciiLz4 {
                        data: comp.into_boxed_slice(),
                        ascii_len: stripped.len(),
                    };
                }
            }
            Self::RawAscii(stripped.into_boxed_slice())
        } else {
            if compress {
                let comp = lz4_flex::block::compress(chunk);
                if comp.len() + 16 < chunk.len() {
                    return Self::WideLz4 {
                        data: comp.into_boxed_slice(),
                        byte_len: chunk.len(),
                    };
                }
            }
            Self::RawWide(chunk.to_vec().into_boxed_slice())
        }
    }

    fn decode_lz4(&self) -> DecodedBlock {
        match self {
            Self::AsciiLz4 { data, ascii_len } => {
                let out = lz4_flex::block::decompress(data, *ascii_len)
                    .expect("internal wide pool LZ4 block corrupt");
                DecodedBlock::Ascii(out.into_boxed_slice())
            }
            Self::WideLz4 { data, byte_len } => {
                let out = lz4_flex::block::decompress(data, *byte_len)
                    .expect("internal wide pool LZ4 block corrupt");
                DecodedBlock::Wide(out.into_boxed_slice())
            }
            Self::RawAscii(raw) => DecodedBlock::Ascii(raw.clone()),
            Self::RawWide(raw) => DecodedBlock::Wide(raw.clone()),
        }
    }

    fn decode_into(&self, buf: &mut Vec<u8>) -> bool {
        buf.clear();
        match self {
            Self::RawAscii(raw) => {
                buf.extend_from_slice(raw);
                true
            }
            Self::RawWide(raw) => {
                buf.extend_from_slice(raw);
                false
            }
            Self::AsciiLz4 { data, ascii_len } => {
                buf.resize(*ascii_len, 0);
                let n = lz4_flex::block::decompress_into(data, buf)
                    .expect("internal wide pool LZ4 block corrupt");
                buf.truncate(n);
                true
            }
            Self::WideLz4 { data, byte_len } => {
                buf.resize(*byte_len, 0);
                let n = lz4_flex::block::decompress_into(data, buf)
                    .expect("internal wide pool LZ4 block corrupt");
                buf.truncate(n);
                false
            }
        }
    }

    fn byte_len(&self) -> usize {
        match self {
            Self::RawAscii(raw) => raw.len() * 2,
            Self::RawWide(raw) => raw.len(),
            Self::AsciiLz4 { ascii_len, .. } => *ascii_len * 2,
            Self::WideLz4 { byte_len, .. } => *byte_len,
        }
    }

    #[cfg(test)]
    fn compressed_bytes(&self) -> usize {
        match self {
            Self::RawAscii(b)
            | Self::RawWide(b)
            | Self::AsciiLz4 { data: b, .. }
            | Self::WideLz4 { data: b, .. } => b.len(),
        }
    }
}

pub(crate) enum DecodedBlock {
    /// 1 byte per UTF-16LE code unit (every unit had `hi == 0 && lo <= 0x7F`).
    Ascii(Box<[u8]>),
    /// Raw UTF-16LE bytes (2 bytes per code unit).
    Wide(Box<[u8]>),
}

enum DecodedBlockRef<'a> {
    Ascii(&'a [u8]),
    Wide(&'a [u8]),
}

struct CachedBlock {
    block_idx: usize,
    block: Arc<DecodedBlock>,
    last_tick: AtomicU64,
}

struct BlockShard {
    clock: AtomicU64,
    entries: RwLock<Vec<CachedBlock>>,
}

impl Default for BlockShard {
    fn default() -> Self {
        Self {
            clock: AtomicU64::new(1),
            entries: RwLock::new(Vec::new()),
        }
    }
}

impl BlockShard {
    #[inline]
    fn next_tick(&self) -> u64 {
        self.clock.fetch_add(1, Ordering::Relaxed)
    }

    fn get(&self, block_idx: usize) -> Option<Arc<DecodedBlock>> {
        let guard = self.entries.read().unwrap_or_else(|e| e.into_inner());
        for entry in guard.iter() {
            if entry.block_idx == block_idx {
                entry.last_tick.store(self.next_tick(), Ordering::Relaxed);
                return Some(Arc::clone(&entry.block));
            }
        }
        None
    }

    fn insert_or_get(&self, block_idx: usize, decoded: Arc<DecodedBlock>) -> Arc<DecodedBlock> {
        let tick = self.next_tick();
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        for entry in guard.iter() {
            if entry.block_idx == block_idx {
                entry.last_tick.store(tick, Ordering::Relaxed);
                return Arc::clone(&entry.block);
            }
        }
        if guard.len() >= SLOTS_PER_SHARD
            && let Some((victim_pos, _)) = guard
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_tick.load(Ordering::Relaxed))
        {
            guard[victim_pos] = CachedBlock {
                block_idx,
                block: Arc::clone(&decoded),
                last_tick: AtomicU64::new(tick),
            };
            return decoded;
        }
        guard.push(CachedBlock {
            block_idx,
            block: Arc::clone(&decoded),
            last_tick: AtomicU64::new(tick),
        });
        decoded
    }

    fn clear(&self) {
        let mut guard = self.entries.write().unwrap_or_else(|e| e.into_inner());
        guard.clear();
        guard.shrink_to_fit();
    }
}

pub(crate) enum WideEntry<'a> {
    Ascii(&'a [u8]),
    Wide(&'a [[u8; 2]]),
}

pub(crate) struct WideStringPool {
    blocks: Box<[StoredBlock]>,
    /// Even-aligned byte length represented by `blocks`.
    even_base_len: usize,
    /// Exact original byte length (`even_base_len` or `even_base_len + 1`).
    base_len: usize,
    trailing_odd: Option<u8>,
    /// Mutable UTF-16LE bytes appended after `base_len` (during edits).
    tail: Vec<u8>,
    cache: Box<[BlockShard; CACHE_SHARDS]>,
}

fn new_cache_shards() -> Box<[BlockShard; CACHE_SHARDS]> {
    Box::new(std::array::from_fn(|_| BlockShard::default()))
}

impl Default for WideStringPool {
    fn default() -> Self {
        Self::empty()
    }
}

impl WideStringPool {
    pub(crate) fn empty() -> Self {
        Self {
            blocks: Box::default(),
            even_base_len: 0,
            base_len: 0,
            trailing_odd: None,
            tail: Vec::new(),
            cache: new_cache_shards(),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_raw_bytes(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self::empty();
        }
        let base_len = bytes.len();
        let even_base_len = base_len & !1;
        let trailing_odd = (base_len & 1 == 1).then(|| bytes[base_len - 1]);
        let compress = even_base_len > COMPRESS_THRESHOLD;
        let even = &bytes[..even_base_len];
        let blocks: Vec<StoredBlock> = if even.len() >= BLOCK_BYTES * 8 {
            even.par_chunks(BLOCK_BYTES)
                .map(|chunk| StoredBlock::encode(chunk, compress))
                .collect()
        } else {
            even.chunks(BLOCK_BYTES)
                .map(|chunk| StoredBlock::encode(chunk, compress))
                .collect()
        };
        Self {
            blocks: blocks.into_boxed_slice(),
            even_base_len,
            base_len,
            trailing_odd,
            tail: Vec::new(),
            cache: new_cache_shards(),
        }
    }

    /// Streams a zlib-framed UTF-16LE pool directly into compressed 64 KiB blocks without
    /// ever materializing the full uncompressed byte buffer in memory.
    pub(crate) fn from_zlib_stream(
        compressed: &[u8],
        expected_uncomp_hint: usize,
    ) -> Result<Self, String> {
        let compress = expected_uncomp_hint == 0 || expected_uncomp_hint > COMPRESS_THRESHOLD;
        let mut blocks: Vec<StoredBlock> =
            Vec::with_capacity(expected_uncomp_hint.div_ceil(BLOCK_BYTES).min(16_384));
        let mut pending: Vec<Vec<u8>> = Vec::with_capacity(STREAM_COMPRESS_BATCH);
        let mut acc: Vec<u8> = Vec::new();
        let mut total_bytes = 0usize;

        let flush_batch = |pending: &mut Vec<Vec<u8>>, blocks: &mut Vec<StoredBlock>| {
            if pending.is_empty() {
                return;
            }
            if pending.len() >= 4 {
                let encoded: Vec<StoredBlock> = pending
                    .par_iter()
                    .map(|chunk| StoredBlock::encode(chunk, compress))
                    .collect();
                blocks.extend(encoded);
            } else {
                for chunk in pending.iter() {
                    blocks.push(StoredBlock::encode(chunk, compress));
                }
            }
            pending.clear();
        };

        lcg::zlib_decompress_stream_chunks(compressed, BLOCK_BYTES, |chunk| {
            total_bytes = total_bytes.saturating_add(chunk.len());
            // Guarantee every non-final block has exact size `BLOCK_BYTES` so `blk_idx << BLOCK_SHIFT`
            // is invariant even if a stream yields shorter intermediate chunks.
            if acc.is_empty() && chunk.len() == BLOCK_BYTES {
                pending.push(chunk.to_vec());
            } else {
                let mut rest = chunk;
                while !rest.is_empty() {
                    let need = BLOCK_BYTES - acc.len();
                    let take = need.min(rest.len());
                    acc.extend_from_slice(&rest[..take]);
                    rest = &rest[take..];
                    if acc.len() == BLOCK_BYTES {
                        pending.push(std::mem::replace(&mut acc, Vec::with_capacity(BLOCK_BYTES)));
                        if pending.len() >= STREAM_COMPRESS_BATCH {
                            flush_batch(&mut pending, &mut blocks);
                        }
                    }
                }
            }
            if pending.len() >= STREAM_COMPRESS_BATCH {
                flush_batch(&mut pending, &mut blocks);
            }
            Ok(())
        })?;
        let trailing_odd = if acc.len() & 1 == 1 { acc.pop() } else { None };
        if !acc.is_empty() {
            pending.push(acc);
        }
        flush_batch(&mut pending, &mut blocks);

        let even_base_len = total_bytes & !1;
        Ok(Self {
            blocks: blocks.into_boxed_slice(),
            even_base_len,
            base_len: total_bytes,
            trailing_odd,
            tail: Vec::new(),
            cache: new_cache_shards(),
        })
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.base_len.saturating_add(self.tail.len())
    }

    #[inline]
    pub(crate) fn base_len(&self) -> usize {
        self.base_len
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn trim_cache(&self) {
        for shard in self.cache.iter() {
            shard.clear();
        }
    }

    fn get_cached_lz4_block(&self, block_idx: usize) -> Arc<DecodedBlock> {
        let shard = &self.cache[block_idx & (CACHE_SHARDS - 1)];
        if let Some(hit) = shard.get(block_idx) {
            return hit;
        }
        let decoded = Arc::new(self.blocks[block_idx].decode_lz4());
        shard.insert_or_get(block_idx, decoded)
    }

    #[inline]
    fn with_block<R>(&self, block_idx: usize, f: impl FnOnce(DecodedBlockRef<'_>) -> R) -> R {
        match &self.blocks[block_idx] {
            StoredBlock::RawAscii(raw) => f(DecodedBlockRef::Ascii(raw)),
            StoredBlock::RawWide(raw) => f(DecodedBlockRef::Wide(raw)),
            StoredBlock::AsciiLz4 { .. } | StoredBlock::WideLz4 { .. } => {
                let blk = self.get_cached_lz4_block(block_idx);
                match &*blk {
                    DecodedBlock::Ascii(bytes) => f(DecodedBlockRef::Ascii(bytes)),
                    DecodedBlock::Wide(bytes) => f(DecodedBlockRef::Wide(bytes)),
                }
            }
        }
    }

    /// Reads a NUL-terminated UTF-16LE C-string starting at even `byte_offset`,
    /// matching [`crate::core::archive::nkpi::decompiler::read_utf16le_cstr`] identically.
    pub(crate) fn read_cstr(&self, byte_offset: usize, require_nul: bool) -> String {
        let total = self.len();
        if total == 0 || byte_offset.saturating_add(2) > total {
            return String::new();
        }
        // Fast path: appended mutable tail.
        if byte_offset >= self.base_len {
            let rel = byte_offset - self.base_len;
            return super::decompiler::read_utf16le_cstr(&self.tail, rel, require_nul);
        }

        // Fast path: aligned inside a single base block (99.9%+ of lookups).
        if byte_offset.is_multiple_of(2) && byte_offset < self.even_base_len {
            let block_idx = byte_offset >> BLOCK_SHIFT;
            let rel = byte_offset & (BLOCK_BYTES - 1);

            let partial: Result<String, Vec<u16>> = self.with_block(block_idx, |blk| match blk {
                DecodedBlockRef::Ascii(bytes) => {
                    let start = rel >> 1;
                    if let Some(nul) = memchr::memchr(0, &bytes[start..]) {
                        // SAFETY: `DecodedBlockRef::Ascii` only stores bytes <= 0x7F.
                        return Ok(unsafe {
                            std::str::from_utf8_unchecked(&bytes[start..start + nul])
                        }
                        .to_owned());
                    }
                    Err(bytes[start..].iter().map(|&b| u16::from(b)).collect())
                }
                DecodedBlockRef::Wide(bytes) => {
                    let tail_slice = &bytes[rel..];
                    if let Some(pos) = tail_slice
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .position(|&u| u == [0, 0])
                    {
                        return Ok(decode_utf16_units(&tail_slice[..pos * 2]));
                    }
                    Err(tail_slice
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&c| u16::from_le_bytes(c))
                        .collect())
                }
            });
            return match partial {
                Ok(s) => s,
                Err(mut units) => {
                    self.finish_cross_block_cstr(&mut units, block_idx + 1, 0, require_nul)
                }
            };
        }

        // Fallback for odd byte offsets (rare/unusual): grow until a 2-byte aligned NUL or EOF.
        let mut raw = Vec::new();
        let mut window = 4096usize;
        loop {
            let end = total.min(byte_offset.saturating_add(window));
            self.read_utf16_range(byte_offset, end, &mut raw);
            let has_nul = raw.as_chunks::<2>().0.contains(&[0, 0]);
            if has_nul || end >= total {
                return super::decompiler::read_utf16le_cstr(&raw, 0, require_nul);
            }
            window = window.saturating_mul(2);
        }
    }

    fn finish_cross_block_cstr(
        &self,
        units: &mut Vec<u16>,
        mut block_idx: usize,
        mut rel: usize,
        require_nul: bool,
    ) -> String {
        let mut found = false;
        while block_idx < self.blocks.len() {
            let done = self.with_block(block_idx, |blk| match blk {
                DecodedBlockRef::Ascii(bytes) => {
                    let slice = &bytes[rel >> 1..];
                    if let Some(nul) = memchr::memchr(0, slice) {
                        units.extend(slice[..nul].iter().map(|&b| u16::from(b)));
                        true
                    } else {
                        units.extend(slice.iter().map(|&b| u16::from(b)));
                        false
                    }
                }
                DecodedBlockRef::Wide(bytes) => {
                    let slice = &bytes[rel..];
                    let chunks = slice.as_chunks::<2>().0;
                    if let Some(pos) = chunks.iter().position(|&u| u == [0, 0]) {
                        units.extend(chunks[..pos].iter().map(|&c| u16::from_le_bytes(c)));
                        true
                    } else {
                        units.extend(chunks.iter().map(|&c| u16::from_le_bytes(c)));
                        false
                    }
                }
            });
            if done {
                found = true;
                break;
            }
            block_idx += 1;
            rel = 0;
        }
        if !found && !self.tail.is_empty() {
            let mut rem = Vec::new();
            if let Some(odd) = self.trailing_odd {
                rem.push(odd);
            }
            rem.extend_from_slice(&self.tail);
            let chunks = rem.as_chunks::<2>().0;
            if let Some(pos) = chunks.iter().position(|&u| u == [0, 0]) {
                units.extend(chunks[..pos].iter().map(|&c| u16::from_le_bytes(c)));
                found = true;
            } else {
                units.extend(chunks.iter().map(|&c| u16::from_le_bytes(c)));
            }
        }
        if require_nul && !found {
            return String::new();
        }
        char::decode_utf16(units.iter().copied())
            .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
            .collect()
    }

    /// Reconstructs exact raw UTF-16LE bytes for `[start_byte..end_byte]` into `out`.
    pub(crate) fn read_utf16_range(&self, start_byte: usize, end_byte: usize, out: &mut Vec<u8>) {
        out.clear();
        let total = self.len();
        let start = start_byte.min(total);
        let end = end_byte.min(total);
        if start >= end {
            return;
        }
        out.reserve(end - start);

        let mut pos = start;
        let base_end = end.min(self.even_base_len);
        while pos < base_end {
            let blk_idx = pos >> BLOCK_SHIFT;
            let rel = pos & (BLOCK_BYTES - 1);
            let blk_len = self.blocks[blk_idx].byte_len();
            let take = (base_end - pos).min(blk_len.saturating_sub(rel));
            if take == 0 {
                break;
            }
            self.with_block(blk_idx, |blk| match blk {
                DecodedBlockRef::Ascii(bytes) => {
                    let mut p = rel;
                    let stop = rel + take;
                    if p & 1 == 1 {
                        out.push(0);
                        p += 1;
                    }
                    let u_start = p >> 1;
                    let u_end = stop >> 1;
                    for &b in &bytes[u_start..u_end] {
                        out.push(b);
                        out.push(0);
                    }
                    if stop & 1 == 1 {
                        out.push(bytes[u_end]);
                    }
                }
                DecodedBlockRef::Wide(bytes) => {
                    out.extend_from_slice(&bytes[rel..rel + take]);
                }
            });
            pos += take;
        }
        if pos < end
            && pos == self.even_base_len
            && let Some(odd) = self.trailing_odd
        {
            out.push(odd);
            pos += 1;
        }
        if pos < end && pos >= self.base_len {
            let t_start = pos - self.base_len;
            let t_end = (end - self.base_len).min(self.tail.len());
            out.extend_from_slice(&self.tail[t_start..t_end]);
        }
    }

    /// Checks exact UTF-16LE bytes, including any partial block or odd trailing byte.
    pub(in crate::core::archive) fn matches_prefix(&self, other: &Self, len: usize) -> bool {
        if self.len() < len || other.len() < len {
            return false;
        }
        let mut left = Vec::new();
        let mut right = Vec::new();
        for start in (0..len).step_by(BLOCK_BYTES) {
            let end = start.saturating_add(BLOCK_BYTES).min(len);
            let block = start >> BLOCK_SHIFT;
            // An identical encoded block proves byte equality. Decode only if the
            // storage differs or this range includes an odd byte or appended tail.
            if self
                .blocks
                .get(block)
                .zip(other.blocks.get(block))
                .is_some_and(|(a, b)| a.byte_len() >= end - start && a == b)
            {
                continue;
            }
            self.read_utf16_range(start, end, &mut left);
            other.read_utf16_range(start, end, &mut right);
            if left != right {
                return false;
            }
        }
        true
    }

    pub(crate) fn append_string(&mut self, text: &str) -> Result<i32, String> {
        if text.contains('\0') {
            return Err("宽字符字符串池不支持包含空字符 (NUL) 的字符串".into());
        }
        let len = self.len();
        let odd_byte = (!len.is_multiple_of(2))
            .then(|| self.tail.last().copied().or(self.trailing_odd).unwrap_or(0));
        let even_end = len & !1;
        let terminated = if even_end == 0 {
            true
        } else if even_end >= self.base_len + 2 {
            self.tail[even_end - self.base_len - 2..even_end - self.base_len] == [0, 0]
        } else {
            let mut unit = Vec::new();
            self.read_utf16_range(even_end - 2, even_end, &mut unit);
            unit == [0, 0]
        };
        let padding: &[u8] = match (odd_byte, terminated) {
            (None, true) => &[],
            (None, false) => &[0, 0],
            (Some(0), _) => &[0],
            (Some(_), true) => &[0, 0, 0],
            // Completing this code unit would extend an existing unterminated string.
            (Some(_), false) => return Err("宽字符字符串池末尾有不完整字符，无法无损追加".into()),
        };
        let start = len.saturating_add(padding.len());
        let id = i32::try_from(start.saturating_add(1))
            .map_err(|_| "宽字符字符串池已超出 2 GiB 索引上限".to_owned())?;
        self.tail.extend_from_slice(padding);
        for unit in text.encode_utf16() {
            self.tail.extend_from_slice(&unit.to_le_bytes());
        }
        self.tail.extend_from_slice(&[0, 0]);
        Ok(id)
    }

    pub(crate) fn append_raw_bytes(&mut self, bytes: &[u8]) {
        self.tail.extend_from_slice(bytes);
    }

    pub(crate) fn truncate(&mut self, new_len: usize) {
        if new_len < self.len() {
            let tail_len = new_len.saturating_sub(self.base_len);
            self.tail.truncate(tail_len);
        }
    }

    pub(crate) fn tail_matches(&self, offset: usize, expected: &[u8]) -> bool {
        if offset < self.base_len {
            return false;
        }
        let rel = offset - self.base_len;
        let Some(end) = rel.checked_add(expected.len()) else {
            return false;
        };
        self.tail.get(rel..end) == Some(expected)
    }

    pub(crate) fn range_matches(&self, offset: usize, expected: &[u8]) -> bool {
        if offset >= self.base_len {
            return self.tail_matches(offset, expected);
        }
        let Some(end) = offset.checked_add(expected.len()) else {
            return false;
        };
        if end > self.len() {
            return false;
        }
        let mut buf = Vec::with_capacity(expected.len());
        self.read_utf16_range(offset, end, &mut buf);
        buf == expected
    }

    pub(crate) fn slice_tail_to_vec(&self, start: usize) -> Vec<u8> {
        if start >= self.len() {
            return Vec::new();
        }
        if start >= self.base_len {
            return self.tail[start - self.base_len..].to_vec();
        }
        let mut out = Vec::with_capacity(self.len() - start);
        self.read_utf16_range(start, self.len(), &mut out);
        out
    }

    pub(crate) fn tail_crc32(&self, max_bytes: usize) -> u32 {
        let len = self.len();
        let start = len.saturating_sub(max_bytes);
        if start >= self.base_len {
            return crc32fast::hash(&self.tail[start - self.base_len..]);
        }
        let mut buf = Vec::with_capacity(len - start);
        self.read_utf16_range(start, len, &mut buf);
        crc32fast::hash(&buf)
    }

    /// Streams exact lossless UTF-16LE bytes (base pool + appended tail) to `writer`.
    pub(crate) fn write_all_to<W: Write>(&self, writer: &mut W) -> io::Result<()> {
        let mut scratch = Vec::with_capacity(BLOCK_BYTES);
        let mut wide_buf = Vec::with_capacity(BLOCK_BYTES);
        for blk in &self.blocks {
            let is_ascii = blk.decode_into(&mut scratch);
            if is_ascii {
                wide_buf.clear();
                for &b in &scratch {
                    wide_buf.push(b);
                    wide_buf.push(0);
                }
                writer.write_all(&wide_buf)?;
            } else {
                writer.write_all(&scratch)?;
            }
        }
        if let Some(odd) = self.trailing_odd {
            writer.write_all(&[odd])?;
        }
        if !self.tail.is_empty() {
            writer.write_all(&self.tail)?;
        }
        Ok(())
    }

    /// Iterates every NUL-terminated entry in the base pool (and optionally appended tail)
    /// without retaining decoded blocks in the LRU cache. Returning `false` stops early.
    pub(crate) fn for_each_entry(
        &self,
        include_tail: bool,
        mut visit: impl FnMut(i32, WideEntry<'_>) -> bool,
    ) {
        let mut scratch = Vec::with_capacity(BLOCK_BYTES);
        let mut carry_ascii: Vec<u8> = Vec::new();
        let mut carry_wide: Vec<[u8; 2]> = Vec::new();
        let mut carry_id: Option<i32> = None;

        for (blk_idx, blk) in self.blocks.iter().enumerate() {
            let blk_base_byte = blk_idx << BLOCK_SHIFT;
            let is_ascii = blk.decode_into(&mut scratch);
            if is_ascii {
                let mut pos = 0usize;
                if let Some(cid) = carry_id {
                    let nul = memchr::memchr(0, &scratch);
                    let take = nul.unwrap_or(scratch.len());
                    if !carry_wide.is_empty() {
                        carry_wide.extend(scratch[..take].iter().map(|&b| [b, 0]));
                        if nul.is_some() {
                            carry_id = None;
                            let keep = visit(cid, WideEntry::Wide(&carry_wide));
                            carry_wide.clear();
                            if !keep {
                                return;
                            }
                            pos = take + 1;
                        } else {
                            continue;
                        }
                    } else {
                        carry_ascii.extend_from_slice(&scratch[..take]);
                        if nul.is_some() {
                            carry_id = None;
                            let keep = visit(cid, WideEntry::Ascii(&carry_ascii));
                            carry_ascii.clear();
                            if !keep {
                                return;
                            }
                            pos = take + 1;
                        } else {
                            continue;
                        }
                    }
                }
                while pos < scratch.len() {
                    let Ok(id) = i32::try_from(blk_base_byte + pos * 2 + 1) else {
                        return;
                    };
                    if let Some(rel) = memchr::memchr(0, &scratch[pos..]) {
                        let keep = visit(id, WideEntry::Ascii(&scratch[pos..pos + rel]));
                        if !keep {
                            return;
                        }
                        pos += rel + 1;
                    } else {
                        carry_id = Some(id);
                        carry_ascii.clear();
                        carry_ascii.extend_from_slice(&scratch[pos..]);
                        break;
                    }
                }
            } else {
                let units = scratch.as_chunks::<2>().0;
                let mut pos = 0usize;
                if let Some(cid) = carry_id {
                    if !carry_ascii.is_empty() {
                        carry_wide.clear();
                        carry_wide.extend(carry_ascii.drain(..).map(|b| [b, 0]));
                    }
                    let nul = units.iter().position(|&u| u == [0, 0]);
                    let take = nul.unwrap_or(units.len());
                    carry_wide.extend_from_slice(&units[..take]);
                    if nul.is_some() {
                        carry_id = None;
                        let keep = visit(cid, WideEntry::Wide(&carry_wide));
                        carry_wide.clear();
                        if !keep {
                            return;
                        }
                        pos = take + 1;
                    } else {
                        continue;
                    }
                }
                while pos < units.len() {
                    let Ok(id) = i32::try_from(blk_base_byte + pos * 2 + 1) else {
                        return;
                    };
                    if let Some(rel) = units[pos..].iter().position(|&u| u == [0, 0]) {
                        let keep = visit(id, WideEntry::Wide(&units[pos..pos + rel]));
                        if !keep {
                            return;
                        }
                        pos += rel + 1;
                    } else {
                        carry_id = Some(id);
                        carry_wide.clear();
                        carry_wide.extend_from_slice(&units[pos..]);
                        break;
                    }
                }
            }
        }

        // Flush any final unterminated base string or join with appended tail.
        if include_tail && !self.tail.is_empty() {
            let mut rem = Vec::new();
            if let Some(odd) = self.trailing_odd {
                rem.push(odd);
            }
            rem.extend_from_slice(&self.tail);
            let units = rem.as_chunks::<2>().0;
            let mut pos = 0usize;
            if let Some(cid) = carry_id.take() {
                if !carry_ascii.is_empty() {
                    carry_wide.clear();
                    carry_wide.extend(carry_ascii.drain(..).map(|b| [b, 0]));
                }
                let nul = units.iter().position(|&u| u == [0, 0]);
                let take = nul.unwrap_or(units.len());
                carry_wide.extend_from_slice(&units[..take]);
                let keep = visit(cid, WideEntry::Wide(&carry_wide));
                carry_wide.clear();
                if !keep {
                    return;
                }
                pos = nul.map_or(units.len(), |n| n + 1);
            }
            while pos < units.len() {
                let Ok(id) = i32::try_from(self.even_base_len + pos * 2 + 1) else {
                    return;
                };
                if let Some(rel) = units[pos..].iter().position(|&u| u == [0, 0]) {
                    if !visit(id, WideEntry::Wide(&units[pos..pos + rel])) {
                        return;
                    }
                    pos += rel + 1;
                } else {
                    let _ = visit(id, WideEntry::Wide(&units[pos..]));
                    break;
                }
            }
        } else if let Some(cid) = carry_id.take() {
            if !carry_wide.is_empty() {
                let _ = visit(cid, WideEntry::Wide(&carry_wide));
            } else {
                let _ = visit(cid, WideEntry::Ascii(&carry_ascii));
            }
        }
    }

    /// Finds all matching pool IDs for pure-ASCII queries, with optional parallel scanning
    /// (e.g. `"[name]"`, `"[equipment type]"`), zero `repaired_wide` overhead.
    pub(crate) fn lookup_all_ascii_ids(
        &self,
        queries: &[(&str, bool)],
        parallel: bool,
    ) -> Vec<Vec<i32>> {
        let mut out: Vec<Vec<i32>> = vec![Vec::new(); queries.len()];
        if queries.is_empty() || self.is_empty() {
            return out;
        }
        debug_assert!(queries.iter().all(|(q, _)| q.is_ascii()));
        let wants_empty = queries.iter().any(|(q, _)| q.is_empty());
        let max_q_len = queries.iter().map(|(q, _)| q.len()).max().unwrap_or(0);
        let min_q_len = queries.iter().map(|(q, _)| q.len()).min().unwrap_or(0);

        let match_ascii = |id: i32, bytes: &[u8], dst: &mut [Vec<i32>]| {
            if bytes.len() < min_q_len || bytes.len() > max_q_len {
                return;
            }
            if bytes.is_empty() && !wants_empty {
                return;
            }
            for (slot, &(needle, ignore_case)) in dst.iter_mut().zip(queries) {
                if bytes.len() != needle.len() {
                    continue;
                }
                let matched = if ignore_case {
                    bytes.eq_ignore_ascii_case(needle.as_bytes())
                } else {
                    bytes == needle.as_bytes()
                };
                if matched {
                    slot.push(id);
                }
            }
        };

        let match_wide = |id: i32, units: &[[u8; 2]], dst: &mut [Vec<i32>]| {
            if units.len() < min_q_len || units.len() > max_q_len {
                return;
            }
            if units.is_empty() && !wants_empty {
                return;
            }
            for (slot, &(needle, ignore_case)) in dst.iter_mut().zip(queries) {
                if units.len() != needle.len() {
                    continue;
                }
                let matched = if ignore_case {
                    units
                        .iter()
                        .zip(needle.as_bytes())
                        .all(|(&[lo, hi], &nb)| hi == 0 && lo.eq_ignore_ascii_case(&nb))
                } else {
                    units
                        .iter()
                        .zip(needle.as_bytes())
                        .all(|(&[lo, hi], &nb)| hi == 0 && lo == nb)
                };
                if matched {
                    slot.push(id);
                }
            }
        };

        if !parallel || self.blocks.len() < 16 {
            self.for_each_entry(true, |id, entry| {
                match entry {
                    WideEntry::Ascii(b) => match_ascii(id, b, &mut out),
                    WideEntry::Wide(u) => match_wide(id, u, &mut out),
                }
                true
            });
            return out;
        }

        // Parallel chunked scan: each chunk of 64 blocks scans all strings whose *start* falls
        // within its block range, stepping across into the next block only for a boundary string.
        const CHUNK_BLOCKS: usize = 64;
        let num_blocks = self.blocks.len();
        let num_chunks = num_blocks.div_ceil(CHUNK_BLOCKS);

        let partials: Vec<Vec<Vec<i32>>> = (0..num_chunks)
            .into_par_iter()
            .map(|c| {
                let mut local: Vec<Vec<i32>> = vec![Vec::new(); queries.len()];
                let b_start = c * CHUNK_BLOCKS;
                let b_end = (b_start + CHUNK_BLOCKS).min(num_blocks);
                let mut scratch = Vec::with_capacity(BLOCK_BYTES);

                // Determine whether `b_start` begins mid-string (previous block did not end with NUL).
                let mut skip_first_partial = if b_start > 0 {
                    let prev_is_ascii = self.blocks[b_start - 1].decode_into(&mut scratch);
                    if prev_is_ascii {
                        scratch.last() != Some(&0)
                    } else {
                        !(scratch.len() >= 2
                            && scratch[scratch.len() - 2] == 0
                            && scratch[scratch.len() - 1] == 0)
                    }
                } else {
                    false
                };

                let mut carry_ascii: Vec<u8> = Vec::new();
                let mut carry_wide: Vec<[u8; 2]> = Vec::new();
                let mut carry_id: Option<i32> = None;

                for blk_idx in b_start..b_end {
                    let blk_base_byte = blk_idx << BLOCK_SHIFT;
                    let is_ascii = self.blocks[blk_idx].decode_into(&mut scratch);
                    if is_ascii {
                        let mut pos = 0usize;
                        if skip_first_partial {
                            if let Some(nul) = memchr::memchr(0, &scratch) {
                                pos = nul + 1;
                                skip_first_partial = false;
                            } else {
                                continue;
                            }
                        } else if let Some(cid) = carry_id {
                            let nul = memchr::memchr(0, &scratch);
                            let take = nul.unwrap_or(scratch.len());
                            if !carry_wide.is_empty() {
                                carry_wide.extend(scratch[..take].iter().map(|&b| [b, 0]));
                                if nul.is_some() {
                                    carry_id = None;
                                    match_wide(cid, &carry_wide, &mut local);
                                    carry_wide.clear();
                                    pos = take + 1;
                                } else {
                                    continue;
                                }
                            } else {
                                carry_ascii.extend_from_slice(&scratch[..take]);
                                if nul.is_some() {
                                    carry_id = None;
                                    match_ascii(cid, &carry_ascii, &mut local);
                                    carry_ascii.clear();
                                    pos = take + 1;
                                } else {
                                    continue;
                                }
                            }
                        }
                        while pos < scratch.len() {
                            let Ok(id) = i32::try_from(blk_base_byte + pos * 2 + 1) else {
                                return local;
                            };
                            if let Some(rel) = memchr::memchr(0, &scratch[pos..]) {
                                match_ascii(id, &scratch[pos..pos + rel], &mut local);
                                pos += rel + 1;
                            } else {
                                carry_id = Some(id);
                                carry_ascii.clear();
                                carry_ascii.extend_from_slice(&scratch[pos..]);
                                break;
                            }
                        }
                    } else {
                        let units = scratch.as_chunks::<2>().0;
                        let mut pos = 0usize;
                        if skip_first_partial {
                            if let Some(nul) = units.iter().position(|&u| u == [0, 0]) {
                                pos = nul + 1;
                                skip_first_partial = false;
                            } else {
                                continue;
                            }
                        } else if let Some(cid) = carry_id {
                            if !carry_ascii.is_empty() {
                                carry_wide.clear();
                                carry_wide.extend(carry_ascii.drain(..).map(|b| [b, 0]));
                            }
                            let nul = units.iter().position(|&u| u == [0, 0]);
                            let take = nul.unwrap_or(units.len());
                            carry_wide.extend_from_slice(&units[..take]);
                            if nul.is_some() {
                                carry_id = None;
                                match_wide(cid, &carry_wide, &mut local);
                                carry_wide.clear();
                                pos = take + 1;
                            } else {
                                continue;
                            }
                        }
                        while pos < units.len() {
                            let Ok(id) = i32::try_from(blk_base_byte + pos * 2 + 1) else {
                                return local;
                            };
                            if let Some(rel) = units[pos..].iter().position(|&u| u == [0, 0]) {
                                match_wide(id, &units[pos..pos + rel], &mut local);
                                pos += rel + 1;
                            } else {
                                carry_id = Some(id);
                                carry_wide.clear();
                                carry_wide.extend_from_slice(&units[pos..]);
                                break;
                            }
                        }
                    }
                }

                // Finish a string that started inside this chunk and crossed past `b_end`.
                if let Some(cid) = carry_id.take() {
                    let mut next_blk = b_end;
                    let mut finished = false;
                    while next_blk < num_blocks {
                        let is_ascii = self.blocks[next_blk].decode_into(&mut scratch);
                        if is_ascii && carry_wide.is_empty() {
                            let nul = memchr::memchr(0, &scratch);
                            let take = nul.unwrap_or(scratch.len());
                            carry_ascii.extend_from_slice(&scratch[..take]);
                            if nul.is_some() {
                                match_ascii(cid, &carry_ascii, &mut local);
                                finished = true;
                                break;
                            }
                        } else {
                            if !carry_ascii.is_empty() {
                                carry_wide.extend(carry_ascii.drain(..).map(|b| [b, 0]));
                            }
                            if is_ascii {
                                let nul = memchr::memchr(0, &scratch);
                                let take = nul.unwrap_or(scratch.len());
                                carry_wide.extend(scratch[..take].iter().map(|&b| [b, 0]));
                                if nul.is_some() {
                                    match_wide(cid, &carry_wide, &mut local);
                                    finished = true;
                                    break;
                                }
                            } else {
                                let units = scratch.as_chunks::<2>().0;
                                let nul = units.iter().position(|&u| u == [0, 0]);
                                let take = nul.unwrap_or(units.len());
                                carry_wide.extend_from_slice(&units[..take]);
                                if nul.is_some() {
                                    match_wide(cid, &carry_wide, &mut local);
                                    finished = true;
                                    break;
                                }
                            }
                        }
                        next_blk += 1;
                    }
                    if !finished {
                        if !self.tail.is_empty() {
                            let mut rem = Vec::with_capacity(self.tail.len() + 1);
                            if let Some(odd) = self.trailing_odd {
                                rem.push(odd);
                            }
                            rem.extend_from_slice(&self.tail);
                            let units = rem.as_chunks::<2>().0;
                            if !carry_ascii.is_empty() {
                                carry_wide.extend(carry_ascii.drain(..).map(|b| [b, 0]));
                            }
                            let nul = units.iter().position(|&u| u == [0, 0]);
                            let take = nul.unwrap_or(units.len());
                            carry_wide.extend_from_slice(&units[..take]);
                            match_wide(cid, &carry_wide, &mut local);
                        } else if !carry_wide.is_empty() {
                            match_wide(cid, &carry_wide, &mut local);
                        } else {
                            match_ascii(cid, &carry_ascii, &mut local);
                        }
                    }
                }
                local
            })
            .collect();

        for part in partials {
            for (dst, src) in out.iter_mut().zip(part) {
                dst.extend(src);
            }
        }

        // Also scan any appended mutable tail, skipping any leading prefix that completed
        // an unterminated final base-block string above.
        if !self.tail.is_empty() {
            let mut rem = Vec::with_capacity(self.tail.len() + 1);
            if let Some(odd) = self.trailing_odd {
                rem.push(odd);
            }
            rem.extend_from_slice(&self.tail);
            let units = rem.as_chunks::<2>().0;
            let mut pos = 0usize;
            if let Some(last_blk) = self.blocks.last() {
                let mut scratch = Vec::with_capacity(BLOCK_BYTES);
                let last_is_ascii = last_blk.decode_into(&mut scratch);
                let base_unterminated = if last_is_ascii {
                    scratch.last() != Some(&0)
                } else {
                    !(scratch.len() >= 2
                        && scratch[scratch.len() - 2] == 0
                        && scratch[scratch.len() - 1] == 0)
                };
                if base_unterminated {
                    if let Some(nul) = units.iter().position(|&u| u == [0, 0]) {
                        pos = nul + 1;
                    } else {
                        pos = units.len();
                    }
                }
            }
            while pos < units.len() {
                let Ok(id) = i32::try_from(self.even_base_len + pos * 2 + 1) else {
                    break;
                };
                if let Some(rel) = units[pos..].iter().position(|&u| u == [0, 0]) {
                    match_wide(id, &units[pos..pos + rel], &mut out);
                    pos += rel + 1;
                } else {
                    match_wide(id, &units[pos..], &mut out);
                    break;
                }
            }
        }

        out
    }

    #[cfg(test)]
    fn compressed_footprint(&self) -> usize {
        self.blocks.iter().map(StoredBlock::compressed_bytes).sum()
    }
}

#[inline]
fn decode_utf16_units(bytes: &[u8]) -> String {
    let iter = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c));
    char::decode_utf16(iter)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_prefix_across_compressed_blocks_and_edit_tail() {
        let mut bytes = [b'a', 0].repeat(5 * BLOCK_BYTES / 2 - 1);
        bytes.push(b'b');
        let mut edited = WideStringPool::from_raw_bytes(&bytes);
        edited.append_raw_bytes(&[0, b'c', 0]);
        let original_len = bytes.len();
        bytes.extend_from_slice(&[0, b'c', 0]);
        let reopened = WideStringPool::from_raw_bytes(&bytes);
        assert!(edited.matches_prefix(&reopened, bytes.len()));

        bytes[original_len - 1] = b'd';
        let changed = WideStringPool::from_raw_bytes(&bytes);
        assert!(edited.matches_prefix(&changed, original_len - 1));
        assert!(!edited.matches_prefix(&changed, original_len));
        assert!(!edited.matches_prefix(&reopened, bytes.len() + 1));
    }
    use flate2::{Compression, write::ZlibEncoder};

    #[test]
    fn roundtrip_streaming_cross_block_ascii_and_cjk_strings() {
        let mut raw = Vec::new();
        let mut expected: Vec<(i32, String)> = Vec::new();
        let mut push = |s: &str| {
            let id = raw.len() as i32 + 1;
            for u in s.encode_utf16() {
                raw.extend_from_slice(&u.to_le_bytes());
            }
            raw.extend_from_slice(&[0, 0]);
            expected.push((id, s.to_owned()));
        };

        // Fill past 64 KiB boundary with ASCII strings and cross-boundary strings + CJK.
        for i in 0..2_500 {
            push(&format!("equipment/character/swordman/item_{i:05}.equ"));
        }
        push("[name]");
        push("[equipment type]");
        push("太初星辉玄机弓");
        for i in 0..2_500 {
            push(&format!("stackable/consumable/potion_{i:05}.stk"));
        }
        push("[NAME]");
        assert!(raw.len() > COMPRESS_THRESHOLD);

        let mut enc = ZlibEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(&raw).unwrap();
        let comp = enc.finish().unwrap();

        let mut pool = WideStringPool::from_zlib_stream(&comp, raw.len()).unwrap();
        assert_eq!(pool.len(), raw.len());
        assert!(
            pool.compressed_footprint() < raw.len() / 5,
            "expected strong compression: {} vs {}",
            pool.compressed_footprint(),
            raw.len()
        );

        // Verify point lookups including cross-boundary and CJK entries.
        for (id, want) in &expected {
            let off = ((*id as usize) >> 1) * 2;
            assert_eq!(pool.read_cstr(off, false), *want, "mismatch at id={id}");
        }

        // Verify fast parallel ASCII lookup matches both "[name]" and "[NAME]".
        let found =
            pool.lookup_all_ascii_ids(&[("[name]", true), ("[equipment type]", true)], true);
        assert_eq!(found[0].len(), 2);
        assert_eq!(found[1].len(), 1);

        // Verify append + truncate + lossless write_all_to.
        let appended_id = pool.append_string("新增测试文本").unwrap();
        let off = ((appended_id as usize) >> 1) * 2;
        assert_eq!(pool.read_cstr(off, false), "新增测试文本");
        pool.truncate(raw.len());
        assert_eq!(pool.len(), raw.len());

        let mut rebuilt = Vec::new();
        pool.write_all_to(&mut rebuilt).unwrap();
        assert_eq!(rebuilt, raw);
    }

    #[test]
    fn parallel_ascii_lookup_matches_for_each_entry_with_unterminated_base_and_tail() {
        // Build > 16 blocks (> 1 MiB) so `lookup_all_ascii_ids` enters the parallel path,
        // leaving the final base entry unterminated and completing it in `tail`.
        let mut raw = Vec::with_capacity(BLOCK_BYTES * 18);
        let pad_unit = "padding_entry_0123456789\0";
        while raw.len() < BLOCK_BYTES * 17 {
            for u in pad_unit.encode_utf16() {
                raw.extend_from_slice(&u.to_le_bytes());
            }
        }
        let split_id = raw.len() as i32 + 1;
        for u in "[na".encode_utf16() {
            raw.extend_from_slice(&u.to_le_bytes());
        }
        let mut pool = WideStringPool::from_raw_bytes(&raw);
        let mut tail_bytes = Vec::new();
        for u in "me]\0[rarity]\0".encode_utf16() {
            tail_bytes.extend_from_slice(&u.to_le_bytes());
        }
        pool.append_raw_bytes(&tail_bytes);

        let hits = pool.lookup_all_ascii_ids(&[("[name]", true), ("[rarity]", true)], true);
        assert_eq!(hits[0], vec![split_id]);
        assert_eq!(hits[1].len(), 1);
        assert_eq!(
            pool.read_cstr(((split_id as usize) >> 1) * 2, false),
            "[name]"
        );
        assert_eq!(
            pool.read_cstr(((hits[1][0] as usize) >> 1) * 2, false),
            "[rarity]"
        );
    }

    #[test]
    fn appending_preserves_an_existing_unterminated_string() {
        for original in [&[b'a', 0][..], &[b'a', 0, 0][..]] {
            let mut pool = WideStringPool::from_raw_bytes(original);
            assert_eq!(pool.read_cstr(0, false), "a");
            assert_eq!(pool.append_string("new_item").unwrap(), 5);
            assert_eq!(pool.append_string("another").unwrap(), 23);
            let queries = [("a", false), ("new_item", false), ("another", false)];
            let ids = vec![vec![1], vec![5], vec![23]];
            assert_eq!(pool.read_cstr(0, false), "a");
            assert_eq!(pool.lookup_all_ascii_ids(&queries, true), ids);

            let mut saved = Vec::new();
            pool.write_all_to(&mut saved).unwrap();
            assert!(saved.starts_with(original));
            let reopened = WideStringPool::from_raw_bytes(&saved);
            assert_eq!(reopened.read_cstr(0, false), "a");
            assert_eq!(reopened.read_cstr(4, false), "new_item");
            assert_eq!(reopened.read_cstr(22, false), "another");
            assert_eq!(reopened.lookup_all_ascii_ids(&queries, true), ids);
        }

        let original = [b'a', 0, b'b'];
        let mut pool = WideStringPool::from_raw_bytes(&original);
        assert!(pool.append_string("new_item").is_err());
        let mut saved = Vec::new();
        pool.write_all_to(&mut saved).unwrap();
        assert_eq!(saved, original);
    }

    #[test]
    fn append_string_after_nonzero_odd_trailing_byte_preserves_id_and_scan_parity() {
        let mut pool = WideStringPool::from_raw_bytes(&[b'a', 0, 0, 0, 0x7F]);
        let id = pool.append_string("new_item").unwrap();
        assert_eq!(id, 9);
        assert_eq!(pool.read_cstr(((id as usize) >> 1) * 2, false), "new_item");

        let mut seen = Vec::new();
        pool.for_each_entry(true, |entry_id, entry| {
            let text = match entry {
                WideEntry::Ascii(bytes) => std::str::from_utf8(bytes).unwrap().to_owned(),
                WideEntry::Wide(units) => decode_utf16_units(units.as_flattened()),
            };
            seen.push((entry_id, text));
            true
        });
        assert!(seen.contains(&(id, "new_item".to_owned())), "{seen:?}");

        let found = pool.lookup_all_ascii_ids(&[("new_item", false)], true);
        assert_eq!(found, vec![vec![id]]);

        let mut bytes = Vec::new();
        pool.write_all_to(&mut bytes).unwrap();
        let reopened = WideStringPool::from_raw_bytes(&bytes);
        assert_eq!(
            reopened.read_cstr(((id as usize) >> 1) * 2, false),
            "new_item"
        );
        let mut reopened_seen = Vec::new();
        reopened.for_each_entry(true, |entry_id, entry| {
            let text = match entry {
                WideEntry::Ascii(bytes) => std::str::from_utf8(bytes).unwrap().to_owned(),
                WideEntry::Wide(units) => decode_utf16_units(units.as_flattened()),
            };
            reopened_seen.push((entry_id, text));
            true
        });
        assert_eq!(reopened_seen, seen);
    }
}

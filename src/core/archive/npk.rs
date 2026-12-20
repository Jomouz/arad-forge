// SPDX-License-Identifier: GPL-3.0-only
//! NeoplePack_Bill reader: legacy plaintext names and 256-byte Neople XOR names.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use encoding_rs::{EUC_KR, GBK, SHIFT_JIS};
use memmap2::Mmap;

const MAX_NPK_ENTRIES: usize = 65_536;
const NPK_ENTRY_BYTES: usize = 264;
const MAX_NPK_ENTRY_SIZE: usize = 256 * 1024 * 1024;

/// 256-byte XOR key: `"puchikon@neople dungeon and fighter "` + repeating `"DNF"`.
const NPK_NAME_KEY: [u8; 256] = make_npk_name_key();

const fn make_npk_name_key() -> [u8; 256] {
    let prefix = b"puchikon@neople dungeon and fighter ";
    let dnf = b"DNF";
    let mut key = [0u8; 256];
    let mut i = 0;
    while i < prefix.len() {
        key[i] = prefix[i];
        i += 1;
    }
    // The 256-byte C-string key buffer holds 255 repeating key bytes terminated by NUL at index 255.
    while i < 255 {
        key[i] = dnf[(i - prefix.len()) % dnf.len()];
        i += 1;
    }
    key
}

/// Decrypts a raw 256-byte NeoplePack entry name using the full 256-byte XOR key.
pub fn decrypt_npk_name(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if let Some(name) = decode_entry_name(raw) {
        return name;
    }
    let mut decoded = Vec::with_capacity(raw.len());
    for (i, &b) in raw.iter().enumerate() {
        let k = NPK_NAME_KEY.get(i).copied().unwrap_or(0);
        decoded.push(b ^ k);
    }
    let end = decoded
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(decoded.len());
    let text = String::from_utf8_lossy(&decoded[..end])
        .replace('\\', "/")
        .trim()
        .to_owned();

    // Trim trailing garbage right after `.img` when present (matches Neople clients).
    let lower = text.to_ascii_lowercase();
    if let Some(pos) = lower.rfind(".img") {
        return text[..pos + 4].to_owned();
    }

    let mut clean = String::with_capacity(text.len());
    for ch in text.chars() {
        if !ch.is_control() && ch != '\u{fffd}' {
            clean.push(ch);
        } else {
            break;
        }
    }
    clean
}

/// Older clients (including 40jp) store NUL-terminated plaintext names.
/// Modern & modded packs store 256-byte XOR names in UTF-8, EUC-KR, GBK, or Shift-JIS.
/// Validate the entire name, rather than accepting a printable prefix of ciphertext.
fn decode_entry_name(raw: &[u8]) -> Option<String> {
    fn validate(text: &str, require_extension: bool) -> Option<String> {
        if text.is_empty()
            || text
                .chars()
                .any(|c| c.is_control() || matches!(c, '"' | '*' | '?' | '<' | '>' | '|'))
        {
            return None;
        }
        let mut s = text.replace('\\', "/");
        s.make_ascii_lowercase();
        let last = s.rsplit('/').next()?;
        if last.is_empty() || s.split('/').any(|p| p == "..") {
            return None;
        }
        if require_extension {
            let (stem, ext) = last.rsplit_once('.')?;
            if stem.is_empty()
                || !(1..=16).contains(&ext.len())
                || !ext.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return None;
            }
        }
        Some(s)
    }

    fn decode_with_encoding(
        bytes: &[u8],
        encoding: Option<&'static encoding_rs::Encoding>,
        require_nul: bool,
        require_extension: bool,
    ) -> Option<String> {
        let end = match bytes.iter().position(|&b| b == 0) {
            Some(pos) => pos,
            None if !require_nul => bytes.len().min(255),
            None => return None,
        };
        let slice = &bytes[..end];
        let text = match encoding {
            None => std::borrow::Cow::Borrowed(std::str::from_utf8(slice).ok()?),
            Some(enc) => enc.decode_without_bom_handling_and_without_replacement(slice)?,
        };
        validate(&text, require_extension)
    }

    fn decode_best_cjk(bytes: &[u8], require_nul: bool, require_extension: bool) -> Option<String> {
        let end = match bytes.iter().position(|&b| b == 0) {
            Some(pos) => pos,
            None if !require_nul => bytes.len().min(255),
            None => return None,
        };
        let slice = &bytes[..end];
        if slice.is_ascii() {
            let text = std::str::from_utf8(slice).ok()?;
            return validate(text, require_extension);
        }
        let mut best: Option<(f64, String)> = None;
        for (enc, text_enc) in [
            (EUC_KR, crate::core::text::TextEncoding::KR),
            (GBK, crate::core::text::TextEncoding::CN),
            (SHIFT_JIS, crate::core::text::TextEncoding::JP),
        ] {
            let Some(text) = enc.decode_without_bom_handling_and_without_replacement(slice) else {
                continue;
            };
            let Some(valid) = validate(&text, require_extension) else {
                continue;
            };
            let (score, _, _) =
                crate::core::text::detect::score_decoded_slice(slice, text_enc, text.as_ref());
            if best
                .as_ref()
                .is_none_or(|(best_score, _)| score > *best_score)
            {
                best = Some((score, valid));
            }
        }
        best.map(|(_, s)| s)
    }

    let has_xor_tail = raw.len() == 256 && raw[239..255] == NPK_NAME_KEY[239..255];

    // 1. Strict plaintext UTF-8 (requires NUL + valid file extension; skipped if XOR key tail present).
    if !has_xor_tail && let Some(plain) = decode_with_encoding(raw, None, true, true) {
        return Some(plain);
    }

    // 2. Standard Neople XOR-encoded slot.
    let mut decoded = NPK_NAME_KEY;
    let decoded_len = raw.len().min(256);
    for (dst, &src) in decoded[..decoded_len].iter_mut().zip(raw) {
        *dst ^= src;
    }
    let decoded_slice = &decoded[..decoded_len];
    if let Some(name) = decode_with_encoding(decoded_slice, None, false, true) {
        return Some(name);
    }
    if let Some(name) = decode_best_cjk(decoded_slice, false, true) {
        return Some(name);
    }

    // 3. Legacy non-UTF-8 plaintext slots (e.g. Korean/Chinese/Japanese unencrypted packs).
    if !has_xor_tail && let Some(name) = decode_best_cjk(raw, true, true) {
        return Some(name);
    }

    // 4. Fallback: XOR-decoded path without a file extension (e.g. `sprite/foo/bar`).
    decode_with_encoding(decoded_slice, None, true, false).filter(|s| s.contains('/'))
}

/// Normalizes an `.img` sprite path to canonical lowercase `"sprite/..."` form.
pub fn normalize_img_path(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '`' | '\'' | '"'))
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut s = trimmed.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_owned();
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest.to_owned();
    }
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("sprite/") {
        Some(lower)
    } else {
        Some(format!("sprite/{lower}"))
    }
}

/// Encrypts an entry name into a 256-byte NPK name slot (useful for tests & tooling).
pub fn encrypt_npk_name(name: &str) -> [u8; 256] {
    let mut out = [0u8; 256];
    let bytes = name.as_bytes();
    let n = bytes.len().min(255);
    out[..n].copy_from_slice(&bytes[..n]);
    for (dst, &k) in out.iter_mut().zip(NPK_NAME_KEY.iter()) {
        *dst ^= k;
    }
    out
}

#[derive(Clone, Debug)]
pub struct NpkEntry {
    pub path_lower: String,
    pub offset: usize,
    pub size: usize,
}

pub struct NpkArchive {
    pub path: PathBuf,
    mmap: Mmap,
    pub entries: Vec<NpkEntry>,
    by_path: HashMap<String, usize>,
}

impl NpkArchive {
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_while(path, &|| true)
    }

    pub(crate) fn open_while(path: &Path, active: &impl Fn() -> bool) -> Result<Self, String> {
        let file =
            File::open(path).map_err(|e| format!("无法打开 NPK 文件 {}: {e}", path.display()))?;
        // SAFETY: read-only memory map of an immutable archive file.
        let mmap = unsafe { Mmap::map(&file) }.map_err(|e| format!("mmap 映射失败: {e}"))?;
        let len = table_len(&mmap, mmap.len())?;
        let (entries, by_path) = parse_npk_table(&mmap[20..20 + len], mmap.len(), active);
        if !active() {
            return Err("NPK 索引已取消".into());
        }

        Ok(Self {
            path: path.to_path_buf(),
            mmap,
            entries,
            by_path,
        })
    }

    /// Reads ONLY the entry index header of an NPK file without creating an mmap.
    /// Fast and lightweight for indexing hundreds of NPK packs in `ImagePacks2`.
    pub fn read_index_only(path: &Path) -> Result<Vec<NpkEntry>, String> {
        let table = AssetTable::read(path, &|| true)?;
        Ok(parse_npk_table(&table.bytes, table.file_len, &|| true).0)
    }

    fn resolve_index(&self, path_lower: &str) -> Option<usize> {
        if let Some(&idx) = self.by_path.get(path_lower) {
            return Some(idx);
        }
        let direct = path_lower.replace('\\', "/").to_ascii_lowercase();
        if let Some(&idx) = self.by_path.get(&direct) {
            return Some(idx);
        }
        let norm = normalize_img_path(path_lower)?;
        if let Some(&idx) = self.by_path.get(&norm) {
            return Some(idx);
        }
        if let Some(stem) = norm.strip_suffix(".img") {
            if let Some(&idx) = self.by_path.get(stem) {
                return Some(idx);
            }
        } else if let Some(&idx) = self.by_path.get(&format!("{norm}.img")) {
            return Some(idx);
        }
        None
    }

    pub fn entry_size(&self, path_lower: &str) -> Option<usize> {
        let idx = self.resolve_index(path_lower)?;
        Some(self.entries[idx].size)
    }

    pub fn read_slice(&self, path_lower: &str) -> Option<&[u8]> {
        let idx = self.resolve_index(path_lower)?;
        let e = &self.entries[idx];
        let end = e.offset.checked_add(e.size)?;
        if e.size == 0 || e.size > MAX_NPK_ENTRY_SIZE || end > self.mmap.len() {
            return None;
        }
        Some(&self.mmap[e.offset..end])
    }

    pub fn read_by_path(&self, path_lower: &str) -> Vec<u8> {
        self.read_slice(path_lower)
            .map(|s| s.to_vec())
            .unwrap_or_default()
    }
}

// Validate the entire declared table before allocating or exposing any rows.
// Both the mapped and header-only readers must agree on malformed archives.
fn table_len(header: &[u8], file_len: usize) -> Result<usize, String> {
    if header.len() < 20 || &header[..15] != b"NeoplePack_Bill" {
        return Err("不是有效的 NeoplePack_Bill NPK 文件".into());
    }
    let count = u32::from_le_bytes(header[16..20].try_into().unwrap()) as usize;
    if count > MAX_NPK_ENTRIES {
        return Err("NPK 表项数量超出限制".into());
    }
    let len = count * NPK_ENTRY_BYTES;
    if 20 + len > file_len {
        return Err("NPK 索引表超出文件长度".into());
    }
    Ok(len)
}

/// Cache validation and a possible reparse share one bounded, header-only read.
pub(crate) struct AssetTable {
    header: [u8; 20],
    bytes: Vec<u8>,
    file_len: usize,
    metadata: std::fs::Metadata,
}

impl AssetTable {
    pub(crate) fn read(path: &Path, active: &impl Fn() -> bool) -> Result<Self, String> {
        let mut file =
            File::open(path).map_err(|e| format!("无法打开 NPK 文件 {}: {e}", path.display()))?;
        let metadata = file
            .metadata()
            .map_err(|e| format!("读取 NPK 元数据失败: {e}"))?;
        let file_len = usize::try_from(metadata.len()).map_err(|_| "NPK 文件长度超出限制")?;
        let mut header = [0u8; 20];
        file.read_exact(&mut header)
            .map_err(|e| format!("读取 NPK 头失败: {e}"))?;
        let mut table = vec![0; table_len(&header, file_len)?];
        for chunk in table.chunks_mut(256 * 1024) {
            if !active() {
                return Err("NPK 索引已取消".into());
            }
            file.read_exact(chunk)
                .map_err(|e| format!("读取 NPK 索引表失败: {e}"))?;
        }
        Ok(Self {
            header,
            bytes: table,
            file_len,
            metadata,
        })
    }

    pub(crate) fn fingerprint(&self, active: &impl Fn() -> bool) -> Option<u64> {
        // Never trust timestamps alone, including for hard links, symlinks and
        // in-place patches. Payload bytes do not participate in row decoding.
        // Use deterministic CRC32 + metadata digest so disk caches remain stable
        // across Rust toolchain versions.
        let mut h_table = crc32fast::Hasher::new();
        h_table.update(&self.header);
        for chunk in self.bytes.chunks(256 * 1024) {
            if !active() {
                return None;
            }
            h_table.update(chunk);
        }
        let table_crc = h_table.finalize();

        let mut h_meta = crc32fast::Hasher::new();
        h_meta.update(&self.file_len.to_le_bytes());
        h_meta.update(&(self.bytes.len() as u64).to_le_bytes());
        for ts in [self.metadata.modified().ok(), self.metadata.created().ok()] {
            let nanos = ts
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0u128, |d| d.as_nanos());
            h_meta.update(&nanos.to_le_bytes());
        }
        let meta_crc = h_meta.finalize();
        Some((u64::from(table_crc) << 32) | u64::from(meta_crc))
    }

    pub(crate) fn count(&self) -> usize {
        self.bytes.len() / NPK_ENTRY_BYTES
    }

    // The library merges duplicate names and placeholders itself.
    pub(crate) fn rows(&self, active: &impl Fn() -> bool) -> impl Iterator<Item = NpkEntry> {
        table_entries(&self.bytes, self.file_len, active)
    }
}

fn table_entries(
    table: &[u8],
    file_len: usize,
    active: &impl Fn() -> bool,
) -> impl Iterator<Item = NpkEntry> {
    // Check *raw* rows, including runs of invalid entries filtered out below.
    table
        .chunks(256 * NPK_ENTRY_BYTES)
        .take_while(move |_| active())
        .flat_map(|batch| batch.as_chunks::<NPK_ENTRY_BYTES>().0.iter())
        .filter_map(move |row| {
            let offset = u32::from_le_bytes(row[..4].try_into().unwrap()) as usize;
            let size = u32::from_le_bytes(row[4..8].try_into().unwrap()) as usize;
            if size > MAX_NPK_ENTRY_SIZE || offset.checked_add(size)? > file_len {
                return None;
            }
            let mut path_lower = decode_entry_name(&row[8..])?;
            if path_lower.ends_with(".img") && !path_lower.starts_with("sprite/") {
                path_lower = normalize_img_path(&path_lower)?;
            }
            Some(NpkEntry {
                path_lower,
                offset,
                size,
            })
        })
}

fn parse_npk_table(
    table: &[u8],
    file_len: usize,
    active: &impl Fn() -> bool,
) -> (Vec<NpkEntry>, HashMap<String, usize>) {
    let count = table.len() / NPK_ENTRY_BYTES;
    let mut entries: Vec<NpkEntry> = Vec::with_capacity(count);
    let mut by_path: HashMap<String, usize> = HashMap::with_capacity(count);
    for NpkEntry {
        path_lower,
        offset,
        size,
    } in table_entries(table, file_len, active)
    {
        if let Some(&idx) = by_path.get(&path_lower) {
            // A placeholder should never shadow a usable entry in the same pack.
            let entry = &mut entries[idx];
            if entry.size == 0 && size != 0 {
                entry.offset = offset;
                entry.size = size;
            }
            continue;
        }
        let idx = entries.len();
        by_path.insert(path_lower.clone(), idx);
        entries.push(NpkEntry {
            path_lower,
            offset,
            size,
        });
    }

    (entries, by_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn npk_name_key_matches_dnf_exe_null_terminator() {
        assert_eq!(NPK_NAME_KEY[255], 0);
        assert_eq!(&NPK_NAME_KEY[..36], b"puchikon@neople dungeon and fighter ");
        assert_eq!(&NPK_NAME_KEY[36..42], b"DNFDNF");
    }

    #[test]
    fn decode_entry_name_supports_utf8_euc_kr_gbk_shift_jis_and_255_byte_names() {
        // UTF-8 XOR entry
        let slot_utf8 = encrypt_npk_name("sprite/character/swordman/body.img");
        assert_eq!(
            decode_entry_name(&slot_utf8).as_deref(),
            Some("sprite/character/swordman/body.img")
        );

        // GBK (Chinese) XOR entry (common in CN modded NPKs)
        let (gbk_bytes, _, had_err) = GBK.encode("sprite/角色/鬼剑士.img");
        assert!(!had_err);
        let mut slot_gbk = [0u8; 256];
        slot_gbk[..gbk_bytes.len()].copy_from_slice(&gbk_bytes);
        for (dst, &k) in slot_gbk.iter_mut().zip(NPK_NAME_KEY.iter()) {
            *dst ^= k;
        }
        assert_eq!(
            decode_entry_name(&slot_gbk).as_deref(),
            Some("sprite/角色/鬼剑士.img")
        );

        // EUC-KR (Korean) XOR entry
        let (kr_bytes, _, had_err) = EUC_KR.encode("sprite/캐릭터/검.img");
        assert!(!had_err);
        let mut slot_kr = [0u8; 256];
        slot_kr[..kr_bytes.len()].copy_from_slice(&kr_bytes);
        for (dst, &k) in slot_kr.iter_mut().zip(NPK_NAME_KEY.iter()) {
            *dst ^= k;
        }
        assert_eq!(
            decode_entry_name(&slot_kr).as_deref(),
            Some("sprite/캐릭터/검.img")
        );

        // 255-byte entry name (byte 255 is NUL, XORed with key[255] == 0)
        let long_name = format!("sprite/{}.img", "a".repeat(255 - 11));
        assert_eq!(long_name.len(), 255);
        let slot_long = encrypt_npk_name(&long_name);
        assert_eq!(
            decode_entry_name(&slot_long).as_deref(),
            Some(long_name.as_str())
        );

        // GBK words that are also valid CP949 byte sequences must decode as Chinese GBK, not Hangul.
        for cn_path in ["sprite/光环.img", "sprite/大剑.img"] {
            let (gbk_bytes, _, had_err) = GBK.encode(cn_path);
            assert!(!had_err);
            let mut slot = [0u8; 256];
            slot[..gbk_bytes.len()].copy_from_slice(&gbk_bytes);
            for (dst, &k) in slot.iter_mut().zip(NPK_NAME_KEY.iter()) {
                *dst ^= k;
            }
            assert_eq!(decode_entry_name(&slot).as_deref(), Some(cn_path));
        }

        // Uppercase XOR entry: XOR tail detection must run before plaintext fallback.
        let upper_slot = encrypt_npk_name("Sprite/Character/Swordman/Body.IMG");
        assert_eq!(
            decode_entry_name(&upper_slot).as_deref(),
            Some("sprite/character/swordman/body.img")
        );

        // Short (< 256 B) raw slice must not panic or leak trailing XOR key bytes.
        assert_eq!(
            decode_entry_name(b"sprite/short.img\0").as_deref(),
            Some("sprite/short.img")
        );
    }
}

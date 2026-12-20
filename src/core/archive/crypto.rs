// SPDX-License-Identifier: GPL-3.0-only
//! Cryptographic & hash primitives across PVF container generations:
//! - Classic PVF (`ROR32(x ^ xor_key ^ checksum, 6)`, runtime AVX2 on x86_64 + aligned scalar fallback)
//! - 2006 JP Legacy `DNF_SCRIPT_PACK` (`ROR32(x ^ checksum, 6)`)
//! - Filename hash (`djb2 * 33`) and SIMD-accelerated seeded CRC32 (`crc32fast`)
//! - Shared little-endian readers & fast archive path normalization.

/// Fixed XOR key (`2175242257`) used by standard GUID-header PVF archives.
pub const CLASSIC_XOR_KEY: u32 = 0x81A7_9011;

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
pub(crate) fn read_i32_le(buf: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
pub(crate) fn normalize_archive_path_cow(s: &str) -> std::borrow::Cow<'_, str> {
    if !s.bytes().any(|b| b == b'\\' || b.is_ascii_uppercase()) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut bytes = Vec::with_capacity(s.len());
    for b in s.bytes() {
        bytes.push(match b {
            b'\\' => b'/',
            b'A'..=b'Z' => b + 32,
            other => other,
        });
    }
    // SAFETY: `s` is valid UTF-8 and replacing ASCII `\` / `A..=Z` with ASCII `/` / `a..=z`
    // preserves UTF-8 validity because ASCII bytes never appear inside multibyte sequences.
    std::borrow::Cow::Owned(unsafe { String::from_utf8_unchecked(bytes) })
}

#[inline]
pub(crate) fn normalize_archive_path(s: &str) -> String {
    normalize_archive_path_cow(s).into_owned()
}

/// Exact port of `DataHelper.GetFileNameHashCode` (`djb2 * 33`).
#[inline]
pub fn filename_hash(bytes: &[u8]) -> u32 {
    let mut h: u32 = 0x1505;
    for &b in bytes {
        h = h.wrapping_mul(0x21).wrapping_add(u32::from(b));
    }
    h.wrapping_mul(0x21)
}

/// SIMD-accelerated IEEE 802.3 CRC-32 with initial seed (`crc32fast::Hasher::new_with_initial`).
#[inline]
pub fn crc32_seeded(data: &[u8], seed: u32) -> u32 {
    let mut hasher = crc32fast::Hasher::new_with_initial(seed);
    hasher.update(data);
    hasher.finalize()
}

/// Exact equivalent of `PvfAlgorithmHelper.CreateBuffKey`, backed by `crc32_seeded`.
/// Processes complete 4-byte words up to `true_len`.
#[inline]
pub fn create_buff_key(source: &[u8], true_len: usize, seed: u32) -> u32 {
    let limit = true_len.min(source.len()) & !3;
    crc32_seeded(&source[..limit], seed)
}

#[inline]
pub fn decrypt_classic_scalar(buf: &mut [u8], key: u32) {
    let words = buf.len() / 4;
    let slice = &mut buf[..words * 4];
    // SAFETY: slice length is multiple of 4; `align_to_mut` handles unaligned prefix/suffix safely.
    let (prefix, middle, suffix) = unsafe { slice.align_to_mut::<u32>() };
    if prefix.is_empty() && suffix.is_empty() {
        for w in middle {
            let v = u32::from_le(*w);
            *w = (v ^ key).rotate_right(6).to_le();
        }
    } else {
        for chunk in slice.as_chunks_mut::<4>().0 {
            let word = u32::from_le_bytes(*chunk);
            let dec = (word ^ key).rotate_right(6);
            *chunk = dec.to_le_bytes();
        }
    }
}

#[inline]
pub fn encrypt_classic_scalar(buf: &mut [u8], key: u32) {
    let words = buf.len() / 4;
    let slice = &mut buf[..words * 4];
    // SAFETY: slice length is multiple of 4; `align_to_mut` handles unaligned prefix/suffix safely.
    let (prefix, middle, suffix) = unsafe { slice.align_to_mut::<u32>() };
    if prefix.is_empty() && suffix.is_empty() {
        for w in middle {
            let v = u32::from_le(*w);
            *w = (v.rotate_left(6) ^ key).to_le();
        }
    } else {
        for chunk in slice.as_chunks_mut::<4>().0 {
            let word = u32::from_le_bytes(*chunk);
            let enc = word.rotate_left(6) ^ key;
            *chunk = enc.to_le_bytes();
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decrypt_classic_avx2(buf: &mut [u8], key: u32) {
    use std::arch::x86_64::*;

    let key_vec = _mm256_set1_epi32(key as i32);
    let mut off = 0usize;
    let len = buf.len();
    let ptr = buf.as_mut_ptr();
    while off + 32 <= len {
        // SAFETY: off + 32 <= len, unaligned load/store is valid for any alignment.
        unsafe {
            let v = _mm256_loadu_si256(ptr.add(off) as *const __m256i);
            let x = _mm256_xor_si256(v, key_vec);
            let r = _mm256_or_si256(_mm256_srli_epi32::<6>(x), _mm256_slli_epi32::<26>(x));
            _mm256_storeu_si256(ptr.add(off) as *mut __m256i, r);
        }
        off += 32;
    }
    if off < len {
        decrypt_classic_scalar(&mut buf[off..], key);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn encrypt_classic_avx2(buf: &mut [u8], key: u32) {
    use std::arch::x86_64::*;

    let key_vec = _mm256_set1_epi32(key as i32);
    let mut off = 0usize;
    let len = buf.len();
    let ptr = buf.as_mut_ptr();
    while off + 32 <= len {
        // SAFETY: off + 32 <= len, unaligned load/store is valid for any alignment.
        unsafe {
            let v = _mm256_loadu_si256(ptr.add(off) as *const __m256i);
            let r = _mm256_or_si256(_mm256_slli_epi32::<6>(v), _mm256_srli_epi32::<26>(v));
            let x = _mm256_xor_si256(r, key_vec);
            _mm256_storeu_si256(ptr.add(off) as *mut __m256i, x);
        }
        off += 32;
    }
    if off < len {
        encrypt_classic_scalar(&mut buf[off..], key);
    }
}

/// Decrypts a 4-byte aligned buffer in-place using the classic PVF ROR6 cipher with explicit `xor_key`.
#[inline]
pub fn decrypt_classic_with_key(buf: &mut [u8], checksum: u32, xor_key: u32) {
    let key = xor_key ^ checksum;
    #[cfg(target_arch = "x86_64")]
    {
        if buf.len() >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support verified at runtime.
            unsafe { decrypt_classic_avx2(buf, key) };
            return;
        }
    }
    decrypt_classic_scalar(buf, key);
}

/// Encrypts a 4-byte aligned buffer in-place using the classic PVF ROL6 cipher with explicit `xor_key`.
#[inline]
pub fn encrypt_classic_with_key(buf: &mut [u8], checksum: u32, xor_key: u32) {
    let key = xor_key ^ checksum;
    #[cfg(target_arch = "x86_64")]
    {
        if buf.len() >= 32 && std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: AVX2 support verified at runtime.
            unsafe { encrypt_classic_avx2(buf, key) };
            return;
        }
    }
    encrypt_classic_scalar(buf, key);
}

/// Decrypts a classic PVF block into a newly allocated buffer using explicit `xor_key`.
#[inline]
pub fn decrypt_classic_block_with_key(src: &[u8], checksum: u32, xor_key: u32) -> Vec<u8> {
    let mut out = src.to_vec();
    decrypt_classic_with_key(&mut out, checksum, xor_key);
    out
}

/// Decrypts a 4-byte aligned buffer in-place using standard `CLASSIC_XOR_KEY`.
#[inline]
pub fn decrypt_classic_in_place(buf: &mut [u8], checksum: u32) {
    decrypt_classic_with_key(buf, checksum, CLASSIC_XOR_KEY);
}

/// Encrypts a 4-byte aligned buffer in-place using standard `CLASSIC_XOR_KEY`.
#[inline]
pub fn encrypt_classic_in_place(buf: &mut [u8], checksum: u32) {
    encrypt_classic_with_key(buf, checksum, CLASSIC_XOR_KEY);
}

/// Decrypts a 4-byte aligned buffer in-place using the 2006 JP `DNF_SCRIPT_PACK` ROR6 cipher.
#[inline]
pub fn decrypt_jp2006_in_place(buf: &mut [u8], checksum: u32) {
    decrypt_classic_with_key(buf, checksum, 0);
}

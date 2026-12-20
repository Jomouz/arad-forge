// SPDX-License-Identifier: GPL-3.0-only
//! Hardware-accelerated AES (via RustCrypto `aes` crate: AES-NI / ARMv8) & RSA cryptography
//! for Segmented Protected PVF (`34.x` / Speed edition):
//! - Standard FIPS-197 AES-256 block cipher & zero-IV AES-256-CBC decryption/encryption
//! - PKCS#8 / PKCS#1 PEM RSA private key parsing & PKCS#1 v1.5 decryption (`sk.dat`).

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit, generic_array::GenericArray};
use aes::{Aes128, Aes256};

// ---------------------------------------------------------------------------
// Standard FIPS-197 AES-256 / AES-128 (hardware AES-NI / ARMv8 via `aes`)
// ---------------------------------------------------------------------------

/// Encrypts a single 16-byte block with AES-256 (FIPS-197).
pub fn aes256_encrypt_block(block: &[u8; 16], key: &[u8; 32]) -> [u8; 16] {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut out = *block;
    cipher.encrypt_block(GenericArray::from_mut_slice(&mut out));
    out
}

/// Manual AES-256-CBC decryption with zero IV and no padding.
/// Only decrypts complete 16-byte blocks; trailing `< 16` bytes are copied unchanged.
pub fn aes256_cbc_decrypt_zero_iv(data: &[u8], key: &[u8; 32]) -> Vec<u8> {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut out = data.to_vec();
    let full_blocks = data.len() / 16;
    let mut prev = [0u8; 16];
    let mut b = 0usize;

    while b < full_blocks {
        let count = (full_blocks - b).min(8);
        let mut blocks = [GenericArray::default(); 8];
        for (i, slot) in blocks.iter_mut().take(count).enumerate() {
            let off = (b + i) * 16;
            slot.copy_from_slice(&data[off..off + 16]);
        }
        cipher.decrypt_blocks(&mut blocks[..count]);
        for (i, dec) in blocks.iter().take(count).enumerate() {
            let off = (b + i) * 16;
            let ct = &data[off..off + 16];
            for j in 0..16 {
                out[off + j] = dec[j] ^ prev[j];
            }
            prev.copy_from_slice(ct);
        }
        b += count;
    }
    out
}

/// Manual AES-256-CBC encryption with zero IV and no padding (exact inverse of
/// `aes256_cbc_decrypt_zero_iv`). Only encrypts complete 16-byte blocks; trailing `< 16` bytes
/// are copied unchanged.
pub fn aes256_cbc_encrypt_zero_iv(data: &[u8], key: &[u8; 32]) -> Vec<u8> {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut out = data.to_vec();
    let full_blocks = data.len() / 16;
    let mut prev = [0u8; 16];

    for b in 0..full_blocks {
        let off = b * 16;
        let mut block = GenericArray::default();
        for j in 0..16 {
            block[j] = data[off + j] ^ prev[j];
        }
        cipher.encrypt_block(&mut block);
        out[off..off + 16].copy_from_slice(&block);
        prev.copy_from_slice(&block);
    }
    out
}

pub(crate) fn aes128_ecb(data: &mut [[u8; 16]], key: &[u8; 16], encrypt: bool) {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    for block in data {
        let ga = GenericArray::from_mut_slice(block);
        if encrypt {
            cipher.encrypt_block(ga);
        } else {
            cipher.decrypt_block(ga);
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal PKCS#8 / PKCS#1 PEM RSA private key + PKCS#1 v1.5 decryption
// ---------------------------------------------------------------------------

pub struct RsaKey {
    n: BigUint,
    d: BigUint,
    crt: Option<(BigUint, BigUint, BigUint, BigUint, BigUint)>,
    key_bytes: usize,
}

impl RsaKey {
    pub fn from_pem(pem: &str) -> Result<Self, String> {
        let der = decode_pem_base64(pem)?;
        let (tag, body, _) = read_tlv(&der, 0)?;
        if tag != 0x30 {
            return Err("RSA DER 根节点不是 SEQUENCE".into());
        }
        // Detect PKCS#8 PrivateKeyInfo vs raw PKCS#1 RSAPrivateKey
        let (_, _, pos1) = read_tlv(body, 0)?; // version INTEGER
        let (tag2, _, pos2) = read_tlv(body, pos1)?;
        let pkcs1_body = if tag2 == 0x30 {
            // PKCS#8: version, AlgorithmIdentifier (SEQUENCE), privateKey (OCTET STRING)
            let (tag3, octets, _) = read_tlv(body, pos2)?;
            if tag3 != 0x04 {
                return Err("PKCS#8 缺少私钥 OCTET STRING".into());
            }
            let (inner_tag, inner_body, _) = read_tlv(octets, 0)?;
            if inner_tag != 0x30 {
                return Err("PKCS#8 内层不是 RSAPrivateKey SEQUENCE".into());
            }
            inner_body
        } else {
            body
        };

        let mut pos = 0usize;
        let mut next_int = || -> Result<Vec<u8>, String> {
            let (t, v, next) = read_tlv(pkcs1_body, pos)?;
            pos = next;
            if t != 0x02 {
                return Err("RSAPrivateKey 字段不是 INTEGER".into());
            }
            let trimmed = match v.iter().position(|&b| b != 0) {
                Some(idx) => &v[idx..],
                None => &[],
            };
            Ok(trimmed.to_vec())
        };

        let _ver = next_int()?;
        let n_bytes = next_int()?;
        let _e_bytes = next_int()?;
        let d_bytes = next_int()?;
        if n_bytes.len() < 16 || d_bytes.is_empty() {
            return Err("RSA 密钥模数或私钥指数无效".into());
        }
        let key_bytes = n_bytes.len();
        let n = BigUint::from_be_bytes(&n_bytes);
        let d = BigUint::from_be_bytes(&d_bytes);

        let crt = if let (Ok(pb), Ok(qb), Ok(dpb), Ok(dqb), Ok(qib)) =
            (next_int(), next_int(), next_int(), next_int(), next_int())
            && !pb.is_empty()
            && !qb.is_empty()
            && !dpb.is_empty()
            && !dqb.is_empty()
            && !qib.is_empty()
        {
            Some((
                BigUint::from_be_bytes(&pb),
                BigUint::from_be_bytes(&qb),
                BigUint::from_be_bytes(&dpb),
                BigUint::from_be_bytes(&dqb),
                BigUint::from_be_bytes(&qib),
            ))
        } else {
            None
        };

        Ok(Self {
            n,
            d,
            crt,
            key_bytes,
        })
    }

    pub fn block_size(&self) -> usize {
        self.key_bytes
    }

    pub fn decrypt_pkcs1v15(&self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        if ciphertext.len() != self.key_bytes {
            return Err("RSA 密文块长度与密钥不匹配".into());
        }
        let c = BigUint::from_be_bytes(ciphertext);
        if c.cmp_ref(&self.n).is_ge() {
            return Err("RSA 密文块超出模数范围".into());
        }
        let m = if let Some((ref p, ref q, ref dp, ref dq, ref qinv)) = self.crt {
            let m1 = BigUint::mod_pow(&c.rem(p), dp, p);
            let m2 = BigUint::mod_pow(&c.rem(q), dq, q);
            let m2_mod_p = m2.rem(p);
            let diff = if m1.cmp_ref(&m2_mod_p).is_ge() {
                m1.sub(&m2_mod_p)
            } else {
                m1.add(p).sub(&m2_mod_p)
            };
            let h = BigUint::mod_mul(&qinv.rem(p), &diff, p);
            m2.add(&h.mul(q))
        } else {
            BigUint::mod_pow(&c, &self.d, &self.n)
        };

        let em = m.to_be_bytes_padded(self.key_bytes);
        if em.len() < 11 || em[0] != 0x00 || em[1] != 0x02 {
            return Err("RSA PKCS#1 v1.5 填充头无效".into());
        }
        let sep = em[2..]
            .iter()
            .position(|&b| b == 0x00)
            .map(|i| i + 2)
            .ok_or_else(|| "RSA PKCS#1 v1.5 缺少分隔字节 0x00".to_owned())?;
        if sep < 10 {
            return Err("RSA PKCS#1 v1.5 填充长度不足 8 字节".into());
        }
        Ok(em[sep + 1..].to_vec())
    }
}

fn decode_pem_base64(pem: &str) -> Result<Vec<u8>, String> {
    let mut b64 = Vec::with_capacity(pem.len());
    let mut in_block = false;
    let mut saw_begin = false;
    for line in pem.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("-----BEGIN ") {
            in_block = true;
            saw_begin = true;
            continue;
        }
        if t.starts_with("-----END ") {
            if in_block {
                break;
            }
            continue;
        }
        if in_block || !saw_begin {
            b64.extend_from_slice(t.as_bytes());
        }
    }
    if b64.is_empty() || !b64.len().is_multiple_of(4) {
        return Err("PEM Base64 长度无效".into());
    }
    let val = |c: u8| -> Result<u8, String> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("PEM 包含非法 Base64 字符: 0x{c:02X}")),
        }
    };
    let chunks = b64.as_chunks::<4>().0;
    let mut out = Vec::with_capacity(chunks.len() * 3);
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        if !is_last && chunk.contains(&b'=') {
            return Err("PEM Base64 中间包含非法填充字符".into());
        }
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] == b'=' {
            if chunk[3] != b'=' {
                return Err("PEM Base64 填充格式无效".into());
            }
        } else {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

fn read_tlv(der: &[u8], pos: usize) -> Result<(u8, &[u8], usize), String> {
    if pos + 2 > der.len() {
        return Err("DER TLV 意外截断".into());
    }
    let tag = der[pos];
    let len_b = der[pos + 1];
    let (len, hdr_end) = if (len_b & 0x80) == 0 {
        (usize::from(len_b), pos + 2)
    } else {
        let n = usize::from(len_b & 0x7F);
        if n == 0 || n > 4 || pos + 2 + n > der.len() {
            return Err("DER 长度字段无效".into());
        }
        let mut l = 0usize;
        for &b in &der[pos + 2..pos + 2 + n] {
            l = (l << 8) | usize::from(b);
        }
        (l, pos + 2 + n)
    };
    let end = hdr_end.checked_add(len).ok_or("DER 长度溢出")?;
    if end > der.len() {
        return Err("DER 内容越界".into());
    }
    Ok((tag, &der[hdr_end..end], end))
}

// ---------------------------------------------------------------------------
// Minimal little-endian `u64`-limb BigUint (zero unsafe, exact for RSA)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BigUint {
    limbs: Vec<u64>,
}

impl BigUint {
    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::with_capacity(bytes.len().div_ceil(8));
        let mut i = bytes.len();
        while i > 0 {
            let start = i.saturating_sub(8);
            let mut val = 0u64;
            for &b in &bytes[start..i] {
                val = (val << 8) | u64::from(b);
            }
            limbs.push(val);
            i = start;
        }
        let mut out = Self { limbs };
        out.trim();
        out
    }

    fn to_be_bytes_padded(&self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (li, &limb) in self.limbs.iter().enumerate() {
            let bytes = limb.to_le_bytes();
            for (bi, &b) in bytes.iter().enumerate() {
                let idx = li * 8 + bi;
                if idx < len {
                    out[len - 1 - idx] = b;
                }
            }
        }
        out
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn bit_len(&self) -> usize {
        match self.limbs.last() {
            None => 0,
            Some(&top) => (self.limbs.len() - 1) * 64 + (64 - top.leading_zeros() as usize),
        }
    }

    fn bit(&self, i: usize) -> bool {
        let limb = i / 64;
        limb < self.limbs.len() && ((self.limbs[limb] >> (i % 64)) & 1) != 0
    }

    fn cmp_ref(&self, other: &Self) -> std::cmp::Ordering {
        self.limbs.len().cmp(&other.limbs.len()).then_with(|| {
            for (a, b) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
                let ord = a.cmp(b);
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            std::cmp::Ordering::Equal
        })
    }

    fn add(&self, other: &Self) -> Self {
        let n = self.limbs.len().max(other.limbs.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut carry = 0u128;
        for i in 0..n {
            let a = u128::from(*self.limbs.get(i).unwrap_or(&0));
            let b = u128::from(*other.limbs.get(i).unwrap_or(&0));
            let sum = a + b + carry;
            out.push(sum as u64);
            carry = sum >> 64;
        }
        if carry != 0 {
            out.push(carry as u64);
        }
        Self { limbs: out }
    }

    fn add_assign(&mut self, other: &Self) {
        let n = self.limbs.len().max(other.limbs.len());
        self.limbs.resize(n, 0);
        let mut carry = 0u128;
        for (i, limb) in self.limbs.iter_mut().enumerate().take(n) {
            let a = u128::from(*limb);
            let b = u128::from(*other.limbs.get(i).unwrap_or(&0));
            let sum = a + b + carry;
            *limb = sum as u64;
            carry = sum >> 64;
        }
        if carry != 0 {
            self.limbs.push(carry as u64);
        }
    }

    fn sub(&self, other: &Self) -> Self {
        let mut out = self.clone();
        out.sub_assign(other);
        out
    }

    fn sub_assign(&mut self, other: &Self) {
        let mut borrow = 0u128;
        for i in 0..self.limbs.len() {
            let a = u128::from(self.limbs[i]);
            let b = u128::from(*other.limbs.get(i).unwrap_or(&0)) + borrow;
            if a >= b {
                self.limbs[i] = (a - b) as u64;
                borrow = 0;
            } else {
                self.limbs[i] = ((1u128 << 64) + a - b) as u64;
                borrow = 1;
            }
        }
        self.trim();
    }

    fn shl1_set_lsb(&mut self, lsb: bool) {
        let mut carry = u64::from(lsb);
        for limb in &mut self.limbs {
            let next_carry = *limb >> 63;
            *limb = (*limb << 1) | carry;
            carry = next_carry;
        }
        if carry != 0 {
            self.limbs.push(carry);
        }
    }

    fn mul(&self, other: &Self) -> Self {
        if self.limbs.is_empty() || other.limbs.is_empty() {
            return Self::default();
        }
        let mut out = vec![0u64; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u128;
            for (j, &b) in other.limbs.iter().enumerate() {
                let prod = u128::from(a) * u128::from(b) + u128::from(out[i + j]) + carry;
                out[i + j] = prod as u64;
                carry = prod >> 64;
            }
            out[i + other.limbs.len()] = carry as u64;
        }
        let mut res = Self { limbs: out };
        res.trim();
        res
    }

    fn rem(&self, m: &Self) -> Self {
        if self.cmp_ref(m).is_lt() {
            return self.clone();
        }
        let mut r = Self::default();
        for bit_idx in (0..self.bit_len()).rev() {
            r.shl1_set_lsb(self.bit(bit_idx));
            if r.cmp_ref(m).is_ge() {
                r.sub_assign(m);
            }
        }
        r
    }

    fn mod_mul(a: &Self, b: &Self, m: &Self) -> Self {
        let mut acc = Self::default();
        let b_mod = b.rem(m);
        for bit_idx in (0..a.bit_len()).rev() {
            acc.shl1_set_lsb(false);
            if acc.cmp_ref(m).is_ge() {
                acc.sub_assign(m);
            }
            if a.bit(bit_idx) {
                acc.add_assign(&b_mod);
                if acc.cmp_ref(m).is_ge() {
                    acc.sub_assign(m);
                }
            }
        }
        acc
    }

    fn mod_pow(base: &Self, exp: &Self, m: &Self) -> Self {
        let mut result = Self { limbs: vec![1] };
        let mut cur = base.rem(m);
        for bit_idx in 0..exp.bit_len() {
            if exp.bit(bit_idx) {
                result = Self::mod_mul(&result, &cur, m);
            }
            if bit_idx + 1 < exp.bit_len() {
                cur = Self::mod_mul(&cur, &cur, m);
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes256_cbc_zero_iv_encrypt_decrypt_roundtrip() {
        let key = [0x42u8; 32];
        for len in [0, 7, 16, 32, 45, 0x2800] {
            let plain: Vec<u8> = (0..len).map(|i| (i * 31 + 7) as u8).collect();
            let ct = aes256_cbc_encrypt_zero_iv(&plain, &key);
            assert_eq!(ct.len(), plain.len());
            if len >= 16 {
                assert_ne!(ct[..16], plain[..16]);
            }
            let rt = aes256_cbc_decrypt_zero_iv(&ct, &key);
            assert_eq!(rt, plain);
        }
    }
}

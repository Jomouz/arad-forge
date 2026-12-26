// SPDX-License-Identifier: GPL-3.0-only
//! DNF NKPI / Protected PVF LCG stream cipher (with jump-ahead parallel execution) & zlib decompressor.

use flate2::{Decompress, FlushDecompress, Status};
use rayon::prelude::*;

pub const MAGIC_MAIN: u32 = 0x0026_9EC3;
pub const MAGIC_ALT: u32 = 0x0026_9EC9;
const LCG_MUL: u32 = 0x343FD;
const PARALLEL_THRESHOLD: usize = 1024 * 1024; // 1 MiB
const PARALLEL_CHUNK: usize = 256 * 1024; // 256 KiB (multiple of 4)

/// Derives LCG initial state from a 4-byte ASCII key (NKPI container variant).
#[inline]
pub fn seed_from_key(key: &str) -> u32 {
    let k = key.as_bytes();
    assert!(k.len() >= 4, "LCG key must be at least 4 ASCII bytes");
    let k0 = u32::from(k[0]);
    let k1 = u32::from(k[1]);
    let k2 = u32::from(k[2]);
    let k3 = u32::from(k[3]);
    let inner = k2.wrapping_add(0x1C1u32.wrapping_mul(k1));
    let inner = k3.wrapping_add(0x1C1u32.wrapping_mul(inner));
    0x7682_6701u32
        .wrapping_mul(k0)
        .wrapping_add(0x1C1u32.wrapping_mul(inner))
}

/// Derives LCG initial state from a 4-byte ASCII key (segmented-protected PVF variant).
#[inline]
pub fn seed_from_key_alt(key: &str) -> u32 {
    let k = key.as_bytes();
    assert!(k.len() >= 4, "LCG key must be at least 4 ASCII bytes");
    let st = u32::from(k[1]);
    let st = st.wrapping_mul(0x393).wrapping_add(u32::from(k[2]));
    let st = st.wrapping_mul(0x393).wrapping_add(u32::from(k[3]));
    st.wrapping_mul(0x393)
        .wrapping_add(u32::from(k[0]).wrapping_mul(0x339E_9711))
}

/// Computes `(mul, add)` such that advancing `s -> s * 0x343FD + constant` `steps` times
/// equals `s.wrapping_mul(mul).wrapping_add(add)`.
#[inline]
pub fn lcg_jump(constant: u32, mut steps: u64) -> (u32, u32) {
    let mut acc_mul: u32 = 1;
    let mut acc_add: u32 = 0;
    let mut cur_mul: u32 = LCG_MUL;
    let mut cur_add: u32 = constant;

    while steps > 0 {
        if (steps & 1) != 0 {
            acc_mul = acc_mul.wrapping_mul(cur_mul);
            acc_add = acc_add.wrapping_mul(cur_mul).wrapping_add(cur_add);
        }
        cur_add = cur_add.wrapping_mul(cur_mul).wrapping_add(cur_add);
        cur_mul = cur_mul.wrapping_mul(cur_mul);
        steps >>= 1;
    }
    (acc_mul, acc_add)
}

#[inline]
pub fn apply_jump(state: u32, mul: u32, add: u32) -> u32 {
    state.wrapping_mul(mul).wrapping_add(add)
}

/// Sequential LCG XOR transform.
pub fn core_sequential(buf: &mut [u8], constant: u32, mut state: u32) -> u32 {
    let quad = buf.len() >> 2;
    for i in 0..quad {
        let t1 = state.wrapping_mul(LCG_MUL).wrapping_add(constant);
        state = t1.wrapping_mul(LCG_MUL).wrapping_add(constant);
        let xk = ((state >> 16) & 0xFFFF).wrapping_add(t1 & 0xFFFF_0000);
        let off = i * 4;
        let word = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap());
        buf[off..off + 4].copy_from_slice(&(word ^ xk).to_le_bytes());
    }

    let tail_start = quad << 2;
    let tail = buf.len() - tail_start;
    if tail > 0 {
        let t1 = state.wrapping_mul(LCG_MUL).wrapping_add(constant);
        let t2 = t1.wrapping_mul(LCG_MUL).wrapping_add(constant);
        let fk = (t1 & 0xFFFF_0000).wrapping_add((t2 >> 16) & 0xFFFF);
        let kb = fk.to_le_bytes();
        for i in 0..tail {
            buf[tail_start + i] ^= kb[i];
        }
    }
    state
}

thread_local! {
    static SERIAL_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A lazy initializer may hold a gate that other pool workers need. Nested
/// Rayon work could then steal a task waiting on that very gate. Limit the
/// scheduling change to reads under the gate, including non-worker callers.
pub(super) fn serial_read<T>(read: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SERIAL_READ.set(self.0);
        }
    }
    let _restore = Restore(SERIAL_READ.replace(true));
    read()
}

/// Core LCG XOR stream transform (in-place). Uses jump-ahead `rayon` chunking for buffers >= 1 MiB.
pub fn core(buf: &mut [u8], constant: u32, state: u32) -> u32 {
    if buf.len() < PARALLEL_THRESHOLD || SERIAL_READ.get() {
        return core_sequential(buf, constant, state);
    }
    let total_words = (buf.len() >> 2) as u64;
    let (end_mul, end_add) = lcg_jump(constant, total_words * 2);
    let final_state = apply_jump(state, end_mul, end_add);

    let steps_per_chunk = ((PARALLEL_CHUNK >> 2) * 2) as u64;
    buf.par_chunks_mut(PARALLEL_CHUNK)
        .enumerate()
        .for_each(|(chunk_idx, slice)| {
            let (m, a) = lcg_jump(constant, (chunk_idx as u64) * steps_per_chunk);
            let chunk_state = apply_jump(state, m, a);
            core_sequential(slice, constant, chunk_state);
        });

    final_state
}

#[inline]
pub fn decrypt(key: &str, buf: &mut [u8]) {
    core(buf, MAGIC_MAIN, seed_from_key(key));
}

#[inline]
pub fn decrypt2(key: &str, buf: &mut [u8]) {
    core(buf, MAGIC_ALT, seed_from_key(key));
}

#[inline]
pub fn transform(data: &[u8], constant: u32, state: u32) -> Vec<u8> {
    let mut buf = data.to_vec();
    core(&mut buf, constant, state);
    buf
}

/// S4A21 header guard: XORs bytes `[24..28)` with `0x55`.
#[inline]
pub fn decrypt_guard(buf: &mut [u8]) {
    if buf.len() < 28 {
        return;
    }
    for b in &mut buf[24..28] {
        *b ^= 0x55;
    }
}

#[derive(Clone, Copy)]
enum InflateMode<'a> {
    SizeHint,
    Bounded(Option<&'a dyn Fn() -> bool>),
    Complete,
}

fn inflate_stream_into(
    input: &[u8],
    zlib_header: bool,
    expected_size: usize,
    mode: InflateMode<'_>,
    decomp: &mut Decompress,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    decomp.reset(zlib_header);
    out.clear();
    let bounded = !matches!(mode, InflateMode::SizeHint);
    let initial_cap = if bounded || expected_size > 0 {
        expected_size
    } else {
        (input.len().saturating_mul(6)).saturating_add(65536)
    };
    let target_cap = initial_cap
        .min(64 * 1024 * 1024)
        .min(input.len().saturating_mul(32).saturating_add(65_536));
    if out.capacity() < target_cap {
        out.reserve(target_cap - out.len());
    }
    let mut in_pos = 0usize;

    loop {
        if out.len() == out.capacity() {
            let grow = if bounded {
                expected_size
                    .saturating_sub(out.len())
                    .clamp(4096, 256 * 1024)
            } else {
                out.len().clamp(65536, 4 * 1024 * 1024)
            };
            out.reserve(grow);
        }
        // A single large string table can otherwise occupy the decoder for
        // an entire cancellation interval. Retain the stream and output buffer;
        // only limit the compressed input offered per call for cancellable reads.
        let mut remaining = &input[in_pos..];
        if let InflateMode::Bounded(Some(active)) = mode {
            if !active() {
                out.clear();
                return Err("已取消解压".into());
            }
            remaining = &remaining[..remaining.len().min(32 * 1024)];
        }
        let before_in = decomp.total_in();
        let before_out = decomp.total_out();
        let status = decomp
            .decompress_vec(remaining, out, FlushDecompress::None)
            .map_err(|e| format!("zlib inflate 失败: {e}"))?;
        let consumed = (decomp.total_in() - before_in) as usize;
        let produced = (decomp.total_out() - before_out) as usize;
        in_pos += consumed;
        if bounded && out.len() > expected_size {
            return Err("解压长度超过声明的分组大小".into());
        }
        match status {
            Status::StreamEnd => break,
            Status::Ok | Status::BufError => {
                if consumed == 0 && produced == 0 {
                    if !matches!(mode, InflateMode::Complete) && in_pos >= input.len() {
                        break;
                    }
                    return Err("inflate 停滞（数据损坏或格式不支持）".into());
                }
            }
        }
    }
    Ok(())
}

fn inflate_stream(
    input: &[u8],
    zlib_header: bool,
    expected_size: usize,
    mode: InflateMode<'_>,
) -> Result<Vec<u8>, String> {
    let mut decomp = Decompress::new(zlib_header);
    let mut out = Vec::new();
    inflate_stream_into(
        input,
        zlib_header,
        expected_size,
        mode,
        &mut decomp,
        &mut out,
    )?;
    Ok(out)
}

/// Inflates into reusable state and stops if the stream exceeds the declared
/// size. The caller checks that the decoded length matches.
pub fn zlib_decompress_into(
    data: &[u8],
    expected_size: usize,
    decomp: &mut Decompress,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    zlib_decompress_into_while(data, expected_size, decomp, out, None)
}

pub(super) fn zlib_decompress_into_while(
    data: &[u8],
    expected_size: usize,
    decomp: &mut Decompress,
    out: &mut Vec<u8>,
    active: Option<&dyn Fn() -> bool>,
) -> Result<(), String> {
    if data.len() < 6 {
        return Err("压缩数据长度不足".into());
    }
    if data[0] != 0x78 {
        return Err(format!("无效的 zlib 头: 0x{:02X}", data[0]));
    }
    inflate_stream_into(
        &data[2..],
        false,
        expected_size,
        InflateMode::Bounded(active),
        decomp,
        out,
    )
}

/// Decompresses a zlib-framed (`0x78 ...`) stream with checksum verification into reusable state.
pub fn zlib_decompress_checked_into(
    data: &[u8],
    expected_size: usize,
    decomp: &mut Decompress,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    if data.len() < 6 {
        return Err("压缩数据长度不足".into());
    }
    if data[0] != 0x78 {
        return Err(format!("无效的 zlib 头: 0x{:02X}", data[0]));
    }
    if inflate_stream_into(
        data,
        true,
        expected_size,
        InflateMode::Complete,
        decomp,
        out,
    )
    .is_ok()
    {
        return Ok(());
    }
    inflate_stream_into(
        &data[2..],
        false,
        expected_size,
        InflateMode::Complete,
        decomp,
        out,
    )
}

/// Streams a zlib-framed (`0x78 ...`) payload through fixed-size `chunk_size` slices without
/// allocating the full uncompressed buffer in memory.
pub fn zlib_decompress_stream_chunks(
    data: &[u8],
    chunk_size: usize,
    mut on_chunk: impl FnMut(&[u8]) -> Result<(), String>,
) -> Result<usize, String> {
    if data.len() < 6 {
        return Err("压缩数据长度不足".into());
    }
    if data[0] != 0x78 {
        return Err(format!("无效的 zlib 头: 0x{:02X}", data[0]));
    }
    let input = &data[2..];
    let mut decomp = Decompress::new(false);
    let mut buf = vec![0u8; chunk_size.max(4096)];
    let mut filled = 0usize;
    let mut in_pos = 0usize;
    let mut total = 0usize;

    loop {
        let before_in = decomp.total_in();
        let before_out = decomp.total_out();
        let status = decomp
            .decompress(&input[in_pos..], &mut buf[filled..], FlushDecompress::None)
            .map_err(|e| format!("zlib inflate 失败: {e}"))?;
        let consumed = (decomp.total_in() - before_in) as usize;
        let produced = (decomp.total_out() - before_out) as usize;
        in_pos += consumed;
        filled += produced;
        total = total.saturating_add(produced);

        if filled == buf.len() {
            on_chunk(&buf[..filled])?;
            filled = 0;
        }
        match status {
            Status::StreamEnd => break,
            Status::Ok | Status::BufError => {
                if consumed == 0 && produced == 0 {
                    if in_pos >= input.len() {
                        break;
                    }
                    return Err("inflate 停滞（数据损坏或格式不支持）".into());
                }
            }
        }
    }
    if filled > 0 {
        on_chunk(&buf[..filled])?;
    }
    Ok(total)
}

/// Decompresses a zlib-framed (`0x78 ...`) stream using raw inflate on `data[2..]`.
pub fn zlib_decompress(data: &[u8], expected_size: usize) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("压缩数据长度不足".into());
    }
    if data[0] != 0x78 {
        return Err(format!("无效的 zlib 头: 0x{:02X}", data[0]));
    }
    inflate_stream(&data[2..], false, expected_size, InflateMode::SizeHint)
}

/// Verifies standard zlib header + Adler-32 checksum first, falling back to raw inflate if needed.
pub fn zlib_decompress_checked(data: &[u8], expected_size: usize) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("压缩数据长度不足".into());
    }
    if data[0] != 0x78 {
        return Err(format!("无效的 zlib 头: 0x{:02X}", data[0]));
    }
    match inflate_stream(data, true, expected_size, InflateMode::Complete) {
        Ok(v) => Ok(v),
        Err(_) => inflate_stream(&data[2..], false, expected_size, InflateMode::Complete),
    }
}

#[cfg(test)]
pub(super) fn serial_read_active() -> bool {
    SERIAL_READ.get()
}

#[test]
fn interrupted_inflate_drops_partial_data_and_can_reuse_decoder() {
    use flate2::{Compression, write::ZlibEncoder};
    use std::{cell::Cell, io::Write};
    let raw = b"abc123".repeat(40_000);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::none());
    encoder.write_all(&raw).unwrap();
    let data = encoder.finish().unwrap();
    let mut decoder = Decompress::new(true);
    let mut out = Vec::new();
    let calls = Cell::new(0);
    let active = || {
        calls.set(calls.get() + 1);
        calls.get() < 3
    };
    assert!(
        zlib_decompress_into_while(&data, raw.len(), &mut decoder, &mut out, Some(&active))
            .is_err()
    );
    assert_eq!(calls.get(), 3);
    assert!(out.is_empty());
    zlib_decompress_into_while(&data, raw.len(), &mut decoder, &mut out, Some(&|| true)).unwrap();
    assert_eq!(out, raw);
    assert!(
        zlib_decompress_into_while(&data, raw.len() - 1, &mut decoder, &mut out, Some(&|| true))
            .is_err()
    );
}

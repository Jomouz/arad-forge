// SPDX-License-Identifier: GPL-3.0-only
//! Pure text display utilities: CJK-aware soft wrapping, ellipsis truncation,
//! compact counts, and on-demand single-row hex formatting.

use std::fmt::Write;

/// Inserts soft `\n` breaks inside long whitespace-free runs (GUIDs, paths) so narrow
/// inspector panes wrap cleanly. CJK characters (>= U+2E80) count as 2 display units.
pub fn soft_wrap(s: &str, max_units: usize) -> String {
    let limit = max_units.max(4);
    let mut out = String::with_capacity(s.len() + 16);
    let mut run: Vec<(char, usize)> = Vec::new();

    for (line_idx, raw_line) in s.split('\n').enumerate() {
        if line_idx > 0 {
            out.push('\n');
        }
        run.clear();
        for ch in raw_line.chars() {
            if ch.is_whitespace() {
                flush_wrap_run(&mut run, &mut out, limit);
                out.push(ch);
            } else {
                let units = if (ch as u32) >= 0x2E80 { 2 } else { 1 };
                run.push((ch, units));
            }
        }
        flush_wrap_run(&mut run, &mut out, limit);
    }

    out
}

fn flush_wrap_run(run: &mut Vec<(char, usize)>, out: &mut String, limit: usize) {
    if run.is_empty() {
        return;
    }
    let total: usize = run.iter().map(|&(_, u)| u).sum();
    if total <= limit {
        for &(c, _) in run.iter() {
            out.push(c);
        }
        run.clear();
        return;
    }
    let mut idx = 0usize;
    while idx < run.len() {
        if idx > 0 {
            out.push('\n');
        }
        let mut acc = 0usize;
        let mut end = idx;
        while end < run.len() && (end == idx || acc + run[end].1 <= limit) {
            acc += run[end].1;
            end += 1;
        }
        if end < run.len() {
            let mut back_units = 0usize;
            let mut preferred = None;
            let mut j = end;
            while j > idx + 1 && back_units <= 8 {
                let prev = run[j - 1].0;
                if matches!(prev, '/' | '\\' | '_' | '-') {
                    preferred = Some(j);
                    break;
                }
                back_units += run[j - 1].1;
                j -= 1;
            }
            if let Some(p) = preferred {
                end = p;
            }
        }
        for &(c, _) in &run[idx..end] {
            out.push(c);
        }
        idx = end;
    }
    run.clear();
}

/// Truncates a potentially multi-line string to a single trimmed line of at most `max_chars`
/// Unicode scalar values, appending `…` if truncated or if trailing lines were omitted.
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let first_line = s.lines().next().unwrap_or(s).trim();
    let count = first_line.chars().count();
    if count <= max_chars {
        if s.contains('\n') {
            format!("{first_line}…")
        } else {
            first_line.to_owned()
        }
    } else {
        let mut out: String = first_line.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

/// Formats an item count compactly (`999`, `1.2k`, `12k`).
pub fn format_count(n: usize) -> String {
    if n >= 10_000 {
        format!("{}k", n / 1000)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

/// Number of 16-byte rows needed to display `byte_len` bytes.
#[inline]
pub fn hex_row_count(byte_len: usize) -> usize {
    if byte_len == 0 {
        1
    } else {
        byte_len.div_ceil(16)
    }
}

/// Formats row `row` (16 bytes per row) as `OFFSET    00 01 ... 0F  |ASCII|`.
pub fn hex_line(bytes: &[u8], row: usize, base_offset: u64) -> String {
    if bytes.is_empty() {
        return "(空文件)".to_owned();
    }
    let start = row.saturating_mul(16);
    if start >= bytes.len() {
        return String::new();
    }
    let chunk = &bytes[start..(start + 16).min(bytes.len())];
    let addr = base_offset.saturating_add(start as u64);

    let mut out = String::with_capacity(78);
    let _ = write!(out, "{addr:08X}  ");
    for i in 0..16 {
        if i == 8 {
            out.push(' ');
        }
        if let Some(&b) = chunk.get(i) {
            let _ = write!(out, "{b:02X} ");
        } else {
            out.push_str("   ");
        }
    }
    out.push_str(" |");
    for &b in chunk {
        if b.is_ascii_graphic() || b == b' ' {
            out.push(b as char);
        } else {
            out.push('.');
        }
    }
    for _ in chunk.len()..16 {
        out.push(' ');
    }
    out.push('|');
    out
}

/// Encodes raw bytes into standard RFC 4648 Base64 without external dependencies.
pub fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

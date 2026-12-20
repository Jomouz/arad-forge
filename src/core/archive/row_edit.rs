// SPDX-License-Identifier: GPL-3.0-only
//! Shared directory-row editing helpers (Fenwick-tree slot tracking, path segment validation,
//! and bulk-insert specifications) used across archive formats.

/// Fenwick tree tracking surviving directory row positions for O(k log n) batch removals
/// and reverse-order restorations.
pub(crate) struct DirectorySlots(Vec<usize>);

impl DirectorySlots {
    pub(crate) fn full(len: usize) -> Self {
        Self((0..=len).map(usize::isolate_lowest_one).collect())
    }

    pub(crate) fn remove(&mut self, slot: usize) -> usize {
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

    pub(crate) fn take_rank(&mut self, mut rank: usize) -> usize {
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

/// Specification for inserting a brand-new entry into an NKPI / Protected archive.
pub(crate) struct NewEntrySpec<'a> {
    pub path: &'a str,
    pub bytes: &'a [u8],
    pub data_type: Option<u32>,
}

/// Metadata returned for each entry inserted by `insert_new_files`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InsertedEntry {
    pub data_type: u32,
    pub pool_w_len_after: usize,
}

/// Validates a normalized relative archive path (`/`-separated, no leading/trailing slashes).
/// Rejects empty paths, NUL bytes, and any segment that is empty, `.`, `..`, or padded with whitespace.
pub(crate) fn validate_rel_path_segments(norm: &str) -> Result<(), String> {
    if norm.is_empty() || norm.trim() != norm || norm.contains('\0') {
        return Err(format!("无效的封包相对路径: {norm:?}"));
    }
    for seg in norm.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.trim() != seg {
            return Err(format!("无效的封包相对路径: {norm:?}"));
        }
    }
    Ok(())
}

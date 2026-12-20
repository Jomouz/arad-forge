// SPDX-License-Identifier: GPL-3.0-only
//! Unified, line-numbered diff. Keep line endings in the comparison so adding a
//! final newline is a real edit, but normalize the platform's newline convention.

use super::worker::Progress;

pub(super) const MAX_TEXT: usize = 1024 * 1024;
pub(super) const MAX_LINES: usize = 12_000;
const MAX_LINE: usize = 4096;
// Only the reachable diagonals are stored: <= 2.1 MiB even at the limit.
const MAX_EDITS: usize = 1024;

#[derive(Debug)]
pub(crate) struct Line {
    pub old: Option<usize>,
    pub new: Option<usize>,
    pub text: String,
}

#[derive(Default, Debug)]
pub(crate) struct Diff {
    pub lines: Vec<Line>,
    pub hunks: Vec<usize>,
    pub added: usize,
    pub removed: usize,
    pub coarse: bool,
    pub missing_old: bool,
    pub missing_new: bool,
}

fn normalize(text: String) -> Result<String, String> {
    if text.len() > MAX_TEXT {
        return Err("解码文本超过 1 MiB，未生成行差异".into());
    }
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err("含二进制控制字符，无法逐行对比".into());
    }
    let text = if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    };
    for (index, line) in text.lines().enumerate() {
        if index >= MAX_LINES || line.len() > MAX_LINE {
            return Err("文本超过 12,000 行或单行超过 4 KiB，未生成行差异".into());
        }
    }
    Ok(text)
}

// Myers shortest edit path. At distance d, slot j represents diagonal 2*j-d.
// Resolve ties identically during the forward pass and backtracking.
fn from_above(prev: &[u32], j: usize) -> bool {
    j == 0 || (j < prev.len() && prev[j - 1] < prev[j])
}

fn matches(
    old: &[&str],
    new: &[&str],
    progress: &Progress,
) -> Result<Option<Vec<(usize, usize)>>, String> {
    if old.is_empty() || new.is_empty() {
        return Ok(Some(Vec::new()));
    }
    if old.len().abs_diff(new.len()) > MAX_EDITS {
        return Ok(None);
    }
    let mut trace: Vec<Vec<u32>> = Vec::new();
    for d in 0..=MAX_EDITS {
        progress.check()?;
        let mut frontier = Vec::with_capacity(d + 1);
        for j in 0..=d {
            let mut x = if d == 0 {
                0
            } else {
                let prev = &trace[d - 1];
                if from_above(prev, j) {
                    prev[j]
                } else {
                    prev[j - 1] + 1
                }
            } as usize;
            let mut y = x + d - 2 * j;
            while x < old.len() && y < new.len() && old[x] == new[y] {
                x += 1;
                y += 1;
            }
            frontier.push(x as u32);
            if x == old.len() && y == new.len() {
                let mut anchors = Vec::new();
                let mut slot = j;
                for prev in trace.iter().rev() {
                    let insert = from_above(prev, slot);
                    slot -= usize::from(!insert);
                    let start = prev[slot] as usize + usize::from(!insert);
                    while x > start {
                        x -= 1;
                        y -= 1;
                        anchors.push((x, y));
                    }
                    if insert {
                        y -= 1;
                    } else {
                        x -= 1;
                    }
                }
                anchors.extend((0..x).rev().map(|i| (i, i)));
                anchors.reverse();
                return Ok(Some(anchors));
            }
        }
        trace.push(frontier);
    }
    Ok(None)
}

pub(crate) fn compare_texts(old: String, new: String) -> Result<Diff, String> {
    compare(old, new, &Progress::default())
}

pub(super) fn compare(old: String, new: String, progress: &Progress) -> Result<Diff, String> {
    progress.check()?;
    let old = normalize(old)?;
    let new = normalize(new)?;
    let a: Vec<_> = old.split_inclusive('\n').collect();
    let b: Vec<_> = new.split_inclusive('\n').collect();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let middle = matches(
        &a[prefix..a.len() - suffix],
        &b[prefix..b.len() - suffix],
        progress,
    )?;
    let mut diff = Diff {
        coarse: middle.is_none(),
        ..Diff::default()
    };
    // For highly dissimilar texts replace only the unmatched middle, explicitly
    // marked as coarse in the UI. This still reproduces both sides exactly.
    let anchors = (0..prefix)
        .map(|i| (i, i))
        .chain(
            middle
                .into_iter()
                .flatten()
                .map(|(x, y)| (x + prefix, y + prefix)),
        )
        .chain((0..=suffix).map(|i| (a.len() - suffix + i, b.len() - suffix + i)));
    let (mut x, mut y) = (0, 0);
    for (i, j) in anchors {
        if x < i || y < j {
            diff.hunks.push(diff.lines.len());
        }
        while x < i {
            diff.lines.push(Line {
                old: Some(x + 1),
                new: None,
                text: a[x].into(),
            });
            diff.removed += 1;
            x += 1;
        }
        while y < j {
            diff.lines.push(Line {
                old: None,
                new: Some(y + 1),
                text: b[y].into(),
            });
            diff.added += 1;
            y += 1;
        }
        if i < a.len() {
            diff.lines.push(Line {
                old: Some(i + 1),
                new: Some(j + 1),
                text: a[i].into(),
            });
            x += 1;
            y += 1;
        }
    }
    Ok(diff)
}

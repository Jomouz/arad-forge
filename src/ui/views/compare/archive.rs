// SPDX-License-Identifier: GPL-3.0-only
//! Byte comparison in archive namespace (not a comparison of encrypted blocks,
//! timestamps, checksums or transitive string references). Decode on selection.

use super::{
    lines::MAX_TEXT,
    worker::{Format, Progress},
};
use crate::core::{
    archive::{
        DecompileMode, Rendered, Source, looks_like_plain_text,
        nkpi::decompiler::{is_nkpi_script, split_token_stream},
        render_plain_text_while,
    },
    text::mixed::TextCodec,
};
use std::{
    fs::File,
    io::Read,
    ops::Range,
    path::Path,
    sync::{RwLock, atomic::Ordering},
};

const MAX_ENTRY: usize = 16 * 1024 * 1024;
const MAX_SCRIPT: usize = 64 * 1024;
const MAX_ROWS: usize = 500_000;
const MAX_NAMES: usize = 48 * 1024 * 1024;
const BINARY: &str = "二进制条目，无法显示逐行差异";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Added,
    Deleted,
    Changed,
    Unverified,
}

impl Kind {
    pub const ALL: [Self; 4] = [Self::Added, Self::Deleted, Self::Changed, Self::Unverified];
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "新增",
            Self::Deleted => "删除",
            Self::Changed => "更改",
            Self::Unverified => "未核验",
        }
    }
}

struct Row {
    path: Range<usize>,
    kind: Kind,
}

// A packed path arena avoids hundreds of thousands of allocations/frees when
// the sheet closes. Only offsets participate in the worker-side sort.
#[derive(Default)]
pub(super) struct Report {
    paths: String,
    rows: Vec<Row>,
    pending_table: bool,
    pub counts: [usize; 4],
    pub omitted: usize,
}

impl Report {
    // A successful save can materialize stringtable.bin in place without a
    // history step. Never wait on an in-progress save from the UI thread.
    pub fn table_finalized(&self, current: &RwLock<Source>) -> bool {
        self.pending_table
            && current.try_read().is_ok_and(
                |source| matches!(&*source, Source::Classic(pack) if !pack.strtable.updated),
            )
    }

    fn push(&mut self, path: &str, kind: Kind) {
        if self.rows.len() == MAX_ROWS
            || self.paths.len() + path.len() > MAX_NAMES
            || path.len() > 4096
        {
            self.omitted += 1;
            return;
        }
        let start = self.paths.len();
        self.paths.push_str(path);
        self.rows.push(Row {
            path: start..self.paths.len(),
            kind,
        });
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn row(&self, i: usize) -> (&str, Kind) {
        let row = &self.rows[i];
        (&self.paths[row.path.clone()], row.kind)
    }
    fn finish(&mut self) {
        let paths = &self.paths;
        self.rows
            .sort_unstable_by(|a, b| paths[a.path.clone()].cmp(&paths[b.path.clone()]));
        // The public read API resolves one entry per normalized path, even for
        // older archives containing duplicate directory records.
        self.rows
            .dedup_by(|a, b| paths[a.path.clone()] == paths[b.path.clone()]);
        for row in &self.rows {
            self.counts[row.kind as usize] += 1;
        }
    }
}

fn path_at(source: &Source, i: usize) -> Option<String> {
    Some(match source {
        Source::Classic(pack) => pack.files.get(i)?.normalized_key(),
        Source::Legacy(pack) => pack.entries.get(i)?.path_lower.clone(),
        Source::Nkpi(pack) => pack.path_at(i)?,
        Source::Protected(pack) => pack.path_at(i)?,
        Source::Npk(_) => return None,
    })
}

// Skip shadowed records before reading payloads or charging the report budget.
// Classic indexed path traversal uses file order only when duplicate keys exist.
fn shadowed(source: &Source, i: usize, path: &str) -> bool {
    match source {
        Source::Classic(pack) => {
            pack.index.len() != pack.files.len() && pack.get_file_index(path) != Some(i)
        }
        Source::Legacy(pack) => pack
            .find(path)
            .is_some_and(|entry| !std::ptr::eq(entry, &pack.entries[i])),
        Source::Nkpi(pack) => pack.find(path).is_some_and(|entry| entry.index != i),
        Source::Protected(pack) => pack.find_row(path).is_some_and(|row| row != i),
        _ => false,
    }
}

fn read_payload(source: &Source, path: &str) -> Result<Vec<u8>, &'static str> {
    match source {
        Source::Nkpi(pack) => {
            // Even a tiny unedited entry reads and inflates the entire solid group.
            // Reuse the entry lookup for read_data rather than resolving the path twice.
            let entry = pack.find(path).ok_or("条目不存在")?;
            let group = entry.chunk_index;
            if entry.data_size != 0
                && let Some(&(end, size)) = pack.groups.get(group)
            {
                let start = if group == 0 {
                    0
                } else {
                    pack.groups[group - 1].0
                };
                if (size > MAX_ENTRY || end.saturating_sub(start) > MAX_ENTRY)
                    && !pack.is_modified(path)
                {
                    return Err("NKPI 压缩分组超过 16 MiB，未读取条目");
                }
            }
            Ok(pack.read_data(entry))
        }
        Source::Protected(pack) => {
            let rec = pack.find(path).ok_or("条目不存在")?;
            let group = rec.group_index as usize;
            if rec.data_size != 0
                && let Some(&(end, size)) = pack.groups.get(group)
            {
                let start = if group == 0 {
                    0
                } else {
                    pack.groups[group - 1].0
                };
                if (size as usize > MAX_ENTRY || (end.saturating_sub(start) as usize) > MAX_ENTRY)
                    && !pack.is_modified(path)
                {
                    return Err("分段保护型 PVF 压缩分组超过 16 MiB，未读取条目");
                }
            }
            Ok(pack.read_by_path(path))
        }
        _ => Ok(source.read_file(path)),
    }
}

pub(super) fn scan(
    base: &Source,
    current: &RwLock<Source>,
    p: &Progress,
) -> Result<Report, String> {
    let count = {
        let source = p.lock(current)?;
        if matches!(*source, Source::Npk(_)) || matches!(base, Source::Npk(_)) {
            return Err("仅支持 PVF 封包".into());
        }
        source.file_count()
    };
    p.total.store(count + base.file_count(), Ordering::Relaxed);
    let mut report = Report::default();
    // Directory order has good locality for compressed groups. No copy of the
    // full path index, and no session lock across entries, sorts or baseline I/O.
    base.try_for_each_indexed_path(|i, path| -> Result<(), String> {
        p.done.store(i, Ordering::Relaxed);
        p.check()?;
        if shadowed(base, i, path) {
            return Ok(());
        }
        let Some(old_len) = base.entry_size(path) else {
            report.push(path, Kind::Unverified);
            return Ok(());
        };
        let source = p.lock(current)?;
        let kind = match source.entry_size(path) {
            None => Kind::Deleted,
            // Compiling a script may append strings serialized only on save.
            // The old stringtable.bin bytes would be a misleading equality.
            Some(_)
                if path == "stringtable.bin"
                    && matches!(&*source, Source::Classic(pack) if pack.strtable.updated) =>
            {
                report.pending_table = true;
                Kind::Unverified
            }
            Some(len) if len != old_len => Kind::Changed,
            Some(0) => return Ok(()),
            Some(len) if len > MAX_ENTRY => Kind::Unverified,
            Some(len) => {
                let new = read_payload(&source, path);
                drop(source);
                p.check()?;
                if let Ok(new) = new
                    && new.len() == len
                    && let Ok(old) = read_payload(base, path)
                    && old.len() == len
                {
                    if new == old {
                        return Ok(());
                    }
                    Kind::Changed
                } else {
                    Kind::Unverified
                }
            }
        };
        report.push(path, kind);
        Ok(())
    })?;
    for i in 0..count {
        p.done.store(base.file_count() + i, Ordering::Relaxed);
        let source = p.lock(current)?;
        let path = path_at(&source, i).ok_or("封包目录已变化，请重新对比")?;
        if shadowed(&source, i, &path) {
            continue;
        }
        drop(source);
        if base.entry_size(&path).is_none() {
            report.push(&path, Kind::Added);
        }
    }
    p.check()?;
    report.finish();
    p.done.store(count + base.file_count(), Ordering::Relaxed);
    Ok(report)
}

fn plain(path: &str, bytes: &[u8], codec: TextCodec, p: &Progress) -> Result<String, String> {
    if bytes.is_empty() {
        return Ok(String::new());
    }
    if !looks_like_plain_text(bytes) {
        if path.ends_with(".ani")
            && let Some(text) = crate::core::media::ani::decode_binary_ani(bytes)
        {
            return Ok(text);
        }
        return Err(BINARY.into());
    }
    let rendered =
        render_plain_text_while(path, bytes, codec, || p.check().is_ok()).ok_or("已取消对比")?;
    text(rendered)
}

fn text(rendered: Rendered) -> Result<String, String> {
    match rendered {
        Rendered::Text { text, .. } | Rendered::Script { text, .. } => Ok(text),
        Rendered::Empty => Ok(String::new()),
        Rendered::TooLarge(message) => Err(message),
        Rendered::Hex => Err(BINARY.into()),
    }
}

enum Content {
    Plain(Vec<u8>, TextCodec),
    Rendered(String),
}

// Bound repeated references before the shared decompiler allocates its output.
// Also cap structural nesting work on untrusted token streams.
fn check_script(source: &Source, bytes: &[u8], format: Format, p: &Progress) -> Result<(), String> {
    if bytes.len() > MAX_SCRIPT {
        return Err("编译脚本超过 64 KiB，未反编译".into());
    }
    // NKPI's split_token_stream treats aligned data as headerless, even when
    // its first (unknown) token happens to start with the magic bytes.
    let classic = matches!(source, Source::Classic(_));
    let mut rest = if classic {
        bytes.strip_prefix(&[0xb0, 0xd0]).unwrap_or(bytes)
    } else {
        split_token_stream(bytes).ok_or(BINARY)?.1.as_flattened()
    };
    let mut expanded = 0;
    let mut sections = 0;
    let mut prev = 0;
    while rest.len() >= 5 {
        p.check()?;
        let op = rest[0];
        // Structured rendering resolves op 9 using the next token's value.
        // Only a complete 9/10 pair is accounted for by the op 10 budget.
        if classic && op == 9 && (rest.len() < 10 || rest[5] != 10) {
            return Err("脚本字符串链接不完整，未反编译".into());
        }
        let width = if classic && rest.starts_with(&[11, 7]) && rest.len() >= 6 {
            6
        } else if !classic && op == 9 {
            if rest.len() < 10 || rest[5] != 9 {
                return Err("脚本 64 位整数令牌不完整，未反编译".into());
            }
            10
        } else {
            5
        };
        let value = i32::from_le_bytes(rest[width - 4..width].try_into().unwrap());
        match source {
            Source::Classic(pack) if (5..=11).contains(&op) && op != 9 => {
                let s = pack.strtable.get_str(value).unwrap_or_default();
                expanded += s.len();
                if op == 10 {
                    if expanded > MAX_TEXT {
                        return Err("脚本展开过长，未反编译".into());
                    }
                    expanded += pack.strview.get_str_text(prev, s).len();
                }
                sections += usize::from(op == 5);
            }
            Source::Nkpi(_) | Source::Protected(_) if matches!(op, 3..=8 | 10) => {
                let resolved = match source {
                    Source::Nkpi(pack) => pack.resolve_string(value),
                    Source::Protected(pack) => pack.resolve_string(value),
                    _ => unreachable!(),
                };
                expanded += resolved.len();
                if op == 8 && format.links && format.mode == DecompileMode::Structured {
                    if expanded > MAX_TEXT {
                        return Err("脚本展开过长，未反编译".into());
                    }
                    let link_len = match source {
                        Source::Nkpi(pack) => pack.get_string_link_text(prev, &resolved).len(),
                        Source::Protected(pack) => pack
                            .lookup_string_link(prev, &resolved)
                            .map_or(0, |s| s.len()),
                        _ => 0,
                    };
                    expanded += link_len;
                }
                sections += usize::from(op <= 4);
            }
            _ => {}
        }
        if expanded > MAX_TEXT || sections > 512 {
            return Err("脚本展开过长或分节过多，未反编译".into());
        }
        prev = value;
        rest = &rest[width..];
    }
    Ok(())
}

fn read(
    source: &Source,
    path: &str,
    format: Format,
    p: &Progress,
) -> Result<Option<Content>, String> {
    let Some(len) = source.entry_size(path) else {
        return Ok(None);
    };
    if len > MAX_TEXT {
        return Err("条目超过 1 MiB，未生成行差异".into());
    }
    if path == "stringtable.bin" {
        return Err(BINARY.into());
    }
    let bytes = read_payload(source, path)?;
    if bytes.len() != len {
        return Err("条目读取不完整，无法对比".into());
    }
    if matches!(source, Source::Legacy(_))
        || matches!(source, Source::Classic(_)) && !source.is_script_bytes(&bytes)
    {
        return Ok(Some(Content::Plain(bytes, source.text_codec())));
    }
    let data_type = match source {
        Source::Nkpi(pack) => pack.find(path).map(|e| e.data_type),
        Source::Protected(pack) => pack.find(path).map(|r| r.data_type as i32),
        _ => None,
    };
    if matches!(data_type, Some(2 | 4)) {
        return Err(BINARY.into());
    }
    if data_type == Some(0) && !is_nkpi_script(&bytes) {
        return Ok(Some(Content::Plain(bytes, source.text_codec())));
    }
    let wide = data_type == Some(3);
    if !wide {
        check_script(source, &bytes, format, p)?;
    }
    p.check()?;
    let rendered = source.render_bytes(path, &bytes, format.mode, format.links);
    Ok(Some(Content::Rendered(text(rendered)?)))
}

fn decode(content: Option<Content>, path: &str, p: &Progress) -> Result<Option<String>, String> {
    p.check()?;
    match content {
        Some(Content::Plain(bytes, codec)) => plain(path, &bytes, codec, p).map(Some),
        Some(Content::Rendered(text)) => Ok(Some(text)),
        None => Ok(None),
    }
}

pub(super) fn current_text(
    current: &RwLock<Source>,
    path: &str,
    format: Format,
    p: &Progress,
) -> Result<Option<String>, String> {
    let content = {
        let source = p.lock(current)?;
        // Contain a parser failure *inside* the guard so read-only preview cannot
        // poison the session mutex. Plain text decoding runs outside the guard.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            read(&source, path, format, p)
        }))
        .map_err(|_| "无法解析当前条目")??
    };
    decode(content, path, p)
}

pub(super) fn base_text(
    base: &Source,
    path: &str,
    format: Format,
    p: &Progress,
) -> Result<Option<String>, String> {
    p.check()?;
    decode(read(base, path, format, p)?, path, p)
}

pub(super) fn external_text(
    file: &Path,
    path: &str,
    current: &RwLock<Source>,
    p: &Progress,
) -> Result<String, String> {
    let file = File::open(file).map_err(|e| format!("打开文本失败：{e}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_TEXT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取文本失败：{e}"))?;
    if bytes.len() > MAX_TEXT {
        return Err("外部文本超过 1 MiB".into());
    }
    let codec = p.lock(current)?.text_codec();
    // Plain-text export preserves the original bytes. Let the same decoder
    // handle the BOM on both sides instead of removing it only from the file.
    plain(path, &bytes, codec, p)
}

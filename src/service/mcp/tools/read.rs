// SPDX-License-Identifier: GPL-3.0-only
//! Shared MCP and CLI file reads, section previews, annotations and string links.

use std::collections::HashSet;
use std::ops::Range;

use crate::core::archive::{DecompileMode, Rendered, Source};
use crate::core::catalog::dict::{extract_path_ext, get_prase_dic, normalize_rel_path};
use crate::core::catalog::normalize_tag;
use crate::core::script::structure::analyze as analyze_structure;
use crate::core::script::syntax::line_string_states;
use crate::core::text::JsonValue;
use crate::service::mcp::catalog_media::compact_tag_to_json;

use super::{McpHostContext, McpUiEffect, lst_code_of};

#[derive(Clone, Copy)]
enum ReadView {
    Mcp,
    Cli { max_bytes: Option<usize> },
}

pub(super) fn tool_read_file(
    args: &JsonValue,
    ctx: &mut McpHostContext<'_>,
) -> Result<JsonValue, String> {
    read_file(args, ctx, ReadView::Mcp)
}

/// Reads the same document and annotations as MCP, with CLI continuation information.
pub fn read_file_cli(
    args: &JsonValue,
    ctx: &mut McpHostContext<'_>,
    max_bytes: Option<usize>,
) -> Result<JsonValue, String> {
    read_file(args, ctx, ReadView::Cli { max_bytes })
}

fn read_file(
    args: &JsonValue,
    ctx: &mut McpHostContext<'_>,
    view: ReadView,
) -> Result<JsonValue, String> {
    let supports_nkpi_tokens = ctx.session.source_is_nkpi
        || ctx.session.source.as_ref().is_some_and(|src| {
            matches!(
                *src.read().unwrap_or_else(|e| e.into_inner()),
                crate::core::archive::Source::Protected(_)
            )
        });
    let mode = match args.get_str("decompile_mode").unwrap_or("structured") {
        "compatible" | "compat" => DecompileMode::Compatible,
        "structured" => DecompileMode::Structured,
        "nkpi_tokens" if supports_nkpi_tokens => DecompileMode::NkpiTokens,
        "nkpi_tokens" => return Err("nkpi_tokens 仅适用于 NKPI / 分段保护型 PVF 封包".into()),
        other => return Err(format!("未知 decompile_mode: {other}")),
    };
    let raw_links = args.get_bool("raw_links", true);
    let open_in_editor = args.get_bool("open_in_editor", false);
    let start_line = args.get_usize_clamped("start_line", 1, 1_000_000, 1);
    let max_lines = args.get_usize_clamped("max_lines", 1, 2000, 400);
    let sections: Vec<String> = match args.get("sections") {
        Some(JsonValue::Array(arr)) => arr
            .iter()
            .filter_map(JsonValue::as_str)
            .map(normalize_tag)
            .filter(|s| !s.is_empty())
            .collect(),
        Some(JsonValue::String(s)) => {
            let norm = normalize_tag(s);
            if norm.is_empty() {
                Vec::new()
            } else {
                vec![norm]
            }
        }
        _ => Vec::new(),
    };

    if mode == DecompileMode::NkpiTokens && !sections.is_empty() {
        return Err("nkpi_tokens 不能按 sections 读取，请改用 start_line/max_lines".into());
    }
    if let Some(paths_arr) = args.get("paths").and_then(JsonValue::as_array) {
        if paths_arr.is_empty() {
            return Err("`paths` 数组不能为空".into());
        }
        if paths_arr.len() > 15 {
            return Err("批量读取 `paths` 单次上限为 15 个文件".into());
        }
        let mut files = Vec::with_capacity(paths_arr.len());
        let mut seen_tags = HashSet::new();
        let mut shared_tag_annotations = Vec::new();
        let mut first_open_target: Option<(String, usize)> = None;
        for item in paths_arr {
            let p = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("`paths` 中每项必须是非空字符串路径")?;
            match read_single_file_json(
                p, mode, raw_links, start_line, max_lines, &sections, true, view, ctx,
            ) {
                Ok((obj, tags)) => {
                    if first_open_target.is_none()
                        && let Some(rp) = obj.get_str("path")
                    {
                        let l1 = obj
                            .get("start_line")
                            .and_then(JsonValue::as_usize)
                            .unwrap_or(start_line);
                        first_open_target = Some((rp.to_owned(), l1.saturating_sub(1)));
                    }
                    let ext = extract_path_ext(p).unwrap_or("").to_owned();
                    for (tag_key, tag_val) in tags {
                        if seen_tags.insert((ext.clone(), tag_key)) {
                            shared_tag_annotations.push(tag_val);
                        }
                    }
                    files.push(obj);
                }
                Err(err) => files.push(JsonValue::obj(vec![
                    ("path", JsonValue::String(normalize_rel_path(p))),
                    ("error", JsonValue::String(err)),
                ])),
            }
        }
        if open_in_editor && let Some((path, line0)) = first_open_target {
            ctx.effects.push(McpUiEffect::OpenFile { path, line0 });
        }
        let mut batch_resp = vec![
            ("count", JsonValue::Number(files.len() as f64)),
            ("files", JsonValue::Array(files)),
        ];
        if !shared_tag_annotations.is_empty() {
            batch_resp.push(("tag_annotations", JsonValue::Array(shared_tag_annotations)));
        }
        return Ok(JsonValue::obj(batch_resp));
    }

    let requested = args
        .get_str("path")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| ctx.session.selected_path.clone())
        .ok_or("未指定 `path`，且当前编辑器未选中任何文件")?;

    let (obj, _) = read_single_file_json(
        &requested, mode, raw_links, start_line, max_lines, &sections, false, view, ctx,
    )?;
    if open_in_editor && let Some(rp) = obj.get_str("path") {
        let l1 = obj
            .get("start_line")
            .and_then(JsonValue::as_usize)
            .unwrap_or(start_line);
        ctx.effects.push(McpUiEffect::OpenFile {
            path: rp.to_owned(),
            line0: l1.saturating_sub(1),
        });
    }
    Ok(obj)
}

#[allow(clippy::too_many_arguments)]
fn read_single_file_json(
    requested: &str,
    mode: DecompileMode,
    raw_links: bool,
    start_line: usize,
    max_lines: usize,
    sections: &[String],
    is_batch: bool,
    view: ReadView,
    ctx: &McpHostContext<'_>,
) -> Result<(JsonValue, Vec<(String, JsonValue)>), String> {
    let (cli, max_bytes) = match view {
        ReadView::Mcp => (false, None),
        ReadView::Cli { max_bytes } => (true, max_bytes),
    };
    let entry = ctx
        .session
        .render_entry_for_mcp(requested, mode, !raw_links)?;

    let (full_text, kind_str, text_note) = match &entry.rendered {
        Rendered::Script { text, .. } => (text.as_str(), "script", None),
        Rendered::Text { text, note, .. } => (text.as_str(), "text", note.clone()),
        Rendered::Hex => (
            "",
            "binary_hex",
            Some("二进制文件（非脚本/文本）".to_owned()),
        ),
        Rendered::TooLarge(msg) if cli => return Err(format!("{}: {msg}", entry.path)),
        Rendered::TooLarge(msg) => ("", "too_large", Some(msg.clone())),
        Rendered::Empty => ("", "empty", None),
    };

    let all_lines: Vec<&str> = full_text.lines().collect();
    let total_lines = all_lines.len();

    let structure = if !all_lines.is_empty() && all_lines.len() <= 20_000 {
        let states = line_string_states(&all_lines);
        Some(analyze_structure(&all_lines, &states))
    } else {
        None
    };

    let mut matched_sections: Vec<JsonValue> = Vec::new();
    let mut matched_norms = HashSet::new();
    let mut matched_section_count = 0;
    let mut cli_preview = CliReadPreview::default();
    let (content_slice, eff_start_1, eff_end_1, truncated) = if cli {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        if sections.is_empty() {
            ranges.push(start_line.saturating_sub(1).min(total_lines)..total_lines);
        } else if let Some(st) = &structure {
            for sec in st
                .sections
                .iter()
                .filter(|sec| sections.contains(&sec.norm))
            {
                let range = sec.line..sec.end_line + 1;
                matched_norms.insert(sec.norm.clone());
                matched_section_count += 1;
                if max_bytes.is_none() || matched_sections.len() < 24 {
                    matched_sections.push(section_range_json(&sec.name, range.start, range.end));
                }
                if let Some(last) = ranges.last_mut()
                    && range.start <= last.end
                {
                    last.end = last.end.max(range.end);
                } else {
                    ranges.push(range);
                }
            }
        }
        cli_preview = cli_read_preview(
            &all_lines,
            ranges.into_iter().flatten(),
            max_lines,
            max_bytes,
        );
        let first = cli_preview.first_line.unwrap_or_else(|| {
            if sections.is_empty() {
                start_line.min(total_lines + 1)
            } else {
                0
            }
        });
        let last = cli_preview.last_line.unwrap_or(first.saturating_sub(1));
        (
            std::mem::take(&mut cli_preview.content),
            first,
            last,
            cli_preview.next_line.is_some(),
        )
    } else if !sections.is_empty()
        && let Some(st) = structure.as_ref()
    {
        let mut raw_ranges: Vec<(usize, usize)> = Vec::new();
        for sec in &st.sections {
            if sections.contains(&sec.norm) {
                matched_norms.insert(sec.norm.clone());
                let s = sec.line.min(total_lines);
                let e = (sec.end_line + 1).min(total_lines);
                if s < e {
                    matched_sections.push(section_range_json(&sec.name, s, e));
                    raw_ranges.push((s, e));
                }
            }
        }
        raw_ranges.sort_unstable();
        let mut merged_ranges: Vec<(usize, usize)> = Vec::new();
        for (s, e) in raw_ranges {
            if let Some(last) = merged_ranges.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                merged_ranges.push((s, e));
            }
        }
        let mut out_lines: Vec<&str> = Vec::new();
        let mut first_line_1 = 0usize;
        let mut last_line_1 = 0usize;
        let mut trunc = false;
        for (idx, (s, e)) in merged_ranges.iter().copied().enumerate() {
            if idx > 0 {
                if out_lines.len() >= max_lines {
                    trunc = true;
                    break;
                }
                out_lines.push("");
            }
            for (offset, line) in all_lines[s..e].iter().enumerate() {
                if out_lines.len() >= max_lines {
                    trunc = true;
                    break;
                }
                let line_1 = s + offset + 1;
                if first_line_1 == 0 {
                    first_line_1 = line_1;
                }
                last_line_1 = line_1;
                out_lines.push(line);
            }
            if trunc {
                break;
            }
        }
        (out_lines.join("\n"), first_line_1, last_line_1, trunc)
    } else {
        let start_idx = start_line.saturating_sub(1).min(total_lines);
        let end_idx = (start_idx + max_lines).min(total_lines);
        (
            all_lines[start_idx..end_idx].join("\n"),
            start_idx + 1,
            end_idx,
            end_idx < total_lines,
        )
    };

    let (file_tags, lst_code, native_name, resolved_links) = {
        let src_arc = ctx.session.source.as_ref().ok_or("当前未打开封包")?;
        let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
        let tags = guard.tags_from_bytes(&entry.path, &entry.raw);
        let code = if matches!(&*guard, Source::Classic(_)) {
            lst_code_of(&guard, &entry.path)
        } else {
            guard.lookup_lst_code(&entry.path).map(|hit| hit.code)
        };
        let nm = guard.script_name_from_bytes_typed(&entry.path, &entry.raw, None);
        let links = if kind_str == "text" && !entry.path.ends_with(".str") {
            collect_plain_text_resolved_links(&content_slice, &guard)
        } else {
            Vec::new()
        };
        (tags, code, nm, links)
    };

    let prase_dic = get_prase_dic(&entry.path);
    let resolved_tags = ctx.session.tag_store.resolve_for_file_with(
        &entry.path,
        &ctx.session.tag_index.version_key,
        &file_tags,
        |norm| {
            ctx.session
                .tag_index
                .native_comments_for(Some(&entry.path), norm)
        },
    );
    let visible_tags: Option<HashSet<&str>> = if max_bytes.is_some()
        && sections.is_empty()
        && (truncated || eff_start_1 > 1)
        && let Some(st) = &structure
    {
        Some(
            st.sections
                .iter()
                .filter(|sec| sec.line < eff_end_1 && sec.end_line + 1 >= eff_start_1)
                .map(|sec| sec.norm.as_str())
                .collect(),
        )
    } else {
        None
    };
    let tag_pairs: Vec<(String, JsonValue)> = resolved_tags
        .iter()
        .filter(|r| {
            (sections.is_empty() || sections.contains(&r.norm))
                && visible_tags
                    .as_ref()
                    .is_none_or(|tags| tags.contains(r.norm.as_str()))
        })
        .map(|r| {
            let group_len = prase_dic
                .and_then(|d| d.get(&r.tag))
                .map(|i| i.group_length)
                .unwrap_or(0);
            (r.norm.clone(), compact_tag_to_json(r, group_len))
        })
        .collect();

    let annotations = &ctx.session.annotations;
    let file_note = annotations.custom_file_note(&entry.path);
    let display_name = file_note.map(str::to_owned).or(native_name);
    let dir_notes: Vec<_> = entry
        .path
        .match_indices('/')
        .filter_map(|(end, _)| {
            let dir = &entry.path[..end];
            annotations.effective_dir_note_ref(dir).map(|note| {
                JsonValue::obj(vec![
                    ("dir", JsonValue::String(dir.to_owned())),
                    ("note", JsonValue::String(note.to_owned())),
                ])
            })
        })
        .collect();

    let mut fields = vec![
        ("path", JsonValue::String(entry.path.clone())),
        ("kind", JsonValue::String(kind_str.to_owned())),
        ("size_bytes", JsonValue::Number(entry.raw.len() as f64)),
        (
            "is_script_editable",
            JsonValue::Bool(entry.is_script_editable),
        ),
        ("total_lines", JsonValue::Number(total_lines as f64)),
        ("start_line", JsonValue::Number(eff_start_1 as f64)),
        ("end_line", JsonValue::Number(eff_end_1 as f64)),
        ("truncated", JsonValue::Bool(truncated)),
        ("content", JsonValue::String(content_slice)),
    ];
    if ctx.session.source_is_nkpi && kind_str == "script" && ctx.session.source_can_edit {
        if entry.is_script_editable {
            fields.push(("edit_mode", JsonValue::String("nkpi_tokens".into())));
        } else if mode != DecompileMode::NkpiTokens {
            fields.push(("edit_hint", JsonValue::String("预览不可回编；使用 decompile_mode=nkpi_tokens（CLI: --tokens）再检查 is_script_editable".into())));
        }
    }
    if entry.is_text_editable {
        fields.push(("is_text_editable", JsonValue::Bool(true)));
    }
    if !raw_links {
        fields.push(("raw_links", JsonValue::Bool(false)));
    }
    if let Some(dn) = display_name {
        fields.push(("display_name", JsonValue::String(dn)));
    }
    if let Some(note) = file_note {
        fields.push(("file_note", JsonValue::String(note.to_owned())));
    }
    if !dir_notes.is_empty() {
        fields.push(("dir_notes", JsonValue::Array(dir_notes)));
    }
    if annotations.is_pinned(&entry.path) {
        fields.push(("pinned", JsonValue::Bool(true)));
    }
    if let Some(code) = lst_code {
        fields.push(("lst_code", JsonValue::Number(f64::from(code))));
    }
    if let Some(note) = text_note {
        fields.push(("text_note", JsonValue::String(note)));
    }
    if matched_section_count > matched_sections.len() {
        fields.push((
            "matched_sections_omitted",
            JsonValue::Number((matched_section_count - matched_sections.len()) as f64),
        ));
    }
    if !matched_sections.is_empty() {
        fields.push(("matched_sections", JsonValue::Array(matched_sections)));
    }
    if !resolved_links.is_empty() {
        fields.push(("resolved_links", JsonValue::Object(resolved_links)));
    }
    if !is_batch {
        let single_tags = tag_pairs.iter().map(|(_, v)| v.clone()).collect();
        fields.push(("tag_annotations", JsonValue::Array(single_tags)));
    }

    let missing_requested =
        !sections.is_empty() && sections.iter().any(|want| !matched_norms.contains(want));
    if cli {
        if missing_requested {
            if structure.is_some() {
                let missing = sections
                    .iter()
                    .filter(|want| !matched_norms.contains(*want))
                    .map(|want| JsonValue::String(format!("[{want}]")))
                    .collect();
                fields.push(("missing_sections", JsonValue::Array(missing)));
            } else {
                fields.push((
                    "section_hint",
                    JsonValue::String("无法按标签索引该条目，请按行读取或使用 cat".into()),
                ));
            }
        }
        if !sections.is_empty() && cli_preview.line_count > 0 {
            fields.push((
                "returned_lines",
                JsonValue::Number(cli_preview.line_count as f64),
            ));
        }
        if let Some(next) = cli_preview.next_line {
            if sections.is_empty() && !cli_preview.first_line_too_long && next <= 1_000_000 {
                fields.push(("next_start_line", JsonValue::Number(next as f64)));
            } else {
                let hint = if next > 1_000_000 {
                    "已达到 --start-line 上限，用 cat 读取完整正文".into()
                } else if cli_preview.first_line_too_long {
                    format!(
                        "第 {next} 行超过正文预算，改用 --detail --start-line {next} --max-lines 1 读取"
                    )
                } else {
                    format!(
                        "段落预览已截断，将 --section 换为 --start-line {next} 可按原文行号续读"
                    )
                };
                fields.push(("preview_hint", JsonValue::String(hint)));
            }
        }
    }
    let include_outline = if max_bytes.is_some() {
        missing_requested
    } else if is_batch {
        truncated || missing_requested
    } else {
        truncated || !sections.is_empty()
    };
    if include_outline && let Some(st) = structure {
        let outline_limit = if max_bytes.is_some() { 12 } else { 120 };
        if max_bytes.is_some() && st.sections.len() > outline_limit {
            fields.push(("outline_truncated", JsonValue::Bool(true)));
        }
        let outline: Vec<JsonValue> = st
            .sections
            .into_iter()
            .take(outline_limit)
            .map(|sec| {
                let indent = "  ".repeat(sec.depth.min(4));
                JsonValue::String(format!(
                    "{indent}[{}] L{}-{}",
                    sec.name,
                    sec.line + 1,
                    sec.end_line + 1
                ))
            })
            .collect();
        fields.push(("outline", JsonValue::Array(outline)));
    }

    Ok((JsonValue::obj(fields), tag_pairs))
}

#[derive(Default)]
struct CliReadPreview {
    content: String,
    first_line: Option<usize>,
    last_line: Option<usize>,
    next_line: Option<usize>,
    line_count: usize,
    first_line_too_long: bool,
}

fn cli_read_preview(
    lines: &[&str],
    indexes: impl Iterator<Item = usize>,
    max_lines: usize,
    max_bytes: Option<usize>,
) -> CliReadPreview {
    let mut preview = CliReadPreview::default();
    for index in indexes {
        let line = lines[index];
        let separator = usize::from(preview.line_count > 0);
        if preview.line_count == max_lines
            || max_bytes
                .is_some_and(|budget| preview.content.len() + separator + line.len() > budget)
        {
            preview.next_line = Some(index + 1);
            preview.first_line_too_long = preview.line_count == 0;
            break;
        }
        if separator != 0 {
            preview.content.push('\n');
        }
        preview.content.push_str(line);
        preview.first_line.get_or_insert(index + 1);
        preview.last_line = Some(index + 1);
        preview.line_count += 1;
    }
    preview
}

fn section_range_json(name: &str, start: usize, end: usize) -> JsonValue {
    JsonValue::obj(vec![
        ("tag", JsonValue::String(format!("[{name}]"))),
        ("start_line", JsonValue::Number((start + 1) as f64)),
        ("end_line", JsonValue::Number(end as f64)),
    ])
}

/// Scans a plain-text PVF slice for up to 40 unique `<id::key>` string links
/// and resolves them via `source.lookup_string_link`, keeping `"content"` verbatim for safe patching.
fn collect_plain_text_resolved_links(content: &str, source: &Source) -> Vec<(String, JsonValue)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len && out.len() < 40 {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let start = i + 1;
        let max_end = (start + 96).min(len);
        let mut end = start;
        while end < max_end
            && bytes[end] != b'>'
            && bytes[end] != b'<'
            && bytes[end] != b'\n'
            && bytes[end] != b'\r'
        {
            end += 1;
        }
        if end < max_end
            && bytes[end] == b'>'
            && let Some(inner) = content.get(start..end)
            && let Some((id_part, key_part)) = inner.split_once("::")
            && let Ok(id) = id_part.trim().parse::<i32>()
        {
            let key = key_part.split('`').next().unwrap_or(key_part).trim();
            if !key.is_empty() && !key.chars().any(char::is_whitespace) {
                let link_key = format!("{id}::{key}");
                if seen.insert(link_key.clone())
                    && let Some(val) = source.lookup_string_link(id, key)
                    && !val.is_empty()
                {
                    out.push((link_key, JsonValue::String(val)));
                }
            }
            i = end + 1;
        } else if end < max_end && bytes[end] == b'<' {
            i = end;
        } else {
            i = start;
        }
    }
    out
}

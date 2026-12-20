// SPDX-License-Identifier: GPL-3.0-only
//! Catalog bookmark auditing/proofreading, `.lst` reverse/free-ID reference resolution,
//! multimodal NPK/IMG/ANI media inspection, and the 10 orthogonal MCP tool schemas.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use crate::core::archive::npk::NpkArchive;
use crate::core::archive::{DecompileMode, Rendered, Source};
use crate::core::catalog::dict::{get_prase_dic, normalize_rel_path};
use crate::core::catalog::{ResolvedTag, is_foreign_script_name, normalize_tag};
use crate::core::media::{
    AniData, ImgDocument, RgbaSurface, RgbaSurfaceMut, blit_rgba_tinted, encode_rgba_png, parse_ani,
};
use crate::core::script::paths::resolve_ref_with_fallback;
use crate::core::text::{JsonValue, encode_base64, to_json_compact};

use super::super::session::{BookmarkOp, WorkspaceSession};
use super::tools::{McpHostContext, McpUiEffect};

/// Queries PVF 4-tier tag bookmarks, directory/file notes, and supports AI proofreading audits.
pub(super) fn tool_query_bookmarks(
    args: &JsonValue,
    ctx: &McpHostContext<'_>,
    cli: bool,
) -> Result<JsonValue, String> {
    let file_path = args
        .get_str("file_path")
        .map(normalize_rel_path)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            args.get_str("file_type")
                .map(|e| format!("sample.{}", e.trim().trim_start_matches('.')))
        });
    let keyword = args
        .get_str("keyword")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let audit_filter = args
        .get_str("audit_filter")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let offset = args
        .get("offset")
        .and_then(JsonValue::as_usize)
        .unwrap_or(0);
    let after_tag = args
        .get_str("after_tag")
        .map(normalize_tag)
        .filter(|s| !s.is_empty());
    if after_tag.is_some() && (audit_filter.is_none() || args.get("tags").is_some() || offset != 0)
    {
        return Err(
            "after_tag 仅支持 audit_filter 审计分页，不能与 tags 或非零 offset 同用".into(),
        );
    }
    let mut next_after_tag = None;
    let limit = args.get_usize_clamped("limit", 1, 200, 50);
    let include_notes = args.get_bool("include_notes", false);
    let include_samples = args.get_bool("include_samples", audit_filter.is_some());

    let mut tag_results = Vec::new();
    let mut has_more = false;
    let prase_dic = file_path.as_deref().and_then(get_prase_dic);

    let explicit_tags: Vec<String> = match args.get("tags") {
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

    if !explicit_tags.is_empty() {
        for norm in explicit_tags {
            let resolved = resolve_one_tag(ctx, file_path.as_deref(), &norm);
            let group_len = prase_dic
                .and_then(|d| d.get(&resolved.tag))
                .map(|i| i.group_length)
                .unwrap_or(0);
            tag_results.push(resolved_tag_to_json(&resolved, group_len, None));
        }
    } else if let Some(ref mode) = audit_filter {
        let mut candidates: Vec<String> = Vec::new();
        let mut seen = HashSet::new();

        match mode.as_str() {
            "custom" => {
                for r in &ctx.session.annotations.tag_bookmarks {
                    if seen.insert(r.tag.clone()) {
                        candidates.push(r.tag.clone());
                    }
                }
            }
            "needs_proofread" | "korean_only" | "missing" => {
                let mut native_keys: Vec<&String> =
                    ctx.session.tag_index.native_comments.keys().collect();
                native_keys.sort_unstable();
                for norm in native_keys {
                    if seen.insert(norm.clone()) {
                        candidates.push(norm.clone());
                    }
                }
                for norm in &ctx.session.tag_index.present_tags {
                    if seen.insert(norm.clone()) {
                        candidates.push(norm.clone());
                    }
                }
            }
            other => {
                return Err(format!(
                    "未知 audit_filter `{other}`（支持 needs_proofread/korean_only/missing/custom）"
                ));
            }
        }

        candidates.sort_unstable();
        candidates.dedup();
        let kw_matcher = keyword
            .as_deref()
            .map(|kw| crate::core::text::KeywordMatcher::new(kw, false, false));
        let mut matched_resolved: Vec<ResolvedTag> = Vec::new();
        let mut matched_count = 0usize;
        let want_end = offset.saturating_add(limit);
        for norm in candidates {
            if after_tag.as_ref().is_some_and(|after| &norm <= after) {
                continue;
            }
            if mode != "custom" && !norm.bytes().any(|b| b.is_ascii_alphabetic() || b >= 0x80) {
                continue;
            }
            if let Some(ref km) = kw_matcher
                && !km.matches(&norm)
            {
                let has_native_kw = ctx
                    .session
                    .tag_index
                    .native_comments
                    .get(&norm)
                    .is_some_and(|v| v.iter().any(|n| km.matches(&n.text)));
                if !has_native_kw {
                    continue;
                }
            }
            let resolved = resolve_one_tag(ctx, file_path.as_deref(), &norm);
            let vk = ctx.session.tag_index.version_key.as_str();
            let has_user = ctx
                .session
                .annotations
                .tag_bookmarks
                .iter()
                .any(|r| r.tag == norm && (r.scope == "*" || r.scope == vk));
            let keep = match mode.as_str() {
                "custom" => has_user,
                "korean_only" => {
                    !has_user
                        && resolved.korean_comment().is_some()
                        && resolved.library_comment.is_none()
                }
                "missing" => resolved.primary_comment().is_none(),
                "needs_proofread" => {
                    !has_user
                        && resolved.library_comment.is_none()
                        && resolved
                            .primary_comment()
                            .is_none_or(is_foreign_script_name)
                }
                _ => false,
            };
            if keep {
                if matched_count >= want_end {
                    has_more = true;
                    break;
                }
                if matched_count >= offset {
                    next_after_tag = Some(norm);
                    matched_resolved.push(resolved);
                }
                matched_count += 1;
            }
        }

        let sample_map = if include_samples && !matched_resolved.is_empty() {
            let wanted: Vec<String> = matched_resolved
                .iter()
                .take(25)
                .map(|r| r.tag.clone())
                .collect();
            collect_tag_sample_snippets(ctx, &wanted)
        } else {
            HashMap::new()
        };

        for r in matched_resolved {
            let group_len = prase_dic
                .and_then(|d| d.get(&r.tag))
                .map(|i| i.group_length)
                .unwrap_or(0);
            let snippet = sample_map.get(&r.tag).map(String::as_str);
            tag_results.push(resolved_tag_to_json(&r, group_len, snippet));
        }
    } else if let Some(ref kw) = keyword {
        let km = crate::core::text::KeywordMatcher::new(kw, false, false);
        let mut seen = HashSet::new();
        let mut matched_count = 0usize;
        let want_end = offset.saturating_add(limit);
        let mut push_match = |norm: &str, group_len: usize| -> bool {
            if matched_count >= want_end {
                return false;
            }
            if matched_count >= offset {
                let resolved = resolve_one_tag(ctx, file_path.as_deref(), norm);
                tag_results.push(resolved_tag_to_json(&resolved, group_len, None));
            }
            matched_count += 1;
            true
        };
        // 1. User custom bookmarks first
        for r in &ctx.session.annotations.tag_bookmarks {
            if (km.matches(&r.tag) || km.matches(&r.comment))
                && seen.insert(r.tag.clone())
                && !push_match(&r.tag, 0)
            {
                has_more = true;
                break;
            }
        }
        // 2. Harvested PVF native / original Korean comments (Tier 2 priority)
        if !has_more {
            let mut native_keys: Vec<&String> =
                ctx.session.tag_index.native_comments.keys().collect();
            native_keys.sort_unstable();
            for norm in native_keys {
                if seen.contains(norm) {
                    continue;
                }
                let Some(cmts) = ctx.session.tag_index.native_comments.get(norm) else {
                    continue;
                };
                let matches_kw = km.matches(norm) || cmts.iter().any(|n| km.matches(&n.text));
                if matches_kw {
                    seen.insert(norm.clone());
                    let group_len = prase_dic
                        .and_then(|d| d.get(&format!("[{norm}]")))
                        .map(|i| i.group_length)
                        .unwrap_or(0);
                    if !push_match(norm, group_len) {
                        has_more = true;
                        break;
                    }
                }
            }
        }
        // 3. Bundled 5,610-entry Chinese library (Tier 3 fallback)
        if !has_more {
            let mut lib_keys: Vec<&String> =
                ctx.session.tag_store.library_entries().keys().collect();
            lib_keys.sort_unstable();
            for norm in lib_keys {
                if seen.contains(norm) {
                    continue;
                }
                let Some(entries) = ctx.session.tag_store.library_entries().get(norm) else {
                    continue;
                };
                let matches_kw = km.matches(norm) || entries.iter().any(|e| km.matches(&e.comment));
                if matches_kw {
                    seen.insert(norm.clone());
                    let group_len = prase_dic
                        .and_then(|d| d.get(&format!("[{norm}]")))
                        .map(|i| i.group_length)
                        .unwrap_or(0);
                    if !push_match(norm, group_len) {
                        has_more = true;
                        break;
                    }
                }
            }
        }
    }

    let returned = tag_results.len();
    let mut fields = vec![
        (
            "library_tag_count",
            JsonValue::Number(ctx.session.tag_store.library_tag_count() as f64),
        ),
        (
            "user_bookmark_count",
            JsonValue::Number(ctx.session.annotations.tag_bookmarks.len() as f64),
        ),
        (
            "native_comment_tag_count",
            JsonValue::Number(ctx.session.tag_index.native_comments.len() as f64),
        ),
        ("offset", JsonValue::Number(offset as f64)),
        ("returned", JsonValue::Number(returned as f64)),
        ("has_more", JsonValue::Bool(has_more)),
        ("tags", JsonValue::Array(tag_results)),
    ];

    if audit_filter.is_some() {
        fields.push((
            "next_after_tag",
            next_after_tag.map_or(JsonValue::Null, JsonValue::String),
        ));
    }

    if (!cli || after_tag.is_none())
        && (include_notes
            || (cli && file_path.is_some())
            || (args.get("tags").is_none() && keyword.is_none() && audit_filter.is_none()))
    {
        let scoped_path = cli.then_some(file_path.as_deref()).flatten();
        let note_offset = if cli && scoped_path.is_none() {
            offset
        } else {
            0
        };
        let note_limit = if cli { limit + 1 } else { limit };
        let notes_km = keyword
            .as_deref()
            .map(|kw| crate::core::text::KeywordMatcher::new(kw, false, false));
        let matches_note = |path: &str, note: &str| {
            scoped_path.is_some()
                || notes_km
                    .as_ref()
                    .is_none_or(|km| km.matches(path) || km.matches(note))
        };
        let mut dir_notes: Vec<_> = ctx
            .session
            .annotations
            .effective_dir_notes()
            .into_iter()
            .filter(|(k, v, _)| {
                matches_note(k, v)
                    && scoped_path.is_none_or(|path| {
                        path.strip_prefix(k)
                            .is_some_and(|rest| rest.starts_with('/'))
                    })
            })
            .skip(note_offset)
            .take(if scoped_path.is_some() {
                usize::MAX
            } else {
                note_limit
            })
            .map(|(k, v, custom)| {
                JsonValue::obj(vec![
                    ("dir", JsonValue::String(k)),
                    ("note", JsonValue::String(v)),
                    ("is_custom", JsonValue::Bool(custom)),
                ])
            })
            .collect();
        let mut file_notes: Vec<_> = ctx
            .session
            .annotations
            .file_notes
            .iter()
            .filter(|(k, v)| {
                matches_note(k, v) && scoped_path.is_none_or(|path| k.as_str() == path)
            })
            .skip(note_offset)
            .take(note_limit)
            .map(|(k, v)| {
                JsonValue::obj(vec![
                    ("path", JsonValue::String(k.clone())),
                    ("note", JsonValue::String(v.clone())),
                ])
            })
            .collect();
        let mut pinned: Vec<_> = ctx
            .session
            .annotations
            .left
            .pinned_paths
            .iter()
            .filter(|p| scoped_path.is_none_or(|path| p.as_str() == path))
            .skip(note_offset)
            .take(if cli { note_limit } else { usize::MAX })
            .map(|p| JsonValue::String(p.clone()))
            .collect();
        if cli && scoped_path.is_none() {
            if dir_notes.len() > limit || file_notes.len() > limit || pinned.len() > limit {
                fields.push((
                    "next_notes_offset",
                    JsonValue::Number(offset.saturating_add(limit) as f64),
                ));
            }
            dir_notes.truncate(limit);
            file_notes.truncate(limit);
            pinned.truncate(limit);
        }
        fields.push(("dir_notes", JsonValue::Array(dir_notes)));
        fields.push(("file_notes", JsonValue::Array(file_notes)));
        fields.push(("pinned_paths", JsonValue::Array(pinned)));
    }

    Ok(JsonValue::obj(fields))
}

pub(super) fn resolve_one_tag(
    ctx: &McpHostContext<'_>,
    file_path: Option<&str>,
    norm: &str,
) -> ResolvedTag {
    let natives = ctx.session.tag_index.native_comments_for(file_path, norm);
    ctx.session.tag_store.resolve_single_for_path(
        file_path,
        &ctx.session.tag_index.version_key,
        norm,
        natives,
    )
}

pub(super) fn collect_tag_sample_snippets(
    ctx: &McpHostContext<'_>,
    wanted_tags: &[String],
) -> HashMap<String, String> {
    let mut found: HashMap<String, String> = HashMap::new();
    let Some(src_arc) = ctx.session.source.as_ref() else {
        return found;
    };
    let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
    let mut remaining: HashSet<&str> = wanted_tags.iter().map(String::as_str).collect();
    let mut visited: HashSet<String> = HashSet::new();
    let mut scanned = 0usize;
    const MAX_TOTAL_SCANS: usize = 100;

    fn scan_one(
        guard: &crate::core::archive::Source,
        p: &str,
        per_dir_budget: &mut usize,
        remaining: &mut HashSet<&str>,
        visited: &mut HashSet<String>,
        found: &mut HashMap<String, String>,
        scanned: &mut usize,
    ) -> bool {
        if remaining.is_empty() || *scanned >= MAX_TOTAL_SCANS || *per_dir_budget == 0 {
            return false;
        }
        let lower = p.to_ascii_lowercase();
        let is_script_ext = matches!(
            lower.rsplit('.').next(),
            Some("skl" | "equ" | "stk" | "mob" | "npc" | "qst" | "dgn" | "chr" | "etc" | "act")
        );
        if !is_script_ext || !visited.insert(lower) {
            return true;
        }
        let raw = guard.read_file(p);
        if raw.is_empty() || raw.len() > 256 * 1024 {
            return true;
        }
        *scanned += 1;
        *per_dir_budget -= 1;
        let rendered = guard.render_bytes(p, &raw, DecompileMode::Structured, false);
        let text = match &rendered {
            Rendered::Script { text, .. } | Rendered::Text { text, .. } => text.as_str(),
            _ => return true,
        };
        let lines: Vec<&str> = text.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if !trimmed.starts_with('[') {
                continue;
            }
            let Some(end) = trimmed.find(']') else {
                continue;
            };
            let tag = format!("[{}]", normalize_tag(&trimmed[..=end]));
            if remaining.remove(tag.as_str()) {
                let end_idx = (idx + 3).min(lines.len());
                let snippet = format!("{p}:L{} | {}", idx + 1, lines[idx..end_idx].join(" ; "));
                found.insert(tag, snippet);
                if remaining.is_empty() {
                    return false;
                }
            }
        }
        true
    }

    if let Some(ref sel) = ctx.session.selected_path {
        let mut sel_budget = 1usize;
        let _ = scan_one(
            &guard,
            sel,
            &mut sel_budget,
            &mut remaining,
            &mut visited,
            &mut found,
            &mut scanned,
        );
    }

    if let Some(tree) = ctx.session.tree.as_ref() {
        const PRIORITY_DIRS: &[&str] = &[
            "skill/",
            "equipment/",
            "stackable/",
            "monster/",
            "character/",
            "dungeon/",
            "etc/",
        ];
        for &dir in PRIORITY_DIRS {
            if remaining.is_empty() || scanned >= MAX_TOTAL_SCANS {
                break;
            }
            let mut dir_budget = 16usize;
            tree.visit_paths_under(dir, &mut |p| {
                scan_one(
                    &guard,
                    p,
                    &mut dir_budget,
                    &mut remaining,
                    &mut visited,
                    &mut found,
                    &mut scanned,
                )
            });
        }
        if !remaining.is_empty() && scanned < MAX_TOTAL_SCANS {
            let mut rest_budget = MAX_TOTAL_SCANS - scanned;
            tree.visit_paths_under("", &mut |p| {
                scan_one(
                    &guard,
                    p,
                    &mut rest_budget,
                    &mut remaining,
                    &mut visited,
                    &mut found,
                    &mut scanned,
                )
            });
        }
    } else {
        let mut rest_budget = MAX_TOTAL_SCANS.saturating_sub(scanned);
        for p in guard.paths() {
            if !scan_one(
                &guard,
                &p,
                &mut rest_budget,
                &mut remaining,
                &mut visited,
                &mut found,
                &mut scanned,
            ) {
                break;
            }
        }
    }
    found
}

/// Applies one or up to 200 atomic bookmark / file-note / dir-note / pin mutations,
/// recording a lossless undoable `HistoryKind::BookmarkEdit` step in `EditHistory`.
pub(super) fn tool_upsert_bookmark(
    args: &JsonValue,
    ctx: &mut McpHostContext<'_>,
) -> Result<JsonValue, String> {
    let reason = args
        .get_str("reason")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("AI 校订 PVF 书签与译名");

    let ops = if let Some(arr) = args.get("operations").and_then(JsonValue::as_array) {
        let mut parsed = Vec::with_capacity(arr.len());
        for item in arr {
            parsed.push(parse_bookmark_op(item)?);
        }
        parsed
    } else {
        vec![parse_bookmark_op(args)?]
    };

    let count = ops.len();
    let first_ai_step = ctx.session.history.active_ai_steps() == 0;
    let (step_no, summary) = ctx.session.apply_ai_bookmark_ops(&ops, reason)?;
    ctx.effects.push(McpUiEffect::AnnotationsChanged);
    ctx.effects
        .push(McpUiEffect::Toast(format!("AI 已校订书签：{summary}")));

    let mut fields = vec![
        ("ok", JsonValue::Bool(true)),
        ("step_no", JsonValue::Number(step_no as f64)),
        ("applied_count", JsonValue::Number(count as f64)),
        ("summary", JsonValue::String(summary)),
        ("reason", JsonValue::String(reason.to_owned())),
    ];
    if first_ai_step {
        fields.push((
            "reminder",
            JsonValue::String("书签与备注改动已生效并记入会话历史，支持一键撤回。".into()),
        ));
    }
    Ok(JsonValue::obj(fields))
}

fn parse_bookmark_op(obj: &JsonValue) -> Result<BookmarkOp, String> {
    let kind = obj.get_str("kind").unwrap_or("tag").to_owned();
    let action = obj.get_str("action").unwrap_or("upsert").to_owned();
    Ok(BookmarkOp {
        kind,
        action,
        tag: obj.get_str("tag").map(str::to_owned),
        path: obj.get_str("path").map(str::to_owned),
        scope: obj.get_str("scope").map(str::to_owned),
        file_type: obj.get_str("file_type").map(str::to_owned),
        comment: obj.get_str("comment").map(str::to_owned),
    })
}

/// Resolves relative script paths, `<str_id::str_key>` links, forward/reverse `.lst` IDs,
/// and suggests the next unused `.lst` numeric ID for new items/skills/monsters.
pub(super) fn tool_resolve_reference(
    args: &JsonValue,
    ctx: &McpHostContext<'_>,
) -> Result<JsonValue, String> {
    let src_arc = ctx.session.source.as_ref().ok_or("当前未打开封包")?;
    let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
    let mut fields = Vec::new();

    if let Some(ref_path) = args
        .get_str("ref_path")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let base = args
            .get_str("from_path")
            .map(normalize_rel_path)
            .filter(|s| !s.is_empty())
            .or_else(|| ctx.session.selected_path.clone())
            .unwrap_or_default();
        let resolved = resolve_ref_with_fallback(
            &base,
            ref_path,
            |cand| guard.entry_size(cand).is_some(),
            |suffix, job_hint| guard.find_path_by_suffix(suffix, job_hint),
        );
        fields.push((
            "resolved_path",
            resolved.map(JsonValue::String).unwrap_or(JsonValue::Null),
        ));
    }

    if let Some(raw_key) = args
        .get_str("str_key")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let explicit_id = args
            .get("str_id")
            .and_then(JsonValue::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let (str_id, str_key) = match parse_inline_str_link(raw_key) {
            Some((parsed_id, parsed_key)) => (explicit_id.unwrap_or(parsed_id), parsed_key),
            None => (explicit_id.unwrap_or(0), raw_key),
        };
        let text = match &*guard {
            Source::Classic(pack) => Some(pack.strview.get_str_text(str_id, str_key)),
            source => source.lookup_string_link(str_id, str_key),
        };
        fields.push((
            "string_link",
            text.map(JsonValue::String).unwrap_or(JsonValue::Null),
        ));
    }

    let category = args
        .get_str("category")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let code = args
        .get("lst_code")
        .and_then(JsonValue::as_i64)
        .and_then(|v| i32::try_from(v).ok());
    let suggest = args
        .get_str("suggest_free_lst_code_for")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target = args
        .get_str("target_path")
        .map(normalize_rel_path)
        .filter(|s| !s.is_empty());
    let lst_hint = match &*guard {
        Source::Npk(_) if code.is_some() || suggest.is_some() || target.is_some() => {
            Some("请打开包含 .lst 注册表的 PVF。")
        }
        Source::Classic(_) | Source::Npk(_) => None,
        _ if code.is_some() && category.is_none() => {
            Some("按编号反查时请指定 category，例如 map 或 list/map.lst。")
        }
        _ => None,
    };
    if let Some(hint) = lst_hint {
        fields.push(("lst_supported", JsonValue::Bool(false)));
        fields.push(("lst_status", JsonValue::String("unsupported".into())));
        fields.push(("lst_hint", JsonValue::String(hint.into())));
    }

    if let Some(target_path) = target {
        let code = match &*guard {
            Source::Classic(pack) => pack.get_file(&target_path).and_then(|f| {
                let c = pack.list_table.get_code(f);
                (c >= 0).then_some(c)
            }),
            source => source.lookup_lst_code(&target_path).map(|hit| hit.code),
        };
        fields.push((
            "lst_code",
            code.map(|c| JsonValue::Number(f64::from(c)))
                .unwrap_or(JsonValue::Null),
        ));
    }

    if let Some(code) = code {
        let hits = match &*guard {
            Source::Classic(pack) => pack.list_table.lookup_by_code(category, code),
            Source::Npk(_) => Vec::new(),
            source => category.map_or_else(Vec::new, |cat| {
                crate::core::archive::lst::lookup_scoped_code(source, cat, code)
            }),
        };
        let matches = hits
            .into_iter()
            .map(|(cat, path)| {
                let native_name = guard.script_name(&path);
                let display_name = ctx
                    .session
                    .annotations
                    .combine_file_note(&path, native_name);
                let mut item = vec![
                    ("category", JsonValue::String(cat)),
                    ("path", JsonValue::String(path)),
                ];
                if let Some(dn) = display_name
                    && !dn.is_empty()
                {
                    item.push(("display_name", JsonValue::String(dn)));
                }
                JsonValue::obj(item)
            })
            .collect();
        fields.push(("lst_matches", JsonValue::Array(matches)));
    }

    if let Some(cat) = suggest {
        let min_code = args
            .get("min_code")
            .and_then(JsonValue::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let suggested = match &*guard {
            Source::Classic(pack) => pack.list_table.suggest_next_free_code(cat, min_code),
            Source::Npk(_) => None,
            source => crate::core::archive::lst::suggest_scoped_code(source, cat, min_code),
        };
        fields.push((
            "suggested_free_lst_code",
            suggested
                .map(|c| JsonValue::Number(f64::from(c)))
                .unwrap_or(JsonValue::Null),
        ));
    }

    if fields.is_empty() {
        return Err(
            "请至少提供 `ref_path`、`str_key`(+`str_id`)、`target_path`、`lst_code` 或 `suggest_free_lst_code_for` 之一"
                .into(),
        );
    }
    Ok(JsonValue::obj(fields))
}

pub(super) use inspect_media_payload as tool_inspect_media;

/// MCP content blocks: compact text metadata followed by an optional PNG image.
pub fn inspect_media_payload(
    args: &JsonValue,
    ctx: &McpHostContext<'_>,
) -> Result<JsonValue, String> {
    let (metadata, png) = inspect_media_raw(args, ctx)?;
    let mut content = vec![JsonValue::obj(vec![
        ("type", JsonValue::String("text".into())),
        ("text", JsonValue::String(to_json_compact(&metadata))),
    ])];
    if let Some(bytes) = png {
        content.push(JsonValue::obj(vec![
            ("type", JsonValue::String("image".into())),
            ("data", JsonValue::String(encode_base64(&bytes))),
            ("mimeType", JsonValue::String("image/png".into())),
        ]));
    }
    Ok(JsonValue::obj(vec![
        ("content", JsonValue::Array(content)),
        ("isError", JsonValue::Bool(false)),
    ]))
}

#[derive(Clone, Copy)]
struct FrameSelection {
    requested: usize,
    actual: usize,
}

impl FrameSelection {
    fn select(kind: &str, requested: usize, count: usize, strict: bool) -> Result<Self, String> {
        let last = count
            .checked_sub(1)
            .ok_or_else(|| format!("{kind} 不包含任何帧"))?;
        if strict && requested > last {
            return Err(format!(
                "strict_frame: {kind} frame_index={requested} 越界（范围 0..={last}）"
            ));
        }
        Ok(Self {
            requested,
            actual: requested.min(last),
        })
    }

    fn fields(self) -> Vec<(&'static str, JsonValue)> {
        let fallback = self.requested != self.actual;
        let mut fields = vec![
            (
                "requested_frame_index",
                JsonValue::Number(self.requested as f64),
            ),
            ("actual_frame_index", JsonValue::Number(self.actual as f64)),
            ("fallback", JsonValue::Bool(fallback)),
        ];
        if fallback {
            fields.push(("fallback_reason", JsonValue::String("out_of_range".into())));
        }
        fields
    }

    // Keep the selected frame visible even outside the bounded metadata preview.
    fn sample(self, count: usize, limit: usize) -> impl Iterator<Item = usize> {
        let extra = (self.actual >= limit).then_some(self.actual);
        (0..count.min(limit - usize::from(extra.is_some()))).chain(extra)
    }

    fn encode(self, width: u32, height: u32, rgba: &[u8]) -> Result<(JsonValue, Vec<u8>), String> {
        let png =
            encode_rgba_png(width, height, rgba).map_err(|e| format!("编码 PNG 失败: {e}"))?;
        let mut info = self.fields();
        info.extend([
            ("frame_index", JsonValue::Number(self.actual as f64)),
            ("width", JsonValue::Number(f64::from(width))),
            ("height", JsonValue::Number(f64::from(height))),
            ("png_bytes", JsonValue::Number(png.len() as f64)),
        ]);
        Ok((JsonValue::obj(info), png))
    }
}

/// Largest frame index that survives the CLI -> JSON number -> MCP round trip.
pub const MAX_FRAME_INDEX: usize = ((1_u64 << f64::MANTISSA_DIGITS) - 1) as usize;

/// Shared inspection before transport encoding, so the CLI can write the PNG directly.
pub fn inspect_media_raw(
    args: &JsonValue,
    ctx: &McpHostContext<'_>,
) -> Result<(JsonValue, Option<Vec<u8>>), String> {
    // Only omitted fields get defaults. A malformed selector must not silently
    // redirect a render to the other selector or turn it into a search.
    let text = |key: &str| {
        args.get(key)
            .map(|v| {
                v.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("{key} 必须是非空字符串"))
            })
            .transpose()
    };
    let boolean = |key: &str| {
        args.get(key).map_or(Ok(false), |v| {
            v.as_bool().ok_or_else(|| format!("{key} 必须是布尔值"))
        })
    };
    let integer = |key: &str, default: usize| {
        args.get(key).map_or(Ok(default), |v| {
            v.as_i64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n <= MAX_FRAME_INDEX)
                .ok_or_else(|| format!("{key} 必须是可精确表示的非负整数"))
        })
    };
    let search = text("search")?;
    let img_path = text("img_path")?;
    let ani_path = text("ani_path")?;
    let frame_index = integer("frame_index", 0)?;
    let strict = boolean("strict_frame")?;
    let render_png = boolean("render_png")?;
    let limit = integer("limit", 40)?.clamp(1, 200);

    if render_png && img_path.is_some() && ani_path.is_some() {
        return Err(
            "render_png=true 时 img_path 与 ani_path 请二选一；仅查元数据可同时提供".into(),
        );
    }
    if img_path.is_none() && ani_path.is_none() {
        if render_png || strict || frame_index != 0 {
            return Err(
                "render_png、strict_frame 或非零 frame_index 需要 img_path 或 ani_path".into(),
            );
        }
        if search.is_none() {
            return Err("请至少提供 `search`、`img_path` 或 `ani_path` 之一".into());
        }
    }

    let mut payload_fields: Vec<(&str, JsonValue)> = Vec::new();
    let mut png = None;

    if let Some(kw) = search {
        let paths = search_img_paths(ctx.session, kw, limit);
        if paths.is_none() {
            payload_fields.push(("search_status", JsonValue::String("unmounted".into())));
            payload_fields.push(("hint", JsonValue::String("未挂载贴图库，不能据此判定无匹配。可在工作台挂载，或启动时指定 --image-packs。".into())));
        }
        let hits: Vec<_> = paths
            .unwrap_or_default()
            .into_iter()
            .map(|(img, npk)| {
                JsonValue::obj(vec![
                    ("img_path", JsonValue::String(img)),
                    ("npk", JsonValue::String(npk)),
                ])
            })
            .collect();
        payload_fields.push(("search_keyword", JsonValue::String(kw.to_owned())));
        payload_fields.push(("search_hits_count", JsonValue::Number(hits.len() as f64)));
        payload_fields.push(("search_hits", JsonValue::Array(hits)));
    }

    if let Some(req_img) = img_path {
        let (blob, source_npk) = resolve_requested_img(ctx.session, req_img)?;
        let doc =
            ImgDocument::parse(&blob).map_err(|e| format!("解析 IMG `{req_img}` 失败: {e}"))?;
        let total_frames = doc.frame_count();
        let selected = FrameSelection::select("IMG", frame_index, total_frames, strict)?;
        let frames_summary: Vec<JsonValue> = selected
            .sample(total_frames, 24)
            .map(|i| {
                let f = &doc.frames[i];
                JsonValue::obj(vec![
                    ("index", JsonValue::Number(f.index as f64)),
                    ("width", JsonValue::Number(f.width as f64)),
                    ("height", JsonValue::Number(f.height as f64)),
                    ("format", JsonValue::String(f.format.label().to_owned())),
                    ("key_x", JsonValue::Number(f.key_x as f64)),
                    ("key_y", JsonValue::Number(f.key_y as f64)),
                ])
            })
            .collect();

        let mut fields = selected.fields();
        // A legitimate IMG Link is still the requested logical frame, not a fallback.
        if let Some(meta) = doc.resolve_frame(selected.actual) {
            fields.push(("resolved_frame_index", JsonValue::Number(meta.index as f64)));
        } else if strict {
            return Err(format!(
                "strict_frame: IMG 第 {} 帧链接无效",
                selected.actual
            ));
        }
        let mut rendered_info = JsonValue::Null;
        if render_png {
            let idx = selected.actual;
            let decoded = doc
                .decode_frame_tight(&blob, idx, 0)
                .map_err(|e| format!("解码 IMG `{req_img}` 第 {idx} 帧失败: {e}"))?;
            let (info, bytes) = selected.encode(decoded.width, decoded.height, &decoded.rgba)?;
            rendered_info = info;
            png = Some(bytes);
        }

        fields.extend([
            ("path", JsonValue::String(req_img.to_owned())),
            ("source_npk", JsonValue::String(source_npk)),
            ("version", JsonValue::String(doc.version.label().to_owned())),
            ("total_frames", JsonValue::Number(total_frames as f64)),
            ("frames_summary", JsonValue::Array(frames_summary)),
            ("rendered_frame", rendered_info),
        ]);
        payload_fields.push(("img", JsonValue::obj(fields)));
    }

    if let Some(req_ani) = ani_path {
        let entry = ctx
            .session
            .render_entry_for_mcp(req_ani, DecompileMode::Structured, false)?;
        let text_opt = match &entry.rendered {
            Rendered::Script { text, .. } | Rendered::Text { text, .. } => Some(text.as_str()),
            _ => None,
        };
        let ani = parse_ani(&entry.raw, text_opt)
            .ok_or_else(|| format!("无法将 `{}` 解析为有效 `.ani` 动画", entry.path))?;
        let selected = FrameSelection::select("ANI", frame_index, ani.frames.len(), strict)?;
        let total_duration_ms: u64 = ani.frames.iter().map(|f| u64::from(f.delay_ms)).sum();
        let sprite_refs: Vec<JsonValue> = ani
            .frames
            .iter()
            .filter(|f| !f.image_path.is_empty())
            .map(|f| f.image_path.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(JsonValue::String)
            .collect();
        let frame_items: Vec<JsonValue> = selected
            .sample(ani.frames.len(), 32)
            .map(|i| {
                let f = &ani.frames[i];
                JsonValue::obj(vec![
                    ("index", JsonValue::Number(i as f64)),
                    ("image_path", JsonValue::String(f.image_path.clone())),
                    ("img_frame", JsonValue::Number(f.frame_index as f64)),
                    ("delay_ms", JsonValue::Number(f64::from(f.delay_ms))),
                    ("pos_x", JsonValue::Number(f64::from(f.pos_x))),
                    ("pos_y", JsonValue::Number(f64::from(f.pos_y))),
                ])
            })
            .collect();

        let mut rendered_info = JsonValue::Null;
        if render_png {
            match render_selected_ani(&ani, selected, ctx.session) {
                Ok((info, bytes)) => {
                    rendered_info = info;
                    png = Some(bytes);
                }
                Err(e) if strict => return Err(format!("strict_frame: {e}")),
                Err(e) => rendered_info = JsonValue::String(e),
            }
        }

        let mut fields = selected.fields();
        fields.extend([
            ("path", JsonValue::String(entry.path)),
            ("is_binary", JsonValue::Bool(ani.is_binary)),
            ("is_loop", JsonValue::Bool(ani.is_loop)),
            ("frame_count", JsonValue::Number(ani.frames.len() as f64)),
            (
                "total_duration_ms",
                JsonValue::Number(total_duration_ms as f64),
            ),
            ("sprite_refs", JsonValue::Array(sprite_refs)),
            ("frames", JsonValue::Array(frame_items)),
            ("rendered_frame", rendered_info),
        ]);
        payload_fields.push(("ani", JsonValue::obj(fields)));
    }

    payload_fields.push((
        "image_packs_mounted",
        JsonValue::Bool(ctx.session.media.packs().is_some()),
    ));
    Ok((JsonValue::obj(payload_fields), png))
}

// The configured fallback may differ from the library actually auto-discovered
// beside this archive. Only an active configured mount overrides the open NPK.
fn configured_mount(session: &WorkspaceSession) -> bool {
    session
        .media
        .packs_root()
        .is_some_and(|root| session.configured_image_packs.as_deref() == Some(root))
}

fn search_img_paths(
    session: &WorkspaceSession,
    keyword: &str,
    limit: usize,
) -> Option<Vec<(String, String)>> {
    let packs = session.media.packs();
    if configured_mount(session) {
        return Some(packs?.search_img_paths(keyword, limit));
    }
    let direct = session
        .with_source(|src| {
            let Source::Npk(npk) = src else { return None };
            let kw = keyword.replace('\\', "/").to_ascii_lowercase();
            let name = npk.path.file_name().unwrap_or_default().to_string_lossy();
            Some(
                npk.entries
                    .iter()
                    .filter(|entry| {
                        entry.size != 0
                            && entry.path_lower.ends_with(".img")
                            && entry.path_lower.contains(&kw)
                    })
                    .take(limit)
                    .map(|entry| (entry.path_lower.clone(), name.to_string()))
                    .collect::<Vec<_>>(),
            )
        })
        .flatten();
    let Some(packs) = packs else { return direct };
    let mut hits = direct.unwrap_or_default();
    if hits.len() < limit {
        // Request the full limit: some indexed rows can be duplicates of local hits.
        let local: HashSet<_> = hits.iter().map(|(path, _)| path.clone()).collect();
        hits.extend(
            packs
                .search_img_paths(keyword, limit)
                .into_iter()
                .filter(|(path, _)| !local.contains(path))
                .take(limit - hits.len()),
        );
    }
    Some(hits)
}

fn read_open_img(
    session: &WorkspaceSession,
    lookup: impl FnOnce(&NpkArchive) -> Option<&[u8]>,
) -> Option<(Arc<Vec<u8>>, String)> {
    session.with_source(|src| {
        let Source::Npk(npk) = src else { return None };
        let raw = lookup(npk)?;
        let name = npk.path.file_name().unwrap_or_default().to_string_lossy();
        Some((Arc::new(raw.to_vec()), name.into_owned()))
    })?
}

fn resolve_img_blob(session: &WorkspaceSession, img_path: &str) -> Option<(Arc<Vec<u8>>, String)> {
    let mounted = || session.media.packs()?.read_img_blob(img_path);
    let direct = || read_open_img(session, |npk| npk.read_slice(img_path));
    if configured_mount(session) {
        mounted().or_else(direct)
    } else {
        direct().or_else(mounted)
    }
}

fn resolve_requested_img(
    session: &WorkspaceSession,
    img_path: &str,
) -> Result<(Arc<Vec<u8>>, String), String> {
    // Short suffixes are a convenience for user queries only. Never let one
    // shadow a library hit or substitute an unrelated sprite in an ANI.
    resolve_img_blob(session, img_path)
        .or_else(|| {
            read_open_img(session, |npk| {
                let suffix = format!("/{}", img_path.replace('\\', "/").to_ascii_lowercase());
                let entry = npk
                    .entries
                    .iter()
                    .find(|e| e.size != 0 && e.path_lower.ends_with(&suffix))?;
                npk.read_slice(&entry.path_lower)
            })
        })
        .ok_or_else(|| {
            format!(
                "未找到 IMG 贴图 `{img_path}`（请确认已挂载客户端 ImagePacks2 目录或打开对应 NPK）"
            )
        })
}

fn render_selected_ani(
    ani: &AniData,
    selected: FrameSelection,
    session: &WorkspaceSession,
) -> Result<(JsonValue, Vec<u8>), String> {
    let idx = selected.actual;
    let frame = &ani.frames[idx];
    let path = &frame.image_path;
    let (blob, _) = resolve_img_blob(session, path).ok_or_else(|| {
        if session.media.packs().is_none() {
            "未挂载 ImagePacks2 目录，无法合成 ANI 帧图像".to_owned()
        } else {
            format!("ANI 第 {idx} 帧未找到 IMG `{path}`")
        }
    })?;
    let doc =
        ImgDocument::parse(&blob).map_err(|e| format!("ANI 第 {idx} 帧 IMG `{path}`: {e}"))?;
    // Decode the exact blob we resolved. Playback would look it up again in
    // the mounted library and wrap an out-of-range sprite index modulo its size.
    let image = doc
        .decode_frame_tight(&blob, frame.frame_index, 0)
        .map_err(|e| {
            format!(
                "ANI 第 {idx} 帧引用 IMG `{path}` 第 {} 帧无效（共 {} 帧）: {e}",
                frame.frame_index,
                doc.frame_count()
            )
        })?;
    // For a single step the origin cancels the position and key offsets. Match
    // render_ani_frames' centered crop and tint, including the 512px canvas cap.
    const MAX_ANI_CANVAS: u32 = 512;
    let width = image.width.min(MAX_ANI_CANVAS);
    let height = image.height.min(MAX_ANI_CANVAS);
    let mut rgba = vec![0; (width * height * 4) as usize];
    blit_rgba_tinted(
        &mut RgbaSurfaceMut {
            rgba: &mut rgba,
            width: width as usize,
            height: height as usize,
        },
        RgbaSurface {
            rgba: &image.rgba,
            width: image.width as usize,
            height: image.height as usize,
        },
        (
            (width as i32 - image.width as i32) / 2,
            (height as i32 - image.height as i32) / 2,
        ),
        frame.rgba,
    );
    selected.encode(width, height, &rgba)
}

pub(super) fn resolved_tag_to_json(
    r: &ResolvedTag,
    group_length: usize,
    sample_snippet: Option<&str>,
) -> JsonValue {
    let mut fields = vec![
        ("tag", JsonValue::String(r.tag.clone())),
        (
            "primary_source",
            JsonValue::String(r.primary_source(true).to_owned()),
        ),
    ];
    if let Some(p) = r.primary_comment() {
        fields.push(("primary_comment", JsonValue::String(p.to_owned())));
    }
    if let Some(u) = r.user_comment.as_deref().filter(|s| !s.is_empty()) {
        fields.push(("user_comment", JsonValue::String(u.to_owned())));
    }
    if let Some(k) = r.korean_comment() {
        fields.push(("korean_comment", JsonValue::String(k.to_owned())));
    }
    if let Some(l) = r.library_comment.as_deref().filter(|s| !s.is_empty()) {
        fields.push(("library_comment", JsonValue::String(l.to_owned())));
    }
    if let Some(pr) = r.prase_comment.as_deref().filter(|s| !s.is_empty()) {
        fields.push(("prase_comment", JsonValue::String(pr.to_owned())));
    }
    if group_length > 0 {
        fields.push(("group_length", JsonValue::Number(group_length as f64)));
    }
    if !r.native_comments.is_empty() {
        let natives: Vec<JsonValue> = r
            .native_comments
            .iter()
            .map(|n| {
                JsonValue::obj(vec![
                    ("lang", JsonValue::String(n.lang.to_owned())),
                    ("text", JsonValue::String(n.text.clone())),
                    ("count", JsonValue::Number(n.count as f64)),
                ])
            })
            .collect();
        fields.push(("native_comments", JsonValue::Array(natives)));
    }
    if let Some(snip) = sample_snippet {
        fields.push(("sample_snippet", JsonValue::String(snip.to_owned())));
    }
    JsonValue::obj(fields)
}

/// Compact, sparse tag annotation for `pvf_read_file` (omits null/redundant fields to save context).
pub(super) fn compact_tag_to_json(r: &ResolvedTag, group_length: usize) -> JsonValue {
    let primary = r.primary_comment();
    let mut fields = vec![
        ("tag", JsonValue::String(r.tag.clone())),
        ("src", JsonValue::String(r.primary_source(true).to_owned())),
    ];
    if let Some(cmt) = primary {
        fields.push(("comment", JsonValue::String(cmt.to_owned())));
    }
    if let Some(kr) = r.korean_comment()
        && Some(kr) != primary
    {
        fields.push(("kr", JsonValue::String(kr.to_owned())));
    }
    if let Some(lib) = r.library_comment.as_deref().filter(|s| !s.is_empty())
        && Some(lib) != primary
    {
        fields.push(("lib", JsonValue::String(lib.to_owned())));
    }
    if group_length > 0 {
        fields.push(("group", JsonValue::Number(group_length as f64)));
    }
    JsonValue::obj(fields)
}

/// Parses inline PVF string links like `<14::name_xxx`预览`>`, `<14::name_xxx>`, or `14::name_xxx`.
fn parse_inline_str_link(raw: &str) -> Option<(i32, &str)> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(trimmed);
    let (id_part, rest) = inner.split_once("::")?;
    let id = id_part.trim().parse::<i32>().ok()?;
    let key = rest.split('`').next().unwrap_or(rest).trim();
    (!key.is_empty()).then_some((id, key))
}

fn prop_str(desc: &str) -> JsonValue {
    let mut f = vec![("type", JsonValue::String("string".into()))];
    if !desc.is_empty() {
        f.push(("description", JsonValue::String(desc.to_owned())));
    }
    JsonValue::obj(f)
}

fn prop_str_def(desc: &str, default: &str) -> JsonValue {
    let mut f = vec![("type", JsonValue::String("string".into()))];
    if !desc.is_empty() {
        f.push(("description", JsonValue::String(desc.to_owned())));
    }
    f.push(("default", JsonValue::String(default.to_owned())));
    JsonValue::obj(f)
}

fn prop_int(desc: &str) -> JsonValue {
    let mut f = vec![("type", JsonValue::String("integer".into()))];
    if !desc.is_empty() {
        f.push(("description", JsonValue::String(desc.to_owned())));
    }
    JsonValue::obj(f)
}

fn prop_int_def(desc: &str, default: i64) -> JsonValue {
    let mut f = vec![("type", JsonValue::String("integer".into()))];
    if !desc.is_empty() {
        f.push(("description", JsonValue::String(desc.to_owned())));
    }
    f.push(("default", JsonValue::Number(default as f64)));
    JsonValue::obj(f)
}

fn prop_bool(desc: &str) -> JsonValue {
    let mut f = vec![("type", JsonValue::String("boolean".into()))];
    if !desc.is_empty() {
        f.push(("description", JsonValue::String(desc.to_owned())));
    }
    JsonValue::obj(f)
}

fn prop_bool_def(desc: &str, default: bool) -> JsonValue {
    let mut f = vec![("type", JsonValue::String("boolean".into()))];
    if !desc.is_empty() {
        f.push(("description", JsonValue::String(desc.to_owned())));
    }
    f.push(("default", JsonValue::Bool(default)));
    JsonValue::obj(f)
}

fn prop_str_array(desc: &str) -> JsonValue {
    let mut f = vec![
        ("type", JsonValue::String("array".into())),
        (
            "items",
            JsonValue::obj(vec![("type", JsonValue::String("string".into()))]),
        ),
    ];
    if !desc.is_empty() {
        f.push(("description", JsonValue::String(desc.to_owned())));
    }
    JsonValue::obj(f)
}

fn tool_def(
    name: &str,
    title: &str,
    description: &str,
    props: Vec<(&str, JsonValue)>,
    required: &[&str],
    read_only: bool,
) -> JsonValue {
    let mut schema_fields = vec![
        ("type", JsonValue::String("object".into())),
        ("properties", JsonValue::obj(props)),
    ];
    if !required.is_empty() {
        let req_arr = required
            .iter()
            .map(|s| JsonValue::String((*s).to_owned()))
            .collect();
        schema_fields.push(("required", JsonValue::Array(req_arr)));
    }
    let mut fields = vec![
        ("name", JsonValue::String(name.to_owned())),
        ("title", JsonValue::String(title.to_owned())),
        ("description", JsonValue::String(description.to_owned())),
        ("inputSchema", JsonValue::obj(schema_fields)),
    ];
    if read_only {
        fields.push((
            "annotations",
            JsonValue::obj(vec![("readOnlyHint", JsonValue::Bool(true))]),
        ));
    }
    JsonValue::obj(fields)
}

/// Builds the 10 orthogonal MCP tool schemas (entry-point order, JSON Schema defaults,
/// sparse `readOnlyHint` only on read-only tools, matching Hex-Rays `ida-mcp` conventions).
pub(super) fn build_tool_schemas() -> Vec<JsonValue> {
    let edit_item_schema = JsonValue::obj(vec![
        ("type", JsonValue::String("object".into())),
        (
            "properties",
            JsonValue::obj(vec![
                ("old_text", prop_str("原片段(保Tab)")),
                ("new_text", prop_str("")),
                ("replace_all", prop_bool("")),
            ]),
        ),
        (
            "required",
            JsonValue::Array(vec![
                JsonValue::String("old_text".into()),
                JsonValue::String("new_text".into()),
            ]),
        ),
    ]);

    let batch_file_schema = JsonValue::obj(vec![
        ("type", JsonValue::String("object".into())),
        (
            "properties",
            JsonValue::obj(vec![
                ("op", prop_str("")),
                ("path", prop_str("")),
                ("clone_from", prop_str("")),
                (
                    "edits",
                    JsonValue::obj(vec![
                        ("type", JsonValue::String("array".into())),
                        ("items", edit_item_schema.clone()),
                    ]),
                ),
                ("content", prop_str("")),
            ]),
        ),
        (
            "required",
            JsonValue::Array(vec![JsonValue::String("path".into())]),
        ),
    ]);

    let bookmark_op_schema = JsonValue::obj(vec![
        ("type", JsonValue::String("object".into())),
        (
            "properties",
            JsonValue::obj(vec![
                ("kind", prop_str_def("tag|file_note|dir_note|pin", "tag")),
                (
                    "action",
                    prop_str_def("upsert|delete|reset|pin|unpin", "upsert"),
                ),
                ("tag", prop_str("")),
                ("path", prop_str("")),
                ("scope", prop_str_def("*|current", "*")),
                ("file_type", prop_str("")),
                ("comment", prop_str("")),
            ]),
        ),
    ]);

    vec![
        // 1-7: Read-only tools (auto-approved via readOnlyHint: true), entry points first.
        tool_def(
            "pvf_workspace_status",
            "Inspect PVF workspace & history",
            "查封包能力、光标和历史差异。",
            vec![
                ("include_history", prop_bool("")),
                ("include_diff", prop_bool("")),
                ("step_no", prop_int("")),
            ],
            &[],
            true,
        ),
        tool_def(
            "pvf_reference",
            "Search PVF reference & tags",
            "查 overview、formats、syntax、lst 等规范或 [tag] 释义和示例。",
            vec![("query", prop_str("主题/[tag]/关键字"))],
            &["query"],
            true,
        ),
        tool_def(
            "pvf_search",
            "Search or list PVF entries",
            "传 keyword 检索；省略则按 prefix/ext 分页列文件。",
            vec![
                ("keyword", prop_str("搜索词（省则列文件）")),
                ("kind", prop_str_def("name|string|number|path", "name")),
                ("prefix", prop_str("")),
                ("ext", prop_str("")),
                ("only_foreign_or_unnoted", prop_bool("仅筛外文名")),
                ("offset", prop_int("")),
                ("limit", prop_int_def("", 50)),
                ("start_match", prop_bool("")),
                ("use_like", prop_bool("*/?")),
            ],
            &[],
            true,
        ),
        tool_def(
            "pvf_read_file",
            "Read & decompile PVF files",
            "读 1~15 文件；sections 截取标签段。",
            vec![
                ("path", prop_str("单路径（省读当前）")),
                ("paths", prop_str_array("<=15")),
                ("sections", prop_str_array("")),
                ("start_line", prop_int_def("", 1)),
                ("max_lines", prop_int_def("", 400)),
                (
                    "decompile_mode",
                    prop_str_def("structured|compatible|nkpi_tokens", "structured"),
                ),
                ("raw_links", prop_bool_def("保留<id::key>", true)),
                ("open_in_editor", prop_bool("")),
            ],
            &[],
            true,
        ),
        tool_def(
            "pvf_resolve_reference",
            "Resolve paths, links & .lst IDs",
            "解析相对路径、<id::key> 和 PVF .lst 编号。非经典封包按编号反查须指定分类或 .lst 路径。",
            vec![
                ("ref_path", prop_str("")),
                ("from_path", prop_str("")),
                ("str_key", prop_str("键名或<id::key>")),
                ("str_id", prop_int("str 组号")),
                ("target_path", prop_str("正向查 ID")),
                ("lst_code", prop_int("反向查路径")),
                ("category", prop_str("分类或 .lst")),
                ("suggest_free_lst_code_for", prop_str("推荐空闲号分类/.lst")),
                ("min_code", prop_int("")),
            ],
            &[],
            true,
        ),
        tool_def(
            "pvf_query_bookmarks",
            "Query & audit tag bookmarks",
            "查/审计四层书签（user>korean>library>prase），audit_filter 附样本。",
            vec![
                ("tags", prop_str_array("")),
                ("keyword", prop_str("中/韩/英反查")),
                (
                    "audit_filter",
                    prop_str("needs_proofread|korean_only|missing|custom"),
                ),
                (
                    "after_tag",
                    prop_str(
                        "审计游标：传上一页 next_after_tag；校订后继续翻页不会跳项，筛选条件须保持一致",
                    ),
                ),
                ("include_samples", prop_bool("")),
                ("file_path", prop_str("")),
                ("file_type", prop_str("")),
                ("include_notes", prop_bool("")),
                ("offset", prop_int("")),
                ("limit", prop_int_def("", 50)),
            ],
            &[],
            true,
        ),
        tool_def(
            "pvf_inspect_media",
            "Inspect NPK/IMG/ANI media",
            "搜贴图、查 IMG/ANI 帧。render_png 附图须指定 img_path 或 ani_path 之一。",
            vec![
                ("search", prop_str("")),
                ("img_path", prop_str("")),
                ("ani_path", prop_str("")),
                ("frame_index", prop_int_def("", 0)),
                ("strict_frame", prop_bool("越界报错，默认回退末帧")),
                ("render_png", prop_bool("")),
                ("limit", prop_int_def("", 40)),
            ],
            &[],
            true,
        ),
        // 8-10: Mutating tools (omit `annotations`, matching ida-mcp sparse conventions).
        tool_def(
            "pvf_edit_file",
            "Edit, create/clone, or delete files",
            "原子编辑。增删、克隆能力见工作区状态。早期包编辑无损文本，NKPI 和分段保护包可用 nkpi_tokens 编辑脚本。",
            vec![
                ("op", prop_str_def("edit|create|delete", "edit")),
                ("path", prop_str("目标路径")),
                ("clone_from", prop_str("克隆模板")),
                (
                    "edits",
                    JsonValue::obj(vec![
                        ("type", JsonValue::String("array".into())),
                        ("items", edit_item_schema),
                    ]),
                ),
                ("content", prop_str("全文（与 edits 二选一）")),
                (
                    "batch",
                    JsonValue::obj(vec![
                        ("type", JsonValue::String("array".into())),
                        ("items", batch_file_schema),
                    ]),
                ),
                ("reason", prop_str("中文说明（非 dry_run 必填）")),
                ("dry_run", prop_bool("")),
                ("raw_links", prop_bool_def("保留<id::key>", true)),
                ("open_in_editor", prop_bool_def("", true)),
            ],
            &[],
            false,
        ),
        tool_def(
            "pvf_upsert_bookmark",
            "Update bookmarks & notes",
            "原子批量更新标签/file_note/dir_note/pin，只读包可用且可撤回。",
            vec![
                (
                    "operations",
                    JsonValue::obj(vec![
                        ("type", JsonValue::String("array".into())),
                        ("items", bookmark_op_schema),
                    ]),
                ),
                ("reason", prop_str("")),
            ],
            &["operations"],
            false,
        ),
        tool_def(
            "pvf_rollback_history",
            "Rollback session history",
            "无损回退脚本、增删文件与书签历史。",
            vec![
                (
                    "mode",
                    prop_str_def(
                        "last_ai_batch|last_transaction|last_step|to_step",
                        "last_ai_batch",
                    ),
                ),
                ("target_step", prop_int("目标步号(0=全部)")),
            ],
            &[],
            false,
        ),
    ]
}

// SPDX-License-Identifier: GPL-3.0-only
//! Keyword search and filtered file browsing when no keyword is supplied.

use crate::core::archive::search::SearchScope;
use crate::core::archive::{SearchKind, SearchRequest, Source};
use crate::core::catalog::dict::{extract_path_ext, normalize_rel_path};
use crate::core::catalog::is_foreign_script_name;
use crate::core::text::JsonValue;

use super::{McpHostContext, lst_code_of};

const MAX_FOREIGN_PROBES: usize = 15_000;

pub(super) fn tool_search(args: &JsonValue, ctx: &McpHostContext<'_>) -> Result<JsonValue, String> {
    let keyword = args
        .get_str("keyword")
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(keyword) = keyword else {
        return browse_files(args, ctx);
    };
    let kind_str = args.get_str("kind").unwrap_or("name").to_ascii_lowercase();
    let kind = match kind_str.as_str() {
        "name" => SearchKind::Name,
        "string" => SearchKind::String,
        "number" => SearchKind::Number,
        "path" => SearchKind::Path,
        other => {
            return Err(format!(
                "未知搜索类型 `{other}`（支持 name/string/number/path）"
            ));
        }
    };
    let prefix = args
        .get_str("prefix")
        .map(|raw| {
            let mut prefix = normalize_rel_path(raw);
            if !prefix.is_empty() && raw.trim_end().ends_with(['/', '\\']) {
                prefix.push('/');
            }
            prefix
        })
        .filter(|s| !s.is_empty());
    let ext_filter = args
        .get_str("ext")
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let only_foreign = args.get_bool("only_foreign_or_unnoted", false);
    let offset = args
        .get("offset")
        .and_then(JsonValue::as_usize)
        .unwrap_or(0);
    let limit = args.get_usize_clamped("limit", 1, 200, 50);
    let start_match = args.get_bool("start_match", false);
    let use_like = args.get_bool("use_like", false);

    let src_arc = ctx.session.source.as_ref().ok_or("当前未打开封包")?;
    let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
    let resolve_path_names = only_foreign
        && kind == SearchKind::Path
        && matches!(&*guard, Source::Nkpi(_) | Source::Protected(_));
    let path_filter = |path: &str| {
        ext_filter
            .as_deref()
            .is_none_or(|ext| extract_path_ext(path) == Some(ext))
    };
    let name_filter = |path: &str, name: Option<&str>| {
        ctx.session.annotations.custom_file_note(path).is_none()
            && (name.is_some_and(is_foreign_script_name)
                || resolve_path_names
                    && guard
                        .script_name(path)
                        .as_deref()
                        .is_some_and(is_foreign_script_name))
    };
    let outcome = guard.search_scoped(
        &SearchRequest {
            kind,
            keyword: keyword.to_owned(),
            start_match,
            use_like,
            max: limit,
        },
        SearchScope {
            offset,
            path_prefix: prefix.as_deref(),
            path_filter: ext_filter.is_some().then_some(&path_filter),
            name_filter: only_foreign.then_some(&name_filter),
            ..Default::default()
        },
    );

    let mut hits = Vec::with_capacity(outcome.hits.len());
    for h in outcome.hits {
        let lst_code = lst_code_of(&guard, &h.path);
        let mut hit_fields = vec![
            ("path", JsonValue::String(h.path.clone())),
            ("size", JsonValue::Number(h.size as f64)),
        ];
        let name = h.name.or_else(|| {
            resolve_path_names
                .then(|| guard.script_name(&h.path))
                .flatten()
        });
        if let Some(nm) = name
            && !nm.is_empty()
        {
            hit_fields.push(("name", JsonValue::String(nm)));
        }
        if let Some(c) = lst_code {
            hit_fields.push(("lst_code", JsonValue::Number(f64::from(c))));
        }
        if let Some(note) = ctx.session.annotations.custom_file_note(&h.path)
            && !note.is_empty()
        {
            hit_fields.push(("file_note", JsonValue::String(note.to_owned())));
        }
        hits.push(JsonValue::obj(hit_fields));
    }

    let mut resp = vec![
        ("kind", JsonValue::String(kind_str)),
        ("keyword", JsonValue::String(keyword.to_owned())),
        ("count", JsonValue::Number(hits.len() as f64)),
        ("truncated", JsonValue::Bool(outcome.truncated)),
        (
            "matched_strings",
            JsonValue::Number(outcome.matched_strings as f64),
        ),
        ("elapsed_ms", JsonValue::Number(outcome.elapsed_ms as f64)),
    ];
    if offset > 0 {
        resp.push(("offset", JsonValue::Number(offset as f64)));
    }
    if outcome.timed_out {
        resp.push(("timed_out", JsonValue::Bool(true)));
    }
    if !outcome.message.is_empty() {
        resp.push(("message", JsonValue::String(outcome.message)));
    }
    resp.push(("hits", JsonValue::Array(hits)));
    Ok(JsonValue::obj(resp))
}

fn browse_files(args: &JsonValue, ctx: &McpHostContext<'_>) -> Result<JsonValue, String> {
    let prefix = args
        .get_str("prefix")
        .map(normalize_rel_path)
        .unwrap_or_default();
    let ext_filter = args
        .get_str("ext")
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let only_foreign = args.get_bool("only_foreign_or_unnoted", false);
    let offset = args
        .get("offset")
        .and_then(JsonValue::as_usize)
        .unwrap_or(0);
    let limit = args.get_usize_clamped("limit", 1, 200, 50);

    let src_arc = ctx.session.source.as_ref().ok_or("当前未打开封包")?;
    let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());

    let mut matched = Vec::new();
    let mut total = 0usize;
    let mut probes = 0usize;
    let mut has_more = false;
    let mut scan_capped = false;
    let mut last_probed_path: Option<String> = None;
    let want_end = offset.saturating_add(limit);

    let mut visit = |p: &str| -> bool {
        if !prefix.is_empty() && !p.starts_with(&prefix) {
            return true;
        }
        if let Some(ref ext) = ext_filter
            && extract_path_ext(p) != Some(ext.as_str())
        {
            return true;
        }
        if only_foreign {
            if ctx.session.annotations.custom_file_note(p).is_some() {
                return true;
            }
            let native_opt = if let Some(cached) = ctx.session.file_name_cache.get(p) {
                cached.clone()
            } else {
                if probes >= MAX_FOREIGN_PROBES {
                    scan_capped = true;
                    has_more = true;
                    return false;
                }
                probes += 1;
                last_probed_path = Some(p.to_owned());
                guard.script_name(p)
            };
            let Some(native) = native_opt else {
                return true;
            };
            if !is_foreign_script_name(&native) {
                return true;
            }
            if total >= want_end {
                has_more = true;
                return false;
            }
            if total >= offset {
                matched.push(p.to_owned());
            }
            total += 1;
            return true;
        }

        if total >= offset && total < want_end {
            matched.push(p.to_owned());
        } else if total >= want_end {
            has_more = true;
        }
        total += 1;
        true
    };

    if let Some(tree) = ctx.session.tree.as_ref() {
        tree.visit_paths_under(&prefix, &mut visit);
    } else {
        let mut paths = Vec::new();
        guard.for_each_path(|p| {
            if p.starts_with(&prefix)
                && ext_filter
                    .as_deref()
                    .is_none_or(|ext| extract_path_ext(p) == Some(ext))
            {
                paths.push(p.to_owned());
            }
        });
        paths.sort_unstable();
        for p in &paths {
            if !visit(p) {
                break;
            }
        }
    }

    let items: Vec<JsonValue> = matched
        .iter()
        .map(|p| {
            let size = guard.entry_size(p).unwrap_or(0);
            let native_name = ctx
                .session
                .file_name_cache
                .get(p)
                .cloned()
                .unwrap_or_else(|| guard.script_name(p));
            let file_note = ctx.session.annotations.custom_file_note(p);
            let modified = match &*guard {
                Source::Classic(pack) => pack.get_file(p).is_some_and(|f| f.modified),
                _ => false,
            };
            let lst_code = lst_code_of(&guard, p);

            let mut item_fields = vec![
                ("path", JsonValue::String(p.clone())),
                ("size", JsonValue::Number(size as f64)),
            ];
            if let Some(n) = native_name
                && !n.is_empty()
            {
                item_fields.push(("name", JsonValue::String(n)));
            }
            if let Some(note) = file_note
                && !note.is_empty()
            {
                item_fields.push(("file_note", JsonValue::String(note.to_owned())));
            }
            if let Some(c) = lst_code {
                item_fields.push(("lst_code", JsonValue::Number(f64::from(c))));
            }
            if modified {
                item_fields.push(("modified", JsonValue::Bool(true)));
            }
            JsonValue::obj(item_fields)
        })
        .collect();

    let mut resp = Vec::with_capacity(6);
    if !only_foreign {
        resp.push(("total", JsonValue::Number(total as f64)));
    }
    resp.push(("offset", JsonValue::Number(offset as f64)));
    resp.push(("returned", JsonValue::Number(items.len() as f64)));
    resp.push(("has_more", JsonValue::Bool(has_more)));
    if scan_capped {
        resp.push(("scan_capped", JsonValue::Bool(true)));
        if let Some(lp) = last_probed_path {
            resp.push(("last_scanned_path", JsonValue::String(lp)));
        }
    }
    resp.push(("files", JsonValue::Array(items)));
    Ok(JsonValue::obj(resp))
}

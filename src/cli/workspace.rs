// SPDX-License-Identifier: GPL-3.0-only
use arad_forge::core::archive::Source;
use arad_forge::core::text::{JsonValue, to_json_compact, to_json_pretty};
use arad_forge::service::WorkspaceSession;
use arad_forge::service::mcp::tools::{query_bookmarks_cli, read_file_cli};
use arad_forge::service::mcp::{
    McpHostContext, lookup_pvf_reference_with_context, workspace_tool_payload,
};

use super::args::{PAGE_SIZE, READ_BODY_KIB, READ_LINES};
use super::{Args, open_cli_source};

mod edit;
mod stream;

pub(super) fn run(command: &str, args: &Args<'_>) -> Result<(), String> {
    if command == "reference" {
        return reference(args);
    }

    let (tool, fields) = match command {
        "edit" => return edit::run(args),
        "run" => return stream::run(args),
        "read" => ("pvf_read_file", read_args(args)?),
        "status" => ("pvf_workspace_status", Vec::new()),
        "search" => ("pvf_search", search_args(args)?),
        "bookmarks" => ("pvf_query_bookmarks", bookmark_args(args)?),
        "resolve" => (
            "pvf_resolve_reference",
            vec![
                ("ref_path", string(args.pos[1])),
                ("from_path", optional_string(args.value("--from"))),
            ],
        ),
        _ => return Err(format!("未知工作区命令 {command:?}")),
    };
    let request = JsonValue::obj(fields);
    let detail = args.flag("--detail");
    let (source, _) = open_cli_source(args)?;
    if command == "search" {
        validate_search_source(&source, &request)?;
    }
    let classic = matches!(&source, Source::Classic(_));
    let npk = matches!(&source, Source::Npk(_));
    let index_tags = matches!(command, "read" | "bookmarks") || (command == "status" && detail);
    if index_tags {
        args.progress.phase("正在建立标签索引");
    }
    let mut session = WorkspaceSession::for_cli(source, index_tags);
    args.progress.phase(match command {
        "read" => "正在读取正文与注释",
        "search" => "正在搜索条目",
        "bookmarks" => "正在查询标签与备注",
        "resolve" => "正在解析引用路径",
        _ => "正在检查工作区能力",
    });
    let mut ctx = local_context(&mut session);
    let mut payload = match command {
        "read" => read_file_cli(
            &request,
            &mut ctx,
            (!detail).then(|| READ_BODY_KIB * 1024 / (args.pos.len() - 1)),
        )?,
        "bookmarks" => query_bookmarks_cli(&request, &ctx)?,
        _ => workspace_tool_payload(tool, &request, &mut ctx)?,
    };
    match command {
        "read" if !detail => compact_read(&mut payload),
        "search" => finish_search(&mut payload, &request, detail),
        "bookmarks" => finish_bookmarks(&mut payload, detail),
        "status" => finish_status(&mut payload, classic, detail),
        _ => {}
    }
    if command == "read"
        && let Some(files) = payload.get("files").and_then(JsonValue::as_array)
        && files.iter().any(|file| file.get("error").is_some())
    {
        if let JsonValue::Object(fields) = &mut payload {
            fields.push(("ok".into(), JsonValue::Bool(false)));
            fields.push(("error_code".into(), string("partial_read")));
        }
        print_payload(&payload, args);
        return Err("部分条目读取失败，详见各条目的 error 字段".into());
    }
    print_payload(&payload, args);
    super::guide::workspace(command, args, &payload, npk);
    Ok(())
}

fn local_context(session: &mut WorkspaceSession) -> McpHostContext<'_> {
    McpHostContext {
        session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    }
}

fn string(value: &str) -> JsonValue {
    JsonValue::String(value.to_owned())
}

fn optional_string(value: Option<&str>) -> JsonValue {
    value.map_or(JsonValue::Null, string)
}

fn number(value: Option<usize>) -> JsonValue {
    value.map_or(JsonValue::Null, |n| JsonValue::Number(n as f64))
}

fn strings(values: &[&str]) -> JsonValue {
    JsonValue::Array(values.iter().map(|value| string(value)).collect())
}

fn print_payload(payload: &JsonValue, args: &Args<'_>) {
    if args.flag("--json") {
        args.printed_json.set(true);
        println!("{}", to_json_compact(payload));
    } else if args.flag("--detail") {
        println!("{}", to_json_pretty(payload));
    } else if let Some(fields) = payload.as_object() {
        print_fields(fields, "");
    } else {
        println!("{}", to_json_compact(payload));
    }
}

fn print_fields(fields: &[(String, JsonValue)], indent: &str) {
    for (key, value) in fields {
        match (key.as_str(), value) {
            ("content", JsonValue::String(body)) if !body.is_empty() => {
                println!("{indent}content");
                println!("{body}");
            }
            ("files", JsonValue::Array(files)) if !files.is_empty() => {
                println!("{indent}files");
                for (index, file) in files.iter().enumerate() {
                    println!("{indent}  [{}]", index + 1);
                    if let Some(fields) = file.as_object() {
                        print_fields(fields, &format!("{indent}    "));
                    }
                }
            }
            (_, JsonValue::Array(items)) if items.len() > 1 => {
                println!("{indent}{key}");
                for item in items {
                    println!("{indent}  {}", to_json_compact(item));
                }
            }
            _ => println!("{indent}{key} = {}", to_json_compact(value)),
        }
    }
}

fn omit(payload: &mut JsonValue, keys: &[&str]) {
    if let JsonValue::Object(fields) = payload {
        fields.retain(|(key, _)| !keys.contains(&key.as_str()));
    }
}

fn compact_read(payload: &mut JsonValue) {
    if payload.get_str("display_name") == payload.get_str("file_note") {
        omit(payload, &["display_name"]);
    }
    let JsonValue::Object(fields) = payload else {
        return;
    };
    let mut omitted = 0;
    for (key, value) in fields.iter_mut() {
        if let JsonValue::Array(items) = value {
            match key.as_str() {
                "files" => items.iter_mut().for_each(compact_read),
                "tag_annotations" => {
                    const TAG_LIMIT: usize = 24;
                    omitted = items.len().saturating_sub(TAG_LIMIT);
                    items.truncate(TAG_LIMIT);
                    for tag in items {
                        omit(tag, &["kr", "lib"]);
                    }
                }
                _ => {}
            }
        }
    }
    if omitted != 0 {
        fields.push(("tag_annotations_omitted".into(), number(Some(omitted))));
    }
}

fn finish_search(payload: &mut JsonValue, request: &JsonValue, detail: bool) {
    let offset = request
        .get("offset")
        .and_then(JsonValue::as_usize)
        .unwrap_or(0);
    let count = payload
        .get("count")
        .and_then(JsonValue::as_usize)
        .unwrap_or(0);
    let truncated = payload.get_bool("truncated", false);
    if !detail {
        omit(payload, &["matched_strings", "elapsed_ms"]);
    }
    let JsonValue::Object(fields) = payload else {
        return;
    };
    if !detail
        && let Some((_, JsonValue::Array(hits))) = fields.iter_mut().find(|(key, _)| key == "hits")
    {
        for hit in hits {
            omit(hit, &["size"]);
        }
    }
    if truncated {
        if fields.iter().any(|(key, _)| key == "timed_out") {
            fields.push((
                "search_hint".into(),
                string("搜索超时，当前结果不完整。可用 --prefix 或更精确的搜索词缩小范围"),
            ));
        } else {
            fields.push(("next_offset".into(), number(Some(offset + count))));
        }
    }
}

fn finish_bookmarks(payload: &mut JsonValue, detail: bool) {
    let has_more = payload.get_bool("has_more", false);
    let next = payload
        .get("offset")
        .and_then(JsonValue::as_usize)
        .unwrap_or(0)
        .saturating_add(
            payload
                .get("returned")
                .and_then(JsonValue::as_usize)
                .unwrap_or(0),
        );
    if !has_more {
        omit(payload, &["next_after_tag"]);
    }
    let cursor = payload.get_str("next_after_tag").is_some();
    let JsonValue::Object(fields) = payload else {
        return;
    };
    if has_more && !cursor {
        fields.push(("next_offset".into(), number(Some(next))));
    }
    if !detail
        && let Some((_, JsonValue::Array(tags))) = fields.iter_mut().find(|(key, _)| key == "tags")
    {
        for tag in tags {
            omit(
                tag,
                &[
                    "user_comment",
                    "korean_comment",
                    "library_comment",
                    "prase_comment",
                    "native_comments",
                ],
            );
        }
    }
}

fn finish_status(payload: &mut JsonValue, classic: bool, detail: bool) {
    if detail {
        return;
    }
    let encoding = payload.get_str("encoding").unwrap_or_default().to_owned();
    let has_plain_text = payload
        .get("pvf_profile")
        .and_then(|profile| profile.get_str("script_storage"))
        .is_some_and(|storage| matches!(storage, "classic_plain_text" | "classic_hybrid"));
    let has_nut = payload
        .get("pvf_profile")
        .is_some_and(|profile| profile.get_bool("has_sqr_nut", false));
    omit(payload, &["archive_path", "summary", "is_open"]);
    if classic {
        omit(payload, &["hint"]);
    }
    let JsonValue::Object(fields) = payload else {
        return;
    };
    if let Some((_, profile)) = fields.iter_mut().find(|(key, _)| key == "pvf_profile") {
        omit(
            profile,
            &[
                "top_directories",
                "lst_registries",
                "native_comment_tag_count",
            ],
        );
    }
    if classic {
        fields.push((
            "hint".into(),
            string("改二进制脚本查 reference syntax；改 .lst 查 reference lst"),
        ));
        if encoding.contains("TW") {
            fields.push((
                "encoding_warning".into(),
                string("TW/Big5 文本使用可编码的繁体字"),
            ));
        }
        if has_nut {
            fields.push(("sqr_hint".into(), string("技能行为可能由 sqr/*.nut 接管")));
        }
        if has_plain_text {
            fields.push((
                "text_hint".into(),
                string("编辑 .str 时保留原有 @GBK936@ 编码标记"),
            ));
        }
    }
}

fn read_args(args: &Args<'_>) -> Result<Vec<(&'static str, JsonValue)>, String> {
    let start_line = args.number("--start-line", 1..=1_000_000)?;
    if start_line.is_some() && args.flag("--section") {
        return Err("--start-line 与 --section 请二选一".into());
    }
    let sections = args.values("--section");
    if sections
        .iter()
        .any(|section| arad_forge::core::catalog::normalize_tag(section).is_empty())
    {
        return Err("--section 需要非空标签".into());
    }
    let default_lines = if args.flag("--detail") {
        400
    } else {
        READ_LINES
    };
    let mut fields = vec![
        ("start_line", number(start_line)),
        (
            "max_lines",
            number(Some(
                args.number("--max-lines", 1..=2000)?
                    .unwrap_or(default_lines),
            )),
        ),
        ("raw_links", JsonValue::Bool(!args.flag("--resolve-links"))),
        ("sections", strings(sections)),
    ];
    if args.flag("--tokens") {
        fields.push(("decompile_mode", string("nkpi_tokens")));
    } else if args.flag("--compat") {
        fields.push(("decompile_mode", string("compatible")));
    }
    match &args.pos[1..] {
        [path] => fields.push(("path", string(path))),
        paths => fields.push(("paths", strings(paths))),
    }
    Ok(fields)
}

fn validate_search_source(source: &Source, request: &JsonValue) -> Result<(), String> {
    let kind = request
        .get_str("kind")
        .unwrap_or("name")
        .to_ascii_lowercase();
    match (source, kind.as_str()) {
        (Source::Npk(_), "path") if request.get_bool("only_foreign_or_unnoted", false) => {
            Err("NPK 不包含脚本显示名，无法使用 --foreign-only".into())
        }
        (Source::Npk(_), "path") => Ok(()),
        (Source::Npk(_), _) => Err("NPK 仅支持 path 搜索".into()),
        (Source::Legacy(_), "number") => Err("早期纯文本 PVF 支持 path、name、string 搜索".into()),
        _ => Ok(()),
    }
}

fn validate_search(kind: &str, keyword: &str, like: bool, start_match: bool) -> Result<(), String> {
    if keyword.trim().is_empty() {
        return Err("请提供非空搜索词。列出路径请使用 ls".into());
    }
    match kind {
        "number" if keyword.trim().parse::<i32>().is_err() => {
            return Err("number 需要 32 位整数关键词".into());
        }
        "path" | "number" if like || start_match => {
            return Err("--like 和 --start-match 仅用于 name 或 string 搜索".into());
        }
        "path" | "number" | "name" | "string" => {}
        _ => return Err("搜索类型须为 name、path、string 或 number".into()),
    }
    Ok(())
}

fn search_args(args: &Args<'_>) -> Result<Vec<(&'static str, JsonValue)>, String> {
    let keyword = args.pos[2];
    let kind = args.pos[1].to_ascii_lowercase();
    validate_search(
        &kind,
        keyword,
        args.flag("--like"),
        args.flag("--start-match"),
    )?;
    Ok(vec![
        ("kind", JsonValue::String(kind)),
        ("keyword", string(keyword)),
        ("prefix", optional_string(args.value("--prefix"))),
        ("ext", optional_string(args.value("--ext"))),
        ("limit", number(Some(page_size(args)?))),
        (
            "offset",
            number(args.number("--offset", 0..=u32::MAX as usize)?),
        ),
        ("start_match", JsonValue::Bool(args.flag("--start-match"))),
        ("use_like", JsonValue::Bool(args.flag("--like"))),
        (
            "only_foreign_or_unnoted",
            JsonValue::Bool(args.flag("--foreign-only")),
        ),
    ])
}

fn bookmark_args(args: &Args<'_>) -> Result<Vec<(&'static str, JsonValue)>, String> {
    let explicit_tags = args.pos.len() > 1;
    if explicit_tags && (args.flag("--keyword") || args.flag("--audit")) {
        return Err("显式标签不能与 --keyword 或 --audit 同用".into());
    }
    if args.flag("--samples") && (!args.flag("--audit") || args.pos.len() > 1) {
        return Err("--samples 需要 --audit，且只用于审计查询".into());
    }
    if args.flag("--after-tag")
        && (!args.flag("--audit") || args.flag("--offset") || args.flag("--notes") || explicit_tags)
    {
        return Err(
            "--after-tag 需要 --audit，使用 next_after_tag 续页时请去掉 --offset 和 --notes".into(),
        );
    }
    let mut fields = vec![
        ("file_path", optional_string(args.value("--file"))),
        ("keyword", optional_string(args.value("--keyword"))),
        ("audit_filter", optional_string(args.value("--audit"))),
        ("after_tag", optional_string(args.value("--after-tag"))),
        ("limit", number(Some(page_size(args)?))),
        (
            "offset",
            number(args.number("--offset", 0..=u32::MAX as usize)?),
        ),
        ("include_samples", JsonValue::Bool(args.flag("--samples"))),
    ];
    if args.pos.len() > 1 {
        fields.push(("tags", strings(&args.pos[1..])));
    }
    if args.flag("--notes") {
        fields.push(("include_notes", JsonValue::Bool(true)));
    }
    Ok(fields)
}

fn page_size(args: &Args<'_>) -> Result<usize, String> {
    Ok(args
        .number("--limit", 1..=200)?
        .unwrap_or(if args.flag("--detail") { 50 } else { PAGE_SIZE }))
}

fn reference(args: &Args<'_>) -> Result<(), String> {
    let query = args.pos[0];
    let text = if let Some(path) = args.value("--pvf") {
        let (source, _) = super::open_path(args, path)?;
        args.progress.phase("正在建立标签索引并查找封包样例");
        let mut session = WorkspaceSession::for_cli(source, true);
        lookup_pvf_reference_with_context(query, Some(&local_context(&mut session)))
    } else {
        args.progress.phase("正在查询内置参考资料");
        lookup_pvf_reference_with_context(query, None)
    };
    if args.flag("--json") {
        print_payload(
            &JsonValue::obj(vec![("reference", JsonValue::String(text))]),
            args,
        );
    } else {
        println!("{text}");
    }
    Ok(())
}

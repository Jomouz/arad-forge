// SPDX-License-Identifier: GPL-3.0-only
//! One flat request per line, e.g. `{"op":"read","path":"etc/demo.txt"}`. Only the
//! command line supplies filesystem paths. A successful edit is still in memory until EOF.

use std::io::{self, BufRead, Write};
use std::path::Path;

use arad_forge::core::text::json::{MAX_JSON_FRAME_BYTES, read_json_frame};
use arad_forge::core::text::{JsonValue, parse_json, to_json_compact};
use arad_forge::service::WorkspaceSession;
use arad_forge::service::cli_progress::{EOF_KEYS, Progress};
use arad_forge::service::mcp::tools::edit_file_cli;

use super::{edit, local_context, open_cli_source, string, workspace_tool_payload};

pub(super) fn run(args: &super::Args<'_>) -> Result<(), String> {
    if !args.flag("--jsonl") {
        return Err("run 需要 --jsonl，从 stdin 逐行读取请求".into());
    }
    let (source, _) = open_cli_source(args)?;
    let progress = &args.progress;
    progress.phase("正在建立标签索引");
    let mut session = WorkspaceSession::for_cli(source, true);
    progress.note(if args.flag("--output") {
        "已指定 -o · 输入结束（EOF）且所有请求成功、有生效的完整修改时，才会校验另存"
    } else {
        "内存会话 · 未指定 -o，不会写入封包"
    });
    progress.waiting(r#"正在等待 JSONL · 每行一个请求，例如 {"op":"status"}"#);
    if progress.interactive() {
        progress.note("输入 help 查看请求示例；输入 exit 取消整个会话，不另存。");
    }
    progress.note(format_args!(
        "{EOF_KEYS}结束输入（EOF）；Ctrl+C 中断，不提交。"
    ));
    let Some(failures) = process(
        &mut session,
        io::stdin().lock(),
        io::stdout().lock(),
        progress,
    )
    .map_err(|err| format!("JSONL 读写失败，未另存封包: {err}"))?
    else {
        args.error_code.set("cancelled");
        return Err("已取消会话，未另存封包".into());
    };
    if failures != 0 {
        return Err(format!("{failures} 条 JSONL 请求失败，未另存封包"));
    }
    if let Some(output) = args.value("--output") {
        if session.history.active_modified_files() == 0 {
            args.error_code.set("no_changes");
            return Err("当前没有生效的文件修改，未另存封包".into());
        }
        args.error_code.set("publish_failed");
        progress.phase("正在另存并校验新封包");
        let verification = session.save_verified_copy(Path::new(output))?;
        eprintln!("已另存 {output}: {verification}");
    } else if progress.enabled() && session.history.active_modified_files() > 0 {
        progress.note(
            "会话中的修改已丢弃。需要保存时，请在启动命令中加 -o patched.pvf 并重新执行请求。",
        );
    }
    Ok(())
}

fn process(
    session: &mut WorkspaceSession,
    mut input: impl BufRead,
    mut output: impl Write,
    progress: &Progress,
) -> io::Result<Option<usize>> {
    let interactive = progress.interactive();
    let mut failures = 0;
    let mut line_no = 0usize;
    let mut buf = Vec::new();
    loop {
        read_json_frame(&mut input, &mut buf)?;
        if buf.is_empty() {
            progress.note(format_args!(
                "标准输入已结束 · 共 {line_no} 行，失败 {failures} 行"
            ));
            if line_no == 0 {
                progress.note(r#"未收到请求。请在输入结束前发送一行，例如 {"op":"status"}。"#);
            }
            break;
        }
        let line = buf
            .strip_suffix(b"\r\n")
            .or_else(|| buf.strip_suffix(b"\n"))
            .unwrap_or(&buf);
        if interactive && line.len() <= MAX_JSON_FRAME_BYTES {
            match line.trim_ascii() {
                b"help" | b"?" | b"--help" => {
                    progress.note(r#"查工作区：{"op":"status"}"#);
                    progress.note(
                        r#"搜路径：{"op":"search","kind":"path","keyword":".skl","limit":5}"#,
                    );
                    progress.note(r#"读内容（替换 path）：{"op":"read","path":"etc/note.txt"}"#);
                    progress.note(format_args!(
                        "{EOF_KEYS}结束并按启动参数结算；exit 取消，不另存。"
                    ));
                    continue;
                }
                b"exit" | b"quit" => return Ok(None),
                _ => {}
            }
        }
        line_no += 1;
        progress.track("正在处理 JSONL 请求");
        let request = if line.len() > MAX_JSON_FRAME_BYTES {
            Err(format!("JSONL 单行超过 {MAX_JSON_FRAME_BYTES} 字节"))
        } else {
            std::str::from_utf8(line)
                .map_err(|_| "JSONL 请求不是有效的 UTF-8".to_owned())
                .and_then(parse_json)
        };
        let wrong_protocol = progress.enabled()
            && request
                .as_ref()
                .is_ok_and(|v| v.get("method").is_some() && v.get("op").is_none());
        let reply = respond(line_no, request, session);
        let ok = reply.get_bool("ok", false);
        failures += usize::from(!ok);
        writeln!(output, "{}", to_json_compact(&reply))?;
        output.flush()?;
        if !progress.enabled() {
            continue;
        }
        if !ok {
            progress.note(if wrong_protocol {
                r#"这里是 run --jsonl，不接收 MCP 的 method。请用 {"op":"status"}，或改用 mcp --pvf Script.pvf。"#
            } else {
                r#"请核对本行的 error。每行一个 JSON 对象，例如 {"op":"status"}。修正后需重跑整个批次才能另存。"#
            });
        } else {
            next_step(progress, &reply);
        }
        progress.waiting(format_args!(
            "第 {line_no} 行{} · 等待下一行或 EOF",
            if ok && failures != 0 {
                "成功，但前面有失败行，本次不会另存"
            } else if ok {
                "成功"
            } else {
                "失败，本次不会另存"
            }
        ));
    }
    Ok(Some(failures))
}

// Use only this row's result. Rescanning all prior edits is quadratic over a batch
// and would mistake a successful preview after an edit for another applied change.
fn next_step(progress: &Progress, reply: &JsonValue) {
    let Some(result) = reply.get("result") else {
        return;
    };
    match reply.get_str("op") {
        Some("edit") if result.get_bool("dry_run", false) => {
            progress.note("本行仅预检，未应用修改。确认后去掉 dry_run 再提交这一行。");
        }
        Some("edit") if result.get("history_after").is_some() => {
            progress.note("本行修改仍在内存中，可用 read 核对或用 rollback 撤回，尚未写入文件。");
        }
        Some("status") if progress.interactive() => {
            progress.note(
                r#"下一步可以搜路径：{"op":"search","kind":"path","keyword":".skl","limit":5}"#,
            );
        }
        Some("search") if progress.interactive() => {
            if let Some(path) = result
                .get("hits")
                .and_then(JsonValue::as_array)
                .and_then(|v| v.first())
                .and_then(|v| v.get("path"))
            {
                progress.note(format_args!(
                    r#"读取第一项：{{"op":"read","path":{}}}"#,
                    to_json_compact(path)
                ));
            } else {
                progress
                    .note("本页没有匹配项。请缩短 keyword，或去掉 prefix、ext 和 offset 再试。");
            }
        }
        _ => {}
    }
}

fn respond(
    line: usize,
    request: Result<JsonValue, String>,
    session: &mut WorkspaceSession,
) -> JsonValue {
    let mut fields = vec![("line", JsonValue::Number(line as f64))];
    let outcome = request.and_then(|request| {
        if let Some(id) = request.get("id") {
            fields.push(("id", id.clone()));
        }
        let op = request.get_str("op").ok_or("请求需要字符串 op")?;
        fields.push(("op", string(op)));
        let result = execute(op, &request, session)?;
        // Keep structured diagnostics and successful entries even for a failed request.
        let error = result_error(op, &result).map(str::to_owned);
        fields.push(("result", result));
        error.map_or(Ok(()), Err)
    });
    fields.push(("ok", JsonValue::Bool(outcome.is_ok())));
    if let Err(error) = outcome {
        fields.push(("error", JsonValue::String(error)));
    }
    JsonValue::obj(fields)
}

fn result_error<'a>(op: &str, result: &'a JsonValue) -> Option<&'a str> {
    if op == "edit" && !result.get_bool("passed", true) {
        return Some(result.get_str("error").unwrap_or("编辑预检失败"));
    }
    if !result.get_bool("ok", true) {
        return Some(result.get_str("error").unwrap_or("工作区操作失败"));
    }
    if op == "read" {
        let unreadable = |file: &JsonValue| {
            file.get("error").is_some() || file.get_str("kind") == Some("too_large")
        };
        if unreadable(result)
            || result
                .get("files")
                .and_then(JsonValue::as_array)
                .is_some_and(|files| files.iter().any(unreadable))
        {
            return Some("未能读取全部条目，请检查结果中的 error 和 kind 字段");
        }
    }
    None
}

fn execute(
    op: &str,
    request: &JsonValue,
    session: &mut WorkspaceSession,
) -> Result<JsonValue, String> {
    // Allow only archive-local operations and their fields, not arbitrary workspace tools.
    let (tool, keys): (&str, &[&str]) = match op {
        "edit" => return edit_batch(request, session),
        "status" => (
            "pvf_workspace_status",
            &["op", "id", "include_history", "include_diff", "step_no"],
        ),
        "search" => (
            "pvf_search",
            &[
                "op",
                "id",
                "keyword",
                "kind",
                "prefix",
                "ext",
                "only_foreign_or_unnoted",
                "offset",
                "limit",
                "start_match",
                "use_like",
            ],
        ),
        "read" => (
            "pvf_read_file",
            &[
                "op",
                "id",
                "path",
                "paths",
                "sections",
                "start_line",
                "max_lines",
                "decompile_mode",
                "raw_links",
            ],
        ),
        "resolve" => (
            "pvf_resolve_reference",
            &[
                "op",
                "id",
                "ref_path",
                "from_path",
                "str_key",
                "str_id",
                "target_path",
                "lst_code",
                "category",
                "suggest_free_lst_code_for",
                "min_code",
            ],
        ),
        "bookmarks" => (
            "pvf_query_bookmarks",
            &[
                "op",
                "id",
                "tags",
                "keyword",
                "audit_filter",
                "after_tag",
                "include_samples",
                "file_path",
                "file_type",
                "include_notes",
                "offset",
                "limit",
            ],
        ),
        "rollback" => ("pvf_rollback_history", &["op", "id", "mode", "target_step"]),
        _ => return Err(format!("未知 JSONL 操作 {op:?}")),
    };
    edit::validate_keys(request, keys, "请求")?;
    if op == "rollback" {
        // The shared write validator accepts only the tool's own fields, not
        // the JSONL transport envelope. Preserve duplicate checks above.
        let args = JsonValue::Object(
            request
                .as_object()
                .unwrap()
                .iter()
                .filter(|(key, _)| key != "id" && key != "op")
                .cloned()
                .collect(),
        );
        return workspace_tool_payload(tool, &args, &mut local_context(session));
    }
    validate_query(op, request, session)?;
    workspace_tool_payload(tool, request, &mut local_context(session))
}

// An invalid request must count as a failed line, not fall through to a
// broader default query and allow the session's pending edits to be published.
fn validate_query(op: &str, request: &JsonValue, session: &WorkspaceSession) -> Result<(), String> {
    let text = |v: &JsonValue| v.as_str().is_some_and(|s| !s.trim().is_empty());
    for (key, value) in request.as_object().ok_or("请求必须是对象")? {
        let integer = |lo, hi| value.as_i64().is_some_and(|n| (lo..=hi).contains(&n));
        let valid = match key.as_str() {
            "op" | "id" => true,
            "include_history"
            | "include_diff"
            | "only_foreign_or_unnoted"
            | "start_match"
            | "use_like"
            | "raw_links"
            | "include_samples"
            | "include_notes" => value.as_bool().is_some(),
            "step_no" => integer(1, i64::from(u32::MAX)),
            "offset" => integer(0, i64::from(u32::MAX)),
            "limit" => integer(1, 200),
            "start_line" => integer(1, 1_000_000),
            "max_lines" => integer(1, 2000),
            "str_id" | "lst_code" | "min_code" => integer(i64::from(i32::MIN), i64::from(i32::MAX)),
            "tags" | "sections" => {
                text(value)
                    || value
                        .as_array()
                        .is_some_and(|a| !a.is_empty() && a.iter().all(text))
            }
            "paths" => value
                .as_array()
                .is_some_and(|a| (1..=15).contains(&a.len()) && a.iter().all(text)),
            "prefix" => value.as_str().is_some(),
            _ => text(value),
        };
        if !valid {
            return Err(format!("{key} 的类型或取值范围无效"));
        }
    }
    match op {
        "read" if request.get("path").is_some() == request.get("paths").is_some() => {
            Err("读取需要指定 path 字符串或 paths 数组，二者只能选一个".into())
        }
        "search" => {
            super::validate_search(
                &request
                    .get_str("kind")
                    .unwrap_or("name")
                    .to_ascii_lowercase(),
                request.get_str("keyword").ok_or("搜索缺少 keyword")?,
                request.get_bool("use_like", false),
                request.get_bool("start_match", false),
            )?;
            let source = session
                .source
                .as_ref()
                .ok_or("未打开封包")?
                .read()
                .map_err(|_| "无法锁定封包")?;
            super::validate_search_source(&source, request)
        }
        "bookmarks"
            if request.get("tags").is_some()
                && (request.get("keyword").is_some() || request.get("audit_filter").is_some()) =>
        {
            Err("tags 不能与 keyword 或 audit_filter 同用".into())
        }
        _ => Ok(()),
    }
}

fn edit_batch(request: &JsonValue, session: &mut WorkspaceSession) -> Result<JsonValue, String> {
    edit::validate_keys(
        request,
        &["op", "id", "batch", "reason", "dry_run"],
        "编辑请求",
    )?;
    let batch = request
        .get("batch")
        .and_then(JsonValue::as_array)
        .filter(|items| !items.is_empty())
        .ok_or("编辑需要非空 batch 数组")?;
    let reason = match request.get("reason") {
        None => "CLI 编辑 PVF",
        Some(value) => value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("reason 必须是非空字符串")?,
    };
    let dry_run = match request.get("dry_run") {
        None => false,
        Some(value) => value.as_bool().ok_or("dry_run 必须是布尔值")?,
    };
    let report = edit_file_cli(batch, session, reason, !dry_run)?;
    Ok(report.applied.unwrap_or(report.preview))
}

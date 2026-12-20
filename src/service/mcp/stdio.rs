// SPDX-License-Identifier: GPL-3.0-only
//! Stdio JSON-RPC 2.0 transport for `arad-forge mcp [--port N | --pvf PATH] [--enc AUTO]`.
//!
//! - Default mode (no `--pvf`): proxies JSON-RPC calls to the live running AradForge GUI bridge
//!   (`http://127.0.0.1:<port>/mcp`), while answering `initialize`, `ping`, `tools/list`,
//!   `resources/*`, and `prompts/*` locally if the GUI window is not yet open.
//! - Standalone mode (`--pvf <path>`): opens the archive into an in-process headless
//!   `WorkspaceSession` for CLI/CI AI agent workflows.

use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::time::Instant;

use crate::core::archive::Source;
use crate::core::text::json::{MAX_JSON_FRAME_BYTES, read_json_frame};
use crate::core::text::{EncodingChoice, JsonValue, parse_json, to_json_compact};
use crate::service::cli_progress::{Mode, Progress, invocation, quote, show_guide};
use crate::service::diagnostics::{Diagnostics, Field, io_fields};

use super::super::session::{WorkspaceHost, WorkspaceSession};
use super::bridge::{discover_running_bridge_port, forward_jsonrpc_http};
use super::tools::{McpHostContext, handle_jsonrpc_message};
use super::trace::McpSessionTracer;

mod console;

/// Entrypoint for `arad-forge mcp [...]`.
pub fn run_stdio_cli(args: &[String]) -> Result<(), String> {
    run_stdio_cli_with_diagnostics(args, &Diagnostics::in_memory())
}

#[derive(Default)]
struct StdioArgs {
    explicit_port: Option<u16>,
    standalone_pvf: Option<PathBuf>,
    output_dir: Option<PathBuf>,
    image_packs: Option<PathBuf>,
    agent_label: Option<String>,
    enc: EncodingChoice,
    progress: Option<bool>,
}

fn parse_stdio_args(argv: &[String]) -> Result<Option<StdioArgs>, String> {
    let mut options = StdioArgs::default();
    let mut args = argv.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if let Some(val) = arg.strip_prefix("--agent=") {
            if !val.trim().is_empty() {
                options.agent_label = Some(val.trim().to_owned());
            }
            continue;
        }
        // A missing value must not silently consume a mode or permission flag.
        let mut value = || {
            args.next()
                .filter(|s| !s.starts_with("--") && *s != "-h")
                .ok_or_else(|| format!("{arg} 缺少参数值"))
        };
        match arg {
            "--help" | "-h" => return Ok(None),
            "--progress" | "--quiet" => {
                if options.progress.replace(arg == "--progress").is_some() {
                    return Err("--progress 与 --quiet 只能指定其中一项一次".into());
                }
            }
            "--port" => {
                if options.explicit_port.is_some() {
                    return Err("--port 不能重复指定".into());
                }
                let port = value()?;
                options.explicit_port =
                    Some(port.parse().map_err(|_| format!("无效端口: {port}"))?);
            }
            "--agent" => options.agent_label = Some(value()?.to_owned()),
            "--enc" => options.enc = EncodingChoice::try_from_name(value()?)?,
            "--pvf" | "--output-dir" | "--image-packs" => {
                let slot = match arg {
                    "--pvf" => &mut options.standalone_pvf,
                    "--output-dir" => &mut options.output_dir,
                    _ => &mut options.image_packs,
                };
                let path = value()?;
                if slot.is_some() || path.trim().is_empty() {
                    return Err(format!("{arg} 需要唯一的非空路径"));
                }
                *slot = Some(path.into());
            }
            other if !other.starts_with('-') && show_guide(argv.iter().map(String::as_str)) => {
                return Err(format!(
                    "独立打开封包需要 --pvf。示例：{} mcp --pvf {}",
                    invocation(),
                    quote(other)
                ));
            }
            other => return Err(format!("未知 MCP 参数: {other}")),
        }
    }

    if options.explicit_port.is_some() && options.standalone_pvf.is_some() {
        return Err("--port 代理模式与 --pvf 独立模式不能同时指定".into());
    }
    if options.standalone_pvf.is_none()
        && (options.output_dir.is_some() || options.image_packs.is_some())
    {
        return Err("--output-dir 和 --image-packs 仅用于 --pvf 独立模式".into());
    }
    for (arg, dir) in [
        ("--output-dir", &mut options.output_dir),
        ("--image-packs", &mut options.image_packs),
    ] {
        if let Some(path) = dir {
            *path = path
                .canonicalize()
                .map_err(|e| format!("{arg} 无法访问: {e}"))?;
            if !path.is_dir() {
                return Err(format!("{arg} 需要现有目录"));
            }
        }
    }
    Ok(Some(options))
}

pub fn run_stdio_cli_with_diagnostics(
    args: &[String],
    diagnostics: &Diagnostics,
) -> Result<(), String> {
    let Some(StdioArgs {
        explicit_port,
        standalone_pvf,
        output_dir,
        image_packs,
        mut agent_label,
        enc,
        progress,
    }) = parse_stdio_args(args).map_err(|err| {
        if !show_guide(args.iter().map(String::as_str)) {
            err
        } else {
            format!(
                "{err}\n代理桌面端：mcp；独立打开：mcp --pvf Script.pvf。查看参数：{} mcp --help",
                invocation()
            )
        }
    })?
    else {
        console::help(show_guide(args.iter().map(String::as_str)));
        return Ok(());
    };
    let mut progress = Progress::new("mcp", Mode::Stdin, progress);
    if agent_label.is_none()
        && let Ok(env_agent) = std::env::var("ARAD_FORGE_MCP_AGENT")
        && !env_agent.trim().is_empty()
    {
        agent_label = Some(env_agent.trim().to_owned());
    }
    let tracer = McpSessionTracer::new_default("stdio", agent_label.as_deref());

    let mut standalone_session = if let Some(ref pvf_path) = standalone_pvf {
        progress.phase("独立模式 · 正在打开封包");
        let src = Source::open_diagnosed(pvf_path, enc).map_err(|err| {
            diagnostics.outcome(
                "mcp.standalone_open",
                false,
                [("stage", Field::Label(err.stage))]
                    .into_iter()
                    .chain(err.io.as_ref().into_iter().flat_map(io_fields)),
            );
            if progress.enabled() {
                format!("{}\n工作区未启动。请确认 --pvf 指向可读的封包文件，相对路径从当前工作目录算起。", err.message)
            } else { err.message }
        })?;
        diagnostics.outcome(
            "mcp.standalone_open",
            true,
            [("format", Field::Label(src.kind_label()))],
        );
        let count = src.file_count();
        progress.phase("正在建立工作区索引");
        let mut session = WorkspaceSession::new();
        session.load_source_sync(src);
        session.host = WorkspaceHost::Standalone {
            output_dir,
            journal: Vec::new(),
        };
        if let Some(root) = image_packs {
            progress.phase("正在挂载贴图库");
            session.mount_image_packs(&root)?;
        }
        console::standalone(&progress, &session, count);
        Some(session)
    } else {
        console::proxy(&progress, explicit_port);
        None
    };

    console::ready(&progress);
    let interactive = progress.interactive();
    let mut messages = 0usize;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = stdout.lock();
    let mut cached_port = explicit_port;

    while let Some(msg) = read_next_message(&mut reader)? {
        let (payload, manual_status) = match msg {
            Ok(p) => match console::input(p, interactive) {
                console::Input::Help => {
                    console::examples(&progress);
                    continue;
                }
                console::Input::Exit => break,
                console::Input::Status => (console::STATUS.to_owned(), true),
                console::Input::Request(payload) => (payload, false),
            },
            Err(err) => {
                messages += 1;
                diagnostics.outcome(
                    "mcp.stdio_message",
                    false,
                    [("stage", Field::Label("frame"))],
                );
                let err_resp = JsonValue::obj(vec![
                    ("jsonrpc", JsonValue::String("2.0".into())),
                    ("id", JsonValue::Null),
                    (
                        "error",
                        JsonValue::obj(vec![
                            ("code", JsonValue::Number(-32700.0)),
                            ("message", JsonValue::String(err)),
                        ]),
                    ),
                ]);
                write_message(&mut writer, &err_resp)?;
                console::invalid(&progress);
                continue;
            }
        };
        messages += 1;
        let req = match parse_json(&payload) {
            Ok(v) => v,
            Err(err) => {
                diagnostics.outcome(
                    "mcp.stdio_message",
                    false,
                    [("stage", Field::Label("json"))],
                );
                let err_resp = JsonValue::obj(vec![
                    ("jsonrpc", JsonValue::String("2.0".into())),
                    ("id", JsonValue::Null),
                    (
                        "error",
                        JsonValue::obj(vec![
                            ("code", JsonValue::Number(-32700.0)),
                            ("message", JsonValue::String(err)),
                        ]),
                    ),
                ]);
                write_message(&mut writer, &err_resp)?;
                console::invalid(&progress);
                continue;
            }
        };

        drop(payload);

        let started = Instant::now();
        progress.track("正在处理 JSON-RPC 消息");
        let method = req.get_str("method");
        let pending_trace = tracer
            .as_ref()
            .map(|tr| tr.begin_exchange(&req))
            .unwrap_or_default();

        let mut route = "local";
        let response = if let Some(ref mut session) = standalone_session {
            route = "standalone";
            let mut ctx = McpHostContext {
                session,
                editor_dirty_paths: &[],
                cursor: None,
                mcp_port: None,
                effects: Vec::new(),
            };
            handle_jsonrpc_message(&req, Some(&mut ctx))
        } else {
            if cached_port.is_none() {
                cached_port = discover_running_bridge_port();
            }
            if let Some(p) = cached_port {
                route = "bridge";
                match forward_jsonrpc_http(p, &req) {
                    Ok(resp) => resp,
                    Err(err) => {
                        route = "forward_failed";
                        if explicit_port.is_none() {
                            cached_port = None;
                        }
                        if method == Some("tools/call")
                            && let Some(id) = req.get("id").cloned()
                        {
                            Some(JsonValue::obj(vec![
                                ("jsonrpc", JsonValue::String("2.0".into())),
                                ("id", id),
                                (
                                    "result",
                                    JsonValue::obj(vec![
                                        (
                                            "content",
                                            JsonValue::Array(vec![JsonValue::obj(vec![
                                                ("type", JsonValue::String("text".into())),
                                                (
                                                    "text",
                                                    JsonValue::String(format!(
                                                        "本地 AradForge MCP 桥接 (127.0.0.1:{p}) 调用失败：{err}"
                                                    )),
                                                ),
                                            ])]),
                                        ),
                                        ("isError", JsonValue::Bool(true)),
                                    ]),
                                ),
                            ]))
                        } else {
                            handle_jsonrpc_message(&req, None)
                        }
                    }
                }
            } else {
                handle_jsonrpc_message(&req, None)
            }
        };

        let elapsed = started.elapsed();
        let exchange = super::Exchange::new(&req, response.as_ref());
        if let Some(ref tr) = tracer {
            tr.finish_exchange(
                &pending_trace,
                response.as_ref(),
                elapsed.as_secs_f64() * 1000.0,
            );
        }

        let summary = response
            .as_ref()
            .filter(|_| manual_status)
            .and_then(|resp| console::status_summary(route, resp));
        let delivered = response
            .as_ref()
            .filter(|_| summary.is_none())
            .map(|resp| write_message(&mut writer, resp));
        exchange.record(
            diagnostics,
            "stdio",
            route,
            elapsed,
            match &delivered {
                Some(Ok(())) => Ok("written"),
                Some(Err(_)) => Err("write_failed"),
                None if summary.is_some() => Ok("console"),
                None => Ok("no_response"),
            },
        );
        delivered.transpose()?;
        if let Some(summary) = summary {
            progress.waiting(summary);
        } else {
            console::exchange(&progress, &req, &exchange, route, elapsed);
        }
    }

    if let Some(ref tr) = tracer {
        tr.record_stopped();
    }
    progress.finish(format_args!(
        "会话结束 · 共收到 {messages} 条消息，服务已退出"
    ));
    Ok(())
}

fn read_next_message(reader: &mut impl BufRead) -> Result<Option<Result<String, String>>, String> {
    let mut buf = Vec::new();
    loop {
        read_json_frame(reader, &mut buf).map_err(|e| format!("读取 stdin 失败: {e}"))?;
        if buf.is_empty() {
            return Ok(None);
        }
        // Only a CR immediately before LF is framing. Count all other whitespace
        // against the byte limit, including a bare CR at EOF.
        if buf.ends_with(b"\n") {
            buf.pop();
            if buf.ends_with(b"\r") {
                buf.pop();
            }
        }
        if buf.len() > MAX_JSON_FRAME_BYTES {
            return Ok(Some(Err(format!(
                "JSON-RPC 消息超出上限（最多 {MAX_JSON_FRAME_BYTES} B）"
            ))));
        }
        buf.truncate(buf.trim_ascii_end().len());
        if buf.is_empty() {
            continue;
        }
        buf.drain(..buf.len() - buf.trim_ascii_start().len());
        return Ok(Some(
            String::from_utf8(buf).map_err(|_| "JSON-RPC 消息包含非法 UTF-8 字节".to_owned()),
        ));
    }
}

fn write_message(writer: &mut impl Write, val: &JsonValue) -> Result<(), String> {
    let body = to_json_compact(val);
    writer
        .write_all(body.as_bytes())
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
        .map_err(|e| format!("写入 stdout 失败: {e}"))
}

#[cfg(test)]
mod tests;

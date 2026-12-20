// SPDX-License-Identifier: GPL-3.0-only
//! JSON-RPC dispatch and shared host types for MCP tools, resources and prompts.

mod edit;
mod history;
mod output;
pub mod plan;
mod publication;
mod read;
mod resources;
mod search;
mod status;
pub mod validation;

use crate::core::archive::Source;
use crate::core::text::JsonValue;
use crate::service::session::{LoadedDocument, WorkspaceHost, WorkspaceSession};

use super::catalog_media::{
    build_tool_schemas, tool_inspect_media, tool_query_bookmarks, tool_resolve_reference,
    tool_upsert_bookmark,
};
use super::skill::lookup_pvf_reference_with_context;
use edit::tool_edit_file;
use history::tool_rollback_history;
use output::{tool_error, tool_ok, tool_text};
use read::tool_read_file;
use search::tool_search;
use status::tool_workspace_status;

pub use edit::{CliEditBatch, CliEditReport, edit_file_cli};
pub use read::read_file_cli;

/// Layer-1 routing-only server instructions (always-on system context; operational rules live in
/// `pvf_workspace_status` JIT hints and `pvf_reference(query)`).
pub const MCP_SERVER_INSTRUCTIONS: &str = "AradForge DNF/Arad PVF 与 NPK 工作台：反编译与事务修改二进制脚本（.skl/.equ/.stk/.mob/.lst/.nut）、检索四层标签与外文译名、渲染 IMG/ANI。操作 PVF/NPK 优先用本组工具；首次先调 pvf_workspace_status。";

/// Live cursor & text selection snapshot from the GUI code editor.
#[derive(Clone, Debug, Default)]
pub struct EditorCursorSnapshot {
    pub line_1based: usize,
    pub active_section: Option<String>,
    pub selected_lines: Option<(usize, usize)>,
    pub selected_text: Option<String>,
}

/// Side effects requested by MCP tools that the GUI shell should apply after execution.
pub enum McpUiEffect {
    OpenFile { path: String, line0: usize },
    SyncReloaded(Option<LoadedDocument>),
    AnnotationsChanged,
    Toast(String),
}

/// Mutable host context supplied when dispatching an MCP JSON-RPC request.
pub struct McpHostContext<'a> {
    pub session: &'a mut WorkspaceSession,
    /// Paths with unapplied manual edits in the active or inactive editor tabs.
    pub editor_dirty_paths: &'a [&'a str],
    /// Live cursor and selection snapshot from the GUI code editor (when open).
    pub cursor: Option<EditorCursorSnapshot>,
    pub mcp_port: Option<u16>,
    pub effects: Vec<McpUiEffect>,
}

/// Dispatches either a single JSON-RPC 2.0 request object or a JSON-RPC batch array `[...]`.
/// Returns `None` when the message (or every item in a batch) is a notification with no `id`.
pub fn handle_jsonrpc_message(
    msg: &JsonValue,
    mut host: Option<&mut McpHostContext<'_>>,
) -> Option<JsonValue> {
    dispatch_message(msg, |req| handle_jsonrpc(req, host.as_deref_mut()))
}

/// The save worker owns the archive until the GUI consumes its result. Never
/// queue a write for later: the client may time out and repeat it meanwhile.
#[cfg(feature = "gui")]
pub(crate) fn handle_while_busy(msg: &JsonValue, busy: &str) -> Option<JsonValue> {
    dispatch_message(msg, |req| match req.get_str("method") {
        Some("tools/call") => Some(rpc_ok(req.get("id")?.clone(), tool_error(busy))),
        Some("prompts/get") => Some(rpc_error(req.get("id")?.clone(), -32000, busy)),
        _ => handle_jsonrpc(req, None),
    })
}

fn dispatch_message(
    msg: &JsonValue,
    mut dispatch: impl FnMut(&JsonValue) -> Option<JsonValue>,
) -> Option<JsonValue> {
    if let Some(arr) = msg.as_array() {
        if arr.is_empty() {
            return Some(rpc_error(
                JsonValue::Null,
                -32600,
                "Invalid Request: empty JSON-RPC batch",
            ));
        }
        let mut responses = Vec::new();
        for item in arr {
            if let Some(resp) = dispatch(item) {
                responses.push(resp);
            }
        }
        if responses.is_empty() {
            None
        } else {
            Some(JsonValue::Array(responses))
        }
    } else {
        dispatch(msg)
    }
}

/// Dispatches a single MCP JSON-RPC 2.0 request. Returns `None` for notifications (no `id`).
pub fn handle_jsonrpc(req: &JsonValue, host: Option<&mut McpHostContext<'_>>) -> Option<JsonValue> {
    if req.as_object().is_none() {
        return Some(rpc_error(JsonValue::Null, -32600, "Invalid Request"));
    }
    let id = req.get("id")?.clone();
    let Some(method) = req.get_str("method") else {
        return Some(rpc_error(id, -32600, "Invalid Request: missing `method`"));
    };
    let params = req.get("params");

    match method {
        "initialize" => {
            let client_ver = params
                .and_then(|p| p.get_str("protocolVersion"))
                .unwrap_or("2025-11-25");
            let version = match client_ver {
                "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05" => client_ver,
                v if v.starts_with("2025-") || v.starts_with("2026-") => "2025-11-25",
                _ => "2024-11-05",
            };
            let result = JsonValue::obj(vec![
                ("protocolVersion", JsonValue::String(version.to_owned())),
                (
                    "capabilities",
                    JsonValue::obj(vec![
                        ("tools", JsonValue::obj(vec![])),
                        ("resources", JsonValue::obj(vec![])),
                        ("prompts", JsonValue::obj(vec![])),
                    ]),
                ),
                (
                    "serverInfo",
                    JsonValue::obj(vec![
                        ("name", JsonValue::String("arad-forge".into())),
                        (
                            "version",
                            JsonValue::String(env!("CARGO_PKG_VERSION").to_owned()),
                        ),
                    ]),
                ),
                (
                    "instructions",
                    JsonValue::String(MCP_SERVER_INSTRUCTIONS.into()),
                ),
            ]);
            Some(rpc_ok(id, result))
        }
        "ping" => Some(rpc_ok(id, JsonValue::obj(vec![]))),
        "tools/list" => {
            let mut tools = build_tool_schemas();
            if host
                .as_ref()
                .is_some_and(|ctx| plan::available(ctx.session))
            {
                tools.push(plan::schema());
            }
            if host
                .as_ref()
                .is_some_and(|ctx| publication::can_publish(ctx.session))
            {
                tools.push(publication::schema());
            }
            Some(rpc_ok(
                id,
                JsonValue::obj(vec![("tools", JsonValue::Array(tools))]),
            ))
        }
        "resources/list" => Some(resources::list(id)),
        "resources/templates/list" => Some(resources::list_templates(id)),
        "logging/setLevel" => Some(rpc_ok(id, JsonValue::obj(vec![]))),
        "resources/read" => Some(resources::read(id, params)),
        "prompts/list" => Some(resources::list_prompts(id)),
        "prompts/get" => Some(resources::get_prompt(id, params, host.as_deref())),
        "tools/call" => {
            let empty = JsonValue::obj(vec![]);
            let params = params.unwrap_or(&empty);
            let Some(name) = params.get_str("name") else {
                return Some(rpc_error(id, -32602, "tools/call 缺少 `name` 参数"));
            };
            if !is_known_tool(name) {
                return Some(rpc_error(id, -32602, &format!("未知工具: {name}")));
            }
            if matches!(
                name,
                "pvf_edit_file" | "pvf_upsert_bookmark" | "pvf_rollback_history" | "pvf_save_as"
            ) && let Err(err) = validation::write_call(req, params)
            {
                return Some(rpc_error(id, -32602, &err));
            }
            let args = params.get("arguments").unwrap_or(&empty);
            if name == "pvf_reference" {
                let q = args.get_str("query").unwrap_or("overview");
                let text = lookup_pvf_reference_with_context(q, host.as_deref());
                return Some(rpc_ok(id, tool_text("pvf_reference", text)));
            }
            let Some(ctx) = host else {
                return Some(rpc_ok(
                    id,
                    tool_error(
                        "尚未检测到运行中的 AradForge 编辑器窗口，请先启动 AradForge 并打开 PVF 封包（或使用 `arad-forge mcp --pvf <路径>` 无头独立模式）。",
                    ),
                ));
            };
            let out = dispatch_tool(name, args, ctx);
            Some(rpc_ok(id, out))
        }
        _ => Some(rpc_error(id, -32601, &format!("不支持的方法: {method}"))),
    }
}

fn is_known_tool(name: &str) -> bool {
    matches!(
        name,
        "pvf_reference"
            | "pvf_inspect_media"
            | "pvf_workspace_status"
            | "pvf_search"
            | "pvf_read_file"
            | "pvf_resolve_reference"
            | "pvf_query_bookmarks"
            | "pvf_edit_file"
            | "pvf_upsert_bookmark"
            | "pvf_rollback_history"
            | "pvf_save_as"
            | "pvf_export_plan"
    )
}

fn dispatch_tool(name: &str, args: &JsonValue, ctx: &mut McpHostContext<'_>) -> JsonValue {
    if name == "pvf_inspect_media" {
        if matches!(ctx.session.host, WorkspaceHost::Standalone { .. })
            && let Some(next) = ctx.session.media.check_for_update()
        {
            ctx.session.install_pack_update(next);
        }
        return match tool_inspect_media(args, ctx) {
            Ok(raw_result) => raw_result,
            Err(msg) => tool_error(&msg),
        };
    }
    match workspace_tool_payload(name, args, ctx) {
        Ok(val) => tool_ok(name, &val),
        Err(msg) => tool_error(&msg),
    }
}

/// Runs a workspace tool locally and returns its structured payload before MCP transport
/// formatting or output-size limits are applied. The caller owns the session and UI effects.
pub fn workspace_tool_payload(
    name: &str,
    args: &JsonValue,
    ctx: &mut McpHostContext<'_>,
) -> Result<JsonValue, String> {
    match name {
        "pvf_workspace_status" => tool_workspace_status(args, ctx),
        "pvf_search" => tool_search(args, ctx),
        "pvf_read_file" => tool_read_file(args, ctx),
        "pvf_resolve_reference" => tool_resolve_reference(args, ctx),
        "pvf_query_bookmarks" => tool_query_bookmarks(args, ctx, false),
        "pvf_edit_file" => tool_edit_file(args, ctx),
        "pvf_upsert_bookmark" => {
            validation::bookmarks(args)?;
            tool_upsert_bookmark(args, ctx)
        }
        "pvf_rollback_history" => tool_rollback_history(args, ctx),
        "pvf_save_as" => publication::save_as(args, ctx.session),
        "pvf_export_plan" => plan::export(args, ctx.session),
        _ => Err(format!("未知工具: {name}")),
    }
}

/// Uses the shared bookmark index with file-scoped notes and note pagination for CLI.
pub fn query_bookmarks_cli(
    args: &JsonValue,
    ctx: &McpHostContext<'_>,
) -> Result<JsonValue, String> {
    tool_query_bookmarks(args, ctx, true)
}

pub(crate) fn lst_code_of(src: &Source, path: &str) -> Option<i32> {
    match src {
        Source::Classic(pack) => pack.get_file(path).and_then(|f| {
            let c = pack.list_table.get_code(f);
            (c >= 0).then_some(c)
        }),
        _ => None,
    }
}

fn rpc_ok(id: JsonValue, result: JsonValue) -> JsonValue {
    JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", id),
        ("result", result),
    ])
}

fn rpc_error(id: JsonValue, code: i32, message: &str) -> JsonValue {
    JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", id),
        (
            "error",
            JsonValue::obj(vec![
                ("code", JsonValue::Number(f64::from(code))),
                ("message", JsonValue::String(message.to_owned())),
            ]),
        ),
    ])
}

#[cfg(all(test, feature = "gui"))]
#[test]
fn save_guard_answers_batch_calls_without_delaying_writes_or_acknowledging_notifications() {
    use crate::core::text::parse_json;
    let batch = parse_json(
        r#"[
        {"id":"a","method":"tools/call","params":{"name":"pvf_edit_file"}},
        {"method":"tools/call","params":{"name":"pvf_rollback_history"}},
        {"id":"b","method":"ping"},
        {"id":"c","method":"prompts/get"}
    ]"#,
    )
    .unwrap();
    let reply = handle_while_busy(&batch, "正在另存封包，请在另存完成后重试").unwrap();
    let answers = reply.as_array().unwrap();
    assert_eq!(answers.len(), 3);
    assert_eq!(answers[0].get_str("id"), Some("a"));
    assert!(answers[0].get("result").unwrap().get_bool("isError", false));
    assert_eq!(answers[1].get_str("id"), Some("b"));
    assert!(answers[1].get("result").is_some());
    assert!(answers[2].get("error").is_some());
}

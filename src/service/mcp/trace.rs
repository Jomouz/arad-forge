// SPDX-License-Identifier: GPL-3.0-only
//! Lazy JSONL semantic session tracer modeled after Hex-Rays `ida-mcp`'s `_TraceLogger`.
//!
//! - Handshake-only connections (`initialize` / `tools/list` / `mcp_stopped`) buffer records in
//!   memory and create **zero** files on disk.
//! - On the first `tools/call` (single request or JSON-RPC batch array `[...]`), the trace file
//!   `<sessions_dir>/<session_id>.jsonl` is lazily created and flushed **before** execution with a
//!   unique `call_id` (`tool_call`), then paired with `tool_result` or `tool_error` after execution.
//! - Extracts agent-scoped `params._meta` correlation fields (never `arguments._meta`), including
//!   zero-hook `antigravity_session_path` derivation from `antigravity.google/artifacts_dir`.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::text::{JsonValue, app_config_dir, to_json_compact};

static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);
static CALL_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_TRACE_STRING_CHARS: usize = 256;

struct TracerInner {
    active: bool,
    buffer: Vec<String>,
}

/// Handle returned by [`McpSessionTracer::begin_exchange`] for pairing pre-execution `tool_call`
/// records with post-execution `tool_result` / `tool_error` records via `call_id`.
#[derive(Clone, Debug)]
pub struct PendingToolTrace {
    pub call_id: String,
    pub tool: String,
    rpc_id: Option<JsonValue>,
    is_batch: bool,
    session_meta: Option<JsonValue>,
}

/// Thread-safe lazy JSONL tracer for one MCP server session.
pub struct McpSessionTracer {
    session_id: String,
    agent: Option<String>,
    sessions_dir: PathBuf,
    path: PathBuf,
    inner: Mutex<TracerInner>,
}

impl McpSessionTracer {
    /// Creates a tracer writing into `%APPDATA%\arad-forge\mcp-sessions\` on first tool call.
    pub fn new_default(transport: &str, agent: Option<&str>) -> Option<Self> {
        let dir = app_config_dir()?.join("mcp-sessions");
        Some(Self::new_in_dir(dir, transport, agent))
    }

    /// Creates a tracer targeting an explicit directory (also used by deterministic tests).
    pub fn new_in_dir(sessions_dir: PathBuf, transport: &str, agent: Option<&str>) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = u64::from(std::process::id());
        let seq = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        let mixed =
            (nanos as u64) ^ (pid.rotate_left(17)) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let session_id = format!("{:012x}", mixed & 0xFFFF_FFFF_FFFF);
        let path = sessions_dir.join(format!("{session_id}.jsonl"));
        let agent_clean = agent
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let tracer = Self {
            session_id,
            agent: agent_clean.clone(),
            sessions_dir,
            path,
            inner: Mutex::new(TracerInner {
                active: false,
                buffer: Vec::new(),
            }),
        };

        let mut fields = vec![("transport", JsonValue::String(transport.to_owned()))];
        if let Some(a) = agent_clean {
            fields.push(("agent", JsonValue::String(a)));
        }
        if let Ok(mcp_id) = std::env::var("ARAD_FORGE_MCP_ID")
            && !mcp_id.trim().is_empty()
        {
            fields.push(("mcp_id", JsonValue::String(mcp_id.trim().to_owned())));
        }
        tracer.emit("mcp_started", fields, false);
        tracer
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Records `initialize` handshakes (buffered) and pre-execution `tool_call` events
    /// (immediately activating the trace file) for either a single JSON-RPC object or a batch array.
    pub fn begin_exchange(&self, req: &JsonValue) -> Vec<PendingToolTrace> {
        let mut pending = Vec::new();
        let is_batch = req.as_array().is_some();
        let items: Vec<&JsonValue> = match req.as_array() {
            Some(arr) => arr.iter().collect(),
            None => vec![req],
        };
        for item in items {
            let Some(method) = item.get_str("method") else {
                continue;
            };
            let params = item.get("params");
            match method {
                "initialize" => {
                    let mut fields = Vec::new();
                    if let Some(ver) = params.and_then(|p| p.get_str("protocolVersion")) {
                        fields.push(("protocol_version", JsonValue::String(ver.to_owned())));
                    }
                    if let Some(ci) = params.and_then(|p| p.get("clientInfo")) {
                        fields.push(("client_info", ci.clone()));
                    }
                    if let Some(sess) = extract_session_meta(
                        params.and_then(|p| p.get("_meta")),
                        self.agent.as_deref(),
                    ) {
                        fields.push(("session", sess));
                    }
                    self.emit("mcp_initialized", fields, false);
                }
                "tools/call" => {
                    let tool = params
                        .and_then(|p| p.get_str("name"))
                        .unwrap_or("unknown")
                        .to_owned();
                    let call_id = next_call_id();
                    let session_meta = extract_session_meta(
                        params.and_then(|p| p.get("_meta")),
                        self.agent.as_deref(),
                    );
                    let mut fields = vec![
                        ("call_id", JsonValue::String(call_id.clone())),
                        ("tool", JsonValue::String(tool.clone())),
                    ];
                    if let Some(args) = params.and_then(|p| p.get("arguments")) {
                        fields.push(("input", summarize_json_for_trace(args, 0)));
                    }
                    if let Some(ref sess) = session_meta {
                        fields.push(("session", sess.clone()));
                    }
                    self.emit("tool_call", fields, true);
                    pending.push(PendingToolTrace {
                        call_id,
                        tool,
                        rpc_id: item.get("id").cloned(),
                        is_batch,
                        session_meta,
                    });
                }
                _ => {}
            }
        }
        pending
    }

    /// Pairs each pending `tool_call` with its matching response (single or batch by `id`),
    /// emitting `tool_result` on success or `tool_error` on tool/JSON-RPC failure.
    pub fn finish_exchange(
        &self,
        pending: &[PendingToolTrace],
        resp: Option<&JsonValue>,
        elapsed_ms: f64,
    ) {
        if pending.is_empty() {
            return;
        }
        let duration_rounded = (elapsed_ms * 100.0).round() / 100.0;
        let resp_items: Vec<&JsonValue> = match resp {
            Some(v) => match v.as_array() {
                Some(arr) => arr.iter().collect(),
                None => vec![v],
            },
            None => Vec::new(),
        };

        for p in pending {
            let matched = if let Some(want_id) = p.rpc_id.as_ref() {
                let want_s = to_json_compact(want_id);
                resp_items.iter().copied().find(|r| {
                    r.get("id")
                        .is_some_and(|rid| to_json_compact(rid) == want_s)
                })
            } else if !p.is_batch && resp_items.len() == 1 && pending.len() == 1 {
                Some(resp_items[0])
            } else {
                None
            };

            let (is_err, out_bytes, err_preview) = match matched {
                Some(r) => {
                    let bytes = to_json_compact(r).len();
                    if let Some(rpc_err) = r.get("error") {
                        let msg = rpc_err
                            .get_str("message")
                            .unwrap_or("JSON-RPC error")
                            .to_owned();
                        (
                            true,
                            bytes,
                            Some(truncate_str(&msg, MAX_TRACE_STRING_CHARS)),
                        )
                    } else if let Some(res) = r.get("result") {
                        let tool_err = res.get_bool("isError", false);
                        let msg = if tool_err {
                            res.get("content")
                                .and_then(JsonValue::as_array)
                                .and_then(|arr| arr.first())
                                .and_then(|c| c.get_str("text"))
                                .map(|t| truncate_str(t, MAX_TRACE_STRING_CHARS))
                        } else {
                            None
                        };
                        (tool_err, bytes, msg)
                    } else {
                        (false, bytes, None)
                    }
                }
                None => (false, 0, None),
            };

            let mut fields = vec![
                ("call_id", JsonValue::String(p.call_id.clone())),
                ("tool", JsonValue::String(p.tool.clone())),
                ("duration_ms", JsonValue::Number(duration_rounded)),
                ("out_bytes", JsonValue::Number(out_bytes as f64)),
            ];
            if let Some(ref sess) = p.session_meta {
                fields.push(("session", sess.clone()));
            }
            if let Some(msg) = err_preview {
                fields.push(("error", JsonValue::String(msg)));
            }
            let event = if is_err { "tool_error" } else { "tool_result" };
            self.emit(event, fields, true);
        }
    }

    /// Records `mcp_stopped` without activating disk output for handshake-only sessions.
    pub fn record_stopped(&self) {
        self.emit("mcp_stopped", Vec::new(), false);
    }

    fn emit(&self, event: &str, extra: Vec<(&str, JsonValue)>, activate: bool) {
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as f64)
            .unwrap_or(0.0);
        let mut record_fields = vec![
            ("schema", JsonValue::Number(1.0)),
            ("ts_ms", JsonValue::Number(ts_ms)),
            ("session_id", JsonValue::String(self.session_id.clone())),
            ("pid", JsonValue::Number(f64::from(std::process::id()))),
            ("event", JsonValue::String(event.to_owned())),
        ];
        record_fields.extend(extra);
        let mut line = to_json_compact(&JsonValue::obj(record_fields));
        line.push('\n');

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.active {
            let _ = self.append_raw(&line);
            return;
        }
        guard.buffer.push(line);
        if activate {
            let combined: String = guard.buffer.drain(..).collect();
            if fs::create_dir_all(&self.sessions_dir).is_ok() && self.append_raw(&combined).is_ok()
            {
                guard.active = true;
            }
        }
    }

    fn append_raw(&self, payload: &str) -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(payload.as_bytes())?;
        file.flush()
    }
}

/// Formats a concise one-line GUI activity entry for either a single MCP request or a batch array.
pub fn describe_gui_call(
    req: &JsonValue,
    resp: Option<&JsonValue>,
    elapsed_ms: f64,
) -> Option<String> {
    if let Some(arr) = req.as_array() {
        let mut labels = Vec::new();
        for item in arr {
            let m = item.get_str("method").unwrap_or("unknown");
            if m == "tools/call" {
                let t = item
                    .get("params")
                    .and_then(|p| p.get_str("name"))
                    .unwrap_or("tool");
                labels.push(t.to_owned());
            } else {
                labels.push(m.to_owned());
            }
        }
        let any_err = resp.and_then(JsonValue::as_array).is_some_and(|r_arr| {
            r_arr.iter().any(|r| {
                r.get("error").is_some()
                    || r.get("result")
                        .is_some_and(|res| res.get_bool("isError", false))
            })
        });
        let preview = if labels.len() <= 3 {
            labels.join(", ")
        } else {
            format!("{}, {} +{}", labels[0], labels[1], labels.len() - 2)
        };
        return Some(format!(
            "[MCP] {} batch({}: {preview}) ({elapsed_ms:.1}ms)",
            if any_err { "✗" } else { "✓" },
            arr.len()
        ));
    }

    let method = req.get_str("method")?;
    if method == "tools/call" {
        let tool = req
            .get("params")
            .and_then(|p| p.get_str("name"))
            .unwrap_or("unknown");
        let is_err = resp.is_some_and(|r| {
            r.get("error").is_some()
                || r.get("result")
                    .is_some_and(|res| res.get_bool("isError", false))
        });
        return Some(format!(
            "[MCP] {} {tool} ({elapsed_ms:.1}ms)",
            if is_err { "✗" } else { "✓" }
        ));
    }
    Some(format!("[MCP] {method} ({elapsed_ms:.1}ms)"))
}

fn next_call_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = CALL_SEQ.fetch_add(1, Ordering::Relaxed);
    let mixed = nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    format!("{:012x}", mixed & 0xFFFF_FFFF_FFFF)
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}…({} chars)", s.chars().count())
}

fn summarize_json_for_trace(val: &JsonValue, depth: usize) -> JsonValue {
    if depth >= 3 {
        return JsonValue::String("…".into());
    }
    match val {
        JsonValue::String(s) => JsonValue::String(truncate_str(s, MAX_TRACE_STRING_CHARS)),
        JsonValue::Array(arr) => {
            let mut out: Vec<JsonValue> = arr
                .iter()
                .take(8)
                .map(|v| summarize_json_for_trace(v, depth + 1))
                .collect();
            if arr.len() > 8 {
                out.push(JsonValue::String(format!("…(+{} items)", arr.len() - 8)));
            }
            JsonValue::Array(out)
        }
        JsonValue::Object(entries) => JsonValue::Object(
            entries
                .iter()
                .take(16)
                .map(|(k, v)| (k.clone(), summarize_json_for_trace(v, depth + 1)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Extracts well-known correlation IDs and agent-scoped `<agent>_session_path` from `params._meta`
/// (modeled after Hex-Rays `ida-mcp`'s `_session_fields_from_meta`).
fn extract_session_meta(
    meta: Option<&JsonValue>,
    configured_agent: Option<&str>,
) -> Option<JsonValue> {
    let meta = meta?;
    const CORR_KEYS: &[&str] = &[
        "antigravity.google/conversation_id",
        "claudecode/toolUseId",
        "callId",
        "ai.opencode/sessionID",
    ];
    let mut picked: Vec<(String, JsonValue)> = Vec::new();
    for &k in CORR_KEYS {
        if let Some(v) = meta.get_str(k)
            && !v.is_empty()
        {
            picked.push((k.to_owned(), JsonValue::String(v.to_owned())));
        }
    }

    if let Some(agent) = configured_agent.map(str::trim).filter(|s| !s.is_empty()) {
        let expected_path_key = format!("{agent}_session_path");
        if let Some(path_val) = meta.get_str(&expected_path_key)
            && !path_val.is_empty()
        {
            picked.push((expected_path_key, JsonValue::String(path_val.to_owned())));
        } else if agent == "antigravity"
            && let Some(artifacts_dir) = meta.get_str("antigravity.google/artifacts_dir")
            && !artifacts_dir.is_empty()
        {
            let transcript = Path::new(artifacts_dir)
                .join(".system_generated")
                .join("logs")
                .join("transcript_full.jsonl");
            picked.push((
                expected_path_key,
                JsonValue::String(transcript.display().to_string()),
            ));
        }
    }

    (!picked.is_empty()).then_some(JsonValue::Object(picked))
}

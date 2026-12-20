// SPDX-License-Identifier: GPL-3.0-only
//! Built-in zero-dependency Model Context Protocol (MCP) server for AradForge:
//! - `skill`: authoritative `arad-forge-pvf` `SKILL.md`, hybrid `pvf_reference` & scenario prompts
//! - `tools`: 10 orthogonal PVF MCP tools (7 read-only + 3 mutating) + resources + prompts
//! - `catalog_media`: 4-tier bookmark auditing/proofreading, `.lst` resolution & multimodal media
//! - `bridge`: IPv4 loopback-only Streamable HTTP (`127.0.0.1:<port>/mcp`) live GUI bridge
//! - `stdio`: `arad-forge mcp` Stdio JSON-RPC 2.0 proxy / headless standalone server
//! - `trace`: lazy `call_id`-paired JSONL semantic session tracer

pub mod bridge;
pub mod catalog_media;
pub mod skill;
pub mod stdio;
pub mod tools;
pub mod trace;

pub use bridge::{
    BridgeRequest, DEFAULT_MCP_PORT, McpBridgeServer, discover_running_bridge_port,
    forward_jsonrpc_http,
};
pub use skill::{
    PromptScenario, SKILL_NAME, SKILL_RESOURCE_URI, build_ai_assist_prompt_with,
    build_claude_cli_add_cmd, build_mcp_http_config_json, build_mcp_stdio_config_json,
    ensure_default_skill_file, lookup_pvf_reference_with_context, render_pvf_skill_markdown,
};
pub use stdio::{run_stdio_cli, run_stdio_cli_with_diagnostics};
pub use tools::{
    EditorCursorSnapshot, MCP_SERVER_INSTRUCTIONS, McpHostContext, McpUiEffect, handle_jsonrpc,
    handle_jsonrpc_message, workspace_tool_payload,
};
pub use trace::{McpSessionTracer, PendingToolTrace, describe_gui_call};

use std::time::Duration;

use crate::core::text::JsonValue;
use crate::service::diagnostics::{Diagnostics, Field, Level, count, millis};

pub(crate) struct Exchange {
    method: &'static str,
    requests: usize,
    expected_responses: usize,
    responses: usize,
    errors: usize,
}

impl Exchange {
    pub(crate) fn new(request: &JsonValue, response: Option<&JsonValue>) -> Self {
        let method = match request.get_str("method") {
            Some("initialize") => "initialize",
            Some("ping") => "ping",
            Some("tools/list") => "tools/list",
            Some("tools/call") => "tools/call",
            Some("resources/read") => "resources/read",
            Some("resources/list") => "resources/list",
            Some("prompts/get") => "prompts/get",
            Some("prompts/list") => "prompts/list",
            _ if request.as_array().is_some() => "batch",
            _ => "other",
        };
        let responses = match response {
            Some(JsonValue::Array(items)) => items.as_slice(),
            Some(item) => std::slice::from_ref(item),
            None => &[],
        };
        let errors = responses
            .iter()
            .filter(|item| {
                item.get("error").is_some()
                    || item
                        .get("result")
                        .is_some_and(|r| r.get_bool("isError", false))
            })
            .count();
        let expects_response =
            |item: &JsonValue| item.as_object().is_none() || item.get("id").is_some();
        let expected_responses = match request.as_array() {
            Some([]) => 1,
            Some(items) => items.iter().filter(|item| expects_response(item)).count(),
            None => usize::from(expects_response(request)),
        };
        Self {
            method,
            requests: request.as_array().map_or(1, <[_]>::len),
            expected_responses,
            responses: responses.len(),
            errors,
        }
    }

    pub(crate) fn record(
        &self,
        diagnostics: &Diagnostics,
        transport: &'static str,
        route: &'static str,
        elapsed: Duration,
        delivery: Result<&'static str, &'static str>,
    ) {
        let ok = self.errors == 0 && self.responses == self.expected_responses && delivery.is_ok();
        let forward_failed = route == "forward_failed";
        if ok && !forward_failed && self.method == "ping" && elapsed < Duration::from_secs(1) {
            return;
        }
        diagnostics.record(
            if ok && !forward_failed {
                Level::Info
            } else {
                Level::Warn
            },
            "mcp.exchange",
            [
                ("ok", Field::Flag(ok)),
                ("transport", Field::Label(transport)),
                ("route", Field::Label(route)),
                (
                    "delivery",
                    Field::Label(delivery.unwrap_or_else(|status| status)),
                ),
                ("method", Field::Label(self.method)),
                ("requests", count(self.requests)),
                ("expected_responses", count(self.expected_responses)),
                ("responses", count(self.responses)),
                ("errors", count(self.errors)),
                ("elapsed_ms", millis(elapsed.as_millis())),
            ],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::text::parse_json;

    #[test]
    fn diagnostics_distinguishes_notifications_missing_responses_and_delivery_failure() {
        let notification = parse_json(r#"{"method":"notifications/initialized"}"#).unwrap();
        let request = parse_json(r#"{"id":null,"method":"ping"}"#).unwrap();
        let batch = JsonValue::Array(vec![notification.clone(), request]);
        let reply = JsonValue::Array(vec![parse_json(r#"{"id":null,"result":{}}"#).unwrap()]);
        let diagnostics = Diagnostics::in_memory();
        Exchange::new(&notification, None).record(
            &diagnostics,
            "stdio",
            "local",
            Duration::ZERO,
            Ok("no_response"),
        );
        Exchange::new(&batch, None).record(
            &diagnostics,
            "stdio",
            "bridge",
            Duration::ZERO,
            Ok("no_response"),
        );
        Exchange::new(&batch, Some(&reply)).record(
            &diagnostics,
            "http",
            "gui",
            Duration::ZERO,
            Err("receiver_closed"),
        );

        let temp = tempfile::tempdir().unwrap();
        let report = temp.path().join("report.jsonl");
        diagnostics.export(&report).unwrap();
        let text = std::fs::read_to_string(&report).unwrap();
        let fields: Vec<_> = text
            .lines()
            .skip(1)
            .map(|line| parse_json(line).unwrap().get("fields").unwrap().clone())
            .collect();
        assert!(fields[0].get_bool("ok", false));
        assert!(!fields[1].get_bool("ok", true));
        assert_eq!(
            fields[1]
                .get("expected_responses")
                .and_then(JsonValue::as_i64),
            Some(1)
        );
        assert!(!fields[2].get_bool("ok", true));
        assert_eq!(fields[2].get_str("delivery"), Some("receiver_closed"));
    }

    #[test]
    fn diagnostics_keeps_slow_failed_and_fallback_pings() {
        let request = parse_json(r#"{"id":1,"method":"ping"}"#).unwrap();
        let reply = parse_json(r#"{"id":1,"result":{}}"#).unwrap();
        let diagnostics = Diagnostics::in_memory();
        let exchange = Exchange::new(&request, Some(&reply));
        exchange.record(
            &diagnostics,
            "stdio",
            "bridge",
            Duration::ZERO,
            Ok("written"),
        );
        exchange.record(
            &diagnostics,
            "stdio",
            "bridge",
            Duration::from_secs(1),
            Ok("written"),
        );
        exchange.record(
            &diagnostics,
            "stdio",
            "bridge",
            Duration::ZERO,
            Err("write_failed"),
        );
        exchange.record(
            &diagnostics,
            "stdio",
            "forward_failed",
            Duration::ZERO,
            Ok("written"),
        );

        let temp = tempfile::tempdir().unwrap();
        let report = temp.path().join("report.jsonl");
        assert_eq!(diagnostics.export(&report).unwrap().records, 3);
        let rows = std::fs::read_to_string(report).unwrap();
        assert!(
            rows.contains("\"level\":\"warn\",\"event\":\"mcp.exchange\",\"fields\":{\"ok\":true")
        );
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! Live MCP server lifecycle, request handling and UI effects.

use std::sync::Arc;
use std::time::Instant;

use super::AradForgeApp;
use crate::service::diagnostics::{Field, Level};
use crate::service::mcp::tools::handle_while_busy;
use crate::service::mcp::{
    Exchange, McpBridgeServer, McpHostContext, McpUiEffect, describe_gui_call,
    handle_jsonrpc_message,
};

impl AradForgeApp {
    pub(crate) fn sync_mcp_bridge_with_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        if !self.enable_live_services {
            return;
        }
        if self.prefs.mcp_enabled {
            if self.ai.bridge.is_none() && !self.ai.mcp_start_failed {
                match McpBridgeServer::start(self.prefs.mcp_port, true, wake) {
                    Ok(server) => {
                        let port = server.port();
                        self.diagnostics.outcome(
                            "mcp.bridge_start",
                            true,
                            [("port", Field::Count(port.into()))],
                        );
                        self.session
                            .logs
                            .push(format!("[MCP] 内置服务已启动：http://127.0.0.1:{port}/mcp"));
                        self.ai.bridge = Some(server);
                    }
                    Err(err) => {
                        self.diagnostics.outcome(
                            "mcp.bridge_start",
                            false,
                            [("port", Field::Count(self.prefs.mcp_port.into()))],
                        );
                        self.ai.mcp_start_failed = true;
                        self.session.logs.push(format!("[MCP] 启动失败：{err}"));
                    }
                }
            }
        } else {
            self.ai.mcp_start_failed = false;
            self.stop_mcp_bridge();
        }
    }

    pub(super) fn stop_mcp_bridge(&mut self) {
        if let Some(mut server) = self.ai.bridge.take() {
            server.stop();
            if let Some(ref tr) = self.ai.tracer {
                tr.record_stopped();
            }
            self.session.logs.push("[MCP] 内置服务已停止".into());
            self.diagnostics.record(Level::Info, "mcp.bridge_stop", []);
        }
    }

    pub(super) fn process_mcp_requests(&mut self) {
        let mut pending = Vec::new();
        if let Some(ref bridge) = self.ai.bridge {
            while let Some(req) = bridge.try_recv() {
                pending.push(req);
            }
        }
        if pending.is_empty() {
            return;
        }

        let live_port = self.current_mcp_port();
        for req in pending {
            self.track_editor_edits();
            let active_dirty_path = self
                .session
                .selected_path
                .clone()
                .filter(|_| self.editor.is_dirty());
            let dirty_paths: Vec<_> = active_dirty_path
                .as_deref()
                .into_iter()
                .chain(self.document_groups.draft_paths())
                .chain(self.game_data.dirty_paths())
                .collect();
            let cursor = self
                .session
                .selected_path
                .as_ref()
                .map(|_| self.editor.cursor_snapshot());
            let mut ctx = McpHostContext {
                session: &mut self.session,
                editor_dirty_paths: &dirty_paths,
                cursor,
                mcp_port: live_port,
                effects: Vec::new(),
            };
            let started = Instant::now();
            let pending_trace = self
                .ai
                .tracer
                .as_ref()
                .map(|tr| tr.begin_exchange(&req.payload))
                .unwrap_or_default();
            let resp = if self.jobs.is_saving() {
                handle_while_busy(&req.payload, "正在另存封包，请稍后重试")
            } else if self.recovery.has_pending_record() {
                handle_while_busy(&req.payload, "请先处理当前封包的恢复记录")
            } else {
                handle_jsonrpc_message(&req.payload, Some(&mut ctx))
            };
            let elapsed = started.elapsed();
            let elapsed_ms = elapsed.as_secs_f64() * 1000.0;
            let exchange = Exchange::new(&req.payload, resp.as_ref());
            let effects = ctx.effects;
            if let Some(ref tr) = self.ai.tracer {
                tr.finish_exchange(&pending_trace, resp.as_ref(), elapsed_ms);
            }
            let log_line = describe_gui_call(&req.payload, resp.as_ref(), elapsed_ms);
            let delivered = req
                .reply_tx
                .send(resp)
                .map(|()| "reply_queued")
                .map_err(|_| "receiver_closed");
            exchange.record(&self.diagnostics, "http", "gui", elapsed, delivered);

            if let Some(line) = log_line {
                if self.ai.recent_mcp_calls.len() >= 20 {
                    self.ai.recent_mcp_calls.remove(0);
                }
                self.ai.recent_mcp_calls.push(line);
            }

            for eff in effects {
                match eff {
                    McpUiEffect::OpenFile { path, line0 } => {
                        if !self.dirty {
                            self.active_tab = 0;
                            self.navigate_to(&path, line0);
                        }
                    }
                    McpUiEffect::SyncReloaded(doc) => {
                        if !self.dirty {
                            self.editor.set_diagnostics(Vec::new());
                            self.sync_editor_document(doc);
                        }
                    }
                    McpUiEffect::AnnotationsChanged => {
                        self.tag_filter_cache = None;
                        self.sync_convenience_to_ui();
                        self.refresh_selected_file();
                    }
                    McpUiEffect::Toast(msg) => {
                        self.ai.pending_toasts.push(msg);
                    }
                }
            }
        }
    }
}

// SPDX-License-Identifier: GPL-3.0-only
//! MCP edits and CLI batch preparation, application and replay.

use std::collections::HashSet;

use crate::core::archive::Source;
use crate::core::text::{JsonValue, TextEncoding};
use crate::service::history::HistoryKind;
use crate::service::session::{
    AiEditSuccess, BatchFileEdit, DryRunFileResult, FileOpKind, WorkspaceSession,
};

use super::{McpHostContext, McpUiEffect, plan, publication, validation};

pub(super) fn tool_edit_file(
    args: &JsonValue,
    ctx: &mut McpHostContext<'_>,
) -> Result<JsonValue, String> {
    let request = validation::edit_request(args, ctx.session.selected_path.as_deref())?;
    execute_edit(request, ctx)
}

fn execute_edit(
    request: validation::EditRequest<'_>,
    ctx: &mut McpHostContext<'_>,
) -> Result<JsonValue, String> {
    let validation::EditRequest {
        items,
        is_batch,
        dry_run,
        raw_links,
        open_in_editor,
        reason,
    } = request;
    let first_ai_step = ctx.session.history.active_ai_steps() == 0;

    let encoding_warning = check_tw_big5_encoding_warning(ctx.session, &items);

    if dry_run {
        let results = ctx.session.dry_run_ai_batch_edits(&items, !raw_links)?;
        let all_passed = results.iter().all(|r| r.passed);
        let files_json: Vec<JsonValue> = results.into_iter().map(dry_run_result_to_json).collect();
        let mut resp = vec![
            ("ok", JsonValue::Bool(all_passed)),
            ("dry_run", JsonValue::Bool(true)),
            ("passed", JsonValue::Bool(all_passed)),
            ("files", JsonValue::Array(files_json)),
        ];
        if !all_passed {
            resp.push(("error_code", JsonValue::String("preflight_failed".into())));
        }
        if let Some(w) = encoding_warning {
            resp.push(("encoding_warning", JsonValue::String(w)));
        }
        if let Some(hint) = build_dynamic_lst_hint(ctx.session, &items) {
            resp.push(("lst_hint", JsonValue::String(hint)));
        }
        return Ok(JsonValue::obj(resp));
    }

    let reason =
        reason.ok_or("缺少 `reason` 参数：请提供简明中文修改原因以便在编辑器历史中审计")?;

    for it in &items {
        if ctx.editor_dirty_paths.contains(&it.path.as_str()) {
            return Err(format!(
                "文件 {} 在编辑器中存在用户尚未应用的手动修改（dirty），请先提示用户在 AradForge 中按 Ctrl+S 应用或放弃后再由 AI 修改。",
                it.path
            ));
        }
    }

    let before = ctx.session.history.cursor;
    let (results, reloaded) = ctx
        .session
        .apply_ai_batch_edits(&items, !raw_links, reason)?;

    let first_openable = results.iter().find(|r| r.kind != HistoryKind::FileDelete);
    if let Some(first) = first_openable {
        if open_in_editor {
            ctx.effects.push(McpUiEffect::OpenFile {
                path: first.path.clone(),
                line0: first.line0,
            });
        } else if reloaded.is_some() {
            ctx.effects.push(McpUiEffect::SyncReloaded(reloaded));
        }
    } else if reloaded.is_some() {
        ctx.effects.push(McpUiEffect::SyncReloaded(reloaded));
    }

    let lst_hint = build_dynamic_lst_hint(ctx.session, &items);
    plan::record(ctx.session, before, items, raw_links);

    let mut resp = if is_batch || results.len() > 1 {
        ctx.effects.push(McpUiEffect::Toast(format!(
            "AI 已事务变更 {} 个文件（{}）",
            results.len(),
            reason
        )));
        let files: Vec<JsonValue> = results
            .into_iter()
            .map(|r| JsonValue::obj(edit_result_fields(r)))
            .collect();
        vec![
            ("ok", JsonValue::Bool(true)),
            ("count", JsonValue::Number(files.len() as f64)),
            ("files", JsonValue::Array(files)),
        ]
    } else {
        let res = results.into_iter().next().expect("non-empty batch");
        let short = res.path.rsplit('/').next().unwrap_or(&res.path);
        ctx.effects.push(McpUiEffect::Toast(format!(
            "AI 已变更 {short}：{}",
            res.summary
        )));
        let mut fields = vec![("ok", JsonValue::Bool(true))];
        fields.extend(edit_result_fields(res));
        fields
    };
    resp.extend(transaction_fields(ctx.session, before));
    resp.push(("persistence", JsonValue::String("in_memory".into())));
    resp.push(("reason", JsonValue::String(reason.to_owned())));
    if let Some(h) = lst_hint {
        resp.push(("lst_hint", JsonValue::String(h)));
    }
    if let Some(w) = encoding_warning {
        resp.push(("encoding_warning", JsonValue::String(w)));
    }
    if first_ai_step {
        resp.push((
            "reminder",
            JsonValue::String(publication::reminder(ctx.session).into()),
        ));
    }
    Ok(JsonValue::obj(resp))
}

pub struct CliEditReport {
    pub preview: JsonValue,
    pub applied: Option<JsonValue>,
    pub deleted_paths: Vec<String>,
}

/// Compiles the batch once, then optionally applies those exact bytes in memory.
/// Publication of a verified output archive is the CLI caller's responsibility.
pub fn edit_file_cli(
    batch: &[JsonValue],
    session: &mut WorkspaceSession,
    reason: &str,
    apply: bool,
) -> Result<CliEditReport, String> {
    CliEditBatch::parse(batch, reason)?.run(session, apply)
}

/// Validated CLI input. The one-shot CLI can release the plan JSON before
/// opening a large archive; replay need not clone a transaction into MCP JSON.
pub struct CliEditBatch {
    items: Vec<BatchFileEdit>,
    reason: String,
}

impl CliEditBatch {
    pub fn parse(batch: &[JsonValue], reason: &str) -> Result<Self, String> {
        let reason = reason.trim();
        if reason.is_empty() {
            return Err("编辑原因不能为空".into());
        }
        Ok(Self {
            items: validation::batch(batch)?,
            reason: reason.to_owned(),
        })
    }

    pub fn replay(
        self,
        raw_links: bool,
        ctx: &mut McpHostContext<'_>,
    ) -> Result<JsonValue, String> {
        let request = validation::EditRequest {
            items: self.items,
            is_batch: true,
            dry_run: false,
            raw_links,
            open_in_editor: false,
            reason: Some(&self.reason),
        };
        execute_edit(request, ctx)
    }

    pub fn run(self, session: &mut WorkspaceSession, apply: bool) -> Result<CliEditReport, String> {
        let Self { items, reason } = self;
        let mut hints = Vec::new();
        if let Some(warning) = check_tw_big5_encoding_warning(session, &items) {
            hints.push(("encoding_warning", JsonValue::String(warning)));
        }
        if let Some(hint) = build_dynamic_lst_hint(session, &items) {
            hints.push(("lst_hint", JsonValue::String(hint)));
        }
        let mut fields = vec![("dry_run", JsonValue::Bool(true))];
        let prepared = match session.prepare_ai_batch_edits(&items, false) {
            Ok(prepared) => prepared,
            Err(error) => {
                fields.extend([
                    ("ok", JsonValue::Bool(false)),
                    ("passed", JsonValue::Bool(false)),
                    ("error_code", JsonValue::String("preflight_failed".into())),
                    ("error", JsonValue::String(error)),
                ]);
                fields.extend(hints);
                return Ok(CliEditReport {
                    preview: JsonValue::obj(fields),
                    applied: None,
                    deleted_paths: Vec::new(),
                });
            }
        };
        let preview_files = prepared.preview();
        let passed = preview_files.iter().all(|file| file.passed);
        fields.extend([
            ("ok", JsonValue::Bool(passed)),
            ("passed", JsonValue::Bool(passed)),
            (
                "files",
                JsonValue::Array(
                    preview_files
                        .into_iter()
                        .map(dry_run_result_to_json)
                        .collect(),
                ),
            ),
        ]);
        if !passed {
            fields.push(("error_code", JsonValue::String("preflight_failed".into())));
        }
        fields.extend(hints);

        let applied = if apply && passed {
            let before = session.history.cursor;
            let (results, _) = session.commit_ai_batch_edits(prepared, &reason)?;
            let files: Vec<_> = results
                .into_iter()
                .map(|result| JsonValue::obj(edit_result_fields(result)))
                .collect();
            let mut fields = vec![
                ("ok", JsonValue::Bool(true)),
                ("count", JsonValue::Number(files.len() as f64)),
                ("files", JsonValue::Array(files)),
                ("reason", JsonValue::String(reason)),
            ];
            fields.extend(transaction_fields(session, before));
            Some(JsonValue::obj(fields))
        } else {
            None
        };
        Ok(CliEditReport {
            preview: JsonValue::obj(fields),
            applied,
            deleted_paths: items
                .into_iter()
                .filter_map(|item| matches!(item.op, FileOpKind::Delete).then_some(item.path))
                .collect(),
        })
    }
}

fn dry_run_result_to_json(r: DryRunFileResult) -> JsonValue {
    let diags: Vec<JsonValue> = r
        .diagnostics
        .into_iter()
        .map(|(line, msg)| {
            JsonValue::obj(vec![
                ("line", JsonValue::Number(line as f64)),
                ("message", JsonValue::String(msg)),
            ])
        })
        .collect();
    JsonValue::obj(vec![
        ("path", JsonValue::String(r.path)),
        ("kind", JsonValue::String(r.kind.label().to_owned())),
        ("passed", JsonValue::Bool(r.passed)),
        ("summary", JsonValue::String(r.summary)),
        ("changed_line", JsonValue::Number((r.line0 + 1) as f64)),
        ("compiled_bytes", JsonValue::Number(r.byte_len as f64)),
        ("diagnostics", JsonValue::Array(diags)),
    ])
}

fn transaction_fields(session: &WorkspaceSession, before: usize) -> Vec<(&'static str, JsonValue)> {
    let mut fields = vec![
        ("history_before", JsonValue::Number(before as f64)),
        (
            "history_after",
            JsonValue::Number(session.history.cursor as f64),
        ),
    ];
    if let Some(id) = session.history.last_transaction_id() {
        fields.push(("transaction_id", JsonValue::Number(id as f64)));
    }
    fields
}

fn edit_result_fields(r: AiEditSuccess) -> Vec<(&'static str, JsonValue)> {
    vec![
        ("step_no", JsonValue::Number(r.step_no as f64)),
        ("path", JsonValue::String(r.path)),
        ("kind", JsonValue::String(r.kind.label().to_owned())),
        ("summary", JsonValue::String(r.summary)),
        ("changed_line", JsonValue::Number((r.line0 + 1) as f64)),
        ("compiled_bytes", JsonValue::Number(r.byte_len as f64)),
    ]
}

fn build_dynamic_lst_hint(session: &WorkspaceSession, items: &[BatchFileEdit]) -> Option<String> {
    let created = items
        .iter()
        .filter(|it| matches!(it.op, FileOpKind::Create { .. }) && !it.path.ends_with(".lst"));
    created.clone().next()?;
    let touched_lst_tops: HashSet<&str> = items
        .iter()
        .filter(|it| it.path.ends_with(".lst") && !matches!(it.op, FileOpKind::Delete))
        .filter_map(|it| it.path.split_once('/').map(|(top, _)| top))
        .collect();
    let deleted: HashSet<&str> = items
        .iter()
        .filter(|it| matches!(it.op, FileOpKind::Delete))
        .map(|it| it.path.as_str())
        .collect();
    let cli_registries = if session.tree.is_none() {
        session
            .source
            .as_ref()
            .map(|source| {
                source
                    .read()
                    .unwrap_or_else(|err| err.into_inner())
                    .matching_paths(|path| {
                        path.ends_with(".lst")
                            && path.matches('/').count() == 1
                            && !deleted.contains(path)
                    })
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let cli_tops: HashSet<_> = cli_registries
        .iter()
        .filter_map(|path| path.split_once('/').map(|(top, _)| top))
        .collect();
    let mut hints = Vec::new();
    for it in created {
        let Some((top, rel_under_top)) = it.path.split_once('/') else {
            continue;
        };
        if touched_lst_tops.contains(top) || rel_under_top.is_empty() {
            continue;
        }
        let mut has_top_lst = cli_tops.contains(top);
        if !has_top_lst && let Some(t) = session.tree.as_ref() {
            t.for_each_dir_file(top, |_, full| {
                if !has_top_lst && full.ends_with(".lst") && !deleted.contains(full) {
                    has_top_lst = true;
                }
            });
        }
        if has_top_lst {
            hints.push(format!(
                "新建 `{}` 如需在 `{top}/*.lst` 生效，登记路径请写 `{rel_under_top}`（勿重复加 `{top}/` 前缀）",
                it.path
            ));
        }
    }
    (!hints.is_empty()).then(|| hints.join("；"))
}

fn check_tw_big5_encoding_warning(
    session: &WorkspaceSession,
    items: &[BatchFileEdit],
) -> Option<String> {
    let is_tw = session.source.as_ref().is_some_and(|arc| {
        let g = arc.read().unwrap_or_else(|e| e.into_inner());
        matches!(&*g, Source::Classic(pack) if pack.encoding == TextEncoding::TW)
    });
    if !is_tw {
        return None;
    }
    let has_non_big5 = |text: &str| {
        text.chars().any(|ch| {
            !ch.is_ascii()
                && !('\u{F700}'..='\u{F7FF}').contains(&ch)
                && !TextEncoding::TW.can_encode(&ch.to_string())
        })
    };
    let flagged = items.iter().any(|it| {
        it.content.as_deref().is_some_and(has_non_big5)
            || it.edits.iter().any(|e| has_non_big5(&e.new_text))
    });
    flagged.then(|| {
        "当前封包为 TW/Big5 繁体编码，写入文本含非 Big5 字符（如简体字或 `·`），台服客户端可能显示乱码，建议改用繁体中文（如 `項鍊`/`後跳`/`冷卻`）。".to_owned()
    })
}

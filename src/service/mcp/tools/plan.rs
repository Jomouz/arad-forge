// SPDX-License-Identifier: GPL-3.0-only
//! Export only complete transactions in the active branch. Keep edits in order, even
//! when several transactions affect the same file, and never serialize host paths.
use crate::core::text::JsonValue;
use crate::core::text::json::MAX_JSON_FRAME_BYTES;
use crate::service::history::{EditHistory, StepMutation};
use crate::service::session::{
    BatchFileEdit, FileOpKind, ReplayTransaction, WorkspaceHost, WorkspaceSession,
};

pub(super) const TOO_LARGE: &str = "计划超过 16 MiB，请减少事务或使用已授权的 pvf_save_as";

pub const SCHEMA: &str = "arad-forge/plan-v1";

fn text(value: &str) -> JsonValue {
    JsonValue::String(value.to_owned())
}

pub(super) fn available(session: &WorkspaceSession) -> bool {
    matches!(session.host, WorkspaceHost::Standalone { .. }) && session.source_can_edit
}

pub(super) fn schema() -> JsonValue {
    JsonValue::obj(vec![
        ("name", text("pvf_export_plan")),
        ("title", text("Export CLI plan")),
        (
            "description",
            text("返回当前 PVF 事务计划，供 edit --plan 回放。"),
        ),
        (
            "inputSchema",
            JsonValue::obj(vec![
                ("type", text("object")),
                ("additionalProperties", JsonValue::Bool(false)),
            ]),
        ),
        (
            "annotations",
            JsonValue::obj(vec![("readOnlyHint", JsonValue::Bool(true))]),
        ),
    ])
}

pub(super) fn record(
    session: &mut WorkspaceSession,
    start: usize,
    items: Vec<BatchFileEdit>,
    raw_links: bool,
) {
    let WorkspaceHost::Standalone { journal, .. } = &mut session.host else {
        return;
    };
    let Some(id) = session.history.last_transaction_id() else {
        return;
    };
    // Retain an earlier split batch as a sentinel: partial transactions must not be exported.
    journal.truncate(journal.partition_point(|t| t.start < start));
    journal.push(ReplayTransaction {
        start,
        id,
        first_step_id: session.history.steps[start].id,
        items,
        raw_links,
    });
}

fn operation(item: &BatchFileEdit) -> JsonValue {
    let mut fields = vec![("path", text(&item.path))];
    let kind = match &item.op {
        FileOpKind::Edit => "edit",
        FileOpKind::Delete => "delete",
        FileOpKind::Create { clone_from } => {
            if let Some(template) = clone_from {
                fields.push(("clone_from", text(template)));
            }
            "create"
        }
    };
    fields.push(("op", text(kind)));
    if let Some(content) = &item.content {
        fields.push(("content", text(content)));
    }
    if !item.edits.is_empty() {
        fields.push((
            "edits",
            JsonValue::Array(
                item.edits
                    .iter()
                    .map(|p| {
                        JsonValue::obj(vec![
                            ("old_text", text(&p.old_text)),
                            ("new_text", text(&p.new_text)),
                            ("replace_all", JsonValue::Bool(p.replace_all)),
                        ])
                    })
                    .collect(),
            ),
        ));
    }
    JsonValue::obj(fields)
}

/// Accidental conflict detection, not authentication. Null is absent, not zero bytes.
pub fn checks(history: &EditHistory, range: std::ops::Range<usize>) -> Result<JsonValue, String> {
    fn digest(bytes: Option<&[u8]>) -> JsonValue {
        bytes.map_or(JsonValue::Null, |b| {
            JsonValue::String(format!("{}:{:08x}", b.len(), crc32fast::hash(b)))
        })
    }
    let steps = history.steps.get(range.clone()).ok_or("计划历史范围无效")?;
    let mut rows = Vec::with_capacity(steps.len());
    for (index, step) in range.zip(steps) {
        if let StepMutation::FileBytes { before, after } = step.mutation() {
            let mut row = vec![
                text(&step.path),
                digest(before.as_deref()),
                digest(after.as_deref()),
            ];
            if let Some(crc) = history.string_delta_crc32(index) {
                row.push(JsonValue::String(format!("strings:{crc:08x}")));
            }
            rows.push(JsonValue::Array(row));
        }
    }
    Ok(JsonValue::Array(rows))
}

pub(super) fn export(args: &JsonValue, session: &WorkspaceSession) -> Result<JsonValue, String> {
    let WorkspaceHost::Standalone { journal, .. } = &session.host else {
        return Err("仅独立 MCP 可导出计划".into());
    };
    if !args.as_object().is_some_and(|o| o.is_empty()) {
        return Err("pvf_export_plan 不接受参数".into());
    }
    session.history.ensure_complete_transactions()?;
    let active = &session.history.steps[..session.history.cursor];
    let mut transactions = Vec::new();
    let mut covered = 0;
    // Multiple legal input frames may accumulate into a huge journal. Bound
    // the copied text before constructing its JSON tree. The transport checks
    // the exact encoded length including escapes and metadata afterwards.
    let mut remaining = MAX_JSON_FRAME_BYTES;
    for t in journal.iter().take_while(|t| t.start < active.len()) {
        let end = t.start + t.items.len();
        let steps = active
            .get(t.start..end)
            .filter(|steps| {
                steps
                    .iter()
                    .enumerate()
                    .all(|(i, step)| step.id == t.first_step_id + i)
            })
            .ok_or("历史中含部分撤销的事务，完整撤回或重做该批次后再导出")?;
        let reason = steps[0].note.as_deref().unwrap_or("MCP 编辑");
        remaining = remaining.checked_sub(reason.len()).ok_or(TOO_LARGE)?;
        for item in &t.items {
            let mut size = item.path.len() + item.content.as_ref().map_or(0, String::len);
            if let FileOpKind::Create {
                clone_from: Some(template),
            } = &item.op
            {
                size += template.len();
            }
            for patch in &item.edits {
                size += patch.old_text.len() + patch.new_text.len();
            }
            remaining = remaining.checked_sub(size).ok_or(TOO_LARGE)?;
        }
        transactions.push(JsonValue::obj(vec![
            ("id", JsonValue::Number(t.id as f64)),
            ("reason", text(reason)),
            ("raw_links", JsonValue::Bool(t.raw_links)),
            (
                "batch",
                JsonValue::Array(t.items.iter().map(operation).collect()),
            ),
            ("checks", checks(&session.history, t.start..end)?),
        ]));
        covered += steps.len();
    }
    if covered == 0 {
        return Err("当前没有可导出的文件修改".into());
    }
    if covered
        != active
            .iter()
            .filter(|step| matches!(step.mutation(), StepMutation::FileBytes { .. }))
            .count()
    {
        return Err("历史中有不可重放的文件修改".into());
    }
    let fingerprint = session
        .source
        .as_ref()
        .ok_or("未打开封包")?
        .read()
        .map_err(|_| "无法锁定封包")?
        .plan_fingerprint()?;
    Ok(JsonValue::obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("persistence", text("exported")),
        (
            "plan",
            JsonValue::obj(vec![
                ("schema", text(SCHEMA)),
                ("source", JsonValue::String(fingerprint)),
                ("transactions", JsonValue::Array(transactions)),
            ]),
        ),
    ]))
}

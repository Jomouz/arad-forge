// SPDX-License-Identifier: GPL-3.0-only
//! History rollback and per-step diff previews for workspace status.

use crate::core::archive::{DecompileMode, Rendered, Source};
use crate::core::text::JsonValue;
use crate::service::history::StepMutation;

use super::{McpHostContext, McpUiEffect, validation};

pub(super) fn tool_rollback_history(
    args: &JsonValue,
    ctx: &mut McpHostContext<'_>,
) -> Result<JsonValue, String> {
    validation::validate_keys(args, &["mode", "target_step"], "历史回退")?;
    if let Some(dirty) = ctx.editor_dirty_paths.first() {
        return Err(format!(
            "文件 {dirty} 在编辑器中存在用户尚未应用的手动修改（dirty），请先提示用户在 AradForge 中按 Ctrl+S 应用或放弃后再执行历史回退。"
        ));
    }
    let mode = validation::optional_text(args, "mode")?.unwrap_or("last_ai_batch");
    if mode != "to_step" && args.get("target_step").is_some() {
        return Err("target_step 仅用于 mode=to_step".into());
    }
    let (msg, doc) = match mode {
        "last_ai_batch" => {
            let (m, _reverted, doc) = ctx.session.rollback_last_ai_batch()?;
            (m, doc)
        }
        "last_transaction" => {
            let target = ctx
                .session
                .history
                .last_transaction_target()
                .ok_or("当前没有可撤回的 AI 事务")?;
            ctx.session.checkout_history(target)?
        }
        "last_step" => {
            if ctx.session.history.cursor == 0 {
                return Err("当前已在初始状态，无可撤回步骤".into());
            }
            let target = ctx.session.history.cursor - 1;
            ctx.session.checkout_history(target)?
        }
        "to_step" => {
            let target = args
                .get("target_step")
                .and_then(JsonValue::as_i64)
                .and_then(|n| usize::try_from(n).ok())
                .ok_or("mode=\"to_step\" 时必须提供 `target_step`（0 表示还原全部）")?;
            ctx.session.checkout_history(target)?
        }
        other => {
            return Err(format!(
                "未知回退模式 `{other}`（支持 last_ai_batch/last_transaction/last_step/to_step）"
            ));
        }
    };
    ctx.effects.push(McpUiEffect::AnnotationsChanged);
    ctx.effects.push(McpUiEffect::SyncReloaded(doc));
    ctx.effects.push(McpUiEffect::Toast(msg.clone()));

    Ok(JsonValue::obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("message", JsonValue::String(msg)),
        (
            "cursor",
            JsonValue::Number(ctx.session.history.cursor as f64),
        ),
    ]))
}

pub(super) fn build_step_diff_preview(
    source: Option<&Source>,
    path: &str,
    mutation: &StepMutation,
) -> JsonValue {
    match mutation {
        StepMutation::FileBytes { before, after } => {
            let before_len = before.as_ref().map(Vec::len).unwrap_or(0);
            let after_len = after.as_ref().map(Vec::len).unwrap_or(0);
            let mut snippet = format!("bytes: {before_len} -> {after_len}");
            if let Some(guard) = source {
                let render_text = |bytes: &Option<Vec<u8>>| -> String {
                    let Some(b) = bytes.as_ref() else {
                        return String::new();
                    };
                    let mode = if matches!(guard, Source::Nkpi(_) | Source::Protected(_)) {
                        DecompileMode::NkpiTokens
                    } else {
                        DecompileMode::Structured
                    };
                    match guard.render_bytes(path, b, mode, false) {
                        Rendered::Script { text, .. } | Rendered::Text { text, .. } => text,
                        _ => String::new(),
                    }
                };
                let b_txt = render_text(before);
                let a_txt = render_text(after);
                if !b_txt.is_empty() || !a_txt.is_empty() {
                    let diffs = compact_line_diff(&b_txt, &a_txt, 16, true);
                    if !diffs.is_empty() {
                        snippet = diffs.join("\n");
                    }
                }
            }
            JsonValue::String(snippet)
        }
        StepMutation::Annotations {
            before_json,
            after_json,
        } => {
            let diffs = compact_line_diff(before_json, after_json, 16, false);
            JsonValue::String(if diffs.is_empty() {
                "书签快照无文本变化".into()
            } else {
                diffs.join("\n")
            })
        }
    }
}

/// Shift-resilient compact line diff (common prefix/suffix + 8-line lookahead resync) so
/// inserting or deleting lines does not mark the entire rest of the file as changed.
fn compact_line_diff(
    before: &str,
    after: &str,
    max_entries: usize,
    with_lines: bool,
) -> Vec<String> {
    let b: Vec<&str> = before.lines().collect();
    let a: Vec<&str> = after.lines().collect();
    let mut prefix = 0usize;
    let min_len = b.len().min(a.len());
    while prefix < min_len && b[prefix] == a[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (min_len - prefix) && b[b.len() - 1 - suffix] == a[a.len() - 1 - suffix] {
        suffix += 1;
    }
    let b_end = b.len() - suffix;
    let a_end = a.len() - suffix;

    let mut diffs = Vec::new();
    let mut i = prefix;
    let mut j = prefix;
    while i < b_end || j < a_end {
        if diffs.len() >= max_entries {
            diffs.push("...（其余差异已省略）".to_owned());
            break;
        }
        if i < b_end && j < a_end && b[i] == a[j] {
            i += 1;
            j += 1;
            continue;
        }
        let mut resynced = false;
        for step in 1..=8 {
            if j + step < a_end && i < b_end && b[i] == a[j + step] {
                for k in 0..step {
                    if diffs.len() >= max_entries {
                        break;
                    }
                    let line = a[j + k];
                    diffs.push(if with_lines {
                        format!("+L{}: {line}", j + k + 1)
                    } else {
                        format!("+ {line}")
                    });
                }
                j += step;
                resynced = true;
                break;
            }
            if i + step < b_end && j < a_end && b[i + step] == a[j] {
                for k in 0..step {
                    if diffs.len() >= max_entries {
                        break;
                    }
                    let line = b[i + k];
                    diffs.push(if with_lines {
                        format!("-L{}: {line}", i + k + 1)
                    } else {
                        format!("- {line}")
                    });
                }
                i += step;
                resynced = true;
                break;
            }
        }
        if resynced {
            continue;
        }
        if i < b_end {
            diffs.push(if with_lines {
                format!("-L{}: {}", i + 1, b[i])
            } else {
                format!("- {}", b[i])
            });
            i += 1;
        }
        if j < a_end && diffs.len() < max_entries {
            diffs.push(if with_lines {
                format!("+L{}: {}", j + 1, a[j])
            } else {
                format!("+ {}", a[j])
            });
            j += 1;
        }
    }
    diffs
}

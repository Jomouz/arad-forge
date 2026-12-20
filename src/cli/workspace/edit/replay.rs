// SPDX-License-Identifier: GPL-3.0-only
//! A replay always works against a fresh, disposable session. No publication until
//! every transaction has been recompiled and its before/after checks agree.
use std::path::Path;

use arad_forge::core::text::JsonValue;
use arad_forge::service::WorkspaceSession;
use arad_forge::service::mcp::tools::{CliEditBatch, plan};

use super::super::local_context;
use super::{Args, open_cli_source, print_payload, string, validate_keys};

pub(super) fn run(args: &Args<'_>, doc: &JsonValue, output: Option<&Path>) -> Result<(), String> {
    validate_keys(doc, &["schema", "source", "transactions"], "绑定计划")?;
    if doc.get_str("schema") != Some(plan::SCHEMA) {
        return Err("不支持此编辑计划版本".into());
    }
    if args.flag("--reason") {
        return Err("绑定计划自带每笔事务的 reason，不能另行指定".into());
    }
    let transactions = doc
        .get("transactions")
        .and_then(JsonValue::as_array)
        .filter(|v| !v.is_empty())
        .ok_or("计划缺少事务")?;
    let (src, _) = open_cli_source(args)?;
    args.progress.phase("正在核对源包指纹与编码");
    if doc.get_str("source") != Some(src.plan_fingerprint()?.as_str()) {
        args.error_code.set("source_mismatch");
        return Err("源包指纹或编码不符，拒绝回放".into());
    }
    args.error_code.set("replay_failed");
    let mut session = WorkspaceSession::for_cli(src, false);
    let mut last_id = 0;
    let mut reports = Vec::new();
    args.progress.phase("正在回放并核验编辑事务");
    for tx in transactions {
        validate_keys(
            tx,
            &["id", "reason", "raw_links", "batch", "checks"],
            "事务",
        )?;
        let id = tx
            .get("id")
            .and_then(JsonValue::as_i64)
            .filter(|&n| n > last_id)
            .ok_or("事务编号缺失或顺序无效")?;
        last_id = id;
        // Unlike an interactive edit, plan-v1 must pin the link rendering mode.
        let raw_links = tx
            .get("raw_links")
            .and_then(JsonValue::as_bool)
            .ok_or_else(|| format!("事务 {id} 必须提供布尔值 raw_links"))?;
        let batch = tx
            .get("batch")
            .and_then(JsonValue::as_array)
            .ok_or("事务缺少 batch 数组")?;
        let reason = tx.get_str("reason").ok_or("事务缺少字符串 reason")?;
        let before = session.history.cursor;
        let result = CliEditBatch::parse(batch, reason)
            .and_then(|edit| edit.replay(raw_links, &mut local_context(&mut session)))
            .map_err(|e| format!("事务 {id} 回放失败: {e}"))?;
        let checks = plan::checks(&session.history, before..session.history.cursor)?;
        if tx.get("checks") != Some(&checks) {
            return Err(format!("事务 {id} 原文或编译结果不一致，拒绝另存"));
        }
        if args.flag("--detail") {
            reports.push(result);
        }
    }
    let mut fields = vec![
        ("ok", JsonValue::Bool(true)),
        ("passed", JsonValue::Bool(true)),
        ("dry_run", JsonValue::Bool(output.is_none())),
        (
            "transaction_count",
            JsonValue::Number(transactions.len() as f64),
        ),
        (
            "count",
            JsonValue::Number(session.history.active_modified_files() as f64),
        ),
    ];
    if !reports.is_empty() {
        fields.push(("transactions", JsonValue::Array(reports)));
    }
    if let Some(path) = output {
        args.error_code.set("publish_failed");
        args.progress.phase("正在另存并校验新封包");
        let verification = session.save_verified_copy(path)?;
        args.progress.note("已另存并通过校验");
        fields.push(("output", string(&path.to_string_lossy())));
        fields.push(("verification", JsonValue::String(verification)));
        fields.push(("persistence", string("verified")));
    } else {
        args.progress.note("回放预检通过 · 未写入封包。");
    }
    print_payload(&JsonValue::obj(fields), args);
    Ok(())
}

// SPDX-License-Identifier: GPL-3.0-only
use std::fs;
use std::io::{self, Read};
use std::path::Path;

use arad_forge::core::text::{JsonValue, parse_json};
use arad_forge::service::WorkspaceSession;
use arad_forge::service::cli_progress::EOF_KEYS;
use arad_forge::service::mcp::tools::validation::optional_text;
pub(super) use arad_forge::service::mcp::tools::validation::validate_keys;
use arad_forge::service::mcp::tools::{CliEditBatch, CliEditReport};

use super::{Args, open_cli_source, print_payload, string};

mod replay;

pub(super) fn run(args: &Args<'_>) -> Result<(), String> {
    args.error_code.set("invalid_arguments");
    let output = args.value("--output").map(Path::new);
    if args.flag("--dry-run") && output.is_some() {
        return Err("--dry-run 与 --output 请二选一".into());
    }
    if let Some(output) = output {
        match fs::symlink_metadata(output) {
            Ok(_) => {
                args.error_code.set("output_exists");
                return Err(format!(
                    "输出路径已存在，请另选一个文件名: {}",
                    output.display()
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("无法检查输出路径 {}: {err}", output.display())),
        }
    }
    args.error_code.set("invalid_plan");
    let plan = load_plan(args)?;
    if let Some(plan) = plan.as_ref().filter(|p| p.get("schema").is_some()) {
        return replay::run(args, plan, output);
    }
    let batch = load_edit_spec(args, plan.as_ref())?;
    drop(plan);
    let (source, _) = open_cli_source(args)?;
    let mut session = WorkspaceSession::for_cli(source, false);
    args.error_code.set("preflight_failed");
    args.progress.phase(if output.is_some() {
        "正在预检并在内存中应用修改"
    } else {
        "正在预检，不写入封包"
    });
    let CliEditReport {
        preview: mut dry_run,
        applied,
        ..
    } = batch.run(&mut session, output.is_some())?;
    let passed = dry_run.get_bool("passed", false);
    let detail = args.flag("--detail");
    let (Some(output), Some(JsonValue::Object(mut fields))) = (output, applied) else {
        if !detail {
            compact_preview(&mut dry_run);
        }
        print_payload(&dry_run, args);
        if !passed {
            return Err("预检失败，封包未写入".into());
        }
        args.progress.note("预检通过 · 未写入封包。");
        return Ok(());
    };
    args.error_code.set("publish_failed");
    args.progress.phase("正在另存并校验新封包");
    let verification = session.save_verified_copy(output)?;
    args.progress.note("已另存并通过校验");
    if detail {
        fields.push(("preview".into(), dry_run));
    } else {
        for key in ["encoding_warning", "lst_hint"] {
            if let Some(hint) = dry_run.get(key) {
                fields.push((key.into(), hint.clone()));
            }
        }
        if let Some((_, JsonValue::Array(files))) =
            fields.iter_mut().find(|(key, _)| key == "files")
        {
            for file in files {
                super::omit(file, &["step_no"]);
            }
        }
    }
    fields.push(("persistence".into(), string("verified")));
    fields.push(("output".into(), string(&output.to_string_lossy())));
    fields.push(("verification".into(), JsonValue::String(verification)));
    print_payload(&JsonValue::Object(fields), args);
    Ok(())
}

fn compact_preview(payload: &mut JsonValue) {
    let JsonValue::Object(fields) = payload else {
        return;
    };
    if let Some((_, JsonValue::Array(files))) = fields.iter_mut().find(|(key, _)| key == "files") {
        for file in files {
            if file.get("diagnostics").and_then(JsonValue::as_array) == Some(&[]) {
                super::omit(file, &["diagnostics"]);
            }
        }
    }
}

fn load_plan(args: &Args<'_>) -> Result<Option<JsonValue>, String> {
    let Some(plan) = args.value("--plan") else {
        return Ok(None);
    };
    if args.pos.len() != 1
        || ["--from-file", "--old", "--new", "--replace-all"]
            .iter()
            .any(|option| args.flag(option))
    {
        return Err("--plan 已包含条目和操作，不能另传条目、全文或替换参数".into());
    }
    parse_json(&read_utf8(args, plan, "JSON 编辑计划")?)
        .map(Some)
        .map_err(|err| format!("无效编辑计划: {err}"))
}

fn load_edit_spec(args: &Args<'_>, plan: Option<&JsonValue>) -> Result<CliEditBatch, String> {
    let single;
    let (batch, plan_reason) = if let Some(plan) = plan {
        validate_keys(plan, &["batch", "reason"], "编辑计划")?;
        let batch = plan
            .get("batch")
            .and_then(JsonValue::as_array)
            .ok_or("计划必须包含 batch 数组")?;
        (batch, optional_text(plan, "reason")?)
    } else {
        let path = args.pos.get(1).ok_or("请指定封包内条目，或使用 --plan")?;
        let mut fields = vec![("path", string(path))];
        match (
            args.value("--from-file"),
            args.value("--old"),
            args.value("--new"),
            args.flag("--replace-all"),
        ) {
            (Some(path), None, None, false) => fields.push((
                "content",
                JsonValue::String(read_utf8(args, path, "UTF-8 完整正文")?),
            )),
            (None, Some(old), Some(new), all) => fields.extend([
                ("old_text", string(old)),
                ("new_text", string(new)),
                ("replace_all", JsonValue::Bool(all)),
            ]),
            _ => return Err(
                "请二选一使用 --from-file 或成对使用 --old 与 --new。--replace-all 仅用于替换。"
                    .into(),
            ),
        }
        single = JsonValue::obj(fields);
        (std::slice::from_ref(&single), None)
    };

    let reason = args
        .value("--reason")
        .or(plan_reason)
        .unwrap_or("CLI 编辑 PVF");
    CliEditBatch::parse(batch, reason)
}

fn read_utf8(args: &Args<'_>, path: &str, content: &str) -> Result<String, String> {
    if path == "-" {
        args.progress.waiting(format_args!(
            "正在等待标准输入：{content} · {EOF_KEYS}结束输入（EOF）并预检，Ctrl+C 中断。"
        ));
        if args.flag("--plan") {
            args.progress.note(r#"只输入一份计划，例如 {"batch":[{"path":"etc/note.txt","old_text":"before","new_text":"after"}]}。请替换路径和原文。"#);
        } else {
            args.progress.note("请粘贴修改后的完整正文，换行也属于正文。不要输入 JSON 请求或 exit。");
        }
        if args.flag("--output") {
            args.progress.note("已指定 -o，输入结束且预检通过后将另存新封包。");
        }
        let mut text = String::new();
        io::stdin().read_to_string(&mut text).map(|_| text)
    } else {
        args.progress.phase("正在读取编辑输入文件");
        fs::read_to_string(path)
    }
    .map_err(|err| format!("无法读取 UTF-8 输入 {path:?}: {err}"))
}

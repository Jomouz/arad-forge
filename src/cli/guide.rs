// SPDX-License-Identifier: GPL-3.0-only
//! Actionable terminal hints, derived from the actual result rather than an argv replay.
use arad_forge::core::text::JsonValue;
use arad_forge::service::cli_progress::{invocation, quote};

use super::Args;

fn command(args: &Args<'_>, name: &str, archive: &str, tail: &str) -> String {
    let enc = args
        .value("--enc")
        .map(|v| format!(" --enc {v}"))
        .unwrap_or_default();
    let end = if archive.starts_with('-') { " --" } else { "" };
    format!("{} {name}{enc}{end} {}{tail}", invocation(), quote(archive))
}

fn list(args: &Args<'_>) -> String {
    command(args, "ls", args.pos[0], "")
}

pub(super) fn first_entry(args: &Args<'_>, path: &str, npk: bool) {
    if !args.progress.enabled() {
        return;
    }
    let cmd = if npk && path.to_ascii_lowercase().ends_with(".img") {
        command(
            args,
            &format!("media --img={}", quote(path)),
            args.pos[0],
            "",
        )
    } else {
        command(
            args,
            "read",
            args.pos[0],
            &format!(
                " {}{}",
                if path.starts_with('-') && !args.pos[0].starts_with('-') {
                    "-- "
                } else {
                    ""
                },
                quote(path)
            ),
        )
    };
    args.progress.note(format_args!("查看这一条：{cmd}"));
}

pub(super) fn failure(name: &str, args: &Args<'_>, err: String) -> String {
    let exe = invocation();
    let hint = match (args.error_code.get(), name) {
        ("cancelled", _) => return err,
        ("no_changes", _) => "只查询时请去掉 -o；要另存需要至少一项未撤回的文件修改。".into(),
        ("open_failed", _) => {
            "请检查封包是否存在且可读。相对路径从当前工作目录算起，有空格时请加引号。".into()
        }
        ("output_exists", _) => "保留已有文件，换一个未使用的 -o 文件名；只预检请去掉 -o。".into(),
        ("source_mismatch" | "replay_failed", _) => {
            "请用导出计划时的原包和 --enc 设置重新预检，不要手动改动校验字段。".into()
        }
        ("publish_failed", _) => "请检查输出目录、写权限和可用空间，换一个新文件名后重试。".into(),
        _ if err.starts_with("--") => format!("核对选项及取值范围：{exe} {name} --help"),
        (_, "read" | "cat" | "tags") => {
            format!("核对封包内的完整路径（不是磁盘文件名）：{}", list(args))
        }
        (_, "search") => {
            format!(
                "按路径搜索示例：{}",
                command(args, "search --limit 5", args.pos[0], " path hardattack")
            )
        }
        (_, "run") if !args.flag("--jsonl") => format!(
            "每行输入一个 JSON 对象，例如 {{\"op\":\"status\"}}。启动：{}",
            command(args, "run --jsonl", args.pos[0], "")
        ),
        (_, "run") => "修正失败的请求后，重新运行整个批次；之前的成功行没有单独保存。".into(),
        (_, "edit") if args.flag("--plan") => {
            format!("检查计划中的路径、操作和诊断；先不加 -o 预检。示例：{exe} edit --help")
        }
        (_, "edit") if args.flag("--from-file") => {
            "--from-file 需要完整的 UTF-8 正文，不是补丁。核对输入文件和条目路径，再去掉 -o 预检。"
                .into()
        }
        (_, "edit") if args.flag("--replace-all") => {
            "用 read 检查 --old 是否匹配原稿。去掉 -o 预检，确认所有匹配项都需要替换。".into()
        }
        (_, "edit") if args.pos.len() > 1 => format!(
            "用 read 核对原文和可编辑性；--old 默认必须恰好命中一次。示例：{exe} edit --help"
        ),
        (_, "edit") => format!(
            "先用 read 核对条目，再用 --old 和 --new 预检，或传 --plan edits.json。示例：{exe} edit --help"
        ),
        (_, "media") if args.flag("--output") => {
            "先去掉 -o 核对帧信息；导出时使用可写目录和未被占用的 .png 文件名。".into()
        }
        (_, "media") => format!(
            "先查 IMG 路径：{exe} media Script.pvf --image-packs ./ImagePacks2 --search icon.img"
        ),
        (_, "verify") => "请保留原包，检查校验摘要；不支持全量校验不等于文件损坏。".into(),
        (_, "diagnostics") => "选择有写入权限的目录，并指定输出文件名，例如 report.jsonl。".into(),
        _ => format!("查看参数和示例：{exe} {name} --help"),
    };
    format!("{err}\n下一步：{hint}")
}

pub(super) fn completed(name: &str, args: &Args<'_>) {
    if !args.progress.enabled() {
        return;
    }
    let p = &args.progress;
    match name {
        "info" | "status" => p.note(format_args!("下一步：列出前 50 条路径：{}", list(args))),
        "edit" | "run" if let Some(out) = args.value("--output") => {
            p.note(format_args!(
                "复查新包：{}",
                command(args, "verify", out, "")
            ));
        }
        "edit" => {
            p.note(if args.flag("--dry-run") {
                "要写出副本，请把原命令中的 --dry-run 换成 -o patched.pvf，不能同时指定。"
            } else {
                "确认预检结果后，在原命令中加 -o patched.pvf 另存为新文件。"
            });
            if args.value("--plan") == Some("-") || args.value("--from-file") == Some("-") {
                p.note("上一次的标准输入不会保留，另存时请重新提供相同内容。");
            }
        }
        "verify" => p.note("校验通过。可用 read 读取修改后的条目，确认内容符合预期。"),
        "tags" => p.note("查标签含义：reference '[标签]'；查本包的注释：bookmarks 封包 '[标签]'。"),
        "reference" if !args.flag("--pvf") => {
            p.note("需要封包内的实际样例？在原命令后加 --pvf Script.pvf。")
        }
        _ => {}
    }
}

fn num(payload: &JsonValue, key: &str) -> Option<usize> {
    payload.get(key).and_then(JsonValue::as_usize)
}

fn first<'a>(payload: &'a JsonValue, key: &str) -> Option<&'a JsonValue> {
    payload.get(key)?.as_array()?.first()
}

pub(super) fn workspace(name: &str, args: &Args<'_>, result: &JsonValue, npk: bool) {
    if !args.progress.enabled() {
        return;
    }
    match name {
        "search" => search(args, result, npk),
        "read" => read(args, result),
        "bookmarks" => bookmarks(args, result),
        "resolve" => match result.get_str("resolved_path") {
            Some(path) => first_entry(args, path, npk),
            None => args.progress.note("未解析到条目。相对引用请用 --from 指定引用所在的封包内路径，或用 search 按文件名搜索。"),
        },
        _ => {}
    }
}

fn search(args: &Args<'_>, result: &JsonValue, npk: bool) {
    let p = &args.progress;
    if let Some(path) = first(result, "hits").and_then(|hit| hit.get_str("path")) {
        first_entry(args, path, npk);
    } else if result.get("search_hint").is_none() {
        if num(result, "offset").unwrap_or(0) > 0 {
            p.note("这一页没有结果。去掉 --offset 或设为 0，回到第一页。");
        } else if [
            "--prefix",
            "--ext",
            "--foreign-only",
            "--start-match",
            "--like",
        ]
        .iter()
        .any(|key| args.flag(key))
        {
            p.note("没有匹配项。先去掉筛选选项，改用更短的关键词再试。");
        } else {
            p.note(format_args!(
                "没有匹配项。试试更短的关键词，或先浏览：{}",
                list(args)
            ));
        }
    }
    if let Some(next) = num(result, "next_offset") {
        p.note(format_args!(
            "下一页：保留搜索条件，添加或替换 --offset {next}。"
        ));
    }
}

fn read(args: &Args<'_>, result: &JsonValue) {
    let p = &args.progress;
    if let Some(files) = result.get("files").and_then(JsonValue::as_array) {
        let pages = files
            .iter()
            .filter(|file| file.get_bool("truncated", false))
            .count();
        if pages != 0 {
            p.note(format_args!("{pages} 个条目未显示完。按各自的 next_start_line 或 preview_hint 单独续读，不要把预览当全文。"));
        }
    } else if result.get("missing_sections").is_some() {
        p.note("未找到部分指定标签。检查 outline 中的实际拼写，或去掉 --section 先按行阅读。");
    } else if let Some(next) = num(result, "next_start_line") {
        p.note(format_args!(
            "下一页：在原命令中添加或替换 --start-line {next}。预览不是全文。"
        ));
    } else if let Some(hint) = ["preview_hint", "section_hint", "edit_hint"]
        .iter()
        .find_map(|key| result.get_str(key))
    {
        // Text output already includes the renderer's specific recovery step.
        if args.flag("--json") {
            p.note(hint);
        }
    } else if result.get_str("kind") == Some("empty") {
        p.note("条目存在，但内容为空。可用 ls 查看同目录的其他条目。");
    } else if result.get_str("kind") == Some("binary_hex") {
        p.note("这是二进制条目，不是空文本。用 cat 查看十六进制预览；IMG 或 ANI 用 media 查看帧。");
    } else if let (Some(start), Some(total)) =
        (num(result, "start_line"), num(result, "total_lines"))
        && start > total
    {
        p.note("起始行超过正文末尾。去掉 --start-line 或改用 --start-line 1。");
    } else if !result.get_bool("is_script_editable", false)
        && !result.get_bool("is_text_editable", false)
    {
        p.note("当前条目未标记为可编辑。用 status 查看封包能力，不要直接写回预览。");
    } else if args.flag("--resolve-links") || args.flag("--compat") {
        p.note(
            "准备编辑时，请去掉 --resolve-links 和 --compat 重新读取原稿，不要直接写回展示文本。",
        );
    } else {
        p.note("要试改？把 read 换成 edit，只保留封包、条目路径和编码，加 --old '原文' --new '新文'。先不加 -o，只预检。");
    }
}

fn bookmarks(args: &Args<'_>, result: &JsonValue) {
    let p = &args.progress;
    if let Some(tag) = result.get_str("next_after_tag") {
        p.note(format_args!(
            "下一页：保留 --audit，去掉 --offset 和 --notes，改用 --after-tag {}。",
            quote(tag)
        ));
    } else if let Some(next) =
        num(result, "next_offset").or_else(|| num(result, "next_notes_offset"))
    {
        p.note(format_args!("下一页：保留查询条件，使用 --offset {next}。"));
    } else if ["tags", "dir_notes", "file_notes", "pinned_paths"]
        .iter()
        .all(|key| first(result, key).is_none())
    {
        p.note("没有匹配的注释或备注。试试 --keyword 关键词，或去掉筛选条件查看已有备注。");
    }
}

pub(super) fn media(args: &Args<'_>, result: &JsonValue) {
    let p = &args.progress;
    if !p.enabled() {
        return;
    }
    if let Some(frame) = result.get("img").or_else(|| result.get("ani")) {
        if frame.get_bool("fallback", false) {
            p.note("请求帧不可用，已采用替代帧。请核对 actual_frame_index；必须精确匹配时加 --strict-frame。");
        }
        if let Some(file) = args.value("--output") {
            p.note(format_args!("已导出 PNG：{}", quote(file)));
        } else {
            p.note("本次只查看帧信息。要导出当前帧，在原命令中加 -o frame.png，文件名须未被占用。");
        }
    } else if let Some(img) = first(result, "search_hits").and_then(|hit| hit.get_str("img_path")) {
        p.note(format_args!(
            "查看第一项：保留封包和贴图库参数，将 --search 及其值换成 --img={} --frame 0。",
            quote(img)
        ));
    } else {
        p.note("未找到 IMG。请缩短文件名关键词，并核对 --image-packs 指向的贴图库。");
    }
}

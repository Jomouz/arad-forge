// SPDX-License-Identifier: GPL-3.0-only
//! Inspect archive media and optionally export a single frame without overwriting files.

use std::io::{self, Write};
use std::path::Path;

use arad_forge::core::archive::Source;
use arad_forge::core::text::{JsonValue, to_json_compact, to_json_pretty};
use arad_forge::service::WorkspaceSession;
use arad_forge::service::mcp::McpHostContext;
use arad_forge::service::mcp::catalog_media::{MAX_FRAME_INDEX, inspect_media_raw};

#[cfg(test)]
mod tests;

pub(super) fn run(args: &super::Args<'_>) -> Result<(), String> {
    let payload = inspect(args)?;
    if args.flag("--json") {
        args.printed_json.set(true);
        println!("{}", to_json_compact(&payload));
    } else {
        println!("{}", to_json_pretty(&payload));
    }
    super::guide::media(args, &payload);
    Ok(())
}

fn inspect(args: &super::Args<'_>) -> Result<JsonValue, String> {
    let output = args.value("--output").map(Path::new);
    if args.flag("--img") && args.flag("--ani") {
        return Err("--img 与 --ani 请二选一".into());
    }
    if !args.flag("--img") && !args.flag("--ani") {
        if output.is_some() || args.flag("--frame") || args.flag("--strict-frame") {
            return Err("--frame、--strict-frame 和 --output 需要 --img 或 --ani".into());
        }
        if !args.flag("--search") {
            return Err("请至少指定 --search、--img 或 --ani 之一".into());
        }
    }
    if let Some(path) = output
        && !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("png"))
    {
        return Err("--output 需要新的 .png 文件路径".into());
    }

    let mut fields = vec![
        ("render_png", JsonValue::Bool(output.is_some())),
        ("strict_frame", JsonValue::Bool(args.flag("--strict-frame"))),
    ];
    for (option, key) in [
        ("--search", "search"),
        ("--img", "img_path"),
        ("--ani", "ani_path"),
    ] {
        if let Some(value) = args.value(option) {
            if value.trim().is_empty() {
                return Err(format!("{option} 不能为空"));
            }
            fields.push((key, JsonValue::String(value.to_owned())));
        }
    }
    if let Some(frame) = args.number("--frame", 0..=MAX_FRAME_INDEX)? {
        fields.push(("frame_index", JsonValue::Number(frame as f64)));
    }
    if let Some(limit) = args.number("--limit", 1..=200)? {
        fields.push(("limit", JsonValue::Number(limit as f64)));
    }

    let (source, _) = super::open_cli_source(args)?;
    let npk = matches!(source, Source::Npk(_));
    let mut session = WorkspaceSession::for_cli(source, false);
    if let Some(dir) = args.value("--image-packs") {
        args.progress.phase("正在挂载指定贴图库");
        session.mount_image_packs(Path::new(dir))?;
    } else if !npk || args.flag("--ani") {
        args.progress.phase("正在自动查找贴图库");
        // Only ANI references may need automatic lookup outside a directly opened NPK.
        let archive = std::path::absolute(args.pos[0]).map_err(|e| e.to_string())?;
        session.media.auto_mount(Some(&archive), None);
    }
    if let Some(packs) = session.media.packs() {
        args.progress
            .note(format_args!("已挂载贴图库 · {} 个 NPK", packs.npk_count()));
    }
    if !npk && session.media.packs().is_none() && (args.flag("--search") || args.flag("--img")) {
        return Err("未挂载 ImagePacks2，请用 --image-packs 指定贴图目录".into());
    }
    let ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };
    args.progress.phase("正在检索或解析媒体资源");
    let (mut payload, png) = inspect_media_raw(&JsonValue::obj(fields), &ctx)?;
    if let Some(path) = output {
        let bytes = png.ok_or_else(|| {
            payload
                .get("ani")
                .and_then(|ani| ani.get_str("rendered_frame"))
                .unwrap_or("无法渲染 PNG")
                .to_owned()
        })?;
        args.progress.phase("正在导出 PNG");
        save_png(path, &bytes).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => format!("输出文件已存在，不会覆盖：{}", path.display()),
            _ => format!("无法写入 PNG {}: {e}", path.display()),
        })?;
        if let JsonValue::Object(fields) = &mut payload {
            fields.push((
                "output".into(),
                JsonValue::String(path.display().to_string()),
            ));
        }
    }
    Ok(payload)
}

fn save_png(path: &Path, png: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(png)?;
    temp.into_temp_path()
        .persist_noclobber(path)
        .map_err(|e| e.error)
}

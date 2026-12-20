// SPDX-License-Identifier: GPL-3.0-only
//! Publication is opt-in for a single local stdio host. The client only chooses a basename.
use std::path::Path;

use crate::core::text::JsonValue;
use crate::service::session::{WorkspaceHost, WorkspaceSession};

fn output_dir(session: &WorkspaceSession) -> Option<&Path> {
    match &session.host {
        WorkspaceHost::Standalone { output_dir, .. } if session.source_can_edit => {
            output_dir.as_deref()
        }
        _ => None,
    }
}

pub(super) fn can_publish(session: &WorkspaceSession) -> bool {
    output_dir(session).is_some()
}

pub(super) fn capabilities(s: &WorkspaceSession, is_pvf: bool) -> JsonValue {
    let (host, save) = match s.host {
        WorkspaceHost::Gui => ("gui", "user_save"),
        WorkspaceHost::Cli => ("cli", "output"),
        WorkspaceHost::Standalone { .. } if can_publish(s) => ("standalone", "pvf_save_as"),
        WorkspaceHost::Standalone { .. } => ("standalone", "memory_only"),
    };
    let mode = if !s.source_can_edit {
        "read_only"
    } else if s.source_is_classic {
        "classic"
    } else if s.source_is_nkpi {
        "nkpi_tokens_or_text"
    } else {
        "lossless_text"
    };
    JsonValue::obj(vec![
        ("session_mode", JsonValue::String(host.into())),
        ("edit_mode", JsonValue::String(mode.into())),
        (
            "can_export_plan",
            JsonValue::Bool(super::plan::available(s)),
        ),
        ("edit_existing", JsonValue::Bool(s.source_can_edit)),
        ("create", JsonValue::Bool(s.source_can_edit_tree)),
        ("clone", JsonValue::Bool(s.source_can_edit_tree)),
        ("delete", JsonValue::Bool(s.source_can_edit_tree)),
        ("lst_code_lookup", JsonValue::Bool(is_pvf)),
        (
            "lst_reverse_lookup_requires_category",
            JsonValue::Bool(is_pvf && !s.source_is_classic),
        ),
        (
            "image_packs_mounted",
            JsonValue::Bool(s.media.packs().is_some()),
        ),
        (
            "save_mode",
            JsonValue::String(if s.source_can_edit { save } else { "none" }.into()),
        ),
        (
            "can_save_as",
            JsonValue::Bool(
                can_publish(s) || matches!(s.host, WorkspaceHost::Cli) && s.source_can_edit,
            ),
        ),
        ("overwrite_source", JsonValue::Bool(false)),
    ])
}

pub(super) fn reminder(session: &WorkspaceSession) -> &'static str {
    match session.host {
        WorkspaceHost::Gui => "修改已记入可撤回历史，需由用户点击「保存 PVF」落盘。",
        WorkspaceHost::Cli => "当前修改仅在内存中，使用 -o 另存新文件。",
        WorkspaceHost::Standalone { .. } if can_publish(session) => {
            "修改仅在内存中；确认后调用 pvf_save_as(filename) 校验并另存新副本。"
        }
        WorkspaceHost::Standalone { .. } => {
            "修改仅在内存中，退出即丢弃；可调用 pvf_export_plan 导出计划，交给 CLI edit --plan 回放。"
        }
    }
}

pub(super) fn schema() -> JsonValue {
    JsonValue::obj(vec![
        ("name", JsonValue::String("pvf_save_as".into())),
        ("title", JsonValue::String("Save verified PVF".into())),
        (
            "description",
            JsonValue::String("在授权目录校验另存新 PVF，不覆盖。".into()),
        ),
        (
            "inputSchema",
            JsonValue::obj(vec![
                ("type", JsonValue::String("object".into())),
                (
                    "properties",
                    JsonValue::obj(vec![(
                        "filename",
                        JsonValue::obj(vec![
                            ("type", JsonValue::String("string".into())),
                            (
                                "description",
                                JsonValue::String("仅文件名，如 edited.pvf".into()),
                            ),
                        ]),
                    )]),
                ),
                (
                    "required",
                    JsonValue::Array(vec![JsonValue::String("filename".into())]),
                ),
                ("additionalProperties", JsonValue::Bool(false)),
            ]),
        ),
    ])
}

fn valid_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|p| {
        stem.strip_prefix(p)
            .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
    });
    !reserved
        && !stem.is_empty()
        && name == name.trim()
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(char::is_control)
        && Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pvf"))
}

pub(super) fn save_as(args: &JsonValue, session: &WorkspaceSession) -> Result<JsonValue, String> {
    let root =
        output_dir(session).ok_or("仅可编辑封包的独立 MCP 在启动时指定 --output-dir 后允许另存")?;
    let name = args
        .get_str("filename")
        .filter(|name| valid_name(name) && args.as_object().is_some_and(|o| o.len() == 1))
        .ok_or("只接受 filename：请指定一个新的 .pvf 文件名，不含目录或设备名")?;
    if root.canonicalize().as_deref().ok() != Some(root) {
        return Err("授权目录不可访问或已更改，请重新启动独立 MCP".into());
    }
    let verification = session.save_verified_copy(&root.join(name))?;
    Ok(JsonValue::obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("output", JsonValue::String(name.into())),
        ("verification", JsonValue::String(verification)),
        ("persistence", JsonValue::String("verified".into())),
        ("cursor", JsonValue::Number(session.history.cursor as f64)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_takes_only_portable_pvf_basenames() {
        assert!(valid_name("副本 01.PVF"));
        for invalid in [
            "",
            ".pvf",
            "..\\out.pvf",
            "sub/a.pvf",
            "x.pvf:stream.pvf",
            "d:a.pvf",
            "a.pvf ",
            "NUL.pvf",
            "com1.test.pvf",
            "LPT².pvf",
            "a.pvf.bak",
            "*.pvf",
            "a\0.pvf",
        ] {
            assert!(!valid_name(invalid), "{invalid:?}");
        }
    }
}

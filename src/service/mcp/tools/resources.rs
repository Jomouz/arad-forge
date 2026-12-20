// SPDX-License-Identifier: GPL-3.0-only
//! Built-in MCP resources and the workspace-aware assistance prompt.

use crate::core::catalog::dict::{CATEGORY_RULES, KNOWN_FILE_TYPE_EXTS, file_type_id_to_ext};
use crate::core::text::{JsonValue, to_json_pretty};
use crate::service::mcp::skill::{
    PromptScenario, SKILL_NAME, SKILL_RESOURCE_URI, build_ai_assist_prompt_with,
    render_pvf_skill_markdown,
};

use super::{McpHostContext, rpc_error, rpc_ok};

const CATEGORIES_RESOURCE_URI: &str = "pvf://catalog/categories";

pub(super) fn list(id: JsonValue) -> JsonValue {
    rpc_ok(
        id,
        JsonValue::obj(vec![(
            "resources",
            JsonValue::Array(vec![
                JsonValue::obj(vec![
                    ("uri", JsonValue::String(SKILL_RESOURCE_URI.into())),
                    ("name", JsonValue::String(SKILL_NAME.into())),
                    (
                        "description",
                        JsonValue::String(
                            "AradForge PVF 协助规范与安全约束（含封包画像、改哪里查什么、书签校订与撤回流程）"
                                .into(),
                        ),
                    ),
                    ("mimeType", JsonValue::String("text/markdown".into())),
                ]),
                JsonValue::obj(vec![
                    ("uri", JsonValue::String(CATEGORIES_RESOURCE_URI.into())),
                    ("name", JsonValue::String("pvf-categories".into())),
                    (
                        "description",
                        JsonValue::String("38 项 DNF 经典 PVF 顶层目录分类与 FileType 扩展名映射".into()),
                    ),
                    ("mimeType", JsonValue::String("application/json".into())),
                ]),
            ]),
        )]),
    )
}

pub(super) fn list_templates(id: JsonValue) -> JsonValue {
    rpc_ok(
        id,
        JsonValue::obj(vec![("resourceTemplates", JsonValue::Array(Vec::new()))]),
    )
}

pub(super) fn read(id: JsonValue, params: Option<&JsonValue>) -> JsonValue {
    let uri = params.and_then(|p| p.get_str("uri")).unwrap_or("");
    match uri {
        SKILL_RESOURCE_URI => rpc_ok(
            id,
            JsonValue::obj(vec![(
                "contents",
                JsonValue::Array(vec![JsonValue::obj(vec![
                    ("uri", JsonValue::String(SKILL_RESOURCE_URI.into())),
                    ("mimeType", JsonValue::String("text/markdown".into())),
                    ("text", JsonValue::String(render_pvf_skill_markdown())),
                ])]),
            )]),
        ),
        CATEGORIES_RESOURCE_URI => rpc_ok(
            id,
            JsonValue::obj(vec![(
                "contents",
                JsonValue::Array(vec![JsonValue::obj(vec![
                    ("uri", JsonValue::String(CATEGORIES_RESOURCE_URI.into())),
                    ("mimeType", JsonValue::String("application/json".into())),
                    (
                        "text",
                        JsonValue::String(to_json_pretty(&build_categories_json())),
                    ),
                ])]),
            )]),
        ),
        _ => rpc_error(id, -32602, &format!("未知资源 URI: {uri}")),
    }
}

fn build_categories_json() -> JsonValue {
    let dirs = CATEGORY_RULES
        .iter()
        .map(|&(prefix, note)| {
            JsonValue::obj(vec![
                (
                    "dir",
                    JsonValue::String(prefix.trim_end_matches('/').to_owned()),
                ),
                ("note", JsonValue::String(note.to_owned())),
            ])
        })
        .collect();
    let exts = KNOWN_FILE_TYPE_EXTS
        .iter()
        .filter(|&&(ext, _)| !ext.is_empty())
        .map(|&(ext, label)| {
            JsonValue::obj(vec![
                ("ext", JsonValue::String(ext.to_owned())),
                ("label", JsonValue::String(label.to_owned())),
            ])
        })
        .collect();
    let sample_ft = file_type_id_to_ext(15).unwrap_or("skl");
    JsonValue::obj(vec![
        ("canonical_dirs", JsonValue::Array(dirs)),
        ("file_types", JsonValue::Array(exts)),
        ("skill_ext", JsonValue::String(sample_ft.to_owned())),
    ])
}

pub(super) fn list_prompts(id: JsonValue) -> JsonValue {
    rpc_ok(
        id,
        JsonValue::obj(vec![(
            "prompts",
            JsonValue::Array(vec![JsonValue::obj(vec![
                ("name", JsonValue::String("pvf-assist".into())),
                (
                    "description",
                    JsonValue::String(
                        "生成包含当前 AradForge 封包上下文、MCP 地址与 PVF Skill 约束的协助提示词"
                            .into(),
                    ),
                ),
            ])]),
        )]),
    )
}

pub(super) fn get_prompt(
    id: JsonValue,
    params: Option<&JsonValue>,
    host: Option<&McpHostContext<'_>>,
) -> JsonValue {
    let name = params.and_then(|p| p.get_str("name")).unwrap_or("");
    if name != "pvf-assist" {
        return rpc_error(id, -32602, &format!("未知提示词模板: {name}"));
    }
    let text = if let Some(ctx) = host {
        build_ai_assist_prompt_with(
            ctx.session,
            ctx.mcp_port,
            None,
            None,
            ctx.cursor.as_ref(),
            PromptScenario::General,
        )
    } else {
        render_pvf_skill_markdown()
    };
    rpc_ok(
        id,
        JsonValue::obj(vec![
            (
                "description",
                JsonValue::String("AradForge PVF 协助系统提示词".into()),
            ),
            (
                "messages",
                JsonValue::Array(vec![JsonValue::obj(vec![
                    ("role", JsonValue::String("user".into())),
                    (
                        "content",
                        JsonValue::obj(vec![
                            ("type", JsonValue::String("text".into())),
                            ("text", JsonValue::String(text)),
                        ]),
                    ),
                ])]),
            ),
        ]),
    )
}

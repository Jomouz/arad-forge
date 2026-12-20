// SPDX-License-Identifier: GPL-3.0-only
//! Strict write inputs shared by the MCP dispatcher and CLI. In particular, an
//! explicitly supplied value of the wrong type never selects an omitted-field default.
use std::collections::HashSet;

use crate::core::catalog::normalize_rel_path;
use crate::core::text::JsonValue;
use crate::core::text::encoding::encode_filename_lossless;
use crate::service::session::{BatchFileEdit, FileOpKind, TextPatch};

const PATCH: &[&str] = &["old_text", "new_text", "replace_all"];
const OP: &[&str] = &["path", "op", "clone_from", "content", "edits"];
const OPTIONS: &[&str] = &["reason", "dry_run", "raw_links", "open_in_editor"];

fn check_fields(
    obj: &JsonValue,
    label: &str,
    accepts: impl Fn(&str) -> bool,
) -> Result<(), String> {
    let object = obj
        .as_object()
        .ok_or_else(|| format!("{label}必须是对象"))?;
    let mut seen = HashSet::new();
    for (key, _) in object {
        if !accepts(key) {
            return Err(format!("{label}有未知字段 {key:?}"));
        }
        if !seen.insert(key) {
            return Err(format!("{label}有重复字段 {key:?}"));
        }
    }
    Ok(())
}

pub fn validate_keys(obj: &JsonValue, keys: &[&str], label: &str) -> Result<(), String> {
    check_fields(obj, label, |key| keys.contains(&key))
}

pub(super) fn write_call(req: &JsonValue, params: &JsonValue) -> Result<(), String> {
    // JsonValue::get returns the last match, including for params and arguments.
    validate_keys(
        req,
        &["jsonrpc", "id", "method", "params", "_meta"],
        "tools/call",
    )?;
    validate_keys(
        params,
        &["name", "arguments", "_meta", "task"],
        "tools/call 参数",
    )
}

pub fn optional_text<'a>(obj: &'a JsonValue, key: &str) -> Result<Option<&'a str>, String> {
    obj.get(key)
        .map(|v| v.as_str().ok_or_else(|| format!("{key} 必须是字符串")))
        .transpose()
}

fn flag(obj: &JsonValue, key: &str, default: bool) -> Result<bool, String> {
    match obj.get(key) {
        Some(value) => value.as_bool().ok_or_else(|| format!("{key} 必须是布尔值")),
        None => Ok(default),
    }
}

fn validate_path(path: &str) -> Result<(), String> {
    if path.trim() != path
        || path
            .split(['/', '\\'])
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
        || path.contains([':', '\0'])
    {
        return Err(format!("需要规范的封包内相对路径，收到 {path:?}"));
    }
    if path.eq_ignore_ascii_case("stringtable.bin") {
        return Err("stringtable.bin 由脚本编译器维护，请编辑引用它的脚本条目".into());
    }
    Ok(())
}

fn patch(item: &JsonValue) -> Result<TextPatch, String> {
    let old_text = optional_text(item, "old_text")?
        .filter(|s| !s.is_empty())
        .ok_or("替换需要非空 old_text")?;
    let new_text = optional_text(item, "new_text")?.ok_or("替换需要 new_text（可以为空）")?;
    Ok(TextPatch {
        old_text: old_text.to_owned(),
        new_text: new_text.to_owned(),
        replace_all: flag(item, "replace_all", false)?,
    })
}

fn operation(
    item: &JsonValue,
    single: bool,
    selected: Option<&str>,
) -> Result<BatchFileEdit, String> {
    check_fields(item, "操作", |key| {
        OP.contains(&key) || PATCH.contains(&key) || single && OPTIONS.contains(&key)
    })?;
    let clone = optional_text(item, "clone_from")?;
    if let Some(template) = clone {
        validate_path(template)?;
    }
    let op = optional_text(item, "op")?.unwrap_or(if clone.is_some() { "create" } else { "edit" });
    // Only an omitted path in a single edit can mean the active GUI document.
    let path = optional_text(item, "path")?
        .or_else(|| selected.filter(|_| single && op == "edit"))
        .ok_or("缺少非空 `path` 参数")?;
    validate_path(path)?;
    let content = optional_text(item, "content")?;
    let shorthand = PATCH.iter().any(|key| item.get(key).is_some());
    let edits = match (content, item.get("edits"), shorthand) {
        (None, Some(value), false) => value
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or("edits 必须为非空数组")?
            .iter()
            .map(|p| {
                validate_keys(p, PATCH, "替换项")?;
                patch(p)
            })
            .collect::<Result<Vec<_>, _>>()?,
        (None, None, true) => vec![patch(item)?],
        (_, None, false) => Vec::new(),
        _ => return Err("content、edits 和 old_text/new_text 只能选一种".into()),
    };
    let op = match op {
        "edit" if clone.is_none() && (content.is_some() || !edits.is_empty()) => FileOpKind::Edit,
        "create" if clone.is_some() || content.is_some() => FileOpKind::Create {
            clone_from: clone.map(normalize_rel_path),
        },
        "delete" if clone.is_none() && content.is_none() && edits.is_empty() => FileOpKind::Delete,
        "edit" => return Err("edit 需要 content 或替换项。克隆请用 create".into()),
        "create" => return Err("create 需要 content 或 clone_from".into()),
        "delete" => return Err("delete 只需要 path 和 op".into()),
        _ => return Err(format!("未知文件操作 {op:?}，支持 edit/create/delete")),
    };
    let path = normalize_rel_path(path);
    if matches!(op, FileOpKind::Create { .. }) {
        encode_filename_lossless(&path)?;
    }
    Ok(BatchFileEdit {
        op,
        path,
        content: content.map(str::to_owned),
        edits,
    })
}

pub(super) fn batch(items: &[JsonValue]) -> Result<Vec<BatchFileEdit>, String> {
    if items.is_empty() {
        return Err("batch 必须为非空数组".into());
    }
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            operation(item, false, None).map_err(|err| format!("batch[{}] {err}", i + 1))
        })
        .collect()
}

pub(super) struct EditRequest<'a> {
    pub items: Vec<BatchFileEdit>,
    pub is_batch: bool,
    pub dry_run: bool,
    pub raw_links: bool,
    pub open_in_editor: bool,
    pub reason: Option<&'a str>,
}

pub(super) fn edit_request<'a>(
    args: &'a JsonValue,
    selected: Option<&str>,
) -> Result<EditRequest<'a>, String> {
    let dry_run = flag(args, "dry_run", false)?;
    let raw_links = flag(args, "raw_links", true)?;
    let open_in_editor = flag(args, "open_in_editor", true)?;
    let reason = optional_text(args, "reason")?
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let list = args.get("batch");
    let items = if let Some(list) = list {
        check_fields(args, "批量编辑", |key| {
            key == "batch" || OPTIONS.contains(&key)
        })?;
        batch(list.as_array().ok_or("batch 必须为非空数组")?)?
    } else {
        vec![operation(args, true, selected)?]
    };
    Ok(EditRequest {
        items,
        is_batch: list.is_some(),
        dry_run,
        raw_links,
        open_in_editor,
        reason,
    })
}

pub(super) fn bookmarks(args: &JsonValue) -> Result<(), String> {
    const FIELDS: &[&str] = &[
        "kind",
        "action",
        "tag",
        "path",
        "scope",
        "file_type",
        "comment",
    ];
    let operations = args.get("operations");
    let items = if let Some(value) = operations {
        validate_keys(args, &["reason", "operations"], "批量书签")?;
        value
            .as_array()
            .filter(|ops| !ops.is_empty())
            .ok_or("operations 必须为非空数组")?
    } else {
        std::slice::from_ref(args)
    };
    optional_text(args, "reason")?;
    for item in items {
        check_fields(item, "书签操作", |key| {
            FIELDS.contains(&key) || operations.is_none() && key == "reason"
        })?;
        for key in FIELDS {
            optional_text(item, key)?;
        }
        // The annotation service treats unrecognized actions as upserts.
        let kind = item
            .get_str("kind")
            .unwrap_or("tag")
            .trim()
            .to_ascii_lowercase();
        let action = item
            .get_str("action")
            .unwrap_or("upsert")
            .trim()
            .to_ascii_lowercase();
        match (kind.as_str(), action.as_str()) {
            (_, "upsert" | "delete" | "remove" | "clear")
            | ("dir_note", "reset")
            | ("pin", "pin" | "unpin") => {}
            _ => return Err(format!("无效书签操作 {kind:?} / {action:?}")),
        }
    }
    Ok(())
}

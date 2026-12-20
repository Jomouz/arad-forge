// SPDX-License-Identifier: GPL-3.0-only
//! Workspace status, active editor context, history and archive profile.

use std::collections::BTreeMap;

use crate::core::archive::Source;
use crate::core::catalog::dict::extract_path_ext;
use crate::core::text::JsonValue;
use crate::service::session::WorkspaceSession;

use super::history::build_step_diff_preview;
use super::{McpHostContext, lst_code_of, publication};

pub(super) fn tool_workspace_status(
    args: &JsonValue,
    ctx: &McpHostContext<'_>,
) -> Result<JsonValue, String> {
    let s = &ctx.session;
    let include_diff = args.get_bool("include_diff", false);
    let filter_step = args.get("step_no").and_then(JsonValue::as_usize);
    let include_history =
        args.get_bool("include_history", false) || include_diff || filter_step.is_some();

    if !s.is_open() && !include_history {
        return Ok(JsonValue::obj(vec![
            ("is_open", JsonValue::Bool(false)),
            (
                "hint",
                JsonValue::String("当前尚未在 AradForge 中打开封包。".into()),
            ),
        ]));
    }

    let (file_count, reference, is_pvf) = s
        .source
        .as_ref()
        .map(|arc| {
            let src = arc.read().unwrap_or_else(|e| e.into_inner());
            (
                src.file_count(),
                src.uses_reference(),
                !matches!(&*src, Source::Npk(_)),
            )
        })
        .unwrap_or_default();
    let (pvf_profile, has_sqr_nut, script_storage) = build_pvf_profile(s);

    let mut fields = vec![
        ("is_open", JsonValue::Bool(s.is_open())),
        ("archive_name", JsonValue::String(s.archive_display_name())),
        ("format", JsonValue::String(s.source_kind_label.clone())),
        ("summary", JsonValue::String(s.source_summary.clone())),
        ("can_edit", JsonValue::Bool(s.source_can_edit)),
        ("capabilities", publication::capabilities(s, is_pvf)),
        ("file_count", JsonValue::Number(file_count as f64)),
    ];
    if reference {
        fields.push(("uses_reference", JsonValue::Bool(true)));
        fields.push((
            "save_layout",
            JsonValue::String("classic_single_layer".into()),
        ));
    }
    if let Some(p) = s.source_path() {
        fields.push(("archive_path", JsonValue::String(p.display().to_string())));
    }
    if !s.detected_encoding_label.is_empty() {
        fields.push((
            "encoding",
            JsonValue::String(s.detected_encoding_label.clone()),
        ));
    }
    if !s.tag_index.version_key.is_empty() {
        fields.push((
            "version_key",
            JsonValue::String(s.tag_index.version_key.clone()),
        ));
    }
    if let Some(ref sel) = s.selected_path {
        fields.push(("selected_path", JsonValue::String(sel.clone())));
        let (native_name, lst_code) = s
            .source
            .as_ref()
            .map(|arc| {
                let g = arc.read().unwrap_or_else(|e| e.into_inner());
                let nm = g.script_name(sel);
                let code = lst_code_of(&g, sel);
                (nm, code)
            })
            .unwrap_or((None, None));
        if let Some(dn) = s
            .annotations
            .custom_file_note(sel)
            .map(str::to_owned)
            .or(native_name)
            && !dn.is_empty()
        {
            fields.push(("selected_name", JsonValue::String(dn)));
        }
        if let Some(c) = lst_code {
            fields.push(("selected_lst_code", JsonValue::Number(f64::from(c))));
        }
    }
    if !ctx.editor_dirty_paths.is_empty() {
        fields.push(("editor_dirty", JsonValue::Bool(true)));
    }
    if let Some(ref c) = ctx.cursor {
        let mut cur_fields = vec![("line", JsonValue::Number(c.line_1based as f64))];
        if let Some(ref sec) = c.active_section {
            cur_fields.push(("active_section", JsonValue::String(sec.clone())));
        }
        if let Some((a, b)) = c.selected_lines {
            cur_fields.push((
                "selected_lines",
                JsonValue::Array(vec![
                    JsonValue::Number(a as f64),
                    JsonValue::Number(b as f64),
                ]),
            ));
        }
        if let Some(ref txt) = c.selected_text
            && !txt.is_empty()
        {
            cur_fields.push(("selected_text", JsonValue::String(txt.clone())));
        }
        fields.push(("editor_cursor", JsonValue::obj(cur_fields)));
    }
    if s.media.packs().is_some() {
        fields.push(("image_packs_mounted", JsonValue::Bool(true)));
    }
    if !s.open_tabs.is_empty() {
        let open_tabs = s
            .open_tabs
            .iter()
            .map(|p| JsonValue::String(p.clone()))
            .collect();
        fields.push(("open_tabs", JsonValue::Array(open_tabs)));
    }
    if !matches!(pvf_profile, JsonValue::Null) {
        fields.push(("pvf_profile", pvf_profile));
    }

    if include_history || !s.history.steps.is_empty() {
        let hist = &s.history;
        let mut hist_fields = vec![
            ("cursor", JsonValue::Number(hist.cursor as f64)),
            ("total_steps", JsonValue::Number(hist.steps.len() as f64)),
            (
                "active_modified_files",
                JsonValue::Number(hist.active_modified_files() as f64),
            ),
            (
                "active_ai_steps",
                JsonValue::Number(hist.active_ai_steps() as f64),
            ),
            (
                "last_active_is_ai",
                JsonValue::Bool(hist.last_active_is_ai()),
            ),
        ];
        hist_fields.push((
            "transactions_complete",
            JsonValue::Bool(hist.ensure_complete_transactions().is_ok()),
        ));
        if let Some(id) = hist.last_transaction_id() {
            hist_fields.push(("last_transaction_id", JsonValue::Number(id as f64)));
        }
        if let Some(target) = hist.last_transaction_target() {
            hist_fields.push(("last_transaction_target", JsonValue::Number(target as f64)));
        }
        if include_history {
            let render = |source: Option<&Source>| -> Vec<JsonValue> {
                hist.steps
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| filter_step.is_none_or(|n| i + 1 == n))
                    .map(|(i, step)| {
                        let step_no = i + 1;
                        let mut sf = vec![
                            ("step_no", JsonValue::Number(step_no as f64)),
                            ("active", JsonValue::Bool(step_no <= hist.cursor)),
                            (
                                "actor",
                                JsonValue::String(
                                    if step.actor.is_ai() { "ai" } else { "user" }.into(),
                                ),
                            ),
                            ("path", JsonValue::String(step.path.clone())),
                            ("kind", JsonValue::String(step.kind.label().to_owned())),
                            ("summary", JsonValue::String(step.summary.clone())),
                            ("line", JsonValue::Number((step.line0 + 1) as f64)),
                        ];
                        if let Some(ref note) = step.note
                            && !note.is_empty()
                        {
                            sf.push(("reason", JsonValue::String(note.clone())));
                        }
                        if include_diff || filter_step.is_some() {
                            sf.push((
                                "diff_preview",
                                build_step_diff_preview(source, &step.path, step.mutation()),
                            ));
                        }
                        JsonValue::obj(sf)
                    })
                    .collect()
            };
            let steps = if (include_diff || filter_step.is_some())
                && let Some(archive) = &s.source
            {
                let mut guard = archive.write().map_err(|_| "无法锁定封包")?;
                hist.preview_with_redo(&mut guard, |source| render(Some(source)))?
            } else {
                render(None)
            };
            hist_fields.push(("steps", JsonValue::Array(steps)));
        }
        fields.push(("history", JsonValue::obj(hist_fields)));
    }

    if s.is_open() {
        if s.source_can_edit {
            let mut hint = if s.source_is_nkpi {
                "先用 decompile_mode=nkpi_tokens（CLI: read --tokens）读取可编辑 Token，保留 #NKPI_Tokens 标头。文本编辑以 is_text_editable 为准，目录操作见 capabilities。".to_owned()
            } else if !s.source_is_classic {
                "早期文本 PVF 按 is_text_editable 编辑正文，保留原编码和换行。频道配置须依次保留 [dungeon]、[server] 和 [/server]。目录操作见 capabilities。".to_owned()
            } else if script_storage == "classic_plain_text" {
                "经典纯文本可编辑 PVF（is_text_editable=true，支持常规缩进与原文件编码保存；pvf_read_file 会自动附带 resolved_links 解析 <id::key>；改 60US .str 时若见 @GBK936@ 前缀须保留）；标签按 user>korean>library>prase 采信，注册 .lst 前可调 pvf_reference(\"lst\"|\"[tag]\")。".to_owned()
            } else if has_sqr_nut {
                "经典可编辑 PVF（含 sqr/*.nut，二觉/魔改技能可能由 nut 接管）；标签按 user>korean>library>prase 采信，改二进制脚本或注册 .lst 前先调 pvf_reference(\"syntax\"|\"lst\"|\"[tag]\")。".to_owned()
            } else {
                "经典可编辑 PVF；标签按 user>korean>library>prase 采信，改二进制脚本或注册 .lst 前先调 pvf_reference(\"syntax\"|\"lst\"|\"[tag]\")。".to_owned()
            };
            if s.detected_encoding_label.contains("TW") {
                hint.push_str(" 当前为台服繁体 (TW/Big5) 编码：检索已支持简繁互通，但写入游戏内文本须用繁体中文（Big5 可编码字符），避免简体字在台服客户端乱码。");
            }
            fields.push(("hint", JsonValue::String(hint)));
        } else if s.source_kind_label != "NPK封包" {
            fields.push((
                "hint",
                JsonValue::String(
                    "只读 PVF（不可改封包字节），可用 pvf_upsert_bookmark 无损校订标签书签与外文译名 file_note。".into(),
                ),
            ));
        }
    }

    Ok(JsonValue::obj(fields))
}

fn build_pvf_profile(s: &WorkspaceSession) -> (JsonValue, bool, &'static str) {
    let Some(src_arc) = s.source.as_ref() else {
        return (JsonValue::Null, false, "");
    };
    let guard = src_arc.read().unwrap_or_else(|e| e.into_inner());
    let script_storage = match &*guard {
        Source::Classic(pack) => {
            let mut saw_bin = false;
            let mut saw_plain = false;
            let mut sampled = 0usize;
            for (i, f) in pack.files.iter().enumerate() {
                if f.data_len < 2 {
                    continue;
                }
                let lower = f.name.to_ascii_lowercase();
                if matches!(
                    extract_path_ext(&lower),
                    Some("skl" | "equ" | "stk" | "mob" | "npc" | "qst" | "dgn" | "chr" | "etc")
                ) {
                    if pack.is_file_script(i) {
                        saw_bin = true;
                    } else {
                        saw_plain = true;
                    }
                    sampled += 1;
                    if (sampled >= 64 && saw_bin && saw_plain) || sampled >= 4096 {
                        break;
                    }
                }
            }
            match (saw_bin, saw_plain) {
                (true, true) => "classic_hybrid",
                (true, false) => "classic_binary_b0d0",
                (false, true) => "classic_plain_text",
                (false, false) if !pack.strtable.is_empty() => "classic_binary_b0d0",
                (false, false) => "classic_plain_text",
            }
        }
        Source::Legacy(_) => "legacy_plain_text",
        Source::Nkpi(_) => "nkpi_compiled",
        Source::Protected(_) => "protected_compiled",
        Source::Npk(_) => "npk_sprite",
    };

    let mut top_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut lst_registries: Vec<String> = Vec::new();
    let mut has_sqr_nut = false;
    let mut has_n_quest = false;
    let mut has_quest = false;

    if let Some(tree) = s.tree.as_ref() {
        if tree.has_dir("") {
            tree.for_each_dir_file("", |_, full| {
                if full.ends_with(".lst") {
                    lst_registries.push(full.to_owned());
                } else if full.ends_with(".nut") {
                    has_sqr_nut = true;
                }
            });
            for top in tree.dir_subdirs("") {
                if let Some(count) = tree.recursive_file_count(top) {
                    top_counts.insert(top.to_owned(), count);
                    if top == "sqr" {
                        has_sqr_nut = true;
                    } else if top == "n_quest" {
                        has_n_quest = true;
                    } else if top == "quest" {
                        has_quest = true;
                    }
                    tree.for_each_dir_file(top, |_, full| {
                        if full.ends_with(".lst") {
                            lst_registries.push(full.to_owned());
                        } else if full.ends_with(".nut") {
                            has_sqr_nut = true;
                        }
                    });
                }
            }
        }
    } else {
        guard.for_each_path(|p| {
            if let Some((top, _)) = p.split_once('/') {
                if let Some(count) = top_counts.get_mut(top) {
                    *count += 1;
                } else {
                    top_counts.insert(top.to_owned(), 1);
                }
                if top == "sqr" {
                    has_sqr_nut = true;
                } else if top == "n_quest" {
                    has_n_quest = true;
                } else if top == "quest" {
                    has_quest = true;
                }
            }
            if p.ends_with(".nut") {
                has_sqr_nut = true;
            }
            if p.ends_with(".lst") && p.matches('/').count() <= 1 {
                lst_registries.push(p.to_owned());
            }
        });
    }
    lst_registries.sort_unstable();
    lst_registries.truncate(40);

    let top_directories: Vec<JsonValue> = top_counts
        .into_iter()
        .take(48)
        .map(|(dir, count)| {
            let mut df = vec![
                ("dir", JsonValue::String(dir.clone())),
                ("file_count", JsonValue::Number(count as f64)),
            ];
            if let Some(note) = s.annotations.effective_dir_note_ref(&dir)
                && !note.is_empty()
            {
                df.push(("note", JsonValue::String(note.to_owned())));
            }
            JsonValue::obj(df)
        })
        .collect();

    let mut profile_fields = vec![
        ("script_storage", JsonValue::String(script_storage.into())),
        ("has_sqr_nut", JsonValue::Bool(has_sqr_nut)),
        (
            "native_comment_tag_count",
            JsonValue::Number(s.tag_index.native_comments.len() as f64),
        ),
        (
            "lst_registries",
            JsonValue::Array(lst_registries.into_iter().map(JsonValue::String).collect()),
        ),
        ("top_directories", JsonValue::Array(top_directories)),
    ];
    if has_n_quest {
        profile_fields.push(("quest_dir", JsonValue::String("n_quest".into())));
    } else if has_quest {
        profile_fields.push(("quest_dir", JsonValue::String("quest".into())));
    }

    let profile = JsonValue::obj(profile_fields);
    (profile, has_sqr_nut, script_storage)
}

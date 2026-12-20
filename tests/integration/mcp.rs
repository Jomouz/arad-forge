// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for the built-in PVF MCP server, 10 orthogonal PVF/reference/bookmark tools,
//! golden `mcp_metadata.json` contract, hybrid `pvf_reference`, spill-to-file truncation,
//! `call_id`-paired semantic tracing, ACID batch mutations & rollback, and IPv4 loopback HTTP bridge.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use arad_forge::core::archive::Source;
use arad_forge::core::text::{
    EncodingChoice, JsonValue, parse_json, to_json_compact, to_json_pretty,
};
use arad_forge::service::mcp::{
    EditorCursorSnapshot, McpBridgeServer, McpHostContext, McpSessionTracer, McpUiEffect,
    PromptScenario, SKILL_RESOURCE_URI, build_ai_assist_prompt_with, describe_gui_call,
    forward_jsonrpc_http, handle_jsonrpc, handle_jsonrpc_message, render_pvf_skill_markdown,
};
use arad_forge::service::{HistoryActor, WorkspaceSession};

use crate::fixtures::{build_synthetic_npk, build_synthetic_v2_img, build_test_pack};

fn call_tool(ctx: &mut McpHostContext<'_>, id: i32, name: &str, args: JsonValue) -> JsonValue {
    let req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(f64::from(id))),
        ("method", JsonValue::String("tools/call".into())),
        (
            "params",
            JsonValue::obj(vec![
                ("name", JsonValue::String(name.into())),
                ("arguments", args),
            ]),
        ),
    ]);
    handle_jsonrpc(&req, Some(ctx)).expect("tools/call must return a JSON-RPC response")
}

fn parse_tool_payload(resp: &JsonValue) -> (bool, String) {
    let res = resp.get("result").expect("missing result");
    let is_err = res.get_bool("isError", false);
    let text = res
        .get("content")
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get_str("text"))
        .unwrap_or("")
        .to_owned();
    (is_err, text)
}

#[test]
fn legacy_map_mcp_reads_and_resolves_names_and_scoped_list_ids() {
    let dir = tempfile::tempdir().unwrap();
    let pvf = dir.path().join("maps.pvf");
    let path = "map/harbor.map";
    std::fs::write(
        &pvf,
        super::archive::legacy_text_pack(&[
            (path, b"[map name] <6::harbor>\n"),
            ("n_string.lst", b"6 \x60map/map.str\x60\n"),
            ("map/map.str", b"harbor>Harbor lookout\n"),
            (
                "map/map.lst",
                b"41 \x60another.map\x60\n43 \x60other.map\x60\n",
            ),
            (
                "list/map.lst",
                b"41 \x60map/harbor.map\x60\n42 \x60map/missing.map\x60\n",
            ),
        ]),
    )
    .unwrap();
    let mut session =
        WorkspaceSession::for_cli(Source::open(&pvf, EncodingChoice::Auto).unwrap(), false);
    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };
    let (err, read) = parse_tool_payload(&call_tool(
        &mut ctx,
        1,
        "pvf_read_file",
        JsonValue::obj(vec![("path", JsonValue::String(path.into()))]),
    ));
    assert!(!err, "{read}");
    let read = parse_json(&read).unwrap();
    assert_eq!(read.get_str("display_name"), Some("Harbor lookout"));
    let args = parse_json(r#"{"str_key":"<6::harbor>","target_path":"map/harbor.map","lst_code":41,"category":"list/map.lst","suggest_free_lst_code_for":"list/map.lst","min_code":41}"#).unwrap();
    let (err, result) = parse_tool_payload(&call_tool(&mut ctx, 2, "pvf_resolve_reference", args));
    assert!(!err, "{result}");
    let result = parse_json(&result).unwrap();
    assert_eq!(result.get_str("string_link"), Some("Harbor lookout"));
    assert_eq!(result.get("lst_code").and_then(JsonValue::as_i64), Some(41));
    assert_eq!(
        result
            .get("suggested_free_lst_code")
            .and_then(JsonValue::as_i64),
        Some(43)
    );
    let hits = result
        .get("lst_matches")
        .and_then(JsonValue::as_array)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].get_str("path"), Some(path));
    assert_eq!(hits[0].get_str("display_name"), Some("Harbor lookout"));

    let args = parse_json(
        r#"{"lst_code":41,"category":"map","suggest_free_lst_code_for":"map","min_code":41}"#,
    )
    .unwrap();
    let (err, result) = parse_tool_payload(&call_tool(&mut ctx, 3, "pvf_resolve_reference", args));
    assert!(!err, "{result}");
    let result = parse_json(&result).unwrap();
    assert_eq!(
        result
            .get("suggested_free_lst_code")
            .and_then(JsonValue::as_i64),
        Some(44)
    );
    let hits = result.get("lst_matches").unwrap().as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].get_str("category"), Some("list/map.lst"));
    assert_eq!(hits[1].get_str("category"), Some("map/map.lst"));
}

#[test]
fn audit_cursor_survives_proofreading_and_rejects_ambiguous_offset() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(build_test_pack()));
    session.tag_index.present_tags = vec![
        "zzreview c".into(),
        "zzreview a".into(),
        "zzreview b".into(),
    ];
    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };
    let mut after = String::new();
    for suffix in ["a", "b", "c"] {
        let args = JsonValue::obj(vec![
            ("audit_filter", JsonValue::String("needs_proofread".into())),
            ("keyword", JsonValue::String("zzreview".into())),
            ("include_samples", JsonValue::Bool(false)),
            ("limit", JsonValue::Number(1.0)),
            ("after_tag", JsonValue::String(after)),
        ]);
        let (err, text) = parse_tool_payload(&call_tool(&mut ctx, 1, "pvf_query_bookmarks", args));
        assert!(!err, "{text}");
        let value = parse_json(&text).unwrap();
        let expected = format!("zzreview {suffix}");
        assert_eq!(value.get_str("next_after_tag"), Some(expected.as_str()));
        assert_eq!(value.get("returned").and_then(JsonValue::as_usize), Some(1));
        assert_eq!(value.get_bool("has_more", false), suffix != "c");
        after = expected.clone();
        let (err, text) = parse_tool_payload(&call_tool(
            &mut ctx,
            2,
            "pvf_upsert_bookmark",
            JsonValue::obj(vec![
                ("tag", JsonValue::String(expected)),
                ("comment", JsonValue::String("已校订".into())),
                ("reason", JsonValue::String("游标回归".into())),
            ]),
        ));
        assert!(!err, "{text}");
    }
    let (err, _) = parse_tool_payload(&call_tool(
        &mut ctx,
        3,
        "pvf_query_bookmarks",
        JsonValue::obj(vec![
            ("audit_filter", JsonValue::String("needs_proofread".into())),
            ("after_tag", JsonValue::String(after)),
            ("offset", JsonValue::Number(1.0)),
        ]),
    ));
    assert!(err);
}

#[test]
fn mcp_initialize_resources_prompts_and_skill_constraints() {
    let init_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(1.0)),
        ("method", JsonValue::String("initialize".into())),
        (
            "params",
            JsonValue::obj(vec![(
                "protocolVersion",
                JsonValue::String("2025-11-25".into()),
            )]),
        ),
    ]);
    let init_resp = handle_jsonrpc(&init_req, None).expect("initialize response");
    assert_eq!(
        init_resp
            .get("result")
            .and_then(|r| r.get_str("protocolVersion")),
        Some("2025-11-25")
    );
    assert!(!to_json_compact(&init_resp).contains('\n'));

    // Notifications without `id` return `None`.
    let notif = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        (
            "method",
            JsonValue::String("notifications/initialized".into()),
        ),
    ]);
    assert!(handle_jsonrpc(&notif, None).is_none());

    // Standard MCP client probe methods (`resources/templates/list`, `logging/setLevel`) must succeed.
    let tmpl_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(20.0)),
        (
            "method",
            JsonValue::String("resources/templates/list".into()),
        ),
    ]);
    let tmpl_resp = handle_jsonrpc(&tmpl_req, None).expect("templates response");
    assert!(
        tmpl_resp
            .get("result")
            .and_then(|r| r.get("resourceTemplates"))
            .and_then(JsonValue::as_array)
            .is_some()
    );
    let log_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(21.0)),
        ("method", JsonValue::String("logging/setLevel".into())),
        (
            "params",
            JsonValue::obj(vec![("level", JsonValue::String("info".into()))]),
        ),
    ]);
    assert!(
        handle_jsonrpc(&log_req, None)
            .and_then(|r| r.get("result").cloned())
            .is_some()
    );

    // All 10 orthogonal tools must be advertised with titles, sparse ToolAnnotations (omitted on
    // mutating tools like ida-mcp), and strict `< 7_200` byte compact budget.
    let list_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(2.0)),
        ("method", JsonValue::String("tools/list".into())),
    ]);
    let list_resp = handle_jsonrpc(&list_req, None).expect("tools/list response");
    let tools_compact = to_json_compact(&list_resp);
    assert!(
        tools_compact.len() < 7_200,
        "tools/list schema should stay lean to save LLM context, got {} bytes",
        tools_compact.len()
    );
    let init_instr = init_resp
        .get("result")
        .and_then(|r| r.get_str("instructions"))
        .expect("initialize instructions");
    assert!(
        init_instr.len() < 300,
        "initialize.instructions must stay routing-only and concise, got {} bytes",
        init_instr.len()
    );
    let tools = list_resp
        .get("result")
        .and_then(|r| r.get("tools"))
        .and_then(JsonValue::as_array)
        .expect("tools array");
    assert_eq!(tools.len(), 10);
    for t in tools {
        let name = t.get_str("name").expect("tool name");
        assert!(t.get_str("title").is_some(), "missing title on {name}");
        let expected_ro = matches!(
            name,
            "pvf_workspace_status"
                | "pvf_reference"
                | "pvf_search"
                | "pvf_read_file"
                | "pvf_resolve_reference"
                | "pvf_query_bookmarks"
                | "pvf_inspect_media"
        );
        if expected_ro {
            let ann = t
                .get("annotations")
                .unwrap_or_else(|| panic!("read-only tool {name} must carry readOnlyHint"));
            assert!(
                ann.get_bool("readOnlyHint", false),
                "expected readOnlyHint=true on {name}"
            );
        } else {
            assert!(
                t.get("annotations").is_none(),
                "mutating tool {name} should omit redundant annotations like ida-mcp"
            );
        }
    }

    // `pvf_reference` works even before a PVF archive is opened (like IDA MCP's `reference`).
    let ref_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(22.0)),
        ("method", JsonValue::String("tools/call".into())),
        (
            "params",
            JsonValue::obj(vec![
                ("name", JsonValue::String("pvf_reference".into())),
                (
                    "arguments",
                    JsonValue::obj(vec![("query", JsonValue::String("lst".into()))]),
                ),
            ]),
        ),
    ]);
    let (ref_err, ref_txt) =
        parse_tool_payload(&handle_jsonrpc(&ref_req, None).expect("pvf_reference response"));
    assert!(!ref_err);
    assert!(ref_txt.contains("严禁重复写顶层目录前缀"));

    let overview_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(23.0)),
        ("method", JsonValue::String("tools/call".into())),
        (
            "params",
            JsonValue::obj(vec![
                ("name", JsonValue::String("pvf_reference".into())),
                (
                    "arguments",
                    JsonValue::obj(vec![("query", JsonValue::String("overview".into()))]),
                ),
            ]),
        ),
    ]);
    let (ov_err, ov_txt) =
        parse_tool_payload(&handle_jsonrpc(&overview_req, None).expect("overview response"));
    assert!(!ov_err);
    assert!(ov_txt.contains("syntax") && ov_txt.contains("bookmarks"));

    // JSON-RPC batch array `[...]` must return an array of matching responses.
    let batch = JsonValue::Array(vec![
        JsonValue::obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(10.0)),
            ("method", JsonValue::String("ping".into())),
        ]),
        notif,
        JsonValue::obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(11.0)),
            ("method", JsonValue::String("ping".into())),
        ]),
    ]);
    let batch_resp = handle_jsonrpc_message(&batch, None).expect("batch response");
    let batch_arr = batch_resp.as_array().expect("batch array response");
    assert_eq!(batch_arr.len(), 2);

    // Skill resource must encode hard Classic PVF constraints.
    let res_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(3.0)),
        ("method", JsonValue::String("resources/read".into())),
        (
            "params",
            JsonValue::obj(vec![("uri", JsonValue::String(SKILL_RESOURCE_URI.into()))]),
        ),
    ]);
    let res_resp = handle_jsonrpc(&res_req, None).expect("resources/read response");
    let skill_text = res_resp
        .get("result")
        .and_then(|r| r.get("contents"))
        .and_then(JsonValue::as_array)
        .and_then(|arr| arr.first())
        .and_then(|c| c.get_str("text"))
        .expect("skill text");
    assert_eq!(skill_text, render_pvf_skill_markdown());
    let line_count = skill_text.lines().count();
    assert!(
        (45..=145).contains(&line_count),
        "SKILL.md should be balanced in length, got {line_count} lines"
    );
    assert!(skill_text.contains("先摸清当前 PVF 是什么底子"));
    assert!(skill_text.contains("改哪里、查什么"));
    assert!(skill_text.contains("韩文原版注释"));
    assert!(skill_text.contains("原值 → 新值"));
    assert!(skill_text.contains("#PVF_File"));
    assert!(skill_text.contains("Tab"));
    assert!(skill_text.contains("pvf_query_bookmarks"));
    assert!(skill_text.contains("pvf_upsert_bookmark"));

    let session = WorkspaceSession::new_ephemeral();
    // When MCP bridge is live, the copyable prompt stays compact (omitting setup boilerplate).
    let live_prompt = build_ai_assist_prompt_with(
        &session,
        Some(19527),
        None,
        None,
        None,
        PromptScenario::General,
    );
    assert!(live_prompt.contains("arad-forge"));
    assert!(!live_prompt.contains("Stdio："));
    // When MCP bridge is stopped, the prompt includes connection setup & Skill URI.
    let offline_prompt =
        build_ai_assist_prompt_with(&session, None, None, None, None, PromptScenario::General);
    assert!(offline_prompt.contains("http://127.0.0.1:19527/mcp"));
    assert!(offline_prompt.contains(SKILL_RESOURCE_URI));
    let proof_prompt = build_ai_assist_prompt_with(
        &session,
        Some(19527),
        None,
        None,
        None,
        PromptScenario::ProofreadBookmarks,
    );
    assert!(proof_prompt.contains("needs_proofread"));
}

#[test]
fn mcp_pvf_read_bookmarks_search_edit_and_ai_rollback() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(build_test_pack()));
    let _ = session.select_file("skill/swordman/ghostslash.skl");
    let orig_bytes = session.selected_raw.clone();

    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: Some(EditorCursorSnapshot {
            line_1based: 5,
            active_section: Some("[cool time]".into()),
            selected_lines: Some((5, 6)),
            selected_text: Some("[cool time]\n\t1.5".into()),
        }),
        mcp_port: Some(19527),
        effects: Vec::new(),
    };

    // 1. Workspace status & list files
    let (err, status_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        1,
        "pvf_workspace_status",
        JsonValue::obj(vec![]),
    ));
    assert!(!err, "status error: {status_txt}");
    let status_json = parse_json(&status_txt).expect("status json");
    assert!(status_json.get_bool("is_open", false));
    assert!(status_json.get_bool("can_edit", false));
    let profile = status_json
        .get("pvf_profile")
        .expect("pvf_profile must be returned in pvf_workspace_status");
    assert_eq!(
        profile.get_str("script_storage"),
        Some("classic_binary_b0d0")
    );
    assert!(
        profile
            .get("top_directories")
            .and_then(JsonValue::as_array)
            .is_some()
    );
    assert!(
        profile
            .get("lst_registries")
            .and_then(JsonValue::as_array)
            .is_some()
    );

    let (err, ls_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        2,
        "pvf_search",
        JsonValue::obj(vec![
            ("prefix", JsonValue::String("skill/".into())),
            ("ext", JsonValue::String("skl".into())),
        ]),
    ));
    assert!(!err, "browse error: {ls_txt}");
    assert!(ls_txt.contains("skill/swordman/ghostslash.skl"));

    // 2. Read file with compact sparse tag annotations (omitting nulls & full-file outline)
    let (err, read_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        3,
        "pvf_read_file",
        JsonValue::obj(vec![(
            "path",
            JsonValue::String("skill/swordman/ghostslash.skl".into()),
        )]),
    ));
    assert!(!err, "read error: {read_txt}");
    let read_json = parse_json(&read_txt).expect("read json");
    assert!(read_json.get_bool("is_script_editable", false));
    assert!(
        read_json.get("outline").is_none(),
        "un-truncated full read should omit redundant outline"
    );
    let tag_ann = read_json
        .get("tag_annotations")
        .and_then(JsonValue::as_array)
        .expect("tag_annotations array");
    assert!(!tag_ann.is_empty(), "expected resolved tag annotations");
    assert!(tag_ann[0].get_str("src").is_some());
    assert!(tag_ann[0].get("norm").is_none());

    // 3. Query bookmarks & upsert custom tag bookmark
    let (err, bm_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        4,
        "pvf_query_bookmarks",
        JsonValue::obj(vec![
            ("keyword", JsonValue::String("技能".into())),
            ("include_notes", JsonValue::Bool(true)),
        ]),
    ));
    assert!(!err, "bookmarks error: {bm_txt}");
    assert!(bm_txt.contains("dir_notes"));

    let (err, up_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        5,
        "pvf_upsert_bookmark",
        JsonValue::obj(vec![
            ("kind", JsonValue::String("tag".into())),
            ("tag", JsonValue::String("[custom ai test]".into())),
            ("comment", JsonValue::String("测试自定义书签".into())),
        ]),
    ));
    assert!(!err, "upsert error: {up_txt}");
    assert!(
        ctx.effects
            .iter()
            .any(|e| matches!(e, McpUiEffect::AnnotationsChanged))
    );

    // 4. Dry-run syntax check via `pvf_edit_file(dry_run=true)` rejects space-separated invalid token
    let (err, bad_chk_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        6,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            (
                "content",
                JsonValue::String("#PVF_File\n[price] 50000\n".into()),
            ),
            ("dry_run", JsonValue::Bool(true)),
        ]),
    ));
    assert!(
        !err,
        "dry_run should return structured diagnostics: {bad_chk_txt}"
    );
    let bad_chk = parse_json(&bad_chk_txt).expect("check json");
    assert!(!bad_chk.get_bool("passed", true));
    assert_eq!(ctx.session.selected_raw, orig_bytes);

    // 5. Dirty-editor conflict guard blocks AI edit, delete, and rollback of unsaved manual edits
    ctx.editor_dirty_paths = &["etc/other.etc", "skill/swordman/ghostslash.skl"];
    let (is_err, dirty_msg) = parse_tool_payload(&call_tool(
        &mut ctx,
        7,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            ("reason", JsonValue::String("测试冲突保护".into())),
            (
                "edits",
                JsonValue::Array(vec![JsonValue::obj(vec![
                    ("old_text", JsonValue::String("\t1.5".into())),
                    ("new_text", JsonValue::String("\t2.5".into())),
                ])]),
            ),
        ]),
    ));
    assert!(is_err, "dirty guard must fail on edit");
    assert!(dirty_msg.contains("dirty"));

    let (del_dirty_err, del_dirty_msg) = parse_tool_payload(&call_tool(
        &mut ctx,
        71,
        "pvf_edit_file",
        JsonValue::obj(vec![
            ("op", JsonValue::String("delete".into())),
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            ("reason", JsonValue::String("测试脏删除保护".into())),
        ]),
    ));
    assert!(del_dirty_err, "dirty guard must fail on delete");
    assert!(del_dirty_msg.contains("dirty"));

    let (rb_dirty_err, rb_dirty_msg) = parse_tool_payload(&call_tool(
        &mut ctx,
        72,
        "pvf_rollback_history",
        JsonValue::obj(vec![("mode", JsonValue::String("last_ai_batch".into()))]),
    ));
    assert!(rb_dirty_err, "dirty guard must fail on rollback");
    assert!(rb_dirty_msg.contains("dirty"));
    ctx.editor_dirty_paths = &[];

    // 6. Surgical AI patch succeeds, records HistoryActor::Ai + reason, and updates bytes
    let (is_err, edit_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        8,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            (
                "reason",
                JsonValue::String("将伤害系数从 1.5 提升至 3.5".into()),
            ),
            (
                "edits",
                JsonValue::Array(vec![JsonValue::obj(vec![
                    ("old_text", JsonValue::String("\t1.5".into())),
                    ("new_text", JsonValue::String("\t3.5".into())),
                ])]),
            ),
        ]),
    ));
    assert!(!is_err, "edit failed: {edit_txt}");
    assert_eq!(ctx.session.history.cursor, 2);
    assert_eq!(ctx.session.history.active_ai_steps(), 2);
    assert_eq!(ctx.session.history.steps[1].actor, HistoryActor::Ai);
    assert_eq!(
        ctx.session.history.steps[1].note.as_deref(),
        Some("将伤害系数从 1.5 提升至 3.5")
    );
    assert_ne!(ctx.session.selected_raw, orig_bytes);

    // 7. Rollback AI batch restores exact original bytes AND original bookmarks
    let (is_err, rb_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        9,
        "pvf_rollback_history",
        JsonValue::obj(vec![("mode", JsonValue::String("last_ai_batch".into()))]),
    ));
    assert!(!is_err, "rollback failed: {rb_txt}");
    assert_eq!(ctx.session.history.cursor, 0);
    assert_eq!(ctx.session.selected_raw, orig_bytes);
    assert!(ctx.session.annotations.tag_bookmarks.is_empty());
}

#[test]
fn mcp_create_clone_sections_batch_bookmark_audit_and_media_png() {
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(build_test_pack()));
    let _ = session.select_file("skill/swordman/ghostslash.skl");

    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: Some(19527),
        effects: Vec::new(),
    };

    // 1. Create a new skill by cloning an existing template + applying surgical patches via `pvf_edit_file`
    let (is_err, create_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        1,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash_ex.skl".into()),
            ),
            (
                "clone_from",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            (
                "edits",
                JsonValue::Array(vec![JsonValue::obj(vec![
                    ("old_text", JsonValue::String("\t1.5".into())),
                    ("new_text", JsonValue::String("\t0.8".into())),
                ])]),
            ),
            ("reason", JsonValue::String("克隆鬼斩创建强化版技能".into())),
        ]),
    ));
    assert!(!is_err, "create failed: {create_txt}");
    assert!(
        ctx.session
            .is_existing_entry("skill/swordman/ghostslash_ex.skl")
    );

    // 2. Batch read with `paths` + `sections` filter
    let (is_err, batch_read_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        2,
        "pvf_read_file",
        JsonValue::obj(vec![
            (
                "paths",
                JsonValue::Array(vec![
                    JsonValue::String("skill/swordman/ghostslash.skl".into()),
                    JsonValue::String("skill/swordman/ghostslash_ex.skl".into()),
                ]),
            ),
            (
                "sections",
                JsonValue::Array(vec![JsonValue::String("[cool time]".into())]),
            ),
        ]),
    ));
    assert!(!is_err, "batch read failed: {batch_read_txt}");
    let batch_json = parse_json(&batch_read_txt).expect("batch read json");
    let files = batch_json
        .get("files")
        .and_then(JsonValue::as_array)
        .expect("files array");
    assert_eq!(files.len(), 2);
    let c0 = files[0].get_str("content").expect("content 0");
    let c1 = files[1].get_str("content").expect("content 1");
    assert!(c0.contains("1.5") && !c0.contains("[consume MP]"));
    assert!(c1.contains("0.8") && !c1.contains("[consume MP]"));
    assert!(
        files[0]
            .get("matched_sections")
            .and_then(JsonValue::as_array)
            .is_some_and(|arr| !arr.is_empty()),
        "section-filtered reads must report true matched_sections line numbers"
    );
    assert!(
        files[0].get("tag_annotations").is_none()
            && batch_json
                .get("tag_annotations")
                .and_then(JsonValue::as_array)
                .is_some_and(|arr| !arr.is_empty()),
        "batch reads must hoist deduplicated tag_annotations to the top level"
    );
    assert!(
        files[0].get("outline").is_none(),
        "batch section reads with all requested sections matched should omit per-file outline"
    );

    // Single-file section read (also accepting single-string `sections`) includes compact string outline.
    let (single_sec_err, single_sec_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        21,
        "pvf_read_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            ("sections", JsonValue::String("[cool time]".into())),
        ]),
    ));
    assert!(
        !single_sec_err,
        "single section read failed: {single_sec_txt}"
    );
    let single_sec = parse_json(&single_sec_txt).expect("single sec json");
    let compact_outline = single_sec
        .get("outline")
        .and_then(JsonValue::as_array)
        .expect("single-file section read should include compact outline");
    assert!(
        compact_outline[0]
            .as_str()
            .is_some_and(|s| s.contains("[") && s.contains(" L")),
        "outline entries should be compact 1-line strings, got: {:?}",
        compact_outline[0]
    );

    // 3. Audit bookmarks + batch upsert + list history with diff + rollback
    let (is_err, audit_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        3,
        "pvf_query_bookmarks",
        JsonValue::obj(vec![(
            "audit_filter",
            JsonValue::String("needs_proofread".into()),
        )]),
    ));
    assert!(!is_err, "audit failed: {audit_txt}");

    let (is_err, bm_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        4,
        "pvf_upsert_bookmark",
        JsonValue::obj(vec![
            ("reason", JsonValue::String("批量校订书签与译名".into())),
            (
                "operations",
                JsonValue::Array(vec![
                    JsonValue::obj(vec![
                        ("kind", JsonValue::String("tag".into())),
                        ("tag", JsonValue::String("[cool time]".into())),
                        (
                            "comment",
                            JsonValue::String("技能冷却时间（秒/毫秒）".into()),
                        ),
                    ]),
                    JsonValue::obj(vec![
                        ("kind", JsonValue::String("file_note".into())),
                        (
                            "path",
                            JsonValue::String("skill/swordman/ghostslash_ex.skl".into()),
                        ),
                        ("comment", JsonValue::String("鬼斩·改".into())),
                    ]),
                ]),
            ),
        ]),
    ));
    assert!(!is_err, "batch bookmark upsert failed: {bm_txt}");
    assert_eq!(
        ctx.session
            .annotations
            .custom_file_note("skill/swordman/ghostslash_ex.skl"),
        Some("鬼斩·改")
    );

    let (is_err, hist_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        5,
        "pvf_workspace_status",
        JsonValue::obj(vec![("include_diff", JsonValue::Bool(true))]),
    ));
    assert!(!is_err, "workspace status with diff failed: {hist_txt}");
    assert!(hist_txt.contains("diff_preview"));

    // 4. Delete created file via `pvf_edit_file(op="delete")` and roll back everything to initial state
    let (is_err, del_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        6,
        "pvf_edit_file",
        JsonValue::obj(vec![
            ("op", JsonValue::String("delete".into())),
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash_ex.skl".into()),
            ),
            ("reason", JsonValue::String("清理测试克隆技能".into())),
        ]),
    ));
    assert!(!is_err, "delete failed: {del_txt}");
    assert!(
        !ctx.session
            .is_existing_entry("skill/swordman/ghostslash_ex.skl")
    );

    let (is_err, rb_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        7,
        "pvf_rollback_history",
        JsonValue::obj(vec![("mode", JsonValue::String("last_ai_batch".into()))]),
    ));
    assert!(!is_err, "rollback failed: {rb_txt}");
    assert_eq!(ctx.session.history.cursor, 0);
    assert!(ctx.session.annotations.tag_bookmarks.is_empty());
    assert!(
        ctx.session
            .annotations
            .custom_file_note("skill/swordman/ghostslash_ex.skl")
            .is_none()
    );

    // 5. Multimodal `pvf_inspect_media` against a synthetic NPK + V2 IMG returns PNG image block
    let img_bytes = build_synthetic_v2_img();
    let npk_bytes = build_synthetic_npk(&[("sprite/item/icon/test_sword.img", &img_bytes)]);
    let tmp_npk = std::env::temp_dir().join("arad_forge_mcp_media_test.npk");
    std::fs::write(&tmp_npk, &npk_bytes).expect("write temp npk");
    let npk_src = Source::open(&tmp_npk, EncodingChoice::Auto).expect("open temp npk");
    let mut media_session = WorkspaceSession::new_ephemeral();
    media_session.load_source_sync(npk_src);
    let mut media_ctx = McpHostContext {
        session: &mut media_session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };
    let resp = call_tool(
        &mut media_ctx,
        8,
        "pvf_inspect_media",
        JsonValue::obj(vec![
            ("search", JsonValue::String("test_sword".into())),
            (
                "img_path",
                JsonValue::String("sprite/item/icon/test_sword.img".into()),
            ),
            ("frame_index", JsonValue::Number(0.0)),
            ("render_png", JsonValue::Bool(true)),
        ]),
    );
    let _ = std::fs::remove_file(&tmp_npk);
    let content = resp
        .get("result")
        .and_then(|r| r.get("content"))
        .and_then(JsonValue::as_array)
        .expect("content array");
    assert_eq!(content.len(), 2, "expected text metadata + PNG image block");
    assert_eq!(content[1].get_str("type"), Some("image"));
    assert_eq!(content[1].get_str("mimeType"), Some("image/png"));
    assert!(
        content[1]
            .get_str("data")
            .is_some_and(|b64| b64.starts_with("iVBORw0KGgo")),
        "base64 payload must start with PNG signature"
    );
}

#[test]
fn mcp_http_loopback_bridge_roundtrip_and_origin_csrf_rejection() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_bg = Arc::clone(&wakes);
    let mut server = McpBridgeServer::start(
        0,
        false,
        Arc::new(move || {
            wakes_bg.fetch_add(1, Ordering::Relaxed);
        }),
    )
    .expect("start loopback MCP bridge");
    let port = server.port();

    // 1. Browser Origin header must be rejected with 403 Forbidden (CSRF / DNS-rebinding protection).
    {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let raw_req = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: https://evil.example\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        );
        s.write_all(raw_req.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(resp.starts_with("HTTP/1.1 403"), "got: {resp}");
    }

    // 2. GET /mcp must return 405 Method Not Allowed per MCP Streamable HTTP spec.
    {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let raw_req =
            format!("GET /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
        s.write_all(raw_req.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(resp.starts_with("HTTP/1.1 405"), "got: {resp}");
    }

    // 2b. Non-IPv4-loopback Host headers (including IPv6 `[::1]` and external hosts) must be rejected with 403.
    for bad_host in ["evil.example:19527", "[::1]:19527"] {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
        let raw_req =
            format!("GET /health HTTP/1.1\r\nHost: {bad_host}\r\nConnection: close\r\n\r\n");
        s.write_all(raw_req.as_bytes()).unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        assert!(
            resp.starts_with("HTTP/1.1 403"),
            "host {bad_host} got: {resp}"
        );
    }

    // 2c. HTTP/1.1 Transfer-Encoding: chunked POST /mcp roundtrips cleanly.
    {
        let chunked_client = thread::spawn(move || {
            let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            let payload = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
            let raw_req = format!(
                "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                payload.len(),
                payload
            );
            s.write_all(raw_req.as_bytes()).unwrap();
            let mut resp = String::new();
            let _ = s.read_to_string(&mut resp);
            resp
        });
        let mut chunk_handled = false;
        for _ in 0..100 {
            if let Some(req) = server.try_recv() {
                let resp = handle_jsonrpc(&req.payload, None);
                let _ = req.reply_tx.send(resp);
                chunk_handled = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(chunk_handled, "bridge did not receive chunked POST /mcp");
        let resp = chunked_client.join().expect("chunked thread");
        assert!(resp.starts_with("HTTP/1.1 200"), "chunked resp: {resp}");
        assert!(resp.contains(r#""id":7"#), "chunked body: {resp}");
    }

    // 3. Valid POST /mcp roundtrips through the UI bridge channel and wakes the app.
    let client_handle = thread::spawn(move || {
        let req = JsonValue::obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(42.0)),
            ("method", JsonValue::String("pvf_ping_probe".into())),
        ]);
        let init = JsonValue::obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(1.0)),
            ("method", JsonValue::String("initialize".into())),
            ("params", JsonValue::obj(vec![])),
        ]);
        let _ = req;
        forward_jsonrpc_http(port, &init)
    });

    // Simulate UI thread polling the bridge on wake.
    let mut handled = false;
    for _ in 0..100 {
        if let Some(req) = server.try_recv() {
            let resp = handle_jsonrpc(&req.payload, None);
            let _ = req.reply_tx.send(resp);
            handled = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(handled, "bridge did not receive POST /mcp request");
    assert!(wakes.load(Ordering::Relaxed) >= 1);

    let resp = client_handle
        .join()
        .expect("client thread")
        .expect("http roundtrip")
        .expect("json response");
    assert_eq!(
        resp.get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|s| s.get_str("name")),
        Some("arad-forge")
    );

    server.stop();
}

#[test]
fn mcp_foreign_name_filter_detects_mixed_jp_kr_and_excludes_chinese() {
    use arad_forge::core::archive::classic::ClassicPack;
    use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
    use arad_forge::core::text::TextEncoding;

    let pack = ClassicPack::from_memory_files(
        b"fa08bf71-4395-6a4b-a3e3-2617c9fee116".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                "equipment/jp_katana.equ",
                "[name]\n\t`火炎の太刀`\n".as_bytes(),
            ),
            (
                "equipment/kr_sword.equ",
                "[name]\n\t`眞: 귀검술`\n".as_bytes(),
            ),
            (
                "equipment/en_ring.equ",
                "[name]\n\t`Shadow Ring`\n".as_bytes(),
            ),
            (
                "equipment/cn_blade.equ",
                "[name]\n\t`流光星陨刀`\n".as_bytes(),
            ),
        ],
    );

    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };

    let (err, ls_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        1,
        "pvf_search",
        JsonValue::obj(vec![
            ("prefix", JsonValue::String("equipment/".into())),
            ("only_foreign_or_unnoted", JsonValue::Bool(true)),
        ]),
    ));
    assert!(!err, "list foreign error: {ls_txt}");
    assert!(
        ls_txt.contains("equipment/jp_katana.equ"),
        "Japanese Kanji+Kana must match: {ls_txt}"
    );
    assert!(
        ls_txt.contains("equipment/kr_sword.equ"),
        "Korean Hanja+Hangul must match: {ls_txt}"
    );
    assert!(
        ls_txt.contains("equipment/en_ring.equ"),
        "English must match: {ls_txt}"
    );
    assert!(
        !ls_txt.contains("equipment/cn_blade.equ"),
        "Chinese must be excluded: {ls_txt}"
    );
}

#[test]
fn mcp_lazy_session_tracer_and_self_healing_ai_ergonomics() {
    use arad_forge::core::archive::classic::ClassicPack;
    use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
    use arad_forge::core::text::TextEncoding;

    // 1. Lazy JSONL tracer: handshake-only + mcp_stopped leaves zero files on disk;
    //    first tool_call flushes buffer pre-execution and pairs with tool_result/tool_error via call_id;
    //    derives antigravity_session_path from artifacts_dir and rejects spoofed other_agent_session_path.
    let tmp_dir =
        std::env::temp_dir().join(format!("arad_forge_mcp_trace_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let handshake_only =
        McpSessionTracer::new_in_dir(tmp_dir.clone(), "stdio", Some("antigravity"));
    let init_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Number(1.0)),
        ("method", JsonValue::String("initialize".into())),
        (
            "params",
            JsonValue::obj(vec![
                ("protocolVersion", JsonValue::String("2025-11-25".into())),
                (
                    "clientInfo",
                    JsonValue::obj(vec![("name", JsonValue::String("test-agent".into()))]),
                ),
            ]),
        ),
    ]);
    let _ = handshake_only.begin_exchange(&init_req);
    handshake_only.record_stopped();
    assert!(
        !tmp_dir.exists() && !handshake_only.path().exists(),
        "handshake-only session must not create any trace file on disk"
    );

    let tracer = McpSessionTracer::new_in_dir(tmp_dir.clone(), "stdio", Some("antigravity"));
    let _ = tracer.begin_exchange(&init_req);
    let batch_req = JsonValue::Array(vec![
        JsonValue::obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(2.0)),
            ("method", JsonValue::String("tools/call".into())),
            (
                "params",
                JsonValue::obj(vec![
                    ("name", JsonValue::String("pvf_read_file".into())),
                    (
                        "arguments",
                        JsonValue::obj(vec![("path", JsonValue::String("a.skl".into()))]),
                    ),
                    (
                        "_meta",
                        JsonValue::obj(vec![
                            (
                                "antigravity.google/conversation_id",
                                JsonValue::String("conv-42".into()),
                            ),
                            (
                                "antigravity.google/artifacts_dir",
                                JsonValue::String("/tmp/brain/conv-42".into()),
                            ),
                            (
                                "claude_session_path",
                                JsonValue::String("/etc/spoofed.jsonl".into()),
                            ),
                        ]),
                    ),
                ]),
            ),
        ]),
        JsonValue::obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(3.0)),
            ("method", JsonValue::String("tools/call".into())),
            (
                "params",
                JsonValue::obj(vec![
                    ("name", JsonValue::String("pvf_edit_file".into())),
                    ("arguments", JsonValue::obj(vec![])),
                ]),
            ),
        ]),
    ]);
    let pending = tracer.begin_exchange(&batch_req);
    assert_eq!(pending.len(), 2);
    assert!(
        tracer.path().is_file(),
        "pre-execution tool_call must materialize trace file immediately"
    );
    let batch_resp = JsonValue::Array(vec![
        JsonValue::obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(2.0)),
            (
                "result",
                JsonValue::obj(vec![("isError", JsonValue::Bool(false))]),
            ),
        ]),
        JsonValue::obj(vec![
            ("jsonrpc", JsonValue::String("2.0".into())),
            ("id", JsonValue::Number(3.0)),
            (
                "result",
                JsonValue::obj(vec![
                    ("isError", JsonValue::Bool(true)),
                    (
                        "content",
                        JsonValue::Array(vec![JsonValue::obj(vec![
                            ("type", JsonValue::String("text".into())),
                            ("text", JsonValue::String("missing path".into())),
                        ])]),
                    ),
                ]),
            ),
        ]),
    ]);
    tracer.finish_exchange(&pending, Some(&batch_resp), 2.5);
    tracer.record_stopped();

    let gui_label = describe_gui_call(&batch_req, Some(&batch_resp), 2.5).expect("gui label");
    assert!(gui_label.contains("batch(2:") && gui_label.contains("✗"));

    let lines: Vec<String> = std::fs::read_to_string(tracer.path())
        .expect("read trace")
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        lines.len(),
        7,
        "expected mcp_started + mcp_initialized + 2x tool_call + tool_result + tool_error + mcp_stopped"
    );
    assert!(lines[0].contains("mcp_started") && lines[0].contains("antigravity"));
    assert!(lines[1].contains("mcp_initialized"));
    assert!(
        lines[2].contains("tool_call")
            && lines[2].contains(&pending[0].call_id)
            && lines[2].contains("antigravity_session_path")
            && lines[2].contains("transcript_full.jsonl")
            && !lines[2].contains("spoofed"),
        "unexpected tool_call line: {}",
        lines[2]
    );
    assert!(lines[4].contains("tool_result") && lines[4].contains(&pending[0].call_id));
    assert!(lines[5].contains("tool_error") && lines[5].contains(&pending[1].call_id));
    assert!(lines[6].contains("mcp_stopped"));
    let _ = std::fs::remove_dir_all(&tmp_dir);

    // 2. Self-healing AI ergonomics: fuzzy path suggestion, space-vs-Tab patch hint, `//` diag,
    //    `.lst` duplicate top-dir prefix guardrail, and liberal flat `old_text`/`new_text`.
    let pack = ClassicPack::from_memory_files(
        b"fa08bf71-4395-6a4b-a3e3-2617c9fee116".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                "skill/skill.lst",
                "#PVF_File\n10\t`swordman/ghostslash.skl`\n".as_bytes(),
            ),
            (
                "skill/swordman/ghostslash.skl",
                "[name]\n\t`鬼斩`\n[cool time]\n\t6000\n".as_bytes(),
            ),
        ],
    );
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };

    // 2a. Missing top directory triggers suffix suggestion
    let (miss_err, miss_msg) = parse_tool_payload(&call_tool(
        &mut ctx,
        1,
        "pvf_read_file",
        JsonValue::obj(vec![(
            "path",
            JsonValue::String("swordman/ghostslash.skl".into()),
        )]),
    ));
    assert!(miss_err);
    assert!(
        miss_msg.contains("skill/swordman/ghostslash.skl"),
        "expected fuzzy suffix suggestion, got: {miss_msg}"
    );

    // 2b. Spaces instead of Tab in `old_text` echoes actual Tab-escaped line for 1-shot recovery
    let (ws_err, ws_msg) = parse_tool_payload(&call_tool(
        &mut ctx,
        2,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            ("reason", JsonValue::String("测试空格提示".into())),
            (
                "old_text",
                JsonValue::String("[cool time]\n    6000".into()),
            ),
            ("new_text", JsonValue::String("[cool time]\n\t3000".into())),
        ]),
    ));
    assert!(ws_err);
    assert!(
        ws_msg.contains("Tab") && ws_msg.contains("\\t6000"),
        "expected Tab-vs-Space recovery snippet, got: {ws_msg}"
    );

    // 2c. Liberal flat `old_text`/`new_text` succeeds when Tab matches
    let (flat_err, flat_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        3,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            ("reason", JsonValue::String("缩短鬼斩冷却".into())),
            ("old_text", JsonValue::String("[cool time]\n\t6000".into())),
            ("new_text", JsonValue::String("[cool time]\n\t3000".into())),
        ]),
    ));
    assert!(
        !flat_err,
        "flat old_text/new_text should succeed: {flat_txt}"
    );

    // 2d. `.lst` duplicate top-dir prefix guardrail catches `skill/swordman/...` inside `skill/skill.lst`
    let (lst_err, lst_msg) = parse_tool_payload(&call_tool(
        &mut ctx,
        4,
        "pvf_edit_file",
        JsonValue::obj(vec![
            ("path", JsonValue::String("skill/skill.lst".into())),
            ("reason", JsonValue::String("测试重复前缀拦截".into())),
            (
                "edits",
                JsonValue::Array(vec![JsonValue::obj(vec![
                    (
                        "old_text",
                        JsonValue::String("10\t`swordman/ghostslash.skl`".into()),
                    ),
                    (
                        "new_text",
                        JsonValue::String(
                            "10\t`swordman/ghostslash.skl`\n11\t`skill/swordman/ghostslash.skl`"
                                .into(),
                        ),
                    ),
                ])]),
            ),
        ]),
    ));
    assert!(lst_err, "duplicate top-dir prefix in .lst must be rejected");
    assert!(
        lst_msg.contains("重复包含了顶层目录") && lst_msg.contains("swordman/ghostslash.skl"),
        "expected clear .lst prefix fix hint, got: {lst_msg}"
    );
}

#[test]
fn mcp_metadata_matches_golden_snapshot() {
    let init_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::String("initialize".into())),
        ("method", JsonValue::String("initialize".into())),
        (
            "params",
            JsonValue::obj(vec![(
                "protocolVersion",
                JsonValue::String("2025-11-25".into()),
            )]),
        ),
    ]);
    let mut init_result = handle_jsonrpc(&init_req, None)
        .expect("initialize")
        .get("result")
        .expect("init result")
        .clone();
    // Normalize package version to "<package-version>" just like ida-mcp's test_tool_metadata.py.
    if let JsonValue::Object(ref mut entries) = init_result {
        for (k, v) in entries.iter_mut() {
            if k == "serverInfo"
                && let JsonValue::Object(ref mut si) = *v
            {
                for (sk, sv) in si.iter_mut() {
                    if sk == "version" {
                        *sv = JsonValue::String("<package-version>".into());
                    }
                }
            }
        }
    }

    let list_req = JsonValue::obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::String("tools/list".into())),
        ("method", JsonValue::String("tools/list".into())),
    ]);
    let list_result = handle_jsonrpc(&list_req, None)
        .expect("tools/list")
        .get("result")
        .expect("list result")
        .clone();

    let snapshot = JsonValue::obj(vec![
        ("initialize", init_result),
        ("tools/list", list_result),
    ]);
    let actual = to_json_pretty(&snapshot);

    let snapshot_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("service")
        .join("mcp")
        .join("mcp_metadata.json");
    if std::env::var("ARAD_FORGE_UPDATE_SNAPSHOTS").as_deref() == Ok("1") {
        std::fs::write(&snapshot_path, actual.as_bytes()).expect("write golden mcp_metadata.json");
    }
    let expected = std::fs::read_to_string(&snapshot_path).unwrap_or_default();
    let expected_norm = expected.replace("\r\n", "\n");
    assert_eq!(
        actual, expected_norm,
        "MCP metadata differs from src/service/mcp/mcp_metadata.json; if intentional, regenerate with ARAD_FORGE_UPDATE_SNAPSHOTS=1 cargo test mcp_metadata_matches_golden_snapshot"
    );
}

#[test]
fn mcp_acid_batch_hybrid_reference_multilst_pagination_diff_and_spill() {
    use arad_forge::core::archive::classic::ClassicPack;
    use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
    use arad_forge::core::text::TextEncoding;

    let big_body = (1..=2000)
        .map(|i| format!("\t`spill_test_payload_entry_line_{i:05}_padding_bytes`"))
        .collect::<Vec<_>>()
        .join("\n");
    let big_script = format!("#PVF_File\n[name]\n\t`超长测试`\n[static data]\n{big_body}\n");

    let pack = ClassicPack::from_memory_files(
        b"fa08bf71-4395-6a4b-a3e3-2617c9fee116".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::UTF8,
        &[
            (
                "skill/skilllist.lst",
                "#PVF_File\n0\t`swordman.lst`\n".as_bytes(),
            ),
            (
                "skill/swordman.lst",
                "#PVF_File\n10\t`swordman/ghostslash.skl`\n".as_bytes(),
            ),
            (
                "skill/swordman/ghostslash.skl",
                "[name]\n\t`鬼斩`\n[cool time]\n\t6000\n[consume MP]\n\t120\n".as_bytes(),
            ),
            ("etc/big_table.etc", big_script.as_bytes()),
            ("n_string.lst", "0\t`stringtable.str`\n".as_bytes()),
            ("stringtable.str", "name_ghost>鬼斩原名\n".as_bytes()),
        ],
    );

    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    let _ = session.select_file("skill/swordman/ghostslash.skl");
    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: Some(19527),
        effects: Vec::new(),
    };

    // 1. Multi-`.lst` resolution (`skill/swordman.lst`), skipping meta-list `skill/skilllist.lst`,
    //    plus direct `<0::name_ghost`预览`>` inline string link parsing.
    let (err, res_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        1,
        "pvf_resolve_reference",
        JsonValue::obj(vec![
            (
                "target_path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            ("lst_code", JsonValue::Number(10.0)),
            ("category", JsonValue::String("skill/swordman.lst".into())),
            (
                "suggest_free_lst_code_for",
                JsonValue::String("skill/swordman.lst".into()),
            ),
            (
                "str_key",
                JsonValue::String("<0::name_ghost`旧预览`>".into()),
            ),
        ]),
    ));
    assert!(!err, "resolve failed: {res_txt}");
    let res_json = parse_json(&res_txt).expect("resolve json");
    assert_eq!(
        res_json.get("lst_code").and_then(JsonValue::as_i64),
        Some(10)
    );
    assert_eq!(
        res_json
            .get("suggested_free_lst_code")
            .and_then(JsonValue::as_i64),
        Some(11)
    );
    assert_eq!(res_json.get_str("string_link"), Some("鬼斩原名"));

    // 2. Hybrid `pvf_reference`: live 4-tier `[tag]` dictionary + real archive `Examples:` + `categories`.
    let (err, ref_tag_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        2,
        "pvf_reference",
        JsonValue::obj(vec![("query", JsonValue::String("[cool time]".into()))]),
    ));
    assert!(!err, "hybrid reference failed: {ref_tag_txt}");
    assert!(
        ref_tag_txt.contains("Tag Dictionary")
            && ref_tag_txt.contains("[cool time]")
            && ref_tag_txt.contains("Examples")
            && ref_tag_txt.contains("ghostslash.skl"),
        "expected live tag dictionary + archive example, got: {ref_tag_txt}"
    );
    let (err, cat_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        3,
        "pvf_reference",
        JsonValue::obj(vec![("query", JsonValue::String("categories".into()))]),
    ));
    assert!(!err && cat_txt.contains("equipment") && cat_txt.contains(".skl"));

    // 3. ACID rollback atomicity: if `.lst` has duplicate prefix in the same batch as `create`,
    //    ZERO files are created or modified.
    let (bad_batch_err, bad_batch_msg) = parse_tool_payload(&call_tool(
        &mut ctx,
        4,
        "pvf_edit_file",
        JsonValue::obj(vec![
            ("reason", JsonValue::String("测试原子失败回滚".into())),
            (
                "batch",
                JsonValue::Array(vec![
                    JsonValue::obj(vec![
                        (
                            "path",
                            JsonValue::String("skill/swordman/ghostslash_bad.skl".into()),
                        ),
                        (
                            "clone_from",
                            JsonValue::String("skill/swordman/ghostslash.skl".into()),
                        ),
                    ]),
                    JsonValue::obj(vec![
                        ("path", JsonValue::String("skill/swordman.lst".into())),
                        (
                            "old_text",
                            JsonValue::String("10\t`swordman/ghostslash.skl`".into()),
                        ),
                        (
                            "new_text",
                            JsonValue::String(
                                "10\t`swordman/ghostslash.skl`\n11\t`skill/swordman/ghostslash_bad.skl`"
                                    .into(),
                            ),
                        ),
                    ]),
                ]),
            ),
        ]),
    ));
    assert!(bad_batch_err, "duplicate prefix batch must fail");
    assert!(bad_batch_msg.contains("重复包含了顶层目录"));
    assert!(
        !ctx.session
            .is_existing_entry("skill/swordman/ghostslash_bad.skl"),
        "ACID batch must not leave newly created file behind when .lst fails"
    );

    // 4. Single-batch ACID `create` + `.lst` registration succeeds, and `pvf_rollback_history` undoes both.
    let (ok_batch_err, ok_batch_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        5,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "reason",
                JsonValue::String("克隆新技能并注册 swordman.lst".into()),
            ),
            (
                "batch",
                JsonValue::Array(vec![
                    JsonValue::obj(vec![
                        (
                            "path",
                            JsonValue::String("skill/swordman/ghostslash_new.skl".into()),
                        ),
                        (
                            "clone_from",
                            JsonValue::String("skill/swordman/ghostslash.skl".into()),
                        ),
                        ("old_text", JsonValue::String("\t6000".into())),
                        ("new_text", JsonValue::String("\t3000".into())),
                    ]),
                    JsonValue::obj(vec![
                        ("path", JsonValue::String("skill/swordman.lst".into())),
                        (
                            "old_text",
                            JsonValue::String("10\t`swordman/ghostslash.skl`".into()),
                        ),
                        (
                            "new_text",
                            JsonValue::String(
                                "10\t`swordman/ghostslash.skl`\n11\t`swordman/ghostslash_new.skl`"
                                    .into(),
                            ),
                        ),
                    ]),
                ]),
            ),
        ]),
    ));
    assert!(!ok_batch_err, "ACID batch failed: {ok_batch_txt}");
    assert!(
        ctx.session
            .is_existing_entry("skill/swordman/ghostslash_new.skl")
    );

    // 5. Creating a standalone non-.lst file emits dynamic pre-stripped `lst_hint` even on step > 1.
    let (solo_err, solo_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        6,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash_solo.skl".into()),
            ),
            (
                "clone_from",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            ("reason", JsonValue::String("单独克隆技能".into())),
        ]),
    ));
    assert!(!solo_err, "solo create failed: {solo_txt}");
    let solo_json = parse_json(&solo_txt).expect("solo json");
    assert!(
        solo_json
            .get_str("lst_hint")
            .is_some_and(|h| h.contains("swordman/ghostslash_solo.skl")),
        "expected dynamic pre-stripped lst_hint, got: {solo_txt}"
    );

    // 6. Shift-resilient diff in `pvf_workspace_status(include_diff=true)` after inserting lines at top.
    let (ins_err, ins_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        7,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("skill/swordman/ghostslash.skl".into()),
            ),
            ("reason", JsonValue::String("插入新标签行".into())),
            ("old_text", JsonValue::String("[name]\n\t`鬼斩`".into())),
            (
                "new_text",
                JsonValue::String("[name]\n\t`鬼斩`\n[explain]\n\t`测试说明`".into()),
            ),
        ]),
    ));
    assert!(!ins_err, "insert edit failed: {ins_txt}");
    let (st_err, st_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        8,
        "pvf_workspace_status",
        JsonValue::obj(vec![("include_diff", JsonValue::Bool(true))]),
    ));
    assert!(!st_err, "status diff failed: {st_txt}");
    let st_json = parse_json(&st_txt).expect("status json");
    let steps = st_json
        .get("history")
        .and_then(|h| h.get("steps"))
        .and_then(JsonValue::as_array)
        .expect("history steps");
    let last_diff = steps
        .last()
        .and_then(|s| s.get_str("diff_preview"))
        .expect("last diff_preview");
    assert!(
        last_diff.contains("+L3: [explain]") && !last_diff.contains("[consume MP]"),
        "shift-resilient diff must not mark unchanged shifted lines as modified: {last_diff}"
    );

    // 7. `pvf_query_bookmarks` pagination (`offset` + `has_more`).
    let (pg_err, pg_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        9,
        "pvf_query_bookmarks",
        JsonValue::obj(vec![
            ("keyword", JsonValue::String("a".into())),
            ("offset", JsonValue::Number(1.0)),
            ("limit", JsonValue::Number(2.0)),
        ]),
    ));
    assert!(!pg_err, "bookmark pagination failed: {pg_txt}");
    let pg_json = parse_json(&pg_txt).expect("pg json");
    assert_eq!(pg_json.get("offset").and_then(JsonValue::as_usize), Some(1));
    assert_eq!(
        pg_json.get("returned").and_then(JsonValue::as_usize),
        Some(2)
    );
    assert!(pg_json.get_bool("has_more", false));

    // 8. Spill-to-file truncation when output exceeds 50KB / 2000 lines.
    let (big_err, big_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        10,
        "pvf_read_file",
        JsonValue::obj(vec![
            ("path", JsonValue::String("etc/big_table.etc".into())),
            ("max_lines", JsonValue::Number(2000.0)),
            ("open_in_editor", JsonValue::Bool(true)),
        ]),
    ));
    assert!(!big_err);
    assert!(
        ctx.effects.iter().any(
            |e| matches!(e, McpUiEffect::OpenFile { path, .. } if path == "etc/big_table.etc")
        )
    );
    assert!(
        big_txt.contains("Output truncated to 2000 lines or 50.0KB")
            && big_txt.contains("Full output: "),
        "expected spill-to-file truncation footer, got len={}",
        big_txt.len()
    );
    let spill_path = big_txt
        .split("Full output: ")
        .nth(1)
        .and_then(|s| s.strip_suffix(']'))
        .expect("spill path");
    assert!(
        PathBuf::from(spill_path).is_file(),
        "spill file must exist on disk: {spill_path}"
    );
    let _ = std::fs::remove_file(spill_path);

    // 9. Rollback last AI batch cleanly restores cursor to 0 and removes both created files.
    let (rb_err, rb_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        11,
        "pvf_rollback_history",
        JsonValue::obj(vec![("mode", JsonValue::String("last_ai_batch".into()))]),
    ));
    assert!(!rb_err, "rollback failed: {rb_txt}");
    assert_eq!(ctx.session.history.cursor, 0);
    assert!(
        !ctx.session
            .is_existing_entry("skill/swordman/ghostslash_new.skl")
    );
    assert!(
        !ctx.session
            .is_existing_entry("skill/swordman/ghostslash_solo.skl")
    );
}

#[test]
fn mcp_plain_text_classic_search_resolved_links_twoline_lst_and_nkpi_tags() {
    use arad_forge::core::archive::classic::ClassicPack;
    use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
    use arad_forge::core::catalog::extract_tags_from_nkpi_script;
    use arad_forge::core::text::TextEncoding;

    // 1. Plain-text Classic PVF with `@GBK936@` `.usa.str`, two-line `.lst`, redundant `.jpn.lst`,
    //    `<12::key>` string links, and an internal `name_100300003` placeholder key.
    let mut usa_str = b"marilyn_rose_name>@GBK936@".to_vec();
    usa_str.extend_from_slice(&TextEncoding::CN.encode("后撩踢"));
    usa_str.extend_from_slice(b"\nplaceholder_item>name_100300003\nenglish_item>Marilyn Rose\n");

    let pack = ClassicPack::from_memory_files(
        b"fa08bf71-4395-6a4b-a3e3-2617c9fee116".to_vec(),
        1,
        CLASSIC_XOR_KEY,
        TextEncoding::CN,
        &[
            ("string.lst", b"12\n\t`skill/skill.usa.str`\n"),
            ("skill/skill.usa.str", &usa_str),
            (
                "skill/swordmanskill.lst",
                b"149\n\t`gunner/marilynrose.skl`\n150\t`gunner/placeholder.skl`\n151\t`gunner/english.skl`\n",
            ),
            (
                "skill/swordmanskill.jpn.lst",
                b"149\t`gunner/marilynrose.skl`\n",
            ),
            (
                "skill/gunner/marilynrose.skl",
                b"[name]\n\t<12::marilyn_rose_name>\n[cool time]\n\t4500\n",
            ),
            (
                "skill/gunner/placeholder.skl",
                b"[name]\n\t<12::placeholder_item>\n",
            ),
            (
                "skill/gunner/english.skl",
                b"[name]\n\t<12::english_item>\n",
            ),
        ],
    );

    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };

    // 1a. Plain-text `name` search matches resolved `@GBK936@` string link.
    let (err, name_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        1,
        "pvf_search",
        JsonValue::obj(vec![
            ("keyword", JsonValue::String("后撩踢".into())),
            ("kind", JsonValue::String("name".into())),
        ]),
    ));
    assert!(!err, "plain-text name search failed: {name_txt}");
    assert!(
        name_txt.contains("skill/gunner/marilynrose.skl"),
        "expected plain-text name hit, got: {name_txt}"
    );

    // 1b. Plain-text `string` search with `start_match=true` strips `@GBK936@` prefix and hits `<12::key>`.
    let (err, str_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        2,
        "pvf_search",
        JsonValue::obj(vec![
            ("keyword", JsonValue::String("后撩踢".into())),
            ("kind", JsonValue::String("string".into())),
            ("start_match", JsonValue::Bool(true)),
        ]),
    ));
    assert!(!err, "plain-text string search failed: {str_txt}");
    assert!(
        str_txt.contains("skill/gunner/marilynrose.skl"),
        "expected plain-text string hit, got: {str_txt}"
    );

    // 1c. Plain-text `number` search matches `4500` and does NOT falsely match link group `12`.
    let (err, num_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        3,
        "pvf_search",
        JsonValue::obj(vec![
            ("keyword", JsonValue::String("4500".into())),
            ("kind", JsonValue::String("number".into())),
        ]),
    ));
    assert!(!err && num_txt.contains("skill/gunner/marilynrose.skl"));
    let (err, link_id_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        4,
        "pvf_search",
        JsonValue::obj(vec![
            ("keyword", JsonValue::String("12".into())),
            ("kind", JsonValue::String("number".into())),
        ]),
    ));
    assert!(
        !err && !link_id_txt.contains("skill/gunner/marilynrose.skl"),
        "link group id `<12::...>` must not match integer number search: {link_id_txt}"
    );

    // 1d. `pvf_read_file` returns verbatim content, `resolved_links`, and `lst_code` from two-line `.lst`.
    let (err, read_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        5,
        "pvf_read_file",
        JsonValue::obj(vec![(
            "path",
            JsonValue::String("skill/gunner/marilynrose.skl".into()),
        )]),
    ));
    assert!(!err, "read failed: {read_txt}");
    let read_json = parse_json(&read_txt).expect("read json");
    assert_eq!(
        read_json.get("lst_code").and_then(JsonValue::as_i64),
        Some(149)
    );
    assert!(
        read_json
            .get_str("content")
            .is_some_and(|c| c.contains("<12::marilyn_rose_name>")),
        "content must remain verbatim for safe patching: {read_txt}"
    );
    assert_eq!(
        read_json
            .get("resolved_links")
            .and_then(|m| m.get_str("12::marilyn_rose_name")),
        Some("后撩踢")
    );

    // 1e. `pvf_resolve_reference` skips redundant `.jpn.lst` sibling when canonical `.lst` exists.
    let (err, ref_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        6,
        "pvf_resolve_reference",
        JsonValue::obj(vec![("lst_code", JsonValue::Number(149.0))]),
    ));
    assert!(!err, "resolve failed: {ref_txt}");
    let ref_json = parse_json(&ref_txt).expect("ref json");
    let matches = ref_json
        .get("lst_matches")
        .and_then(JsonValue::as_array)
        .expect("lst_matches");
    assert_eq!(
        matches.len(),
        1,
        "redundant .jpn.lst sibling should be deduplicated: {ref_txt}"
    );

    // 1f. `only_foreign_or_unnoted=true` excludes `name_100300003` placeholder while keeping English `Marilyn Rose`.
    let (err, foreign_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        7,
        "pvf_search",
        JsonValue::obj(vec![
            ("prefix", JsonValue::String("skill/".into())),
            ("only_foreign_or_unnoted", JsonValue::Bool(true)),
        ]),
    ));
    assert!(!err, "foreign browse failed: {foreign_txt}");
    assert!(
        foreign_txt.contains("skill/gunner/english.skl")
            && !foreign_txt.contains("skill/gunner/placeholder.skl")
            && !foreign_txt.contains("skill/gunner/marilynrose.skl"),
        "unexpected foreign filter result: {foreign_txt}"
    );

    // 2. NKPI 5-byte token tag extraction extracts section tags (type 3/4) and skips closing `[/...]`.
    let mut nkpi_bytes = vec![0xB0u8, 0xD0u8];
    let push_tok = |buf: &mut Vec<u8>, ty: u8, val: i32| {
        buf.push(ty);
        buf.extend_from_slice(&val.to_le_bytes());
    };
    push_tok(&mut nkpi_bytes, 3, 1); // [name]
    push_tok(&mut nkpi_bytes, 5, 2); // string value
    push_tok(&mut nkpi_bytes, 4, 3); // [grade]
    push_tok(&mut nkpi_bytes, 0, 50); // int value
    push_tok(&mut nkpi_bytes, 4, 4); // [/grade]
    let tags = extract_tags_from_nkpi_script(&nkpi_bytes, |id| match id {
        1 => "[name]".into(),
        2 => "午夜大衣".into(),
        3 => "[grade]".into(),
        4 => "[/grade]".into(),
        _ => String::new(),
    });
    assert_eq!(tags, vec!["[name]".to_owned(), "[grade]".to_owned()]);
}

#[test]
fn mcp_taiwan_big5_kor_str_bidirectional_search_tags_and_edit_guardrail() {
    use arad_forge::core::archive::classic::ClassicPack;
    use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
    use arad_forge::core::text::TextEncoding;

    // Taiwan DNF stores Big5 Traditional Chinese strings inside `*.kor.str` with Korean `//` comments.
    let mut skill_str = b"// ".to_vec();
    skill_str.extend_from_slice(&TextEncoding::KR.encode("스킬 문자열 테이블"));
    skill_str.push(b'\n');
    for (k, v) in [
        ("name_14910", "後跳"),
        ("name_14911", "鋼筋鐵骨"),
        ("name_14912", "風之氣息"),
        ("name_14913", "瑪麗蓮玫瑰"),
        ("name_14914", "寸拳"),
        ("name_14915", "碎骨"),
        ("name_14916", "蹲伏"),
        ("name_14917", "受身蹲伏"),
        ("name_14918", "擒月炎"),
    ] {
        skill_str.extend_from_slice(k.as_bytes());
        skill_str.push(b'>');
        skill_str.extend_from_slice(&TextEncoding::TW.encode(v));
        skill_str.push(b'\n');
    }
    let mut equ_str = Vec::new();
    for (k, v) in [
        ("name_100300001", "紅色的炙熱項鍊"),
        ("name_100300002", "穿越時空者的項鍊"),
        ("name_100300003", "太陽石吊墜"),
        ("name_100300004", "燃燒的浪漫項鍊"),
        ("name_100300005", "自由的靈魂項鍊"),
        ("name_100300006", "超級巨星項鍊"),
        ("name_100300007", "白色的耀眼項鍊"),
        ("name_100300008", "卡勒特的紅色圍巾"),
        ("name_100300009", "安特貝爾峽谷項鍊"),
    ] {
        equ_str.extend_from_slice(k.as_bytes());
        equ_str.push(b'>');
        equ_str.extend_from_slice(&TextEncoding::TW.encode(v));
        equ_str.push(b'\n');
    }

    let pack = ClassicPack::from_memory_files(
        b"fa08bf71-4395-6a4b-a3e3-2617c9fee116".to_vec(),
        96542,
        CLASSIC_XOR_KEY,
        TextEncoding::TW,
        &[
            (
                "n_string.lst",
                b"3\n`equipment/equipment.kor.str`\n12\n`skill/skill.kor.str`\n",
            ),
            ("equipment/equipment.kor.str", &equ_str),
            ("skill/skill.kor.str", &skill_str),
            (
                "skill/atfighter/backstep.skl",
                b"[name]\n\t<12::name_14910>\n[cool time]\n\t1000\n",
            ),
            (
                "skill/atfighter/physicaldefenseup.skl",
                b"[name]\n\t<12::name_14911>\n",
            ),
            (
                "equipment/character/common/amulet/100300001.equ",
                b"[name]\n\t<3::name_100300001>\n",
            ),
        ],
    );

    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };

    // 1. Big5 `*.kor.str` decodes short Taiwan skill names cleanly (not Korean mojibake).
    let (err, read_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        1,
        "pvf_read_file",
        JsonValue::obj(vec![(
            "path",
            JsonValue::String("skill/atfighter/backstep.skl".into()),
        )]),
    ));
    assert!(!err, "read failed: {read_txt}");
    let read_json = parse_json(&read_txt).expect("read json");
    assert_eq!(read_json.get_str("display_name"), Some("後跳"));

    // 2. Simplified Chinese search ("项链", "后跳", "钢筋铁骨") matches Taiwan Big5 ("項鍊", "後跳", "鋼筋鐵骨").
    for (kw, expected_path) in [
        ("项链", "equipment/character/common/amulet/100300001.equ"),
        ("后跳", "skill/atfighter/backstep.skl"),
        ("钢筋铁骨", "skill/atfighter/physicaldefenseup.skl"),
    ] {
        let (err, s_txt) = parse_tool_payload(&call_tool(
            &mut ctx,
            2,
            "pvf_search",
            JsonValue::obj(vec![
                ("keyword", JsonValue::String(kw.into())),
                ("kind", JsonValue::String("name".into())),
            ]),
        ));
        assert!(!err, "search {kw} failed: {s_txt}");
        assert!(
            s_txt.contains(expected_path),
            "Simplified keyword `{kw}` must match Taiwan Big5 `{expected_path}`, got: {s_txt}"
        );
    }

    // 3. Traditional Chinese queries match Simplified Chinese tag annotations.
    let (err, ref_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        3,
        "pvf_reference",
        JsonValue::obj(vec![("query", JsonValue::String("冷卻時間".into()))]),
    ));
    assert!(
        !err && ref_txt.contains("[cool time]"),
        "Traditional query `冷卻時間` must match `[cool time]` in tag dictionary: {ref_txt}"
    );
    let (err, bm_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        4,
        "pvf_query_bookmarks",
        JsonValue::obj(vec![("keyword", JsonValue::String("冷卻時間".into()))]),
    ));
    assert!(
        !err && bm_txt.contains("[cool time]"),
        "Traditional bookmark search `冷卻時間` must match `[cool time]`: {bm_txt}"
    );

    // 4. `TW` Big5 edit guardrail warns when writing Simplified Chinese (`红色项链`) and stays clean on Big5 (`紅色的炙熱項鍊`).
    let (err, warn_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        5,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("equipment/character/common/amulet/100300001.equ".into()),
            ),
            ("dry_run", JsonValue::Bool(true)),
            ("old_text", JsonValue::String("<3::name_100300001>".into())),
            ("new_text", JsonValue::String("`红色项链`".into())),
        ]),
    ));
    assert!(!err, "dry_run failed: {warn_txt}");
    let warn_json = parse_json(&warn_txt).expect("warn json");
    assert!(
        warn_json
            .get_str("encoding_warning")
            .is_some_and(|w| w.contains("TW/Big5")),
        "expected TW/Big5 encoding_warning for Simplified text, got: {warn_txt}"
    );

    let (err, clean_txt) = parse_tool_payload(&call_tool(
        &mut ctx,
        6,
        "pvf_edit_file",
        JsonValue::obj(vec![
            (
                "path",
                JsonValue::String("equipment/character/common/amulet/100300001.equ".into()),
            ),
            ("dry_run", JsonValue::Bool(true)),
            ("old_text", JsonValue::String("<3::name_100300001>".into())),
            ("new_text", JsonValue::String("`紅色的炙熱項鍊`".into())),
        ]),
    ));
    assert!(!err, "clean dry_run failed: {clean_txt}");
    let clean_json = parse_json(&clean_txt).expect("clean json");
    assert!(
        clean_json.get("encoding_warning").is_none(),
        "valid Big5 Traditional text must not emit encoding_warning: {clean_txt}"
    );
}

#[test]
fn annotation_rollback_guards_manual_edits_and_preserves_ui_prefs() {
    use arad_forge::service::BookmarkOp;

    // Case 1: AI upserts a tag, then user manually adds a bookmark -> rollback must refuse
    // without touching cursor or wiping the manual bookmark.
    let mut session = WorkspaceSession::new_ephemeral();
    assert!(session.annotations.persist_path.is_none());
    let (step_no, _) = session
        .apply_ai_bookmark_ops(
            &[BookmarkOp {
                kind: "tag".into(),
                action: "upsert".into(),
                tag: Some("[ai tag one]".into()),
                comment: Some("AI 标签一".into()),
                scope: Some("*".into()),
                file_type: None,
                path: None,
            }],
            "AI 新增标签",
        )
        .expect("ai bookmark op");
    assert_eq!(step_no, 1);
    assert_eq!(session.history.cursor, 1);

    // User manually adds another bookmark outside history.
    session
        .save_tag_bookmark_scoped("manual tag", "*", None, "手动标签".to_string())
        .expect("manual bookmark");
    let err = session
        .rollback_last_ai_batch()
        .err()
        .expect("rollback must refuse when manual annotation edits exist");
    assert!(err.contains("手动修改"), "unexpected err: {err}");
    assert_eq!(session.history.cursor, 1);
    assert!(
        session
            .annotations
            .tag_bookmarks
            .iter()
            .any(|r| r.tag == "manual tag"),
        "manual bookmark must survive refused rollback"
    );

    // Case 2: AI upserts a tag, then user toggles UI setting (`show_minimap = false`) ->
    // rollback succeeds, removes AI tag, keeps `show_minimap == false`; redo restores AI tag.
    let mut session2 = WorkspaceSession::new_ephemeral();
    assert!(session2.annotations.persist_path.is_none());
    session2
        .apply_ai_bookmark_ops(
            &[BookmarkOp {
                kind: "tag".into(),
                action: "upsert".into(),
                tag: Some("[ai tag two]".into()),
                comment: Some("AI 标签二".into()),
                scope: Some("*".into()),
                file_type: None,
                path: None,
            }],
            "AI 新增标签二",
        )
        .expect("ai bookmark op 2");
    session2.annotations.right.show_minimap = false;

    let (_, reverted, _) = session2
        .rollback_last_ai_batch()
        .expect("rollback should succeed when only UI prefs changed");
    assert_eq!(reverted, 1);
    assert_eq!(session2.history.cursor, 0);
    assert!(session2.annotations.tag_bookmarks.is_empty());
    assert!(
        !session2.annotations.right.show_minimap,
        "UI preference show_minimap must be preserved across annotation rollback"
    );

    // Redo restores the AI tag while still keeping show_minimap == false.
    session2
        .checkout_history(1)
        .expect("redo should restore AI tag");
    assert_eq!(session2.history.cursor, 1);
    assert!(
        session2
            .annotations
            .tag_bookmarks
            .iter()
            .any(|r| r.tag == "ai tag two")
    );
    assert!(!session2.annotations.right.show_minimap);
}

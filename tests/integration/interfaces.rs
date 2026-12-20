// SPDX-License-Identifier: GPL-3.0-only
//! Edit, rollback and publication checks across GUI-hosted MCP, stdio MCP and CLI.

use std::fs;
use std::io::{Seek, Write};
use std::path::Path;
use std::process::Command;

use arad_forge::core::archive::Source;
use arad_forge::core::text::{EncodingChoice, JsonValue, parse_json, to_json_compact};
use arad_forge::service::WorkspaceSession;
use arad_forge::service::mcp::{McpHostContext, handle_jsonrpc, workspace_tool_payload};

use crate::archive::{legacy_text_pack, nkpi_edit_fixture};
use crate::fixtures::build_test_pack;

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arad-forge"));
    cmd.current_dir(dir)
        .env("APPDATA", dir)
        .env("XDG_CONFIG_HOME", dir);
    cmd
}

fn reopen(path: &Path) -> Source {
    let source = Source::open(path, EncodingChoice::Auto).unwrap();
    let report = source.verify();
    assert!(
        report.supported && report.ok_count > 0,
        "{}",
        report.summary
    );
    assert_eq!(report.bad_count, 0, "{}", report.summary);
    source
}

fn cli_json(dir: &Path, args: &[&str], exit: i32) -> JsonValue {
    let output = command(dir).args(args).arg("--json").output().unwrap();
    assert_eq!(output.status.code(), Some(exit), "{args:?}: {output:?}");
    parse_json(std::str::from_utf8(&output.stdout).unwrap())
        .unwrap_or_else(|e| panic!("{args:?}: {e}: {output:?}"))
}

const EDIT: &[&str] = &["edit", "input.pvf", "--plan", "edit.json", "-o", "new.pvf"];

#[test]
fn mcp_only_an_omitted_single_edit_path_uses_the_editor_selection() {
    let mut pack = build_test_pack();
    assert!(pack.upsert_file_by_path("note.txt", b"before"));
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    session.select_file("note.txt").unwrap();
    let mut ctx = McpHostContext {
        session: &mut session,
        editor_dirty_paths: &[],
        cursor: None,
        mcp_port: None,
        effects: Vec::new(),
    };
    for fields in [
        r#""path":null"#,
        r#""path":42"#,
        r#""path":"""#,
        r#""path":"   ""#,
        r#""path":"/note.txt""#,
        r#""path":"note.txt","path":"note.txt""#,
        r#""dry_run":"true""#,
        r#""dry_run":true,"dry_run":false"#,
        r#""dryRun":true"#,
        r#""open_in_editor":0"#,
        r#""raw_links":null"#,
        r#""op":false"#,
        r#""op":"create""#,
        r#""clone_from":false"#,
        r#""edits":false"#,
        r#""replace_all":true"#,
    ] {
        let request = format!(r#"{{"content":"wrong","reason":"test",{fields}}}"#);
        let args = parse_json(&request).unwrap();
        assert!(
            workspace_tool_payload("pvf_edit_file", &args, &mut ctx).is_err(),
            "{request}"
        );
    }
    for request in [
        r#"{"batch":[{"content":"wrong"}],"reason":"test"}"#,
        r#"{"op":"delete","reason":"test"}"#,
        r#"{"path":"note.txt","op":"delete","content":"","reason":"test"}"#,
        r#"{"path":"note.txt","op":"delete","clone_from":"etc/empty.etc","reason":"test"}"#,
        r#"{"path":"StringTable.BIN","op":"delete","reason":"test"}"#,
        r#"{"path":"note.txt","reason":"test","batch":[{"path":"note.txt","content":"wrong"}]}"#,
        r#"{"op":"delete","reason":"test","batch":[{"path":"note.txt","content":"wrong"}]}"#,
        r#"{"reason":"test","batch":[{"path":"note.txt","content":"wrong","dry_run":true}]}"#,
        r#"{"reason":"test","batch":[{"path":"note.txt","content":"wrong"},{"path":"etc/empty.etc","op":"delete","old_text":"a","new_text":"b"}]}"#,
        r#"{"edits":[{"old_text":"before","new_text":"wrong","replace_all":0}],"reason":"test"}"#,
        r#"{"edits":[{"old_text":"before","new_text":"wrong","typo":true}],"reason":"test"}"#,
        r#"{"edits":[{"old_text":"before","new_text":"a","new_text":"wrong"}],"reason":"test"}"#,
    ] {
        let args = parse_json(request).unwrap();
        assert!(
            workspace_tool_payload("pvf_edit_file", &args, &mut ctx).is_err(),
            "{request}"
        );
    }
    let preview = parse_json(r#"{"dry_run":true,"content":"preview"}"#).unwrap();
    assert!(
        workspace_tool_payload("pvf_edit_file", &preview, &mut ctx)
            .unwrap()
            .get_bool("passed", false)
    );
    assert_eq!(ctx.session.selected_raw, b"before");
    assert!(ctx.session.history.steps.is_empty());
    assert!(ctx.effects.is_empty());

    let edit = parse_json(r#"{"old_text":"before","new_text":"after","reason":"test"}"#).unwrap();
    workspace_tool_payload("pvf_edit_file", &edit, &mut ctx).unwrap();
    assert_eq!(ctx.session.selected_raw, b"after");
    ctx.effects.clear();
    for request in [
        "null",
        "[]",
        r#"{"mode":false}"#,
        r#"{"mod":"last_step"}"#,
        r#"{"mode":"last_step","mode":"last_ai_batch"}"#,
        r#"{"mode":"to_step","target_step":0.5}"#,
        r#"{"mode":"to_step","target_step":1,"target_step":0}"#,
        r#"{"target_step":0}"#,
        r#"{"op":"rollback","id":1}"#,
    ] {
        let args = parse_json(request).unwrap();
        assert!(
            workspace_tool_payload("pvf_rollback_history", &args, &mut ctx).is_err(),
            "{request}"
        );
    }
    let ambiguous = parse_json(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"pvf_rollback_history","arguments":{"mode":"to_step"},"arguments":{}}}"#).unwrap();
    assert!(
        handle_jsonrpc(&ambiguous, Some(&mut ctx))
            .unwrap()
            .get("error")
            .is_some()
    );
    assert_eq!(ctx.session.history.cursor, 1);
    assert_eq!(ctx.session.selected_raw, b"after");
    assert!(ctx.effects.is_empty());
    workspace_tool_payload("pvf_rollback_history", &JsonValue::obj(vec![]), &mut ctx).unwrap();
    assert_eq!(ctx.session.selected_raw, b"before");
}

fn check_publication(report: &JsonValue) {
    assert!(report.get_bool("ok", false), "{report:?}");
    assert_eq!(report.get_str("persistence"), Some("verified"));
    assert_eq!(report.get_str("output"), Some("new.pvf"));
    assert!(report.get_str("verification").unwrap().contains("bad=0"));
}

fn apply_plan(dir: &Path, plan: &str) -> Source {
    let input = dir.join("input.pvf");
    let original = fs::read(&input).unwrap();
    fs::write(dir.join("edit.json"), plan).unwrap();
    check_publication(&cli_json(dir, EDIT, 0));
    assert_eq!(fs::read(input).unwrap(), original);
    reopen(&dir.join("new.pvf"))
}

fn reject_plan(dir: &Path, plan: &str, invalid_path: &str) {
    let input = dir.join("input.pvf");
    let original = fs::read(&input).unwrap();
    fs::write(dir.join("edit.json"), plan).unwrap();
    let report = cli_json(dir, EDIT, 1);
    assert!(!report.get_bool("passed", true), "{report:?}");
    let files = report.get("files").unwrap().as_array().unwrap();
    let (failed, prior) = files.split_last().unwrap();
    assert!(prior.iter().all(|file| file.get_bool("passed", false)));
    assert_eq!(failed.get_str("path"), Some(invalid_path));
    assert!(!failed.get_bool("passed", true));
    assert!(
        !failed
            .get("diagnostics")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(!dir.join("new.pvf").exists());
    assert_eq!(fs::read(input).unwrap(), original);
}

#[test]
fn cli_legacy_plan_patches_existing_text_and_preserves_line_endings() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let archive = legacy_text_pack(&[
        (
            "skill/strike.skl",
            b"[name]\r\n<12::strike>\r\n[consume MP]\r\n\t15\r\n",
        ),
        ("skill/skill.chn.str", b"strike>Strike\r\n"),
        ("etc/keep.txt", b"unchanged"),
    ]);
    fs::write(dir.join("input.pvf"), archive).unwrap();
    let read = cli_json(dir, &["read", "input.pvf", "skill/strike.skl"], 0);
    assert!(read.get_bool("is_text_editable", false), "{read:?}");
    let saved = apply_plan(
        dir,
        r#"{"batch":[
        {"path":"skill/strike.skl","old_text":"\t15","new_text":"\t125"},
        {"path":"skill/skill.chn.str","old_text":"Strike","new_text":"Double Strike"}
    ]}"#,
    );
    assert!(matches!(saved, Source::Legacy(_)));
    assert_eq!(
        saved.read_file("skill/strike.skl"),
        b"[name]\r\n<12::strike>\r\n[consume MP]\r\n\t125\r\n"
    );
    assert_eq!(
        saved.read_file("skill/skill.chn.str"),
        b"strike>Double Strike\r\n"
    );
    assert_eq!(saved.read_file("etc/keep.txt"), b"unchanged");
}

#[test]
fn cli_channel_plan_validates_the_server_block_before_publication() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    // Same synthetic channel as archive::legacy_channel_config_validates_and_roundtrips.
    let mut header = [0u8; 32];
    header[..14].copy_from_slice(b"20060101000000");
    let mut bytes = Vec::new();
    for word in header.as_chunks::<4>().0 {
        bytes.extend((u32::from_le_bytes(*word).rotate_right(19) ^ 0x02A8_86AE).to_le_bytes());
    }
    bytes.extend([0; 16]);
    bytes.extend(32u32.to_le_bytes());
    bytes.extend([
        0x9c, 0x18, 0xf4, 0x5a, 0xf8, 0xfe, 0x13, 0x45, 0x16, 0xc1, 0x35, 0xcc, 0x95, 0xe1, 0x56,
        0xef, 0x24, 0x8f, 0xd5, 0x97, 0xb1, 0x8a, 0xc3, 0xa1, 0xc1, 0xfe, 0x49, 0x3f, 0x28, 0xaf,
        0x81, 0xff,
    ]);
    fs::write(dir.join("input.pvf"), bytes).unwrap();
    reject_plan(
        dir,
        r#"{"batch":[{"path":"channel.txt","content":"[dungeon]\n[server]\n"}]}"#,
        "channel.txt",
    );
    let saved = apply_plan(
        dir,
        r#"{"batch":[
        {"path":"channel.txt","old_text":"[/server]","new_text":"1\n[/server]"}
    ]}"#,
    );
    assert_eq!(
        saved.read_file("channel.txt"),
        b"[dungeon]\n[server]\n1\n[/server]\n"
    );
}

const ORIGINAL_TOKENS: &str = "#NKPI_Tokens none\n1\t7";
const NKPI_PLAN: &str = r##"{"reason":"调整脚本和说明","batch":[
    {"path":"script.skl","content":"#NKPI_Tokens none\n1\t42\n1\t99\n"},
    {"path":"note.txt","content":"水"}
]}"##;
const BAD_NKPI_PLAN: &str = r##"{"reason":"校验无效引用","batch":[
    {"path":"note.txt","content":"partial"},
    {"path":"script.skl","content":"#NKPI_Tokens none\n3\t2147483647\n"}
]}"##;

fn check_original_tokens(read: &JsonValue) {
    assert!(read.get_bool("is_script_editable", false), "{read:?}");
    assert_eq!(read.get_str("edit_mode"), Some("nkpi_tokens"));
    assert_eq!(read.get_str("content"), Some(ORIGINAL_TOKENS));
}

fn check_nkpi_copy(saved: &Source) {
    assert!(matches!(saved, Source::Nkpi(_)));
    assert_eq!(
        saved.read_file("script.skl"),
        [1, 42, 0, 0, 0, 1, 99, 0, 0, 0]
    );
    // The edited UTF-16LE entry keeps both the BOM and the terminating NUL.
    assert_eq!(saved.read_file("note.txt"), [0xff, 0xfe, 0x34, 0x6c, 0, 0]);
    assert_eq!(saved.read_file("neighbor.bin"), b"keep");
    assert_eq!(saved.read_file("other.bin"), b"another");
}

#[test]
fn cli_nkpi_tokens_and_utf16_plan_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("input.pvf"), nkpi_edit_fixture(false, true)).unwrap();
    let read = cli_json(dir, &["read", "input.pvf", "script.skl", "--tokens"], 0);
    check_original_tokens(&read);
    check_nkpi_copy(&apply_plan(dir, NKPI_PLAN));
}

#[test]
fn cli_bad_nkpi_reference_does_not_publish_the_first_edit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("input.pvf"), nkpi_edit_fixture(true, false)).unwrap();
    reject_plan(dir, BAD_NKPI_PLAN, "script.skl");
}

const READ_TOKENS: (&str, &str) = (
    "pvf_read_file",
    r#"{"path":"script.skl","decompile_mode":"nkpi_tokens"}"#,
);
const READ_NOTE: (&str, &str) = ("pvf_read_file", r#"{"path":"note.txt"}"#);
const SAVE_AS: (&str, &str) = ("pvf_save_as", r#"{"filename":"new.pvf"}"#);
const EXPORT_PLAN: (&str, &str) = ("pvf_export_plan", "{}");

/// Replay one JSONL conversation per process. A seekable stdin avoids blocking on
/// a full stdout pipe while sending the remaining calls after tools/list.
fn mcp<const N: usize>(
    dir: &Path,
    output_dir: Option<&Path>,
    calls: [(&str, &str); N],
) -> [Result<JsonValue, String>; N] {
    let mut input = tempfile::tempfile().unwrap();
    input.write_all(br#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"integration","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":1,"method":"tools/list"}
"#).unwrap();
    for (i, (name, args)) in calls.iter().enumerate() {
        let args = to_json_compact(&parse_json(args).unwrap());
        writeln!(input, r#"{{"jsonrpc":"2.0","id":{},"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#, i + 2).unwrap();
    }
    input.rewind().unwrap();
    let mut cmd = command(dir);
    cmd.args(["mcp", "--pvf", "input.pvf"]);
    if let Some(out) = output_dir {
        cmd.arg("--output-dir").arg(out);
    }
    let output = cmd.stdin(input).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    let mut replies = stdout.lines().enumerate().map(|(id, line)| {
        let reply = parse_json(line).unwrap();
        assert_eq!(reply.get_str("jsonrpc"), Some("2.0"));
        assert_eq!(
            reply.get("id").and_then(JsonValue::as_usize),
            Some(id),
            "{line}"
        );
        reply
    });
    assert!(replies.next().unwrap().get("result").is_some());
    let list = replies.next().unwrap();
    let tools = list
        .get("result")
        .unwrap()
        .get("tools")
        .unwrap()
        .as_array()
        .unwrap();
    let listed = |name| tools.iter().any(|tool| tool.get_str("name") == Some(name));
    assert!(listed("pvf_edit_file"));
    if calls.contains(&EXPORT_PLAN) {
        assert!(listed("pvf_export_plan"));
    }
    assert_eq!(listed("pvf_save_as"), output_dir.is_some());

    let results = std::array::from_fn(|i| {
        let reply = replies
            .next()
            .unwrap_or_else(|| panic!("no reply for {:?}", calls[i]));
        // An unadvertised save tool may be rejected at JSON-RPC dispatch.
        if let Some(error) = reply.get("error") {
            assert!(output_dir.is_none() && calls[i] == SAVE_AS, "{reply:?}");
            return Err(error.get_str("message").unwrap().to_owned());
        }
        let result = reply.get("result").unwrap();
        let content = result.get("content").unwrap().as_array().unwrap();
        let text = content[0].get_str("text").unwrap();
        if result.get_bool("isError", false) {
            Err(text.to_owned())
        } else {
            Ok(parse_json(text).unwrap())
        }
    });
    assert!(replies.next().is_none(), "unexpected extra MCP response");
    results
}

#[test]
fn mcp_nkpi_rejects_structured_edits_and_keeps_failed_batches_atomic() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("input.pvf"), nkpi_edit_fixture(false, true)).unwrap();
    let [preview, unknown_mode, wrong_format, failed, note, tokens] = mcp(
        dir,
        None,
        [
            (
                "pvf_read_file",
                r#"{"path":"script.skl","decompile_mode":"structured"}"#,
            ),
            (
                "pvf_read_file",
                r#"{"path":"script.skl","decompile_mode":"nkpi_typo"}"#,
            ),
            (
                "pvf_edit_file",
                r##"{"path":"script.skl","content":"#PVF_File\n\t42\n","reason":"尝试写入预览文本"}"##,
            ),
            ("pvf_edit_file", BAD_NKPI_PLAN),
            READ_NOTE,
            READ_TOKENS,
        ],
    );
    let preview = preview.unwrap();
    assert!(!preview.get_bool("is_script_editable", true));
    assert!(preview.get_str("content").unwrap().starts_with("#PVF_File"));
    unknown_mode.unwrap_err();
    wrong_format.unwrap_err();
    failed.unwrap_err();
    assert_eq!(note.unwrap().get_str("content"), Some("a"));
    check_original_tokens(&tokens.unwrap());
}

#[test]
fn mcp_last_transaction_reverts_both_nkpi_entries_but_not_the_previous_edit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let original = nkpi_edit_fixture(true, false);
    fs::write(dir.join("input.pvf"), &original).unwrap();
    let [first, batch, script, note, rollback, restored, retained] = mcp(
        dir,
        None,
        [
            (
                "pvf_edit_file",
                r#"{"path":"note.txt","content":"prior","reason":"先改说明"}"#,
            ),
            ("pvf_edit_file", NKPI_PLAN),
            READ_TOKENS,
            READ_NOTE,
            ("pvf_rollback_history", r#"{"mode":"last_transaction"}"#),
            READ_TOKENS,
            READ_NOTE,
        ],
    );
    assert!(first.unwrap().get_bool("ok", false));
    assert_eq!(
        batch.unwrap().get("count").and_then(JsonValue::as_usize),
        Some(2)
    );
    assert_eq!(
        script.unwrap().get_str("content"),
        Some("#NKPI_Tokens none\n1\t42\n1\t99")
    );
    assert_eq!(note.unwrap().get_str("content"), Some("水"));
    assert_eq!(
        rollback
            .unwrap()
            .get("cursor")
            .and_then(JsonValue::as_usize),
        Some(1)
    );
    assert_eq!(restored.unwrap().get_str("content"), Some(ORIGINAL_TOKENS));
    assert_eq!(retained.unwrap().get_str("content"), Some("prior"));
    assert_eq!(fs::read(dir.join("input.pvf")).unwrap(), original);
}

#[test]
fn mcp_legacy_edits_are_in_memory_without_an_output_directory() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let original = legacy_text_pack(&[("note.txt", b"original")]);
    fs::write(dir.join("input.pvf"), &original).unwrap();
    let [wrong_mode, edit, read, denied] = mcp(
        dir,
        None,
        [
            (
                "pvf_read_file",
                r#"{"path":"note.txt","decompile_mode":"nkpi_tokens"}"#,
            ),
            (
                "pvf_edit_file",
                r#"{"path":"note.txt","content":"edited","reason":"更新说明"}"#,
            ),
            READ_NOTE,
            SAVE_AS,
        ],
    );
    wrong_mode.unwrap_err();
    assert_eq!(edit.unwrap().get_str("persistence"), Some("in_memory"));
    assert_eq!(read.unwrap().get_str("content"), Some("edited"));
    denied.unwrap_err();
    assert!(!dir.join("new.pvf").exists());
    assert_eq!(fs::read(dir.join("input.pvf")).unwrap(), original);

    let no_pvf = command(dir)
        .args(["mcp", "--output-dir"])
        .arg(dir)
        .output()
        .unwrap();
    assert_eq!(no_pvf.status.code(), Some(1), "{no_pvf:?}");
}

#[test]
fn mcp_save_as_publishes_only_a_new_file_inside_the_output_directory() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let out = dir.join("out");
    fs::create_dir(&out).unwrap();
    let original = nkpi_edit_fixture(true, false);
    fs::write(dir.join("input.pvf"), &original).unwrap();
    let [edit, traversal, saved, changed, overwrite] = mcp(
        dir,
        Some(&out),
        [
            ("pvf_edit_file", NKPI_PLAN),
            ("pvf_save_as", r#"{"filename":"../outside.pvf"}"#),
            SAVE_AS,
            (
                "pvf_edit_file",
                r#"{"path":"note.txt","content":"later","reason":"再次修改"}"#,
            ),
            SAVE_AS,
        ],
    );
    assert!(edit.unwrap().get_bool("ok", false));
    traversal.unwrap_err();
    assert!(!dir.join("outside.pvf").exists());
    check_publication(&saved.unwrap());
    assert!(changed.unwrap().get_bool("ok", false));
    overwrite.unwrap_err();
    check_nkpi_copy(&reopen(&out.join("new.pvf")));
    assert_eq!(fs::read(dir.join("input.pvf")).unwrap(), original);
}

fn exported_plan(reply: &JsonValue, transaction_count: usize) -> &JsonValue {
    assert!(reply.get_bool("ok", false), "{reply:?}");
    assert_eq!(reply.get_str("persistence"), Some("exported"));
    let plan = reply.get("plan").unwrap();
    let transactions = plan.get("transactions").unwrap().as_array().unwrap();
    assert_eq!(transactions.len(), transaction_count, "{plan:?}");
    plan
}

#[test]
fn cli_and_mcp_reject_the_same_ambiguous_batch_items() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let original = legacy_text_pack(&[("note.txt", b"before")]);
    fs::write(dir.join("input.pvf"), &original).unwrap();
    let invalid = [
        r#"{"path":"note.txt","op":"delete","content":""}"#,
        r#"{"path":"note.txt","op":"edit","clone_from":"other.txt","content":"wrong"}"#,
        r#"{"path":"note.txt","content":"wrong","content":"also wrong"}"#,
        r#"{"path":"note.txt","content":"wrong","dry_run":true}"#,
        r#"{"path":"note.txt","content":"wrong","edits":[]}"#,
        r#"{"path":"note.txt","edits":[{"old_text":"before","new_text":"wrong","extra":1}]}"#,
        r#"{"path":"note.txt","old_text":"before","new_text":"wrong","replace_all":null}"#,
        r#"{"path":"note.txt","old_text":"before","new_text":"wrong","edits":[{"old_text":"before","new_text":"wrong"}]}"#,
        r#"{"path":"stringtable.BIN","op":"delete"}"#,
        r#"{"path":"target.txt","clone_from":"STRINGTABLE.bin"}"#,
    ].map(|item| format!(r#"{{"reason":"test","batch":[{item}]}}"#));
    let calls = invalid
        .each_ref()
        .map(|plan| ("pvf_edit_file", plan.as_str()));
    for (plan, result) in invalid.iter().zip(mcp(dir, None, calls)) {
        fs::write(dir.join("edit.json"), plan).unwrap();
        let cli = cli_json(dir, EDIT, 1);
        assert_eq!(cli.get_str("error_code"), Some("invalid_plan"), "{plan}");
        let message = result.unwrap_err();
        assert_eq!(cli.get_str("error"), Some(message.as_str()), "{plan}");
        assert!(!dir.join("new.pvf").exists());
    }
    assert_eq!(fs::read(dir.join("input.pvf")).unwrap(), original);
}

#[test]
fn mcp_invalid_bookmark_fields_cannot_fall_back_to_an_upsert() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("input.pvf"),
        legacy_text_pack(&[("note.txt", b"before")]),
    )
    .unwrap();
    let requests = [
        r#"{"operations":false,"tag":"[test]","comment":"wrong"}"#,
        r#"{"operations":[{"tag":"[test]","comment":"wrong"}],"tag":"[other]"}"#,
        r#"{"operations":[{"tag":"[test]","comment":"wrong","scope":null}]}"#,
        r#"{"kind":"pin","action":"unpiin","path":"note.txt"}"#,
        r#"{"kind":"pin","action":false,"path":"note.txt"}"#,
        r#"{"kind":"pin","path":"note.txt","path":"other.txt"}"#,
        r#"{"tag":"[test]","comment":"wrong","dry_run":true}"#,
    ];
    for reply in mcp(
        dir,
        None,
        requests.map(|args| ("pvf_upsert_bookmark", args)),
    ) {
        reply.unwrap_err();
    }
}

#[test]
fn cli_replay_requires_explicit_boolean_raw_links_and_strict_transaction_keys() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let original = legacy_text_pack(&[("note.txt", b"before")]);
    fs::write(dir.join("input.pvf"), &original).unwrap();
    let [edit, export] = mcp(
        dir,
        None,
        [
            (
                "pvf_edit_file",
                r#"{"path":"note.txt","reason":"test","raw_links":false,"content":"after"}"#,
            ),
            EXPORT_PLAN,
        ],
    );
    edit.unwrap();
    let plan = to_json_compact(exported_plan(&export.unwrap(), 1));
    // Text has no links, so the same payload would pass the byte checks even if
    // a missing/ill-typed flag were silently interpreted as true.
    let field = r#""raw_links":false,"#;
    assert!(plan.contains(field));
    for replacement in [
        "",
        r#""raw_links":null,"#,
        r#""raw_links":"false","#,
        r#""raw_links":true,"raw_links":false,"#,
        r#""raw_links":false,"dry_run":false,"#,
        r#""raw_links":false,"reason":"duplicate","#,
    ] {
        fs::write(dir.join("edit.json"), plan.replace(field, replacement)).unwrap();
        let report = cli_json(dir, EDIT, 1);
        assert_eq!(
            report.get_str("error_code"),
            Some("replay_failed"),
            "{report:?}"
        );
        assert!(!dir.join("new.pvf").exists());
    }
    let saved = apply_plan(dir, &plan);
    assert_eq!(saved.read_file("note.txt"), b"after");
    assert_eq!(fs::read(dir.join("input.pvf")).unwrap(), original);
}

#[test]
fn mcp_exported_legacy_branch_replays_in_cli_only_against_the_original_input() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let input = dir.join("input.pvf");
    let original = legacy_text_pack(&[("note.txt", b"cost=10\r\ndelay=1\r\nzone=A\r\n")]);
    fs::write(&input, &original).unwrap();

    // The branch depends on the first transaction. Replaying the abandoned
    // transaction as well would silently change delay, even if cost is correct.
    let [first, discarded, rollback, branch, current, export] = mcp(
        dir,
        None,
        [
            (
                "pvf_edit_file",
                r#"{"path":"note.txt","reason":"调整消耗","edits":[{"old_text":"cost=10","new_text":"cost=20"}]}"#,
            ),
            (
                "pvf_edit_file",
                r#"{"path":"note.txt","reason":"临时调整延迟","edits":[{"old_text":"delay=1","new_text":"delay=9"}]}"#,
            ),
            ("pvf_rollback_history", r#"{"mode":"last_transaction"}"#),
            (
                "pvf_edit_file",
                r#"{"path":"note.txt","reason":"修正消耗","edits":[{"old_text":"cost=20","new_text":"cost=25"}]}"#,
            ),
            READ_NOTE,
            EXPORT_PLAN,
        ],
    );
    assert!(first.unwrap().get_bool("ok", false));
    assert!(discarded.unwrap().get_bool("ok", false));
    assert_eq!(
        rollback
            .unwrap()
            .get("cursor")
            .and_then(JsonValue::as_usize),
        Some(1)
    );
    assert!(branch.unwrap().get_bool("ok", false));
    assert_eq!(
        current.unwrap().get_str("content"),
        Some("cost=25\ndelay=1\nzone=A")
    );
    assert_eq!(fs::read(&input).unwrap(), original);

    // Only the plan object crosses the process boundary, not its MCP envelope.
    let export = export.unwrap();
    let plan = exported_plan(&export, 2);
    fs::write(dir.join("edit.json"), to_json_compact(plan)).unwrap();
    let preview = cli_json(dir, &["edit", "input.pvf", "--plan", "edit.json"], 0);
    assert!(preview.get_bool("dry_run", false), "{preview:?}");
    assert!(preview.get_bool("passed", false), "{preview:?}");
    assert!(!dir.join("new.pvf").exists());
    assert_eq!(fs::read(&input).unwrap(), original);

    check_publication(&cli_json(dir, EDIT, 0));
    let saved = reopen(&dir.join("new.pvf"));
    assert!(matches!(saved, Source::Legacy(_)));
    assert_eq!(
        saved.read_file("note.txt"),
        b"cost=25\r\ndelay=1\r\nzone=A\r\n"
    );
    assert_eq!(fs::read(&input).unwrap(), original);

    // Same name, length and patch anchors, but a different valid source. Use a
    // fresh output path so the no-overwrite rule cannot explain the rejection.
    let changed = legacy_text_pack(&[("note.txt", b"cost=10\r\ndelay=1\r\nzone=B\r\n")]);
    assert_eq!(changed.len(), original.len());
    fs::write(&input, &changed).unwrap();
    assert!(matches!(reopen(&input), Source::Legacy(_)));
    let rejected = command(dir)
        .args([
            "edit",
            "input.pvf",
            "--plan",
            "edit.json",
            "-o",
            "stale.pvf",
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(1), "{rejected:?}");
    assert!(!dir.join("stale.pvf").exists());
    assert_eq!(fs::read(input).unwrap(), changed);
}

#[test]
fn mcp_export_plan_rejects_empty_history_and_checkout_inside_a_batch() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let original = legacy_text_pack(&[("note.txt", b"old"), ("other.txt", b"untouched")]);
    fs::write(dir.join("input.pvf"), &original).unwrap();
    let [empty, edit, complete, halfway, partial, reset, undone] = mcp(
        dir,
        None,
        [
            EXPORT_PLAN,
            (
                "pvf_edit_file",
                r#"{"reason":"同步更新说明","batch":[
                {"path":"note.txt","content":"new"},
                {"path":"other.txt","content":"updated"}
            ]}"#,
            ),
            EXPORT_PLAN,
            (
                "pvf_rollback_history",
                r#"{"mode":"to_step","target_step":1}"#,
            ),
            EXPORT_PLAN,
            (
                "pvf_rollback_history",
                r#"{"mode":"to_step","target_step":0}"#,
            ),
            EXPORT_PLAN,
        ],
    );
    empty.unwrap_err();
    assert_eq!(
        edit.unwrap().get("count").and_then(JsonValue::as_usize),
        Some(2)
    );
    exported_plan(&complete.unwrap(), 1);
    assert_eq!(
        halfway.unwrap().get("cursor").and_then(JsonValue::as_usize),
        Some(1)
    );
    partial.unwrap_err();
    assert_eq!(
        reset.unwrap().get("cursor").and_then(JsonValue::as_usize),
        Some(0)
    );
    undone.unwrap_err();
    assert_eq!(fs::read(dir.join("input.pvf")).unwrap(), original);
}

#[test]
fn mcp_edit_with_converted_links_preserves_classic_script_tail() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let path = "skill/swordman/ghostslash.skl";
    let mut pack = build_test_pack();
    let mut script = pack.file_data_by_path(path).unwrap().into_owned();
    script.extend_from_slice(&[0x5b, 0x76]);
    assert!(pack.write_file_by_path(path, &script));
    pack.save(
        &dir.join("input.pvf"),
        &std::sync::atomic::AtomicU32::new(0),
    )
    .unwrap();
    let [denied, edit, saved] = mcp(
        dir,
        Some(dir),
        [
            (
                "pvf_edit_file",
                r#"{"reason":"保留原始尾部","path":"skill/swordman/ghostslash.skl","raw_links":false,"old_text":"{tail=5B76}","new_text":"{tail=5B77}"}"#,
            ),
            (
                "pvf_edit_file",
                r#"{"reason":"修改技能名","path":"skill/swordman/ghostslash.skl","raw_links":false,"old_text":"skill_name_ghostslash","new_text":"kept"}"#,
            ),
            SAVE_AS,
        ],
    );
    denied.unwrap_err();
    edit.unwrap();
    saved.unwrap();
    let Source::Classic(reopened) = reopen(&dir.join("new.pvf")) else {
        unreachable!()
    };
    let saved_script = reopened.file_data_by_path(path).unwrap();
    assert_ne!(saved_script.as_ref(), script);
    assert!(saved_script.ends_with(&[0x5b, 0x76]));
    assert!(reopened.strtable.get_index("kept").is_some());
}

#[test]
fn mcp_classic_split_save_is_blocked_and_a_clean_branch_replays_byte_for_byte() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    build_test_pack()
        .save(
            &dir.join("input.pvf"),
            &std::sync::atomic::AtomicU32::new(0),
        )
        .unwrap();
    let [first, split, denied, reset, branch, saved, export] = mcp(
        dir,
        Some(dir),
        [
            (
                "pvf_edit_file",
                r#"{"reason":"discard","batch":[
            {"path":"skill/swordman/ghostslash.skl","old_text":"skill_name_ghostslash","new_text":"discarded"},
            {"path":"etc/empty.etc","op":"delete"}] }"#,
            ),
            ("pvf_rollback_history", r#"{"mode":"last_step"}"#),
            SAVE_AS,
            ("pvf_rollback_history", r#"{"mode":"last_transaction"}"#),
            (
                "pvf_edit_file",
                r#"{"reason":"keep","path":"skill/swordman/ghostslash.skl","old_text":"skill_name_ghostslash","new_text":"kept"}"#,
            ),
            ("pvf_save_as", r#"{"filename":"direct.pvf"}"#),
            EXPORT_PLAN,
        ],
    );
    first.unwrap();
    split.unwrap();
    denied.unwrap_err();
    assert!(!dir.join("new.pvf").exists());
    reset.unwrap();
    branch.unwrap();
    saved.unwrap();
    let plan = to_json_compact(exported_plan(&export.unwrap(), 1));
    assert!(!plan.contains("discarded"));
    // Different new text can occupy the same new string ID. The script bytes
    // alone cannot distinguish these plans; replay must also check the table.
    let changed = plan.replace(r#""new_text":"kept""#, r#""new_text":"lost""#);
    assert_ne!(changed, plan);
    fs::write(dir.join("edit.json"), changed).unwrap();
    let report = cli_json(dir, EDIT, 1);
    assert_eq!(report.get_str("error_code"), Some("replay_failed"));
    assert!(!dir.join("new.pvf").exists());
    let replayed = apply_plan(dir, &plan);
    let Source::Classic(pack) = replayed else {
        unreachable!()
    };
    assert!(pack.strtable.get_index("discarded").is_none());
    assert!(pack.strtable.get_index("kept").is_some());
    assert_eq!(
        fs::read(dir.join("new.pvf")).unwrap(),
        fs::read(dir.join("direct.pvf")).unwrap()
    );
}

#[test]
fn cli_and_mcp_reject_lossy_classic_creation_and_cloning_before_any_write() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let input = dir.join("input.pvf");
    build_test_pack()
        .save(&input, &std::sync::atomic::AtomicU32::new(0))
        .unwrap();
    let original = fs::read(&input).unwrap();
    let create = r#"{"reason":"bad name","batch":[{"path":"etc/empty.etc","op":"delete"},{"op":"create","path":"etc/😀.txt","content":"hello"}]}"#;
    let clone = r#"{"reason":"bad clone","batch":[{"path":"etc/🚀.skl","clone_from":"skill/swordman/ghostslash.skl"}]}"#;
    let [created, cloned, preview, no_plan] = mcp(
        dir,
        None,
        [
            ("pvf_edit_file", create),
            ("pvf_edit_file", clone),
            (
                "pvf_edit_file",
                r#"{"dry_run":true,"op":"create","path":"etc/😀.txt","content":"hi"}"#,
            ),
            EXPORT_PLAN,
        ],
    );
    for (plan, result) in [(create, created), (clone, cloned)] {
        let message = result.unwrap_err();
        assert!(message.contains("CP949"), "{message}");
        fs::write(dir.join("edit.json"), plan).unwrap();
        let report = cli_json(dir, EDIT, 1);
        assert_eq!(report.get_str("error"), Some(message.as_str()));
        assert!(!dir.join("new.pvf").exists());
    }
    assert!(preview.unwrap_err().contains("CP949"));
    no_plan.unwrap_err();
    assert_eq!(fs::read(input).unwrap(), original);
    let saved = apply_plan(
        dir,
        r#"{"reason":"valid","batch":[{"op":"create","path":"Etc/한글.txt","content":"hello"}]}"#,
    );
    assert_eq!(saved.read_file("etc/한글.txt"), b"hello");
}

#[test]
fn mcp_undone_deletion_preserves_raw_directory_and_matches_plan_replay() {
    use arad_forge::core::archive::crypto::{create_buff_key, filename_hash};
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut pack = build_test_pack();
    let row = pack.get_file_mut("etc/empty.etc").unwrap();
    row.name_bytes = b"Etc\\EmPty.ETC\0".to_vec();
    row.name_hash = filename_hash(&row.name_bytes);
    row.write_file_data(b"sample");
    let block = row.override_data.as_mut().unwrap();
    block[6..].copy_from_slice(&[0x12, 0x34]);
    row.checksum = create_buff_key(block, block.len(), row.name_hash);
    let expected = (row.name_bytes.clone(), row.name_hash, row.checksum);
    pack.save(
        &dir.join("input.pvf"),
        &std::sync::atomic::AtomicU32::new(0),
    )
    .unwrap();
    let [deleted, undone, branch, saved, export] = mcp(
        dir,
        Some(dir),
        [
            (
                "pvf_edit_file",
                r#"{"reason":"remove","path":"etc/empty.etc","op":"delete"}"#,
            ),
            ("pvf_rollback_history", r#"{"mode":"last_transaction"}"#),
            (
                "pvf_edit_file",
                r#"{"reason":"keep","path":"skill/swordman/ghostslash.skl","old_text":"skill_name_ghostslash","new_text":"kept"}"#,
            ),
            ("pvf_save_as", r#"{"filename":"direct.pvf"}"#),
            EXPORT_PLAN,
        ],
    );
    deleted.unwrap();
    undone.unwrap();
    branch.unwrap();
    saved.unwrap();
    let plan = to_json_compact(exported_plan(&export.unwrap(), 1));
    let replay = apply_plan(dir, &plan);
    for source in [reopen(&dir.join("direct.pvf")), replay] {
        let Source::Classic(pack) = source else {
            unreachable!()
        };
        let row = pack.get_file("etc/empty.etc").unwrap();
        assert_eq!(
            (row.name_bytes.clone(), row.name_hash, row.checksum),
            expected
        );
        assert_eq!(
            pack.file_data_by_path("etc/empty.etc").unwrap().as_ref(),
            b"sample"
        );
    }
    assert_eq!(
        fs::read(dir.join("direct.pvf")).unwrap(),
        fs::read(dir.join("new.pvf")).unwrap()
    );
}

#[test]
fn classic_batch_deletions_restore_exact_rows_and_indices_at_partial_cursors() {
    use arad_forge::service::session::{BatchFileEdit, FileOpKind};
    let mut pack = build_test_pack();
    for i in 0..128 {
        assert!(pack.upsert_file_by_path(&format!("etc/{i}.txt"), b"value"));
    }
    // In-memory edits can have an override rather than an original mmap range.
    let row = pack.get_file_mut("etc/17.txt").unwrap();
    row.name_bytes = b"Etc\\17.TXT".to_vec();
    row.name_hash = arad_forge::core::archive::crypto::filename_hash(&row.name_bytes);
    row.write_file_data(b"edited");
    let original = pack.files.clone();
    let mut session = WorkspaceSession::for_cli(Source::Classic(pack), false);
    let source = session.source_clone().unwrap();
    let mut batch: Vec<_> = (0..96)
        .map(|i| BatchFileEdit {
            path: format!("etc/{}.txt", (i * 37) % 96),
            op: FileOpKind::Delete,
            content: None,
            edits: vec![],
        })
        .collect();
    batch.push(BatchFileEdit {
        path: "etc/😀.txt".into(),
        op: FileOpKind::Create {
            clone_from: Some("etc/17.txt".into()),
        },
        content: None,
        edits: vec![],
    });
    assert!(
        session
            .dry_run_ai_batch_edits(&batch, false)
            .unwrap_err()
            .contains("CP949")
    );
    assert!(session.apply_ai_batch_edits(&batch, false, "bad").is_err());
    assert!(session.history.is_empty());
    assert_eq!(source.read().unwrap().file_count(), original.len());
    batch.pop();
    session.apply_ai_batch_edits(&batch, false, "bulk").unwrap();
    for cursor in [96, 31, 0, 77, 96, 0] {
        if session.history.cursor != cursor {
            session.checkout_history(cursor).unwrap();
        }
        let guard = source.read().unwrap();
        let Source::Classic(pack) = &*guard else {
            unreachable!()
        };
        let remaining: Vec<_> = original
            .iter()
            .filter(|row| !batch[..cursor].iter().any(|op| op.path == row.name))
            .cloned()
            .collect();
        assert_eq!(pack.files, remaining);
        assert_eq!(pack.index.len(), remaining.len());
        for (i, row) in remaining.iter().enumerate() {
            assert_eq!(pack.get_file_index(&row.name), Some(i));
        }
    }
}

#[test]
fn classic_batch_rejects_ambiguous_and_reserved_targets_before_writing() {
    use arad_forge::service::session::{BatchFileEdit, FileOpKind};
    let mut pack = build_test_pack();
    assert!(pack.upsert_file_by_path("note.txt", b"original"));
    let original = pack.files.clone();
    let mut session = WorkspaceSession::for_cli(Source::Classic(pack), false);
    let source = session.source_clone().unwrap();
    for (path, op) in [
        ("/ note.txt/", FileOpKind::Create { clone_from: None }),
        ("/StringTable.BIN/", FileOpKind::Delete),
    ] {
        let batch = [
            BatchFileEdit {
                path: "first.txt".into(),
                op: FileOpKind::Create { clone_from: None },
                content: Some("first".into()),
                edits: vec![],
            },
            BatchFileEdit {
                path: path.into(),
                content: (op != FileOpKind::Delete).then(|| "wrong".into()),
                op,
                edits: vec![],
            },
        ];
        assert!(session.dry_run_ai_batch_edits(&batch, false).is_err());
        assert!(
            session
                .apply_ai_batch_edits(&batch, false, "invalid")
                .is_err()
        );
        assert!(session.history.is_empty());
        let guard = source.read().unwrap();
        let Source::Classic(pack) = &*guard else {
            unreachable!()
        };
        assert_eq!(pack.files, original);
    }
}

#[test]
fn classic_checkout_preserves_padded_edits_and_tabs_across_path_reuse() {
    use arad_forge::core::archive::crypto::crc32_seeded;
    use arad_forge::service::session::{BatchFileEdit, FileOpKind};
    let temp = tempfile::tempdir().unwrap();
    let path = "note.txt";
    let mut pack = build_test_pack();
    assert!(pack.upsert_file_by_path(path, b"old"));
    let row = pack.get_file_mut(path).unwrap();
    let block = row.override_data.as_mut().unwrap();
    block[3] = 0xa5;
    row.checksum = crc32_seeded(block, row.name_hash);
    let input = temp.path().join("input.pvf");
    pack.save_verified_new(&input, &[]).unwrap();
    let mut session = WorkspaceSession::for_cli(reopen(&input), false);
    let source = session.source_clone().unwrap();
    let apply = |op, content: Option<&str>| BatchFileEdit {
        path: path.into(),
        op,
        content: content.map(str::to_owned),
        edits: vec![],
    };
    for step in [
        apply(FileOpKind::Edit, Some("changed")),
        apply(FileOpKind::Delete, None),
        apply(FileOpKind::Create { clone_from: None }, Some("new")),
    ] {
        session
            .apply_ai_batch_edits(&[step], false, "edit")
            .unwrap();
    }
    assert_eq!(session.select_file(path).unwrap().text, "new");
    for (cursor, text) in [(0, "old"), (3, "new"), (1, "changed"), (0, "old")] {
        let (_, loaded) = session.checkout_history(cursor).unwrap();
        assert_eq!(session.selected_path.as_deref(), Some(path));
        assert_eq!(loaded.unwrap().text, text);
        assert_eq!(source.read().unwrap().read_file(path), text.as_bytes());
    }
    let copy = temp.path().join("copy.pvf");
    session.save_verified_copy(&copy).unwrap();
    assert_eq!(fs::read(copy).unwrap(), fs::read(input).unwrap());
    session.checkout_history(2).unwrap();
    assert!(session.selected_path.is_none());
}

#[test]
fn classic_partial_undo_handles_a_whole_directory_and_repeated_front_removals() {
    use arad_forge::core::archive::classic::ClassicPack;
    use arad_forge::core::archive::crypto::CLASSIC_XOR_KEY;
    use arad_forge::core::text::TextEncoding;
    use arad_forge::service::session::{BatchFileEdit, FileOpKind};
    let mut pack =
        ClassicPack::from_memory_files(vec![b'G'; 16], 1, CLASSIC_XOR_KEY, TextEncoding::UTF8, &[]);
    let mut batch = Vec::new();
    for i in 0..2048 {
        let path = format!("etc/{i}.txt");
        assert!(pack.upsert_file_by_path(&path, b"x"));
        batch.push(BatchFileEdit {
            path,
            op: FileOpKind::Delete,
            content: None,
            edits: vec![],
        });
    }
    let original = pack.files.clone();
    let mut session = WorkspaceSession::for_cli(Source::Classic(pack), false);
    let source = session.source_clone().unwrap();
    session
        .apply_ai_batch_edits(&batch, false, "clear")
        .unwrap();
    for cursor in [1, 2047, 0, 2048, 0] {
        session.checkout_history(cursor).unwrap();
        let guard = source.read().unwrap();
        let Source::Classic(pack) = &*guard else {
            unreachable!()
        };
        assert_eq!(pack.files, &original[cursor..]);
    }
}

#[test]
fn classic_redo_removes_successively_exposed_duplicate_rows_across_transactions() {
    use arad_forge::service::session::{BatchFileEdit, FileOpKind};
    let mut pack = build_test_pack();
    let path = "etc/empty.etc";
    let first = pack.get_file_index(path).unwrap();
    pack.write_file(first, b"first");
    let mut second = pack.files[first].clone();
    second.write_file_data(b"second");
    pack.index.insert(path.into(), pack.files.len());
    pack.files.push(second);
    let original = pack.files.clone();
    let mut session = WorkspaceSession::for_cli(Source::Classic(pack), false);
    let source = session.source_clone().unwrap();
    let deletion = [BatchFileEdit {
        path: path.into(),
        op: FileOpKind::Delete,
        content: None,
        edits: vec![],
    }];
    for expected in [b"second".as_slice(), b"first"] {
        assert_eq!(source.read().unwrap().read_file(path), expected);
        session
            .apply_ai_batch_edits(&deletion, false, "remove visible row")
            .unwrap();
    }
    assert_eq!(source.read().unwrap().entry_size(path), None);
    for cursor in [0, 2, 0] {
        session.checkout_history(cursor).unwrap();
        let guard = source.read().unwrap();
        let Source::Classic(pack) = &*guard else {
            unreachable!()
        };
        if cursor == 0 {
            assert_eq!(pack.files, original);
            assert_eq!(guard.read_file(path), b"second");
        } else {
            assert_eq!(guard.entry_size(path), None);
            assert_eq!(pack.files.len(), original.len() - 2);
        }
    }
}

// SPDX-License-Identifier: GPL-3.0-only
use std::fs;
use std::io::{BufRead, BufReader, Seek, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicU32;

use arad_forge::core::archive::Source;
use arad_forge::core::text::{EncodingChoice, JsonValue, parse_json};

use crate::fixtures::build_test_pack;

const EDIT: &str = r#"{"op":"edit","id":"first","batch":[{"path":"etc/note.txt","old_text":"before","new_text":"first"}]}"#;
const READ: &str = r#"{"op":"read","path":"etc/note.txt"}"#;

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut pack = build_test_pack();
    pack.upsert_file_by_path("etc/note.txt", b"before");
    pack.save(&dir.path().join("input.pvf"), &AtomicU32::new(0))
        .unwrap();
    dir
}

fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arad-forge"));
    cmd.current_dir(dir)
        .env("APPDATA", dir)
        .env("XDG_CONFIG_HOME", dir)
        .args(["run", "input.pvf", "--enc", "utf8"]);
    cmd
}

fn run(dir: &Path, input: &[u8], publish: bool, success: bool) -> Vec<JsonValue> {
    let mut stdin = tempfile::tempfile().unwrap();
    stdin.write_all(input).unwrap();
    stdin.rewind().unwrap();
    let mut cmd = command(dir);
    cmd.arg("--jsonl").stdin(stdin);
    if publish {
        cmd.args(["-o", "new.pvf"]);
    }
    let output = cmd.output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(i32::from(!success)),
        "{output:?}"
    );
    let replies: Vec<_> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .enumerate()
        .map(|(i, line)| {
            let reply = parse_json(line).unwrap();
            assert_eq!(reply.get("line").and_then(JsonValue::as_usize), Some(i + 1));
            assert_eq!(reply.get("error").is_none(), reply.get_bool("ok", false));
            reply
        })
        .collect();
    assert_eq!(
        replies.len(),
        input.split_inclusive(|b| *b == b'\n').count()
    );
    replies
}

#[test]
fn live_session_flushes_each_result_and_publishes_only_at_eof() {
    let temp = fixture();
    let dir = temp.path();
    let original = fs::read(dir.join("input.pvf")).unwrap();
    let output = dir.join("new.pvf");
    let mut child = command(dir)
        .args(["--jsonl", "--output", "new.pvf"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = |request: &str| {
        writeln!(stdin, "{request}").unwrap();
        let reply = parse_json(&lines.next().unwrap().unwrap()).unwrap();
        assert!(reply.get_bool("ok", false), "{reply:?}");
        assert!(!output.exists());
        reply
    };
    let first = send(EDIT);
    assert_eq!(first.get_str("id"), Some("first"));
    let second = send(
        r#"{"op":"edit","reason":"second","batch":[{"path":"etc/note.txt","content":"second"},{"op":"delete","path":"etc/empty.etc"}]}"#,
    );
    assert_ne!(
        first.get("result").unwrap().get("transaction_id"),
        second.get("result").unwrap().get("transaction_id")
    );
    assert_eq!(
        send(READ).get("result").unwrap().get_str("content"),
        Some("second")
    );
    let rollback = send(r#"{"op":"rollback","mode":"last_transaction"}"#);
    assert_eq!(
        rollback
            .get("result")
            .unwrap()
            .get("cursor")
            .and_then(JsonValue::as_usize),
        Some(1)
    );
    assert_eq!(
        send(READ).get("result").unwrap().get_str("content"),
        Some("first")
    );
    drop(stdin);
    assert!(lines.next().is_none(), "unexpected extra stdout at EOF");
    assert!(child.wait().unwrap().success());
    assert_eq!(fs::read(dir.join("input.pvf")).unwrap(), original);
    let reopened = Source::open(&output, EncodingChoice::Auto).unwrap();
    assert_eq!(reopened.read_file("etc/note.txt"), b"first");
    assert_eq!(reopened.entry_size("etc/empty.etc"), Some(0));
}

#[test]
fn queries_and_previews_share_in_memory_edits_without_implicit_output() {
    let temp = fixture();
    let dir = temp.path();
    let original = fs::read(dir.join("input.pvf")).unwrap();
    let input = [
        EDIT,
        r#"{"op":"edit","dry_run":true,"batch":[{"path":"etc/note.txt","old_text":"first","new_text":"preview"}]}"#,
        READ,
        r#"{"op":"status","include_history":true}"#,
        r#"{"op":"search","kind":"path","keyword":"note.txt"}"#,
        r#"{"op":"resolve","ref_path":"etc/note.txt"}"#,
        r#"{"op":"bookmarks","tags":["[consume MP]"]}"#,
    ].join("\r\n");
    let replies = run(dir, input.as_bytes(), false, true);
    let result = |i: usize| replies[i].get("result").unwrap();
    assert!(result(1).get_bool("passed", false));
    assert_eq!(result(2).get_str("content"), Some("first"));
    assert!(result(3).get("history").is_some());
    assert_eq!(result(4).get("hits").unwrap().as_array().unwrap().len(), 1);
    assert_eq!(result(5).get_str("resolved_path"), Some("etc/note.txt"));
    assert_eq!(result(6).get("tags").unwrap().as_array().unwrap().len(), 1);
    assert_eq!(fs::read(dir.join("input.pvf")).unwrap(), original);
}

#[test]
fn failed_preview_or_partial_read_alone_blocks_publication_but_not_later_requests() {
    let temp = fixture();
    let dir = temp.path();
    for failed in [
        r##"{"op":"edit","dry_run":true,"batch":[{"path":"skill/swordman/ghostslash.skl","content":"#PVF_File\n[consume MP]\n\tinvalid token"}]}"##,
        r#"{"op":"read","paths":["etc/note.txt","missing.txt"]}"#,
    ] {
        let input = format!("{EDIT}\n{failed}\n{READ}\n");
        let replies = run(dir, input.as_bytes(), true, false);
        assert!(replies[0].get_bool("ok", false));
        assert!(!replies[1].get_bool("ok", true));
        let result = replies[1].get("result").unwrap();
        let files = result.get("files").unwrap().as_array().unwrap();
        if replies[1].get_str("op") == Some("edit") {
            assert!(!result.get_bool("passed", true));
            assert!(
                !files[0]
                    .get("diagnostics")
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        } else {
            assert_eq!(files[0].get_str("content"), Some("first"));
            assert!(files[1].get_str("error").is_some());
        }
        assert_eq!(
            replies[2].get("result").unwrap().get_str("content"),
            Some("first")
        );
        assert!(!dir.join("new.pvf").exists());
    }
}

#[test]
fn malformed_or_external_requests_are_rejected_before_mutation() {
    let temp = fixture();
    let input = [
        "{",
        "",
        r#"{"op":"status","op":"read"}"#,
        r#"{"op":"read","path":"missing.txt","paths":["etc/note.txt"]}"#,
        r#"{"op":"save_as","path":"other.pvf"}"#,
        r#"{"op":"edit","batch":[{"path":"etc/note.txt","content":"bad"}],"output":"other.pvf"}"#,
        r#"{"op":"edit","batch":[{"path":"etc/note.txt","content":"bad","from_file":"input.pvf"}]}"#,
        r#"{"op":"edit","batch":[{"path":"etc/note.txt","content":"bad"}],"dry_run":"true"}"#,
        r#"{"op":"edit","batch":[{"path":"../note.txt","content":"bad"}]}"#,
        EDIT,
        READ,
    ].join("\n");
    let replies = run(temp.path(), input.as_bytes(), true, false);
    let (errors, valid) = replies.split_at(replies.len() - 2);
    assert!(errors.iter().all(|reply| !reply.get_bool("ok", true)));
    assert!(valid[0].get_bool("ok", false));
    assert_eq!(
        valid[1].get("result").unwrap().get_str("content"),
        Some("first")
    );
    assert!(!temp.path().join("other.pvf").exists());
    assert!(!temp.path().join("new.pvf").exists());
}

#[test]
fn oversized_and_non_utf8_lines_resynchronize_at_the_next_newline() {
    let temp = fixture();
    let mut input = vec![b' '; 16 * 1024 * 1024 + 32];
    input.extend_from_slice(EDIT.as_bytes());
    input.extend_from_slice(b"\n\xff\n");
    input.extend_from_slice(READ.as_bytes());
    let replies = run(temp.path(), &input, false, false);
    assert!(!replies[0].get_bool("ok", true));
    assert!(!replies[1].get_bool("ok", true));
    assert_eq!(
        replies[2].get("result").unwrap().get_str("content"),
        Some("before")
    );
}

#[test]
fn requires_jsonl_and_never_publishes_empty_history_or_overwrites_an_output() {
    let temp = fixture();
    let dir = temp.path();
    assert!(!command(dir).output().unwrap().status.success());
    let rolled_back = format!("{EDIT}\n{{\"op\":\"rollback\"}}");
    let replies = run(dir, rolled_back.as_bytes(), true, false);
    assert!(replies.iter().all(|reply| reply.get_bool("ok", false)));
    let output = dir.join("new.pvf");
    assert!(!output.exists());
    fs::write(&output, b"keep").unwrap();
    run(dir, EDIT.as_bytes(), true, false);
    assert_eq!(fs::read(output).unwrap(), b"keep");
}

#[test]
fn cannot_publish_a_split_batch_even_after_branching_over_its_tail() {
    let temp = fixture();
    let batch = r#"{"op":"edit","batch":[{"path":"etc/note.txt","content":"first"},{"op":"delete","path":"etc/empty.etc"}]}"#;
    let split = r#"{"op":"rollback","mode":"last_step"}"#;
    let branch = r#"{"op":"edit","batch":[{"path":"etc/note.txt","content":"branch"}]}"#;
    for input in [
        format!("{batch}\n{split}"),
        format!("{batch}\n{split}\n{branch}"),
    ] {
        let replies = run(temp.path(), input.as_bytes(), true, false);
        assert!(replies.iter().all(|reply| reply.get_bool("ok", false)));
        assert!(!temp.path().join("new.pvf").exists());
    }
    let redo = r#"{"op":"rollback","mode":"to_step","target_step":2}"#;
    run(
        temp.path(),
        format!("{batch}\n{split}\n{redo}").as_bytes(),
        true,
        true,
    );
}

#[test]
fn discarded_classic_strings_do_not_survive_checkout_or_change_the_next_script_id() {
    let branched = fixture();
    let direct = fixture();
    let edit = |name: &str| {
        format!(
            r#"{{"op":"edit","batch":[{{"path":"skill/swordman/ghostslash.skl","old_text":"skill_name_ghostslash","new_text":"{name}"}}]}}"#
        )
    };
    let first = edit("discarded_value");
    let next = edit("kept_value");
    let undo = r#"{"op":"rollback","mode":"last_transaction"}"#;
    let redo = r#"{"op":"rollback","mode":"to_step","target_step":1}"#;
    let diff = r#"{"op":"status","step_no":1}"#;
    let input = format!("{first}\n{undo}\n{diff}\n{redo}\n{undo}\n{next}");
    let replies = run(branched.path(), input.as_bytes(), true, true);
    let step = &replies[2]
        .get("result")
        .unwrap()
        .get("history")
        .unwrap()
        .get("steps")
        .unwrap()
        .as_array()
        .unwrap()[0];
    assert!(
        step.get_str("diff_preview")
            .unwrap()
            .contains("discarded_value"),
        "{step:?}"
    );
    run(direct.path(), next.as_bytes(), true, true);
    let reopen = |dir: &Path| Source::open(&dir.join("new.pvf"), EncodingChoice::Auto).unwrap();
    let actual = reopen(branched.path());
    let expected = reopen(direct.path());
    for path in ["skill/swordman/ghostslash.skl", "stringtable.bin"] {
        assert_eq!(actual.read_file(path), expected.read_file(path), "{path}");
    }
}

#[test]
fn malformed_queries_never_silently_publish_a_successful_edit() {
    let temp = fixture();
    let input = [
        EDIT,
        r#"{"op":"search","kind":"number","keyword":"not an integer"}"#,
        r#"{"op":"search","kind":"path","prefix":"etc"}"#,
        r#"{"op":"search","keyword":"x","limit":1.5}"#,
        r#"{"op":"search","keyword":"x","offset":-1}"#,
        r#"{"op":"read","path":"etc/note.txt","raw_links":"false"}"#,
        r#"{"op":"read","path":"etc/note.txt","sections":[true]}"#,
        r#"{"op":"status","include_diff":1}"#,
        r#"{"op":"resolve","str_key":"test","str_id":4294967296}"#,
        r#"{"op":"bookmarks","tags":["[name]",5]}"#,
        READ,
    ]
    .join("\n");
    let replies = run(temp.path(), input.as_bytes(), true, false);
    assert!(replies[0].get_bool("ok", false));
    assert!(
        replies[1..replies.len() - 1]
            .iter()
            .all(|v| !v.get_bool("ok", true))
    );
    assert_eq!(
        replies
            .last()
            .unwrap()
            .get("result")
            .unwrap()
            .get_str("content"),
        Some("first")
    );
    assert!(!temp.path().join("new.pvf").exists());
}

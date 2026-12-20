// SPDX-License-Identifier: GPL-3.0-only
use std::fs;
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::AtomicU32;

use arad_forge::core::archive::Source;
use arad_forge::core::catalog::AnnotationProfile;
use arad_forge::core::text::{EncodingChoice, JsonValue, parse_json};

use crate::fixtures::{build_synthetic_npk, build_test_pack};

const SCRIPT: &str = "skill/swordman/ghostslash.skl";

fn run(dir: &Path, args: &[&str]) -> Output {
    command(dir, args).output().unwrap()
}

fn command(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_arad-forge"));
    cmd.args(args)
        .current_dir(dir)
        .env("APPDATA", dir)
        .env("XDG_CONFIG_HOME", dir);
    cmd
}

fn with_input(dir: &Path, args: &[&str], input: &str) -> Output {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(input.as_bytes()).unwrap();
    file.rewind().unwrap();
    command(dir, args).stdin(file).output().unwrap()
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).unwrap()
}

fn fixture(dir: &Path) -> PathBuf {
    let source = dir.join("Script.pvf");
    build_test_pack().save(&source, &AtomicU32::new(0)).unwrap();
    source
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

fn success(output: Output) -> Output {
    assert!(
        output.status.success(),
        "stdout: {}, stderr: {}",
        stdout(&output),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn json(output: &Output) -> JsonValue {
    parse_json(stdout(output)).unwrap()
}

#[test]
fn cli_process_help_and_bad_arguments_have_predictable_exit_status() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for args in [
        &["--help"][..],
        &["cli", "--help"],
        &["cli", "read", "-h"],
        &["help", "edit"],
        &["mcp", "--help"],
        &["help", "mcp"],
    ] {
        let output = success(run(dir, args));
        assert!(stdout(&output).contains("用法"));
        assert!(output.stderr.is_empty());
    }
    let root = success(run(dir, &["--help"]));
    assert!(stdout(&root).contains("search → read → edit"));
    assert!(stdout(&root).contains("arad-forge <命令> --help"));
    assert!(stdout(&root).contains("等待标准输入"));
    for (name, examples) in [
        (
            "mcp",
            [
                "JSON-RPC",
                "--pvf Script.pvf",
                "\"method\":\"ping\"",
                "Ctrl+C",
            ],
        ),
        ("run", ["--jsonl", "\"op\":\"status\"", "EOF", "Ctrl+C"]),
    ] {
        let output = success(run(dir, &[name, "--help"]));
        for example in examples {
            assert!(stdout(&output).contains(example), "{example}");
        }
        assert!(output.stderr.is_empty());
    }
    #[cfg(feature = "gui")]
    assert!(stdout(&root).contains("无参数打开桌面"));
    let read_help = success(run(dir, &["read", "--help"]));
    for instruction in [
        "--section",
        "next_start_line",
        "--detail",
        "cat --raw-links",
    ] {
        assert!(stdout(&read_help).contains(instruction));
    }
    let edit_help = success(run(dir, &["edit", "--help"]));
    assert!(stdout(&edit_help).contains("省略 -o 时默认启用"));
    assert!(stdout(&edit_help).contains("-o patched.pvf"));
    assert_eq!(run(dir, &["Script.pvf"]).status.code(), Some(1));
    assert_eq!(
        run(dir, &["info", "Script.pvf", "--enc", "typo"])
            .status
            .code(),
        Some(1)
    );
    #[cfg(not(feature = "gui"))]
    assert!(stdout(&success(run(dir, &[]))).contains("用法"));
}

#[test]
fn progress_is_separate_from_json_raw_text_and_errors() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let verify = success(run(dir, &["verify", "Script.pvf", "--json", "--progress"]));
    assert!(json(&verify).get_bool("ok", false));
    assert!(stderr(&verify).contains("正在校验"));
    assert!(stderr(&verify).contains("完成 · 总耗时"));
    let raw = success(run(dir, &["cat", "Script.pvf", SCRIPT, "--quiet"]));
    let verbose = success(run(dir, &["cat", "Script.pvf", SCRIPT, "--progress"]));
    assert_eq!(raw.stdout, verbose.stdout);
    assert!(!stderr(&raw).contains("[cat]"));
    assert!(stderr(&verbose).contains("[cat]"));
    let failed = run(dir, &["info", "missing.pvf", "--progress", "--json"]);
    assert!(!failed.status.success());
    assert_eq!(json(&failed).get_str("error_code"), Some("open_failed"));
    assert!(stderr(&failed).contains("失败 · 总耗时"));
    assert!(!stderr(&failed).contains("完成"));
    for args in [&["info", "Script.pvf"][..], &["mcp"]] {
        let conflict = command(dir, args)
            .args(["--quiet", "--progress"])
            .output()
            .unwrap();
        assert!(!conflict.status.success());
        assert!(stderr(&conflict).contains("--quiet"));
    }
}

#[test]
fn mcp_progress_reports_real_session_and_keeps_rpc_frames_clean() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let ping = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
    let plain = success(with_input(dir, &["mcp", "--pvf", "Script.pvf"], ping));
    assert!(plain.stderr.is_empty());
    assert_eq!(
        json(&plain).get("id").and_then(JsonValue::as_usize),
        Some(1)
    );
    let args = ["mcp", "--pvf", "Script.pvf", "--progress"];
    let verbose = success(with_input(dir, &args, ping));
    assert_eq!(plain.stdout, verbose.stdout);
    for text in [
        "独立模式",
        "5 个条目",
        "仅在内存",
        "正在等待 JSON-RPC",
        "已响应",
        "服务已退出",
    ] {
        assert!(
            stderr(&verbose).contains(text),
            "{text}: {}",
            stderr(&verbose)
        );
    }
    let mut publish = args.to_vec();
    publish.extend(["--output-dir", "."]);
    let allowed = success(with_input(dir, &publish, ""));
    assert!(allowed.stdout.is_empty());
    assert!(stderr(&allowed).contains("可调用 pvf_save_as"));
    let proxy = success(run(dir, &["mcp", "--port", "19527", "--progress"]));
    assert!(proxy.stdout.is_empty());
    assert!(stderr(&proxy).contains("目标 127.0.0.1:19527"));
    let failed = run(dir, &["mcp", "--pvf", "missing.pvf", "--progress"]);
    assert!(!failed.status.success());
    assert!(!stderr(&failed).contains("已就绪"));
}

#[test]
fn mcp_client_session_is_byte_identical_across_progress_modes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let requests = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"pvf_workspace_status","arguments":{}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"pvf_read_file","arguments":{"path":"skill/swordman/ghostslash.skl"}}}
"#;
    let args = ["mcp", "--pvf", "Script.pvf"];
    let plain = success(with_input(dir, &args, requests));
    assert!(plain.stderr.is_empty());
    for mode in ["--quiet", "--progress"] {
        let mut options = args.to_vec();
        options.push(mode);
        let output = success(with_input(dir, &options, requests));
        assert_eq!(stdout(&output), stdout(&plain), "{mode}");
        assert_eq!(output.stderr.is_empty(), mode == "--quiet");
    }

    // A real status request must retain its structured data, not the keyboard shortcut summary.
    let frames: Vec<_> = stdout(&plain)
        .lines()
        .map(|s| parse_json(s).unwrap())
        .collect();
    assert_eq!(frames.len(), 4); // No frame for notifications/initialized.
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(frame.get("id").and_then(JsonValue::as_usize), Some(i + 1));
        assert!(frame.get("result").is_some());
    }
    let payload = |frame: &JsonValue| {
        let result = frame.get("result").unwrap();
        assert!(!result.get_bool("isError", true));
        let content = result.get("content").unwrap().as_array().unwrap();
        parse_json(content[0].get_str("text").unwrap()).unwrap()
    };
    assert!(payload(&frames[2]).get_bool("is_open", false));
    assert_eq!(payload(&frames[3]).get_str("path"), Some(SCRIPT));
}

#[test]
fn input_commands_explain_waiting_and_do_not_claim_unsaved_changes_were_written() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let request = r#"{"op":"status"}"#;
    let plain = success(with_input(dir, &["run", "Script.pvf", "--jsonl"], request));
    assert!(plain.stderr.is_empty());
    let stream = success(with_input(
        dir,
        &["run", "Script.pvf", "--jsonl", "--progress"],
        request,
    ));
    assert!(json(&stream).get_bool("ok", false));
    assert!(stderr(&stream).contains("正在等待 JSONL"));
    assert!(stderr(&stream).contains("第 1 行成功"));
    assert!(stderr(&stream).contains("不会写入封包"));
    let failed = with_input(
        dir,
        &[
            "run",
            "Script.pvf",
            "--jsonl",
            "--progress",
            "-o",
            "copy.pvf",
        ],
        "invalid\n",
    );
    assert!(!failed.status.success());
    assert!(!json(&failed).get_bool("ok", true));
    assert!(stderr(&failed).contains("本次不会另存"));
    assert!(!dir.join("copy.pvf").exists());
    let preview = success(with_input(
        dir,
        &["edit", "Script.pvf", "--plan", "-", "--progress", "--json"],
        r#"{"batch":[{"op":"create","path":"etc/demo.txt","content":"private text"}]}"#,
    ));
    assert!(json(&preview).get_bool("passed", false));
    assert!(stderr(&preview).contains("正在等待标准输入：JSON 编辑计划"));
    assert!(stderr(&preview).contains("重新提供相同内容"));
    assert!(stderr(&preview).contains("预检通过 · 未写入封包"));
    assert!(!stderr(&preview).contains("private text"));
}

#[test]
fn argument_errors_offer_specific_examples_without_changing_json_errors() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for (args, expected) in [
        (&["seach"][..], "search --help"),
        (&["my pack.pvf"], "status 'my pack.pvf'"),
        (&["read", "Script.pvf"], "先用 ls 或 search"),
        (&["search", "Script.pvf", "path"], "path hardattack --limit"),
        (&["search", "--limt", "2"], "你是不是想用 --limit"),
        (&["mcp", "Script.pvf"], "mcp --pvf 'Script.pvf'"),
        (&["mcp", "--pvf"], "--pvf 缺少参数值"),
        (&["run", "Script.pvf"], "run --jsonl 'Script.pvf'"),
    ] {
        let compact = run(dir, args);
        assert!(!compact.status.success());
        assert_eq!(stderr(&compact).lines().count(), 1, "{args:?}");
        assert!(!stderr(&compact).contains("示例"));
        let failed = command(dir, args).arg("--progress").output().unwrap();
        assert!(!failed.status.success() && failed.stdout.is_empty());
        assert!(
            stderr(&failed).contains(expected),
            "{args:?}: {}",
            stderr(&failed)
        );
    }
    let machine = run(dir, &["read", "--json"]);
    assert_eq!(
        json(&machine).get_str("error_code"),
        Some("invalid_arguments")
    );
    assert!(!stdout(&machine).contains("示例"));
    assert!(!stdout(&machine).contains("先用 ls"));
    assert!(!stderr(&run(dir, &["read", "--quiet"])).contains("示例"));
}

#[test]
fn captured_help_is_compact_and_full_examples_remain_available() {
    let temp = tempfile::tempdir().unwrap();
    for (args, marker) in [
        (&["--help"][..], "直接运行，完成后退出"),
        (&["mcp", "--help"], "手动输入 ping"),
        (&["run", "--help"], "输入 help 重看"),
        (&["edit", "--help"], "计划示例"),
    ] {
        let dir = temp.path();
        let plain = success(run(dir, args));
        let quiet = success(command(dir, args).arg("--quiet").output().unwrap());
        let expanded = success(command(dir, args).arg("--progress").output().unwrap());
        assert_eq!(plain.stdout, quiet.stdout);
        assert!(!stdout(&plain).contains(marker));
        assert!(
            stdout(&expanded).contains(marker),
            "{args:?}: {}",
            stdout(&expanded)
        );
        assert!(plain.stdout.len() < expanded.stdout.len());
        assert!(!stdout(&plain).contains(env!("CARGO_BIN_EXE_arad-forge")));
        assert!(plain.stderr.is_empty() && expanded.stderr.is_empty());
    }
}

#[test]
fn jsonl_feedback_distinguishes_preview_from_previous_applied_edit() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let input = [
        r#"{"op":"edit","batch":[{"op":"create","path":"etc/note.txt","content":"before"}]}"#,
        r#"{"op":"edit","dry_run":true,"batch":[{"path":"etc/note.txt","old_text":"before","new_text":"preview"}]}"#,
        r#"{"op":"read","path":"etc/note.txt"}"#,
    ].join("\n");
    let quiet = success(with_input(dir, &["run", "Script.pvf", "--jsonl"], &input));
    let guided = success(with_input(
        dir,
        &["run", "Script.pvf", "--jsonl", "--progress"],
        &input,
    ));
    assert!(quiet.stderr.is_empty());
    assert_eq!(quiet.stdout, guided.stdout);
    assert_eq!(stderr(&guided).matches("本行修改仍在内存").count(), 1);
    assert_eq!(stderr(&guided).matches("本行仅预检").count(), 1);
    let read = parse_json(stdout(&guided).lines().last().unwrap()).unwrap();
    assert_eq!(
        read.get("result").unwrap().get_str("content"),
        Some("before")
    );
}

#[test]
fn ls_orders_only_the_requested_matches_and_keeps_the_same_first_page() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let entries = [
        "b/0.img", "a/9.img", "a/3.img", "a/2.img", "a/5.img", "aa/1.img",
    ];
    let files = entries.map(|name| (name, &b"x"[..]));
    fs::write(dir.join("list.npk"), build_synthetic_npk(&files)).unwrap();
    for (limit, count) in [("0", 0), ("1", 1), ("2", 2), ("4", 4), ("5", 4)] {
        let listed = success(run(
            dir,
            &["ls", "list.npk", "SPRITE\\A\\", limit, "--progress"],
        ));
        let expected = [
            "sprite/a/2.img",
            "sprite/a/3.img",
            "sprite/a/5.img",
            "sprite/a/9.img",
        ];
        assert_eq!(
            stdout(&listed).lines().collect::<Vec<_>>(),
            &expected[..count]
        );
        assert_eq!(
            stderr(&listed).contains("还有更多路径"),
            (1..4).contains(&count)
        );
        if count != 0 {
            assert!(stderr(&listed).contains("media --img='sprite/a/2.img'"));
        }
    }
}

#[test]
fn guidance_follows_actual_paths_pages_and_empty_results() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let pack = "my pack.pvf";
    fs::rename(fixture(dir), dir.join(pack)).unwrap();
    for (args, expected) in [
        (&["status", pack][..], "ls 'my pack.pvf'"),
        (&["ls", pack, "no/such/prefix"], "ls 只匹配路径开头"),
        (&["ls", pack, "skill/", "0"], "条数设为了 0"),
        (&["search", pack, "path", ".", "--limit", "2"], "--offset 2"),
        (
            &["search", pack, "path", ".", "--offset", "50"],
            "回到第一页",
        ),
        (&["search", pack, "path", "unknown.zzz"], "没有匹配项"),
        (
            &["read", pack, SCRIPT, "--max-lines", "2"],
            "--start-line 3",
        ),
        (
            &["read", pack, SCRIPT, "--section", "absent"],
            "去掉 --section",
        ),
        (
            &["read", pack, SCRIPT, "--start-line", "1000"],
            "--start-line 1",
        ),
        (&["read", pack, "etc/empty.etc"], "内容为空"),
        (&["resolve", pack, "unknown.zzz"], "--from"),
    ] {
        let output = success(command(dir, args).arg("--progress").output().unwrap());
        assert!(
            stderr(&output).contains(expected),
            "{args:?}: {}",
            stderr(&output)
        );
    }
    let search = [
        "search",
        pack,
        "path",
        "ghostslash",
        "--enc",
        "utf8",
        "--json",
    ];
    let plain = success(run(dir, &search));
    let guided = success(command(dir, &search).arg("--progress").output().unwrap());
    assert!(plain.stderr.is_empty());
    assert_eq!(plain.stdout, guided.stdout);
    assert!(stderr(&guided).contains(&format!("read --enc utf8 'my pack.pvf' '{SCRIPT}'")));
    for name in ["read", "cat", "tags"] {
        let missing = run(dir, &[name, pack, "missing.skl", "--progress"]);
        assert!(!missing.status.success());
        assert!(stderr(&missing).contains("ls 'my pack.pvf'"));
    }
}

#[test]
fn preview_and_publication_offer_different_next_steps() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let edit = [
        "edit",
        "Script.pvf",
        SCRIPT,
        "--old",
        "15",
        "--new",
        "25",
        "--progress",
    ];
    let dry = success(command(dir, &edit).arg("--dry-run").output().unwrap());
    assert!(stderr(&dry).contains("--dry-run 换成 -o"));
    assert!(!stderr(&dry).contains("复查新包"));
    let saved = success(
        command(dir, &edit)
            .args(["-o", "my copy.pvf"])
            .output()
            .unwrap(),
    );
    assert!(stderr(&saved).contains("verify 'my copy.pvf'"));
    assert!(!stderr(&saved).contains("未写入"));
    let exists = command(dir, &edit)
        .args(["-o", "my copy.pvf"])
        .output()
        .unwrap();
    assert!(!exists.status.success());
    assert!(stderr(&exists).contains("换一个未使用的"));
}

#[test]
fn console_shortcuts_never_reinterpret_piped_messages_or_publish_after_bad_input() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let mcp = success(with_input(
        dir,
        &["mcp", "--pvf", "Script.pvf", "--progress"],
        "help\nexit\nstatus\n{\"op\":\"status\"}\n{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"ping\"}\n",
    ));
    let responses = stdout(&mcp)
        .lines()
        .map(|s| parse_json(s).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 4);
    for error in &responses[..3] {
        assert_eq!(
            error
                .get("error")
                .unwrap()
                .get("code")
                .and_then(JsonValue::as_i64),
            Some(-32700)
        );
    }
    assert_eq!(
        responses[3].get("id").and_then(JsonValue::as_usize),
        Some(4)
    );
    assert!(stderr(&mcp).contains("这是 run --jsonl"));
    let input = concat!(
        "help\nexit\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
        r#"{"op":"edit","batch":[{"op":"create","path":"etc/demo.txt","content":"private text"}]}"#
    );
    let run = with_input(
        dir,
        &[
            "run",
            "Script.pvf",
            "--jsonl",
            "--progress",
            "-o",
            "copy.pvf",
        ],
        input,
    );
    assert!(!run.status.success() && !dir.join("copy.pvf").exists());
    let results = stdout(&run)
        .lines()
        .map(|s| parse_json(s).unwrap().get_bool("ok", false))
        .collect::<Vec<_>>();
    assert_eq!(results, [false, false, false, true]);
    assert!(stderr(&run).contains("不接收 MCP"));
    assert!(stderr(&run).contains("前面有失败行"));
    assert!(!stderr(&run).contains("private text"));
}

#[test]
fn cli_reads_shared_annotations_and_search_pages() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let mut profile = AnnotationProfile::default();
    profile.set_file_note(SCRIPT, "自定义文件备注");
    profile.set_file_note("etc/empty.etc", "其他条目备注");
    profile.set_dir_note("skill/swordman", "自定义目录备注");
    profile.toggle_pin(SCRIPT);
    profile.toggle_pin("etc/empty.etc");
    let config = dir.join("arad-forge");
    fs::create_dir(&config).unwrap();
    fs::write(config.join("annotations.json"), profile.to_json_string()).unwrap();

    let read = json(&success(run(
        dir,
        &[
            "read",
            "Script.pvf",
            SCRIPT,
            "--section",
            "[consume MP]",
            "--json",
            "--enc",
            "utf8",
        ],
    )));
    assert_eq!(read.get_str("file_note"), Some("自定义文件备注"));
    assert!(read.get("display_name").is_none());
    assert!(read.get("outline").is_none());
    assert!(read.get_bool("pinned", false));
    assert!(read.get_str("content").unwrap().contains("15"));
    assert!(
        read.get("dir_notes")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry.get_str("note") == Some("自定义目录备注"))
    );
    assert!(
        !read
            .get("tag_annotations")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );

    let search = json(&success(run(
        dir,
        &[
            "search",
            "Script.pvf",
            "path",
            "ghostslash",
            "--limit=1",
            "--json",
        ],
    )));
    let hits = search.get("hits").unwrap().as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].get_str("file_note"), Some("自定义文件备注"));

    let notes = json(&success(run(
        dir,
        &[
            "bookmarks",
            "Script.pvf",
            "[consume MP]",
            "--file",
            SCRIPT,
            "--json",
        ],
    )));
    let files = notes.get("file_notes").unwrap().as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].get_str("note"), Some("自定义文件备注"));
    let pinned = notes.get("pinned_paths").unwrap().as_array().unwrap();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].as_str(), Some(SCRIPT));

    let page = |offset: &str| {
        json(&success(run(
            dir,
            &[
                "bookmarks",
                "Script.pvf",
                "--limit=1",
                "--offset",
                offset,
                "--json",
            ],
        )))
    };
    assert_eq!(
        page("0")
            .get("next_notes_offset")
            .and_then(JsonValue::as_usize),
        Some(1)
    );
    assert_eq!(
        page("1").get("file_notes").unwrap().as_array().unwrap()[0].get_str("path"),
        Some(SCRIPT)
    );
}

#[test]
fn cli_pages_previews_and_can_expand_details() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut pack = build_test_pack();
    let long_line = "中文".repeat(2_100);
    let body = format!("first\n{long_line}\nlast");
    assert!(pack.upsert_file_by_path("etc/long.txt", body.as_bytes()));
    pack.save(dir.join("Script.pvf").as_path(), &AtomicU32::new(0))
        .unwrap();

    let read = |options: &[&str]| {
        let mut args = vec![
            "read",
            "Script.pvf",
            "etc/long.txt",
            "--json",
            "--enc",
            "utf8",
        ];
        args.extend(options);
        json(&success(run(dir, &args)))
    };
    let first = read(&[]);
    assert_eq!(first.get_str("content"), Some("first"));
    assert_eq!(
        first.get("next_start_line").and_then(JsonValue::as_usize),
        Some(2)
    );
    let next = read(&["--start-line", "2"]);
    assert_eq!(next.get_str("content"), Some(""));
    assert!(next.get("next_start_line").is_none());
    assert!(
        next.get_str("preview_hint")
            .unwrap()
            .contains("--detail --start-line 2 --max-lines 1")
    );
    let expanded = read(&["--detail", "--start-line", "2", "--max-lines", "1"]);
    assert_eq!(expanded.get_str("content"), Some(long_line.as_str()));
    assert_eq!(
        expanded
            .get("next_start_line")
            .and_then(JsonValue::as_usize),
        Some(3)
    );

    let section = [
        "read",
        "Script.pvf",
        SCRIPT,
        "--section",
        "[absent]",
        "--enc",
        "utf8",
    ];
    let mut structured = section.to_vec();
    structured.push("--json");
    let missing = json(&success(run(dir, &structured)));
    assert_eq!(
        missing.get("missing_sections").unwrap().as_array().unwrap()[0].as_str(),
        Some("[absent]")
    );
    assert_eq!(missing.get_str("content"), Some(""));
    assert!(missing.get("outline").is_some());
    assert_eq!(
        run(dir, &[&section[..], &["--start-line", "2"]].concat())
            .status
            .code(),
        Some(1)
    );
    let human = success(run(
        dir,
        &["read", "Script.pvf", SCRIPT, "--section", "[consume MP]"],
    ));
    assert!(stdout(&human).contains("[consume MP]\n\t15"));

    let search = |offset: &str, detail: bool| {
        let mut args = vec![
            "search",
            "Script.pvf",
            "path",
            "etc/",
            "--limit=1",
            "--offset",
            offset,
            "--json",
        ];
        args.extend(detail.then_some("--detail"));
        json(&success(run(dir, &args)))
    };
    let first = search("0", false);
    assert_eq!(
        first.get("next_offset").and_then(JsonValue::as_usize),
        Some(1)
    );
    assert!(first.get("elapsed_ms").is_none());
    let second = search("1", true);
    assert!(second.get("next_offset").is_none());
    assert!(second.get("elapsed_ms").is_some());
    assert_eq!(
        second.get("hits").unwrap().as_array().unwrap()[0].get_str("path"),
        Some("etc/long.txt")
    );
}

#[test]
fn cli_edits_classic_pvf_and_preserves_the_source_and_existing_outputs() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = dir.join("Script.pvf");
    let mut pack = build_test_pack();
    let mut script = pack.file_data_by_path(SCRIPT).unwrap().into_owned();
    script.extend_from_slice(&[0x5b, 0x76]);
    assert!(pack.write_file_by_path(SCRIPT, &script));
    pack.save(&source, &AtomicU32::new(0)).unwrap();
    let original = fs::read(&source).unwrap();
    let edit = [
        "edit",
        "Script.pvf",
        SCRIPT,
        "--old",
        "15",
        "--new",
        "25",
        "--enc",
        "utf8",
        "--json",
    ];
    let preview = json(&success(run(dir, &edit)));
    assert!(preview.get_bool("passed", false));
    assert!(preview.get_bool("dry_run", false));

    let mut apply = edit.to_vec();
    apply.extend(["--output", "patched.pvf"]);
    let written = json(&success(run(dir, &apply)));
    assert_eq!(written.get_str("output"), Some("patched.pvf"));
    assert!(written.get_str("verification").unwrap().contains("bad=0"));
    assert!(written.get("preview").is_none());
    let mut detailed = edit.to_vec();
    detailed.extend(["--detail", "--output", "detailed.pvf"]);
    let detailed = json(&success(run(dir, &detailed)));
    assert!(detailed.get("preview").unwrap().get_bool("passed", false));
    assert_eq!(fs::read(&source).unwrap(), original);
    let patched = success(run(dir, &["cat", "patched.pvf", SCRIPT, "--enc", "utf8"]));
    assert!(stdout(&patched).contains("25"));
    assert!(stdout(&patched).contains("{tail=5B76}"));
    let reopened = Source::open(&dir.join("patched.pvf"), EncodingChoice::Auto).unwrap();
    assert!(reopened.read_file(SCRIPT).ends_with(&[0x5b, 0x76]));
    let published = fs::read(dir.join("patched.pvf")).unwrap();
    assert_eq!(run(dir, &apply).status.code(), Some(1));
    assert_eq!(fs::read(dir.join("patched.pvf")).unwrap(), published);

    let mut same_path = edit.to_vec();
    same_path.extend(["--output", "Script.pvf"]);
    assert_eq!(run(dir, &same_path).status.code(), Some(1));
    assert_eq!(fs::read(source).unwrap(), original);

    let denied = run(
        dir,
        &[
            "edit",
            "Script.pvf",
            SCRIPT,
            "--old",
            "{tail=5B76}",
            "--new",
            "{tail=5B77}",
            "--json",
        ],
    );
    assert_eq!(denied.status.code(), Some(1));
    let report = json(&denied);
    let files = report.get("files").unwrap().as_array().unwrap();
    let diagnostic = &files[0].get("diagnostics").unwrap().as_array().unwrap()[0];
    assert_eq!(
        diagnostic.get_str("message"),
        Some("脚本末尾的 {tail=…} 必须保留原有字节")
    );
}

#[test]
fn cli_batch_preflight_rejects_bad_syntax_before_publishing_any_entries() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let source = fixture(dir);
    let original = fs::read(&source).unwrap();
    let write_plan = |content: &str| fs::write(dir.join("edit.json"), content).unwrap();
    write_plan(
        r##"{"batch":[
        {"path":"etc/demo.txt","op":"create","content":"created"},
        {"path":"skill/swordman/ghostslash.skl","content":"#PVF_File\n[consume MP]\n\tinvalid token"}
    ]}"##,
    );
    let command = [
        "edit",
        "Script.pvf",
        "--enc",
        "utf8",
        "--plan",
        "edit.json",
        "-o",
        "batch.pvf",
        "--json",
    ];
    let failed = run(dir, &command);
    assert_eq!(failed.status.code(), Some(1));
    let report = json(&failed);
    assert!(!report.get_bool("passed", true));
    let files = report.get("files").unwrap().as_array().unwrap();
    assert!(
        !files[1]
            .get("diagnostics")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(!dir.join("batch.pvf").exists());
    assert_eq!(fs::read(&source).unwrap(), original);

    write_plan(
        r#"{"batch":[
        {"path":"etc/demo.txt","op":"create","content":"created"},
        {"path":"etc/empty.etc","op":"delete"}
    ]}"#,
    );
    success(run(dir, &command));
    let listing = success(run(dir, &["ls", "batch.pvf", "etc/"]));
    assert_eq!(stdout(&listing).trim(), "etc/demo.txt");
    assert_eq!(fs::read(source).unwrap(), original);
}

#[test]
fn cli_search_filters_before_pagination_and_matches_documented_wildcards() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut pack = build_test_pack();
    for i in 0..2_001 {
        assert!(pack.upsert_file_by_path(&format!("a/match-{i:04}.txt"), b""));
    }
    assert!(pack.upsert_file_by_path("z/match.txt", b"entryA7-end"));
    assert!(pack.upsert_file_by_path("zzz/match.txt", b"entryAA-end"));
    pack.save(&dir.join("Script.pvf"), &AtomicU32::new(0))
        .unwrap();

    for options in [
        &["--prefix", "z/", "--ext", ".txt"][..],
        &["--offset", "2001"],
    ] {
        let mut args = vec![
            "search",
            "Script.pvf",
            "path",
            "match",
            "--limit=1",
            "--json",
        ];
        args.extend(options);
        let page = json(&success(run(dir, &args)));
        let hits = page.get("hits").unwrap().as_array().unwrap();
        assert_eq!(hits[0].get_str("path"), Some("z/match.txt"));
        if options[0] == "--prefix" {
            assert!(!page.get_bool("truncated", true));
            assert!(page.get("next_offset").is_none());
        } else {
            assert_eq!(
                page.get("next_offset").and_then(JsonValue::as_usize),
                Some(2002)
            );
        }
    }

    let help = success(run(dir, &["search", "--help"]));
    assert!(stdout(&help).contains("#（数字）"));
    let like = json(&success(run(
        dir,
        &[
            "search",
            "Script.pvf",
            "string",
            "entry?#*",
            "--like",
            "--json",
        ],
    )));
    let hits = like.get("hits").unwrap().as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].get_str("path"), Some("z/match.txt"));
    assert_eq!(
        run(dir, &["search", "Script.pvf", "number", "1.5"])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        run(
            dir,
            &["search", "Script.pvf", "path", "match", "--limit", "0"]
        )
        .status
        .code(),
        Some(1)
    );
    assert_eq!(
        run(
            dir,
            &["bookmarks", "Script.pvf", "[name]", "--keyword", "name"]
        )
        .status
        .code(),
        Some(1)
    );
}

#[test]
fn cli_section_preview_merges_nested_ranges_and_reports_the_actual_end() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut pack = build_test_pack();
    let text = "[outer]\r\n[inner]\n\t10\r\n[/inner]\n[/outer]\n";
    assert!(pack.upsert_file_by_path("etc/nested.txt", text.as_bytes()));
    pack.save(&dir.join("Script.pvf"), &AtomicU32::new(0))
        .unwrap();
    let read = |lines| {
        json(&success(run(
            dir,
            &[
                "read",
                "Script.pvf",
                "etc/nested.txt",
                "--section",
                "outer",
                "--section",
                "inner",
                "--max-lines",
                lines,
                "--json",
            ],
        )))
    };
    let full = read("5");
    assert_eq!(
        full.get_str("content"),
        Some("[outer]\n[inner]\n\t10\n[/inner]\n[/outer]")
    );
    assert!(!full.get_bool("truncated", true));
    let short = read("2");
    assert_eq!(short.get_str("content"), Some("[outer]\n[inner]"));
    assert_eq!(short.get("end_line").and_then(JsonValue::as_usize), Some(2));
    assert_eq!(
        short.get("returned_lines").and_then(JsonValue::as_usize),
        Some(2)
    );
    assert!(
        short
            .get_str("preview_hint")
            .unwrap()
            .contains("--start-line 3")
    );
    let cat = success(run(
        dir,
        &["cat", "Script.pvf", "etc/nested.txt", "--raw-links"],
    ));
    assert_eq!(cat.stdout, text.as_bytes());
}

#[test]
fn cli_text_edit_keeps_mixed_line_endings_and_reports_unmatched_patches() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut pack = build_test_pack();
    let path = "etc/mixed.txt";
    let before = b"unchanged\r\n[old]\n\t10\r\nlast\n";
    assert!(pack.upsert_file_by_path(path, before));
    pack.save(&dir.join("Script.pvf"), &AtomicU32::new(0))
        .unwrap();
    let write = |value| {
        run(
            dir,
            &[
                "edit",
                "Script.pvf",
                path,
                "--old",
                value,
                "--new",
                "[new]\n\t20",
                "-o",
                "edited.pvf",
                "--json",
                "--enc",
                "utf8",
            ],
        )
    };
    let fail = write("[old]\n 10");
    assert_eq!(fail.status.code(), Some(1));
    let report = json(&fail);
    assert!(!report.get_bool("passed", true));
    assert!(report.get_str("error").unwrap().contains("缩进/空白"));
    assert!(!dir.join("edited.pvf").exists());
    assert!(!fs::read_dir(dir).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".arad-forge-")
    }));

    success(write("[old]\r\n\t10"));
    let output = Source::open(&dir.join("edited.pvf"), EncodingChoice::Auto).unwrap();
    assert_eq!(
        output.read_file(path),
        b"unchanged\r\n[new]\n\t20\r\nlast\n"
    );
    let source = Source::open(&dir.join("Script.pvf"), EncodingChoice::Auto).unwrap();
    assert_eq!(source.read_file(path), before);
}

#[test]
fn cli_verify_signals_unsupported_formats() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("sprite.npk"),
        build_synthetic_npk(&[("sprite/test.img", b"")]),
    )
    .unwrap();
    let output = run(temp.path(), &["verify", "sprite.npk"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).contains("暂不支持全量校验"));
}

#[test]
fn cli_machine_output_identifies_verification_and_prints_one_error_per_failure() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir);
    let report = json(&success(run(
        dir,
        &["cli", "verify", "Script.pvf", "--json"],
    )));
    assert!(report.get_bool("ok", false) && report.get_bool("supported", false));
    assert_eq!(
        report.get("bad_count").and_then(JsonValue::as_usize),
        Some(0)
    );
    for (args, code) in [
        (
            &["read", "Script.pvf", SCRIPT, "missing.skl", "--json"][..],
            "partial_read",
        ),
        (&["verify", "missing.pvf", "--json"], "open_failed"),
        (
            &[
                "read",
                "Script.pvf",
                SCRIPT,
                "--compat",
                "--tokens",
                "--json",
            ],
            "invalid_arguments",
        ),
        (
            &["read", "Script.pvf", SCRIPT, "--tokens", "--json"],
            "command_failed",
        ),
        (
            &[
                "edit",
                "Script.pvf",
                SCRIPT,
                "--old",
                "missing",
                "--new",
                "demo",
                "--json",
            ],
            "preflight_failed",
        ),
        (
            &["edit", "Script.pvf", SCRIPT, "-o", "Script.pvf", "--json"],
            "output_exists",
        ),
    ] {
        let result = run(dir, args);
        assert_eq!(result.status.code(), Some(1), "{args:?}");
        assert_eq!(stdout(&result).lines().count(), 1, "{args:?}");
        let error = json(&result);
        assert!(!error.get_bool("ok", true), "{error:?}");
        assert_eq!(error.get_str("error_code"), Some(code), "{error:?}");
    }
    let bad_encoding = run(dir, &["mcp", "--pvf", "Script.pvf", "--enc", "typo"]);
    assert_eq!(bad_encoding.status.code(), Some(1));
}

#[test]
fn cli_roundtrip_publishes_only_a_verified_new_copy() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let input = fixture(dir);
    let original = fs::read(&input).unwrap();
    let copy = dir.join("copy.pvf");
    let roundtrip = || run(dir, &["roundtrip", "Script.pvf", "copy.pvf"]);
    fs::write(&copy, b"keep this output").unwrap();
    let refused = roundtrip();
    assert!(!refused.status.success());
    assert!(stderr(&refused).contains("已存在"), "{refused:?}");
    assert_eq!(fs::read(&copy).unwrap(), b"keep this output");
    assert!(
        !run(dir, &["roundtrip", "Script.pvf", "Script.pvf"])
            .status
            .success()
    );
    assert_eq!(fs::read(&input).unwrap(), original);
    fs::remove_file(&copy).unwrap();
    assert!(stdout(&success(roundtrip())).contains("mismatches=0"));
    assert_eq!(fs::read(&copy).unwrap(), original);
    fs::remove_file(&copy).unwrap();

    // A readable directory is not enough. Both copies would decrypt the same
    // damaged payload; the staged archive must still pass its own CRC checks.
    let Source::Classic(pack) = Source::open(&input, EncodingChoice::Auto).unwrap() else {
        unreachable!()
    };
    let offset = pack.get_file(SCRIPT).unwrap().offset as usize;
    drop(pack);
    let mut damaged = original;
    damaged[offset] ^= 1;
    fs::write(&input, &damaged).unwrap();
    let failed = roundtrip();
    assert!(!failed.status.success());
    assert!(stderr(&failed).contains("校验"), "{failed:?}");
    assert!(!copy.exists());
    assert_eq!(fs::read(&input).unwrap(), damaged);
    assert!(!fs::read_dir(dir).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".arad-forge-")
    }));
}

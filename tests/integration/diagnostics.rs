// SPDX-License-Identifier: GPL-3.0-only

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};

use arad_forge::core::archive::Source;
use arad_forge::core::text::{EncodingChoice, parse_json};
use arad_forge::service::jobs::{AppEvent, JobRunner};

use crate::fixtures::{build_synthetic_npk, drain_until_idle};

#[test]
fn cli_exports_mcp_runtime_diagnostics_without_touching_its_stdout() {
    let temp = tempfile::tempdir().unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_arad-forge"));
        command
            .env("APPDATA", temp.path())
            .env("XDG_CONFIG_HOME", temp.path());
        command
    };
    let report = temp.path().join("runtime.jsonl");
    let export = || {
        command()
            .args(["cli", "diagnostics"])
            .arg(&report)
            .output()
            .unwrap()
    };
    let journal = temp.path().join("arad-forge").join("diagnostics-v1");
    assert!(export().status.success());
    assert!(!journal.exists());
    assert_eq!(std::fs::read_to_string(&report).unwrap().lines().count(), 1);

    let mut mcp = command()
        .args(["mcp", "--port", "0"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    mcp.stdin.take().unwrap().write_all(
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"private-fixture-client\"}}}\n",
    ).unwrap();
    let output = mcp.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1);
    assert!(parse_json(stdout.trim()).unwrap().get("result").is_some());

    let current = journal.join("current.jsonl");
    let before_export = std::fs::read(&current).unwrap();
    let result = export();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(std::fs::read(&current).unwrap(), before_export);
    let jsonl = std::fs::read_to_string(&report).unwrap();
    assert!(!jsonl.contains("private-fixture-client"));
    let records: Vec<_> = jsonl
        .lines()
        .map(|line| parse_json(line).unwrap())
        .collect();
    let exchange = records
        .iter()
        .find(|row| row.get_str("event") == Some("mcp.exchange"))
        .unwrap();
    let fields = exchange.get("fields").unwrap();
    assert_eq!(fields.get_str("method"), Some("initialize"));
    assert_eq!(fields.get_str("delivery"), Some("written"));
    assert!(fields.get_bool("ok", false));
    assert!(!records[0].get_bool("has_gaps", true));
    assert!(
        records
            .iter()
            .any(|row| row.get_str("event") == Some("app.finished"))
    );
}

#[test]
fn background_verify_rejects_an_archive_poisoned_by_a_worker_panic() {
    let temp = tempfile::tempdir().unwrap();
    let archive = temp.path().join("test.npk");
    std::fs::write(&archive, build_synthetic_npk(&[("item.bin", b"test")])).unwrap();
    let source = Arc::new(RwLock::new(
        Source::open(&archive, EncodingChoice::Auto).unwrap(),
    ));
    assert!(
        std::panic::catch_unwind(|| {
            let _guard = source.write().unwrap();
            panic!("synthetic source panic");
        })
        .is_err()
    );

    let mut jobs = JobRunner::new();
    assert!(jobs.spawn_verify(source, || {}));
    assert!(matches!(
        drain_until_idle(&mut jobs).as_slice(),
        [AppEvent::BackgroundFailed {
            operation: "archive.verify",
            ..
        }]
    ));
    assert!(!jobs.is_busy());
}

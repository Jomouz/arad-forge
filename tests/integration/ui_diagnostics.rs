// SPDX-License-Identifier: GPL-3.0-only
//! End-to-end export from the menu, using CPUI's offscreen file-dialog input.

use std::time::{Duration, Instant};

use arad_forge::core::text::parse_json;
use arad_forge::service::UserPrefs;
use arad_forge::ui::AradForgeApp;
use cpui::{Context, FileDialogKind, Offscreen};

use crate::ui_cash_shop::{click, screenshot};

#[test]
fn offscreen_exports_sanitized_diagnostics_after_open_failure() {
    let temp = tempfile::tempdir().unwrap();
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    let private_path = "private-diagnostic-fixture.pvf";
    app.queue_initial_open(temp.path().join(private_path));
    let mut ctx = Context::new(app.current_cpui_theme());
    let mut target = Offscreen::new(960.0, 620.0, 1.0).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        ctx.frame(&mut target, &mut app);
        if !app.jobs.is_opening() {
            break;
        }
        assert!(Instant::now() < deadline, "open should fail promptly");
        std::thread::sleep(Duration::from_millis(5));
    }
    click(&mut ctx, &mut target, &mut app, "工具");
    ctx.frame(&mut target, &mut app);
    click(&mut ctx, &mut target, &mut app, "诊断日志…");
    ctx.frame(&mut target, &mut app);
    assert!(
        ctx.accessibility()
            .nodes
            .iter()
            .any(|(_, node)| { node.is_modal() && node.label() == Some("诊断日志") })
    );
    let report = temp.path().join("report.jsonl");
    // File-dialog requests are emitted in the frame where release triggers the button.
    let bounds = ctx
        .accessibility()
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some("导出诊断日志…"))
                .then(|| node.bounds())
                .flatten()
        })
        .expect("export button");
    ctx.input.pointer = Some((
        ((bounds.x0 + bounds.x1) / 2.0) as f32,
        ((bounds.y0 + bounds.y1) / 2.0) as f32,
    ));
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.down = false;
    ctx.input.released = true;
    let (dialog_id, dialog) = ctx
        .frame(&mut target, &mut app)
        .file_dialog
        .expect("save dialog request");
    assert!(matches!(dialog.kind, FileDialogKind::SaveFile));
    ctx.input.file_dialog = Some((dialog_id, vec![report.clone()]));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !report.is_file() {
        ctx.frame(&mut target, &mut app);
        assert!(Instant::now() < deadline, "export should finish promptly");
        std::thread::sleep(Duration::from_millis(5));
    }

    let text = std::fs::read_to_string(report).unwrap();
    assert!(!text.contains(private_path));
    let events: Vec<_> = text.lines().map(|line| parse_json(line).unwrap()).collect();
    assert_eq!(
        events[0].get("current").unwrap().get_str("status"),
        Some("not_read")
    );
    let started = events
        .iter()
        .find(|event| event.get_str("event") == Some("job.started"))
        .unwrap();
    let failed = events
        .iter()
        .find(|event| event.get_str("event") == Some("job.finished"))
        .unwrap();
    let start_fields = started.get("fields").unwrap();
    let fail_fields = failed.get("fields").unwrap();
    assert_eq!(start_fields.get("job_id"), fail_fields.get("job_id"));
    assert_eq!(fail_fields.get_str("stage"), Some("open_file"));
    assert_eq!(fail_fields.get_str("io_kind"), Some("not_found"));
    assert!(!fail_fields.get_bool("ok", true));
    assert!(
        events
            .iter()
            .any(|event| event.get_str("event") == Some("job.started")
                && event.get("fields").and_then(|fields| fields.get_str("job"))
                    == Some("diagnostics.export"))
    );
    if let Some(path) = std::env::var_os("ARAD_FORGE_TEST_DIAGNOSTICS_PNG") {
        // Use a fresh workbench so the failed-open toast cannot appear in the image.
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        let mut ctx = Context::new(app.current_cpui_theme());
        ctx.frame(&mut target, &mut app);
        click(&mut ctx, &mut target, &mut app, "工具");
        ctx.frame(&mut target, &mut app);
        click(&mut ctx, &mut target, &mut app, "诊断日志…");
        ctx.frame(&mut target, &mut app);
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(20));
            ctx.frame(&mut target, &mut app);
        }
        screenshot(&mut target, path);
    }
}

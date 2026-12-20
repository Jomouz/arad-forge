// SPDX-License-Identifier: GPL-3.0-only
//! Actual CPUI actions, including the native picker response and asynchronous completion.
use super::{Review, SCRIPT, ThemeId, build_test_pack};
use arad_forge::{
    core::{archive::Source, text::EncodingChoice},
    service::UserPrefs,
    ui::AradForgeApp,
};
use cpui::{App, Key, Shortcut, Window};
use std::{path::Path, sync::atomic::AtomicU32, time::Duration};

fn review(dir: &Path) -> Review<'_> {
    let mut r = Review::new(dir, ThemeId::ZedOneLight, (1280., 780., 1.));
    r.load_script();
    r
}

fn edit(r: &mut Review<'_>) {
    let text = r.app.editor.text();
    r.app
        .editor
        .replace_all_text(&text.replacen("1.5", "2.5", 1), 1);
    r.frame();
    r.shortcut("ctrl-s");
    r.frame();
    assert_eq!(r.app.session.history.cursor, 1);
    assert!(r.app.has_unsaved_archive_changes());
    assert!(!r.app.editor.is_dirty());
}

fn copy(r: &mut Review<'_>, dest: Option<&Path>) {
    r.ctx
        .input
        .push_shortcut(Shortcut::parse("ctrl-shift-s").unwrap());
    let id = r
        .ctx
        .frame(&mut r.target, &mut r.app)
        .file_dialog
        .expect("save picker")
        .0;
    r.ctx.input.file_dialog = Some((id, dest.into_iter().map(Path::to_owned).collect()));
    r.wait_for(Duration::from_secs(8), "save complete", |r| {
        !r.app.jobs.is_saving()
    });
}

#[test]
fn save_point_tracks_writes_not_cursor_or_bookmarks() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    edit(&mut r);
    copy(&mut r, None);
    assert!(r.app.has_unsaved_archive_changes());
    copy(&mut r, Some(&tmp.path().join("missing/invalid.pvf")));
    assert!(r.app.has_unsaved_archive_changes());
    assert!(r.app.saved_copy_path().is_none());
    let output = tmp.path().join("out.pvf");
    copy(&mut r, Some(&output));
    assert_eq!(r.app.saved_copy_path(), Some(output.as_path()));
    assert_eq!(
        Source::open(&output, EncodingChoice::Auto)
            .unwrap()
            .read_file(SCRIPT),
        r.app.session.selected_raw
    );
    assert!(!r.app.has_unsaved_archive_changes());
    assert!(r.app.close_requested(Window::MAIN));
    r.app.session.checkout_history(0).unwrap();
    assert!(r.app.has_unsaved_archive_changes());
    r.app.session.checkout_history(1).unwrap();
    assert!(!r.app.has_unsaved_archive_changes());
    r.app.session.checkout_history(0).unwrap();
    let branch = r.app.editor.text().replacen("2.5", "3.5", 1);
    r.app.session.apply_edit(&branch);
    assert_eq!(r.app.session.history.cursor, 1);
    assert!(r.app.has_unsaved_archive_changes());
}

#[test]
fn closing_or_reloading_needs_consent_and_does_not_mutate_encoding_on_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("source.pvf");
    build_test_pack().save(&file, &AtomicU32::new(0)).unwrap();
    let mut r = review(tmp.path());
    r.app
        .load_source_sync(Source::open(&file, EncodingChoice::Auto).unwrap());
    r.app.select_file(SCRIPT);
    r.frame();
    r.click(&r.app.session.detected_encoding_label.clone());
    r.click("CN · GBK");
    edit(&mut r);
    let forced = r.app.session.encoding_idx;
    assert_ne!(forced, 0);
    r.click(&r.app.session.detected_encoding_label.clone());
    r.click("自动");
    r.until("切换编码前要保存吗？");
    r.click("取消");
    assert_eq!(r.app.session.encoding_idx, forced);
    assert!(!r.app.jobs.is_opening());
    r.click("文件");
    r.click("关闭封包");
    r.until("关闭封包前要保存吗？");
    assert!(r.app.editor.text().contains("2.5"));
    r.click("取消");
    assert!(!r.app.close_requested(Window::MAIN));
    r.until("退出前要保存修改吗？");
    r.click("取消");
    assert_eq!(r.app.session.history.cursor, 1);
    r.click("文件");
    r.click("关闭封包");
    r.until("关闭封包前要保存吗？");
    r.click("不保存");
    assert!(!r.app.session.is_open());
}

#[test]
fn palette_navigates_only_matching_documents_and_restores_no_drafts() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("source.pvf");
    build_test_pack().save(&file, &AtomicU32::new(0)).unwrap();
    let mut r = review(tmp.path());
    r.app.prefs.record_recent(file.to_str().unwrap());
    r.app
        .load_source_sync(Source::open(&file, EncodingChoice::Auto).unwrap());
    r.app.select_file("string/swordman.str");
    r.frame();
    r.shortcut("ctrl-p");
    r.until("快速检索");
    let tree = r.ctx.accessibility();
    let query = tree
        .nodes
        .iter()
        .find_map(|(id, node)| (node.label() == Some("快速检索")).then_some(*id))
        .unwrap();
    assert_eq!(tree.focus, query);
    r.key(Key::Tab);
    r.frame();
    assert_ne!(r.ctx.accessibility().focus, query);
    r.shortcut("shift-tab");
    assert_eq!(r.ctx.accessibility().focus, query);
    r.escape();
    assert!(!r.has("快速检索"));
    r.shortcut("ctrl-p");
    r.until("快速检索");
    assert_eq!(r.ctx.accessibility().focus, query);
    r.type_text("GhoSkl");
    r.until(SCRIPT);
    r.key(Key::Enter);
    r.frame();
    assert_eq!(r.app.session.selected_path.as_deref(), Some(SCRIPT));
    r.shortcut("ctrl-shift-p");
    r.until("快速检索");
    r.type_text("专注");
    r.key(Key::Enter);
    r.frame();
    assert!(!r.app.show_left && !r.app.show_right);
    r.app.editor.goto_line(4);
    assert!(r.app.close_requested(Window::MAIN));
    let prefs = r.app.prefs.serialize();
    assert!(!prefs.contains("[cool time]"));
    let mut next = AradForgeApp::with_prefs(UserPrefs::parse(&prefs));
    next.load_source_sync(Source::open(&file, EncodingChoice::Auto).unwrap());
    assert_eq!(next.session.open_tabs.len(), 2);
    assert_eq!(next.session.selected_path.as_deref(), Some(SCRIPT));
    assert_eq!(next.editor.caret().line, 4);
    assert!(!next.editor.is_dirty());
    assert!(!next.show_right && !next.show_left);
}

#[test]
fn quick_open_accepts_partial_item_ids_and_palette_obeys_document_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = Review::new(tmp.path(), ThemeId::ZedOneLight, (1280., 780., 1.));
    r.app.load_source_sync(super::super::game_data::fixture());
    r.frame();
    r.shortcut("ctrl-p");
    r.until("快速检索");
    r.type_text("10");
    r.until("101 · Sword  —  equipment/character/weapon/sword.equ");
    r.until("102 · Blade  —  equipment/character/weapon/blade.equ");
    r.key(Key::Enter);
    r.frame();
    let path = r.app.session.selected_path.clone().unwrap();
    assert!(path.ends_with(".equ"));
    let original = r.app.editor.text();
    r.shortcut("ctrl-shift-p");
    r.until("快速检索");
    r.type_text("复制当前行");
    r.until("复制当前行 · Ctrl+D");
    r.key(Key::Enter);
    r.frame();
    assert_ne!(r.app.editor.text(), original);
    assert!(r.app.editor.is_dirty());
    r.app.active_tab = 1;
    r.frame();
    r.shortcut("ctrl-shift-p");
    r.until("快速检索");
    r.type_text("复制当前行");
    r.until("没有匹配项");
    assert!(!r.has("复制当前行 · Ctrl+D"));
}

#[test]
fn hex_shortcuts_do_not_cross_document_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    let other = "string/swordman.str";
    r.app.select_file(other);
    let original = r.app.editor.text();
    r.app.select_file(SCRIPT);
    r.app.active_tab = 1;
    r.frame();
    for command in ["ctrl-d", "ctrl-shift-k", "alt-down", "ctrl-/"] {
        r.shortcut(command);
    }
    r.app.select_file(other);
    r.frame();
    r.frame();
    assert_eq!(r.app.editor.text(), original);
    assert!(!r.app.editor.is_dirty());
}

fn choose(r: &mut Review<'_>, label: &str, dest: Option<&Path>) {
    r.frame();
    let rect = r
        .ctx
        .accessibility()
        .nodes
        .iter()
        .find_map(|(_, node)| {
            (node.label() == Some(label))
                .then(|| node.bounds())
                .flatten()
        })
        .expect("picker control");
    r.ctx.input.pointer = Some((
        ((rect.x0 + rect.x1) * 0.5) as f32,
        ((rect.y0 + rect.y1) * 0.5) as f32,
    ));
    r.frame();
    r.ctx.input.pressed = true;
    r.ctx.input.down = true;
    r.frame();
    r.ctx.input.down = false;
    r.ctx.input.released = true;
    let id = r
        .ctx
        .frame(&mut r.target, &mut r.app)
        .file_dialog
        .expect("picker")
        .0;
    r.ctx.input.file_dialog = Some((id, dest.into_iter().map(Path::to_owned).collect()));
    r.frame();
}

#[test]
fn save_before_close_resumes_only_after_success_and_same_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    edit(&mut r);
    let output = tmp.path().join("copy.pvf");
    for dest in [
        None,
        Some(tmp.path().join("bad/absent.pvf")),
        Some(output.clone()),
    ] {
        r.click("文件");
        r.click("关闭封包");
        r.until("关闭封包前要保存吗？");
        choose(&mut r, "另存为…", dest.as_deref());
        r.wait_for(Duration::from_secs(8), "save complete", |r| {
            !r.app.jobs.is_saving()
        });
        if dest.as_ref() != Some(&output) {
            assert!(r.app.has_unsaved_archive_changes());
            assert!(r.app.editor.text().contains("2.5"));
        }
    }
    assert!(output.is_file());
    assert!(!r.app.session.is_open());
}

#[test]
fn text_draft_can_be_applied_and_saved_from_the_close_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    let text = r
        .app
        .editor
        .text()
        .replace("skill_name_ghostslash", "new_saved_name");
    r.app.editor.replace_all_text(&text, 1);
    r.frame();
    r.click("文件");
    r.click("关闭封包");
    r.until("关闭封包前要保存吗？");
    choose(&mut r, "另存为…", None);
    assert!(r.app.editor.is_dirty());
    assert_eq!(r.app.session.history.cursor, 0);

    r.click("文件");
    r.click("关闭封包");
    r.until("关闭封包前要保存吗？");
    let output = tmp.path().join("out.pvf");
    choose(&mut r, "另存为…", Some(&output));
    r.wait_for(Duration::from_secs(8), "save complete", |r| {
        !r.app.jobs.is_saving()
    });
    assert!(!r.app.session.is_open());
    let Source::Classic(pack) = Source::open(&output, EncodingChoice::Auto).unwrap() else {
        panic!("expected classic PVF");
    };
    assert!(pack.strtable.get_index("new_saved_name").is_some());
}

#[test]
fn replacing_a_copy_backs_up_the_exact_previous_bytes_and_keeps_history() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    let text = r
        .app
        .editor
        .text()
        .replace("skill_name_ghostslash", "saved_new_string");
    r.app.editor.replace_all_text(&text, 1);
    r.frame();
    let original = tmp.path().join("out.pvf");
    build_test_pack()
        .save(&original, &AtomicU32::new(0))
        .unwrap();
    let previous = std::fs::read(&original).unwrap();
    copy(&mut r, Some(&original));
    r.until("替换已有文件？");
    assert_eq!(std::fs::read(&original).unwrap(), previous);
    r.click("备份并替换");
    r.wait_for(Duration::from_secs(8), "save complete", |r| {
        !r.app.jobs.is_saving()
    });
    assert_eq!(r.app.saved_copy_path(), Some(original.as_path()));
    let backups: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "bak"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read(&backups[0]).unwrap(), previous);
    assert_ne!(std::fs::read(original).unwrap(), previous);
    r.app.session.checkout_history(0).unwrap();
    r.app.session.checkout_history(1).unwrap();
    assert!(!r.app.has_unsaved_archive_changes());
}

#[test]
fn import_rechecks_local_changes_without_losing_the_editor_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    let draft = r.app.editor.text().replacen("1.5", "9.5", 1);
    r.app.editor.replace_all_text(&draft, 1);
    let input = tmp.path().join("notes.json");
    let mut incoming = r.app.session.annotations.clone();
    incoming.set_file_note(SCRIPT, "incoming");
    std::fs::write(&input, incoming.to_json_string()).unwrap();
    r.shortcut("ctrl-,");
    r.until("导入 JSON");
    choose(&mut r, "导入 JSON", Some(&input));
    r.until("合并导入预览");
    r.app
        .session
        .annotations
        .set_file_note(SCRIPT, "edited after preview");
    r.click("确认合并");
    assert_eq!(
        r.app.session.annotations.custom_file_note(SCRIPT),
        Some("edited after preview")
    );
    assert!(r.app.editor.is_dirty());
    assert_eq!(r.app.editor.text(), draft);
}

#[test]
fn import_previews_a_snapshot_and_never_rereads_on_confirmation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    let input = tmp.path().join("notes.json");
    let mut incoming = r.app.session.annotations.clone();
    incoming.set_file_note(SCRIPT, "custom note");
    std::fs::write(&input, incoming.to_json_string()).unwrap();
    r.shortcut("ctrl-,");
    r.until("导入 JSON");
    choose(&mut r, "导入 JSON", Some(&input));
    r.until("合并导入预览");
    assert!(r.app.session.annotations.file_notes.is_empty());
    std::fs::write(&input, "invalid").unwrap();
    r.click("确认合并");
    assert_eq!(
        r.app.session.annotations.custom_file_note(SCRIPT),
        Some("custom note")
    );
}

#[test]
#[ignore = "requires a real PVF, image packs and local screenshot output directory"]
fn profile_visual_search_input_frames() {
    use std::time::Instant;
    fn measure(r: &mut Review<'_>, label: &str) {
        r.click(label);
        for _ in 0..5 {
            r.frame();
        }
        let mut changed = vec![];
        let mut idle = vec![];
        for i in 0..44 {
            let q = if i % 2 == 0 { "swo" } else { "swor" };
            r.key(Key::SelectAll);
            let t = Instant::now();
            r.type_text(q);
            let elapsed = t.elapsed().as_micros();
            assert!(r.has(q), "query not active: {label}");
            let t = Instant::now();
            r.frame();
            let baseline = t.elapsed().as_micros();
            if i >= 4 {
                changed.push(elapsed);
                idle.push(baseline);
            }
        }
        for (mode, mut v) in [("changed", changed), ("same", idle)] {
            v.sort();
            eprintln!(
                "{label} {mode} n={} median_us={} p95_us={} max_us={}",
                v.len(),
                (v[19] + v[20]) / 2,
                v[37],
                v[39]
            );
        }
    }
    super::run_client_review(|r, _, _| {
        r.click("可视化");
        r.wait_for(Duration::from_secs(55), "NPC", |r| {
            r.has("打开源脚本") && !r.has("正在读取条目…")
        });
        r.click("世界掉落");
        r.wait_for(Duration::from_secs(55), "drop", |r| {
            r.has("掉落详情") && !r.has("正在读取掉落表…")
        });
        r.resize_client(true);
        r.capture("world-drop-large", &["掉落详情"]);
        r.resize_client(false);
        measure(r, "筛选掉落物品");
        r.click("物品图鉴");
        r.until("物品类型");
        measure(r, "搜索物品名称、ID 或路径");
        r.click("商城");
        r.frame();
        if !r.has("新增商品") && r.has("newcashshop_nexon.etc") {
            r.click("newcashshop_nexon.etc");
            r.frame();
        }
        if !r.has("新增商品") {
            r.click("商城分类");
            let category = r
                .ctx
                .accessibility()
                .nodes
                .iter()
                .find_map(|(_, n)| {
                    [n.label(), n.value()]
                        .into_iter()
                        .flatten()
                        .find(|s| s.contains(" · item (") && !s.ends_with("(0)"))
                        .map(str::to_owned)
                })
                .unwrap();
            r.click(&category);
        }
        r.until("新增商品");
        r.capture("cash-bench", &["搜索商城商品"]);
        measure(r, "搜索商城商品");
    });
}

#[test]
#[ignore = "requires a real segmented protected PVF, image packs and screenshot output"]
fn profile_protected_save_input_frames() {
    use std::time::Instant;

    super::run_client_review(|r, script, other| {
        let source = r.app.session.source_clone().unwrap();
        assert!(matches!(&*source.read().unwrap(), Source::Protected(_)));
        let dir = tempfile::tempdir_in(r.output).unwrap();
        let output = dir.path().join("saved.pvf");
        r.app
            .session
            .create_tree_file("arad_forge_test/ui.bin", Some(vec![1, 2, 3]), None, &[])
            .unwrap();
        r.app.select_file(script);
        r.frame();

        r.ctx
            .input
            .push_shortcut(Shortcut::parse("ctrl-shift-s").unwrap());
        let picker = r
            .ctx
            .frame(&mut r.target, &mut r.app)
            .file_dialog
            .unwrap()
            .0;
        r.ctx.input.file_dialog = Some((picker, vec![output.clone()]));
        r.frame();
        assert!(r.app.jobs.is_saving());
        let started = Instant::now();
        r.app.select_file(other);
        r.frame();
        assert_eq!(r.app.session.selected_path.as_deref(), Some(other));
        assert!(!r.app.session.selected_raw.is_empty());
        let filename = other.rsplit('/').next().unwrap();
        r.click("Hex");
        let hex_offset =
            "OFFSET    00 01 02 03 04 05 06 07  08 09 0A 0B 0C 0D 0E 0F  |ASCII           |";
        r.capture("protected-save-hex", &[filename, hex_offset]);
        assert!(
            r.app.jobs.is_saving(),
            "input frame waited for the save to finish"
        );
        assert!(
            source.try_read().is_ok(),
            "saving holds the archive write lock"
        );

        let mut frames = Vec::new();
        while r.app.jobs.is_saving() {
            assert!(
                started.elapsed() < Duration::from_secs(180),
                "save timed out"
            );
            let frame = Instant::now();
            r.frame();
            frames.push(frame.elapsed().as_micros());
            std::thread::sleep(Duration::from_millis(33));
        }
        assert!(output.is_file());
        assert!(!r.app.has_unsaved_archive_changes());
        frames.sort_unstable();
        eprintln!(
            "protected save {:.2}s, frames n={} median_us={} p95_us={} max_us={}",
            started.elapsed().as_secs_f64(),
            frames.len(),
            frames[frames.len() / 2],
            frames[frames.len() * 95 / 100],
            frames.last().unwrap(),
        );
    });
}

#[test]
#[ignore = "requires ARAD_FORGE_REVIEW_PVF and a private ARAD_FORGE_UI_REVIEW_OUTPUT"]
fn real_pvf_batch_save_and_readback() {
    use arad_forge::{
        core::archive::{
            DecompileMode, Rendered,
            protected::{ProtectedArchive, find_sibling_client},
        },
        service::{BatchFileEdit, session::FileOpKind},
    };
    use std::{path::PathBuf, time::Instant};

    let input = PathBuf::from(std::env::var_os("ARAD_FORGE_REVIEW_PVF").unwrap());
    let output = PathBuf::from(std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").unwrap());
    std::fs::create_dir_all(&output).unwrap();
    let temp = tempfile::tempdir_in(&output).unwrap();
    let destination = temp.path().join("review.pvf");
    let started = Instant::now();
    let source = Source::open(&input, EncodingChoice::Auto).unwrap();
    let parsed = started.elapsed();
    let kind = source.kind_label();
    let entries = source.file_count();
    let protected = matches!(source, Source::Protected(_));
    let paths = source.paths();
    let real_entry = paths.iter().filter(|p| p.ends_with(".skl")).find(|p| {
        matches!(source.render(p, DecompileMode::Compatible, false), Rendered::Script { ref text, .. } | Rendered::Text { ref text, .. } if !text.is_empty())
    }).expect("readable real skill");
    let original = source.read_file(real_entry);
    let [first, second] = [
        "arad_forge_review/probe_a.txt",
        "arad_forge_review/probe_b.txt",
    ];
    assert!(
        source.can_edit_tree()
            && source.entry_size(first).is_none()
            && source.entry_size(second).is_none()
    );
    let mut review = Review::new(&output, ThemeId::ZedOneLight, (960.0, 620.0, 1.25));
    let install_started = Instant::now();
    review.app.load_source_sync(source);
    let installed = install_started.elapsed();
    review.app.select_file(real_entry);
    review.capture("real-text", &["文件编辑器"]);
    let edit_started = Instant::now();
    let creates = [first, second].map(|path| BatchFileEdit {
        op: FileOpKind::Create { clone_from: None },
        path: path.into(),
        content: Some("arad forge review\n".into()),
        edits: Vec::new(),
    });
    let session = &mut review.app.session;
    session
        .apply_ai_batch_edits(&creates, false, "real PVF readback")
        .unwrap();
    session.checkout_history(0).unwrap();
    assert!(!session.is_existing_entry(first) && !session.is_existing_entry(second));
    session.checkout_history(2).unwrap();
    let shared = session.source_clone().unwrap();
    let expected = shared.read().unwrap().read_file(first);
    assert!(!expected.is_empty());
    let edited = edit_started.elapsed();

    review
        .ctx
        .input
        .push_shortcut(Shortcut::parse("ctrl-shift-s").unwrap());
    let picker = review
        .ctx
        .frame(&mut review.target, &mut review.app)
        .file_dialog
        .unwrap()
        .0;
    review.ctx.input.file_dialog = Some((picker, vec![destination.clone()]));
    let save_started = Instant::now();
    review.frame();
    let mut frames = Vec::new();
    while review.app.jobs.is_saving() {
        assert!(
            save_started.elapsed() < Duration::from_secs(240),
            "save timed out"
        );
        let frame = Instant::now();
        review.frame();
        frames.push(frame.elapsed().as_micros());
        std::thread::sleep(Duration::from_millis(16));
    }
    let saved = save_started.elapsed();
    assert_eq!(review.app.saved_copy_path(), Some(destination.as_path()));
    let readback = Instant::now();
    let reopened = if protected {
        let client = find_sibling_client(&input).unwrap();
        let sk = input.with_file_name("sk.dat");
        Source::Protected(ProtectedArchive::open(&destination, &client, &sk).unwrap())
    } else {
        Source::open(&destination, EncodingChoice::Auto).unwrap()
    };
    assert_eq!(reopened.file_count(), entries + 2);
    assert_eq!(reopened.read_file(first), expected);
    assert_eq!(reopened.read_file(second), expected);
    assert_eq!(reopened.read_file(real_entry), original);
    assert!(!review.app.has_unsaved_archive_changes());
    frames.sort_unstable();
    eprintln!(
        "REAL_SAVE format={kind} entries={entries} parse_ms={} install_ms={} edit_undo_redo_ms={} save_ms={} reopen_ms={} frame_count={} frame_p95_us={}",
        parsed.as_millis(),
        installed.as_millis(),
        edited.as_millis(),
        saved.as_millis(),
        readback.elapsed().as_millis(),
        frames.len(),
        frames.get(frames.len() * 95 / 100).unwrap_or(&0),
    );
}

#[test]
fn editor_change_while_choosing_a_destination_invalidates_the_request() {
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    edit(&mut r);
    let dest = tmp.path().join("superseded.pvf");
    r.ctx
        .input
        .push_shortcut(Shortcut::parse("ctrl-shift-s").unwrap());
    let id = r
        .ctx
        .frame(&mut r.target, &mut r.app)
        .file_dialog
        .unwrap()
        .0;
    r.app.editor.replace_all_text("newer draft", 2);
    r.ctx.input.file_dialog = Some((id, vec![dest.clone()]));
    r.frame();
    r.frame();
    assert!(!r.app.jobs.is_saving());
    assert!(!dest.exists());
    assert!(r.app.saved_copy_path().is_none());
    assert!(r.app.has_unsaved_archive_changes());
    assert_eq!(r.app.editor.text(), "newer draft");
}

#[test]
fn bookmarks_do_not_indicate_an_unsaved_pvf() {
    use arad_forge::service::{HistoryActor, HistoryKind, NewHistoryStep, StepMutation};
    let tmp = tempfile::tempdir().unwrap();
    let mut r = review(tmp.path());
    r.app.session.history.push_entry(NewHistoryStep {
        path: "annotations.json".into(),
        kind: HistoryKind::BookmarkEdit,
        actor: HistoryActor::Ai,
        summary: "annotation".into(),
        note: None,
        line0: 0,
        mutation: StepMutation::Annotations {
            before_json: "{}".into(),
            after_json: "{}".into(),
        },
    });
    assert!(!r.app.has_unsaved_archive_changes());
    assert!(r.app.close_requested(Window::MAIN));
}

// SPDX-License-Identifier: GPL-3.0-only
//! Headless end-to-end tests for the Tauri-style `service` layer (`WorkspaceSession`, `JobRunner`,
//! `EditHistory`, `UserPrefs`, and JSON annotations), running completely without any GUI toolkit.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use arad_forge::core::archive::Source;
use arad_forge::core::catalog::{AnnotationProfile, FileNoteSource};
use arad_forge::core::text::{EncodingChoice, TextEncoding};
use arad_forge::service::{
    AppEvent, CheckOutcome, CheckoutAction, EditHistory, EditOutcome, HistoryKind, JobRunner,
    UserPrefs, WorkspaceSession, summarize_text_diff,
};

use crate::fixtures::{build_test_pack, drain_until_idle};

#[test]
fn annotation_values_follow_each_live_occurrence_and_preserve_overrides() {
    use arad_forge::core::catalog::TagStore;
    use arad_forge::core::script::{structure::analyze, syntax::line_string_states};
    let mut session = WorkspaceSession::new_ephemeral();
    session.tag_store = TagStore::from_tsv(include_str!("../../assets/tag_comments.tsv"));
    session.selected_path = Some("equipment/character/common/amulet/test.equ".into());
    session.annotations.right.prefer_native_comments = false;
    let text = "[equipment type] `[amulet]` 16\n[equipment type]\n// 类型写在下一行\n`[wrist]` 16\n[equipment type] `[ring]` 16\n[equipment type] `[title name]` 16\n[equipment type] `[unknown]` 16\n[equipment type]\n[rarity] 2\n[equipment type] 16\n[equipment type] `unfinished\n[amulet]`";
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let doc = analyze(&lines, &line_string_states(&lines));
    let sections: Vec<_> = doc
        .sections
        .iter()
        .filter(|s| s.norm == "equipment type")
        .collect();
    for (sec, expected) in sections.iter().zip([
        "项链",
        "手镯",
        "戒指",
        "称号",
        "装备类型",
        "装备类型",
        "装备类型",
        "装备类型",
    ]) {
        assert_eq!(
            session.resolve_section_summary(sec, &lines, 80).as_deref(),
            Some(expected)
        );
        let hover = session.describe_tag_hover(
            "[equipment type]",
            &sec.norm,
            sec.line,
            &sec.col,
            &doc.sections,
            &lines,
        );
        assert_eq!(hover.lines[0].0, format!("当前字段：{expected}"));
    }
    assert_eq!(sections.len(), 8);
    lines[0] = "[equipment type] `[ring]` 16".into();
    assert_eq!(
        session
            .resolve_section_summary(sections[0], &lines, 80)
            .as_deref(),
        Some("戒指")
    );
    // An explicit custom annotation is still authoritative.
    session
        .tag_store
        .sync_user_rules(&[arad_forge::core::catalog::UserTagRule::normalized(
            "equipment type",
            "*",
            Some("equ"),
            "自定义分类",
        )
        .unwrap()]);
    assert_eq!(
        session
            .resolve_section_summary(sections[0], &lines, 80)
            .as_deref(),
        Some("自定义分类")
    );
    let hover = session.describe_tag_hover(
        "[equipment type]",
        &sections[0].norm,
        sections[0].line,
        &sections[0].col,
        &doc.sections,
        &lines,
    );
    assert_eq!(hover.lines[0].0, "当前字段：自定义分类");
    assert!(!hover.lines.iter().any(|(line, _)| line == "自定义分类"));
    assert_eq!(hover.copy_text.as_deref(), Some("自定义分类"));
}

#[test]
fn room_hover_shows_the_heading_once_and_copies_the_complete_legend() {
    use arad_forge::core::script::{structure::analyze, syntax::line_string_states};
    let mut session = WorkspaceSession::new_ephemeral();
    session.tag_store = arad_forge::core::catalog::TagStore::from_tsv(include_str!(
        "../../assets/tag_comments.tsv"
    ));
    session.selected_path = Some("map/example.map".into());
    let lines = vec!["[greed] `JJ JJ`".to_owned()];
    let doc = analyze(&lines, &line_string_states(&lines));
    let hover = session.describe_tag_hover(
        "[greed]",
        "greed",
        0,
        &doc.sections[0].col,
        &doc.sections,
        &lines,
    );
    assert_eq!(hover.lines[0].0, "当前字段：房间出入口方向码");
    assert!(
        !hover.lines[1..]
            .iter()
            .any(|(s, _)| s.contains("房间出入口方向码"))
    );
    assert!(hover.lines.iter().any(|(s, _)| s.contains("JJ 右下")));
    let copied = hover.copy_text.unwrap();
    assert!(copied.starts_with("房间出入口方向码\n"));
    assert!(copied.contains("PP 四向"));
}

#[test]
fn annotation_field_descriptions_respect_quest_and_equipment_context() {
    use arad_forge::core::catalog::TagStore;
    use arad_forge::core::script::{structure::analyze, syntax::line_string_states};
    let mut session = WorkspaceSession::new_ephemeral();
    session.tag_store = TagStore::from_tsv(include_str!("../../assets/tag_comments.tsv"));
    for (path, text, expected) in [
        ("quest/sample.qst", "[grade] `[daily]`", "每日"),
        ("quest/sample.qst", "[grade] `[epic]`", "主线"),
        (
            "equipment/sample.equ",
            "[grade] 50",
            "在装备、物品中，代表掉落等级。",
        ),
        (
            "equipment/sample.equ",
            "[sub type] 0",
            "装备子类型（含义取决于装备类型）",
        ),
        ("equipment/sample.equ", "[attach type] `[free]`", "不限制"),
        ("skill/sample.skl", "[type] `[passive]`", "被动技能"),
        (
            "equipment/avatar.equ",
            "[equipment type] `[breast avatar]` 16",
            "胸部装扮",
        ),
        (
            "equipment/avatar.equ",
            "[equipment type] `[hair avatar]` 16",
            "头发装扮",
        ),
        (
            "equipment/avatar.equ",
            "[equipment type] `[coat avatar]` 16",
            "上衣装扮",
        ),
    ] {
        session.selected_path = Some(path.into());
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let doc = analyze(&lines, &line_string_states(&lines));
        assert_eq!(
            session
                .resolve_section_summary(&doc.sections[0], &lines, 80)
                .as_deref(),
            Some(expected),
            "{path}: {text}"
        );
    }
    assert!(
        session
            .tag_store
            .resolve_single_for_path(Some("equipment/sample.equ"), "test", "rarity", vec![])
            .primary_comment()
            .unwrap()
            .starts_with("稀有度")
    );
    for (tag, expected) in [
        ("thief", "暗夜使者（职业）"),
        ("breast avatar", "胸部装扮"),
        ("coat avatar", "上衣装扮"),
        ("face rare avatar", "稀有脸部装扮"),
    ] {
        let entry = session
            .tag_store
            .resolve_single_for_path(None, "test", tag, vec![]);
        assert_eq!(
            arad_forge::core::catalog::clean_bookmark_summary(entry.primary_comment().unwrap(), 80)
                .as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn headless_session_lifecycle_jobs_edit_check_and_navigation() {
    let mut pack = build_test_pack();
    let tmp_in = std::env::temp_dir().join("arad-forge-service-e2e-in.pvf");
    let tmp_out = std::env::temp_dir().join("arad-forge-service-e2e-out.pvf");
    let prog = AtomicU32::new(0);
    pack.save(&tmp_in, &prog).expect("write test pvf");

    let mut session = WorkspaceSession::new_ephemeral();
    let mut jobs = JobRunner::new();
    let woke = Arc::new(AtomicBool::new(false));
    let woke_c = Arc::clone(&woke);

    assert!(jobs.spawn_open(
        tmp_in.clone(),
        EncodingChoice::Fixed(TextEncoding::UTF8),
        move || woke_c.store(true, Ordering::Relaxed),
    ));

    let events = drain_until_idle(&mut jobs);
    assert!(woke.load(Ordering::Relaxed));
    assert_eq!(events.len(), 1);
    for ev in events {
        assert!(session.apply_event(ev).is_some());
    }
    assert!(session.is_open());
    assert!(session.source_can_edit);

    let doc = session
        .select_file("skill/swordman/ghostslash.skl")
        .expect("script loaded");
    assert!(!doc.read_only);
    assert!(doc.text.contains("[name]"));
    assert!(!session.selected_tags.is_empty());

    assert!(matches!(
        session.syntax_check(&doc.text),
        CheckOutcome::Passed { .. }
    ));

    let completions = session.complete_tags("na", &["name".into()]);
    assert!(completions.iter().any(|(t, _)| t == "name"));

    let edited = format!("{}\n", doc.text.trim_end());
    match session.apply_edit(&edited) {
        EditOutcome::Applied { reloaded, .. } => assert!(reloaded.is_some()),
        _ => panic!("expected EditOutcome::Applied"),
    }

    let src_arc = session.source_clone().unwrap();
    assert!(jobs.spawn_verify(Arc::clone(&src_arc), || {}));
    for ev in drain_until_idle(&mut jobs) {
        let toast = session.apply_event(ev);
        assert!(toast.as_deref().unwrap_or("").contains("ok"));
    }

    session.search_kind_idx = 3; // Path
    session.search_text = "ghostslash".into();
    let req = session.build_search_request().unwrap();
    assert!(jobs.spawn_search(Arc::clone(&src_arc), req, || {}));
    for ev in drain_until_idle(&mut jobs) {
        session.apply_event(ev);
    }
    assert!(
        session
            .search_result
            .as_ref()
            .is_some_and(|r| r.request.keyword == "ghostslash" && !r.outcome.hits.is_empty())
    );

    assert!(jobs.spawn_save(Arc::clone(&src_arc), tmp_out.clone(), || {}));
    for ev in drain_until_idle(&mut jobs) {
        assert!(session.apply_event(ev).is_some());
    }
    assert!(tmp_out.is_file());

    let request = session.build_search_request().unwrap();
    assert!(jobs.spawn_search(src_arc, request, || {}));
    let stale_results = drain_until_idle(&mut jobs);
    assert!(matches!(
        stale_results.as_slice(),
        [AppEvent::SearchFinished(_)]
    ));

    session.close();
    assert!(!session.is_open());
    let _ = std::fs::remove_file(&tmp_in);
    let _ = std::fs::remove_file(&tmp_out);

    session.load_source_sync(Source::Classic(build_test_pack()));
    for event in stale_results {
        session.apply_event(event);
    }
    assert!(session.search_result.is_none());
    let doc0 = session
        .select_file("skill/swordman/ghostslash.skl")
        .expect("load skl");
    let orig_text = doc0.text;
    assert_eq!(session.open_tabs.len(), 1);

    let _ = session.navigate_push(3, "stringtable.bin");
    assert_eq!(session.open_tabs.len(), 2);
    assert_eq!(session.selected_path.as_deref(), Some("stringtable.bin"));

    session.expand_ancestors("skill/swordman/ghostslash.skl");
    assert!(session.expanded.contains("skill"));
    assert!(session.expanded.contains("skill/swordman"));
    session.collapse_all_dirs();
    assert!(session.expanded.is_empty());

    let _ = session.close_tab("stringtable.bin");
    assert_eq!(session.open_tabs.len(), 1);
    assert_eq!(
        session.selected_path.as_deref(),
        Some("skill/swordman/ghostslash.skl")
    );

    let v1 = orig_text.replacen("\t1.5", "\t2.5", 1);
    assert_ne!(v1, orig_text);
    let after_v1 = match session.apply_edit(&v1) {
        EditOutcome::Applied { reloaded, .. } => reloaded.unwrap().text,
        _ => panic!("expected EditOutcome::Applied for v1"),
    };
    let v2 = after_v1.replacen("\t2.5", "\t9.5", 1);
    assert!(matches!(
        session.apply_edit(&v2),
        EditOutcome::Applied { .. }
    ));
    assert_eq!(session.history.steps.len(), 2);
    assert_eq!(session.history.cursor, 2);
    assert!(session.history.steps[0].summary.contains("1.5 → 2.5"));
    assert!(session.history.steps[1].summary.contains("2.5 → 9.5"));

    let (_, reloaded1) = session.checkout_history(1).expect("checkout step 1");
    assert!(reloaded1.unwrap().text.contains("2.5"));
    assert_eq!(session.history.cursor, 1);

    let (_, reloaded0) = session.checkout_history(0).expect("checkout step 0");
    assert_eq!(reloaded0.unwrap().text, orig_text);
    assert_eq!(session.history.cursor, 0);

    let (_, reloaded2) = session.checkout_history(2).expect("checkout step 2");
    assert!(reloaded2.unwrap().text.contains("9.5"));
    assert_eq!(session.history.cursor, 2);
}

#[test]
fn classic_raw_import_cannot_be_silently_replaced_by_pending_strings() {
    let dir = tempfile::tempdir().unwrap();
    let path = "stringtable.bin";
    let raw = dir.path().join(path);
    let mut pack = build_test_pack();
    let before = pack.file_data_by_path(path).unwrap().into_owned();
    std::fs::write(&raw, &before).unwrap();
    pack.strtable.add("pending");
    let expected = pack.strtable.create_string_table();
    let mut session = WorkspaceSession::for_cli(Source::Classic(pack), false);
    session.select_file(path).unwrap();
    assert!(session.import_raw_bytes(&raw).is_err());
    assert!(session.history.is_empty());
    let out = dir.path().join("copy.pvf");
    session.save_verified_copy(&out).unwrap();
    let reopened = Source::open(&out, EncodingChoice::Auto).unwrap();
    assert_eq!(reopened.read_file(path), expected);
}

#[test]
fn classic_manual_undo_restores_override_padding_and_rejects_stale_raw_imports() {
    use arad_forge::core::archive::crypto::crc32_seeded;
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("replacement.txt");
    std::fs::write(&raw, b"imported").unwrap();
    let mut pack = build_test_pack();
    let path = "note.txt";
    assert!(pack.upsert_file_by_path(path, b"a"));
    let row = pack.get_file_mut(path).unwrap();
    let block = row.override_data.as_mut().unwrap();
    block[1..].copy_from_slice(&[1, 2, 3]);
    row.checksum = crc32_seeded(block, row.name_hash);
    let original = row.clone();
    let mut session = WorkspaceSession::new_ephemeral();
    session.load_source_sync(Source::Classic(pack));
    let source = session.source_clone().unwrap();
    session.select_file(path).unwrap();
    assert!(matches!(
        session.apply_edit("edited"),
        EditOutcome::Applied { .. }
    ));
    session.import_raw_bytes(&raw).unwrap();
    for cursor in [0, 2, 0] {
        session.checkout_history(cursor).unwrap();
        let guard = source.read().unwrap();
        let Source::Classic(pack) = &*guard else {
            unreachable!()
        };
        if cursor == 0 {
            assert_eq!(pack.get_file(path).unwrap(), &original);
        } else {
            assert_eq!(guard.read_file(path), b"imported");
        }
    }
    source
        .write()
        .unwrap()
        .replace_entry(path, b"newer")
        .unwrap();
    assert!(session.import_raw_bytes(&raw).is_err());
    assert_eq!(source.read().unwrap().read_file(path), b"newer");
    assert_eq!(session.history.cursor, 0);
    assert!(session.history.can_redo());
}

#[test]
fn edit_history_diff_checkout_and_branch_truncation() {
    let a = "[name]\n`短剑`\n[price] 21700\n[HP MAX]\n100\n";
    let b = "[name]\n`短剑`\n[price] 50000\n[HP MAX]\n100\n";
    let (sum, line) = summarize_text_diff(a, b);
    assert_eq!(sum, "[price] 21700 → 50000");
    assert_eq!(line, 2);

    let c = "[name]\n`短剑`\n[price] 50000\n[HP MAX]\n999\n";
    let (sum2, line2) = summarize_text_diff(b, c);
    assert_eq!(sum2, "[HP MAX] 100 → 999");
    assert_eq!(line2, 4);

    let mut h = EditHistory::default();
    h.push(
        "a.equ".into(),
        HistoryKind::ScriptEdit,
        "[price] 10 → 20".into(),
        1,
        b"v0".to_vec(),
        b"v1".to_vec(),
    );
    h.push(
        "a.equ".into(),
        HistoryKind::ScriptEdit,
        "[price] 20 → 30".into(),
        1,
        b"v1".to_vec(),
        b"v2".to_vec(),
    );
    assert_eq!(h.cursor, 2);
    assert_eq!(h.active_modified_files(), 1);

    let w = h.checkout(0).unwrap();
    assert_eq!(w.len(), 2);
    assert_eq!(
        w[0],
        CheckoutAction::WriteFile("a.equ".into(), b"v1".to_vec())
    );
    assert_eq!(
        w[1],
        CheckoutAction::WriteFile("a.equ".into(), b"v0".to_vec())
    );
    assert_eq!(h.cursor, 0);

    let w2 = h.checkout(1).unwrap();
    assert_eq!(
        w2,
        vec![CheckoutAction::WriteFile("a.equ".into(), b"v1".to_vec())]
    );
    assert_eq!(h.cursor, 1);

    h.push(
        "b.equ".into(),
        HistoryKind::TextEdit,
        "新增 1 行".into(),
        0,
        b"b0".to_vec(),
        b"b1".to_vec(),
    );
    assert_eq!(h.steps.len(), 2);
    assert_eq!(h.cursor, 2);
    assert_eq!(h.active_modified_files(), 2);
}

#[test]
fn user_prefs_json_roundtrip_and_legacy_tsv_migration() {
    let mut p = UserPrefs {
        theme_id: "vscode-light".into(),
        show_right: false,
        compact_ui: true,
        left_width: 310.0,
        right_width: 320.0,
        image_packs_dir: r"fixtures/ImagePacks2".into(),
        ..Default::default()
    };
    p.record_recent(r"fixtures/a.pvf");
    p.record_recent(r"fixtures/b.pvf");
    p.record_recent(r"fixtures/a.pvf");
    assert_eq!(
        p.recent_archives,
        vec![r"fixtures/a.pvf", r"fixtures/b.pvf"]
    );

    p.remember_window(false, 1250.0, 755.0);
    p.remember_window(true, 1920.0, 1080.0);
    p.remember_window(false, 0.0, 0.0);
    assert!(p.maximized);
    assert_eq!(p.window_size, (1250.0, 755.0));
    let serialized = p.serialize();
    assert!(serialized.trim_start().starts_with('{'));
    assert_eq!(UserPrefs::parse(&serialized), p);

    // Legacy prefs.tsv auto-migration
    let legacy_tsv = "theme\tcatppuccin-mocha\nshow_left\t0\nshow_right\t1\ncompact_ui\t1\n\
                      left_width\t250.0\nright_width\t300.0\nrecent\tfixtures/old.pvf\n";
    let migrated = UserPrefs::parse(legacy_tsv);
    assert_eq!(migrated.theme_id, "catppuccin-mocha");
    assert_eq!(migrated.window_size, (1380.0, 860.0));
    assert!(!migrated.maximized);
    let clamped = UserPrefs::parse(r#"{"window_width":1,"window_height":99000}"#);
    assert_eq!(clamped.window_size, (960.0, 4320.0));
    assert!(!migrated.show_left);
    assert!(migrated.show_right);
    assert!(migrated.compact_ui);
    assert_eq!(migrated.recent_archives, vec![r"fixtures/old.pvf"]);
}

#[test]
fn editor_display_defaults_and_json_roundtrip() {
    let (legacy, _) = AnnotationProfile::from_json_str(
        r#"{"convenience":{"right":{"show_indent_guides":false}}}"#,
    )
    .expect("legacy settings");
    assert!(legacy.right.show_tab_markers);
    assert!(legacy.right.show_hover_cards);
    assert!(!legacy.right.hover_requires_ctrl);
    assert!(legacy.right.word_wrap);
    assert!(!legacy.right.show_indent_guides);
    for enabled in [false, true] {
        let mut profile = legacy.clone();
        profile.right.show_tab_markers = enabled;
        profile.right.word_wrap = enabled;
        profile.right.hover_requires_ctrl = enabled;
        let (restored, _) = AnnotationProfile::from_json_str(&profile.to_json_string())
            .expect("roundtrip settings");
        assert_eq!(restored.right, profile.right);
    }
}

#[test]
fn annotations_json_import_export_and_left_right_convenience() {
    let mut s1 = WorkspaceSession::new_ephemeral();

    s1.save_tag_bookmark_scoped(
        "consume mp",
        "*",
        Some("skl"),
        "技能 MP 消耗（全局）".into(),
    )
    .expect("save global skl rule");
    s1.save_tag_bookmark_scoped("consume mp", "*", None, "通用 MP 消耗".into())
        .expect("save global fallback");
    s1.save_tag_bookmark_scoped("type", "*", Some("skl"), "自定义技能类型说明".into())
        .expect("save type skl");
    assert_eq!(
        s1.tag_store
            .lookup_user_comment("any_ver", Some("skl"), "consume mp")
            .as_deref(),
        Some("技能 MP 消耗（全局）")
    );
    assert_eq!(
        s1.tag_store
            .lookup_user_comment("any_ver", Some("equ"), "consume mp")
            .as_deref(),
        Some("通用 MP 消耗")
    );

    s1.set_dir_note("skill/atgunner", "Female Gunner Skills")
        .expect("set dir note");
    s1.set_file_note("skill/gunner/g2.skl", "G-2 Corona Core")
        .expect("set file note");
    let (pinned, _) = s1.toggle_pin_path("skill/atgunner").expect("pin");
    assert!(pinned);
    assert_eq!(
        s1.resolve_tree_dir_note("skill/atgunner"),
        Some("Female Gunner Skills")
    );
    s1.annotations.left.file_note_source = FileNoteSource::CustomOnly;
    let mut budget = 10;
    let (note, more) = s1.resolve_tree_file_note("skill/gunner/g2.skl", &mut budget);
    assert!(!more);
    assert_eq!(note.as_deref(), Some("G-2 Corona Core"));
    assert_eq!(budget, 10);

    s1.annotations.right.inlay_max_chars = 52;
    s1.annotations.right.outline_note_max_chars = 30;
    s1.annotations.right.prefer_native_comments = true;
    s1.annotations.right.show_minimap = false;
    s1.annotations.right.default_right_tab = 2;

    let tmp = std::env::temp_dir().join("arad_forge_test_annotations");
    let _ = std::fs::create_dir_all(&tmp);
    let custom_json = tmp.join("custom_profile.json");
    let full_json = tmp.join("full_library.json");

    s1.export_annotations_json(&custom_json, false)
        .expect("export custom json");
    s1.export_annotations_json(&full_json, true)
        .expect("export full library json");

    let mut s2 = WorkspaceSession::new_ephemeral();
    let (msg, _) = s2
        .import_annotations_json(&custom_json, false)
        .expect("import custom json");
    assert!(msg.contains("3 条书签"), "unexpected import toast: {msg}");
    assert_eq!(
        s2.resolve_tree_dir_note("skill/atgunner"),
        Some("Female Gunner Skills")
    );
    assert_eq!(s2.annotations.right.inlay_max_chars, 52);
    assert_eq!(s2.annotations.right.default_right_tab, 2);
    assert!(s2.annotations.right.prefer_native_comments);
    assert!(!s2.annotations.right.show_minimap);
    assert!(s2.annotations.is_pinned("skill/atgunner"));

    let full_text = std::fs::read_to_string(&full_json).expect("read full json");
    let (full_prof, full_sum) =
        AnnotationProfile::from_json_str(&full_text).expect("parse exported full library json");
    assert!(full_sum.tag_count > 4000);
    assert!(full_prof.tag_bookmarks.iter().any(|r| {
        r.tag == "type"
            && r.file_type.as_deref() == Some("skl")
            && r.comment == "自定义技能类型说明"
    }));

    let _ = std::fs::remove_dir_all(&tmp);
}

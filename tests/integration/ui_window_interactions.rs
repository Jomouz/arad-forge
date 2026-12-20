// SPDX-License-Identifier: GPL-3.0-only
//! Independent CPUI window contexts share an app, just like the native runner.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use arad_forge::core::archive::Source;
use arad_forge::core::media::encode_rgba_png;
use arad_forge::core::text::EncodingChoice;
use arad_forge::service::UserPrefs;
use arad_forge::ui::widgets::HoverTarget;
use arad_forge::ui::widgets::code_editor::MediaHoverFrames;
use arad_forge::ui::{AradForgeApp, default_keymap};
use cpui::{App, Context, FrameOutput, Id, Offscreen, Shortcut, Window};

use super::fixtures::{build_synthetic_npk, build_synthetic_v2_img_with_size, build_test_pack};

struct View {
    ctx: Context,
    target: Offscreen,
    now: Instant,
}

fn floating() -> Window {
    Window::named("document-group")
}

impl View {
    fn new(app: &mut AradForgeApp, window: Window) -> Self {
        let mut ctx = Context::new(app.current_cpui_theme());
        ctx.set_windows(window, &[Window::MAIN, floating()]);
        ctx.set_keymap(default_keymap());
        let mut view = Self {
            ctx,
            now: Instant::now(),
            target: Offscreen::new(1200.0, 760.0, 1.0).unwrap(),
        };
        view.frame(app);
        view
    }

    fn frame(&mut self, app: &mut AradForgeApp) -> FrameOutput {
        self.now += Duration::from_millis(50);
        self.ctx.input.time = Some(self.now);
        self.ctx.frame(&mut self.target, app)
    }

    fn center(&self, label: &str) -> (f32, f32) {
        let rect = self
            .ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                (node.label() == Some(label) || node.value() == Some(label))
                    .then(|| node.bounds())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("missing: {label}"));
        (
            ((rect.x0 + rect.x1) * 0.5) as f32,
            ((rect.y0 + rect.y1) * 0.5) as f32,
        )
    }

    fn present(&self, label: &str) -> bool {
        self.ctx
            .accessibility()
            .nodes
            .iter()
            .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
    }

    fn click(&mut self, app: &mut AradForgeApp, label: &str) {
        self.press(app, label);
        self.release(app);
        self.frame(app);
    }

    fn menu(&mut self, app: &mut AradForgeApp, label: &str) {
        self.ctx.input.pointer = Some(self.center(label));
        self.ctx.input.secondary = true;
        self.frame(app);
        self.frame(app);
    }

    fn press(&mut self, app: &mut AradForgeApp, label: &str) {
        self.ctx.input.pointer = Some(self.center(label));
        self.frame(app);
        self.ctx.input.pressed = true;
        self.ctx.input.down = true;
        self.frame(app);
    }

    fn release(&mut self, app: &mut AradForgeApp) -> FrameOutput {
        self.ctx.input.down = false;
        self.ctx.input.released = true;
        self.frame(app)
    }

    fn picker(&mut self, app: &mut AradForgeApp, label: &str) -> Id {
        self.press(app, label);
        self.release(app)
            .file_dialog
            .unwrap_or_else(|| panic!("no dialog for {label}"))
            .0
    }

    fn respond(&mut self, app: &mut AradForgeApp, id: Id, dest: Option<PathBuf>) {
        self.ctx.input.file_dialog = Some((id, dest.into_iter().collect()));
        self.frame(app);
    }

    fn shortcut(&mut self, app: &mut AradForgeApp, key: &str) -> FrameOutput {
        self.ctx.input.push_shortcut(Shortcut::parse(key).unwrap());
        self.frame(app)
    }
}

fn workspace(source: Source) -> AradForgeApp {
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.show_left = false;
    app.show_right = false;
    app.load_source_sync(source);
    app
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn archive_tree_starts_a_lazy_file_drag_without_switching_documents() {
    let mut app = workspace(Source::Classic(build_test_pack()));
    app.show_left = true;
    app.session.expand_ancestors("etc/empty.etc");
    app.select_file("skill/swordman/ghostslash.skl");
    let mut view = View::new(&mut app, Window::MAIN);
    for _ in 0..4 {
        view.frame(&mut app);
    }
    view.press(&mut app, "empty.etc");
    let (x, y) = view.center("empty.etc");
    view.ctx.input.pointer = Some((x + 24.0, y));
    let payload = view.frame(&mut app).drag_out.expect("native file drag");
    assert_eq!(payload.label(), "1 file");
    assert!(payload.as_files().is_empty());
    assert_eq!(payload.as_text(), None);
    view.ctx.input.drag_ended = Some(cpui::DragEnd::Cancelled);
    view.release(&mut app);
    assert_eq!(
        app.session.selected_path.as_deref(),
        Some("skill/swordman/ghostslash.skl")
    );
    view.click(&mut app, "empty.etc");
    assert_eq!(app.session.selected_path.as_deref(), Some("etc/empty.etc"));
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn archive_replacement_cancels_a_press_on_the_old_file_row() {
    let mut app = workspace(Source::Classic(build_test_pack()));
    let path = "etc/empty.etc";
    app.show_left = true;
    app.session.expand_ancestors(path);
    let mut view = View::new(&mut app, Window::MAIN);
    view.frame(&mut app);
    view.press(&mut app, "empty.etc");

    app.load_source_sync(Source::Classic(build_test_pack()));
    app.session.expand_ancestors(path);
    view.frame(&mut app);
    let (x, y) = view.center("empty.etc");
    view.ctx.input.pointer = Some((x + 24.0, y));
    assert!(view.frame(&mut app).drag_out.is_none());
    view.release(&mut app);
    assert_eq!(app.session.selected_path, None);
    view.click(&mut app, "empty.etc");
    assert_eq!(app.session.selected_path.as_deref(), Some(path));
}

fn selected_png(app: &AradForgeApp) -> Vec<u8> {
    let img = app
        .session
        .selected_img
        .as_ref()
        .unwrap()
        .decode_frame_tight(&app.session.selected_raw, 0, 0)
        .unwrap();
    encode_rgba_png(img.width, img.height, &img.rgba).unwrap()
}

#[test]
fn interleaved_png_exports_keep_their_frame_even_from_a_parked_window() {
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("test.npk");
    let a = "sprite/a.img";
    let b = "sprite/b.img";
    fs::write(
        &pack,
        build_synthetic_npk(&[
            (a, &build_synthetic_v2_img_with_size(4, 4)),
            (b, &build_synthetic_v2_img_with_size(8, 5)),
        ]),
    )
    .unwrap();
    let mut app = workspace(Source::open(&pack, EncodingChoice::Auto).unwrap());
    app.select_file(a);
    app.select_file(b);
    let mut main = View::new(&mut app, Window::MAIN);
    main.menu(&mut app, "a.img");
    main.click(&mut app, "浮动");
    let mut other = View::new(&mut app, floating());
    let expected_a = selected_png(&app);
    let first = other.picker(&mut app, "导出 PNG");
    app.select_file(b);
    main.frame(&mut app);
    let expected_b = selected_png(&app);
    assert_ne!(expected_a, expected_b);
    let second = main.picker(&mut app, "导出 PNG");
    let dest_a = dir.path().join("a.png");
    let dest_b = dir.path().join("b.png");
    other.respond(&mut app, first, Some(dest_a.clone()));
    assert_eq!(fs::read(&dest_a).unwrap(), expected_a);
    main.respond(&mut app, second, Some(dest_b.clone()));
    assert_eq!(fs::read(&dest_b).unwrap(), expected_b);

    // A cancel in one window must not discard the other window's snapshot.
    let first = main.picker(&mut app, "导出 PNG");
    app.select_file(a);
    other.frame(&mut app);
    let second = other.picker(&mut app, "导出 PNG");
    fs::remove_file(&dest_b).unwrap();
    other.respond(&mut app, second, None);
    main.respond(&mut app, first, Some(dest_b.clone()));
    assert_eq!(fs::read(dest_b).unwrap(), expected_b);

    // Closing the picker owner must not block all subsequent batch exports.
    other.click(&mut app, "全选帧");
    other.picker(&mut app, "批量导出 PNG");
    assert!(app.close_requested(floating()));
    app.select_file(b);
    main.frame(&mut app);
    main.click(&mut app, "全选帧");
    let batch = main.picker(&mut app, "批量导出 PNG");
    main.respond(&mut app, batch, None);
}

fn split_workspace() -> (AradForgeApp, View, View) {
    let mut app = workspace(Source::Classic(build_test_pack()));
    let a = "skill/swordman/ghostslash.skl";
    let b = "string/swordman.str";
    app.select_file(a);
    app.select_file(b);
    let mut main = View::new(&mut app, Window::MAIN);
    main.menu(&mut app, "ghostslash.skl");
    main.click(&mut app, "浮动");
    let other = View::new(&mut app, floating());
    (app, main, other)
}

#[test]
fn forwarded_commands_do_not_replace_a_modal_or_replay_after_dismissal() {
    let (mut app, mut main, mut other) = split_workspace();
    main.shortcut(&mut app, "ctrl-,");
    for _ in 0..6 {
        main.frame(&mut app);
    }
    assert!(main.present("注释书签与工作台配置"));
    other.shortcut(&mut app, "ctrl-shift-s");
    assert!(
        main.frame(&mut app).file_dialog.is_none(),
        "save through settings"
    );
    other.shortcut(&mut app, "ctrl-p");
    main.frame(&mut app);
    main.frame(&mut app);
    assert!(!main.present("快速打开"));
    main.ctx.input.push_key(cpui::Key::Escape);
    for _ in 0..6 {
        assert!(main.frame(&mut app).file_dialog.is_none());
    }
    assert!(!main.present("注释书签与工作台配置"));
    assert!(!main.present("快速打开"));
    other.shortcut(&mut app, "ctrl-p");
    main.frame(&mut app);
    main.frame(&mut app);
    assert!(main.present("快速打开"));
}

#[test]
fn forwarded_save_cannot_orphan_a_save_request_behind_another_picker() {
    let (mut app, mut main, mut other) = split_workspace();
    let (open, _) = main.shortcut(&mut app, "ctrl-o").file_dialog.unwrap();
    other.shortcut(&mut app, "ctrl-shift-s");
    // The native runner ignores a second picker on the same window: its
    // callback would never arrive to clear the workspace save guard.
    assert!(
        main.frame(&mut app).file_dialog.is_none(),
        "second native picker"
    );
    main.respond(&mut app, open, None);
    other.shortcut(&mut app, "ctrl-shift-s");
    let (save, _) = main.frame(&mut app).file_dialog.expect("save after cancel");
    main.ctx.input.file_dialog_unavailable = Some(save);
    main.frame(&mut app);
    let (open, _) = main
        .shortcut(&mut app, "ctrl-o")
        .file_dialog
        .expect("retry after unavailable");
    main.respond(&mut app, open, None);
}

#[test]
fn forwarded_save_does_not_reopen_a_picker_on_the_main_result_frame() {
    let (mut app, mut main, mut other) = split_workspace();
    let (open, _) = main.shortcut(&mut app, "ctrl-o").file_dialog.unwrap();
    other.shortcut(&mut app, "ctrl-shift-s");
    main.ctx.input.file_dialog = Some((open, Vec::new()));
    assert!(main.frame(&mut app).file_dialog.is_none(), "save on cancel");
    assert!(main.frame(&mut app).file_dialog.is_none(), "delayed save");

    // The cancel still has to release the slot for a fresh request.
    other.shortcut(&mut app, "ctrl-shift-s");
    let (save, _) = main.frame(&mut app).file_dialog.expect("fresh save");
    main.respond(&mut app, save, None);
}

#[test]
fn native_picker_blocks_reentrant_shortcuts_until_cancel_or_unavailable() {
    let (mut app, mut main, _) = split_workspace();
    let (open, _) = main.shortcut(&mut app, "ctrl-o").file_dialog.unwrap();
    assert!(main.shortcut(&mut app, "ctrl-o").file_dialog.is_none());
    main.ctx.input.file_dialog = Some((open, Vec::new()));
    assert!(main.shortcut(&mut app, "ctrl-o").file_dialog.is_none());
    let (next, _) = main.shortcut(&mut app, "ctrl-o").file_dialog.unwrap();
    main.ctx.input.file_dialog_unavailable = Some(next);
    main.frame(&mut app);
    let (last, _) = main.shortcut(&mut app, "ctrl-o").file_dialog.unwrap();
    main.respond(&mut app, last, None);
}

#[test]
fn docked_group_cannot_start_a_picker_from_a_leftover_window() {
    let (mut app, mut main, mut other) = split_workspace();
    other.menu(&mut app, "ghostslash.skl");
    other.click(&mut app, "停靠");
    main.frame(&mut app);
    assert!(main.present("ghostslash.skl"));
    assert!(!other.present("ghostslash.skl"));

    // A repaint can arrive before the runner next calls App::update.
    let output = other.shortcut(&mut app, "ctrl-o");
    assert!(output.file_dialog.is_none(), "picker in an empty window");
    assert!(output.request_close || output.close_window);
}

#[test]
fn closing_the_sender_drops_an_undelivered_save_shortcut() {
    let (mut app, mut main, mut other) = split_workspace();
    other.shortcut(&mut app, "ctrl-shift-s");
    assert!(app.close_requested(floating()));
    main.ctx.set_windows(Window::MAIN, &[Window::MAIN]);
    assert!(main.frame(&mut app).file_dialog.is_none(), "orphaned save");
    let (open, _) = main.shortcut(&mut app, "ctrl-o").file_dialog.unwrap();
    main.respond(&mut app, open, None);
}

#[test]
fn closing_the_owner_of_a_drop_save_picker_does_not_lock_the_workspace() {
    let (mut app, mut main, mut other) = split_workspace();
    let text = app.editor.text().replacen("1.5", "2.5", 1);
    app.editor.replace_all_text(&text, 1);
    other.frame(&mut app);
    other.shortcut(&mut app, "ctrl-s");
    assert!(app.has_unsaved_archive_changes());
    other.ctx.input.dropped = vec![PathBuf::from("another.pvf")];
    other.frame(&mut app);
    other.frame(&mut app);
    other.picker(&mut app, "另存为…");
    assert!(app.close_requested(floating()));
    main.ctx.set_windows(Window::MAIN, &[Window::MAIN]);
    main.frame(&mut app);
    let (id, _) = main
        .shortcut(&mut app, "ctrl-shift-s")
        .file_dialog
        .expect("retry after closing owner");
    main.respond(&mut app, id, None);
    assert!(app.has_unsaved_archive_changes());
    assert!(!app.jobs.is_opening());
}

#[test]
fn floating_shortcuts_open_their_own_settings_and_route_archive_confirmation_to_main() {
    let (mut app, mut main, mut other) = split_workspace();
    let b = "string/swordman.str";
    other.shortcut(&mut app, "ctrl-,");
    for _ in 0..6 {
        other.frame(&mut app);
    }
    assert!(other.present("注释书签与工作台配置"));
    other.click(&mut app, "文件树与备注");
    assert!(other.present("左侧文件树显示选项"));
    main.shortcut(&mut app, "ctrl-,");
    for _ in 0..6 {
        main.frame(&mut app);
    }
    main.click(&mut app, "编辑器与大纲");
    assert!(main.present("书签与大纲"));
    other.frame(&mut app);
    assert!(other.present("左侧文件树显示选项"));
    for view in [&mut main, &mut other] {
        view.ctx.input.push_key(cpui::Key::Escape);
        for _ in 0..6 {
            view.frame(&mut app);
        }
    }
    for (key, panel) in [("ctrl-p", "快速打开"), ("ctrl-shift-p", "命令面板")] {
        other.shortcut(&mut app, key);
        main.frame(&mut app);
        main.frame(&mut app);
        assert!(main.present(panel), "{key}");
        main.ctx.input.push_key(cpui::Key::Escape);
        for _ in 0..6 {
            main.frame(&mut app);
        }
        assert!(!main.present(panel));
    }
    other.shortcut(&mut app, "ctrl-shift-s");
    let (save, _) = main
        .frame(&mut app)
        .file_dialog
        .expect("main window save picker");
    main.respond(&mut app, save, None);
    app.select_file(b);
    app.editor.replace_all_text("unsaved draft", 1);
    let (id, _) = other.shortcut(&mut app, "ctrl-o").file_dialog.unwrap();
    other.respond(&mut app, id, Some(PathBuf::from("another.pvf")));
    main.frame(&mut app);
    main.frame(&mut app);
    assert!(main.present("打开新封包前要保存吗？"));
    main.click(&mut app, "取消");
    assert!(app.editor.is_dirty());
    assert_eq!(app.session.selected_path.as_deref(), Some(b));
}

#[test]
fn close_all_cannot_discard_a_newer_draft_in_the_other_window() {
    let (mut app, mut main, mut other) = split_workspace();
    app.editor.replace_all_text("first draft", 1);
    other.frame(&mut app);
    main.menu(&mut app, "swordman.str");
    main.click(&mut app, "关闭所有标签");
    assert!(main.present("关闭标签页前要保留修改吗？"));

    // Same path and draft count, but the other window is still editable.
    app.editor.replace_all_text("later draft", 2);
    other.frame(&mut app);
    assert!(other.present("● ghostslash.skl"));
    main.click(&mut app, "放弃修改");
    assert_eq!(app.session.open_tabs.len(), 2);
    assert!(app.editor.is_dirty());
    assert_eq!(app.editor.text(), "later draft");

    main.menu(&mut app, "swordman.str");
    main.click(&mut app, "关闭所有标签");
    main.click(&mut app, "放弃修改");
    assert!(app.session.open_tabs.is_empty());
}

#[test]
fn closing_one_tab_ignores_a_new_parked_draft_outside_the_request() {
    let (mut app, mut main, mut other) = split_workspace();
    app.editor.replace_all_text("closable draft", 1);
    other.shortcut(&mut app, "ctrl-w");
    other.frame(&mut app);
    assert!(other.present("关闭标签页前要保留修改吗？"));

    // Park both the unchanged target and a later, unrelated edit.
    let b = "string/swordman.str";
    app.select_file(b);
    app.editor.replace_all_text("keep this draft", 2);
    app.select_file("etc/empty.etc");
    main.frame(&mut app);
    assert!(main.present("● swordman.str"));
    other.click(&mut app, "放弃修改");
    assert_eq!(app.session.open_tabs, [b, "etc/empty.etc"]);
    app.select_file(b);
    assert!(app.editor.is_dirty());
    assert_eq!(app.editor.text(), "keep this draft");
}

#[test]
fn replacing_the_archive_cancels_its_tag_bookmark_editor() {
    let mut app = workspace(Source::Classic(build_test_pack()));
    let path = "skill/swordman/ghostslash.skl";
    app.select_file(path);
    let mut main = View::new(&mut app, Window::MAIN);
    let name = app
        .editor
        .text()
        .lines()
        .position(|line| line == "[name]")
        .unwrap();
    app.editor.goto_line(name);
    main.shortcut(&mut app, "alt-b");
    main.frame(&mut app);
    assert!(main.present("编辑 PVF 标签书签"));
    // A background open can finish while a scoped bookmark is being edited.
    // Even the same path in the replacement archive is a different target.
    app.load_source_sync(Source::Classic(build_test_pack()));
    app.select_file(path);
    main.frame(&mut app);
    main.frame(&mut app);
    assert!(!main.present("编辑 PVF 标签书签"));
    main.shortcut(&mut app, "ctrl-p");
    main.frame(&mut app);
    assert!(main.present("快速打开"));
}

#[test]
fn late_export_result_cannot_consume_a_newer_request_in_the_same_window() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.txt");
    let dest = dir.path().join("current.txt");
    let mut app = workspace(Source::Classic(build_test_pack()));
    app.select_file("string/swordman.str");
    let mut main = View::new(&mut app, Window::MAIN);
    main.click(&mut app, "文件");
    let first = main.picker(&mut app, "导出当前文件…");
    main.respond(&mut app, first, None);
    main.click(&mut app, "文件");
    let second = main.picker(&mut app, "导出当前文件…");
    // Inject a stale result: it must neither write a file nor release the slot.
    main.respond(&mut app, first, Some(old.clone()));
    assert!(!old.exists());
    assert!(main.shortcut(&mut app, "ctrl-o").file_dialog.is_none());
    main.respond(&mut app, second, Some(dest.clone()));
    assert_eq!(fs::read(&dest).unwrap(), app.session.selected_raw);
}

#[test]
fn late_raw_import_preserves_a_new_draft_in_the_same_file() {
    let mut app = workspace(Source::Classic(build_test_pack()));
    app.select_file("string/swordman.str");
    let mut main = View::new(&mut app, Window::MAIN);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bytes.bin");
    fs::write(&path, b"replacement").unwrap();
    let original = app.session.selected_raw.clone();
    main.click(&mut app, "文件");
    let import = main.picker(&mut app, "导入并覆盖当前文件…");
    app.editor
        .replace_all_text("draft created while picking", 1);
    main.respond(&mut app, import, Some(path));
    assert_eq!(app.session.history.cursor, 0);
    assert_eq!(app.session.selected_raw, original);
    assert!(app.editor.is_dirty());
    assert_eq!(app.editor.text(), "draft created while picking");
}

#[test]
fn changed_selection_cannot_retarget_import_or_export() {
    let mut app = workspace(Source::Classic(build_test_pack()));
    let a = "skill/swordman/ghostslash.skl";
    let b = "string/swordman.str";
    app.select_file(a);
    let mut main = View::new(&mut app, Window::MAIN);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bytes.bin");
    fs::write(&path, b"unchanged").unwrap();
    for label in ["导出当前文件…", "导入并覆盖当前文件…"] {
        app.select_file(a);
        main.frame(&mut app);
        main.click(&mut app, "文件");
        let id = main.picker(&mut app, label);
        app.select_file(b);
        let before = app.session.selected_raw.clone();
        main.respond(&mut app, id, Some(path.clone()));
        assert_eq!(app.session.selected_raw, before);
        assert_eq!(app.session.history.cursor, 0);
        assert_eq!(fs::read(&path).unwrap(), b"unchanged");
    }

    // A fresh request with a stable selection must still succeed both ways.
    let original = app.session.selected_raw.clone();
    main.click(&mut app, "文件");
    let export = main.picker(&mut app, "导出当前文件…");
    main.respond(&mut app, export, Some(path.clone()));
    assert_eq!(fs::read(&path).unwrap(), b"unchanged");
    let fresh = dir.path().join("export.bin");
    main.click(&mut app, "文件");
    let export = main.picker(&mut app, "导出当前文件…");
    main.respond(&mut app, export, Some(fresh.clone()));
    assert_eq!(fs::read(&fresh).unwrap(), original);
    fs::write(&path, b"updated>entry\r\n").unwrap();
    main.click(&mut app, "文件");
    let import = main.picker(&mut app, "导入并覆盖当前文件…");
    main.respond(&mut app, import, Some(path));
    assert_eq!(app.session.selected_raw, b"updated>entry\r\n");
    assert_eq!(app.session.history.cursor, 1);
}

#[test]
fn pinned_preview_yields_to_overlapping_dropdown_and_context_menu() {
    let dir = tempfile::tempdir().unwrap();
    let packs = dir.path().join("ImagePacks2");
    fs::create_dir(&packs).unwrap();
    fs::write(
        packs.join("sprite_item.npk"),
        build_synthetic_npk(&[(
            "sprite/item/test.img",
            &build_synthetic_v2_img_with_size(32, 32),
        )]),
    )
    .unwrap();
    let mut app = workspace(Source::Classic(build_test_pack()));
    app.session.mount_image_packs(&packs).unwrap();
    app.select_file("skill/swordman/ghostslash.skl");
    let mut main = View::new(&mut app, Window::MAIN);
    app.editor.force_hover_for_preview(
        HoverTarget::MediaRef {
            raw: "Item/test.img".into(),
            frames: MediaHoverFrames::Adjacent(Some(0)),
            line: 0,
            range: 0..6,
        },
        (120.0, 48.0),
    );
    main.frame(&mut app);
    main.click(&mut app, "固定预览");
    app.select_file("string/swordman.str");
    main.frame(&mut app);
    let title = "固定预览 · test.img";
    let start = main.center(title);
    main.press(&mut app, title);
    main.ctx.input.pointer = Some((start.0 - 870.0, start.1 + 40.0));
    main.frame(&mut app);
    main.release(&mut app);
    main.frame(&mut app);
    let end = main.center(title);
    assert!(end.0 < 300.0 && end.1 > 95.0, "drag: {start:?} -> {end:?}");
    // Panel body at (15, 100), size 300 x 350. Test hit routing, not just visibility.
    let overlaps = |(x, y)| (15.0..315.0).contains(&x) && (125.0..450.0).contains(&y);
    main.click(&mut app, "文件");
    assert!(overlaps(main.center("导出当前文件…")));
    let id = main.picker(&mut app, "导出当前文件…");
    main.respond(&mut app, id, None);
    main.menu(&mut app, "ghostslash.skl");
    assert!(overlaps(main.center("浮动")));
    main.click(&mut app, "浮动");
    assert!(!main.present("ghostslash.skl"));
    assert!(main.present(title));
    assert!(app.close_requested(floating()));
}

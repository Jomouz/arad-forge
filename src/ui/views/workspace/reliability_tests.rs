// SPDX-License-Identifier: GPL-3.0-only
//! Offscreen regressions for document ownership, split panes and search navigation.

use std::time::{Duration, Instant};

use cpui::{Context, Key, Offscreen, Shortcut, Theme, accesskit::Rect};

use super::{AradForgeApp, GroupPlacement, Pos, PreviewState};
use crate::core::archive::{Source, classic::ClassicPack, crypto::CLASSIC_XOR_KEY};
use crate::core::text::TextEncoding;
use crate::service::{EditOutcome, MAX_EDITOR_BYTES, UserPrefs};
use crate::ui::widgets::EditorCmd;

const A: &str = "etc/a.etc";
const B: &str = "etc/b.etc";

#[test]
fn item_hints_handle_both_structured_and_inline_lists() {
    let text = "#PVF_File\n3\n`a.equ`\n'a.equ' 4\n5 a.equ\n6 `a.str`\n// `a.equ`\n";
    let report = crate::core::script::lst::audit_lst_text(
        "equipment/equipment.lst",
        text,
        |_| true,
        |_| true,
    );
    for line in [2, 3, 4] {
        assert_eq!(super::lst_item_path(&report, line), Some("a.equ"));
    }
    for line in [0, 1, 5, 6] {
        assert_eq!(super::lst_item_path(&report, line), None);
    }
}

#[test]
fn directory_reference_reveals_its_row_without_switching_documents() {
    const TABLE: &str = "equipment/example.tbl";
    const DIR: &str = "character/gunner/atequipment";
    let paths: Vec<_> = (0..90).map(|i| format!("branch{i:02}/item.txt")).collect();
    let mut files: Vec<(&str, &[u8])> = paths
        .iter()
        .map(|path| (path.as_str(), b"sample".as_slice()))
        .collect();
    files.extend([
        (TABLE, b"`Character\\Gunner\\ATEquipment\\`\n".as_slice()),
        (
            "character/gunner/atequipment/sample.equ",
            b"sample".as_slice(),
        ),
    ]);
    let mut w = Workbench::new(&files);
    w.app.select_file(TABLE);
    w.settle();
    assert!(!w.app.show_left);
    w.click("文件编辑器");
    w.app.editor.goto_line(0);
    w.ctx.input.push_key(Key::F12);
    w.frame();
    w.settle();

    assert!(w.app.show_left);
    assert_eq!(w.app.located_tree_dir.as_deref(), Some(DIR));
    assert_eq!(w.app.session.selected_path.as_deref(), Some(TABLE));
    assert_eq!(w.app.session.open_tabs, [TABLE]);
    for dir in ["character", "character/gunner", DIR] {
        assert!(w.app.session.expanded.contains(dir), "{dir}");
    }
    assert!(
        w.bounds("atequipment").is_some(),
        "the directory was not scrolled into view"
    );
}

#[test]
fn sprite_directory_reference_lists_its_mounted_packs() {
    const TABLE: &str = "equipment/example.tbl";
    const PACK: &str = "sprite_character_gunner_atequipment_avatar.NPK";
    const NEIGHBOR: &str = "sprite_character_gunner_atequipment2.NPK";
    const DRAFT: &str = "`Character/Gunner/ATEquipment/`\n// draft";
    let dir = tempfile::tempdir().unwrap();
    for pack in [PACK, NEIGHBOR] {
        std::fs::write(dir.path().join(pack), []).unwrap();
    }
    let mut w = Workbench::new(&[(TABLE, b"`Character/Gunner/ATEquipment/`\n")]);
    w.app.session.mount_image_packs(dir.path()).unwrap();
    w.app.select_file(TABLE);
    w.settle();
    w.app.editor.replace_all_text(DRAFT, 1);
    w.app.track_editor_edits();
    w.click("文件编辑器");
    w.app.editor.goto_line(0);
    w.ctx.input.push_key(Key::F12);
    w.frame();
    w.settle();
    assert!(w.bounds("贴图目录").is_some());
    assert!(w.bounds(PACK).is_some());
    assert!(w.bounds(NEIGHBOR).is_none());
    assert_eq!(w.app.session.selected_path.as_deref(), Some(TABLE));
    w.click(PACK);
    assert!(w.bounds("打开新封包前要保存吗？").is_some());
    w.click("取消");
    assert_eq!(w.app.session.selected_path.as_deref(), Some(TABLE));
    assert_eq!(w.app.editor.text(), DRAFT);
    assert!(w.app.editor.is_dirty());
}

#[test]
fn lst_references_open_the_current_number_or_path_and_record_history() {
    const LIST: &str = "etc/variantslist.lst.kor";
    const FIRST: &str = "/etc/variants/alpha.opt";
    const SECOND: &str = "etc/variants/beta.opt";
    const THIRD: &str = "etc/variants/region 12 east.opt";
    let mut w = Workbench::new(&[
        (
            LIST,
            b"#PVF_File\n42\n`Alpha.opt`\n'Beta.opt' 61 // note\n43 Beta.opt\n44 `variants/`\n45 'region 12 east.opt'\n",
        ),
        (FIRST, b"first"),
        (SECOND, b"second"),
        (THIRD, b"third"),
    ]);
    for (line, col, expected) in [
        (1, 0, FIRST),
        (1, 2, FIRST),
        (3, 2, SECOND),
        (3, 11, SECOND),
        (4, 4, SECOND),
        (4, 11, SECOND),
        (6, 12, THIRD),
    ] {
        w.app.select_file(LIST);
        w.settle();
        w.click("文件编辑器");
        w.app
            .editor
            .select_range(Pos::new(line, col), Pos::new(line, col));
        w.ctx.input.push_key(Key::F12);
        w.frame();
        assert_eq!(w.app.session.selected_path.as_deref(), Some(expected));
        w.app.nav_go_back();
        assert_eq!(w.app.session.selected_path.as_deref(), Some(LIST));
        assert_eq!(w.app.editor.caret().line, line);
    }
    w.settle();
    w.click("文件编辑器");
    w.app.editor.goto_line(5);
    w.ctx.input.push_key(Key::F12);
    w.frame();
    w.settle();
    assert_eq!(w.app.located_tree_dir.as_deref(), Some("etc/variants"));
    assert_eq!(w.app.session.selected_path.as_deref(), Some(LIST));
}

#[test]
#[ignore = "requires an item PVF, optional image packs and a local output directory"]
fn real_explorer_list_and_search() {
    let path = std::env::var_os("ARAD_FORGE_EXPLORER_PVF").unwrap();
    let output = std::path::PathBuf::from(std::env::var_os("ARAD_FORGE_EXPLORER_OUTPUT").unwrap());
    let source = Source::open(path.as_ref(), crate::core::text::EncodingChoice::Auto).unwrap();
    let mut w = Workbench::new(&[]);
    w.app.load_source_sync(source);
    if let Some(dir) = std::env::var_os("ARAD_FORGE_EXPLORER_PACKS") {
        w.app.session.mount_image_packs(dir.as_ref()).unwrap();
    }
    w.app.show_left = true;
    w.app.left_pane_width = 370.;
    if let Ok(file) = std::env::var("ARAD_FORGE_EXPLORER_MENU_FILE") {
        assert!(w.app.session.is_existing_entry(&file));
        w.app.select_file(&file);
        w.settle();
        // The first application frame installs the user's theme. Disable its
        // transitions afterwards so the capture never catches a fading menu.
        w.ctx.set_theme(Theme {
            motion: 0.,
            ..w.app.current_cpui_theme()
        });
        if !w.app.session.expanded.contains("etc") {
            w.click("etc");
        }
        w.point("etc");
        w.ctx.input.pointer.as_mut().unwrap().0 = 170.;
        w.ctx.input.secondary = true;
        w.settle();
        w.point("批量导出…");
        w.settle();
        assert_eq!(w.app.session.selected_path.as_deref(), Some(file.as_str()));
        w.capture(&output, "context-menu.png");
        w.ctx.input.push_key(cpui::Key::Escape);
        w.settle();
    }
    w.app.select_file("equipment/equipment.lst");
    let original = w.app.editor.text();
    w.app.session.search_kind_idx = 4;
    w.app.session.search_text = "[HP MAX]".into();
    w.app
        .session
        .search_layers
        .push((3, "equipment/character/".into()));
    w.settle();
    w.click("搜索");
    w.ctx.input.pointer = None;
    let start = Instant::now();
    while w.app.session.search_result.is_none() {
        assert!(start.elapsed() < Duration::from_secs(90));
        std::thread::sleep(Duration::from_millis(12));
        w.frame();
    }
    for _ in 0..15 {
        std::thread::sleep(Duration::from_millis(12));
        w.frame();
    }
    let result = &w.app.session.search_result.as_ref().unwrap().outcome;
    let src = w.app.session.source_clone().unwrap();
    let source = src.read().unwrap();
    if let Source::Classic(pack) = &*source {
        let listed = result
            .hits
            .iter()
            .filter(|hit| {
                pack.get_file(&hit.path)
                    .is_some_and(|f| pack.list_table.get_code(f) >= 0)
            })
            .count();
        eprintln!(
            "registered={listed} first_registered={:?}",
            result.hits.iter().position(|h| pack
                .get_file(&h.path)
                .is_some_and(|f| pack.list_table.get_code(f) >= 0))
        );
    }
    drop(source);
    assert!(!result.truncated && !result.hits.is_empty());
    assert_eq!(w.app.editor.text(), original);
    let icons = w
        .ctx
        .accessibility()
        .nodes
        .iter()
        .filter(|(_, n)| n.label().is_some_and(|s| s.starts_with("物品图标")))
        .count();
    if w.app.session.media.packs().is_some() {
        assert!(icons > 0, "no visible item icons from the mounted packs");
    }
    eprintln!(
        "files={} hits={} elapsed_ms={} visible_icons={icons}",
        w.app.session.tree.as_ref().unwrap().total_files,
        result.hits.len(),
        result.elapsed_ms
    );
    w.capture(&output, "search-list.png");
    let ids: Vec<_> = w
        .ctx
        .accessibility()
        .nodes
        .iter()
        .filter_map(|(_, n)| {
            let s = n.label().or_else(|| n.value())?;
            s.strip_prefix('<')?
                .strip_suffix('>')?
                .parse::<u32>()
                .ok()?;
            n.bounds()
        })
        .collect();
    assert!(!ids.is_empty());
    assert!(
        ids.iter()
            .all(|rect| rect.x1 <= w.app.left_pane_width as f64)
    );
}

#[test]
fn layered_search_shows_list_id_and_confirms_only_previewed_edits() {
    let mut w = Workbench::new(&[
        (
            "equipment/equipment.lst",
            b"20039\t`a.equ`\n20040\t`b.equ`\n",
        ),
        ("equipment/a.equ", b"[name]\n`Keep`\n[HP MAX]\n30\n"),
        ("equipment/b.equ", b"[name]\n`Unused`\n[HP MAX]\n30\n"),
    ]);
    w.app.show_left = true;
    w.app.left_pane_width = 340.;
    w.app.session.search_kind_idx = 4;
    w.app.session.search_text = "[HP MAX]".into();
    w.settle();
    w.click("添加搜索条件");
    assert_eq!(w.app.session.search_layers.len(), 1);
    w.app.session.search_layers[0] = (5, "unused".into());
    w.app.session.search_layers.push((3, "equipment/".into()));
    w.settle();
    w.click("搜索");
    let deadline = Instant::now() + Duration::from_secs(10);
    while w.bounds("<20039>").is_none() {
        assert!(Instant::now() < deadline, "missing item ID");
        w.frame();
    }
    assert!(w.bounds("<20040>").is_none());
    assert_eq!(
        w.app
            .session
            .search_result
            .as_ref()
            .unwrap()
            .outcome
            .hits
            .len(),
        1
    );
    w.click("批处理");
    w.click("词条值");
    w.ctx.input.text.push_str("45");
    w.frame();
    w.click("预览变更");
    while w.bounds("确认应用").is_none() {
        assert!(Instant::now() < deadline, "missing batch preview");
        w.frame();
    }
    assert_eq!(w.app.session.history.cursor, 0);
    w.click("确认应用");
    assert_eq!(w.app.session.history.cursor, 1);
    let src = w.app.session.source_clone().unwrap();
    let src = src.read().unwrap();
    assert_eq!(
        src.read_file("equipment/a.equ"),
        b"[name]\n`Keep`\n[HP MAX]\n45\n"
    );
    assert_eq!(
        src.read_file("equipment/b.equ"),
        b"[name]\n`Unused`\n[HP MAX]\n30\n"
    );
}

#[test]
fn editing_after_search_invalidates_the_batch_scope_even_with_a_dialog_open() {
    let mut w = Workbench::new(&[("etc/a.etc", b"[power]\n42\n")]);
    w.app.show_left = true;
    w.app.left_pane_width = 340.;
    w.app.session.search_kind_idx = 3;
    w.app.session.search_text = "a.etc".into();
    w.settle();
    w.click("搜索");
    let deadline = Instant::now() + Duration::from_secs(5);
    while w.bounds("批处理").is_none() {
        assert!(Instant::now() < deadline);
        w.frame();
    }
    w.click("批处理");
    assert!(w.bounds("预览变更").is_some());
    w.app.session.history.move_cursor(0);
    w.settle();
    assert!(w.bounds("预览变更").is_none());
    assert!(w.bounds("结果已过期，请重新搜索后再批处理").is_some());
    w.click("批处理");
    assert!(w.bounds("预览变更").is_none());
}

struct Workbench {
    app: AradForgeApp,
    ctx: Context,
    surface: Offscreen,
}

impl Workbench {
    fn capture(&self, output: &std::path::Path, file: &str) {
        let shot = self.surface.snapshot();
        let rgba: Vec<_> = shot
            .pixels
            .iter()
            .flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8, 255])
            .collect();
        let png = crate::core::media::encode_rgba_png(shot.width, shot.height, &rgba).unwrap();
        std::fs::create_dir_all(output).unwrap();
        std::fs::write(output.join(file), png).unwrap();
    }

    fn new(files: &[(&str, &[u8])]) -> Self {
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.show_left = false;
        app.show_right = false;
        app.load_source_sync(Source::Classic(ClassicPack::from_memory_files(
            b"Script/".to_vec(),
            1,
            CLASSIC_XOR_KEY,
            TextEncoding::UTF8,
            files,
        )));
        let mut ctx = Context::new(Theme {
            motion: 0.,
            ..app.current_cpui_theme()
        });
        ctx.set_keymap(crate::ui::default_keymap());
        Self {
            app,
            ctx,
            surface: Offscreen::new(1280., 720., 1.).unwrap(),
        }
    }

    fn with_bookmark(files: &[(&str, &[u8])], bookmark: &str) -> Self {
        let mut w = Self::new(files);
        let source = w.app.session.source_clone().unwrap();
        let mut source = source.write().unwrap();
        let Source::Classic(pack) = &mut *source else {
            unreachable!()
        };
        pack.path = Some("fixture.pvf".into());
        w.app.prefs = UserPrefs::parse(&format!(
            r#"{{"recent_archives":["fixture.pvf"],"workspaces":[{bookmark}]}}"#
        ));
        w
    }

    fn frame(&mut self) {
        self.ctx.frame(&mut self.surface, &mut self.app);
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.frame();
        }
    }

    fn bounds(&self, label: &str) -> Option<Rect> {
        self.ctx.accessibility().nodes.iter().find_map(|(_, node)| {
            node.bounds()
                .filter(|_| node.label() == Some(label) || node.value() == Some(label))
        })
    }

    fn point(&mut self, label: &str) {
        let r = self
            .bounds(label)
            .unwrap_or_else(|| panic!("missing {label}"));
        self.ctx.input.pointer = Some((((r.x0 + r.x1) / 2.) as f32, ((r.y0 + r.y1) / 2.) as f32));
        self.frame();
    }

    fn press(&mut self, label: &str) {
        self.point(label);
        self.ctx.input.pressed = true;
        self.ctx.input.down = true;
        self.frame();
    }

    fn release(&mut self) {
        self.ctx.input.down = false;
        self.ctx.input.released = true;
        self.frame();
        self.settle();
    }

    fn click(&mut self, label: &str) {
        self.press(label);
        self.release();
    }

    fn shortcut(&mut self, spec: &str) {
        self.ctx.input.push_shortcut(Shortcut::parse(spec).unwrap());
        self.frame();
    }

    fn wheel(&mut self, label: &str, distance: f32) {
        self.point(label);
        self.ctx.input.scroll = distance;
        self.settle();
    }
}

#[test]
fn pending_shortcuts_never_follow_a_view_or_document_change() {
    let mut w = Workbench::new(&[(A, b"first\nsecond"), (B, b"different")]);
    w.app.select_file(B);
    w.app.select_file(A);
    w.settle();
    w.click("文件编辑器");
    assert!(w.app.editor.has_focus());
    w.shortcut("ctrl-d");
    assert!(w.app.editor.is_dirty());
    w.ctx.input.push_key(Key::Undo);
    w.frame();
    assert_eq!(w.app.editor.text(), "first\nsecond");
    assert!(!w.app.editor.is_dirty());
    w.click("Hex");
    assert!(!w.app.editor.has_focus());
    w.shortcut("ctrl-d");
    w.app.editor.push_cmd(EditorCmd::DuplicateLine);
    w.frame();
    w.click("内容");
    assert_eq!(w.app.editor.text(), "first\nsecond");
    w.click("Hex");
    w.shortcut("ctrl-d");
    w.click("b.etc");
    assert_eq!(w.app.editor.text(), "different");
    assert!(!w.app.editor.is_dirty());
    w.app.editor.push_cmd(EditorCmd::DuplicateLine);
    w.app.select_file(A);
    w.settle();
    assert_eq!(w.app.editor.text(), "first\nsecond");
    w.app.editor.replace_all_text("draft", 1);
    w.app.editor.push_cmd(EditorCmd::DeleteLine);
    w.app.select_file(A);
    w.settle();
    assert_eq!(w.app.editor.text(), "draft");
}

#[test]
fn apply_press_cannot_follow_history_or_a_newer_draft() {
    let mut w = Workbench::new(&[(A, b"same"), (B, b"same")]);
    w.app.select_file(A);
    w.app.editor.replace_all_text("alpha", 1);
    w.app.navigate_to(B, 0);
    w.app.editor.replace_all_text("beta", 2);
    w.settle();
    w.press("应用");
    w.ctx.input.back = true;
    w.frame();
    w.release();
    assert_eq!(w.app.session.selected_path.as_deref(), Some(A));
    assert_eq!(w.app.editor.text(), "alpha");
    assert!(w.app.session.history.is_empty());

    w.press("应用");
    w.app.editor.replace_all_text("newer", 3);
    w.release();
    assert!(w.app.session.history.is_empty());
    w.click("应用");
    assert_eq!(w.app.session.selected_raw, b"newer");
    w.app.select_file(B);
    assert_eq!(w.app.session.selected_raw, b"same");
    assert_eq!(w.app.editor.text(), "beta");
    assert!(w.app.editor.is_dirty());
}

#[test]
fn path_aliases_share_the_draft_without_resetting_script_options() {
    let mut w = Workbench::new(&[(A, b"same"), (B, b"same")]);
    w.app.select_file(A);
    w.app.editor.replace_all_text("draft", 1);
    w.app.select_file(B);
    let links = !w.app.session.auto_links;
    w.app.session.auto_links = links;
    w.app.select_file(r"ETC\A.ETC");
    assert_eq!(w.app.session.open_tabs, [A, B]);
    assert_eq!(w.app.session.selected_path.as_deref(), Some(A));
    assert_eq!(w.app.editor.text(), "draft");
    assert!(w.app.editor.is_dirty());
    assert_eq!(w.app.session.auto_links, links);
    assert!(!w.app.document_groups.has_unapplied());
}

#[test]
fn stale_draft_stays_visible_after_the_entry_becomes_empty() {
    let mut w = Workbench::new(&[(A, b"original"), (B, b"other")]);
    w.app.select_file(A);
    w.app.editor.replace_all_text("keep this", 1);
    w.app.select_file(B);
    w.app
        .session
        .source_clone()
        .unwrap()
        .write()
        .unwrap()
        .replace_entry(A, b"")
        .unwrap();
    w.app.select_file(A);
    w.settle();
    assert!(w.bounds("文件编辑器").is_some());
    assert!(w.bounds("应用").is_none());
    w.app.editor.replace_all_text("wrong", 2);
    w.shortcut("ctrl-s");
    assert_eq!(w.app.editor.text(), "keep this");
    assert!(w.app.session.selected_raw.is_empty());
    assert!(w.app.session.history.is_empty());
}

#[test]
fn other_inputs_suppress_queued_canvas_commands() {
    let mut w = Workbench::new(&[(A, b"original")]);
    w.app.select_file(A);
    w.app.show_left = true;
    w.app.session.search_text = "query".into();
    w.settle();
    for label in ["query", "查找文本", "替换文本"] {
        if label == "查找文本" {
            w.shortcut("ctrl-h");
            w.settle();
        }
        w.click(label);
        assert!(!w.app.editor.has_focus());
        w.app.editor.push_cmd(EditorCmd::DuplicateLine);
        w.shortcut("ctrl-shift-k");
        assert_eq!(w.app.editor.text(), "original", "{label}");
    }
    for command in [EditorCmd::GotoLine, EditorCmd::GotoSymbol] {
        w.app.editor.push_cmd(command);
        w.settle();
        w.app.editor.push_cmd(EditorCmd::DuplicateLine);
        w.frame();
        assert!(!w.app.editor.is_dirty());
    }
}

#[test]
fn deleting_a_find_result_reindexes_utf8_offsets_before_paint() {
    let mut w = Workbench::new(&[(A, "afoo\n中文".as_bytes())]);
    w.app.select_file(A);
    w.app.editor.highlight_query("foo");
    w.settle();
    assert_eq!(w.app.editor.find.matches.len(), 1);
    w.app.editor.goto_line(0);
    w.app.editor.push_cmd(EditorCmd::DeleteLine);
    w.frame();
    assert_eq!(w.app.editor.text(), "中文");
    assert!(w.app.editor.find.matches.is_empty());
}

#[test]
fn repeat_selection_keeps_the_view_but_never_parks_it_with_new_bytes() {
    let mut w = Workbench::new(&[(A, b"old"), (B, b"other")]);
    w.app.select_file(A);
    let version = w.app.editor.edit_version();
    let revision = w.app.session.media_revision;
    w.app.navigate_to(A, 0);
    assert_eq!(w.app.editor.edit_version(), version);
    assert_eq!(w.app.session.media_revision, revision);
    w.app
        .session
        .source_clone()
        .unwrap()
        .write()
        .unwrap()
        .replace_entry(A, b"new")
        .unwrap();
    w.app.select_file(A);
    assert_eq!(w.app.editor.text(), "new");

    // A session mutation may precede the UI reload. A group change in between
    // must not turn the old buffer into a writable view of the replacement.
    assert!(matches!(
        w.app.session.apply_edit("updated"),
        EditOutcome::Applied { .. }
    ));
    w.app.document_groups.secondary_tabs.push(B.into());
    w.app.select_file(B);
    w.settle();
    assert_eq!(w.app.document_groups.preview().editor.text(), "updated");
    w.app.select_file(A);
    assert_eq!(w.app.editor.text(), "updated");
    assert_eq!(w.app.session.selected_raw, b"updated");
}

#[test]
fn cold_split_skips_oversized_entries_and_background_tables() {
    let table = "strings/large.str";
    let mut w = Workbench::new(&[(A, b"active"), (B, b"small"), (table, b"entry")]);
    w.app.select_file(A);
    for (path, size) in [(B, MAX_EDITOR_BYTES + 1), (table, super::LARGE_TABLE_BYTES)] {
        // Declare a large size after indexing so the test needs no large allocation.
        let source = w.app.session.source_clone().unwrap();
        let mut source = source.write().unwrap();
        let Source::Classic(pack) = &mut *source else {
            unreachable!()
        };
        pack.get_file_mut(path).unwrap().data_len = size;
        drop(source);
        w.app.session.open_tabs.push(path.into());
        w.app.document_groups.secondary_tabs = vec![path.into()];
        w.settle();
        let preview = w.app.document_groups.preview();
        assert_eq!(preview.path.as_deref(), Some(path));
        assert!(preview.state == PreviewState::Deferred);
        assert!(preview.base.raw.is_empty());
        assert!(!w.app.session.loading_string_table());
        assert_eq!(w.app.editor.text(), "active");
    }
}

#[test]
fn split_keeps_unchanged_text_layout_and_refreshes_changed_bytes() {
    let mut w = Workbench::new(&[(A, b"active"), (B, b"passive")]);
    w.app.select_file(A);
    w.app.session.open_tabs.push(B.into());
    w.app.document_groups.secondary_tabs.push(B.into());
    w.settle();
    let version = w.app.document_groups.preview().editor.edit_version();
    w.app.session.auto_links = !w.app.session.auto_links;
    w.app.session.history.clear();
    w.settle();
    assert_eq!(
        w.app.document_groups.preview().editor.edit_version(),
        version
    );
    w.app
        .session
        .source_clone()
        .unwrap()
        .write()
        .unwrap()
        .replace_entry(B, b"changed")
        .unwrap();
    w.app.session.history.clear();
    w.settle();
    assert_eq!(w.app.document_groups.preview().editor.text(), "changed");
    assert_eq!(w.app.editor.text(), "active");
}

#[test]
fn drag_active_tab_previews_other_file_and_scrolls_both_ways() {
    let mut w = Workbench::new(&[(A, &b"alpha\n".repeat(170)), (B, &b"beta\n".repeat(340))]);
    w.app.select_file(A);
    w.app.select_file(B);
    w.settle();
    w.press("b.etc");
    w.ctx.input.pointer = Some((1180., 350.));
    w.settle();
    w.release();
    assert!(w.app.document_groups.contains(B));
    assert_eq!(w.app.session.selected_path.as_deref(), Some(B));
    assert!(w.app.session.nav_back.is_empty());
    let parked = w.app.document_groups.preview();
    assert_eq!(parked.path.as_deref(), Some(A));
    assert_eq!(parked.editor.lines()[0], "alpha");
    assert!(!parked.editor.has_focus());
    let scroll = |w: &Workbench| {
        (
            w.app.editor.scroll_fraction().unwrap(),
            w.app
                .document_groups
                .preview()
                .editor
                .scroll_fraction()
                .unwrap(),
        )
    };
    w.wheel("文档组预览", 185.);
    let (active, passive) = scroll(&w);
    assert_eq!(active, 0.);
    assert!(passive > 0.);
    w.wheel("文件编辑器", 80.);
    assert!(scroll(&w).0 > active);
    assert_eq!(scroll(&w).1, passive);
    w.click("同步滚动");
    let synced = |w: &Workbench| {
        let (a, b) = scroll(w);
        assert!((a - b).abs() < 0.001, "{a} vs {b}");
        a
    };
    let first = synced(&w);
    w.wheel("文件编辑器", 280.);
    let second = synced(&w);
    assert!(second > first);
    w.wheel("文档组预览", 240.);
    assert!(synced(&w) > second);
    w.click("同步滚动");
    w.click("文档组预览");
    assert_eq!(w.app.session.selected_path.as_deref(), Some(A));
    assert!(scroll(&w).0 > 0. && scroll(&w).1 > 0.);
    w.app.editor.replace_all_text("draft", 42);
    assert!(w.app.editor.is_dirty());
    w.app.select_file(B);
    w.settle();
    assert_eq!(w.app.document_groups.preview().editor.text(), "draft");
    w.press("b.etc");
    w.point("文档组预览");
    w.release();
    assert!(!w.app.document_groups.contains(B));
    w.app.select_file(A);
    assert_eq!(w.app.editor.text(), "draft");
    assert!(w.app.editor.is_dirty());
}

#[test]
fn restore_filters_tabs_and_keeps_the_docked_orientation_after_floating() {
    let mut w = Workbench::with_bookmark(
        &[(A, b"one"), (B, "two\n中文".as_bytes())],
        r#"{
        "source":"fixture.pvf", "active":"ETC/B.ETC", "tabs":["etc/a.etc", "missing", "ETC\\A.ETC", "etc/b.etc"],
        "second":["ETC/B.ETC", "missing"], "below":true, "split":240, "line":1, "col":4, "inspector":2
    }"#,
    );
    w.app.restore_workspace();
    assert_eq!(w.app.session.open_tabs, [A, B]);
    assert_eq!(w.app.session.selected_path.as_deref(), Some(B));
    assert_eq!(w.app.editor.caret(), Pos::new(1, 3));
    assert_eq!(w.app.right_tab, 2);
    let group = &mut w.app.document_groups;
    assert_eq!(group.secondary_tabs, [B]);
    assert!(group.secondary_active);
    assert_eq!(group.split_height, 240.);
    group.placement = GroupPlacement::Floating;
    group.dock();
    assert!(group.placement == GroupPlacement::Below);
    w.app.editor.replace_all_text("never persist", 1);
    w.app.select_file(A);
    w.app.restore_workspace();
    assert_eq!(w.app.session.selected_path.as_deref(), Some(A));
    assert!(w.app.document_groups.has_draft(B));
    w.app.remember_workspace();
    assert!(!w.app.prefs.serialize().contains("never persist"));
}

#[test]
fn restore_does_not_auto_load_a_large_active_tab_or_move_its_caret_to_the_fallback() {
    let mut w = Workbench::with_bookmark(
        &[(A, b"large"), (B, b"first\nsecond")],
        r#"{
        "source":"fixture.pvf", "active":"etc/a.etc", "tabs":["etc/a.etc", "etc/b.etc"],
        "second":["etc/a.etc"], "line":1, "col":2
    }"#,
    );
    let source = w.app.session.source_clone().unwrap();
    let mut source = source.write().unwrap();
    let Source::Classic(pack) = &mut *source else {
        unreachable!()
    };
    pack.get_file_mut(A).unwrap().data_len = MAX_EDITOR_BYTES + 1;
    drop(source);
    w.app.restore_workspace();
    w.settle();
    assert_eq!(w.app.session.open_tabs, [A, B]);
    assert_eq!(w.app.session.selected_path.as_deref(), Some(B));
    assert_eq!(w.app.editor.caret(), Pos::default());
    assert!(w.app.document_groups.preview().state == PreviewState::Deferred);
    assert!(w.app.session.nav_back.is_empty());
}

#[test]
fn restored_table_keeps_its_column_until_ready_unless_navigation_supersedes_it() {
    let table = "strings/test.str";
    let raw = b"name>value\r\n".repeat(23000);
    for navigate in [false, true] {
        let mut w = Workbench::with_bookmark(
            &[(table, &raw)],
            r#"{
            "source":"fixture.pvf", "active":"strings/test.str", "tabs":["strings/test.str"],
            "line":123, "col":5
        }"#,
        );
        w.app.restore_workspace();
        assert!(w.app.session.loading_string_table());
        w.app.remember_workspace();
        assert_eq!(w.app.prefs.workspaces[0].col, 5);
        if navigate {
            w.app.navigate_to(table, 42);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while w.app.session.loading_string_table() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
            w.frame();
        }
        let expected = if navigate {
            Pos::new(42, 0)
        } else {
            Pos::new(123, 5)
        };
        assert_eq!(w.app.editor.caret(), expected);
        assert!(!w.app.editor.is_dirty());
    }
}

#[test]
fn returning_from_search_restores_the_manual_tree_position_even_after_opening_a_hit() {
    let paths: Vec<_> = (0..140).map(|i| format!("etc/{i:03}.etc")).collect();
    let files: Vec<_> = paths
        .iter()
        .map(|path| (path.as_str(), b"contents".as_slice()))
        .collect();
    let mut w = Workbench::new(&files);
    w.app.show_left = true;
    w.app.select_file(&paths[0]);
    w.settle();
    w.ctx.input.pointer = Some((116., 345.));
    w.ctx.input.scroll = 1280.;
    w.settle();
    let (label, top) = paths
        .iter()
        .find_map(|path| {
            let name = path.rsplit('/').next().unwrap();
            let rect = w.bounds(name)?;
            (rect.x1 < 250. && rect.y0 > 200. && rect.y1 < 400.).then_some((name, rect.y0))
        })
        .expect("scrolled tree row");
    assert_ne!(label, "000.etc");
    w.app.session.search_kind_idx = 3;
    w.app.session.search_text = "139.".into();
    w.click("搜索");
    let deadline = Instant::now() + Duration::from_secs(5);
    while w.app.session.search_result.is_none() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
        w.frame();
    }
    w.settle();
    w.click("139.etc");
    assert_eq!(w.app.session.selected_path.as_ref(), Some(&paths[139]));
    w.click("返回文件树");
    assert!((w.bounds(label).expect("restored row").y0 - top).abs() < 1.);
}

#[test]
fn edited_search_conditions_cannot_target_previous_hits() {
    let mut w = Workbench::new(&[("etc/a.etc", b"[power]\n42\n")]);
    w.app.show_left = true;
    w.app.left_pane_width = 340.;
    w.app.session.search_kind_idx = 5;
    w.app.session.search_text = "deprecated".into();
    w.settle();
    w.click("搜索");
    let deadline = Instant::now() + Duration::from_secs(5);
    while w.bounds("批处理").is_none() {
        assert!(Instant::now() < deadline);
        w.frame();
    }
    let stale = "结果已过期，请重新搜索后再批处理";
    assert!(w.bounds(stale).is_none());
    for layer in [(3, "b.etc"), (5, "a.etc"), (4, "[weight]")] {
        w.app.session.search_layers = vec![(layer.0, layer.1.into())];
        w.settle();
        assert!(w.bounds(stale).is_some(), "{layer:?}");
        w.click("批处理");
        assert!(w.bounds("预览变更").is_none());
    }
    w.app.session.search_layers.clear();
    w.app.session.search_text = " deprecated ".into();
    w.settle();
    w.click("批处理");
    assert!(w.bounds("预览变更").is_some());
    w.app.session.search_kind_idx = 3;
    w.settle();
    assert!(w.bounds("预览变更").is_none());
}

#[test]
fn batch_workbench_supports_presets_pipelines_queue_and_grouped_history() {
    let mut w = Workbench::new(&[
        (
            "equipment/equipment.lst",
            b"1001\t`e0.equ`\n1002\t`e1.equ`\n1003\t`e2.equ`\n1004\t`e3.equ`\n1005\t`e4.equ`\n",
        ),
        (
            "equipment/e0.equ",
            b"[name]\n\t`Sword 0`\n[minimum level]\n\t50\n[attach type]\n\t`[sealing]`\n[cool time]\n\t1000\n",
        ),
        (
            "equipment/e1.equ",
            b"[name]\n\t`Sword 1`\n[minimum level]\n\t55\n[attach type]\n\t`[sealing]`\n[cool time]\n\t1000\n",
        ),
        (
            "equipment/e2.equ",
            b"[name]\n\t`Sword 2`\n[minimum level]\n\t60\n[attach type]\n\t`[sealing]`\n[cool time]\n\t1000\n",
        ),
        (
            "equipment/e3.equ",
            b"[name]\n\t`Sword 3`\n[minimum level]\n\t65\n[attach type]\n\t`[sealing]`\n[cool time]\n\t1000\n",
        ),
        (
            "equipment/e4.equ",
            b"[name]\n\t`Sword 4`\n[minimum level]\n\t70\n[attach type]\n\t`[sealing]`\n[cool time]\n\t1000\n",
        ),
    ]);
    w.app.show_left = true;
    w.app.left_pane_width = 340.;
    w.app.session.search_kind_idx = 4;
    w.app.session.search_text = "[minimum level] >= 40".into();
    w.settle();
    w.click("搜索");
    let deadline = Instant::now() + Duration::from_secs(10);
    while w.bounds("批处理").is_none() {
        assert!(Instant::now() < deadline, "missing batch trigger");
        w.frame();
    }
    w.click("批处理");
    assert!(w.bounds("预设 / 宏").is_some());
    w.click("预设 / 宏");
    w.click("宏：解封 + 无冷却 + 降级至 1 (3步)");
    assert!(
        w.bounds("执行步骤（共 3 步，按顺序在同一事务内生效）")
            .is_some()
    );
    w.click("预览变更");
    while w.bounds("确认应用").is_none() {
        assert!(Instant::now() < deadline, "missing preset preview");
        w.frame();
    }
    w.click("确认应用");
    assert_eq!(w.app.session.history.cursor, 5);
    let src = w.app.session.source_clone().unwrap();
    for i in 0..5 {
        let p = format!("equipment/e{i}.equ");
        let text = String::from_utf8(src.read().unwrap().read_file(&p)).unwrap();
        assert!(text.contains("`[free]`"), "{p}: {text}");
        assert!(text.contains("[minimum level]\n\t1\n"), "{p}: {text}");
        assert!(!text.contains("[cool time]"), "{p}: {text}");
    }

    // History tab groups the 5-file batch transaction into one collapsible card with atomic undo.
    w.app.show_right = true;
    w.app.right_tab = 1;
    w.settle();
    assert!(w.bounds("整批撤销").is_some());
    w.click("整批撤销");
    assert_eq!(w.app.session.history.cursor, 0);
    let text0 = String::from_utf8(src.read().unwrap().read_file("equipment/e0.equ")).unwrap();
    assert!(text0.contains("`[sealing]`"));
    assert!(text0.contains("[cool time]"));
}

#[test]
#[ignore = "requires an item PVF, optional image packs and a local output directory"]
fn real_batch_workbench_visual_review() {
    let path = std::env::var_os("ARAD_FORGE_EXPLORER_PVF").unwrap();
    let output = std::path::PathBuf::from(std::env::var_os("ARAD_FORGE_EXPLORER_OUTPUT").unwrap());
    let source = Source::open(path.as_ref(), crate::core::text::EncodingChoice::Auto).unwrap();
    let mut w = Workbench::new(&[]);
    w.app.load_source_sync(source);
    if let Some(dir) = std::env::var_os("ARAD_FORGE_EXPLORER_PACKS") {
        w.app.session.mount_image_packs(dir.as_ref()).unwrap();
    }
    w.app.show_left = true;
    w.app.left_pane_width = 360.;
    w.app.session.search_kind_idx = 4;
    w.app.session.search_text = "[HP MAX] > 0".into();
    w.app
        .session
        .search_layers
        .push((3, "equipment/character/".into()));
    w.settle();
    w.click("搜索");
    let start = Instant::now();
    while w.app.session.search_result.is_none() {
        assert!(start.elapsed() < Duration::from_secs(90));
        std::thread::sleep(Duration::from_millis(12));
        w.frame();
    }
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(12));
        w.frame();
    }
    w.click("批处理");
    w.click("预设 / 宏");
    w.click("宏：解封 + 无冷却 + 降级至 1 (3步)");
    for _ in 0..15 {
        std::thread::sleep(Duration::from_millis(15));
        w.frame();
    }
    w.capture(&output, "01-batch-rule-light.png");

    w.click("预览变更");
    let deadline = Instant::now() + Duration::from_secs(60);
    while w.bounds("确认应用").is_none() {
        assert!(Instant::now() < deadline, "preview timed out");
        std::thread::sleep(Duration::from_millis(20));
        w.frame();
    }
    w.settle();
    w.capture(&output, "02-batch-preview-diff-light.png");

    // Dark theme: Math rule editor + preview
    w.app.set_theme(crate::ui::ThemeId::ZedOneDark);
    w.settle();
    w.click("返回修改");
    w.click("预设 / 宏");
    w.click("装备属性按倍率放大 (×1.5) (1步)");
    w.settle();
    w.capture(&output, "03-batch-math-dark.png");

    w.click("预览变更");
    let deadline = Instant::now() + Duration::from_secs(60);
    while w.bounds("确认应用").is_none() {
        assert!(Instant::now() < deadline, "math preview timed out");
        std::thread::sleep(Duration::from_millis(20));
        w.frame();
    }
    w.settle();
    w.capture(&output, "04-batch-preview-diff-dark.png");

    // Apply and inspect grouped History card
    w.click("确认应用");
    w.app.show_right = true;
    w.app.right_tab = 1;
    w.settle();
    w.capture(&output, "05-history-grouped-batch-dark.png");
}

#[test]
#[ignore = "writes UI review screenshots to ARAD_FORGE_UI_REVIEW_OUTPUT"]
fn dir_import_ui_review_captures() {
    use crate::service::session::batch::{Cancellation, DirImport};

    let output = std::path::PathBuf::from(
        std::env::var_os("ARAD_FORGE_UI_REVIEW_OUTPUT").expect("set ARAD_FORGE_UI_REVIEW_OUTPUT"),
    );
    std::fs::create_dir_all(&output).unwrap();

    let mut w = Workbench::new(&[
        ("pcbang/a.ui", b"[ui]\r\n`alpha`\r\n"),
        ("pcbang/b.ui", b"[ui]\r\n`beta`\r\n"),
    ]);
    w.app.show_left = true;
    w.app.left_pane_width = 340.;
    w.settle();
    w.ctx.set_theme(Theme {
        motion: 0.,
        ..w.app.current_cpui_theme()
    });
    w.settle();

    // 1. Right-click folder `pcbang` -> capture dir-menu.png
    w.point("pcbang");
    w.ctx.input.secondary = true;
    w.settle();
    assert!(w.bounds("批量导出…").is_some(), "missing 批量导出…");
    assert!(
        w.bounds("导入文件到此目录…").is_some(),
        "missing 导入文件到此目录…"
    );
    assert!(w.bounds("批量导入…").is_some(), "missing 批量导入…");
    w.capture(&output, "dir-menu.png");

    // Dismiss menu, expand folder, and right-click `a.ui` -> capture file-menu.png
    w.ctx.input.push_key(cpui::Key::Escape);
    w.settle();
    w.app.session.toggle_dir("pcbang".into());
    w.settle();
    w.point("a.ui");
    w.ctx.input.secondary = true;
    w.settle();
    assert!(w.bounds("导出文件…").is_some(), "missing 导出文件…");
    assert!(
        w.bounds("导入并替换此文件…").is_some(),
        "missing 导入并替换此文件…"
    );
    assert!(
        w.bounds("导入文件到同目录…").is_some(),
        "missing 导入文件到同目录…"
    );
    w.capture(&output, "file-menu.png");

    // Dismiss menu, build DirImport preview (1 new + 1 replaced), and capture import-preview.png
    w.ctx.input.push_key(cpui::Key::Escape);
    w.settle();
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("a.ui");
    let created = dir.path().join("c_new.ui");
    std::fs::write(&existing, "[ui]\r\n`alpha_updated`\r\n").unwrap();
    std::fs::write(&created, "[ui]\r\n`gamma_new`\r\n").unwrap();
    let src = w.app.session.source_clone().unwrap();
    let plan = DirImport {
        dir: "pcbang".into(),
        files: vec![created, existing],
    }
    .import(
        &src,
        w.app.session.history.revision(),
        &Cancellation::default(),
    )
    .unwrap();
    assert_eq!((plan.failed, plan.rows.len()), (0, 2));
    w.app.install_transfer_preview_for_test(plan);
    w.settle();
    assert!(
        w.bounds("新建 1 · 替换 1 · 跳过 0 · 校验失败 0").is_some(),
        "missing combined create+replace summary"
    );
    assert!(w.bounds("新建").is_some(), "missing 新建 badge");
    assert!(w.bounds("替换").is_some(), "missing 替换 badge");
    w.capture(&output, "import-preview.png");

    w.click("确认应用");
    w.settle();
    assert!(w.app.dialogs.batch.is_none());
    assert!(
        w.bounds("c_new.ui").is_some(),
        "created file is missing from the tree"
    );
    let source = src.read().unwrap();
    assert_eq!(
        source.read_file("pcbang/c_new.ui"),
        b"[ui]\r\n`gamma_new`\r\n"
    );
    assert_eq!(
        source.read_file("pcbang/a.ui"),
        b"[ui]\r\n`alpha_updated`\r\n"
    );
}

#[test]
fn large_tables_keep_independent_views() {
    const X: &str = "strings/x.str";
    const Y: &str = "strings/y.str";
    let raw = b"name>value\r\n".repeat(23000);
    let mut w = Workbench::new(&[(X, &raw), (Y, &raw), (A, b"ordinary")]);
    let ready = |w: &mut Workbench| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.app.session.loading_string_table() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
            w.frame();
        }
    };
    w.app.select_file(X);
    ready(&mut w);
    w.app
        .editor
        .select_range(Pos::new(123, 3), Pos::new(123, 3));
    w.app.select_file(Y);
    ready(&mut w);
    w.app
        .editor
        .select_range(Pos::new(234, 4), Pos::new(234, 4));
    w.app.select_file(A);
    w.app.select_file(X);
    ready(&mut w);
    assert_eq!(w.app.editor.caret(), Pos::new(123, 3));
    w.app.select_file(Y);
    ready(&mut w);
    assert_eq!(w.app.editor.caret(), Pos::new(234, 4));
}

#[test]
fn split_preview_reuses_the_previous_tab_view() {
    let mut w = Workbench::new(&[(A, &b"alpha\n".repeat(200)), (B, b"beta")]);
    w.app.select_file(A);
    w.app.editor.select_range(Pos::new(80, 2), Pos::new(80, 2));
    w.app.select_file(B);
    w.app.document_groups.secondary_tabs.push(B.into());
    w.app.document_groups.secondary_active = true;
    w.settle();
    assert_eq!(
        w.app.document_groups.preview().editor.caret(),
        Pos::new(80, 2)
    );
    w.app.select_file(A);
    w.settle();
    assert_eq!(w.app.editor.caret(), Pos::new(80, 2));
}

#[test]
fn rename_moves_background_view_and_snapshot_path() {
    const RENAMED: &str = "etc/renamed.etc";
    let mut w = Workbench::new(&[(A, &b"alpha\n".repeat(200)), (B, b"beta")]);
    w.app.select_file(A);
    w.app.editor.select_range(Pos::new(80, 2), Pos::new(80, 2));
    w.app.select_file(B);
    w.app
        .document_groups
        .rename_paths(&[(A.into(), RENAMED.into())]);
    let snapshot = w.app.document_groups.views.get(RENAMED).unwrap();
    assert_eq!(snapshot.path.as_deref(), Some(RENAMED));
    assert_eq!(snapshot.editor.caret(), Pos::new(80, 2));
    assert!(!w.app.document_groups.views.contains_key(A));
}

#[test]
fn three_large_tables_restore_after_decode_eviction() {
    const X: &str = "strings/a.str";
    const Y: &str = "strings/b.str";
    const Z: &str = "strings/c.str";
    let raw = b"name>value\r\n".repeat(23000);
    let mut w = Workbench::new(&[(X, &raw), (Y, &raw), (Z, &raw)]);
    let ready = |w: &mut Workbench| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while w.app.session.loading_string_table() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
            w.frame();
        }
    };
    for (path, line) in [(X, 140), (Y, 280), (Z, 420)] {
        w.app.select_file(path);
        ready(&mut w);
        let pos = Pos::new(line, 3);
        w.app.editor.select_range(pos, pos);
    }
    for (path, line) in [(X, 140), (Y, 280), (Z, 420)] {
        w.app.select_file(path);
        ready(&mut w);
        assert_eq!(w.app.editor.caret(), Pos::new(line, 3));
    }
}

#[test]
fn dragging_last_secondary_tab_back_preserves_left_document_view() {
    let mut w = Workbench::new(&[(A, &b"alpha\n".repeat(200)), (B, b"beta")]);
    w.app.select_file(A);
    w.app.editor.select_range(Pos::new(73, 2), Pos::new(73, 2));
    w.app.select_file(B);
    w.settle();

    // Create the split through the same tab drag/drop path used by the UI.
    w.press("b.etc");
    w.ctx.input.pointer = Some((1180., 350.));
    w.settle();
    w.release();
    assert!(w.app.document_groups.contains(B));
    assert_eq!(w.app.document_groups.preview().path.as_deref(), Some(A));
    assert_eq!(
        w.app.document_groups.preview().editor.caret(),
        Pos::new(73, 2)
    );

    // Move the only secondary tab back to the left pane, collapsing the split.
    w.press("b.etc");
    w.ctx.input.pointer = Some((100., 350.));
    w.settle();
    w.release();
    assert!(!w.app.document_groups.contains(B));
    assert!(w.app.document_groups.secondary_tabs.is_empty());

    w.click("a.etc");
    w.settle();
    assert_eq!(w.app.session.selected_path.as_deref(), Some(A));
    assert_eq!(w.app.editor.caret(), Pos::new(73, 2));
}

#[test]
fn cross_group_switch_preserves_previous_preview() {
    const C: &str = "etc/c.etc";
    let mut w = Workbench::new(&[(A, &b"alpha\n".repeat(200)), (B, b"beta"), (C, b"gamma")]);
    w.app.select_file(A);
    w.app.editor.select_range(Pos::new(73, 2), Pos::new(73, 2));
    w.app.select_file(B);
    w.app.select_file(C);
    w.app.select_file(A);
    w.settle();

    // Move B using the real drag path; A remains the left-hand preview.
    w.press("b.etc");
    w.ctx.input.pointer = Some((1180., 350.));
    w.settle();
    w.release();
    assert!(w.app.document_groups.contains(B));
    assert_eq!(w.app.session.selected_path.as_deref(), Some(B));
    assert_eq!(w.app.document_groups.preview().path.as_deref(), Some(A));

    // Clicking C from the other group must park A before switching previews.
    w.click("c.etc");
    w.settle();
    assert_eq!(w.app.session.selected_path.as_deref(), Some(C));
    w.click("a.etc");
    w.settle();
    assert_eq!(w.app.session.selected_path.as_deref(), Some(A));
    assert_eq!(w.app.editor.caret(), Pos::new(73, 2));
}

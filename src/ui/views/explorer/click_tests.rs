// SPDX-License-Identifier: GPL-3.0-only
use std::time::{Duration, Instant};

use cpui::{App, Context, Offscreen, Ui};

use super::AradForgeApp;
use crate::core::archive::TreeIndex;
use crate::service::UserPrefs;

struct Explorer(AradForgeApp);

impl App for Explorer {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.0.render_explorer_pane(ui);
        self.0.render_tree_op_dialog(ui);
    }
}

struct Tree {
    pane: Explorer,
    ctx: Context,
    target: Offscreen,
    start: Instant,
}

impl Tree {
    fn new() -> Self {
        Self::with_tree(TreeIndex::build(["alpha/beta/a.txt", "beta/b.txt"]))
    }

    fn with_tree(index: TreeIndex) -> Self {
        let mut app = AradForgeApp::with_prefs(UserPrefs::default());
        app.session.tree = Some(index);
        app.session.rebuild_tree_rows();
        let mut tree = Self {
            ctx: Context::new(app.current_cpui_theme()),
            pane: Explorer(app),
            target: Offscreen::new(400.0, 320.0, 1.0).unwrap(),
            start: Instant::now(),
        };
        tree.frame(0);
        tree
    }

    fn frame(&mut self, ms: u64) {
        self.ctx.input.time = Some(self.start + Duration::from_millis(ms));
        self.ctx.frame(&mut self.target, &mut self.pane);
    }

    fn center(&self, label: &str) -> (f32, f32) {
        let rect = self
            .ctx
            .accessibility()
            .nodes
            .iter()
            .find_map(|(_, node)| {
                node.bounds()
                    .filter(|_| node.label() == Some(label) || node.value() == Some(label))
            })
            .unwrap_or_else(|| panic!("missing row: {label}"));
        (
            ((rect.x0 + rect.x1) / 2.0) as f32,
            ((rect.y0 + rect.y1) / 2.0) as f32,
        )
    }

    fn press(&mut self, at: (f32, f32), ms: u64) {
        self.ctx.input.pointer = Some(at);
        self.ctx.input.pressed = true;
        self.ctx.input.down = true;
        self.frame(ms);
    }

    fn release(&mut self, ms: u64) {
        self.ctx.input.down = false;
        self.ctx.input.released = true;
        self.frame(ms);
    }

    fn click(&mut self, at: (f32, f32), ms: u64) {
        self.press(at, ms);
        self.release(ms + 20);
    }

    fn expanded(&self, path: &str) -> bool {
        self.pane.0.session.expanded.contains(path)
    }
}

#[test]
fn menu_owner_stays_highlighted_without_opening_or_replacing_the_current_file() {
    for id in crate::ui::theme::ThemeId::ALL {
        check_menu_owner(id);
    }
}

fn check_menu_owner(id: crate::ui::theme::ThemeId) {
    let mut tree = Tree::new();
    tree.pane.0.theme_id = id;
    tree.ctx = Context::new(tree.pane.0.current_cpui_theme());
    // Leave space to the right of the click so the menu stays off the sampled pixels.
    tree.target = Offscreen::new(640.0, 320.0, 1.0).unwrap();
    tree.frame(0);
    tree.pane.0.session.toggle_dir("beta".into());
    tree.pane.0.session.selected_path = Some("beta/b.txt".into());
    tree.frame(10);
    let y = tree.center("alpha").1;
    let current = tree.center("b.txt").1;
    let pixel = |tree: &Tree, y: f32| {
        let shot = tree.target.snapshot();
        shot.pixels[y as usize * shot.width as usize + 143]
    };
    let normal = pixel(&tree, y);
    let selected = pixel(&tree, current);
    assert_ne!(normal, selected);
    tree.ctx.input.pointer = Some((205., y));
    tree.frame(30);
    tree.frame(300);
    let hover = pixel(&tree, y);
    assert_ne!(hover, normal);
    tree.ctx.input.secondary = true;
    tree.frame(320);
    tree.frame(600);
    tree.ctx.input.pointer = Some(tree.center("编辑目录备注…"));
    tree.frame(620);
    tree.frame(900);
    let owner = pixel(&tree, y);
    assert_ne!(owner, normal);
    assert_ne!(owner, hover);
    assert_ne!(owner, selected);
    assert_eq!(pixel(&tree, current), selected);
    tree.ctx.input.pointer = None;
    tree.ctx.input.push_key(cpui::Key::Escape);
    tree.frame(920);
    tree.frame(1250);
    assert_eq!(pixel(&tree, y), normal);
    assert!(!tree.expanded("alpha"));
    assert_eq!(
        tree.pane.0.session.selected_path.as_deref(),
        Some("beta/b.txt")
    );
}

#[test]
fn directory_toggles_on_first_release_only_in_both_directions() {
    let mut tree = Tree::new();
    let at = tree.center("alpha");
    tree.click(at, 10);
    assert!(tree.expanded("alpha"));
    tree.click(at, 110);
    assert!(tree.expanded("alpha"));
    tree.click(at, 900);
    assert!(!tree.expanded("alpha"));
    tree.click(at, 1000);
    assert!(!tree.expanded("alpha"));

    // Two independent singles on the same row must still toggle twice.
    tree.click(at, 1800);
    assert!(tree.expanded("alpha"));
    tree.click(at, 2600);
    assert!(!tree.expanded("alpha"));
}

#[test]
fn nearby_clicks_across_a_row_boundary_both_toggle() {
    let mut tree = Tree::new();
    let (x, y) = tree.center("beta");
    let edge = (tree.center("alpha").1 + y) / 2.0;
    tree.click((x, edge + 1.5), 10);
    tree.click((x, edge - 1.5), 110);
    assert!(tree.expanded("beta"));
    assert!(tree.expanded("alpha"));
}

#[test]
fn same_label_and_index_but_different_path_starts_a_new_pair() {
    let mut tree = Tree::new();
    let at = tree.center("beta");
    tree.click(at, 10);
    assert!(tree.expanded("beta"));

    // Insert a different "beta" under the stationary pointer between clicks.
    tree.pane.0.session.toggle_dir("alpha".into());
    tree.frame(60);
    assert_eq!(tree.pane.0.session.rows[1].full_path, "alpha/beta");
    tree.click(at, 110);
    assert!(tree.expanded("alpha/beta"));
    tree.click(at, 210);
    assert!(tree.expanded("alpha/beta"));
    assert!(tree.expanded("beta"));
}

#[test]
fn context_menu_breaks_the_pair_even_when_opened_on_primary_release() {
    for same_frame in [false, true] {
        let mut tree = Tree::new();
        let at = tree.center("alpha");
        tree.press(at, 10);
        assert!(!tree.expanded("alpha"));
        tree.ctx.input.secondary = same_frame;
        tree.release(30);
        if !same_frame {
            tree.ctx.input.secondary = true;
            tree.frame(50);
        }
        tree.frame(70);
        tree.center("编辑目录备注…");
        assert!(tree.expanded("alpha"));
        tree.ctx.input.push_key(cpui::Key::Escape);
        tree.frame(90);
        tree.click(at, 200);
        assert!(!tree.expanded("alpha"), "same_frame={same_frame}");
    }
}

#[test]
fn scrolling_back_to_the_same_directory_starts_a_new_pair() {
    let paths = (0..24).map(|i| format!("dir{i:02}/a.txt"));
    let mut tree = Tree::with_tree(TreeIndex::build(paths));
    let at = tree.center("dir02");
    tree.click(at, 10);
    assert!(tree.expanded("dir02"));

    let distance = tree.pane.0.current_cpui_theme().row_height * 2.0;
    tree.ctx.input.scroll = distance;
    tree.frame(60);
    assert_eq!(tree.center("dir03").1, at.1);
    tree.ctx.input.scroll = -distance;
    tree.frame(90);
    assert_eq!(tree.center("dir02"), at);

    tree.click(at, 150);
    assert!(!tree.expanded("dir02"));
    tree.click(at, 250);
    assert!(!tree.expanded("dir02"));
}

#[test]
fn file_context_menu_shows_lst_id_and_rename_dialog_previews_lst_sync() {
    use crate::core::archive::Source;
    use crate::core::archive::classic::ClassicPack;
    use crate::core::text::TextEncoding;

    let pack = ClassicPack::from_memory_files(
        b"gui-test".to_vec(),
        1,
        0,
        TextEncoding::UTF8,
        &[
            ("stackable/stackable.lst", b"1001\t`ade-mana.stk`\r\n"),
            ("stackable/ade-mana.stk", b"[name]\r\n`Mana`\r\n"),
        ],
    );
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.session.load_source_sync(Source::Classic(pack));
    app.session.toggle_dir("stackable".into());

    let mut tree = Tree {
        ctx: Context::new(app.current_cpui_theme()),
        pane: Explorer(app),
        target: Offscreen::new(640.0, 480.0, 1.0).unwrap(),
        start: Instant::now(),
    };
    tree.frame(0);

    // Right-click `ade-mana.stk`: menu exposes both `复制 lst ID (1001)` and `文件操作` submenu.
    let file_pt = tree.center("ade-mana.stk");
    tree.ctx.input.pointer = Some(file_pt);
    tree.frame(20);
    tree.ctx.input.secondary = true;
    tree.frame(40);
    tree.frame(100);
    let copy_id_pt = tree.center("复制 lst ID (1001)");
    let _file_ops_pt = tree.center("文件操作");

    // Click `复制 lst ID (1001)` -> does not navigate away from unselected state.
    tree.click(copy_id_pt, 120);
    tree.frame(200);
    assert!(tree.pane.0.session.selected_path.is_none());

    // Re-open menu, open `文件操作` submenu, and click `重命名 / 移动…` -> opens modal dialog.
    tree.ctx.input.pointer = Some(file_pt);
    tree.frame(240);
    tree.ctx.input.secondary = true;
    tree.frame(260);
    tree.frame(320);
    let sub_pt = tree.center("文件操作");
    tree.click(sub_pt, 360);
    tree.frame(420);
    let rename_pt = tree.center("重命名 / 移动…");
    tree.click(rename_pt, 460);
    tree.frame(540);
    assert!(matches!(
        tree.pane.0.dialogs.tree_op,
        Some(crate::ui::views::tree_ops::TreeOpDialog::RenameOrMove { .. })
    ));
    let _confirm = tree.center("确认重命名");
}

#[test]
fn explorer_context_menus_distinguish_folder_import_and_file_replace() {
    use crate::core::archive::Source;
    use crate::core::archive::classic::ClassicPack;
    use crate::core::text::TextEncoding;

    let pack = ClassicPack::from_memory_files(
        b"gui-test".to_vec(),
        1,
        0,
        TextEncoding::UTF8,
        &[
            ("pcbang/pcbangbenefitlist.ui", b"[ui]\r\n"),
            ("pcbang/pcbangdata_evt_playtime.ui", b"[ui]\r\n"),
        ],
    );
    let mut app = AradForgeApp::with_prefs(UserPrefs::default());
    app.session.load_source_sync(Source::Classic(pack));

    let mut tree = Tree {
        ctx: Context::new(app.current_cpui_theme()),
        pane: Explorer(app),
        target: Offscreen::new(640.0, 480.0, 1.0).unwrap(),
        start: Instant::now(),
    };
    tree.frame(0);

    // Right-click folder `pcbang`: exposes both single/multi-file dir import and folder batch import.
    let dir_pt = tree.center("pcbang");
    tree.ctx.input.pointer = Some(dir_pt);
    tree.frame(20);
    tree.ctx.input.secondary = true;
    tree.frame(40);
    tree.frame(100);
    let _dir_import = tree.center("导入文件到此目录…");
    let _batch_import = tree.center("批量导入…");

    // Dismiss menu, expand folder, and right-click a file inside `pcbang`.
    tree.ctx.input.keys.push(cpui::Key::Escape);
    tree.frame(140);
    tree.pane.0.session.toggle_dir("pcbang".into());
    tree.frame(180);

    let file_pt = tree.center("pcbangdata_evt_playtime.ui");
    tree.ctx.input.pointer = Some(file_pt);
    tree.frame(200);
    tree.ctx.input.secondary = true;
    tree.frame(220);
    tree.frame(280);
    let _replace_item = tree.center("导入并替换此文件…");
    let _same_dir_import = tree.center("导入文件到同目录…");
}
